//! Copying one regular file as fast as the system allows, without ever
//! exposing a partial result.
//!
//! Data goes to a temporary file next to the target. Only a complete copy with
//! its attributes is renamed into place, so an error, a cancelled job or a
//! power failure leaves the original target untouched.

use crate::{LocalVfs, aligned::*, platform};
use std::{
    cell::Cell,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
};
use uc_core::{FileMetadata, Vfs, VfsError, VfsErrorKind, VfsPath, VfsResult, config::IoConfig};

#[derive(Debug, Clone, Default)]
pub struct CopyOptions {
    pub overwrite: bool,
    pub io: IoConfig,
    /// Owner and access list on Windows.
    pub security: bool,
    /// The target that may be replaced. Another version of it is left alone.
    pub agreed: Option<FileMetadata>,
    /// The only version of the source that may be copied. Any other, or a change
    /// meanwhile, is an error, and nothing gets to the target. Without it the
    /// newer or mixed content is better than none.
    pub only_version: Option<FileMetadata>,
    /// The source will be deleted. Servers may tell only at the end that they
    /// had no room for the data.
    pub settle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Copy-on-write, no data moved.
    Clone,
    /// In-kernel copy.
    Kernel,
    /// Only the data ranges of a sparse file.
    Sparse,
    /// Cache bypassed on at least one side, reader and writer in parallel.
    Direct,
    Buffered,
}

#[derive(Debug, Clone)]
pub struct CopyReport {
    /// A move must not remove the source: somebody wrote to it meanwhile, so
    /// the copy may be mixed or old, or a further stream could not be copied.
    pub keep_source: bool,
    pub strategy: Strategy,
    pub bytes: u64,
    /// The data is complete, but e.g. an attribute could not be kept.
    pub warnings: Vec<String>,
}

/// Called with the bytes just transferred. May block (pause, speed limit) and
/// aborts the copy by returning an error.
pub type Progress<'a> = &'a (dyn Fn(u64) -> VfsResult<()> + Sync);

/// Deletes the temporary file unless the copy was completed.
struct TempFile {
    path: PathBuf,
    keep: bool,
    /// Which file it is, as soon as it exists.
    made: Cell<Option<(u64, u64)>>,
}

impl TempFile {
    /// Without the time of creation, which macOS changes with the others.
    fn id(&self) -> Option<(u64, u64)> {
        let m = LocalVfs.symlink_metadata(&VfsPath::local(&self.path)).ok()?;
        m.id.map(|i| (i.dev, i.ino))
    }
    /// A copy may be paused for hours. Somebody else's file in its place must
    /// neither become the copy nor be deleted.
    fn is_foreign(&self) -> bool {
        self.made.get().is_some_and(|made| self.id().is_some_and(|now| now != made))
    }
    fn check(&self) -> VfsResult<()> {
        // Gone counts as well: then there is nothing to rename.
        if self.made.get().is_none_or(|made| self.id() == Some(made)) {
            return Ok(());
        }
        let m = "another program has replaced the unfinished copy";
        Err(VfsError::io(m).at(self.path.display()))
    }
}
impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.keep && !self.is_foreign() && !is_removed(&self.path) {
            ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).push(self.path.clone());
        }
    }
}

/// Temporary files that could not be deleted, because their disk or server
/// was gone. They go when somebody copies to the same place again.
static ORPHANS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn remove_orphans(dir: &Path) {
    let lock = || ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
    // Deleting may take long, and others must not wait for it.
    let here: Vec<_> = lock().extract_if(.., |p| p.parent() == Some(dir)).collect();
    let left: Vec<_> = here.into_iter().filter(|p| !is_removed(p)).collect();
    lock().extend(left);
}

/// Nothing is there any more, or never was. On a disk that was pulled out a
/// file cannot be found either, but comes back with it.
fn is_removed(p: &Path) -> bool {
    match platform::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => p.parent().is_some_and(Path::is_dir),
        r => r.is_ok(),
    }
}

/// `new` is about to replace `old`: who may read it stays the same.
pub fn keep_access(old: &Path, new: &Path) {
    platform::keep_access(old, new);
}

/// Written to the medium, so that it is read from there again.
pub fn settle(path: &Path) -> io::Result<()> {
    let f = File::options().write(true).open(path)?;
    f.sync_all()?;
    platform::drop_cache(&f);
    Ok(())
}

pub use uc_core::vfs::{TEMP_PREFIX, temp_name};

pub fn copy_file(
    src: &Path,
    dst: &Path,
    opts: &CopyOptions,
    progress: Progress,
) -> VfsResult<CopyReport> {
    let (src, dst) = (&*platform::native(src), &*platform::native(dst));
    let dst_err = |e: io::Error| VfsError::from(platform::explain(dst, e)).at(dst.display());
    let src_err = |e: io::Error| VfsError::from(platform::explain(src, e)).at(src.display());

    if !opts.overwrite && dst.symlink_metadata().is_ok() {
        return Err(dst_err(io::ErrorKind::AlreadyExists.into()));
    }
    let (probe, _) = platform::open_source(src, false).map_err(src_err)?;
    let before = probe.metadata().map_err(src_err)?;
    if !before.is_file() {
        return Err(
            VfsError::new(VfsErrorKind::Unsupported, "not a regular file").at(src.display())
        );
    }
    // On Windows this looks the file up by name, so it must not wait.
    let meta = platform::convert(&before, src);
    if opts.only_version.as_ref().is_some_and(|v| !meta.is_same_version(v)) {
        return Err(VfsError::io("the source has changed").at(src.display()));
    }
    let id = meta.id;
    if let (Some(a), Ok(b)) = (id, dst.symlink_metadata())
        && platform::convert(&b, dst).id == Some(a)
    {
        return Err(VfsError::new(
            VfsErrorKind::InvalidInput,
            "source and target are the same file",
        )
        .at(dst.display()));
    }
    let dir = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    remove_orphans(dir);
    let mut tmp = TempFile { path: temp_name(dir), keep: false, made: Cell::new(None) };
    let mut warnings = Vec::new();

    let size = before.len();
    let ctx = Ctx { src, tmp: &tmp.path, temp: &tmp, size, opts, progress };
    let (strategy, bytes, hash) = ctx.transfer(&probe, &before)?;

    if let Some(hash) = hash {
        ctx.verify(hash)?;
    }
    // Looked up by name: many programs save by putting a new file in place.
    let after = std::fs::metadata(src).map_err(src_err)?;
    let changed = after.len() != size
        || after.modified().ok() != before.modified().ok()
        || platform::convert(&after, src).id != id;
    if changed && opts.only_version.is_some() {
        return Err(VfsError::io("the source has changed").at(src.display()));
    }
    if changed {
        warnings.push("the source changed while it was being copied".into());
    } else if bytes < size {
        return Err(
            VfsError::io(format!("only {bytes} of {size} bytes could be read")).at(src.display())
        );
    }
    tmp.check()?;
    let extended = opts.io.copy_extended;
    let whole =
        platform::copy_attributes(src, &tmp.path, extended, &mut warnings, &|| progress(0))?;
    // Times before mode: a read-only file could no longer be touched.
    if let Err(e) = set_times(&tmp.path, &before) {
        warnings.push(format!("timestamps not kept: {e}"));
    }
    if let Err(e) = platform::copy_mode(&before, &tmp.path) {
        warnings.push(format!("permissions not kept: {e}"));
    }
    if opts.security {
        platform::copy_security(src, &tmp.path, &mut warnings);
    } else if opts.overwrite {
        platform::keep_security(dst, &tmp.path, &mut warnings);
    }
    if let Some(a) = &opts.agreed {
        match LocalVfs.symlink_metadata(&VfsPath::local(dst)) {
            Ok(now) if now.is_same_version(a) => {}
            Err(e) if e.kind == VfsErrorKind::NotFound => {}
            Ok(_) => {
                let e = VfsError::new(VfsErrorKind::AlreadyExists, "the target has changed");
                return Err(e.at(dst.display()));
            }
            // Not known is not the same as unchanged.
            Err(e) => return Err(e),
        }
    }
    tmp.check()?;
    if opts.overwrite {
        platform::rename_replace(&tmp.path, dst)
    } else {
        platform::rename_exclusive(&tmp.path, dst)
    }
    .map_err(dst_err)?;
    tmp.keep = true;
    platform::finish(src, &before, dst, opts.security, &mut warnings);
    Ok(CopyReport { strategy, bytes, keep_source: changed || !whole, warnings })
}

struct Ctx<'a> {
    src: &'a Path,
    tmp: &'a Path,
    temp: &'a TempFile,
    size: u64,
    opts: &'a CopyOptions,
    progress: Progress<'a>,
}

impl Ctx<'_> {
    fn src_err(&self, e: io::Error) -> VfsError {
        VfsError::from(e).at(self.src.display())
    }
    fn dst_err(&self, e: io::Error) -> VfsError {
        VfsError::from(e).at(self.tmp.parent().unwrap_or(self.tmp).display())
    }

    fn transfer(
        &self,
        probe: &File,
        meta: &std::fs::Metadata,
    ) -> VfsResult<(Strategy, u64, Option<blake3::Hash>)> {
        let io = &self.opts.io;
        let verify = io.verify_after_copy;
        (self.progress)(0)?;
        // Verification must see the bytes, so it rules out in-kernel copies.
        // An empty file that a step has left for the next one. On a server each
        // new file and each deleted one takes its time.
        let mut empty = None;
        if io.use_clone && !verify && self.size > 0 {
            let (done, file) = platform::try_clone(probe, self.tmp).map_err(|e| self.dst_err(e))?;
            if file.is_some() {
                self.temp.made.set(self.temp.id());
            }
            if done {
                (self.progress)(self.size)?;
                return Ok((Strategy::Clone, self.size, None));
            }
            empty = file;
        }
        let allocated = platform::convert(meta, self.src).allocated;
        if allocated.is_some_and(|a| a + (ALIGN as u64) <= self.size)
            && let Some(segments) = platform::data_segments(probe, self.size)
            && segments.iter().map(|s| s.1).sum::<u64>() < self.size
        {
            let dst = self.plain(empty.take())?;
            // FAT has no such files.
            if platform::make_sparse(&dst).is_ok() {
                return self.sparse(probe, dst, &segments, verify);
            }
            empty = Some(dst);
        }
        let direct = io.direct_io_threshold > 0 && self.size >= io.direct_io_threshold;
        // The kernel shares the data of both files where it can, so without
        // clones it may copy only what would otherwise go through a network.
        let kernel = io.use_clone || platform::is_network(self.tmp);
        if kernel && !verify && !direct && self.size > 0 {
            let dst = self.plain(empty.take())?;
            if let Some(n) = self.kernel(probe, &dst)? {
                self.settle(&dst)?;
                return Ok((Strategy::Kernel, n, None));
            }
            empty = Some(dst);
        }
        let dst = match empty {
            Some(f) if direct => {
                drop(f);
                std::fs::remove_file(self.tmp).map_err(|e| self.dst_err(e))?;
                self.create(true)?
            }
            Some(f) => (f, false),
            None => self.create(direct)?,
        };
        self.pipeline(dst, direct, verify)
    }

    fn plain(&self, empty: Option<File>) -> VfsResult<File> {
        empty.map_or_else(|| Ok(self.create(false)?.0), Ok)
    }

    fn create(&self, direct: bool) -> VfsResult<(File, bool)> {
        let r = platform::create_dest(self.tmp, direct).map_err(|e| self.dst_err(e))?;
        self.temp.made.set(self.temp.id());
        Ok(r)
    }

    /// Errors that a server reports on closing are lost otherwise.
    fn settle(&self, dst: &File) -> VfsResult<()> {
        if self.opts.settle && platform::is_network(self.tmp) {
            dst.sync_all().map_err(|e| self.dst_err(e))?;
        }
        Ok(())
    }

    /// `None`: refused before the first byte.
    fn kernel(&self, src: &File, dst: &File) -> VfsResult<Option<u64>> {
        let mut pos = 0;
        loop {
            let chunk = self.opts.io.buffer_size.max(ALIGN);
            match platform::kernel_copy(src, dst, pos, chunk).map_err(|e| self.dst_err(e))? {
                Some(0) if pos == 0 && self.size > 0 => return Ok(None),
                Some(0) => return Ok(Some(pos)),
                Some(n) => {
                    pos += n as u64;
                    (self.progress)(n as u64)?;
                }
                None if pos == 0 => return Ok(None),
                None => {
                    return Err(VfsError::io("the kernel stopped copying").at(self.src.display()));
                }
            }
        }
    }

    fn sparse(
        &self,
        mut src: &File,
        mut dst: File,
        segments: &[(u64, u64)],
        verify: bool,
    ) -> VfsResult<(Strategy, u64, Option<blake3::Hash>)> {
        dst.set_len(self.size).map_err(|e| self.dst_err(e))?;
        let mut buf = AlignedBuf::new(self.opts.io.buffer_size);
        let mut hash = verify.then(blake3::Hasher::new);
        let mut pos = 0;
        for &(start, len) in segments {
            self.hole(hash.as_mut(), start - pos)?;
            src.seek(SeekFrom::Start(start)).map_err(|e| self.src_err(e))?;
            dst.seek(SeekFrom::Start(start)).map_err(|e| self.dst_err(e))?;
            let mut left = len;
            while left > 0 {
                let want = left.min(buf.capacity() as u64) as usize;
                let n = src.read(&mut buf.space()[..want]).map_err(|e| self.src_err(e))?;
                if n == 0 {
                    return Err(VfsError::io("the file got shorter").at(self.src.display()));
                }
                buf.len = n;
                dst.write_all(buf.data()).map_err(|e| self.dst_err(e))?;
                if let Some(h) = &mut hash {
                    h.update(buf.data());
                }
                left -= n as u64;
                (self.progress)(n as u64)?;
            }
            pos = start + len;
        }
        self.hole(hash.as_mut(), self.size - pos)?;
        if verify {
            dst.sync_all().map_err(|e| self.dst_err(e))?;
        } else {
            self.settle(&dst)?;
        }
        Ok((Strategy::Sparse, self.size, hash.map(|h| h.finalize())))
    }

    /// Holes count as done, otherwise the bar would never reach 100 %. A checksum
    /// of terabytes of zeros takes its time.
    fn hole(&self, hash: Option<&mut blake3::Hasher>, mut n: u64) -> VfsResult<()> {
        let Some(h) = hash else { return (self.progress)(n) };
        let zeros = vec![0; 1 << 20];
        while n > 0 {
            let k = n.min(zeros.len() as u64);
            h.update(&zeros[..k as usize]);
            (self.progress)(k)?;
            n -= k;
        }
        Ok(())
    }

    /// Reader thread and writer connected by a bounded queue of aligned
    /// buffers: on two disks, both work at the same time.
    fn pipeline(
        &self,
        (dst, mut dst_direct): (File, bool),
        want_direct: bool,
        verify: bool,
    ) -> VfsResult<(Strategy, u64, Option<blake3::Hash>)> {
        let (file, src_direct) =
            platform::open_source(self.src, want_direct).map_err(|e| self.src_err(e))?;
        let mut src = Input { file, direct: src_direct, path: self.src, pos: 0 };
        if self.size >= 1 << 20 {
            platform::preallocate(&dst, self.size).map_err(|e| self.dst_err(e))?;
        }
        let mut dst = Some(dst);
        let small = self.size < self.opts.io.buffer_size as u64;
        let cap = if small { self.size as usize + 1 } else { self.opts.io.buffer_size };

        let mut write = |b: &[u8], end: bool| -> io::Result<()> {
            let f = dst.as_mut().expect("open");
            if !dst_direct {
                return f.write_all(b);
            }
            let pos = f.stream_position()?;
            if !end && b.len().is_multiple_of(ALIGN) {
                match f.write_all(b) {
                    // Direct I/O accepted at open, refused at write (FUSE, some
                    // network file systems).
                    Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
                    r => return r,
                }
            }
            // The unaligned tail, or the fallback above.
            let mut plain = platform::leave_direct(dst.take().expect("open"), self.tmp)?;
            dst_direct = false;
            plain.seek(SeekFrom::Start(pos))?;
            let r = plain.write_all(b);
            dst = Some(plain);
            r
        };

        let mut hash = verify.then(blake3::Hasher::new);
        let mut total = 0;
        if small {
            // Not worth a thread.
            let mut buf = AlignedBuf::new(cap);
            loop {
                buf.len = src.fill(buf.space()).map_err(|e| self.src_err(e))?;
                let end = buf.len < buf.capacity();
                write(buf.data(), end).map_err(|e| self.dst_err(e))?;
                if let Some(h) = &mut hash {
                    h.update(buf.data());
                }
                total += buf.len as u64;
                (self.progress)(buf.len as u64)?;
                if end {
                    break;
                }
            }
        } else {
            const DEPTH: usize = 4;
            std::thread::scope(|s| -> VfsResult<()> {
                let (full_tx, full_rx) =
                    mpsc::sync_channel::<io::Result<(AlignedBuf, bool)>>(DEPTH);
                let (empty_tx, empty_rx) = mpsc::channel::<AlignedBuf>();
                for _ in 0..DEPTH {
                    let _ = empty_tx.send(AlignedBuf::new(cap));
                }
                let src = &mut src;
                s.spawn(move || {
                    // Ends when the writer hangs up or the file does.
                    while let Ok(mut b) = empty_rx.recv() {
                        let r = src.fill(b.space());
                        let end = !matches!(r, Ok(n) if n == b.capacity());
                        let item = r.map(|n| {
                            b.len = n;
                            (b, end)
                        });
                        if full_tx.send(item).is_err() || end {
                            break;
                        }
                    }
                });
                while let Ok(item) = full_rx.recv() {
                    let (b, end) = item.map_err(|e| self.src_err(e))?;
                    write(b.data(), end).map_err(|e| self.dst_err(e))?;
                    if let Some(h) = &mut hash {
                        h.update(b.data());
                    }
                    total += b.len as u64;
                    (self.progress)(b.len as u64)?;
                    let _ = empty_tx.send(b);
                }
                Ok(())
            })?;
        }
        let dst_was_direct = dst_direct || (want_direct && src_direct);
        let dst = match dst {
            Some(d) if dst_direct => platform::leave_direct(d, self.tmp),
            Some(d) => Ok(d),
            None => Err(io::Error::other("target handle lost")),
        }
        .map_err(|e| self.dst_err(e))?;
        // The source may have shrunk after space was reserved.
        dst.set_len(total).map_err(|e| self.dst_err(e))?;
        if want_direct || verify {
            dst.sync_all().map_err(|e| self.dst_err(e))?;
            platform::drop_cache(&dst);
            platform::drop_cache(&src.file);
        } else {
            self.settle(&dst)?;
        }
        let s = if dst_was_direct { Strategy::Direct } else { Strategy::Buffered };
        Ok((s, total, hash.map(|h| h.finalize())))
    }

    /// Read the copy back from the medium, not from the cache.
    fn verify(&self, expected: blake3::Hash) -> VfsResult<()> {
        let (file, direct) = platform::open_source(self.tmp, true).map_err(|e| self.dst_err(e))?;
        platform::drop_cache(&file);
        let mut f = Input { file, direct, path: self.tmp, pos: 0 };
        let mut buf = AlignedBuf::new(self.opts.io.buffer_size);
        let mut h = blake3::Hasher::new();
        loop {
            let n = f.fill(buf.space()).map_err(|e| self.dst_err(e))?;
            h.update(&buf.space()[..n]);
            (self.progress)(0)?;
            if n < buf.capacity() {
                break;
            }
        }
        if h.finalize() != expected {
            return Err(VfsError::io("verification failed: the copy differs from the source")
                .at(self.src.display()));
        }
        Ok(())
    }
}

struct Input<'a> {
    file: File,
    direct: bool,
    path: &'a Path,
    /// Windows cannot tell an unaligned position of a direct handle.
    pos: u64,
}

impl Input<'_> {
    fn leave_direct(&mut self) -> io::Result<()> {
        // The same open file where possible: another one may have its name now.
        if cfg!(windows) {
            self.file = platform::open_source(self.path, false)?.0;
        } else {
            self.file = platform::leave_direct(self.file.try_clone()?, self.path)?;
        }
        self.file.seek(SeekFrom::Start(self.pos))?;
        self.direct = false;
        Ok(())
    }

    /// Read until the buffer is full or the file ends.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.file.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => {
                    n += k;
                    self.pos += k as u64;
                    // Most likely the end of the file, but network and FUSE
                    // file systems may also return less than was asked for.
                    // Direct I/O cannot go on from an unaligned position.
                    if self.direct && k % ALIGN != 0 {
                        self.leave_direct()?;
                    }
                }
                // Accepted at open, refused at read, as in `pipeline`.
                Err(e) if self.direct && e.kind() == io::ErrorKind::InvalidInput => {
                    self.leave_direct()?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(n)
    }
}

/// Access and modification time of `m`, for files and directories.
pub(crate) fn set_times(path: &Path, m: &std::fs::Metadata) -> io::Result<()> {
    std::fs::set_times(path, platform::times(m)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftovers_are_remembered_only_while_they_exist() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("disk").join("x");
        // The whole disk is gone: it may come back.
        assert!(!is_removed(&p));
        std::fs::create_dir(p.parent().unwrap()).unwrap();
        assert!(is_removed(&p));
        std::fs::write(&p, "x").unwrap();
        assert!(is_removed(&p) && !p.exists());
    }

    #[test]
    fn failed_append_is_taken_back() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        std::fs::write(&p, "one").unwrap();
        let stop = |_| Err(VfsError::cancelled());
        assert!(crate::local::append(&p, &mut &b"two"[..], &stop).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"one");
        // Somebody else has written more than we did.
        let other = |_| {
            std::fs::write(&p, "something longer").unwrap();
            Err(VfsError::cancelled())
        };
        assert!(crate::local::append(&p, &mut &b"two"[..], &other).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"something longer");
        crate::local::append(&p, &mut &b"!"[..], &|_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"something longer!");
    }
}
