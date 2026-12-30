//! File addresses, as Finder writes and reads them. Finder has no "cut": files
//! are copied, and Option+Cmd+V moves them. A mark of our own keeps the choice
//! between our own panels.

use super::Files;
use objc2::{rc::autoreleasepool, runtime::ProtocolObject};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSString, NSURL};
use std::{ffi::OsStr, io, os::unix::ffi::OsStrExt, path::PathBuf};

const CUT: &str = "io.github.czmiho.uc.cut";

pub fn set(files: Files) -> io::Result<()> {
    autoreleasepool(|_| put(&NSPasteboard::generalPasteboard(), &files))
}

pub fn get() -> io::Result<Option<Files>> {
    Ok(autoreleasepool(|_| take(&NSPasteboard::generalPasteboard())))
}

fn put(board: &NSPasteboard, files: &Files) -> io::Result<()> {
    let urls: Vec<_> = files.paths.iter().filter_map(NSURL::from_file_path).collect();
    if urls.len() < files.paths.len() {
        return Err(io::Error::other("a name that cannot be put into the clipboard"));
    }
    let list: Vec<_> =
        urls.iter().map(|u| ProtocolObject::<dyn NSPasteboardWriting>::from_ref(&**u)).collect();
    board.clearContents();
    if !board.writeObjects(&NSArray::from_slice(&list)) {
        return Err(io::Error::other("the clipboard refuses the files"));
    }
    if files.cut {
        board.setString_forType(&NSString::from_str("1"), &NSString::from_str(CUT));
    }
    Ok(())
}

fn take(board: &NSPasteboard) -> Option<Files> {
    let items = board.pasteboardItems()?;
    // SAFETY: a constant of the system.
    let kind = unsafe { NSPasteboardTypeFileURL };
    let path = |s: &NSString| -> Option<PathBuf> {
        // Finder may write the number of the file instead of its path.
        let url = NSURL::URLWithString(s)?.filePathURL()?;
        let p = url.path()?;
        let bytes = p.to_string().into_bytes();
        Some(OsStr::from_bytes(&bytes).into())
    };
    let paths = items.iter().filter_map(|i| path(&*i.stringForType(kind)?)).collect();
    let cut = board.stringForType(&NSString::from_str(CUT)).is_some();
    Some(Files { paths, cut })
}

pub fn clear() -> io::Result<()> {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().clearContents());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a board of its own: the usual one belongs to the user.
    #[test]
    fn files_go_there_and_back() {
        let d = tempfile::tempdir().unwrap();
        let paths = vec![d.path().join("příloha 100%.txt"), d.path().join("dir")];
        std::fs::write(&paths[0], "x").unwrap();
        std::fs::create_dir(&paths[1]).unwrap();
        let board = NSPasteboard::pasteboardWithUniqueName();
        for cut in [true, false] {
            let f = Files { paths: paths.clone(), cut };
            put(&board, &f).unwrap();
            assert_eq!(take(&board), Some(f));
        }
        board.clearContents();
        assert!(take(&board).is_none_or(|f| f.paths.is_empty()));
    }
}
