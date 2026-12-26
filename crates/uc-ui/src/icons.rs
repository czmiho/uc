//! Pictures of files in the panels: those of the system, or simple ones.

use crate::{commander::Commander, prelude::*};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};
use uc_core::{FileEntry, FileKind, VfsRef, config::IconChoice};
use uc_io::icons::{Icons, Kind, Picture};

#[derive(Default)]
pub struct FileIcons {
    /// The system, and whether it was asked for icons for a dark background.
    system: Option<(Arc<Icons>, bool)>,
    /// `None`: the system has no picture for it.
    known: RefCell<HashMap<Kind, Option<ImageSource>>>,
    wanted: RefCell<Vec<Kind>>,
    /// Wanted or being looked up.
    asked: RefCell<HashSet<Kind>>,
}

/// Files with pictures of their own would fill the memory in the long run.
const MOST: usize = 4000;

fn simple(e: &FileEntry) -> IconName {
    match e.meta.kind {
        FileKind::Dir => IconName::Folder,
        FileKind::Symlink { to_dir: true } => IconName::FolderSymlink,
        FileKind::Symlink { .. } => IconName::FileSymlink,
        _ if uc_archive::ArchiveKind::from_name(&e.name.to_string_lossy()).is_some() => {
            IconName::FileArchive
        }
        _ => IconName::File,
    }
}

fn source(p: Picture) -> Option<ImageSource> {
    Some(match p {
        Picture::File(path) => path.into(),
        Picture::Png(data) => Arc::new(Image::from_bytes(ImageFormat::Png, data)).into(),
        Picture::Pixels { width, height, data } => {
            let frame = image::Frame::new(image::RgbaImage::from_raw(width, height, data)?);
            Arc::new(RenderImage::new(vec![frame])).into()
        }
    })
}

impl Commander {
    /// Reads the icon settings of the system when they are needed and the
    /// brightness has changed.
    pub fn load_icons(&mut self, cx: &mut Context<Self>) {
        let dark = cx.theme().is_dark();
        let fits = self.icons.system.as_ref().is_some_and(|(_, d)| *d == dark);
        if self.config.icons != IconChoice::System || fits {
            return;
        }
        let work = blocking(move || Ok(Icons::load(dark)));
        cx.spawn(async move |this, cx| {
            let Ok(icons) = work.await else { return };
            let _ = this.update(cx, |a, cx| {
                // The look may have changed meanwhile, also there and back.
                if cx.theme().is_dark() != dark || a.config.icons != IconChoice::System {
                    return;
                }
                a.icons = FileIcons { system: Some((Arc::new(icons), dark)), ..Default::default() };
                cx.notify();
            });
        })
        .detach();
    }

    pub fn file_icon(&self, vfs: &VfsRef, e: &FileEntry, cx: &mut Context<Self>) -> AnyElement {
        let plain =
            || Icon::from(simple(e)).size(self.scaled(px(14.))).flex_none().into_any_element();
        match (self.config.icons, &self.icons.system) {
            (IconChoice::None, _) => div().into_any_element(),
            (IconChoice::System, Some((system, _))) => {
                let kind = system.kind(e, vfs.local_path(&e.path).as_deref());
                self.system_icon(kind, self.scaled(px(16.)), plain, cx)
            }
            _ => plain(),
        }
    }

    /// `plain` until the picture of the system is there, or when it has none.
    pub fn system_icon(
        &self,
        kind: Kind,
        size: Pixels,
        plain: impl Fn() -> AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let system = self.icons.system.as_ref().filter(|_| self.config.icons == IconChoice::System);
        let Some((system, _)) = system else { return plain() };
        match self.icons.known.borrow().get(&kind) {
            Some(Some(i)) => return img(i.clone()).size(size).flex_none().into_any_element(),
            Some(None) => return plain(),
            None => {}
        }
        if !self.icons.asked.borrow_mut().insert(kind.clone()) {
            return plain();
        }
        let mut wanted = self.icons.wanted.borrow_mut();
        if wanted.is_empty() {
            // Everything that this frame asks for is looked up together.
            let system = system.clone();
            cx.spawn(async move |this, cx| {
                let Ok(kinds) = this.update(cx, |a, _| a.icons.wanted.take()) else { return };
                let from = system.clone();
                let work = blocking(move || {
                    let found = kinds.into_iter().map(|k| {
                        let p = from.picture(&k);
                        (k, p)
                    });
                    Ok(found.collect::<Vec<_>>())
                });
                let Ok(found) = work.await else { return };
                let _ = this.update(cx, |a, cx| {
                    // The theme may have changed in the meantime.
                    if a.icons.system.as_ref().is_some_and(|(s, _)| Arc::ptr_eq(s, &system)) {
                        let mut known = a.icons.known.borrow_mut();
                        if known.len() > MOST {
                            known.retain(|k, _| !matches!(k, Kind::Own(_)));
                        }
                        for (k, p) in found {
                            a.icons.asked.borrow_mut().remove(&k);
                            known.insert(k, p.and_then(source));
                        }
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        wanted.push(kind);
        plain()
    }
}
