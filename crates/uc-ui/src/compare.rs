//! Shift+F3: two files side by side, as text or as bytes.

use crate::{commander::Commander, prelude::*};
use parking_lot::Mutex;
use std::{io::Read, ops::Range, sync::Arc};
use uc_core::{
    FileEntry, FileKind, VfsError, VfsPath, VfsRef, VfsResult, format,
    text::{TextEncoding, looks_binary},
    viewer::{HEX_WIDTH, hex_line},
};
use uc_ops::{
    JobCtx,
    compare::{RowKind, TextDiff, TextOptions, binary, inline},
};

const LINE: Pixels = px(18.);
/// Larger files are compared byte by byte, which needs no memory.
const MAX_TEXT: u64 = 32 << 20;
/// So many equal lines are left around each difference.
const AROUND: usize = 3;

pub type File = (VfsRef, FileEntry);

enum Diff {
    Text(TextDiff),
    Bytes {
        /// Rows of 16 bytes that differ.
        rows: Vec<u64>,
        count: u64,
        sources: [Arc<Mutex<Box<dyn uc_core::ReadSeek>>>; 2],
        /// Of files from servers, deleted after the sources are closed.
        _copies: Vec<tempfile::TempPath>,
    },
}

enum State {
    Loading,
    Ready(Diff),
    Failed(String),
}

struct Compare {
    files: [File; 2],
    options: TextOptions,
    bytes: bool,
    state: State,
    request: u64,
    work: Work,
    /// Only rows with differences and what is around them.
    brief: bool,
    /// The rows on the screen then.
    excerpt: Vec<Option<usize>>,
    block: Option<usize>,
    find: Entity<InputState>,
    /// The row where the text was found last.
    found: Option<usize>,
    not_found: bool,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _find: Subscription,
}

/// The two marked files, or the current one and its counterpart on the other side.
pub fn open(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let is_file =
        |e: &FileEntry| matches!(e.meta.kind, FileKind::File | FileKind::Symlink { to_dir: false });
    let here = a.place(a.active).0;
    let mut mine: Vec<_> = a.here().targets().into_iter().filter(is_file).collect();
    if mine.len() == 2 {
        let (r, l) = (mine.remove(1), mine.remove(0));
        return open_files([(here.clone(), l), (here, r)], cx);
    }
    let other = 1 - a.active;
    let there = a.place(other).0;
    let p = a.panel(other);
    let Some(l) = a.here().current().filter(|e| is_file(e)).cloned() else {
        return info(t!("compare-choose"), window, cx);
    };
    let marked = p.targets();
    let r = match &marked[..] {
        [one] if p.selected_count() == 1 => Some(one.clone()),
        _ => p.visible().find(|e| e.name == l.name).or(p.current()).cloned(),
    };
    match r.filter(is_file) {
        Some(r) if a.active == 0 => open_files([(here, l), (there, r)], cx),
        Some(r) => open_files([(there, r), (here, l)], cx),
        None => info(t!("compare-choose"), window, cx),
    }
}

pub fn open_files(files: [File; 2], cx: &mut App) {
    crate::tool_window(&t!("cmd-compare-content"), 1100., 720., cx, move |window, cx| {
        cx.new(|cx| {
            let find = cx.new(|cx| {
                InputState::new(window, cx).placeholder(format!("{} (Ctrl+F, F3)", t!("find")))
            });
            let sub = cx.listen(&find, window, |v: &mut Compare, _, e, _, cx| match e {
                InputEvent::PressEnter { shift, .. } => v.find(!shift, cx),
                InputEvent::Change => {
                    (v.found, v.not_found) = (None, false);
                    cx.notify();
                }
                _ => {}
            });
            let mut c = Compare {
                files,
                options: TextOptions::default(),
                bytes: false,
                state: State::Loading,
                request: 0,
                work: Work::default(),
                brief: false,
                excerpt: Vec::new(),
                block: None,
                find,
                found: None,
                not_found: false,
                _find: sub,
                scroll: UniformListScrollHandle::new(),
                focus: cx.focus_handle(),
            };
            c.focus.focus(window, cx);
            c.load(window, cx);
            c
        })
    });
}

fn read_text((vfs, e): &File) -> VfsResult<Option<String>> {
    if vfs.metadata(&e.path)?.size > MAX_TEXT {
        return Ok(None);
    }
    let mut b = Vec::new();
    vfs.open_read(&e.path, 0)?.take(MAX_TEXT + 1).read_to_end(&mut b)?;
    // The size of what is in archives may be an estimate.
    if b.len() as u64 > MAX_TEXT {
        return Ok(None);
    }
    let sample = &b[..b.len().min(8192)];
    Ok((!looks_binary(sample)).then(|| {
        TextEncoding::detect(sample).decode(&b).trim_start_matches('\u{feff}').to_string()
    }))
}

fn compare(
    ctx: &JobCtx,
    mut files: [File; 2],
    options: TextOptions,
    bytes: bool,
) -> VfsResult<Diff> {
    let mut copies = Vec::new();
    for (v, e) in &mut files {
        // A pipe would block forever.
        if v.metadata(&e.path)?.kind != FileKind::File {
            return Err(VfsError::unsupported("comparing this kind of file").at(&e.path));
        }
        // It may be read several times, but should be transferred or unpacked
        // only once, and that can be cancelled.
        if v.capabilities().remote || !v.capabilities().random_access {
            let c = fetch(ctx, v, &e.path, u64::MAX)?.expect("no limit");
            (*v, e.path) = (Arc::new(uc_io::LocalVfs), VfsPath::local(&c));
            copies.push(c);
        }
    }
    if !bytes && let (Some(a), Some(b)) = (read_text(&files[0])?, read_text(&files[1])?) {
        return Ok(Diff::Text(TextDiff::new(&a, &b, options)));
    }
    let [l, r] = &files;
    let d = binary(ctx, (&*l.0, &l.1.path), (&*r.0, &r.1.path))?;
    let mut rows: Vec<u64> = Vec::new();
    let tail = d.left_len.min(d.right_len)..d.left_len.max(d.right_len);
    for x in d.ranges.iter().chain((!tail.is_empty()).then_some(&tail)) {
        let first = (x.start / HEX_WIDTH).max(rows.last().map_or(0, |r| r + 1));
        let last = (x.end - 1) / HEX_WIDTH;
        rows.extend((first..=last).take(1_000_000usize.saturating_sub(rows.len())));
    }
    let open = |f: &File| f.0.open_seek(&f.1.path).map(|s| Arc::new(Mutex::new(s)));
    let sources = [open(l)?, open(r)?];
    Ok(Diff::Bytes { rows, count: d.count + tail.end - tail.start, sources, _copies: copies })
}

impl Compare {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request += 1;
        self.state = State::Loading;
        (self.block, self.found, self.not_found) = (None, None, false);
        cx.notify();
        let (files, options, bytes, request) =
            (self.files.clone(), self.options, self.bytes, self.request);
        self.work = Work::default();
        let ctx = self.work.ctx();
        let work = blocking(move || compare(&ctx, files, options, bytes));
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.request != request {
                    return;
                }
                this.state = match r {
                    Ok(d) => State::Ready(d),
                    Err(e) => State::Failed(e.to_string()),
                };
                this.excerpt = match &this.state {
                    State::Ready(Diff::Text(d)) => d.excerpt(AROUND),
                    _ => Vec::new(),
                };
                this.jump(true, cx);
            });
        })
        .detach();
    }

    fn jump(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let State::Ready(Diff::Text(d)) = &self.state
            && !d.blocks.is_empty()
        {
            let last = d.blocks.len() - 1;
            let i = match self.block {
                None => 0,
                Some(i) if forward => (i + 1).min(last),
                Some(i) => i.saturating_sub(1),
            };
            self.block = Some(i);
            self.show_row(d.blocks[i]);
        }
        cx.notify();
    }

    fn show_row(&self, row: usize) {
        let at = match self.brief {
            true => self.excerpt.iter().position(|r| *r == Some(row)),
            false => Some(row),
        };
        if let Some(at) = at {
            self.scroll.scroll_to_item(at, ScrollStrategy::Center);
        }
    }

    /// The next line with the text on either side.
    fn find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let text = uc_core::text::fold(&self.find.read(cx).value());
        let State::Ready(Diff::Text(d)) = &self.state else { return };
        if text.is_empty() {
            return;
        }
        let rows: Vec<usize> = match self.brief {
            true => self.excerpt.iter().flatten().copied().collect(),
            false => (0..d.rows.len()).collect(),
        };
        let has = |i: &usize| {
            let r = &d.rows[*i];
            let side = |l: &[String], n: Option<usize>| {
                n.is_some_and(|n| uc_core::text::fold(&l[n]).contains(&text))
            };
            side(&d.left, r.left) || side(&d.right, r.right)
        };
        // Once around, back to where it was found last.
        let at = self.found.and_then(|f| rows.iter().position(|r| *r == f));
        let row = match forward {
            true => {
                let from = at.map_or(0, |a| a + 1);
                rows[from..].iter().chain(&rows[..from]).copied().find(|i| has(i))
            }
            false => {
                let from = at.unwrap_or(0);
                let before = rows[..from].iter().rev();
                before.chain(rows[from..].iter().rev()).copied().find(|i| has(i))
            }
        };
        self.not_found = row.is_none();
        self.found = row;
        if let Some(row) = row {
            self.show_row(row);
        }
        cx.notify();
    }

    fn rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        let State::Ready(d) = &self.state else { return Vec::new() };
        let half = |text: String, marks: Vec<Range<usize>>, bg: Option<Hsla>, number: String| {
            let style = HighlightStyle { background_color: Some(c.mark), ..Default::default() };
            h_flex()
                .flex_1()
                .min_w_0()
                .h(LINE)
                .overflow_hidden()
                .when_some(bg, |d, b| d.bg(b))
                .child(
                    div()
                        .w(px(56.))
                        .flex_none()
                        .pr_2()
                        .text_right()
                        .text_color(c.dim)
                        .child(number),
                )
                .child(
                    div().whitespace_nowrap().child(
                        StyledText::new(SharedString::from(text))
                            .with_highlights(marks.into_iter().map(|r| (r, style))),
                    ),
                )
        };
        range
            .filter_map(|i| {
                let mut found = false;
                let (l, r) = match d {
                    Diff::Text(d) => {
                        let at = if self.brief { *self.excerpt.get(i)? } else { Some(i) };
                        let Some(at) = at else {
                            let gap = h_flex().id(("line", i)).w_full().h(LINE).justify_center();
                            return Some(
                                gap.bg(c.stripe).text_color(c.dim).child("⋯").into_any_element(),
                            );
                        };
                        found = self.found == Some(at);
                        let row = d.rows.get(at)?;
                        let (a, b) = (row.left.map(|n| &d.left[n]), row.right.map(|n| &d.right[n]));
                        let (ma, mb) = match (row.kind, a, b) {
                            (RowKind::Changed, Some(a), Some(b)) => inline(a, b),
                            _ => Default::default(),
                        };
                        let (ba, bb) = match row.kind {
                            RowKind::Same => (None, None),
                            RowKind::Changed => (Some(c.changed), Some(c.changed)),
                            RowKind::Removed => (Some(c.removed), Some(c.stripe)),
                            RowKind::Added => (Some(c.stripe), Some(c.added)),
                        };
                        let n = |n: Option<usize>| n.map_or(String::new(), |n| (n + 1).to_string());
                        let s = |s: Option<&String>| s.cloned().unwrap_or_default();
                        (half(s(a), ma, ba, n(row.left)), half(s(b), mb, bb, n(row.right)))
                    }
                    Diff::Bytes { rows, sources, .. } => {
                        let at = rows.get(i)? * HEX_WIDTH;
                        let read = |k: usize| {
                            let mut f = sources[k].lock();
                            let mut b = Vec::new();
                            let r = f
                                .seek(std::io::SeekFrom::Start(at))
                                .and_then(|_| f.by_ref().take(HEX_WIDTH).read_to_end(&mut b));
                            r.map(|_| b).unwrap_or_default()
                        };
                        let (a, b) = (read(0), read(1));
                        // Two hex digits per byte, with a gap in the middle.
                        let marks = |x: &[u8], y: &[u8]| -> Vec<Range<usize>> {
                            (0..x.len())
                                .filter(|k| y.get(*k) != Some(&x[*k]))
                                .map(|k| 12 + 3 * k + (k > 7) as usize)
                                .map(|p| p..p + 2)
                                .collect()
                        };
                        let show = |x: &[u8], y: &[u8]| {
                            let text = if x.is_empty() { String::new() } else { hex_line(at, x) };
                            half(text, marks(x, y), None, String::new())
                        };
                        (show(&a, &b), show(&b, &a))
                    }
                };
                Some(
                    h_flex()
                        .id(("line", i))
                        .w_full()
                        .h(LINE)
                        .gap_1()
                        .when(found, |d| d.bg(c.cursor))
                        .child(l)
                        .child(r)
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl Render for Compare {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let text = matches!(self.state, State::Ready(Diff::Text(_)));
        let (mut count, status) = match &self.state {
            State::Loading => (0, t!("loading")),
            State::Failed(e) => (0, e.clone()),
            State::Ready(Diff::Text(d)) if d.is_equal() => (d.rows.len(), t!("files-equal")),
            State::Ready(Diff::Text(d)) => {
                (d.rows.len(), t!("differences", count = d.blocks.len() as i64))
            }
            State::Ready(Diff::Bytes { count: 0, .. }) => (0, t!("files-equal")),
            State::Ready(Diff::Bytes { rows, count, .. }) => {
                (rows.len(), t!("different-bytes", count = *count as i64))
            }
        };
        if text && self.brief {
            count = self.excerpt.len();
        }
        let head = |f: &File| {
            div().flex_1().min_w_0().px_2().truncate().font_weight(FontWeight::BOLD).child(format!(
                "{}{}   {} B   {}",
                f.0.label(),
                f.1.path,
                format::grouped(f.1.meta.size),
                f.1.meta.modified.map(format::date_time).unwrap_or_default()
            ))
        };
        let flag = |id: &'static str,
                    label: String,
                    on: bool,
                    cx: &mut Context<Self>,
                    set: fn(&mut Self, bool)| {
            Checkbox::new(id).label(label).checked(on).on_click(cx.listener(
                move |v, on: &bool, window, cx| {
                    set(v, *on);
                    v.load(window, cx);
                },
            ))
        };
        v_flex()
            .id("compare")
            .size_full()
            .bg(c.bar)
            .text_color(c.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                let typing = !v.focus.is_focused(window);
                match k.key.as_str() {
                    "escape" if typing => v.focus.focus(window, cx),
                    "escape" => window.remove_window(),
                    "f" if k.modifiers.secondary(cx) => {
                        v.find.read(cx).focus_handle(cx).focus(window, cx)
                    }
                    "f3" => v.find(!k.modifiers.shift, cx),
                    "f2" => v.load(window, cx),
                    "f8" => v.jump(true, cx),
                    "f7" => v.jump(false, cx),
                    "n" if !typing => v.jump(true, cx),
                    "p" if !typing => v.jump(false, cx),
                    _ => {}
                }
            }))
            .child(
                h_flex()
                    .p_2()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        Button::new("next")
                            .small()
                            .label(format!("F8 {}", t!("next-difference")))
                            .on_click(cx.listener(|v, _, _, cx| v.jump(true, cx))),
                    )
                    .child(
                        Button::new("previous")
                            .small()
                            .label(format!("F7 {}", t!("previous-difference")))
                            .on_click(cx.listener(|v, _, _, cx| v.jump(false, cx))),
                    )
                    .child(flag(
                        "blanks",
                        t!("ignore-blanks"),
                        self.options.ignore_whitespace,
                        cx,
                        |v, on| v.options.ignore_whitespace = on,
                    ))
                    .child(flag(
                        "case",
                        t!("ignore-case"),
                        self.options.ignore_case,
                        cx,
                        |v, on| v.options.ignore_case = on,
                    ))
                    .child(flag("binary", t!("compare-binary"), self.bytes, cx, |v, on| {
                        v.bytes = on
                    }))
                    .child(
                        Checkbox::new("brief")
                            .label(t!("only-differences"))
                            .checked(self.brief)
                            .disabled(!text)
                            .on_click(cx.listener(|v, on: &bool, _, cx| {
                                v.brief = *on;
                                if let (Some(b), State::Ready(Diff::Text(d))) = (v.block, &v.state)
                                {
                                    v.show_row(d.blocks[b]);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .w(px(190.))
                            .child(Input::new(&self.find).id("find").small().disabled(!text)),
                    )
                    .when(self.not_found, |d| {
                        d.child(
                            div()
                                .id("not-found")
                                .role(Role::Alert)
                                .text_color(c.error)
                                .child(t!("not-found")),
                        )
                    })
                    .child(
                        icon_button("swap", IconName::ArrowLeftRight, t!("swap-sides")).on_click(
                            cx.listener(|v, _, window, cx| {
                                v.files.reverse();
                                v.load(window, cx);
                            }),
                        ),
                    )
                    .child(div().flex_1())
                    .child(div().id("compare-status").child(status)),
            )
            .child(h_flex().h(px(22.)).child(head(&self.files[0])).child(head(&self.files[1])))
            .child(
                div()
                    .id("lines")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .bg(c.panel)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(12.))
                    .child(
                        uniform_list("rows", count, cx.processor(|v, r, _, cx| v.rows(r, cx)))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

/// What a window of this kind shows, for the tests.
#[cfg(test)]
pub struct Shown {
    pub sides: [String; 2],
    pub lines: usize,
    pub found: Option<usize>,
    pub not_found: bool,
}

#[cfg(test)]
pub fn shown(window: AnyWindowHandle, cx: &App) -> Shown {
    let root = window.downcast::<gpui_kit::base::Root>().unwrap().read(cx).unwrap();
    let view = root.view().clone().downcast::<Compare>().unwrap();
    let v = view.read(cx);
    let lines = match &v.state {
        State::Ready(Diff::Text(_)) if v.brief => v.excerpt.len(),
        State::Ready(Diff::Text(d)) => d.rows.len(),
        _ => 0,
    };
    Shown {
        sides: [0, 1].map(|i| v.files[i].1.path.to_string()),
        lines,
        found: v.found,
        not_found: v.not_found,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use uc_core::{Vfs, VfsPath};
    use uc_io::LocalVfs;

    #[test]
    fn text_and_bytes() {
        let d = tempfile::tempdir().unwrap();
        let file = |n: &str, b: &[u8]| -> File {
            let p = VfsPath::local(d.path().join(n));
            std::fs::write(p.as_local().unwrap(), b).unwrap();
            let m = LocalVfs.symlink_metadata(&p).unwrap();
            (Arc::new(LocalVfs), FileEntry::new(p, m))
        };
        let (a, b) = (file("a", b"one\ntwo\n"), file("b", b"one\n2\n"));
        let r = compare(&Work::default().ctx(), [a.clone(), b.clone()], Default::default(), false)
            .unwrap();
        assert!(matches!(r, Diff::Text(t) if t.blocks == [1]));
        let mut long = vec![0; 100];
        let x = file("x", &long);
        long[20] = 1;
        long.extend([5; 30]);
        let y = file("y", &long);
        let r = compare(&Work::default().ctx(), [x, y], Default::default(), false).unwrap();
        let Diff::Bytes { rows, count, .. } = r else { panic!() };
        assert_eq!((rows, count), (vec![1, 6, 7, 8], 31));
    }
}
