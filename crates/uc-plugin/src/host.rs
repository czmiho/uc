use std::{
    ffi::{CStr, OsStr, c_char, c_int, c_void},
    fs::File,
    io::{BufRead, Write},
    mem::{size_of, transmute_copy, zeroed},
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    ptr::{null, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
};

use uc_plugin::protocol::*;
use windows_sys::Win32::{
    Foundation::{FARPROC, GetLastError, HMODULE},
    Globalization::{CP_ACP, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte},
    Storage::FileSystem::GetShortPathNameW,
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle},
        Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
        },
        LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW},
    },
};

type Handle = *mut c_void;

/// Lengths of the names in the structures of the interface.
const NAME: usize = 1024;
const OLD_NAME: usize = 260;

#[repr(C)]
struct OpenData {
    /// `char*` or `WCHAR*`
    name: *const c_void,
    mode: c_int,
    result: c_int,
    comment: *mut c_void,
    comment_buffer: c_int,
    comment_size: c_int,
    comment_state: c_int,
}

#[repr(C)]
struct HeaderEx<C> {
    archive: [C; NAME],
    name: [C; NAME],
    flags: c_int,
    packed: u32,
    packed_high: u32,
    size: u32,
    size_high: u32,
    host_os: c_int,
    crc: c_int,
    time: c_int,
    version: c_int,
    method: c_int,
    attributes: c_int,
    comment: *mut c_char,
    comment_buffer: c_int,
    comment_size: c_int,
    comment_state: c_int,
    reserved: [c_char; 1024],
}

#[repr(C)]
struct Header {
    archive: [u8; OLD_NAME],
    name: [u8; OLD_NAME],
    flags: c_int,
    packed: c_int,
    size: c_int,
    host_os: c_int,
    crc: c_int,
    time: c_int,
    version: c_int,
    method: c_int,
    attributes: c_int,
    comment: *mut c_char,
    comment_buffer: c_int,
    comment_size: c_int,
    comment_state: c_int,
}

#[repr(C)]
struct DefaultParams {
    size: c_int,
    version_low: u32,
    version_high: u32,
    ini: [u8; 260],
}

type OpenFn = unsafe extern "system" fn(*mut OpenData) -> Handle;
type CloseFn = unsafe extern "system" fn(Handle) -> c_int;
type HeaderFn = unsafe extern "system" fn(Handle, *mut c_void) -> c_int;
type ProcessFn = unsafe extern "system" fn(Handle, c_int, *const c_void, *const c_void) -> c_int;
type CallbackFn = unsafe extern "system" fn(Handle, *const c_void);
type RecognizeFn = unsafe extern "system" fn(*const c_void) -> c_int;
type FlagsFn = unsafe extern "system" fn() -> c_int;
type ParamsFn = unsafe extern "system" fn(*mut DefaultParams);

/// A function with its Unicode variant, which is used when there is one.
#[derive(Clone, Copy)]
struct Either<F> {
    f: F,
    wide: bool,
}

#[derive(Clone, Copy)]
enum Headers {
    ExW(HeaderFn),
    Ex(HeaderFn),
    Old(HeaderFn),
}

struct Wcx {
    open: Either<OpenFn>,
    header: Headers,
    process: Either<ProcessFn>,
    close: CloseFn,
    volume: Option<Either<CallbackFn>>,
    progress: Option<Either<CallbackFn>>,
    recognize: Option<Either<RecognizeFn>>,
}

static OUT: OnceLock<Mutex<File>> = OnceLock::new();
static CANCELLED: AtomicBool = AtomicBool::new(false);

fn send(r: &Reply) {
    let mut line = serde_json::to_vec(r).unwrap();
    line.push(b'\n');
    let mut out = OUT.get().unwrap().lock().unwrap();
    // Nobody is left to work for.
    if out.write_all(&line).is_err() {
        std::process::exit(0);
    }
}

pub fn run() {
    // Plugins may print something. Their output goes elsewhere before any of
    // them is loaded, so that it does not get among the replies.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        let out = File::from_raw_handle(GetStdHandle(STD_OUTPUT_HANDLE));
        SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE));
        OUT.set(Mutex::new(out)).unwrap();
    }
    send(&Reply::Hello { version: VERSION, bits: usize::BITS });
    let (tx, rx) = mpsc::channel();
    // Its own thread, so that cancelling works and the helper ends with its
    // parent even when the plugin is stuck.
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str(&line) {
                Ok(Request::Cancel) => CANCELLED.store(true, SeqCst),
                r => _ = tx.send(r.ok()),
            }
        }
        std::process::exit(0);
    });
    // All calls come from this one thread; few plugins are thread-safe.
    let mut plugin = None;
    for r in rx {
        let done = match (r, &plugin) {
            (None, _) => Err((Failure::BadRequest, 0)),
            (Some(Request::Load { plugin: file, ini }), _) => load(&file, &ini).map(|(w, p)| {
                plugin = Some(w);
                Reply::Loaded(p)
            }),
            (Some(_), None) => Err((Failure::NotLoaded, 0)),
            (Some(Request::List { archive }), Some(p)) => p.list(&archive),
            (Some(Request::Extract { archive, items }), Some(p)) => p.extract(&archive, &items),
            (Some(Request::Recognize { file }), Some(p)) => Ok(p.recognize(&file)),
            (Some(Request::Cancel), _) => continue,
        };
        // Before the reply: a later one belongs to the next request.
        CANCELLED.store(false, SeqCst);
        send(&done.unwrap_or_else(|(what, code)| Reply::Failed { what, code }));
    }
}

type Outcome<T = Reply> = Result<T, (Failure, i32)>;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0]).collect()
}

/// In the code page of the system, `None` when it lacks some of the characters.
fn ansi_exact(w: &[u16]) -> Option<Vec<u8>> {
    unsafe {
        let mut lost = 0;
        let mut b = vec![0u8; w.len() * 4];
        // A code page of UTF-8 does not allow asking about losses.
        let mut n = WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            w.as_ptr(),
            w.len() as i32,
            b.as_mut_ptr(),
            b.len() as i32,
            null(),
            &mut lost,
        );
        if n == 0 {
            lost = 0;
            n = WideCharToMultiByte(
                CP_ACP,
                0,
                w.as_ptr(),
                w.len() as i32,
                b.as_mut_ptr(),
                b.len() as i32,
                null(),
                null_mut(),
            );
        }
        b.truncate(n as usize);
        (n > 0 && lost == 0).then_some(b)
    }
}

/// The 8.3 name of something that exists.
fn short(w: &[u16]) -> Option<Vec<u8>> {
    let mut short = vec![0u16; 1024];
    let n =
        unsafe { GetShortPathNameW(w.as_ptr(), short.as_mut_ptr(), short.len() as u32) } as usize;
    if n == 0 || n >= short.len() {
        return None;
    }
    short.truncate(n + 1);
    ansi_exact(&short)
}

/// A path for a function without Unicode; the short name helps where the code
/// page does not have the characters.
fn ansi_path(s: &str) -> Vec<u8> {
    let w = wide(s);
    ansi_exact(&w)
        .or_else(|| short(&w))
        // A file to be written has no short name yet, its directory does.
        .or_else(|| {
            let (dir, name) = s.rsplit_once('\\')?;
            let mut p = short(&wide(dir))?;
            p.pop();
            p.push(b'\\');
            p.extend(ansi_exact(&wide(name))?);
            Some(p)
        })
        // The plugin then says that there is no such file.
        .unwrap_or_else(|| {
            s.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).chain([0]).collect()
        })
}

fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|c| *c == 0).unwrap_or(w.len())])
}

fn from_ansi(b: &[u8]) -> String {
    let b = &b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())];
    if b.is_empty() {
        return String::new();
    }
    let mut w = vec![0u16; b.len()];
    let n = unsafe {
        MultiByteToWideChar(CP_ACP, 0, b.as_ptr(), b.len() as i32, w.as_mut_ptr(), w.len() as i32)
    };
    String::from_utf16_lossy(&w[..n as usize])
}

/// A path in the form that the function takes; it must outlive the call.
enum Text {
    Wide(Vec<u16>),
    Ansi(Vec<u8>),
}

impl Text {
    fn new(s: &str, unicode: bool) -> Self {
        if unicode { Self::Wide(wide(s)) } else { Self::Ansi(ansi_path(s)) }
    }
    fn ptr(&self) -> *const c_void {
        match self {
            Self::Wide(w) => w.as_ptr().cast(),
            Self::Ansi(b) => b.as_ptr().cast(),
        }
    }
}

/// SAFETY: `F` must be the type of the function of that name.
unsafe fn find<F: Copy>(m: HMODULE, name: &CStr) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<FARPROC>()) };
    let f = unsafe { GetProcAddress(m, name.as_ptr().cast()) };
    f.map(|f| unsafe { transmute_copy(&f) })
}

/// SAFETY: as `find`.
unsafe fn either<F: Copy>(m: HMODULE, unicode: &CStr, ansi: &CStr) -> Option<Either<F>> {
    unsafe {
        find(m, unicode)
            .map(|f| Either { f, wide: true })
            .or_else(|| find(m, ansi).map(|f| Either { f, wide: false }))
    }
}

/// The plugin is never unloaded, the whole process ends instead.
fn load(file: &str, ini: &str) -> Outcome<(Wcx, Plugin)> {
    unsafe {
        // The other search path finds the libraries lying next to the plugin.
        let m = LoadLibraryExW(wide(file).as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        if m.is_null() {
            return Err((Failure::Load, GetLastError() as i32));
        }
        if let Some(f) = find::<ParamsFn>(m, c"PackSetDefaultParams") {
            let mut p = DefaultParams {
                size: size_of::<DefaultParams>() as c_int,
                version_low: 22,
                version_high: 2,
                ini: [0; 260],
            };
            let ini = ansi_path(ini);
            if ini.len() <= p.ini.len() {
                p.ini[..ini.len()].copy_from_slice(&ini);
            }
            f(&mut p);
        }
        let missing = (Failure::NotAPlugin, 0);
        let header = find(m, c"ReadHeaderExW")
            .map(Headers::ExW)
            .or_else(|| find(m, c"ReadHeaderEx").map(Headers::Ex))
            .or_else(|| find(m, c"ReadHeader").map(Headers::Old))
            .ok_or(missing)?;
        let w = Wcx {
            open: either(m, c"OpenArchiveW", c"OpenArchive").ok_or(missing)?,
            header,
            process: either(m, c"ProcessFileW", c"ProcessFile").ok_or(missing)?,
            close: find(m, c"CloseArchive").ok_or(missing)?,
            volume: either(m, c"SetChangeVolProcW", c"SetChangeVolProc"),
            progress: either(m, c"SetProcessDataProcW", c"SetProcessDataProc"),
            recognize: either(m, c"CanYouHandleThisFileW", c"CanYouHandleThisFile"),
        };
        let flags = |name| find::<FlagsFn>(m, name).map_or(0, |f| f());
        let p = Plugin {
            caps: flags(c"GetPackerCaps"),
            background: flags(c"GetBackgroundFlags"),
            unicode: w.open.wide,
        };
        Ok((w, p))
    }
}

/// The same for both variants, the name of the file is not used.
unsafe extern "system" fn on_progress(_name: *const c_void, size: c_int) -> c_int {
    send(&Reply::Progress { size });
    c_int::from(!CANCELLED.load(SeqCst))
}

/// Mode 0 asks where the next volume is, which nobody can answer here; mode 1
/// only announces it.
unsafe extern "system" fn on_volume(_name: *const c_void, mode: c_int) -> c_int {
    c_int::from(mode == 1)
}

struct Opened<'a>(&'a Wcx, Handle);

impl Drop for Opened<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.close)(self.1) };
    }
}

impl Opened<'_> {
    /// `None` at the end of the archive.
    fn next(&self, index: u32) -> Outcome<Option<Entry>> {
        // On the heap and zeroed, as the interface wants. Plugins in Pascal
        // have the end of the structure packed; only unused fields are there.
        unsafe fn read<H>(f: HeaderFn, h: Handle) -> (c_int, Box<H>) {
            unsafe {
                let mut b: Box<H> = Box::new(zeroed());
                (f(h, (&raw mut *b).cast()), b)
            }
        }
        fn join(high: u32, low: u32) -> u64 {
            u64::from(high) << 32 | u64::from(low)
        }
        let entry = |name, size, packed, time: c_int, attributes: c_int| Entry {
            index,
            name,
            size,
            packed,
            time: time as u32,
            attributes: attributes as u32,
        };
        let (code, e) = unsafe {
            match self.0.header {
                Headers::ExW(f) => {
                    let (c, h) = read::<HeaderEx<u16>>(f, self.1);
                    (
                        c,
                        entry(
                            from_wide(&h.name),
                            join(h.size_high, h.size),
                            join(h.packed_high, h.packed),
                            h.time,
                            h.attributes,
                        ),
                    )
                }
                Headers::Ex(f) => {
                    let (c, h) = read::<HeaderEx<u8>>(f, self.1);
                    (
                        c,
                        entry(
                            from_ansi(&h.name),
                            join(h.size_high, h.size),
                            join(h.packed_high, h.packed),
                            h.time,
                            h.attributes,
                        ),
                    )
                }
                Headers::Old(f) => {
                    let (c, h) = read::<Header>(f, self.1);
                    (
                        c,
                        entry(
                            from_ansi(&h.name),
                            h.size as u32 as u64,
                            h.packed as u32 as u64,
                            h.time,
                            h.attributes,
                        ),
                    )
                }
            }
        };
        match code {
            0 => Ok(Some(e)),
            E_END_ARCHIVE => Ok(None),
            code => Err((Failure::Read, code)),
        }
    }
    /// `Some("")` tests the entry, `None` skips it.
    fn process(&self, to: Option<&str>) -> i32 {
        let p = self.0.process;
        let to = to.map(|t| (!t.is_empty()).then(|| Text::new(t, p.wide)));
        let (operation, name) = match &to {
            None => (0, null()),
            Some(None) => (1, null()),
            Some(Some(t)) => (2, t.ptr()),
        };
        unsafe { (p.f)(self.1, operation, null(), name) }
    }
}

impl Wcx {
    fn open(&self, archive: &str, extract: bool) -> Outcome<Opened<'_>> {
        let name = Text::new(archive, self.open.wide);
        let mut data = OpenData {
            name: name.ptr(),
            mode: extract.into(),
            result: 0,
            comment: null_mut(),
            comment_buffer: 0,
            comment_size: 0,
            comment_state: 0,
        };
        unsafe {
            let h = (self.open.f)(&mut data);
            if h.is_null() {
                return Err((Failure::Open, data.result));
            }
            if let Some(v) = self.volume {
                (v.f)(h, on_volume as *const c_void);
            }
            if let Some(p) = self.progress {
                (p.f)(h, on_progress as *const c_void);
            }
            Ok(Opened(self, h))
        }
    }

    fn list(&self, archive: &str) -> Outcome {
        let a = self.open(archive, false)?;
        let mut index = 0;
        while let Some(e) = a.next(index)? {
            send(&Reply::Entry(e));
            if CANCELLED.load(SeqCst) {
                return Err((Failure::Read, E_ABORTED));
            }
            match a.process(None) {
                0 => {}
                code => return Err((Failure::Read, code)),
            }
            index += 1;
        }
        Ok(Reply::Done)
    }

    fn extract(&self, archive: &str, items: &[Item]) -> Outcome {
        let a = self.open(archive, true)?;
        let mut index = 0;
        for i in items {
            loop {
                if CANCELLED.load(SeqCst) {
                    return Err((Failure::Read, E_ABORTED));
                }
                if a.next(index)?.is_none() {
                    return Err((Failure::Missing, 0));
                }
                index += 1;
                if index > i.index {
                    break;
                }
                match a.process(None) {
                    0 => {}
                    code => return Err((Failure::Read, code)),
                }
            }
            let code = a.process(Some(i.to.as_deref().unwrap_or("")));
            send(&Reply::Item { index: i.index, code });
        }
        Ok(Reply::Done)
    }

    fn recognize(&self, file: &str) -> Reply {
        let yes = self.recognize.is_some_and(|r| {
            let name = Text::new(file, r.wide);
            unsafe { (r.f)(name.ptr()) != 0 }
        });
        Reply::Recognized { yes }
    }
}
