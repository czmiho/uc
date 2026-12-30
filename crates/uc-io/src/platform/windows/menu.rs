//! The menu that the shell and other programs offer for files.

use super::{
    com::ids,
    shell::{on_shell_thread, report},
    wide,
};
use crate::programs::Report;
use std::{cell::RefCell, io, path::PathBuf};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        System::Com::IBindCtx,
        UI::{
            Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT},
            Shell::{
                BHID_SFUIObject, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE,
                CMINVOKECOMMANDINFOEX, IContextMenu, IContextMenu2, IContextMenu3,
                SEE_MASK_UNICODE, SHCreateShellItemArrayFromIDLists,
            },
            WindowsAndMessaging::{
                CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
                GetForegroundWindow, HMENU, PostMessageW, RegisterClassW, SW_SHOWNORMAL,
                SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
                WINDOW_EX_STYLE, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
                WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{Interface, PCSTR, PCWSTR, w},
};

const FIRST: u32 = 1;
const LAST: u32 = 0x7fff;

thread_local! {
    /// The one that is open; its submenus are filled while they are shown.
    static OPEN: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

unsafe extern "system" fn messages(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(m, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        // Not borrowed while the shell works: it may send more messages.
        let menu = OPEN.with(|o| o.borrow().clone());
        if let Some(menu) = menu {
            let mut result = LRESULT(0);
            // SAFETY: the message is passed on as it came.
            unsafe {
                if let Ok(three) = menu.cast::<IContextMenu3>() {
                    if three.HandleMenuMsg2(m, w, l, Some(&mut result)).is_ok() {
                        return result;
                    }
                } else if let Ok(two) = menu.cast::<IContextMenu2>()
                    && two.HandleMenuMsg(m, w, l).is_ok()
                {
                    return LRESULT((m != WM_INITMENUPOPUP) as isize);
                }
            }
        }
    }
    // SAFETY: as above.
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// Shows it at this point of the window in front, in its pixels, and runs what
/// the user chooses. Returns at once.
pub fn system_menu(paths: Vec<PathBuf>, x: i32, y: i32, failed: Report) -> io::Result<()> {
    // SAFETY: only asks; without a window the point stays as it is.
    let (front, at) = unsafe {
        let (front, mut at) = (GetForegroundWindow(), POINT { x, y });
        let _ = ClientToScreen(front, &mut at);
        (front.0 as usize, at)
    };
    on_shell_thread(Box::new(move || {
        if let Err(e) = show(&paths, HWND(front as *mut _), at) {
            report(e.code().0, failed);
        }
    }))
}

struct Owner(HWND);
impl Owner {
    fn new() -> windows::core::Result<Self> {
        let name = w!("uc-system-menu");
        let class =
            WNDCLASSW { lpfnWndProc: Some(messages), lpszClassName: name, ..WNDCLASSW::default() };
        // SAFETY: the strings are constant. A second registration only fails.
        unsafe {
            RegisterClassW(&class);
            let style: WINDOW_EX_STYLE = WS_EX_TOOLWINDOW;
            CreateWindowExW(
                style,
                name,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .map(Self)
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: made by this thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Menu(HMENU);
impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: ours, destroyed once.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

/// The menu of these files; they may be in more directories.
fn of(paths: &[PathBuf]) -> windows::core::Result<(IContextMenu, Menu)> {
    let lists: Option<Vec<_>> = paths.iter().map(|p| ids(p)).collect();
    // Not for some of them only.
    let lists = lists.ok_or(ERROR_FILE_NOT_FOUND)?;
    let raw: Vec<_> = lists.iter().map(|l| l.raw()).collect();
    // SAFETY: the lists live until the end of this function; the array has its
    // own copies.
    unsafe {
        let array = SHCreateShellItemArrayFromIDLists(&raw)?;
        let menu: IContextMenu = array.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)?;
        let shown = Menu(CreatePopupMenu()?);
        let more = if GetKeyState(VK_SHIFT.0.into()) < 0 { CMF_EXTENDEDVERBS } else { 0 };
        menu.QueryContextMenu(shown.0, 0, FIRST, LAST, CMF_NORMAL | more).ok()?;
        Ok((menu, shown))
    }
}

fn show(paths: &[PathBuf], front: HWND, at: POINT) -> windows::core::Result<()> {
    let (menu, shown) = of(paths)?;
    let owner = Owner::new()?;
    OPEN.with(|o| *o.borrow_mut() = Some(menu.clone()));
    // SAFETY: the menu and the window belong to this thread.
    let chosen = unsafe {
        // Otherwise it would not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(owner.0);
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON).0;
        let chosen = TrackPopupMenuEx(shown.0, flags, at.x, at.y, owner.0, None).0 as u32;
        let _ = PostMessageW(Some(owner.0), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = SetForegroundWindow(front);
        chosen
    };
    OPEN.with(|o| *o.borrow_mut() = None);
    if chosen < FIRST {
        return Ok(());
    }
    // A number in place of a pointer, as the shell wants it.
    let verb = (chosen - FIRST) as usize;
    let dir: Option<Vec<u16>> = paths.first().and_then(|p| p.parent()).map(wide);
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: front,
        lpVerb: PCSTR(verb as *const u8),
        lpVerbW: PCWSTR(verb as *const u16),
        lpDirectoryW: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: at,
        ..CMINVOKECOMMANDINFOEX::default()
    };
    // SAFETY: the longer structure begins with the shorter one and says its size.
    unsafe { menu.InvokeCommand((&raw const info).cast()) }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::GetMenuItemCount;

    #[test]
    fn has_entries_for_more_files() {
        let d = tempfile::tempdir().unwrap();
        let files = ["a.txt", "b.txt"].map(|n| d.path().join(n));
        files.iter().for_each(|f| std::fs::write(f, "x").unwrap());
        let _com = super::super::com::Com::new();
        for list in [&files[..1], &files[..]] {
            let (_, menu) = super::of(list).unwrap();
            // SAFETY: a valid menu.
            assert!(unsafe { GetMenuItemCount(Some(menu.0)) } > 3);
        }
    }
}
