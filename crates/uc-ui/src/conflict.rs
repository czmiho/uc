//! Both files of a conflict next to each other: size, time and a look inside.

use crate::prelude::*;
use std::{cmp::Ordering, io::Read, sync::Arc};
use uc_core::{
    FileKind, VfsPath, VfsRef, VfsResult, format,
    text::{TextEncoding, looks_binary},
};
use uc_ops::job::{FileInfo, Place};

const MAX_IMAGE: u64 = 20 << 20;
const PREVIEW: Pixels = px(130.);

#[derive(Clone)]
enum Preview {
    Image(Arc<Image>),
    Text(String),
}

/// Only of files on this computer; others would have to be transferred first.
fn preview(vfs: &VfsRef, path: &VfsPath) -> VfsResult<Option<Preview>> {
    if vfs.local_path(path).is_none() {
        return Ok(None);
    }
    let m = vfs.metadata(path)?;
    if m.kind != FileKind::File {
        return Ok(None);
    }
    let name = path.file_name().unwrap_or_default();
    let mut b = Vec::new();
    if let Some(f) =
        crate::lister::image_format(&name.to_string_lossy()).filter(|_| m.size <= MAX_IMAGE)
    {
        vfs.open_read(path, 0)?.take(MAX_IMAGE).read_to_end(&mut b)?;
        return Ok(Some(Preview::Image(Arc::new(Image::from_bytes(f, b)))));
    }
    vfs.open_read(path, 0)?.take(4096).read_to_end(&mut b)?;
    if b.is_empty() || looks_binary(&b) {
        return Ok(None);
    }
    let text = TextEncoding::detect(&b).decode(&b);
    let lines: Vec<_> = text.trim_start_matches('\u{feff}').lines().take(8).collect();
    Ok(Some(Preview::Text(lines.join("\n"))))
}

pub struct Conflict {
    /// The target, then the source.
    files: [FileInfo; 2],
    previews: [Option<Preview>; 2],
}

impl Conflict {
    pub fn new(target: FileInfo, source: FileInfo, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let files = [target, source];
            for (i, f) in files.iter().enumerate() {
                let Some(Place(vfs)) = f.place.clone() else { continue };
                let path = f.path.clone();
                let work = blocking(move || preview(&vfs, &path));
                cx.spawn(async move |this, cx| {
                    let p = work.await.ok().flatten();
                    let _ = this.update(cx, |v: &mut Self, cx| {
                        v.previews[i] = p;
                        cx.notify();
                    });
                })
                .detach();
            }
            Self { files, previews: [None, None] }
        })
    }

    fn side(&self, i: usize, cx: &App) -> impl IntoElement {
        let c = colors(cx);
        let (f, other) = (&self.files[i], &self.files[1 - i]);
        let mark = |o: Option<Ordering>, more: String| match o {
            Some(Ordering::Greater) => Some(more),
            _ => None,
        };
        let size = mark(Some(f.size.cmp(&other.size)), t!("conflict-larger"));
        let time = mark(f.modified.partial_cmp(&other.modified), t!("conflict-newer"));
        let line = |text: String, mark: Option<String>| {
            h_flex().gap_2().child(text).children(
                mark.map(|m| div().text_color(c.exec).font_weight(FontWeight::BOLD).child(m)),
            )
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .p_2()
            .gap_1()
            .border_1()
            .border_color(c.border)
            .rounded(px(3.))
            .child(div().text_color(c.dim).child(match i {
                0 => t!("conflict-target"),
                _ => t!("conflict-source"),
            }))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .child(f.path.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            )
            .children(
                f.path.parent().map(|p| div().text_xs().text_color(c.dim).child(p.to_string())),
            )
            .child(line(format!("{} B", format::grouped(f.size)), size))
            .children(f.modified.map(|t| line(format::date_time_seconds(t), time)))
            .when(self.previews.iter().any(Option::is_some), |d| {
                d.child(div().h(PREVIEW).w_full().overflow_hidden().map(|d| {
                    match &self.previews[i] {
                        Some(Preview::Image(p)) => {
                            d.child(img(p.clone()).size_full().object_fit(ObjectFit::ScaleDown))
                        }
                        Some(Preview::Text(t)) => d
                            .p_1()
                            .bg(c.panel)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .whitespace_nowrap()
                            .children(t.lines().map(|l| div().child(l.replace('\t', "    ")))),
                        None => d,
                    }
                }))
            })
    }
}

impl Render for Conflict {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("conflict")
            .text_sm()
            .gap_2()
            .items_stretch()
            .child(self.side(0, cx))
            .child(self.side(1, cx))
    }
}
