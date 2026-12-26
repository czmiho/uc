//! Solid archives can only be decoded from the start. Doing that again for
//! every file would take quadratic time, so a background thread decodes the
//! whole block once into a temporary file that then serves all readers.

use crate::source::copy_checked;
use parking_lot::{Condvar, Mutex};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
};
use uc_core::{VfsError, VfsResult};

#[derive(Default)]
struct State {
    ready: HashMap<usize, (u64, u64)>,
    end: Option<VfsResult<()>>,
}

pub struct Inner {
    file: Mutex<File>,
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
}

/// Dropping it stops the decoder; open readers keep working.
pub struct Spool(Arc<Inner>);

impl Drop for Spool {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
    }
}

#[derive(Clone)]
pub struct SpoolWriter(Arc<Inner>);

impl SpoolWriter {
    pub fn check(&self) -> VfsResult<()> {
        if self.0.stop.load(Relaxed) { Err(VfsError::cancelled()) } else { Ok(()) }
    }

    pub fn position(&self) -> io::Result<u64> {
        self.0.file.lock().seek(SeekFrom::End(0))
    }

    /// Store one complete file.
    pub fn entry(&self, index: usize, r: &mut dyn Read) -> VfsResult<()> {
        let start = self.position()?;
        let mut w = self.clone();
        let n = copy_checked(r, &mut w, &|| self.check())?;
        self.ready(index, start, n);
        Ok(())
    }

    pub fn ready(&self, index: usize, start: u64, len: u64) {
        self.0.state.lock().ready.insert(index, (start, len));
        self.0.changed.notify_all();
    }
}

impl Write for SpoolWriter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.check()?;
        let mut f = self.0.file.lock();
        f.seek(SeekFrom::End(0))?;
        f.write_all(b)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Spool {
    pub fn start(
        temp: &Path,
        work: impl FnOnce(&SpoolWriter) -> VfsResult<()> + Send + 'static,
    ) -> VfsResult<Self> {
        let inner = Arc::new(Inner {
            file: Mutex::new(tempfile::tempfile_in(temp)?),
            state: Mutex::default(),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let w = SpoolWriter(inner.clone());
        std::thread::Builder::new().name("unpack".into()).spawn(move || {
            // Damaged data must not leave the readers waiting forever.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&w)))
                .unwrap_or_else(|_| Err(VfsError::io("the archive is damaged")));
            w.0.state.lock().end = Some(r);
            w.0.changed.notify_all();
        })?;
        Ok(Self(inner))
    }

    /// Waits until the file is decoded.
    pub fn read(&self, index: usize) -> VfsResult<SpoolReader> {
        let mut s = self.0.state.lock();
        loop {
            if let Some(&(start, len)) = s.ready.get(&index) {
                return Ok(SpoolReader { inner: self.0.clone(), pos: start, end: start + len });
            }
            match &s.end {
                Some(Err(e)) => return Err(e.clone()),
                Some(Ok(())) => return Err(VfsError::io("the archive has no data for this file")),
                None => self.0.changed.wait(&mut s),
            }
        }
    }
}

pub struct SpoolReader {
    inner: Arc<Inner>,
    pos: u64,
    end: u64,
}

impl Read for SpoolReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = (self.end - self.pos).min(b.len() as u64) as usize;
        if n == 0 {
            return Ok(0);
        }
        let mut f = self.inner.file.lock();
        f.seek(SeekFrom::Start(self.pos))?;
        let n = f.read(&mut b[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

/// Turns code that writes into a reader. Most decoders borrow the archive and
/// cannot be returned from a function; here they live in their own thread,
/// which ends when the reader is dropped.
pub struct Pump {
    rx: Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    at: usize,
    done: bool,
}

struct PumpWriter(SyncSender<io::Result<Vec<u8>>>);

impl Write for PumpWriter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        self.0.send(Ok(b.to_vec())).map_err(|_| io::Error::from(VfsError::cancelled()))?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Pump {
    pub fn start(
        work: impl FnOnce(&mut dyn Write) -> VfsResult<()> + Send + 'static,
    ) -> VfsResult<Self> {
        let (tx, rx) = sync_channel(4);
        std::thread::Builder::new().name("unpack".into()).spawn(move || {
            let mut w = PumpWriter(tx);
            let end = match work(&mut w) {
                Ok(()) => Ok(Vec::new()),
                Err(e) => Err(e.into()),
            };
            let _ = w.0.send(end);
        })?;
        Ok(Self { rx, buf: Vec::new(), at: 0, done: false })
    }
}

impl Read for Pump {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.at == self.buf.len() && !self.done {
            self.at = 0;
            self.buf.clear();
            self.buf = match self.rx.recv() {
                Ok(r) => r?,
                // The decoder panicked: the data ends early, which must not
                // look like the end of the file.
                Err(_) => return Err(io::Error::other("the archive is damaged")),
            };
            self.done = self.buf.is_empty();
        }
        let n = (self.buf.len() - self.at).min(b.len());
        b[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}
