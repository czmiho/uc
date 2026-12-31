//! Servers: the vault of connections, logging in, and the import wizard.

use crate::{
    commander::{Commander, Goto, expand_home, in_main, open_manual},
    form::{self, Form, Values},
    prelude::*,
};
use parking_lot::Mutex;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::Duration,
};
use uc_core::{VfsError, VfsPath, VfsRef, config::Config, config::write_new};
use uc_import::OnDuplicate;
use uc_net::{Ask, AskKind, Browse, HostCheck, HostKind, NetOptions, Prompter};
use uc_search::ListVfs;
use uc_vault::{
    Connection, Jump, KdfParams, Protocol, Proxy, ProxyKind, Secret, Vault, VaultError, keychain,
};

pub struct Connections {
    pub vault: Vault,
    /// Logged-in servers with their starting directories, by file system id.
    pub open: HashMap<String, (VfsRef, VfsPath)>,
    pub connected: HashMap<String, Connection>,
    /// The same for those the user has left. Something may still go back to
    /// them, as they stay logged in until nothing uses them.
    left: HashMap<String, (VfsPath, Connection)>,
    /// New tokens that came while the vault was locked.
    unsaved: Vec<(Connection, Vec<Secret>, Secret, String)>,
    /// Locked by the user: only the password opens the vault again.
    locked: bool,
    /// Search results shown in panels.
    pub lists: Vec<Weak<ListVfs>>,
    pub kdf: KdfParams,
    pub options: NetOptions,
}

impl Connections {
    pub fn new(dir: &Path, config: &Config) -> Self {
        let mut vault = Vault::new(dir.join("connections.ucvault"));
        vault.timeout = timeout(config.vault_lock_minutes);
        Self {
            vault,
            open: HashMap::new(),
            connected: HashMap::new(),
            left: HashMap::new(),
            unsaved: Vec::new(),
            locked: false,
            lists: Vec::new(),
            kdf: KdfParams::default(),
            options: NetOptions::default(),
        }
    }
}

/// Every file system on the way out of this one.
fn way_out(v: &VfsRef) -> Vec<VfsRef> {
    let mut all = vec![v.clone()];
    while let Some(up) = all.last().and_then(|v| v.underlying().or_else(|| Some(v.leave()?.0))) {
        all.push(up);
    }
    all
}

impl Connections {
    /// A panel shows this again, or a file from it is being changed.
    pub fn is_open_again(&mut self, vfs: &VfsRef) {
        if self.left.is_empty() {
            return;
        }
        for v in way_out(vfs) {
            if let Some((home, c)) = self.left.remove(&v.id()) {
                self.connected.insert(v.id(), c);
                self.open.insert(v.id(), (v, home));
            }
        }
    }
}

pub fn timeout(minutes: u64) -> Option<Duration> {
    (minutes > 0).then(|| Duration::from_secs(minutes * 60))
}

fn vault_text(e: VaultError) -> String {
    match e {
        VaultError::WrongPassword => t!("vault-wrong-password"),
        VaultError::Locked => t!("vault-locked"),
        VaultError::Changed => t!("vault-changed"),
        e => e.to_string(),
    }
}

// --- questions of the network threads -----------------------------------------

enum Request {
    Trust(HostCheck, mpsc::Sender<bool>),
    Ask(Ask, mpsc::Sender<Option<Vec<Secret>>>),
    Browse(Browse),
    /// The earlier tokens, the new one, and the account of a cloud.
    Keep(Vec<Secret>, Secret, String),
}

struct UiPrompter(async_channel::Sender<Request>);

impl Prompter for UiPrompter {
    fn trust(&self, h: &HostCheck) -> bool {
        let (tx, rx) = mpsc::channel();
        self.0.send_blocking(Request::Trust(h.clone(), tx)).is_ok() && rx.recv().unwrap_or(false)
    }
    fn ask(&self, a: &Ask) -> Option<Vec<Secret>> {
        let (tx, rx) = mpsc::channel();
        self.0.send_blocking(Request::Ask(a.clone(), tx)).ok()?;
        rx.recv().ok().flatten()
    }
    fn browse(&self, b: Browse) {
        let _ = self.0.send_blocking(Request::Browse(b));
    }
    fn keep(&self, earlier: &[Secret], token: &Secret, account: &str) {
        let r = Request::Keep(earlier.to_vec(), token.clone(), account.into());
        let _ = self.0.send_blocking(r);
    }
}

/// Signing in continues in the browser.
fn browse(b: Browse, service: &'static str, window: &mut Window, cx: &mut App) {
    let Browse { url, done, cancel } = b;
    cx.open_url(&url);
    let form = Form::new(t!("cloud-sign-in", service = service))
        .field(form::note(t!("cloud-sign-in-help", service = service)))
        .button("copy-link", t!("cloud-copy-link"))
        // It is dropped with the dialog, too.
        .on_cancel(move |_, _| drop(cancel))
        .open(window, cx, move |_, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
            Err(String::new())
        });
    window
        .spawn(cx, async move |cx| {
            let _ = done.await;
            let _ = cx.update(|window, cx| {
                form.update(cx, |f, cx| f.dismiss(window, cx));
                window.activate_window();
            });
        })
        .detach();
}

fn answer(r: Request, c: &Connection, window: &mut Window, cx: &mut App) {
    match r {
        Request::Browse(b) => browse(b, c.protocol.name(), window, cx),
        // Needs the vault.
        Request::Keep(..) => {}
        // Closing the dialog drops the sender, which counts as a refusal.
        Request::Trust(h, tx) => {
            let host = format!("{}:{}", h.host, h.port);
            let text = match h.kind {
                HostKind::SshKey => t!("trust-key", host = host),
                HostKind::Certificate => t!("trust-certificate", host = host),
            };
            Form::new(t!("trust-title"))
                .width(620.)
                .fields([form::note(text), form::note(h.detail), form::note(h.fingerprint)])
                .button("trust", t!("trust"))
                .open(window, cx, move |_, _, _, _| {
                    let _ = tx.send(true);
                    Ok(())
                });
        }
        Request::Ask(a, tx) => {
            const KEYS: [&str; 6] = ["a0", "a1", "a2", "a3", "a4", "a5"];
            let (title, note, label) = match &a.kind {
                AskKind::Password => (t!("login"), a.target.clone(), Some(t!("password"))),
                AskKind::Passphrase(file) => {
                    (t!("login"), t!("passphrase-of", file = file.clone()), Some(t!("passphrase")))
                }
                AskKind::Interactive { title, instructions } => {
                    let t = if title.is_empty() { t!("login") } else { title.clone() };
                    (t, format!("{}\n{instructions}", a.target), None)
                }
            };
            let mut f = Form::new(title).field(form::note(note));
            if a.retry {
                f = f.field(form::note(t!("login-refused")));
            }
            let n = a.fields.len().min(KEYS.len());
            for (key, x) in KEYS.iter().zip(&a.fields) {
                let label = label.clone().unwrap_or_else(|| x.label.clone());
                f = f.field(if x.echo {
                    form::text(key, label, "")
                } else {
                    form::secret(key, label)
                });
            }
            f.button("ok", t!("ok")).open(window, cx, move |_, v, _, _| {
                let _ = tx.send(Some(KEYS[..n].iter().map(|k| Secret::new(v.text(k))).collect()));
                Ok(())
            });
        }
    }
}

impl Commander {
    pub fn connect(&mut self, c: Connection, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let request = self.begin(side);
        let beside = self.sides[1 - side].journey;
        cx.notify();
        let (tx, rx) = async_channel::unbounded();
        let asking = c.clone();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(r) = rx.recv().await {
                let done = match r {
                    Request::Keep(earlier, token, account) => {
                        let first = earlier.iter().all(Secret::is_empty);
                        this.update_here(cx, |a, window, cx| {
                            if let Err(e) = a.keep_token(&asking, &earlier, token, account) {
                                let text = t!("cloud-not-kept", error = e);
                                form::message(asking.label(), text, window, cx);
                            }
                            // The user has just signed in, and would have to
                            // do it again the next time.
                            let vault = &a.net.vault;
                            if first && vault.is_locked() && vault.exists() {
                                with_vault(a, window, cx, |_, _, _| {});
                            }
                        })
                    }
                    r => cx.update(|window, cx| answer(r, &asking, window, cx)),
                };
                if done.is_err() {
                    return;
                }
            }
        })
        .detach();
        let (conn, mut options) = (c.clone(), self.net.options.clone());
        options.signed_in = t!("cloud-signed-in");
        let work = blocking(move || uc_net::connect(&conn, &options, Arc::new(UiPrompter(tx))));
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |a, window, cx| {
                let here = a.arrived(side, request);
                match r {
                    Ok((vfs, home)) => {
                        a.net.left.remove(&vfs.id());
                        a.net.open.insert(vfs.id(), (vfs.clone(), home.clone()));
                        // Nobody needs the passwords any more.
                        a.net.connected.insert(vfs.id(), c.without_secrets());
                        if !here {
                            // The panel shows something else by now. The
                            // server is in the list of drives.
                            info(t!("connected", name = c.label()), window, cx);
                            return cx.notify();
                        }
                        a.go(side, vfs, home, Goto::Normal(None), window, cx);
                        if !c.local_dir.is_empty() && a.sides[1 - side].journey == beside {
                            a.go_local(1 - side, &c.local_dir, window, cx);
                        }
                    }
                    Err(e) if e.is_cancelled() => {}
                    Err(e) => form::message(t!("connect-failed"), e.to_string(), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// So that the user does not have to sign in the next time. While the vault
    /// is locked, it has to wait.
    pub fn keep_token(
        &mut self,
        c: &Connection,
        earlier: &[Secret],
        token: Secret,
        account: String,
    ) -> Result<(), String> {
        if self.net.vault.is_locked() {
            self.net.unsaved.push((c.clone(), earlier.to_vec(), token, account));
            return Ok(());
        }
        let same = |o: &&mut Connection| {
            o.key() == c.key()
                && (o.protocol, &o.client_id) == (c.protocol, &c.client_id)
                // Otherwise the user has signed in, or out, elsewhere.
                && earlier.contains(&o.token)
        };
        let r = self.net.vault.update(|l| {
            if let Some(o) = l.iter_mut().find(same) {
                o.token = token;
                if !account.is_empty() {
                    o.user = account;
                }
            }
            Ok::<_, String>(())
        });
        r.map_err(vault_text)?
    }

    pub fn disconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.place(self.active).0.id();
        let Some((_, at)) = self.net.open.remove(&id) else {
            return info(t!("not-connected"), window, cx);
        };
        if let Some(c) = self.net.connected.remove(&id) {
            self.net.left.insert(id.clone(), (at, c));
        }
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        // Places on this server, also inside archives on it.
        let on_it = |v: &VfsRef| way_out(v).iter().any(|v| v.id() == id);
        // Going back there would log in again.
        self.recent.retain(|(v, _)| !on_it(v));
        for side in 0..2 {
            for p in &mut self.sides[side].tabs.items {
                p.forget_places(&on_it);
                if on_it(&p.vfs) {
                    let mut n = uc_core::panel::Panel::new(
                        Arc::new(uc_io::LocalVfs),
                        VfsPath::local(&home),
                    );
                    n.sort = p.sort;
                    *p = n;
                }
            }
            self.tab_changed(side, window, cx);
        }
    }
}

// --- vault ----------------------------------------------------------------------

/// Unlock or create the vault, then go on with `then`.
pub fn with_vault(
    a: &mut Commander,
    window: &mut Window,
    cx: &mut Context<Commander>,
    then: impl FnOnce(&mut Commander, &mut Window, &mut Context<Commander>) + 'static,
) {
    if !a.net.vault.is_locked() {
        a.net.vault.touch();
        return then(a, window, cx);
    }
    let new = !a.net.vault.exists();
    if new || a.net.locked {
        return ask_password(new, window, cx, then);
    }
    // The system may show a question of its own.
    let key = with_keychain(keychain::load);
    cx.spawn_in(window, async move |this, cx| {
        let key = key.await;
        let _ = this.update_here(cx, |a, window, cx| {
            if !a.net.vault.is_locked() {
                return then(a, window, cx);
            }
            // The user may have locked it while the system was asking.
            if !a.net.locked && key.is_ok_and(|k| a.net.vault.unlock_with_key(&k).is_ok()) {
                opened(a, window, cx);
                return then(a, window, cx);
            }
            ask_password(false, window, cx, then)
        });
    })
    .detach();
}

fn ask_password(
    new: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
    then: impl FnOnce(&mut Commander, &mut Window, &mut Context<Commander>) + 'static,
) {
    let this = cx.entity();
    let then = Rc::new(RefCell::new(Some(then)));
    let mut f = Form::new(if new { t!("vault-create") } else { t!("vault-unlock") });
    if new {
        f = f.field(form::note(t!("vault-create-help")));
    }
    f = f.field(form::secret("password", t!("master-password")));
    if new {
        f = f.field(form::secret("again", t!("password-again")));
    }
    f.field(form::check("keychain", t!("vault-keychain"), false)).button("ok", t!("ok")).open(
        window,
        cx,
        move |_, v, window, cx| {
            let p = v.text("password");
            if new && (p.is_empty() || p != v.text("again")) {
                return Err(t!("passwords-differ"));
            }
            this.update(cx, |a, cx| {
                let kdf = a.net.kdf;
                let vault = &mut a.net.vault;
                if new { vault.create(&p, kdf) } else { vault.unlock(&p) }.map_err(vault_text)?;
                if v.flag("keychain") {
                    let key = vault.key_for_keychain().map_err(vault_text)?;
                    in_keychain(window, cx, move || keychain::store(&key));
                }
                a.net.locked = false;
                opened(a, window, cx);
                if let Some(f) = then.borrow_mut().take() {
                    cx.later(window, f);
                }
                Ok(())
            })
        },
    );
}

/// Not finished yet.
static IN_KEYCHAIN: AtomicUsize = AtomicUsize::new(0);

/// One after another: a key that is still being stored must not appear again
/// after it was removed.
fn with_keychain<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, VaultError> + Send + 'static,
) -> impl Future<Output = uc_core::VfsResult<T>> {
    type Work = Box<dyn FnOnce() + Send>;
    static QUEUE: LazyLock<Mutex<mpsc::Sender<Work>>> = LazyLock::new(|| {
        let (tx, rx) = mpsc::channel::<Work>();
        std::thread::spawn(move || rx.into_iter().for_each(|work| work()));
        Mutex::new(tx)
    });
    let (tx, rx) = async_channel::bounded(1);
    IN_KEYCHAIN.fetch_add(1, SeqCst);
    let work = move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        IN_KEYCHAIN.fetch_sub(1, SeqCst);
        if let Ok(r) = r {
            let _ = tx.send_blocking(r.map_err(|e| VfsError::io(vault_text(e))));
        }
    };
    let _ = QUEUE.lock().send(Box::new(work));
    async move { rx.recv().await.unwrap_or_else(|_| Err(VfsError::io("internal error"))) }
}

/// A key that was to be removed must not stay because the program has ended.
pub fn finish_keychain() {
    let start = std::time::Instant::now();
    while IN_KEYCHAIN.load(SeqCst) > 0 && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The system may ask the user, which must not stop the windows meanwhile.
fn in_keychain(
    window: &mut Window,
    cx: &mut Context<Commander>,
    f: impl FnOnce() -> Result<(), VaultError> + Send + 'static,
) {
    let work = with_keychain(f);
    cx.spawn_in(window, async move |this, cx| {
        if let Err(e) = work.await {
            let _ = this.update_here(cx, |_, window, cx| notify_error(e, window, cx));
        }
    })
    .detach();
}

/// The vault was opened.
fn opened(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    for (c, earlier, token, account) in std::mem::take(&mut a.net.unsaved) {
        if let Err(e) = a.keep_token(&c, &earlier, token, account) {
            notify_error(t!("cloud-not-kept", error = e), window, cx);
        }
    }
    start_lock_timer(window, cx);
}

fn start_lock_timer(window: &mut Window, cx: &mut Context<Commander>) {
    cx.spawn_in(window, async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(20)).await;
            let locked = this.update(cx, |a, cx| {
                a.net.vault.lock_if_idle();
                cx.notify();
                a.net.vault.is_locked()
            });
            if locked.unwrap_or(true) {
                return;
            }
        }
    })
    .detach();
}

// --- manager window ----------------------------------------------------------------

pub fn open(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    with_vault(a, window, cx, |_, _, cx| {
        let app = cx.entity();
        crate::tool_window(&t!("cmd-connections"), 720., 520., cx, move |window, cx| {
            cx.new(|cx| Manager::new(app, window, cx))
        });
    });
}

/// Folders that a connection is in, from the top.
fn levels(c: &Connection) -> Vec<String> {
    c.folder.split('/').filter(|s| !s.is_empty()).map(Into::into).collect()
}

struct Manager {
    app: Entity<Commander>,
    filter: Entity<InputState>,
    /// Key of the selected connection.
    selected: Option<(String, String)>,
    closed: std::collections::HashSet<String>,
    scroll: ScrollHandle,
    /// The selected one is to be scrolled to.
    reveal: bool,
    _subs: Vec<Subscription>,
}

impl Manager {
    fn new(app: Entity<Commander>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("filter")));
        filter.read(cx).focus_handle(cx).focus(window, cx);
        let subs = vec![
            cx.listen(&filter, window, |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    this.selected = this.list(cx).first().map(|c| c.key());
                    this.reveal = true;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.connect(window, cx),
                _ => {}
            }),
            cx.observe(&app, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            app,
            filter,
            selected: None,
            closed: Default::default(),
            scroll: ScrollHandle::new(),
            reveal: false,
            _subs: subs,
        };
        this.selected = this.list(cx).first().map(|c| c.key());
        this
    }

    /// Matching connections, folder by folder.
    fn list(&self, cx: &App) -> Vec<Connection> {
        let wanted = uc_core::text::fold(&self.filter.read(cx).value());
        let a = self.app.read(cx);
        let mut v: Vec<_> = a
            .net
            .vault
            .connections()
            .unwrap_or_default()
            .iter()
            .filter(|c| {
                let all = format!("{}/{} {} {}", c.folder, c.name, c.host, c.user);
                uc_core::text::fold(&all).contains(&wanted)
            })
            .cloned()
            .collect();
        v.sort_by_cached_key(|c| {
            // Each level for itself: a space comes before a slash.
            let folder = c.folder.split('/').map(uc_core::natural::NaturalKey::new);
            (folder.collect::<Vec<_>>(), uc_core::natural::NaturalKey::new(&c.name))
        });
        v
    }

    fn current(&self, cx: &App) -> Option<Connection> {
        self.list(cx).into_iter().find(|c| Some(c.key()) == self.selected)
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.current(cx) {
            in_main(&self.app, cx, move |a, w, cx| {
                w.activate_window();
                a.net.vault.touch();
                a.connect(c, w, cx);
            });
            window.remove_window();
        }
    }

    /// In a folder that is closed, unless the list is filtered.
    fn is_hidden(&self, folder: &[String], cx: &App) -> bool {
        self.filter.read(cx).value().is_empty()
            && (1..=folder.len()).any(|k| self.closed.contains(&folder[..k].join("/")))
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let mut l = self.list(cx);
        l.retain(|c| Some(c.key()) == self.selected || !self.is_hidden(&levels(c), cx));
        let i = l.iter().position(|c| Some(c.key()) == self.selected).unwrap_or(0);
        if let Some(c) = l.get(i.saturating_add_signed(delta).min(l.len().saturating_sub(1))) {
            (self.selected, self.reveal) = (Some(c.key()), true);
            cx.notify();
        }
    }

    fn edit(
        &mut self,
        old: Option<Connection>,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let app = self.app.clone();
        let replaces = old.clone().filter(|_| !copy);
        let folder = self.current(cx).map(|c| c.folder).unwrap_or_default();
        let passive = app.read(cx).config.net.passive;
        let mut c = old.unwrap_or_else(|| Connection { folder, passive, ..Default::default() });
        if copy {
            c.name = format!("{} (2)", c.name);
        }
        let this = cx.entity();
        connection_form(&c).open(window, cx, move |_, v, _, cx| {
            let n = read_connection(&c, v)?;
            let key = n.key();
            app.update(cx, |a, cx| {
                a.net.vault.update(|l| {
                    let own = replaces.as_ref().is_some_and(|r| r.key() == key);
                    if !own && l.iter().any(|o| o.key() == key) {
                        return Err(t!("connection-exists"));
                    }
                    match &replaces {
                        // An import or another form may have been faster.
                        Some(r) => match l.iter_mut().find(|o| *o == r) {
                            Some(o) => *o = n,
                            None => return Err(t!("connection-changed")),
                        },
                        None => l.push(n),
                    }
                    cx.notify();
                    Ok(())
                })
            })
            .map_err(vault_text)??;
            this.update(cx, |m, cx| {
                m.selected = Some(key);
                cx.notify();
            });
            Ok(())
        });
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.current(cx) else { return };
        let app = self.app.clone();
        Form::new(t!("cmd-delete"))
            .field(form::note(t!("connection-delete", name = c.name.clone())))
            .danger("ok", t!("delete"))
            .open(window, cx, move |_, _, _, cx| {
                app.update(cx, |a, cx| {
                    cx.notify();
                    a.net
                        .vault
                        .update(|l| match l.iter().position(|o| *o == c) {
                            Some(i) => {
                                l.remove(i);
                                Ok(())
                            }
                            None => Err(t!("connection-changed")),
                        })
                        .map_err(vault_text)?
                })
            });
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = self.app.clone();
        let folder = self.current(cx).map(|c| c.folder).filter(|f| !f.is_empty());
        let home = std::env::home_dir().unwrap_or_default().join("connections.ucvault");
        let mut scopes = vec![t!("export-all")];
        scopes.extend(folder.iter().map(|f| t!("export-folder", name = f.clone())));
        Form::new(t!("export"))
            .field(form::text("file", t!("file"), home.to_string_lossy()))
            .field(form::choice("scope", t!("export-what"), scopes, 0))
            .field(form::choice(
                "mode",
                t!("export-mode"),
                vec![t!("export-encrypted"), t!("export-plain")],
                0,
            ))
            .field(form::secret("password", t!("export-password")))
            .field(form::secret("again", t!("password-again")))
            .button("ok", t!("export"))
            .open(window, cx, move |_, v, window, cx| {
                let list: Vec<_> = app
                    .read(cx)
                    .net
                    .vault
                    .connections()
                    .map_err(vault_text)?
                    .iter()
                    .filter(|c| {
                        v.index("scope") == 0
                            || folder.as_ref().is_some_and(|f| {
                                c.folder == *f || c.folder.starts_with(&format!("{f}/"))
                            })
                    })
                    .cloned()
                    .collect();
                let data = if v.index("mode") == 0 {
                    let p = v.text("password");
                    if p.is_empty() || p != v.text("again") {
                        return Err(t!("passwords-differ"));
                    }
                    uc_vault::export_encrypted(&list, &p, app.read(cx).net.kdf)
                        .map_err(vault_text)?
                } else {
                    uc_vault::export_plain(&list)
                };
                write_new(&expand_home(&v.text("file")), &data).map_err(|e| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => t!("file-exists"),
                    _ => e.to_string(),
                })?;
                info(t!("exported", count = list.len() as i64), window, cx);
                Ok(())
            });
    }

    fn change_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = self.app.clone();
        Form::new(t!("change-password"))
            .field(form::secret("password", t!("master-password")))
            .field(form::secret("again", t!("password-again")))
            .button("ok", t!("ok"))
            .open(window, cx, move |_, v, _, cx| {
                let p = v.text("password");
                if p.is_empty() || p != v.text("again") {
                    return Err(t!("passwords-differ"));
                }
                app.update(cx, |a, _| a.net.vault.change_password(&p)).map_err(vault_text)?;
                // The stored key opens nothing any more.
                in_main(&app, cx, |_, window, cx| in_keychain(window, cx, keychain::forget));
                Ok(())
            });
    }

    fn lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Without this the next start would unlock it again without a question.
        in_main(&self.app, cx, |_, window, cx| in_keychain(window, cx, keychain::forget));
        self.app.update(cx, |a, _| {
            a.net.locked = true;
            a.net.vault.lock()
        });
        window.remove_window();
    }
}

fn connection_form(c: &Connection) -> Form {
    let jump = c.jump.clone().unwrap_or_default();
    let proxy = c.proxy.clone().unwrap_or_default();
    let proxies = vec![t!("proxy-none"), "SOCKS5".into(), "HTTP".into()];
    let proxy_kind = c.proxy.as_ref().map_or(0, |p| p.kind as usize + 1);
    let protocols = Protocol::ALL.iter().map(|p| p.name().to_string()).collect();
    let protocol = Protocol::ALL.iter().position(|p| *p == c.protocol).unwrap_or(0);
    let keep = |s: &Secret| {
        if s.is_empty() { String::new() } else { format!(" ({})", t!("unchanged-if-empty")) }
    };
    let port = |p: u16| if p == 0 { String::new() } else { p.to_string() };
    let guide = |place| form::link(t!("cloud-guide"), move |w, cx| open_manual(place, w, cx));
    let signed_in = !c.token.is_empty();
    let protocol_of = |v: &Values| Protocol::ALL[v.index("protocol")];
    Form::new(t!("connection"))
        .width(620.)
        .fields([
            form::text("name", t!("connection-name"), &c.name),
            form::text("folder", t!("connection-folder"), &c.folder),
            form::list("protocol", t!("protocol"), protocols, protocol),
        ])
        .when(
            move |v| !protocol_of(v).is_cloud(),
            [form::text("host", t!("host"), &c.host), form::text("port", t!("port"), port(c.port))],
        )
        .when(move |v| protocol_of(v).is_cloud(), [form::note(t!("cloud-note"))])
        .when(
            move |v| protocol_of(v) == Protocol::GoogleDrive,
            [guide("google-drive"), form::text("google-id", t!("cloud-client-id"), &c.client_id)],
        )
        .when(
            move |v| protocol_of(v) == Protocol::GoogleDrive,
            [form::secret("client-secret", t!("cloud-client-secret") + &keep(&c.client_secret))],
        )
        .when(
            move |v| protocol_of(v) == Protocol::OneDrive,
            [
                guide("onedrive"),
                form::text("microsoft-id", t!("cloud-client-id"), &c.client_id),
                form::text("tenant", t!("cloud-tenant"), &c.location),
            ],
        )
        .when(
            move |v| signed_in && protocol_of(v).is_cloud(),
            [form::check("sign-out", t!("cloud-sign-out"), false)],
        )
        .when(
            move |v| protocol_of(v).is_webdav(),
            [form::text("dav-path", t!("dav-path"), &c.location)],
        )
        .when(
            move |v| protocol_of(v).is_s3(),
            [
                form::text("bucket", t!("s3-bucket"), &c.location),
                form::text("region", t!("s3-region"), &c.region),
                form::check("bucket-in-host", t!("s3-bucket-in-host"), c.bucket_in_host),
                form::note(t!("s3-keys")),
            ],
        )
        .when(
            move |v| !protocol_of(v).is_cloud(),
            [
                form::text("user", t!("user"), &c.user),
                form::secret("password", t!("password") + &keep(&c.password)),
                form::check("no-password", t!("no-password"), false),
            ],
        )
        .when(
            move |v| protocol_of(v).is_ssh(),
            [
                form::file("key", t!("key-file"), &c.key_file),
                form::secret("passphrase", t!("passphrase") + &keep(&c.passphrase)),
                form::check("agent", t!("use-agent"), c.use_agent),
            ],
        )
        .fields([
            form::text("remote", t!("remote-dir"), &c.remote_dir),
            form::folder("local", t!("local-dir"), &c.local_dir),
        ])
        .when(
            move |v| protocol_of(v).is_ftp(),
            [
                form::check("passive", t!("ftp-passive"), c.passive),
                form::check("ascii", t!("ftp-ascii"), c.ascii),
            ],
        )
        .when(
            // Other protocols refuse to go around it, so it must not be hidden.
            move |v| {
                let p = protocol_of(v);
                p.is_ssh() || p.is_ftp() || !v.text("jump").is_empty()
            },
            [
                form::text("jump", t!("jump-host"), jump.address()),
                form::file("jump-key", t!("jump-key"), jump.key_file),
            ],
        )
        .when(
            move |v| protocol_of(v).is_tls(),
            [
                form::file("certificate", t!("tls-certificate"), &c.certificate),
                form::secret("certificate-pass", t!("tls-passphrase") + &keep(&c.passphrase)),
            ],
        )
        .field(form::list("proxy", t!("proxy"), proxies, proxy_kind))
        .when(
            |v| v.index("proxy") > 0,
            [
                form::text("proxy-address", t!("proxy-address"), proxy.address()),
                form::text("proxy-user", t!("proxy-user"), &proxy.user),
                form::secret("proxy-password", t!("proxy-password") + &keep(&proxy.password)),
            ],
        )
        .button("ok", t!("save"))
}

/// `host:port`, `[::1]:22`. Without a port it is 0.
fn read_address(s: &str) -> Result<(String, u16), String> {
    // A bare IPv6 address has colons but no port.
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.ends_with(']') => {
            (h, if p.is_empty() { 0 } else { p.parse().map_err(|_| t!("invalid-port"))? })
        }
        _ => (s, 0),
    };
    Ok((host.trim_matches(['[', ']']).into(), port))
}

fn read_proxy(old: &Connection, v: &Values) -> Result<Option<Proxy>, String> {
    let kind = match v.index("proxy") {
        0 => return Ok(None),
        1 => ProxyKind::Socks5,
        _ => ProxyKind::Http,
    };
    let (host, port) = read_address(v.text("proxy-address").trim())?;
    if host.is_empty() {
        return Err(t!("host-missing"));
    }
    let user = v.text("proxy-user").trim().to_string();
    let mut p = Proxy { kind, host, port, user, password: Secret::new(v.text("proxy-password")) };
    let server = |p: &Proxy| (p.kind, p.host.clone(), p.port(), p.user.clone());
    // The password is for this proxy only.
    if let Some(o) = old.proxy.as_ref().filter(|o| p.password.is_empty() && server(o) == server(&p))
    {
        p.password = o.password.clone();
    }
    Ok(Some(p))
}

fn read_cloud(old: &Connection, protocol: Protocol, v: &Values) -> Result<Connection, String> {
    let text = |k: &str| v.text(k).trim().to_string();
    let google = protocol == Protocol::GoogleDrive;
    let mut c = Connection {
        folder: text("folder").trim_matches('/').into(),
        name: text("name"),
        protocol,
        client_id: text(if google { "google-id" } else { "microsoft-id" }),
        location: if google { String::new() } else { text("tenant") },
        remote_dir: text("remote"),
        local_dir: text("local"),
        speed_limit: old.speed_limit,
        proxy: read_proxy(old, v)?,
        ..Default::default()
    };
    if c.client_id.is_empty() {
        return Err(t!("cloud-client-missing"));
    }
    if !text("jump").is_empty() {
        return Err(t!("cloud-no-jump"));
    }
    if c.name.is_empty() {
        c.name = protocol.name().into();
    }
    // Both belong to this client only, and the token to one account.
    if (old.protocol, &old.client_id) == (protocol, &c.client_id) {
        c.client_secret = old.client_secret.clone();
        if !v.flag("sign-out") && old.location == c.location {
            (c.token, c.user) = (old.token.clone(), old.user.clone());
        }
    }
    if google && !text("client-secret").is_empty() {
        c.client_secret = Secret::new(text("client-secret"));
    }
    Ok(c)
}

fn read_connection(old: &Connection, v: &Values) -> Result<Connection, String> {
    let text = |k: &str| v.text(k).trim().to_string();
    let port = |s: &str| {
        if s.is_empty() { Ok(0) } else { s.parse::<u16>().map_err(|_| t!("invalid-port")) }
    };
    let secret = |k: &str, old: &Secret| match v.text(k) {
        s if s.is_empty() => old.clone(),
        s => Secret::new(s),
    };
    let protocol = Protocol::ALL[v.index("protocol")];
    if protocol.is_cloud() {
        return read_cloud(old, protocol, v);
    }
    let host = text("host");
    if host.is_empty() {
        return Err(t!("host-missing"));
    }
    let mut c = Connection {
        folder: text("folder").trim_matches('/').into(),
        name: text("name"),
        protocol,
        port: port(&text("port"))?,
        user: text("user"),
        password: secret("password", &old.password),
        key_file: text("key"),
        passphrase: secret("passphrase", &old.passphrase),
        use_agent: v.flag("agent"),
        remote_dir: text("remote"),
        local_dir: text("local"),
        passive: v.flag("passive"),
        ascii: v.flag("ascii"),
        location: text(if protocol.is_s3() { "bucket" } else { "dav-path" }),
        region: text("region"),
        bucket_in_host: v.flag("bucket-in-host"),
        client_id: String::new(),
        client_secret: Secret::default(),
        token: Secret::default(),
        proxy: read_proxy(old, v)?,
        certificate: String::new(),
        ..old.clone()
    };
    if protocol.is_tls() {
        c.certificate = text("certificate");
        c.passphrase = secret("certificate-pass", &old.passphrase);
    }
    if !(protocol.is_s3() || protocol.is_webdav()) {
        c.location.clear();
    }
    c.set_address(&host);
    if c.host.is_empty() {
        return Err(t!("host-missing"));
    }
    if c.name.is_empty() {
        c.name = c.host.clone();
    }
    let j = text("jump");
    c.jump = if j.is_empty() {
        None
    } else {
        let (user, rest) = j.rsplit_once('@').unwrap_or(("", &j));
        let (host, p) = read_address(rest)?;
        let mut n = old.jump.clone().unwrap_or_default();
        n.user = user.into();
        n.host = host;
        n.port = p;
        n.key_file = text("jump-key");
        // Port 0 may mean another one than 22 by the SSH configuration.
        let server = |j: &Jump| (j.host.clone(), j.port, j.user.clone());
        if old.jump.as_ref().is_some_and(|o| server(o) != server(&n)) {
            n.password = Secret::default();
        }
        Some(n)
    };
    // A password is for one server only.
    if v.text("password").is_empty() && c.server() != old.server() {
        c.password = Secret::default();
    }
    Ok(if v.flag("no-password") { c.without_secrets() } else { c })
}

impl Render for Manager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        if self.app.read(cx).net.vault.is_locked() {
            window.defer(cx, |w, _| w.remove_window());
        }
        let list = self.list(cx);
        let button = |id: &'static str, label: String| Button::new(id).small().label(label);
        let has = self.selected.is_some();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut open: Vec<String> = Vec::new();
        for x in &list {
            let path = levels(x);
            let same = open.iter().zip(&path).take_while(|(a, b)| a == b).count();
            let hidden = |n: usize| self.is_hidden(&path[..n], cx);
            for depth in same..path.len() {
                if hidden(depth) {
                    break;
                }
                let full = path[..=depth].join("/");
                let shut = self.closed.contains(&full);
                rows.push(
                    h_flex()
                        .id(SharedString::from(format!("folder-{full}")))
                        .pl(px(8. + 16. * depth as f32))
                        .h(px(24.))
                        .gap_1()
                        .cursor_pointer()
                        .child(
                            Icon::from(if shut {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(12.)),
                        )
                        .child(Icon::from(IconName::Folder).size(px(14.)))
                        .child(path[depth].clone())
                        .on_click(cx.listener(move |m, _, _, cx| {
                            if !m.closed.remove(&full) {
                                m.closed.insert(full.clone());
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            open = path.clone();
            if hidden(path.len()) {
                continue;
            }
            let key = x.key();
            let on = self.selected.as_ref() == Some(&key);
            if on && std::mem::take(&mut self.reveal) {
                self.scroll.scroll_to_item(rows.len());
            }
            rows.push(
                h_flex()
                    .id(SharedString::from(format!("connection-{}/{}", key.0, key.1)))
                    .pl(px(8. + 16. * path.len() as f32))
                    .h(px(24.))
                    .gap_2()
                    .cursor_pointer()
                    .when(on, |d| d.bg(c.cursor).text_color(c.cursor_text))
                    .child(Icon::from(IconName::Server).size(px(14.)))
                    .child(div().flex_1().truncate().child(x.name.clone()))
                    .child(div().pr_2().text_color(c.dim).child(x.label()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |m, e: &MouseDownEvent, window, cx| {
                            m.selected = Some(key.clone());
                            cx.notify();
                            if e.click_count == 2 {
                                m.connect(window, cx);
                            }
                        }),
                    )
                    .into_any_element(),
            );
        }
        v_flex()
            .id("connections")
            .size_full()
            .bg(c.bar)
            .text_color(c.text)
            .on_key_down(cx.listener(|m, e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "down" => m.step(1, cx),
                    "up" => m.step(-1, cx),
                    _ => {}
                }
            }))
            .child(div().p_2().child(Input::new(&self.filter).id("filter").small()))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(
                        v_flex()
                            .id("list")
                            .flex_1()
                            .h_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .bg(c.panel)
                            .border_1()
                            .border_color(c.border)
                            .when(rows.is_empty(), |d| {
                                d.child(div().p_4().text_color(c.dim).child(t!("no-connections")))
                            })
                            .children(rows),
                    )
                    .child(
                        v_flex()
                            .w(px(170.))
                            .p_2()
                            .gap_2()
                            .child(
                                button("connect", t!("connect"))
                                    .primary()
                                    .disabled(!has)
                                    .on_click(cx.listener(|m, _, w, cx| m.connect(w, cx))),
                            )
                            .child(
                                button("new", t!("connection-new")).on_click(
                                    cx.listener(|m, _, w, cx| m.edit(None, false, w, cx)),
                                ),
                            )
                            .child(button("edit", t!("connection-edit")).disabled(!has).on_click(
                                cx.listener(|m, _, w, cx| {
                                    let c = m.current(cx);
                                    if c.is_some() {
                                        m.edit(c, false, w, cx);
                                    }
                                }),
                            ))
                            .child(button("copy", t!("connection-copy")).disabled(!has).on_click(
                                cx.listener(|m, _, w, cx| {
                                    let c = m.current(cx);
                                    if c.is_some() {
                                        m.edit(c, true, w, cx);
                                    }
                                }),
                            ))
                            .child(
                                button("delete", t!("delete"))
                                    .disabled(!has)
                                    .on_click(cx.listener(|m, _, w, cx| m.delete(w, cx))),
                            )
                            .child(button("import", t!("cmd-import")).on_click(
                                cx.listener(|m, _, w, cx| import_form(m.app.clone(), w, cx)),
                            ))
                            .child(
                                button("export", t!("export"))
                                    .on_click(cx.listener(|m, _, w, cx| m.export(w, cx))),
                            )
                            .child(
                                button("change-password", t!("change-password"))
                                    .on_click(cx.listener(|m, _, w, cx| m.change_password(w, cx))),
                            )
                            .child(
                                button("lock", t!("vault-lock"))
                                    .on_click(cx.listener(|m, _, w, cx| m.lock(w, cx))),
                            ),
                    ),
            )
    }
}

// --- import ---------------------------------------------------------------------------

pub fn import(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    with_vault(a, window, cx, |_, window, cx| import_form(cx.entity(), window, cx));
}

/// Files that are where the other programs leave them.
fn known_files() -> Vec<PathBuf> {
    let Some(data) = std::env::var_os("APPDATA").map(PathBuf::from) else { return Vec::new() };
    ["GHISLER/wcx_ftp.ini", "GHISLER/wincmd.ini", "WinSCP.ini"]
        .iter()
        .map(|f| data.join(f))
        .filter(|f| f.exists())
        .collect()
}

fn import_form(app: Entity<Commander>, window: &mut Window, cx: &mut App) {
    let first = known_files().first().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    Form::new(t!("cmd-import"))
        .width(620.)
        .field(form::note(t!("import-help")))
        .field(form::file("file", t!("file"), first))
        .field(form::secret("password", t!("import-password")))
        .button("next", t!("next"))
        .open(window, cx, move |_, v, window, cx| {
            let file = expand_home(v.text("file").trim());
            let password = Some(v.text("password")).filter(|p| !p.is_empty());
            // The disk may be one of a server that does not answer.
            let work = blocking(move || {
                let data = std::fs::read(&file)
                    .map_err(|e| VfsError::io(format!("{}: {e}", file.display())))?;
                Ok(read_import(&file, &data, password.as_deref()))
            });
            let app = app.clone();
            window
                .spawn(cx, async move |cx| {
                    let r = work.await.map_err(|e| e.to_string()).flatten();
                    let _ = cx.update(|window, cx| match r {
                        Ok(found) => import_preview(app, found, window, cx),
                        Err(e) => form::message(t!("cmd-import"), e, window, cx),
                    });
                })
                .detach();
            Ok(())
        });
}

#[derive(Default)]
struct Found {
    connections: Vec<Connection>,
    hotlist: Vec<uc_core::config::HotDir>,
    warnings: Vec<String>,
}

fn read_import(file: &Path, data: &[u8], password: Option<&str>) -> Result<Found, String> {
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let mut f = Found::default();
    if name.ends_with(".ucvault") || name.ends_with(".json") {
        f.connections = uc_vault::import(data, password).map_err(|e| match e {
            // This is not about the connections of the user.
            VaultError::Locked => t!("import-no-password"),
            e => vault_text(e),
        })?;
    } else if name.contains("winscp") || name.ends_with(".reg") {
        let i = uc_import::winscp(data, password).map_err(|_| t!("import-wrong-master"))?;
        (f.connections, f.warnings) = (i.connections, i.warnings);
    } else {
        // Both files of Total Commander may be renamed, so look for both.
        let i =
            uc_import::total_commander(data, password).map_err(|_| t!("import-wrong-master"))?;
        let (hot, warnings) = uc_import::hotlist(data);
        (f.connections, f.warnings, f.hotlist) = (i.connections, i.warnings, hot);
        f.warnings.extend(warnings);
    }
    if f.connections.is_empty() && f.hotlist.is_empty() {
        return Err(t!("import-nothing"));
    }
    Ok(f)
}

fn import_preview(app: Entity<Commander>, found: Found, window: &mut Window, cx: &mut App) {
    let mut lines: Vec<String> = found
        .connections
        .iter()
        .map(|c| {
            format!("{}  {}", [&c.folder[..], &c.name].join("/").trim_start_matches('/'), c.label())
        })
        .chain(found.hotlist.iter().map(|h| format!("★ {}  {}", h.name, h.path)))
        .collect();
    let n = lines.len();
    lines.truncate(25);
    if n > 25 {
        lines.push(t!("and-more", count = n as i64 - 25));
    }
    let mut f = Form::new(t!("import-preview"))
        .width(680.)
        .field(form::note(t!(
            "import-found",
            connections = found.connections.len() as i64,
            dirs = found.hotlist.len() as i64
        )))
        .field(form::note(lines.join("\n")));
    if !found.warnings.is_empty() {
        f = f.field(form::note(format!("{}\n{}", t!("warnings"), found.warnings.join("\n"))));
    }
    f.field(form::choice(
        "duplicates",
        t!("import-duplicates"),
        vec![t!("skip"), t!("overwrite"), t!("rename")],
        0,
    ))
    .button("ok", t!("cmd-import"))
    .open(window, cx, move |_, v, window, cx| {
        let mode =
            [OnDuplicate::Skip, OnDuplicate::Replace, OnDuplicate::Rename][v.index("duplicates")];
        let new = found.connections.clone();
        let dirs = found.hotlist.clone();
        let (added, skipped) = app.update(cx, |a, cx| {
            cx.notify();
            let r = if new.is_empty() {
                (0, 0)
            } else {
                a.net
                    .vault
                    .update(|l| Ok::<_, String>(uc_import::merge(l, new, mode)))
                    .map_err(vault_text)??
            };
            let before = a.config.hotlist.len();
            for d in dirs {
                if !a.config.hotlist.contains(&d) {
                    a.config.hotlist.push(d);
                }
            }
            // Only what is stored counts.
            let hot = a.config.hotlist.len() - before;
            let hot = if hot > 0 && a.save_config(window, cx) { hot } else { 0 };
            Ok::<_, String>((r.0 + hot, r.1))
        })?;
        form::message(
            t!("cmd-import"),
            t!("import-done", added = added as i64, skipped = skipped as i64),
            window,
            cx,
        );
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn passwords_stay_with_their_server() {
        let jump = Jump {
            host: "gate".into(),
            port: 22,
            password: Secret::new("j"),
            ..Default::default()
        };
        let old = Connection {
            host: "h".into(),
            password: Secret::new("p"),
            jump: Some(jump),
            ..Default::default()
        };
        let kept = |host: &str, port: &str, jump: &str| {
            let v = Values::of(&[("host", host), ("port", port), ("jump", jump)]);
            let c = read_connection(&old, &v).unwrap();
            (!c.password.is_empty(), !c.jump.unwrap().password.is_empty())
        };
        assert_eq!(kept("h", "", "gate:22"), (true, true));
        assert_eq!(kept("other", "", "gate:22"), (false, true));
        assert_eq!(kept("h", "23", "gate:22"), (false, true));
        // Behind another gate `h` is another server.
        assert_eq!(kept("h", "", "gate:23"), (false, false));
        assert_eq!(kept("h", "", "me@gate:22"), (true, false));
    }

    #[test]
    fn addresses_of_gates() {
        let ok = |s: &str| read_address(s).unwrap();
        assert_eq!(ok("gate"), ("gate".into(), 0));
        assert_eq!(ok("gate:1080"), ("gate".into(), 1080));
        assert_eq!(ok("gate:"), ("gate".into(), 0));
        assert_eq!(ok("::1"), ("::1".into(), 0));
        assert_eq!(ok("[::1]:22"), ("::1".into(), 22));
        assert!(read_address("gate:x").is_err());
    }

    #[test]
    fn passwords_stay_with_their_proxy() {
        let proxy = Proxy {
            host: "p".into(),
            user: "me".into(),
            password: Secret::new("s"),
            ..Default::default()
        };
        let old = Connection {
            host: "h".into(),
            password: Secret::new("p"),
            proxy: Some(proxy),
            ..Default::default()
        };
        let read = |address: &str, user: &str, kind: usize| {
            let mut v =
                Values::of(&[("host", "h"), ("proxy-address", address), ("proxy-user", user)]);
            v.index.insert("proxy", kind);
            read_connection(&old, &v)
        };
        let kept = |a, u, k| !read(a, u, k).unwrap().proxy.unwrap().password.is_empty();
        assert!(kept("p", "me", 1) && kept("p:1080", "me", 1));
        assert!(!kept("p", "me", 2) && !kept("q", "me", 1) && !kept("p", "you", 1));
        assert!(read("p", "me", 0).unwrap().proxy.is_none());
        assert!(read("", "me", 1).is_err());
        let own = |a, k| !read(a, "me", k).unwrap().password.is_empty();
        assert!(own("p", 1) && !own("q", 1) && !own("p", 0));
    }

    #[test]
    fn tokens_stay_with_their_client() {
        let old = Connection {
            protocol: Protocol::GoogleDrive,
            client_id: "one".into(),
            client_secret: Secret::new("s"),
            token: Secret::new("t"),
            user: "joe".into(),
            ..Default::default()
        };
        let read = |p, fields: &[(&'static str, &str)]| {
            read_cloud(&old, p, &Values::of(fields)).map(|c| {
                (c.client_secret.expose().to_string(), c.token.expose().to_string(), c.user)
            })
        };
        let of = |a: &str, b: &str, c: &str| Ok((a.to_string(), b.to_string(), c.to_string()));
        let google = Protocol::GoogleDrive;
        assert_eq!(read(google, &[("google-id", " one ")]), of("s", "t", "joe"));
        let new = [("google-id", "one"), ("client-secret", "n")];
        assert_eq!(read(google, &new), of("n", "t", "joe"));
        assert_eq!(read(google, &[("google-id", "two")]), of("", "", ""));
        assert_eq!(read(Protocol::OneDrive, &[("microsoft-id", "one")]), of("", "", ""));
        assert_eq!(read(google, &[]), Err(t!("cloud-client-missing")));
        let gate = [("google-id", "one"), ("jump", "gate")];
        assert_eq!(read(google, &gate), Err(t!("cloud-no-jump")));
    }

    #[test]
    fn finds_the_kind_of_a_file() {
        let tc = b"[connections]\n1=web\n[web]\nhost=ftp.example.com\nusername=me\n";
        let f = read_import(Path::new("wcx_ftp.ini"), tc, None).unwrap();
        assert_eq!(f.connections[0].host, "ftp.example.com");
        assert!(f.warnings.is_empty());
        let proxied = [&tc[..], b"proxy=work\n"].concat();
        let f = read_import(Path::new("wcx_ftp.ini"), &proxied, None).unwrap();
        assert_eq!(f.warnings, [t!("import-w-proxy", name = "web")]);
        let hot = b"[DirMenu]\nmenu1=Work\ncmd1=cd /work\n";
        let f = read_import(Path::new("wincmd.ini"), hot, None).unwrap();
        assert_eq!(f.hotlist[0].path, "/work");
        let list = [Connection { name: "x".into(), host: "h".into(), ..Default::default() }];
        let f = read_import(Path::new("a.ucvault"), &uc_vault::export_plain(&list), None).unwrap();
        assert_eq!(f.connections[0].host, "h");
        assert!(read_import(Path::new("a.ini"), b"nothing", None).is_err());
        let ws = format!(
            "[Configuration\\Security]\nUseMasterPassword=1\nMasterPasswordVerifier={}\n\
             [Sessions\\a]\nHostName=h\n",
            "00".repeat(42)
        );
        let e = read_import(Path::new("WinSCP.ini"), ws.as_bytes(), Some("no")).err();
        assert_eq!(e, Some(t!("import-wrong-master")));
        assert!(read_import(Path::new("WinSCP.ini"), ws.as_bytes(), None).is_ok());
    }

    /// Whatever was asked for last decides, and the program waits for it.
    #[test]
    fn work_with_the_keychain_keeps_its_order() {
        let done = Arc::new(Mutex::new(Vec::new()));
        for i in 0..5 {
            let done = done.clone();
            drop(with_keychain(move || {
                std::thread::sleep(Duration::from_millis(20 - 4 * i));
                done.lock().push(i);
                Ok(())
            }));
        }
        finish_keychain();
        assert_eq!(*done.lock(), [0, 1, 2, 3, 4]);
    }
}
