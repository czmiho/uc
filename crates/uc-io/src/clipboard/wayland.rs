//! The clipboard of Wayland on the connection of our windows: it belongs to the
//! program with the keyboard, so a connection of our own would be refused.

use super::{
    Files,
    os::{self, Clipboard},
};
use rustix::{
    event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll},
    pipe::{PipeFlags, pipe_with},
};
use std::{
    collections::HashMap,
    ffi::c_void,
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    sync::{Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::{Backend, ObjectId},
    event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
    },
};

/// How long the other program may think.
const PATIENCE: Duration = Duration::from_secs(5);

enum Order {
    Offer(Option<Files>, mpsc::Sender<io::Result<()>>),
    Formats(mpsc::Sender<Result<Vec<String>, Files>>),
    Read(String, OwnedFd, mpsc::Sender<bool>),
    End,
}

pub struct Wayland {
    orders: Mutex<mpsc::Sender<Order>>,
    wake: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

fn gone() -> io::Error {
    io::Error::other("the clipboard does not answer")
}

impl Wayland {
    /// # Safety
    /// `display` is a `wl_display` that lives longer than this.
    pub unsafe fn new(display: *mut c_void) -> io::Result<Self> {
        // SAFETY: the caller promises a display.
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<State>(&conn).map_err(io::Error::other)?;
        let q = queue.handle();
        let seat = globals.bind(&q, 1..=5, ()).map_err(io::Error::other)?;
        let manager = globals.bind(&q, 1..=3, ()).map_err(io::Error::other)?;
        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        let (tx, orders) = mpsc::channel();
        let state = State {
            seat,
            manager,
            keyboard: None,
            pointer: None,
            serial: 0,
            offers: HashMap::new(),
            selection: None,
            answered: false,
            own: None,
        };
        let w = wake.try_clone()?;
        let thread = std::thread::Builder::new()
            .name("uc-clipboard".into())
            .spawn(move || serve(&conn, queue, state, &w, &orders))?;
        Ok(Self { orders: Mutex::new(tx), wake, thread: Some(thread) })
    }

    fn order(&self, o: Order) -> io::Result<()> {
        let tx = self.orders.lock().unwrap_or_else(|e| e.into_inner());
        tx.send(o).map_err(|_| gone())?;
        rustix::io::write(&self.wake, &1u64.to_ne_bytes())?;
        Ok(())
    }
}

impl Drop for Wayland {
    fn drop(&mut self) {
        let _ = self.order(Order::End);
        let _ = self.thread.take().map(JoinHandle::join);
    }
}

impl Clipboard for Wayland {
    fn offer(&self, files: Option<Files>) -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.order(Order::Offer(files, tx))?;
        rx.recv_timeout(PATIENCE).map_err(|_| gone())?
    }

    fn formats(&self) -> io::Result<Result<Vec<String>, Files>> {
        let (tx, rx) = mpsc::channel();
        self.order(Order::Formats(tx))?;
        rx.recv_timeout(PATIENCE).map_err(|_| gone())
    }

    fn read(&self, format: &str) -> io::Result<Vec<u8>> {
        let (from, to) = pipe_with(PipeFlags::CLOEXEC)?;
        let (tx, rx) = mpsc::channel();
        self.order(Order::Read(format.into(), to, tx))?;
        if !rx.recv_timeout(PATIENCE).map_err(|_| gone())? {
            return Err(gone());
        }
        let (mut f, mut out, end) = (File::from(from), Vec::new(), Instant::now() + PATIENCE);
        loop {
            let left = end.checked_duration_since(Instant::now()).ok_or_else(gone)?;
            if !readable(&f, left)? {
                return Err(gone());
            }
            let mut b = [0; 16 << 10];
            match f.read(&mut b)? {
                0 => return Ok(out),
                n => out.extend_from_slice(&b[..n]),
            }
        }
    }
}

fn readable(f: &impl AsFd, wait: Duration) -> io::Result<bool> {
    let t = Timespec { tv_sec: wait.as_secs() as _, tv_nsec: wait.subsec_nanos() as _ };
    match poll(&mut [PollFd::new(f, PollFlags::IN)], Some(&t)) {
        Ok(n) => Ok(n > 0),
        Err(rustix::io::Errno::INTR) => Ok(true),
        Err(e) => Err(e.into()),
    }
}

struct State {
    seat: WlSeat,
    manager: WlDataDeviceManager,
    /// Only for the numbers of their events: who wants the clipboard has to
    /// name the last thing that the user did.
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    serial: u32,
    offers: HashMap<ObjectId, Vec<String>>,
    selection: Option<WlDataOffer>,
    answered: bool,
    own: Option<(WlDataSource, Files)>,
}

fn serve(
    conn: &Connection,
    mut queue: EventQueue<State>,
    mut state: State,
    wake: &OwnedFd,
    orders: &mpsc::Receiver<Order>,
) {
    loop {
        if queue.dispatch_pending(&mut state).is_err() || conn.flush().is_err() {
            return;
        }
        for o in orders.try_iter() {
            if matches!(o, Order::End) || state.obey(o, conn, &mut queue).is_err() {
                return;
            }
        }
        let _ = conn.flush();
        let Some(guard) = queue.prepare_read() else { continue };
        let mut fds = [
            PollFd::from_borrowed_fd(guard.connection_fd(), PollFlags::IN),
            PollFd::new(wake, PollFlags::IN),
        ];
        let r = poll(&mut fds, None);
        let [display, woken] = fds.map(|f| f.revents());
        if display.intersects(PollFlags::ERR | PollFlags::HUP) {
            return;
        }
        if r.is_ok() && display.contains(PollFlags::IN) {
            if guard.read().is_err_and(|e| !would_block(&e)) {
                return;
            }
        } else {
            drop(guard);
        }
        if woken.contains(PollFlags::IN) {
            let _ = rustix::io::read(wake, &mut [0; 8]);
        }
    }
}

fn would_block(e: &wayland_client::backend::WaylandError) -> bool {
    use wayland_client::backend::WaylandError::Io;
    matches!(e, Io(e) if e.kind() == io::ErrorKind::WouldBlock)
}

type Dispatched = Result<(), wayland_client::DispatchError>;

impl State {
    fn obey(&mut self, o: Order, conn: &Connection, queue: &mut EventQueue<Self>) -> Dispatched {
        let q = queue.handle();
        match o {
            Order::Offer(files, tx) => {
                // Kept only for a moment: some desktops would give files that
                // are dragged here to this device instead of the one of our
                // windows.
                let device = self.manager.get_data_device(&self.seat, &q, ());
                let source = files.map(|f| {
                    let s = self.manager.create_data_source(&q, ());
                    os::offered(&f).into_iter().for_each(|m| s.offer(m.into()));
                    (s, f)
                });
                device.set_selection(source.as_ref().map(|s| &s.0), self.serial);
                if let Some((old, _)) = std::mem::replace(&mut self.own, source) {
                    old.destroy();
                }
                queue.roundtrip(self)?;
                self.end(&device);
                // Taken away at once when the program does not have the keyboard.
                let _ = tx.send(Ok(()));
            }
            Order::Formats(tx) => {
                if let Some((_, f)) = &self.own {
                    let _ = tx.send(Err(f.clone()));
                    return Ok(());
                }
                let device = self.look(queue, &q)?;
                let offer = self.selection.as_ref().and_then(|o| self.offers.get(&o.id()));
                let _ = tx.send(Ok(offer.cloned().unwrap_or_default()));
                self.end(&device);
            }
            Order::Read(format, to, tx) => {
                let device = self.look(queue, &q)?;
                if let Some(o) = &self.selection {
                    o.receive(format, to.as_fd());
                }
                // The other program must have the only end for writing.
                let _ = conn.flush();
                drop(to);
                let _ = tx.send(self.selection.is_some());
                self.end(&device);
            }
            Order::End => {}
        }
        Ok(())
    }

    /// A new device is told at once what is in the clipboard.
    fn look(
        &mut self,
        queue: &mut EventQueue<Self>,
        q: &QueueHandle<Self>,
    ) -> Result<WlDataDevice, wayland_client::DispatchError> {
        self.answered = false;
        let device = self.manager.get_data_device(&self.seat, q, ());
        for _ in 0..3 {
            queue.roundtrip(self)?;
            if self.answered {
                break;
            }
        }
        Ok(device)
    }

    fn end(&mut self, device: &WlDataDevice) {
        if let Some(o) = self.selection.take() {
            self.offers.remove(&o.id());
            o.destroy();
        }
        if device.version() >= 2 {
            device.release();
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        s: &mut Self,
        seat: &WlSeat,
        e: wl_seat::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = e {
            let (keys, mouse) = (
                c.contains(wl_seat::Capability::Keyboard),
                c.contains(wl_seat::Capability::Pointer),
            );
            if keys && s.keyboard.is_none() {
                s.keyboard = Some(seat.get_keyboard(q, ()));
            }
            if mouse && s.pointer.is_none() {
                s.pointer = Some(seat.get_pointer(q, ()));
            }
            // A device that comes back is a new one.
            if !keys && let Some(k) = s.keyboard.take().filter(|k| k.version() >= 3) {
                k.release();
            }
            if !mouse && let Some(p) = s.pointer.take().filter(|p| p.version() >= 3) {
                p.release();
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        s: &mut Self,
        _: &WlKeyboard,
        e: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key { serial, .. } | wl_keyboard::Event::Enter { serial, .. } = e
        {
            s.serial = serial;
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        s: &mut Self,
        _: &WlPointer,
        e: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button { serial, .. } = e {
            s.serial = serial;
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        s: &mut Self,
        _: &WlDataDevice,
        e: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            wl_data_device::Event::DataOffer { id } => {
                s.offers.insert(id.id(), Vec::new());
            }
            wl_data_device::Event::Selection { id } => {
                s.answered = true;
                if let Some(old) = std::mem::replace(&mut s.selection, id) {
                    s.offers.remove(&old.id());
                    old.destroy();
                }
            }
            // Something dragged over the window is not for us.
            wl_data_device::Event::Enter { id: Some(o), .. } => {
                s.offers.remove(&o.id());
                o.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(
        s: &mut Self,
        o: &WlDataOffer,
        e: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = e
            && let Some(l) = s.offers.get_mut(&o.id())
        {
            l.push(mime_type);
        }
    }
}

impl Dispatch<WlDataSource, ()> for State {
    fn event(
        s: &mut Self,
        source: &WlDataSource,
        e: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            wl_data_source::Event::Send { mime_type, fd } => {
                let own = s.own.as_ref().filter(|o| o.0 == *source);
                if let Some(data) = own.and_then(|(_, f)| os::content(f, &mime_type)) {
                    // Another program may read slowly, or never.
                    let _ =
                        std::thread::Builder::new().spawn(move || File::from(fd).write_all(&data));
                }
            }
            wl_data_source::Event::Cancelled => {
                if s.own.as_ref().is_some_and(|o| o.0 == *source) {
                    s.own = None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}
