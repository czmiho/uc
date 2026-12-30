//! Small pictures of images in the panels.

use crate::{commander::Commander, lister::image_format, prelude::*};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use uc_core::{FileEntry, VfsRef};

/// Side of the square it has to fit in, for the usual size of the list.
pub const SIDE: Pixels = px(96.);
/// In pixels, enough for screens with a finer resolution.
const STORED: u32 = 256;
const LARGEST_FILE: u64 = 100 << 20;
/// About 60 MB.
const MOST: usize = 250;

type Key = (PathBuf, Option<SystemTime>);

#[derive(Default)]
pub struct Thumbs {
    /// `None`: it cannot be read. With the frame that has used it last.
    known: RefCell<HashMap<Key, (Option<Arc<RenderImage>>, u64)>>,
    wanted: RefCell<Vec<Key>>,
    /// With the frame that needed it last.
    asked: RefCell<HashMap<Key, u64>>,
    pub frame: u64,
    busy: std::cell::Cell<bool>,
}

fn make(path: &Path) -> Option<Arc<RenderImage>> {
    Some(decode(image::ImageReader::open(path).ok()?, STORED)?.0)
}

/// The picture turned as the camera says, no longer than `side`, and its
/// original width and height.
pub fn decode<R: std::io::BufRead + std::io::Seek>(
    reader: image::ImageReader<R>,
    side: u32,
) -> Option<(Arc<RenderImage>, [u32; 2])> {
    use image::ImageDecoder;
    let mut reader = reader.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(1 << 30);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let turned = decoder.orientation().ok();
    let mut i = image::DynamicImage::from_decoder(decoder).ok()?;
    let mut size = [i.width(), i.height()];
    if size[0].max(size[1]) > side {
        i = i.thumbnail(side, side);
    }
    if let Some(o) = turned {
        let flat = i.width() > i.height();
        i.apply_orientation(o);
        if flat != (i.width() > i.height()) {
            size.reverse();
        }
    }
    let mut data = i.into_rgba8();
    // As the graphics library wants it.
    data.pixels_mut().for_each(|p| p.0.swap(0, 2));
    Some((Arc::new(RenderImage::new(vec![image::Frame::new(data)])), size))
}

#[cfg(test)]
impl Thumbs {
    /// Pictures, and all files that were tried.
    pub fn count(&self) -> (usize, usize) {
        let known = self.known.borrow();
        (known.values().filter(|(i, _)| i.is_some()).count(), known.len())
    }
}

impl Commander {
    /// `None` when there is no picture of the file, or not yet.
    pub fn thumb(
        &self,
        vfs: &VfsRef,
        e: &FileEntry,
        size: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let format = image_format(&e.name.to_string_lossy())?;
        if e.meta.kind.is_dir_like() || e.meta.size > LARGEST_FILE {
            return None;
        }
        // From an archive or a server each would have to be fetched.
        let path = vfs.local_path(&e.path)?;
        let picture = |s: ImageSource| {
            img(s).size(size).object_fit(ObjectFit::ScaleDown).flex_none().into_any_element()
        };
        if format == ImageFormat::Svg {
            return Some(picture(path.into()));
        }
        let key = (path, e.meta.modified);
        if let Some((i, used)) = self.thumbs.known.borrow_mut().get_mut(&key) {
            *used = self.thumbs.frame;
            return i.clone().map(|i| picture(i.into()));
        }
        if self.thumbs.asked.borrow_mut().insert(key.clone(), self.thumbs.frame).is_none() {
            self.thumbs.wanted.borrow_mut().push(key);
            if !self.thumbs.busy.replace(true) {
                self.make_thumbs(cx);
            }
        }
        None
    }

    fn make_thumbs(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                // Those asked for last are the ones on the screen.
                let next = this.update(cx, |a, _| {
                    let mut wanted = a.thumbs.wanted.borrow_mut();
                    // The others flew past, or are in a directory that was left.
                    let mut asked = a.thumbs.asked.borrow_mut();
                    wanted.retain(|k| {
                        let on_screen = asked[k] + 2 >= a.thumbs.frame;
                        if !on_screen {
                            asked.remove(k);
                        }
                        on_screen
                    });
                    let next = wanted.pop();
                    a.thumbs.busy.set(next.is_some());
                    next
                });
                let Ok(Some(key)) = next else { return };
                let path = key.0.clone();
                // Damaged files must not end the program.
                let work = blocking(move || Ok(std::panic::catch_unwind(|| make(&path)).ok()));
                let found = work.await.ok().flatten().flatten();
                let done = this.update(cx, |a, cx| {
                    let t = &a.thumbs;
                    t.asked.borrow_mut().remove(&key);
                    let mut known = t.known.borrow_mut();
                    if known.len() >= MOST {
                        let now = t.frame;
                        let old = known.extract_if(|_, (_, used)| *used + 2 < now);
                        // The graphics card has a copy.
                        old.filter_map(|(_, (i, _))| i).for_each(|i| cx.drop_image(i, None));
                    }
                    known.insert(key, (found, t.frame));
                    cx.notify();
                });
                if done.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}
