//! Icons as the Finder shows them.

use super::{Kind, Picture, extension};
use crate::volumes::VolumeKind;
use objc2::rc::Retained;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImageRep, NSWorkspace};
use objc2_foundation::{NSDictionary, NSSize, NSString};
use std::path::Path;
use uc_core::FileEntry;

pub struct Source;

impl Source {
    pub fn load(_dark: bool) -> Self {
        Self
    }

    pub fn has_own(&self, path: &Path, name: &str, e: &FileEntry) -> bool {
        let dir = e.meta.kind.is_dir_like();
        // Applications are directories, and so are Downloads and the like. For
        // others with an extension the system knows whether they are documents.
        dir && (extension(name).is_some()
            || path.parent().is_some_and(|p| Some(p) == std::env::home_dir().as_deref()))
    }

    pub fn type_of(&self, name: &str) -> Option<Box<str>> {
        extension(name)
    }

    pub fn picture(&self, kind: &Kind) -> Option<Picture> {
        objc2::rc::autoreleasepool(|_| {
            let workspace = NSWorkspace::sharedWorkspace();
            // Its successor needs a newer system than we ask for.
            #[allow(deprecated)]
            let by_type = |t: &str| workspace.iconForFileType(&NSString::from_str(t));
            let image = match kind {
                Kind::Directory => by_type("public.folder"),
                Kind::Executable => by_type("public.unix-executable"),
                Kind::Type(t) => by_type(t),
                // A server that does not answer would hold up all other icons.
                // This is kGenericFileServerIcon; not every macOS has a file with it.
                Kind::Volume(VolumeKind::Network, _) => by_type("'srvr'"),
                Kind::Own(p) | Kind::Volume(_, p) => {
                    workspace.iconForFile(&NSString::from_str(&p.to_string_lossy()))
                }
            };
            image.setSize(NSSize::new(16., 16.));
            // All sizes of the picture; most displays of a Mac want twice as much.
            let all = NSBitmapImageRep::imageRepsWithData(&*image.TIFFRepresentation()?);
            let wide = |r: &Retained<NSImageRep>| r.pixelsWide();
            let fits = all.iter().filter(|r| wide(r) >= 32).min_by_key(wide);
            let best = fits.or_else(|| all.iter().max_by_key(wide))?;
            let bitmap = best.downcast::<NSBitmapImageRep>().ok()?;
            // SAFETY: no properties are passed, so none can have a wrong type.
            let png = unsafe {
                bitmap.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )
            }?;
            Some(Picture::Png(png.to_vec()))
        })
    }
}

#[cfg(test)]
#[test]
fn pictures_are_sharp() {
    let s = Source::load(false);
    let own = Kind::Own("/System/Applications/Calculator.app".into());
    let server = Kind::Volume(VolumeKind::Network, "/nowhere".into());
    for k in [Kind::Directory, Kind::Executable, Kind::Type("txt".into()), own, server] {
        let Some(Picture::Png(p)) = s.picture(&k) else { panic!("{k:?}") };
        // The width in the header of a PNG.
        assert_eq!(u32::from_be_bytes(p[16..20].try_into().unwrap()), 32, "{k:?}");
    }
}
