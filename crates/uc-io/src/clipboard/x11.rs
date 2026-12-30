//! The clipboard of X11. A window of our own that nobody sees holds it.

use super::{
    Files,
    os::{self, Clipboard},
};
use std::{
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE,
    connection::{Connection, RequestConnection},
    errors::ReplyOrIdError,
    protocol::{
        Event,
        xproto::{
            Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask,
            PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent,
            SelectionRequestEvent, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const PATIENCE: Duration = Duration::from_secs(5);

x11rb::atom_manager! {
    Atoms: AtomCookies { CLIPBOARD, TARGETS, INCR, UC_FILES, UC_END, }
}

struct Inner {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    own: Mutex<Option<Files>>,
    /// Who waits for an answer of another program.
    reader: Mutex<Option<mpsc::Sender<Event>>>,
}

pub struct X11 {
    inner: Arc<Inner>,
    thread: Option<std::thread::JoinHandle<()>>,
    turn: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn err(e: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(e)
}

impl X11 {
    pub fn new() -> io::Result<Self> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        let made = (|| -> Result<_, ReplyOrIdError> {
            let atoms = Atoms::new(&conn)?.reply()?;
            let (window, root) = (conn.generate_id()?, conn.setup().roots[screen].root);
            let events = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            conn.create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &events,
            )?;
            conn.flush()?;
            Ok((atoms, window))
        })();
        let (atoms, window) = made.map_err(err)?;
        let inner = Arc::new(Inner {
            conn,
            window,
            atoms,
            own: Mutex::default(),
            reader: Mutex::default(),
        });
        let i = inner.clone();
        let thread = std::thread::Builder::new()
            .name("uc-clipboard".into())
            .spawn(move || while i.conn.wait_for_event().is_ok_and(|e| i.event(e)) {})?;
        Ok(Self { inner, thread: Some(thread), turn: Mutex::default() })
    }

    fn convert(&self, target: Atom) -> io::Result<Vec<u8>> {
        let _turn = lock(&self.turn);
        let i = &*self.inner;
        let (tx, rx) = mpsc::channel();
        *lock(&i.reader) = Some(tx);
        let r = i.fetch(target, &rx);
        *lock(&i.reader) = None;
        r
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        let i = &self.inner;
        let end = ClientMessageEvent::new(32, i.window, i.atoms.UC_END, [0; 5]);
        let sent = i.conn.send_event(false, i.window, EventMask::NO_EVENT, end).is_ok();
        if sent && i.conn.flush().is_ok() {
            let _ = self.thread.take().map(std::thread::JoinHandle::join);
        }
    }
}

impl Inner {
    /// `false` ends the thread.
    fn event(&self, e: Event) -> bool {
        match &e {
            Event::SelectionRequest(r) => {
                let _ = self.answer(r);
            }
            Event::SelectionClear(c) if c.selection == self.atoms.CLIPBOARD => {
                *lock(&self.own) = None;
            }
            Event::SelectionNotify(_) | Event::PropertyNotify(_) => {
                if let Some(r) = &*lock(&self.reader) {
                    let _ = r.send(e);
                }
            }
            Event::ClientMessage(m) if m.type_ == self.atoms.UC_END => return false,
            _ => {}
        }
        true
    }

    fn answer(&self, r: &SelectionRequestEvent) -> Result<(), ReplyOrIdError> {
        let c = &self.conn;
        // Very old programs leave the place to us.
        let place = if r.property == NONE { r.target } else { r.property };
        let own = lock(&self.own).clone();
        let mut done = false;
        if let Some(f) = own {
            if r.target == self.atoms.TARGETS {
                let mut all = vec![self.atoms.TARGETS];
                for m in os::offered(&f) {
                    all.push(c.intern_atom(false, m.as_bytes())?.reply()?.atom);
                }
                c.change_property32(PropMode::REPLACE, r.requestor, place, AtomEnum::ATOM, &all)?;
                done = true;
            } else {
                let name = c.get_atom_name(r.target)?.reply()?.name;
                let data = os::content(&f, &String::from_utf8_lossy(&name));
                let room = c.maximum_request_bytes().saturating_sub(64);
                if let Some(d) = data.filter(|d| d.len() <= room) {
                    c.change_property8(PropMode::REPLACE, r.requestor, place, r.target, &d)?;
                    done = true;
                }
            }
        }
        let told = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property: if done { place } else { NONE },
        };
        c.send_event(false, r.requestor, EventMask::NO_EVENT, told)?;
        c.flush()?;
        Ok(())
    }

    fn fetch(&self, target: Atom, rx: &mpsc::Receiver<Event>) -> io::Result<Vec<u8>> {
        let (c, a) = (&self.conn, &self.atoms);
        let end = Instant::now() + PATIENCE;
        let next = || {
            let left = end.saturating_duration_since(Instant::now());
            rx.recv_timeout(left).map_err(|_| io::Error::other("the clipboard does not answer"))
        };
        let take = || -> io::Result<_> {
            let r = c.get_property(true, self.window, a.UC_FILES, AtomEnum::ANY, 0, u32::MAX);
            r.map_err(err)?.reply().map_err(err)
        };
        c.delete_property(self.window, a.UC_FILES).map_err(err)?;
        c.convert_selection(self.window, a.CLIPBOARD, target, a.UC_FILES, CURRENT_TIME)
            .map_err(err)?;
        c.flush().map_err(err)?;
        loop {
            if let Event::SelectionNotify(n) = next()? {
                if n.property == NONE {
                    return Ok(Vec::new());
                }
                break;
            }
        }
        let first = take()?;
        c.flush().map_err(err)?;
        if first.type_ != a.INCR {
            return Ok(first.value);
        }
        // Long lists come in pieces, each when the one before was taken away.
        let mut out = Vec::new();
        loop {
            if let Event::PropertyNotify(p) = next()?
                && p.atom == a.UC_FILES
                && p.state == Property::NEW_VALUE
            {
                let part = take()?;
                c.flush().map_err(err)?;
                if part.value.is_empty() {
                    return Ok(out);
                }
                out.extend(part.value);
            }
        }
    }
}

impl Clipboard for X11 {
    fn offer(&self, files: Option<Files>) -> io::Result<()> {
        let i = &*self.inner;
        let owner = if files.is_some() { i.window } else { NONE };
        *lock(&i.own) = files;
        i.conn.set_selection_owner(owner, i.atoms.CLIPBOARD, CURRENT_TIME).map_err(err)?;
        i.conn.flush().map_err(err)
    }

    fn formats(&self) -> io::Result<Result<Vec<String>, Files>> {
        let i = &*self.inner;
        if let Some(f) = lock(&i.own).clone() {
            return Ok(Err(f));
        }
        let owner = i.conn.get_selection_owner(i.atoms.CLIPBOARD).map_err(err)?;
        if owner.reply().map_err(err)?.owner == NONE {
            return Ok(Ok(Vec::new()));
        }
        let list = self.convert(i.atoms.TARGETS)?;
        let atoms = list.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b));
        let name = |a: Atom| {
            let n = i.conn.get_atom_name(a).ok()?.reply().ok()?.name;
            Some(String::from_utf8_lossy(&n).into_owned())
        };
        Ok(Ok(atoms.filter_map(name).collect()))
    }

    fn read(&self, format: &str) -> io::Result<Vec<u8>> {
        let a = self.inner.conn.intern_atom(false, format.as_bytes()).map_err(err)?;
        self.convert(a.reply().map_err(err)?.atom)
    }
}
