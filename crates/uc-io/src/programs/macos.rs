use super::Program;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSURL;
use std::{
    io,
    path::{Path, PathBuf},
};

pub type Start = PathBuf;

pub fn choose(_: &Path, _: super::Report) -> Option<io::Result<()>> {
    None
}

pub fn for_file(file: &Path) -> Vec<Program> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(file) else { return Vec::new() };
        let space = NSWorkspace::sharedWorkspace();
        let usual = space.URLForApplicationToOpenURL(&url);
        let all = space.URLsForApplicationsToOpenURL(&url);
        let mut out: Vec<Program> = Vec::new();
        for u in usual.into_iter().chain(all.iter()) {
            let Some(p) = u.path().map(|p| PathBuf::from(p.to_string())) else { continue };
            let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            // Several versions may be there; the first one is the usual one.
            if !out.iter().any(|o| o.name == name) {
                out.push(Program { name, start: p });
            }
        }
        out
    })
}

pub fn open(app: &Start, file: &Path, _: &str) -> io::Result<()> {
    let args = ["-a".into(), app.into(), file.into()];
    crate::launch::program("open".as_ref(), &args, None)
}
