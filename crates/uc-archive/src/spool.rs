//! Solid archives can only be decoded from the start. Doing that again for
//! every file would take quadratic time, so a background thread decodes the
//! whole block once into a temporary file that then serves all readers.

use crate::source::{Borrowed, Lent, copy_checked};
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
    time::Duration,
};
use uc_core::{VfsError, VfsResult};

#[derive(Default)]
struct State {
    ready: HashMap<usize, (u64, u64)>,
    end: Option<VfsResult<()>>,
    /// Without readers the decoder waits: the rest may never be needed.
    readers: usize,
}

pub struct Inner {
    file: Mutex<File>,
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
    /// What the decoder reads from.
    files: Vec<Lent>,
}

/// Dropping it stops the decoder; open readers keep working.
pub struct Spool(Arc<Inner>);

impl Drop for Spool {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
        let _s = self.0.state.lock();
        self.0.changed.notify_all();
    }
}

#[derive(Clone)]
pub struct SpoolWriter(Arc<Inner>);

impl SpoolWriter {
    pub fn check(&self) -> VfsResult<()> {
        let mut s = self.0.state.lock();
        while s.readers == 0 && !self.0.stop.load(Relaxed) {
            // This may take until the program ends.
            self.0.files.iter().for_each(Lent::close);
            self.0.changed.wait(&mut s);
        }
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
        files: Vec<Lent>,
        work: impl FnOnce(&SpoolWriter) -> VfsResult<()> + Send + 'static,
    ) -> VfsResult<Self> {
        let inner = Arc::new(Inner {
            file: Mutex::new(tempfile::tempfile_in(temp)?),
            state: Mutex::default(),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
            files: files.clone(),
        });
        let w = SpoolWriter(inner.clone());
        let files = Borrowed(files);
        std::thread::Builder::new().name("unpack".into()).spawn(move || {
            let _files = files;
            // Damaged data must not leave the readers waiting forever.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&w)))
                .unwrap_or_else(|_| Err(VfsError::io("the archive is damaged")));
            w.0.state.lock().end = Some(r);
            w.0.changed.notify_all();
        })?;
        Ok(Self(inner))
    }

    pub fn read(&self, index: usize) -> SpoolReader {
        self.0.state.lock().readers += 1;
        self.0.changed.notify_all();
        SpoolReader { inner: self.0.clone(), index, at: None }
    }
}

/// Decoding everything before the file may take minutes. Until it is there,
/// reading is "interrupted" again and again, so that the caller can give up.
pub struct SpoolReader {
    inner: Arc<Inner>,
    index: usize,
    /// Position and end, once they are known.
    at: Option<(u64, u64)>,
}

impl SpoolReader {
    fn find(&self) -> io::Result<(u64, u64)> {
        let mut s = self.inner.state.lock();
        for last in [false, true] {
            if let Some(&(start, len)) = s.ready.get(&self.index) {
                return Ok((start, start + len));
            }
            match &s.end {
                Some(Err(e)) => return Err(e.clone().into()),
                Some(Ok(())) => {
                    return Err(io::Error::other("the archive has no data for this file"));
                }
                None if last => {}
                None => drop(self.inner.changed.wait_for(&mut s, Duration::from_millis(100))),
            }
        }
        Err(io::ErrorKind::Interrupted.into())
    }
}

impl Drop for SpoolReader {
    fn drop(&mut self) {
        self.inner.state.lock().readers -= 1;
    }
}

impl Read for SpoolReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let (pos, end) = match self.at {
            Some(at) => at,
            None => *self.at.insert(self.find()?),
        };
        let n = (end - pos).min(b.len() as u64) as usize;
        if n == 0 {
            return Ok(0);
        }
        let mut f = self.inner.file.lock();
        f.seek(SeekFrom::Start(pos))?;
        let n = f.read(&mut b[..n])?;
        self.at = Some((pos + n as u64, end));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// Whoever reads must be able to give up while other files are unpacked.
    #[test]
    fn waiting_for_a_file_is_interrupted() {
        let (go, wait) = channel::<()>();
        let (started, runs) = channel();
        let d = tempfile::tempdir().unwrap();
        let spool = Spool::start(d.path(), Vec::new(), move |w| {
            started.send(()).unwrap();
            // Also goes on when the test has failed.
            let _ = wait.recv();
            w.entry(1, &mut &b"text"[..])
        })
        .unwrap();
        runs.recv().unwrap();
        let (tx, rx) = channel();
        let mut r = spool.read(1);
        std::thread::spawn(move || {
            let first = r.read(&mut [0; 10]).map_err(|e| e.kind());
            let _ = tx.send((first, r));
        });
        let (first, mut r) = rx.recv_timeout(Duration::from_secs(20)).expect("waits for ever");
        assert_eq!(first, Err(io::ErrorKind::Interrupted));
        go.send(()).unwrap();
        let mut text = String::new();
        r.read_to_string(&mut text).unwrap();
        assert_eq!(text, "text");
    }
}
