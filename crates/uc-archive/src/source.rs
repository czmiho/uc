//! Random access to the archive file, wherever it is stored.

use parking_lot::Mutex;
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
};
use uc_core::{ReadSeek, VfsError, VfsPath, VfsRef, VfsResult};
use uc_i18n::t;

type Open = dyn Fn() -> VfsResult<Box<dyn ReadSeek>> + Send + Sync;
pub type Check<'a> = &'a dyn Fn() -> VfsResult<()>;

/// Each clone is an independent reader that opens the file on first use.
pub struct Source {
    open: Arc<Open>,
    /// Buffered, since some decoders ask for single bytes. The mutex is never
    /// locked; it makes the type shareable.
    file: Mutex<Option<BufReader<Box<dyn ReadSeek>>>>,
    pub len: u64,
}

impl Clone for Source {
    fn clone(&self) -> Self {
        Self { open: self.open.clone(), file: Mutex::new(None), len: self.len }
    }
}

impl Source {
    /// Remote files and members of other archives are first copied to a
    /// temporary file, because reading an archive means jumping around in it.
    pub fn open(vfs: &VfsRef, path: &VfsPath, temp: &Path, check: Check) -> VfsResult<Self> {
        if vfs.capabilities().random_access && !vfs.capabilities().remote {
            let (vfs, path) = (vfs.clone(), path.clone());
            let seen = vfs.metadata(&path)?;
            let mut s = Self {
                open: Arc::new(move || {
                    let f = vfs.open_seek(&path)?;
                    // Places in it are known from the time it was listed.
                    if !vfs.metadata(&path)?.is_same_version(&seen) {
                        return Err(VfsError::io(t!("error-archive-stale")).at(&path));
                    }
                    Ok(f)
                }),
                file: Mutex::new(None),
                len: 0,
            };
            s.len = s.seek(SeekFrom::End(0))?;
            // An open file would keep its disk from being ejected.
            return Ok(s.clone());
        }
        let mut t = tempfile::NamedTempFile::new_in(temp)?;
        copy_checked(&mut *vfs.open_read(path, 0)?, &mut t, check)?;
        Self::from_temp(t)
    }

    pub(crate) fn from_reader(
        open: impl Fn() -> VfsResult<Box<dyn ReadSeek>> + Send + Sync + 'static,
        len: u64,
    ) -> Self {
        Self { open: Arc::new(open), file: Mutex::new(None), len }
    }

    pub(crate) fn from_bytes(b: Vec<u8>) -> Self {
        let (len, b) = (b.len() as u64, Arc::<[u8]>::from(b));
        Self::from_reader(move || Ok(Box::new(io::Cursor::new(b.clone()))), len)
    }

    pub fn from_temp(t: tempfile::NamedTempFile) -> VfsResult<Self> {
        let len = t.as_file().metadata()?.len();
        // Dropping the last clone deletes the file.
        let t = Arc::new(t.into_temp_path());
        Ok(Self {
            open: Arc::new(move || Ok(Box::new(TempReader(File::open(&*t)?, t.clone())))),
            file: Mutex::new(None),
            len,
        })
    }

    fn get(&mut self) -> io::Result<&mut BufReader<Box<dyn ReadSeek>>> {
        let f = self.file.get_mut();
        if f.is_none() {
            *f = Some(BufReader::with_capacity(64 << 10, (self.open)()?));
        }
        Ok(f.as_mut().expect("opened above"))
    }
}

/// For a decoder that never gives its reader back. It can be closed from outside
/// at any time and opens itself again, at the same place.
#[derive(Clone)]
pub struct Lent(Arc<Mutex<(Source, u64)>>);

impl Lent {
    pub fn new(s: Source) -> Self {
        Self(Arc::new(Mutex::new((s, 0))))
    }
    pub fn close(&self) {
        *self.0.lock().0.file.get_mut() = None;
    }
}
impl Read for Lent {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let (s, at) = &mut *self.0.lock();
        if s.file.get_mut().is_none() {
            s.seek(SeekFrom::Start(*at))?;
        }
        let n = s.read(b)?;
        *at += n as u64;
        Ok(n)
    }
}
impl Seek for Lent {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        let (s, at) = &mut *self.0.lock();
        let p = match p {
            SeekFrom::Current(n) => SeekFrom::Start(at.saturating_add_signed(n)),
            p => p,
        };
        *at = s.seek(p)?;
        Ok(*at)
    }
}

/// Closes them when it goes away.
pub struct Borrowed(pub Vec<Lent>);

impl Drop for Borrowed {
    fn drop(&mut self) {
        self.0.iter().for_each(Lent::close);
    }
}

/// Keeps the temporary file alive while someone reads it.
struct TempReader(File, #[allow(dead_code)] Arc<tempfile::TempPath>);

impl Read for TempReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Seek for TempReader {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        self.0.seek(p)
    }
}

impl Read for Source {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.get()?.read(b)
    }
}
impl Seek for Source {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        self.get()?.seek(p)
    }
}

pub fn copy_checked(r: &mut dyn Read, w: &mut dyn io::Write, check: Check) -> VfsResult<u64> {
    let mut buf = vec![0; 256 << 10];
    let mut total = 0;
    loop {
        check()?;
        let n = match r.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            n => n?,
        };
        if n == 0 {
            return Ok(total);
        }
        w.write_all(&buf[..n])?;
        total += n as u64;
    }
}
