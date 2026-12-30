//! Windows that belong to the system: properties and network drives.

use super::wide;
use std::{
    ffi::c_void,
    io,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Mutex, OnceLock, mpsc},
};
use windows_sys::{
    Win32::{
        Foundation::HWND,
        NetworkManagement::WNet::{
            CONNECT_INTERACTIVE, CONNECT_PROMPT, CONNECT_TEMPORARY, NETRESOURCEW, RESOURCETYPE_ANY,
            RESOURCETYPE_DISK, WNetAddConnection3W, WNetConnectionDialog,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree},
            Threading::GetCurrentThreadId,
        },
        UI::{
            Shell::{
                Common::ITEMIDLIST, ILFindLastID, OAIF_ALLOW_REGISTRATION, OAIF_EXEC,
                OAIF_REGISTER_EXT, OPENASINFO, SHCreateDataObject, SHMultiFileProperties,
                SHOP_FILEPATH, SHObjectProperties, SHOpenWithDialog, SHParseDisplayName,
            },
            WindowsAndMessaging::{
                DispatchMessageW, GetForegroundWindow, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW,
                PostThreadMessageW, SetForegroundWindow, TranslateMessage, WM_APP,
            },
        },
    },
    core::GUID,
};

use crate::programs::Report;

type Task = Box<dyn FnOnce() + Send>;
/// The user has closed it.
fn is_no_error(code: i32) -> bool {
    code >= 0 || code as u32 == 0x8007_04c7
}

pub fn report(code: i32, to: Report) {
    if !is_no_error(code) {
        to(io::Error::from_raw_os_error(match code as u32 {
            c if c & 0xffff_0000 == 0x8007_0000 => (c & 0xffff) as i32,
            _ => code,
        }));
    }
}

/// The sheets live on this thread as long as the program does: the shell wants
/// one that handles messages, and must not hold up our own windows.
pub fn on_shell_thread(task: Task) -> io::Result<()> {
    static THREAD: OnceLock<(u32, Mutex<mpsc::Sender<Task>>)> = OnceLock::new();
    let (id, tx) = THREAD.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Task>();
        let (id_tx, id_rx) = mpsc::channel();
        let started = std::thread::Builder::new().name("uc-shell".into()).spawn(move || {
            // SAFETY: a plain message loop of this thread; the first call creates its queue.
            unsafe {
                CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
                let mut m: MSG = std::mem::zeroed();
                PeekMessageW(&mut m, null_mut(), 0, 0, PM_NOREMOVE);
                let _ = id_tx.send(GetCurrentThreadId());
                while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                    rx.try_iter().for_each(|t| t());
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        });
        let id = started.ok().and_then(|_| id_rx.recv().ok()).unwrap_or(0);
        (id, Mutex::new(tx))
    });
    let sent = tx.lock().unwrap_or_else(|e| e.into_inner()).send(task);
    // SAFETY: only wakes the thread up.
    if sent.is_err() || unsafe { PostThreadMessageW(*id, WM_APP, 0, 0) } == 0 {
        return Err(io::Error::other("the shell does not answer"));
    }
    Ok(())
}

/// Released with the shell's allocator.
struct IdList(*mut ITEMIDLIST);
impl Drop for IdList {
    fn drop(&mut self) {
        // SAFETY: allocated by `SHParseDisplayName`, released once.
        unsafe { CoTaskMemFree(self.0.cast()) };
    }
}

fn id_list(p: &Path) -> Option<IdList> {
    let mut list = null_mut();
    // SAFETY: valid string and output pointer.
    let r = unsafe { SHParseDisplayName(wide(p).as_ptr(), null_mut(), &mut list, 0, null_mut()) };
    (r >= 0 && !list.is_null()).then_some(IdList(list))
}

const IDATAOBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

/// The sheet of the system for these files, at its security page if asked.
pub fn show_properties(paths: Vec<PathBuf>, security: bool) -> io::Result<()> {
    on_shell_thread(Box::new(move || {
        if let [one] = &paths[..] {
            // Only the English name of the page is known to every version.
            let page: Vec<u16> = "Security\0".encode_utf16().collect();
            let page = if security { page.as_ptr() } else { null() };
            // SAFETY: valid strings; the window in front is ours.
            unsafe {
                SHObjectProperties(
                    GetForegroundWindow(),
                    SHOP_FILEPATH as u32,
                    wide(one).as_ptr(),
                    page,
                )
            };
            return;
        }
        // The shell shows one sheet only for files of one directory.
        let mut left: &[PathBuf] = &paths;
        for _ in 0..4 {
            let Some(dir) = left.first().and_then(|p| p.parent()) else { return };
            let n = left.iter().take_while(|p| p.parent() == Some(dir)).count();
            let (here, rest) = left.split_at(n);
            left = rest;
            group_properties(dir, here);
        }
    }))
}

/// The dialog where the user chooses a program.
pub fn open_with(file: &Path, failed: Report) -> io::Result<()> {
    let file = wide(file);
    on_shell_thread(Box::new(move || {
        let info = OPENASINFO {
            pcszFile: file.as_ptr(),
            pcszClass: null(),
            oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
        };
        // SAFETY: valid structure and string; the window in front is ours.
        report(unsafe { SHOpenWithDialog(GetForegroundWindow(), &info) }, failed);
    }))
}

fn group_properties(dir: &Path, files: &[PathBuf]) {
    let Some(folder) = id_list(dir) else { return };
    let lists: Vec<IdList> = files.iter().filter_map(|p| id_list(p)).collect();
    // SAFETY: the lists are valid and live until the end; the last entry of
    // each is the file in its directory.
    let raw: Vec<*const ITEMIDLIST> =
        lists.iter().map(|l| unsafe { ILFindLastID(l.0) }.cast_const()).collect();
    let mut data: *mut c_void = null_mut();
    // SAFETY: as above. The object is released by the last one who uses it.
    unsafe {
        let r = SHCreateDataObject(
            folder.0,
            raw.len() as u32,
            raw.as_ptr(),
            null_mut(),
            &IDATAOBJECT,
            &mut data,
        );
        if r >= 0 && !data.is_null() {
            SHMultiFileProperties(data, 0);
            release(data);
        }
    }
}

/// # Safety
/// `object` must be a COM object with a reference of ours.
unsafe fn release(object: *mut c_void) {
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    // SAFETY: the third entry of every table is `IUnknown::Release`.
    unsafe {
        let table = *object.cast::<*const Release>();
        (*table.add(2))(object);
    }
}

/// Lets the user connect a drive letter to a server.
pub fn map_drive() -> io::Result<()> {
    // SAFETY: the window in front is ours.
    match over(|w| unsafe { WNetConnectionDialog(w, RESOURCETYPE_DISK) }) {
        // Cancelled.
        0 | u32::MAX => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

/// Show a dialog over our window. That one belongs to another thread, so
/// Windows would put any other window in front afterwards.
fn over(dialog: impl FnOnce(HWND) -> u32) -> u32 {
    // SAFETY: no conditions.
    let w = unsafe { GetForegroundWindow() };
    let r = dialog(w);
    // SAFETY: a window that is gone is only refused.
    unsafe { SetForegroundWindow(w) };
    r
}

/// Asks for the name and password for `\\server\share`; false: cancelled.
pub fn log_in(share: &str) -> io::Result<bool> {
    let mut remote = wide(Path::new(share));
    // SAFETY: all fields are numbers or pointers.
    let mut r: NETRESOURCEW = unsafe { std::mem::zeroed() };
    r.dwType = RESOURCETYPE_ANY;
    r.lpRemoteName = remote.as_mut_ptr();
    let flags = CONNECT_INTERACTIVE | CONNECT_PROMPT | CONNECT_TEMPORARY;
    // SAFETY: valid structure and strings.
    match over(|w| unsafe { WNetAddConnection3W(w, &r, null(), null(), flags) }) {
        0 => Ok(true),
        1223 => Ok(false),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}
