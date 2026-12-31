//! SSH sessions: host keys, authentication, jump hosts, reconnecting.

use crate::{
    Ask, AskKind, Field, HostCheck, HostKind, NetOptions, Prompter, block,
    known_hosts::{self, Verdict},
    ssh_config::{self, expand_home, parse_hop},
    way,
};
use parking_lot::Mutex;
use russh::{
    Disconnect, MethodKind, MethodSet,
    client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse as Interactive},
    keys::{
        Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyBase64,
        agent::{AgentIdentity, client::AgentClient},
    },
};
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};
use uc_core::{VfsError, VfsErrorKind as Kind, VfsResult};
use uc_vault::{Connection, Protocol, Proxy, Secret};

/// Error type of the russh callbacks.
#[derive(Debug)]
pub(crate) struct Error(pub VfsError);

/// Servers give up after six attempts.
const KEYS: usize = 5;

impl From<russh::Error> for Error {
    fn from(e: russh::Error) -> Self {
        Self(match e {
            russh::Error::IO(e) => {
                let mut v = VfsError::from(e);
                if v.kind == Kind::Io {
                    v.kind = Kind::Connection;
                }
                v
            }
            e => VfsError::new(Kind::Connection, format!("SSH: {e}")),
        })
    }
}

pub(crate) fn ssh_err(e: russh::Error) -> VfsError {
    Error::from(e).0
}

/// One server of the chain with everything needed to log in.
#[derive(Debug, Clone)]
struct Target {
    host: String,
    port: u16,
    user: String,
    password: Secret,
    passphrase: Secret,
    /// Chosen by the user: tried first, and problems are reported.
    key: Option<PathBuf>,
    identity_files: Vec<PathBuf>,
    use_agent: bool,
    identities_only: bool,
    agent: Option<String>,
}

fn default_user() -> String {
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
}

/// Resolve `name` through the SSH configuration, followed by its jump hosts
/// (first element is contacted first).
fn chain(c: &Connection, o: &NetOptions) -> VfsResult<Vec<Target>> {
    let secret = |t: &mut Target| {
        t.password = c.password.clone();
        t.passphrase = c.passphrase.clone();
    };
    let mut out = Vec::new();
    let mut last = resolve(&c.host, &c.user, c.port, &c.key_file, c.use_agent, o)?;
    secret(&mut last.0);
    let hops = match &c.jump {
        // Connecting directly is not what the user has asked for.
        Some(j) if j.host.is_empty() => {
            return Err(VfsError::new(Kind::InvalidInput, "the jump host has no address"));
        }
        Some(j) => {
            let (mut t, more) = resolve(&j.host, &j.user, j.port, &j.key_file, c.use_agent, o)?;
            t.password = j.password.clone();
            t.passphrase = c.passphrase.clone();
            hops(&more, c, o, 0, &mut out)?;
            out.push(t);
            Vec::new()
        }
        None => last.1,
    };
    self::hops(&hops, c, o, 0, &mut out)?;
    out.push(last.0);
    Ok(out)
}

fn hops(
    list: &[String],
    c: &Connection,
    o: &NetOptions,
    depth: u32,
    out: &mut Vec<Target>,
) -> VfsResult<()> {
    if depth > 8 {
        return Err(VfsError::new(Kind::InvalidInput, "ProxyJump refers to itself"));
    }
    for (i, h) in list.iter().enumerate() {
        let (user, host, port) = parse_hop(h);
        let user = user.unwrap_or_default();
        let (t, more) = resolve(&host, &user, port.unwrap_or(0), "", c.use_agent, o)?;
        // The way to the first hop only; the others are reached through it.
        if i == 0 {
            hops(&more, c, o, depth + 1, out)?;
        }
        out.push(t);
    }
    Ok(())
}

fn resolve(
    host: &str,
    user: &str,
    port: u16,
    key: &str,
    use_agent: bool,
    o: &NetOptions,
) -> VfsResult<(Target, Vec<String>)> {
    let login = |configured: Option<&str>| match (user, configured) {
        ("", Some(u)) => u.to_string(),
        ("", None) => default_user(),
        (u, _) => u.to_string(),
    };
    let cfg =
        o.ssh_config.as_ref().map(|f| ssh_config::lookup(f, host, &login)).unwrap_or_default();
    if cfg.proxy_command {
        return Err(VfsError::unsupported("ProxyCommand in the SSH configuration").at(host));
    }
    let mut identity_files = cfg.identity_files;
    if identity_files.is_empty()
        && let Some(d) = o.ssh_config.as_ref().and_then(|f| f.parent())
    {
        identity_files = ["id_ed25519", "id_ecdsa", "id_rsa"].map(|n| d.join(n)).into();
    }
    let t = Target {
        host: cfg.host_name.unwrap_or_else(|| host.into()),
        port: if port != 0 { port } else { cfg.port.unwrap_or(22) },
        user: login(cfg.user.as_deref()),
        password: Secret::default(),
        passphrase: Secret::default(),
        key: (!key.is_empty()).then(|| expand_home(key)),
        identity_files,
        use_agent,
        identities_only: cfg.identities_only,
        agent: cfg.identity_agent,
    };
    Ok((t, cfg.proxy_jump.unwrap_or_default()))
}

pub(crate) struct Client {
    host: String,
    port: u16,
    known_hosts: Option<PathBuf>,
    prompter: Arc<dyn Prompter>,
    /// The user is being asked about the server key.
    asking: Arc<AtomicBool>,
}

/// Wait for the server at most `limit`, not counting the time the user needs
/// for an answer.
async fn patient<T>(limit: Duration, asking: &AtomicBool, f: impl Future<Output = T>) -> Option<T> {
    tokio::pin!(f);
    let mut since = tokio::time::Instant::now();
    loop {
        if let Ok(r) = tokio::time::timeout(limit.min(Duration::from_millis(200)), &mut f).await {
            return Some(r);
        }
        if asking.load(Relaxed) {
            since = tokio::time::Instant::now();
        } else if since.elapsed() >= limit {
            return None;
        }
    }
}

impl client::Handler for Client {
    type Error = Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Error> {
        let key = key.public_key();
        let (kind, text) = (key.algorithm().to_string(), key.public_key_base64());
        let refuse = |m: String| Err(Error(VfsError::new(Kind::Auth, m).at(&self.host)));
        let verdict = match &self.known_hosts {
            Some(f) => known_hosts::check(f, &self.host, self.port, &text)
                .map_err(|e| Error(VfsError::from(e).at(f.display())))?,
            None => Verdict::Unknown,
        };
        let file =
            || self.known_hosts.as_ref().map(|f| f.display().to_string()).unwrap_or_default();
        match verdict {
            Verdict::Known => return Ok(true),
            // Never a mere question: this is what an attack looks like.
            Verdict::Changed { line } => {
                return refuse(format!(
                    "the server key has CHANGED ({kind} {}). Somebody may be intercepting the connection. \
                     If the change is legitimate, remove line {line} of {}",
                    key.fingerprint(HashAlg::Sha256),
                    file()
                ));
            }
            Verdict::Revoked { line } => {
                return refuse(format!("the server key is revoked (line {line} of {})", file()));
            }
            Verdict::Unknown => {}
        }
        let check = HostCheck {
            kind: HostKind::SshKey,
            host: self.host.clone(),
            port: self.port,
            detail: kind.clone(),
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
        };
        let p = self.prompter.clone();
        self.asking.store(true, Relaxed);
        let trusted = tokio::task::spawn_blocking(move || p.trust(&check)).await.unwrap_or(false);
        self.asking.store(false, Relaxed);
        if !trusted {
            return Err(Error(VfsError::cancelled()));
        }
        if let Some(f) = &self.known_hosts {
            known_hosts::learn(f, &self.host, self.port, &kind, &text)
                .map_err(|e| Error(VfsError::from(e).at(f.display())))?;
        }
        Ok(true)
    }
}

/// A logged-in connection. The jump hosts live as long as it does.
pub(crate) struct Live {
    pub handle: Handle<Client>,
    _via: Vec<Handle<Client>>,
}

/// Answers of the user, kept (and wiped later) for reconnecting.
type Memory = Mutex<HashMap<String, Secret>>;

pub(crate) struct Session {
    chain: Vec<Target>,
    options: NetOptions,
    prompter: Arc<dyn Prompter>,
    memory: Memory,
    proxy: Option<Proxy>,
}

impl Session {
    pub fn new(
        c: &Connection,
        options: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<Self> {
        Ok(Self {
            chain: chain(c, options)?,
            options: options.clone(),
            prompter,
            memory: Memory::default(),
            proxy: c.proxy.clone(),
        })
    }

    /// Which server this really is: the same address means another machine
    /// behind another jump host, and names may come from the configuration.
    pub fn id(&self, p: Protocol) -> String {
        let hop = |t: &Target| format!("{}@{}:{}", t.user, t.host, t.port);
        let mut way: Vec<_> = self.chain.iter().map(hop).collect();
        if let Some(p) = &self.proxy {
            way.insert(0, format!("{}:{}", p.host, p.port()));
        }
        format!("{}://{}", p.scheme(), way.join(">"))
    }

    pub fn timeout(&self) -> Duration {
        self.options.timeout
    }

    pub async fn connect(&self) -> VfsResult<Live> {
        let mut via: Vec<Handle<Client>> = Vec::new();
        for t in &self.chain {
            let mut config = client::Config::default();
            // Anything the server sends counts as a sign of life, so this tells
            // a dead connection from a slow one, about when `timeout` is over.
            let o = &self.options;
            config.keepalive_interval = Some(o.keepalive.min(o.timeout / 4));
            config.keepalive_max = 3;
            config.nodelay = true;
            config.window_size = 16 << 20;
            // Ask for a key type we can verify against known_hosts.
            if let Some(f) = &self.options.known_hosts {
                let known = known_hosts::kinds(f, &t.host, t.port);
                let mut keys: Vec<Algorithm> = config.preferred.key.to_vec();
                keys.sort_by_key(|a| {
                    let name = match a {
                        Algorithm::Rsa { .. } => "ssh-rsa".into(),
                        a => a.to_string(),
                    };
                    !known.contains(&name)
                });
                config.preferred.key = keys.into();
            }
            let client = Client {
                host: t.host.clone(),
                port: t.port,
                known_hosts: self.options.known_hosts.clone(),
                prompter: self.prompter.clone(),
                asking: Default::default(),
            };
            let asking = client.asking.clone();
            let config = Arc::new(config);
            let limit = self.options.timeout;
            let lost = |m: &str| VfsError::new(Kind::Connection, m).at(&t.host);
            let greeted = match via.last() {
                None => {
                    let tcp = way::tcp(self.proxy.as_ref(), &t.host, t.port, limit).await?;
                    let _ = tcp.set_nodelay(true);
                    patient(limit, &asking, client::connect_stream(config, tcp, client)).await
                }
                Some(h) => {
                    let open = h.channel_open_direct_tcpip(&t.host, t.port as u32, "127.0.0.1", 0);
                    let ch = tokio::time::timeout(limit, open)
                        .await
                        .map_err(|_| lost("the server does not answer"))?
                        .map_err(|e| ssh_err(e).at(&t.host))?;
                    let greet = client::connect_stream(config, ch.into_stream(), client);
                    patient(limit, &asking, greet).await
                }
            };
            let mut handle =
                greeted.ok_or_else(|| lost("the server does not answer"))?.map_err(|e| e.0)?;
            Login {
                t,
                handle: &mut handle,
                prompter: &self.prompter,
                memory: &self.memory,
                tried: Vec::new(),
            }
            .run()
            .await?;
            via.push(handle);
        }
        let handle = via.pop().expect("the chain has at least one server");
        Ok(Live { handle, _via: via })
    }
}

struct Login<'a> {
    t: &'a Target,
    handle: &'a mut Handle<Client>,
    prompter: &'a Arc<dyn Prompter>,
    memory: &'a Memory,
    /// Public keys that the server has refused.
    tried: Vec<String>,
}

enum Step {
    Done,
    /// Accepted, but the server wants another method too.
    Partial,
    Refused,
}

/// What the server still accepts.
struct Allowed(MethodSet);

impl Allowed {
    fn other_than_key(&self) -> bool {
        [MethodKind::Password, MethodKind::KeyboardInteractive].iter().any(|m| self.0.contains(m))
    }
}

/// Which key is in the file. The format of OpenSSH tells it without the
/// passphrase, of the others there may be a `.pub`.
fn public_part(f: &std::path::Path) -> Option<String> {
    let key = std::fs::read_to_string(f).ok().and_then(|t| PrivateKey::from_openssh(t).ok());
    if let Some(k) = key {
        return Some(k.public_key().public_key_base64());
    }
    let mut p = f.as_os_str().to_os_string();
    p.push(".pub");
    std::fs::read_to_string(p).ok()?.split_whitespace().nth(1).map(Into::into)
}

impl Login<'_> {
    fn target(&self) -> String {
        format!("{}@{}", self.t.user, self.t.host)
    }

    fn key(&self, what: &str) -> String {
        format!("{}:{}:{what}", self.target(), self.t.port)
    }

    async fn ask(&self, ask: Ask) -> VfsResult<Vec<Secret>> {
        let (p, n) = (self.prompter.clone(), ask.fields.len());
        tokio::task::spawn_blocking(move || p.ask(&ask))
            .await
            .ok()
            .flatten()
            .filter(|a| a.len() == n)
            .ok_or_else(VfsError::cancelled)
    }

    async fn ask_one(&self, kind: AskKind, retry: bool) -> VfsResult<Secret> {
        let label = match &kind {
            AskKind::Passphrase(_) => "Passphrase",
            _ => "Password",
        };
        let fields = vec![Field { label: label.into(), echo: false }];
        let a = self.ask(Ask { kind, target: self.target(), fields, retry }).await?;
        Ok(a.into_iter().next().expect("one answer was checked"))
    }

    fn step(&self, r: AuthResult, allowed: &mut Allowed) -> Step {
        match r {
            AuthResult::Success => Step::Done,
            AuthResult::Failure { remaining_methods, partial_success } => {
                allowed.0 = remaining_methods;
                if partial_success { Step::Partial } else { Step::Refused }
            }
        }
    }

    async fn run(mut self) -> VfsResult<()> {
        let r = self.handle.authenticate_none(&self.t.user).await.map_err(ssh_err)?;
        let mut allowed = Allowed(MethodSet::empty());
        if matches!(self.step(r, &mut allowed), Step::Done) {
            return Ok(());
        }
        let mut notes = Vec::new();
        // Each round may satisfy one of several required methods.
        for _ in 0..4 {
            let before = allowed.0.clone();
            let mut partial = false;
            for m in [MethodKind::PublicKey, MethodKind::Password, MethodKind::KeyboardInteractive]
            {
                if !allowed.0.contains(&m) {
                    continue;
                }
                let s = match m {
                    MethodKind::PublicKey => self.public_key(&mut allowed, &mut notes).await?,
                    MethodKind::Password => self.password(&mut allowed).await?,
                    _ => self.interactive(&mut allowed).await?,
                };
                match s {
                    Step::Done => return Ok(()),
                    Step::Partial => {
                        partial = true;
                        break;
                    }
                    Step::Refused => {}
                }
            }
            if !partial {
                allowed.0 = before;
                break;
            }
        }
        let methods: Vec<String> = allowed.0.iter().map(|m| <&str>::from(m).to_string()).collect();
        let _ = self.handle.disconnect(Disconnect::ByApplication, "", "en").await;
        notes.insert(0, format!("login failed; the server accepts: {}", methods.join(", ")));
        Err(VfsError::new(Kind::Auth, notes.join("; ")).at(self.target()))
    }

    async fn public_key(
        &mut self,
        allowed: &mut Allowed,
        notes: &mut Vec<String>,
    ) -> VfsResult<Step> {
        let rsa = self.handle.best_supported_rsa_hash().await.map_err(ssh_err)?.flatten();
        if let Some(f) = self.t.key.clone() {
            let mut key = self.load(&f, false).await?.map(Some);
            if key.is_err() {
                // The agent may have it unlocked.
                let public = public_part(&f);
                if self.t.use_agent && public.is_some() {
                    let s = self.agent(rsa, allowed, public.as_deref()).await?;
                    if !matches!(s, Step::Refused) {
                        return Ok(s);
                    }
                }
                key = match public.is_some_and(|p| self.tried.contains(&p)) {
                    true => Ok(None),
                    false => self.load(&f, true).await?.map(Some),
                };
            }
            match key {
                Ok(k) => {
                    let s = match k {
                        Some(k) => self.try_key(k, rsa, allowed).await?,
                        None => Step::Refused,
                    };
                    if !matches!(s, Step::Refused) {
                        return Ok(s);
                    }
                    notes.push(format!("the server refused the key {}", f.display()));
                }
                Err(e) => notes.push(format!("key {}: {e}", f.display())),
            }
        }
        if self.t.use_agent {
            let s = self.agent(rsa, allowed, None).await?;
            if !matches!(s, Step::Refused) {
                return Ok(s);
            }
        }
        if self.t.key.is_none() {
            // Ask for a passphrase only when nothing simpler can work.
            let mut ask = self.t.password.is_empty();
            for f in self.t.identity_files.clone() {
                // The last attempt belongs to the password.
                if self.tried.len() >= KEYS && allowed.other_than_key() {
                    break;
                }
                if !f.exists() || public_part(&f).is_some_and(|p| self.tried.contains(&p)) {
                    continue;
                }
                let key = match self.load(&f, ask).await {
                    // The user may not mean this key at all, but a password.
                    Err(e) if e.is_cancelled() && allowed.other_than_key() => {
                        ask = false;
                        continue;
                    }
                    r => r?,
                };
                if let Ok(k) = key {
                    let s = self.try_key(k, rsa, allowed).await?;
                    if !matches!(s, Step::Refused) {
                        return Ok(s);
                    }
                }
            }
        }
        Ok(Step::Refused)
    }

    async fn try_key(
        &mut self,
        k: PrivateKey,
        rsa: Option<HashAlg>,
        allowed: &mut Allowed,
    ) -> VfsResult<Step> {
        let public = k.public_key().public_key_base64();
        let k = PrivateKeyWithHashAlg::new(Arc::new(k), rsa);
        let r = self.handle.authenticate_publickey(&self.t.user, k).await.map_err(ssh_err)?;
        let s = self.step(r, allowed);
        if matches!(s, Step::Refused) {
            self.tried.push(public);
        }
        Ok(s)
    }

    /// The outer error cancels the login, the inner one only this key.
    async fn load(
        &self,
        f: &std::path::Path,
        may_ask: bool,
    ) -> VfsResult<Result<PrivateKey, String>> {
        use russh::keys::{Error as E, load_secret_key};
        let name = self.key(&f.to_string_lossy());
        // No passphrase would help.
        if let Err(e) = std::fs::File::open(f) {
            return Ok(Err(e.to_string()));
        }
        match load_secret_key(f, None) {
            Ok(k) => return Ok(Ok(k)),
            Err(E::KeyIsEncrypted) => {}
            // Some formats report a wrong passphrase instead.
            Err(e) if self.t.passphrase.is_empty() && !encrypted(f) => {
                return Ok(Err(e.to_string()));
            }
            Err(_) => {}
        }
        let mut pass = self.memory.lock().get(&name).cloned().unwrap_or(self.t.passphrase.clone());
        for attempt in 0..4 {
            if !pass.is_empty()
                && let Ok(k) = load_secret_key(f, Some(pass.expose()))
            {
                self.memory.lock().insert(name, pass);
                return Ok(Ok(k));
            }
            if !may_ask || attempt == 3 {
                break;
            }
            pass = self.ask_one(AskKind::Passphrase(f.display().to_string()), attempt > 0).await?;
        }
        Ok(Err("wrong passphrase".into()))
    }

    /// Keys of the agent, or only one of them.
    async fn agent(
        &mut self,
        rsa: Option<HashAlg>,
        allowed: &mut Allowed,
        only: Option<&str>,
    ) -> VfsResult<Step> {
        let Some(mut agent) = open_agent(self.t.agent.as_deref()).await else {
            return Ok(Step::Refused);
        };
        let Ok(list) = agent.request_identities().await else { return Ok(Step::Refused) };
        let mine: Vec<String> = self
            .t
            .key
            .iter()
            .chain(&self.t.identity_files)
            .filter_map(|f| public_part(f))
            .collect();
        let mut keys: Vec<_> = list
            .into_iter()
            .filter_map(|i| match i {
                AgentIdentity::PublicKey { key, .. } => Some(key),
                AgentIdentity::Certificate { .. } => None,
            })
            .filter(|k| {
                let k = k.public_key_base64();
                only.is_none_or(|o| o == k)
                    && !self.tried.contains(&k)
                    && (!self.t.identities_only || mine.contains(&k))
            })
            .collect();
        keys.sort_by_key(|k| !mine.contains(&k.public_key_base64()));
        for k in keys.into_iter().take(KEYS.saturating_sub(self.tried.len())) {
            let hash = if k.algorithm().is_rsa() { rsa } else { None };
            let public = k.public_key_base64();
            // The agent may decline a key; the next one can still work.
            if let Ok(r) =
                self.handle.authenticate_publickey_with(&self.t.user, k, hash, &mut agent).await
            {
                match self.step(r, allowed) {
                    Step::Refused => self.tried.push(public),
                    s => return Ok(s),
                }
            }
        }
        Ok(Step::Refused)
    }

    async fn password(&mut self, allowed: &mut Allowed) -> VfsResult<Step> {
        let name = self.key("password");
        let mut p = self.memory.lock().get(&name).cloned().unwrap_or(self.t.password.clone());
        let mut retry = false;
        for _ in 0..3 {
            if p.is_empty() {
                p = self.ask_one(AskKind::Password, retry).await?;
            }
            let r = self
                .handle
                .authenticate_password(&self.t.user, p.expose())
                .await
                .map_err(ssh_err)?;
            match self.step(r, allowed) {
                Step::Refused => {
                    self.memory.lock().remove(&name);
                    p = Secret::default();
                    retry = true;
                }
                s => {
                    self.memory.lock().insert(name, p);
                    return Ok(s);
                }
            }
            if !allowed.0.contains(&MethodKind::Password) {
                break;
            }
        }
        Ok(Step::Refused)
    }

    async fn interactive(&mut self, allowed: &mut Allowed) -> VfsResult<Step> {
        let name = self.key("password");
        let mut saved =
            Some(self.memory.lock().get(&name).cloned().unwrap_or(self.t.password.clone()))
                .filter(|p| !p.is_empty());
        for attempt in 0..3 {
            let mut r = self
                .handle
                .authenticate_keyboard_interactive_start(&self.t.user, None)
                .await
                .map_err(ssh_err)?;
            loop {
                match r {
                    Interactive::Success => return Ok(Step::Done),
                    Interactive::Failure { remaining_methods, partial_success } => {
                        allowed.0 = remaining_methods;
                        if partial_success {
                            return Ok(Step::Partial);
                        }
                        break;
                    }
                    Interactive::InfoRequest { name: title, instructions, prompts } => {
                        let is_password = |p: &client::Prompt| {
                            !p.echo && p.prompt.to_lowercase().contains("password")
                        };
                        let answers = if prompts.is_empty() {
                            Vec::new()
                        } else if prompts.len() == 1
                            && is_password(&prompts[0])
                            && let Some(p) = saved.take()
                        {
                            vec![p]
                        } else {
                            let fields = prompts
                                .iter()
                                .map(|p| Field { label: p.prompt.clone(), echo: p.echo })
                                .collect();
                            let kind = AskKind::Interactive { title, instructions };
                            let a = self
                                .ask(Ask {
                                    kind,
                                    target: self.target(),
                                    fields,
                                    retry: attempt > 0,
                                })
                                .await?;
                            // One-time codes are not worth remembering.
                            if prompts.len() == 1 && is_password(&prompts[0]) {
                                self.memory.lock().insert(name.clone(), a[0].clone());
                            }
                            a
                        };
                        let answers = answers.iter().map(|a| a.expose().to_string()).collect();
                        r = self
                            .handle
                            .authenticate_keyboard_interactive_respond(answers)
                            .await
                            .map_err(ssh_err)?;
                    }
                }
            }
            self.memory.lock().remove(&name);
            if !allowed.0.contains(&MethodKind::KeyboardInteractive) {
                break;
            }
        }
        Ok(Step::Refused)
    }
}

fn encrypted(f: &std::path::Path) -> bool {
    std::fs::read_to_string(f).is_ok_and(|s| {
        s.contains("ENCRYPTED")
            || s.contains("Encryption: aes")
            || s.contains("OPENSSH PRIVATE KEY")
    })
}

type Agent = AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>;

/// `SSH_AUTH_SOCK`, or the socket from `IdentityAgent` (1Password uses it).
#[cfg(unix)]
async fn open_agent(path: Option<&str>) -> Option<Agent> {
    let path = match path {
        Some(p) if p.eq_ignore_ascii_case("none") => return None,
        Some("SSH_AUTH_SOCK") | None => std::env::var_os("SSH_AUTH_SOCK")?.into(),
        Some(p) => match p.strip_prefix('$') {
            Some(v) => std::env::var_os(v)?.into(),
            None => expand_home(p),
        },
    };
    Some(AgentClient::connect_uds(path).await.ok()?.dynamic())
}

/// The OpenSSH service, then Pageant.
#[cfg(windows)]
async fn open_agent(path: Option<&str>) -> Option<Agent> {
    if path.is_some_and(|p| p.eq_ignore_ascii_case("none")) {
        return None;
    }
    let pipe = path.unwrap_or(r"\\.\pipe\openssh-ssh-agent");
    if let Ok(a) = AgentClient::connect_named_pipe(pipe).await {
        return Some(a.dynamic());
    }
    Some(AgentClient::connect_pageant().await.ok()?.dynamic())
}

/// Something living on an SSH connection that is opened again after a loss.
pub(crate) struct Reconnect<T> {
    pub session: Session,
    live: tokio::sync::Mutex<Option<Arc<T>>>,
}

pub(crate) trait Service: Send + Sync + Sized {
    fn start(session: &Session) -> impl Future<Output = VfsResult<Self>> + Send;
    fn is_alive(&self) -> bool;
}

impl<T: Service> Reconnect<T> {
    pub fn new(session: Session) -> Self {
        Self { session, live: Default::default() }
    }

    pub async fn get(&self) -> VfsResult<Arc<T>> {
        let mut l = self.live.lock().await;
        if let Some(t) = l.as_ref().filter(|t| t.is_alive()) {
            return Ok(t.clone());
        }
        *l = None;
        let t = Arc::new(T::start(&self.session).await?);
        *l = Some(t.clone());
        Ok(t)
    }

    /// Run a request. When the connection turns out to be dead, `again`
    /// permits one more attempt over a new one; it must be false for requests
    /// that would do harm when carried out twice.
    pub fn run<R, F: Future<Output = VfsResult<R>>>(
        &self,
        again: bool,
        f: impl Fn(Arc<T>) -> F,
    ) -> VfsResult<R> {
        block(async {
            let t = self.get().await?;
            match f(t.clone()).await {
                Err(e) if e.kind == Kind::Connection => {
                    let mut l = self.live.lock().await;
                    if l.as_ref().is_some_and(|c| Arc::ptr_eq(c, &t)) {
                        *l = None;
                    }
                    drop(l);
                    if again { f(self.get().await?).await } else { Err(e) }
                }
                r => r,
            }
        })
    }
}

/// Quote for a POSIX shell.
pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Command line of the system `ssh` that opens a shell in `dir`.
pub fn ssh_command(c: &Connection, dir: &str) -> Vec<String> {
    let mut v: Vec<String> = vec!["ssh".into(), "-t".into()];
    if c.port != 0 {
        v.extend(["-p".into(), c.port.to_string()]);
    }
    if !c.key_file.is_empty() {
        v.extend(["-i".into(), expand_home(&c.key_file).to_string_lossy().into_owned()]);
    }
    if let Some(j) = c.jump.as_ref().filter(|j| !j.host.is_empty()) {
        v.extend(["-J".into(), j.address()]);
    }
    if !c.user.is_empty() {
        v.extend(["-l".into(), c.user.clone()]);
    }
    // `--`: a host name must never be taken for an option.
    v.extend(["--".into(), c.host.clone()]);
    v.push(format!("cd {} && exec \"$SHELL\" -l", quote(dir)));
    v
}
