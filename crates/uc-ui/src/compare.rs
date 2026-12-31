//! Shift+F3: two files side by side, as text or as bytes.

use crate::{
    commander::Commander,
    form::{self, Form},
    prelude::*,
};
use parking_lot::Mutex;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Read,
    ops::Range,
    sync::Arc,
};
use uc_core::{
    CreateOptions, FileEntry, FileKind, FileMetadata, VfsError, VfsPath, VfsRef, VfsResult, format,
    path::behind_links,
    text::{TextEncoding, TextFile, looks_binary},
    vfs::{temp_name, write_file},
    viewer::{HEX_WIDTH, columns, hex_line},
};
use uc_ops::{
    JobCtx,
    compare::{Row, RowKind, TextDiff, TextOptions, binary, inline},
};

const LINE: Pixels = px(18.);
/// Larger files are compared byte by byte, which needs no memory.
const MAX_TEXT: u64 = 32 << 20;
/// So many equal lines are left around each difference.
const AROUND: usize = 3;

pub type File = (VfsRef, FileEntry);

/// One of the files as it is in the window.
#[derive(Clone)]
struct Doc {
    content: Arc<Content>,
    /// The version on the disk that this was made from.
    version: Option<FileMetadata>,
    changed: bool,
}

struct Content {
    text: String,
    file: TextFile,
    /// The file cannot be written where it is.
    fixed: bool,
}

type Docs = [Doc; 2];

/// What a comparison has found out.
struct Compared {
    diff: Diff,
    docs: Option<Docs>,
    /// To the last byte, whatever is ignored in the text.
    same: bool,
    /// The files on the disk, when they were read.
    versions: [Option<FileMetadata>; 2],
}

/// All that can be taken back may have this many characters.
const MAX_UNDO: usize = 256 << 20;

/// Why the files were not stored.
enum Unsaved {
    /// Somebody else has changed the one on this side meanwhile, to that.
    Newer(usize, FileMetadata),
    Failed(String),
}

/// What comes when everything is stored.
#[derive(Clone, Copy)]
enum Then {
    Stay,
    Close,
    Reload,
}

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

/// What differs within two lines.
type Marks = (Vec<Range<usize>>, Vec<Range<usize>>);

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
    same: bool,
    /// The texts with all changes. `state` may still show older ones.
    docs: Option<Docs>,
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
    /// Compared again after a change; what is on the screen is the old state.
    busy: bool,
    saving: bool,
    undo: Vec<Docs>,
    /// The line being typed, on which side it is, and what ends that.
    line: Option<(usize, usize, Entity<InputState>, Subscription)>,
    /// Marks of the rows drawn so far.
    marks: RefCell<HashMap<usize, Marks>>,
    /// How many columns are hidden on the left, and how many fit in one half.
    shift: Cell<f32>,
    columns: Cell<usize>,
    /// Width of one in pixels.
    column: f32,
    longest: usize,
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
                same: false,
                docs: None,
                request: 0,
                work: Work::default(),
                brief: false,
                excerpt: Vec::new(),
                block: None,
                find,
                found: None,
                not_found: false,
                busy: false,
                saving: false,
                undo: Vec::new(),
                line: None,
                marks: RefCell::default(),
                shift: Cell::new(0.),
                columns: Cell::new(60),
                column: 7.,
                longest: 0,
                _find: sub,
                scroll: UniformListScrollHandle::new(),
                focus: cx.focus_handle(),
            };
            c.focus.focus(window, cx);
            c.load(None, true, window, cx);
            window.on_window_should_close(cx, {
                let this = cx.weak_entity();
                move |window, cx| this.update(cx, |v, cx| v.may_close(window, cx)).unwrap_or(true)
            });
            c
        })
    });
}

/// `from` is where it comes from, when this is a copy, and `version` what it was
/// before that.
fn read_text(
    (vfs, e): &File,
    from: &File,
    version: Option<FileMetadata>,
) -> VfsResult<Option<Doc>> {
    if vfs.metadata(&e.path)?.size > MAX_TEXT {
        return Ok(None);
    }
    let mut b = Vec::new();
    vfs.open_read(&e.path, 0)?.take(MAX_TEXT + 1).read_to_end(&mut b)?;
    // The size of what is in archives may be an estimate.
    if b.len() as u64 > MAX_TEXT {
        return Ok(None);
    }
    if looks_binary(&b[..b.len().min(8192)]) {
        return Ok(None);
    }
    // From all of it: the first letter with an accent may come late. What
    // cannot be told in letters is compared as bytes.
    let Some(file) = TextFile::new(&b, TextEncoding::detect(&b)) else { return Ok(None) };
    let content = Content { text: file.text(), file, fixed: !from.0.capabilities().write };
    Ok(Some(Doc { content: Arc::new(content), version, changed: false }))
}

fn version_of((vfs, e): &File) -> VfsResult<FileMetadata> {
    vfs.symlink_metadata(&behind_links(&**vfs, &e.path)?)
}

/// The error is another version that somebody else has made meanwhile.
fn store(file: &File, doc: &Doc) -> VfsResult<Result<FileMetadata, FileMetadata>> {
    let to = behind_links(&*file.0, &file.1.path)?;
    let same = |now: &FileMetadata| doc.version.as_ref().is_some_and(|v| now.is_same_version(v));
    let old = version_of(file)?;
    if !same(&old) {
        return Ok(Err(old));
    }
    let bytes = doc.content.file.bytes().ok_or_else(|| VfsError::io(t!("compare-encoding")))?;
    let mut o = CreateOptions::default();
    (o.overwrite, o.size_hint, o.mode) = (true, Some(bytes.len() as u64), old.mode);
    let Some(old) = file.0.local_path(&to) else {
        write_file(&*file.0, &to, o, |w| Ok(w.write_all(&bytes)?))?;
        return version_of(file).map(Ok);
    };
    // The old file goes away only when the new one is on the disk. Whoever may
    // read it may do so again.
    let new = temp_name(old.parent().unwrap_or(&old));
    let (mut o, part) = (std::fs::File::options(), VfsPath::local(&new));
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let made = (|| {
        let mut f = o.write(true).create_new(true).open(&new)?;
        std::io::Write::write_all(&mut f, &bytes)?;
        f.sync_all()?;
        drop(f);
        uc_io::copy::keep_access(&old, &new);
        let now = version_of(file)?;
        if !same(&now) {
            return Ok(Err(now));
        }
        file.0.rename(&part, &to, true)?;
        version_of(file).map(Ok)
    })();
    if !matches!(made, Ok(Ok(_))) {
        let _ = std::fs::remove_file(&new);
    }
    made
}

fn compare(
    ctx: &JobCtx,
    mut files: [File; 2],
    docs: Option<Docs>,
    options: TextOptions,
    bytes: bool,
) -> VfsResult<Compared> {
    let texts = |d: Docs, versions| {
        let [a, b] = d.each_ref().map(|d| &d.content);
        let diff = Diff::Text(TextDiff::new(&a.text, &b.text, options));
        Compared { diff, same: a.file == b.file, docs: Some(d), versions }
    };
    if let Some(d) = docs {
        let versions = d.each_ref().map(|d| d.version.clone());
        return Ok(texts(d, versions));
    }
    let own = files.clone();
    // Before the content: a change made meanwhile is found out then.
    let versions = own.each_ref().map(|f| version_of(f).ok());
    let [v1, v2] = versions.clone();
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
    if !bytes
        && let Some(a) = read_text(&files[0], &own[0], v1)?
        && let Some(b) = read_text(&files[1], &own[1], v2)?
    {
        return Ok(texts([a, b], versions));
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
    let count = d.count + tail.end - tail.start;
    let diff = Diff::Bytes { rows, count, sources, _copies: copies };
    Ok(Compared { diff, docs: None, same: count == 0, versions })
}

impl Compare {
    /// The files, or what is in the window of them. Then the current
    /// difference is shown, unless only a line was typed somewhere.
    fn load(
        &mut self,
        docs: Option<Docs>,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request += 1;
        self.busy = docs.is_some();
        // At once: closing the window has to ask about a change just made.
        self.docs = docs.clone();
        if !self.busy {
            self.state = State::Loading;
            self.block = None;
            self.undo.clear();
        }
        (self.line, self.found, self.not_found) = (None, None, false);
        cx.notify();
        let (files, options, bytes, request) =
            (self.files.clone(), self.options, self.bytes, self.request);
        self.work = Work::default();
        let ctx = self.work.ctx();
        let work = blocking(move || {
            let c = compare(&ctx, files, docs, options, bytes)?;
            Ok((longest(&c.diff), c))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.request != request {
                    return;
                }
                this.busy = false;
                let at = this.current_row().filter(|_| !show);
                this.state = match r {
                    Ok((longest, c)) => {
                        this.longest = longest;
                        // Else the files may have been saved meanwhile.
                        if this.docs.is_none() {
                            this.docs = c.docs;
                            this.on_disk(c.versions);
                        }
                        this.same = c.same;
                        State::Ready(c.diff)
                    }
                    Err(e) => State::Failed(e.to_string()),
                };
                this.marks.borrow_mut().clear();
                this.move_aside(0.);
                this.excerpt = match &this.state {
                    State::Ready(Diff::Text(d)) => d.excerpt(AROUND),
                    _ => Vec::new(),
                };
                this.settle(at, show);
                cx.notify();
            });
        })
        .detach();
    }

    /// What the header tells about the files.
    fn on_disk(&mut self, versions: [Option<FileMetadata>; 2]) {
        for ((_, e), v) in self.files.iter_mut().zip(versions) {
            e.meta = v.unwrap_or_else(|| e.meta.clone());
        }
    }

    /// The first row of the current difference.
    fn current_row(&self) -> Option<Row> {
        let State::Ready(Diff::Text(d)) = &self.state else { return None };
        d.blocks.get(self.block?).map(|r| d.rows[*r])
    }

    /// The current difference among the new ones: the one with these lines or
    /// the next one, else one in the same place.
    fn settle(&mut self, lines: Option<Row>, show: bool) {
        self.block = match &self.state {
            State::Ready(Diff::Text(d)) if !d.is_equal() => {
                let same = |r: &Row| {
                    lines.is_some_and(|l| match l.left {
                        Some(_) => r.left == l.left,
                        None => r.right == l.right,
                    })
                };
                let row = d.rows.iter().position(same);
                let near = |r| d.block_of(r).unwrap_or(d.blocks.partition_point(|b| *b < r));
                let i = row.map(near).or(self.block).unwrap_or(0).min(d.blocks.len() - 1);
                if show {
                    self.show_row(d.blocks[i]);
                }
                Some(i)
            }
            _ => None,
        };
    }

    fn is_changed(&self) -> bool {
        self.docs.as_ref().is_some_and(|d| d.iter().any(|d| d.changed))
    }

    fn can_change(&self, side: usize) -> bool {
        !self.busy && !self.saving && self.docs.as_ref().is_some_and(|d| !d[side].content.fixed)
    }

    /// With the same files, but another way to compare them.
    fn again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_line(window, cx);
        let docs = self.docs.clone().filter(|_| !self.bytes);
        // They are other ones then.
        self.block = None;
        self.load(docs, true, window, cx);
    }

    fn replace(
        &mut self,
        side: usize,
        lines: Range<usize>,
        new: &[String],
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut docs) = self.docs.clone().filter(|_| !self.busy && !self.saving) else {
            return;
        };
        let mut file = docs[side].content.file.clone();
        self.undo.push(docs.clone());
        let size = |d: &Docs| d.iter().map(|d| d.content.text.len()).sum::<usize>();
        while self.undo.len() > 1 && self.undo.iter().map(size).sum::<usize>() > MAX_UNDO {
            self.undo.remove(0);
        }
        file.replace(lines, new);
        docs[side].content = Arc::new(Content { text: file.text(), file, fixed: false });
        docs[side].changed = true;
        self.load(Some(docs), show, window, cx);
    }

    /// The current difference: that side gets what the other one has.
    fn carry(&mut self, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        // After a change everything is compared again, so it ends there.
        self.take_line(window, cx);
        // What is on the screen belongs to the texts only when nothing goes on.
        if !self.can_change(to) {
            return;
        }
        let (Some(b), State::Ready(Diff::Text(d)), Some(docs)) =
            (self.block, &self.state, &self.docs)
        else {
            return;
        };
        let [l, r] = d.block(b);
        let (from, range) = if to == 0 { (r, l) } else { (l, r) };
        let new = docs[1 - to].content.file.lines(from).to_vec();
        // This one will be gone, the next one takes its place.
        self.replace(to, range, &new, true, window, cx);
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The line being typed is the last change.
        if self.line.take().is_some() {
            self.focus.focus(window, cx);
            return cx.notify();
        }
        if !self.busy
            && !self.saving
            && let Some(docs) = self.undo.pop()
        {
            self.load(Some(docs), true, window, cx);
        }
    }

    fn edit_line(&mut self, side: usize, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.take_line(window, cx);
        let State::Ready(Diff::Text(d)) = &self.state else { return };
        if self.busy || self.saving {
            return;
        }
        if !self.can_change(side) {
            return info(t!("compare-fixed"), window, cx);
        }
        let old = [&d.left, &d.right][side][line].clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(old));
        let sub = cx.subscribe_in(&input, window, move |v, _, e, window, cx| match e {
            InputEvent::PressEnter { .. } | InputEvent::Blur => v.take_line(window, cx),
            _ => {}
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.line = Some((side, line, input, sub));
        cx.notify();
    }

    /// What is being typed becomes a part of the text. Only Esc drops it.
    fn take_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((side, line, input, _)) = self.line.take() else { return };
        if input.read(cx).focus_handle(cx).is_focused(window) {
            self.focus.focus(window, cx);
        }
        cx.notify();
        let State::Ready(Diff::Text(d)) = &self.state else { return };
        let (old, new) = (&[&d.left, &d.right][side][line], input.read(cx).value().to_string());
        if new != *old
            && let Some(docs) = &self.docs
        {
            let end = docs[side].content.file.lines(line..line + 1)[0][old.len()..].to_string();
            self.replace(side, line..line + 1, &[new + &end], false, window, cx);
        }
    }

    fn save(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        self.take_line(window, cx);
        if self.saving || !self.is_changed() {
            return;
        }
        let Some(mut docs) = self.docs.clone() else { return };
        self.saving = true;
        cx.notify();
        let files = self.files.clone();
        let work = blocking(move || {
            for side in 0..2 {
                let doc = &mut docs[side];
                if !doc.changed {
                    continue;
                }
                match store(&files[side], doc) {
                    Ok(Ok(v)) => {
                        (doc.changed, doc.version) = (false, Some(v));
                        crate::clip::changed();
                    }
                    Ok(Err(v)) => return Ok((docs, Some(Unsaved::Newer(side, v)))),
                    Err(e) => return Ok((docs, Some(Unsaved::Failed(e.to_string())))),
                }
            }
            Ok((docs, None))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.saving = false;
                cx.notify();
                let (docs, problem) = match r {
                    Ok(r) => r,
                    Err(e) => return notify_error(e, window, cx),
                };
                // What can be taken back is no longer what is on the disk.
                for old in &mut v.undo {
                    for (old, new) in old.iter_mut().zip(&docs).filter(|(_, d)| !d.changed) {
                        old.changed |= !Arc::ptr_eq(&old.content, &new.content);
                        old.version = new.version.clone();
                    }
                }
                v.on_disk(docs.each_ref().map(|d| d.version.clone()));
                v.docs = Some(docs);
                match problem {
                    None => match then {
                        Then::Stay => {}
                        Then::Close => window.remove_window(),
                        Then::Reload => v.load(None, true, window, cx),
                    },
                    Some(Unsaved::Failed(e)) => notify_error(e, window, cx),
                    Some(Unsaved::Newer(side, version)) => {
                        let this = cx.entity();
                        let path = v.files[side].1.path.to_string();
                        Form::new(t!("save"))
                            .field(form::note(t!("compare-newer", path = path)))
                            .danger("overwrite", t!("overwrite"))
                            .open(window, cx, move |_, _, window, cx| {
                                this.update(cx, |v, cx| {
                                    // Exactly this one, not the other file and
                                    // not what may come later.
                                    if let Some(d) = &mut v.docs {
                                        d[side].version = Some(version.clone());
                                    }
                                    v.save(then, window, cx)
                                });
                                Ok(())
                            });
                    }
                }
            });
        })
        .detach();
    }

    /// Asks what to do with changes; true when there are none.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.take_line(window, cx);
        if !self.is_changed() {
            return true;
        }
        self.ask(window, cx, |window, _| window.remove_window(), Then::Close);
        false
    }

    /// The files are read again, and changes made here would be gone.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_line(window, cx);
        if !self.is_changed() {
            return self.load(None, true, window, cx);
        }
        let this = cx.entity();
        let again = move |window: &mut Window, cx: &mut App| {
            this.update(cx, |v, cx| v.load(None, true, window, cx))
        };
        self.ask(window, cx, again, Then::Reload);
    }

    fn ask(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        drop: impl Fn(&mut Window, &mut App) + 'static,
        then: Then,
    ) {
        if self.saving || window.has_active_dialog(cx) {
            return;
        }
        let this = cx.entity();
        Form::new(t!("cmd-compare-content"))
            .field(form::note(format!("{}\n{}", t!("compare-unsaved"), self.unsaved().join("\n"))))
            .button("save", t!("save"))
            .danger("drop", t!("dont-save"))
            .open(window, cx, move |id, _, window, cx| {
                match id {
                    "drop" => drop(window, cx),
                    _ => this.update(cx, |v, cx| v.save(then, window, cx)),
                }
                Ok(())
            });
    }

    fn unsaved(&self) -> Vec<String> {
        let Some(docs) = &self.docs else { return Vec::new() };
        let changed = self.files.iter().zip(docs).filter(|(_, d)| d.changed);
        changed.map(|(f, _)| format!("{}{}", f.0.label(), f.1.path)).collect()
    }

    fn jump(&mut self, forward: bool, cx: &mut Context<Self>) {
        // Another way to compare may have left none.
        let count = match &self.state {
            State::Ready(Diff::Text(d)) => d.blocks.len(),
            _ => 0,
        };
        if count == 0 {
            self.block = None;
        }
        if let State::Ready(Diff::Text(d)) = &self.state
            && count > 0
        {
            let last = count - 1;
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
        if let State::Ready(Diff::Text(d)) = &self.state {
            let (l, r) = self.marks(d, row);
            let first = |s: Option<usize>, lines: &[String], m: &[Range<usize>]| {
                let s = &lines[s?][..m.first()?.start];
                Some(s.chars().map(columns).sum::<usize>())
            };
            let at = &d.rows[row];
            let (l, r) = (first(at.left, &d.left, &l), first(at.right, &d.right, &r));
            self.show_column(l.into_iter().chain(r).min().unwrap_or(0));
        }
    }

    /// To the side only when it cannot be seen otherwise.
    fn show_column(&self, column: usize) {
        let fit = self.columns.get();
        let shift = if column + 8 < fit { 0 } else { column.saturating_sub(fit / 3) };
        self.shift.set(shift as f32);
    }

    fn move_aside(&self, columns: f32) {
        let most = self.longest.saturating_sub(self.columns.get() / 2) as f32;
        self.shift.set((self.shift.get() + columns).min(most).max(0.));
    }

    fn marks(&self, d: &TextDiff, row: usize) -> Marks {
        let new = || match d.rows[row] {
            Row { kind: RowKind::Changed, left: Some(a), right: Some(b) } => {
                inline(&d.left[a], &d.right[b])
            }
            _ => Marks::default(),
        };
        self.marks.borrow_mut().entry(row).or_insert_with(new).clone()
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
            let r = &d.rows[row];
            let place = |l: &[String], n: Option<usize>| {
                let l = uc_core::text::fold(&l[n?]);
                l.find(&text).map(|i| l[..i].chars().map(columns).sum::<usize>())
            };
            let at = place(&d.left, r.left).or_else(|| place(&d.right, r.right));
            self.show_column(at.unwrap_or(0));
        }
        cx.notify();
    }

    fn rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        let State::Ready(d) = &self.state else { return Vec::new() };
        let line = self.line.as_ref().map(|(side, n, input, _)| (*side, *n, input.clone()));
        let this = cx.entity();
        // Never more than can be seen: some files are one line of megabytes.
        let shift = self.shift.get() as usize;
        let seen = |s: Option<&String>, marks| {
            part(s.map_or("", |s| s), marks, shift, self.columns.get() + 8)
        };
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
                        let (ma, mb) = self.marks(d, at);
                        let ((a, ma), (b, mb)) = (seen(a, ma), seen(b, mb));
                        let (ba, bb) = match row.kind {
                            RowKind::Same => (None, None),
                            RowKind::Changed => (Some(c.changed), Some(c.changed)),
                            RowKind::Removed => (Some(c.removed), Some(c.stripe)),
                            RowKind::Added => (Some(c.stripe), Some(c.added)),
                        };
                        let n = |n: Option<usize>| n.map_or(String::new(), |n| (n + 1).to_string());
                        let mine = d.block_of(at);
                        let here = mine.is_some() && mine == self.block;
                        let half = |side: usize, text, marks, bg, at: Option<usize>| {
                            let this = this.clone();
                            let typed =
                                line.as_ref().filter(|l| Some((l.0, l.1)) == at.map(|n| (side, n)));
                            if let Some((.., input)) = typed {
                                return div().flex_1().min_w_0().h(LINE).bg(c.cursor).child(
                                    Input::new(input)
                                        .id("line-text")
                                        .appearance(false)
                                        .small()
                                        .h(LINE),
                                );
                            }
                            half(text, marks, bg, n(at))
                                .border_l_4()
                                .border_color(if here {
                                    c.active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .on_mouse_down(MouseButton::Left, move |e, window, cx| {
                                    this.update(cx, |v, cx| {
                                        if e.click_count == 2
                                            && let Some(n) = at
                                        {
                                            v.edit_line(side, n, window, cx);
                                        } else if mine.is_some() {
                                            v.block = mine;
                                            cx.notify();
                                        }
                                    })
                                })
                        };
                        (half(0, a, ma, ba, row.left), half(1, b, mb, bb, row.right))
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
                            let (text, marks) = seen(Some(&text), marks(x, y));
                            half(text, marks, None, String::new())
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

/// Columns of the longest line.
fn longest(d: &Diff) -> usize {
    match d {
        Diff::Text(d) => {
            let lines = d.left.iter().chain(&d.right);
            lines.map(|l| l.chars().map(columns).sum()).max().unwrap_or(0)
        }
        Diff::Bytes { .. } => hex_line(0, &[0; HEX_WIDTH as usize]).len(),
    }
}

/// So many columns of a line, and the marks in them.
fn part(
    s: &str,
    marks: Vec<Range<usize>>,
    from: usize,
    count: usize,
) -> (String, Vec<Range<usize>>) {
    let (mut column, mut start, mut end) = (0, None, s.len());
    for (i, c) in s.char_indices() {
        if start.is_none() && column >= from {
            start = Some(i);
        }
        if column >= from + count {
            end = i;
            break;
        }
        column += columns(c);
    }
    let start = start.unwrap_or(end);
    let marks = marks.into_iter().map(|m| m.start.max(start)..m.end.min(end));
    let marks = marks.filter(|m| m.start < m.end).map(|m| m.start - start..m.end - start);
    (s[start..end].to_string(), marks.collect())
}

impl Render for Compare {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = window.text_system();
        let mono = text.resolve_font(&font(cx.theme().mono_font_family.clone()));
        self.column = text.em_advance(mono, px(12.)).map_or(self.column, f32::from).max(1.);
        // Without the number of the line and the border.
        let half = f32::from(window.viewport_size().width) / 2. - 64.;
        self.columns.set((half / self.column).max(8.) as usize);
        let c = colors(cx);
        let text = matches!(self.state, State::Ready(Diff::Text(..)));
        let (mut count, status) = match &self.state {
            State::Loading => (0, t!("loading")),
            State::Failed(e) => (0, e.clone()),
            State::Ready(Diff::Text(d)) if d.is_equal() => {
                let same = if self.same { t!("files-equal") } else { t!("texts-equal") };
                (d.rows.len(), same)
            }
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
        let changed = self.is_changed();
        let into = |side: usize| self.block.is_some() && self.can_change(side);
        let into = [into(0), into(1)];
        let head = |side: usize| {
            let f = &self.files[side];
            let star = if self.docs.as_ref().is_some_and(|d| d[side].changed) { "* " } else { "" };
            div().flex_1().min_w_0().px_2().truncate().font_weight(FontWeight::BOLD).child(format!(
                "{star}{}{}   {} B   {}",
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
            Checkbox::new(id).label(label).checked(on).disabled(self.saving).on_click(cx.listener(
                move |v, on: &bool, window, cx| {
                    set(v, *on);
                    v.again(window, cx);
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
                let main = k.modifiers.secondary(cx);
                match k.key.as_str() {
                    "escape" if v.line.is_some() => {
                        v.line = None;
                        v.focus.focus(window, cx);
                        cx.notify();
                    }
                    "s" if main => v.save(Then::Stay, window, cx),
                    "z" if main && !typing => v.undo(window, cx),
                    "left" if k.modifiers.alt && !typing => v.carry(0, window, cx),
                    "right" if k.modifiers.alt && !typing => v.carry(1, window, cx),
                    "left" | "right" if !typing => {
                        v.move_aside(if k.key == "left" { -8. } else { 8. });
                        cx.notify();
                    }
                    "escape" if typing => v.focus.focus(window, cx),
                    "escape" => {
                        if v.may_close(window, cx) {
                            window.remove_window();
                        }
                    }
                    "f" if main => v.find.read(cx).focus_handle(cx).focus(window, cx),
                    "f3" => v.find(!k.modifiers.shift, cx),
                    "f2" => v.reload(window, cx),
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
                    .child(
                        icon_button("to-left", IconName::ArrowLeft, t!("compare-to-left"))
                            .disabled(!into[0])
                            .on_click(cx.listener(|v, _, w, cx| v.carry(0, w, cx))),
                    )
                    .child(
                        icon_button("to-right", IconName::ArrowRight, t!("compare-to-right"))
                            .disabled(!into[1])
                            .on_click(cx.listener(|v, _, w, cx| v.carry(1, w, cx))),
                    )
                    .child(
                        icon_button("undo", IconName::Undo2, format!("{} (Ctrl+Z)", t!("undo")))
                            .disabled(
                                self.line.is_none()
                                    && (self.undo.is_empty() || self.busy || self.saving),
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.undo(w, cx))),
                    )
                    .child(
                        icon_button("save", IconName::Save, format!("{} (Ctrl+S)", t!("save")))
                            .disabled(!(changed || self.line.is_some()) || self.saving)
                            .on_click(cx.listener(|v, _, w, cx| v.save(Then::Stay, w, cx))),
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
                    .child(
                        flag("binary", t!("compare-binary"), self.bytes, cx, |v, on| v.bytes = on)
                            // That one reads the files on the disk.
                            .disabled(changed || self.line.is_some()),
                    )
                    .child(
                        Checkbox::new("brief")
                            .label(t!("only-differences"))
                            .checked(self.brief)
                            .disabled(!text)
                            .on_click(cx.listener(|v, on: &bool, _, cx| {
                                v.brief = *on;
                                if let (Some(b), State::Ready(Diff::Text(d))) = (v.block, &v.state)
                                {
                                    v.show_row(d.blocks[b.min(d.blocks.len() - 1)]);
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
                                v.take_line(window, cx);
                                if v.busy || v.saving {
                                    return;
                                }
                                v.files.reverse();
                                v.undo.iter_mut().for_each(|d| d.reverse());
                                let mut docs = v.docs.clone();
                                docs.iter_mut().for_each(|d| d.reverse());
                                let undo = std::mem::take(&mut v.undo);
                                v.load(docs, true, window, cx);
                                v.undo = undo;
                            }),
                        ),
                    )
                    .child(div().flex_1())
                    .child(div().id("compare-status").child(status)),
            )
            .child(h_flex().h(px(22.)).child(head(0)).child(head(1)))
            .child(
                div()
                    .id("lines")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .bg(c.panel)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(12.))
                    .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                        let x = f32::from(e.delta.pixel_delta(LINE).x);
                        if x != 0. {
                            v.move_aside(-x / v.column);
                            cx.notify();
                        }
                    }))
                    .child(
                        uniform_list("rows", count, cx.processor(|v, r, _, cx| v.rows(r, cx)))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

/// Files with changes that were not stored, in all windows of this kind.
pub fn unsaved(cx: &App) -> Vec<String> {
    let views = cx.windows().into_iter().filter_map(|w| {
        let root = w.downcast::<gpui_kit::base::Root>()?.read(cx).ok()?;
        root.view().clone().downcast::<Compare>().ok()
    });
    views.flat_map(|v| v.read(cx).unsaved()).collect()
}

/// What a window of this kind shows, for the tests.
#[cfg(test)]
pub struct Shown {
    pub blocks: usize,
    pub busy: bool,
    pub sides: [String; 2],
    pub lines: usize,
    pub found: Option<usize>,
    pub not_found: bool,
    pub block: Option<usize>,
    pub shift: f32,
    pub same: bool,
    pub sizes: [u64; 2],
}

#[cfg(test)]
pub fn edit(window: AnyWindowHandle, side: usize, line: usize, cx: &mut App) {
    let root = window.downcast::<gpui_kit::base::Root>().unwrap();
    let view = root.read(cx).unwrap().view().clone().downcast::<Compare>().unwrap();
    window.update(cx, |_, w, cx| view.update(cx, |v, cx| v.edit_line(side, line, w, cx))).unwrap();
}

#[cfg(test)]
pub fn shown(window: AnyWindowHandle, cx: &App) -> Shown {
    let root = window.downcast::<gpui_kit::base::Root>().unwrap().read(cx).unwrap();
    let view = root.view().clone().downcast::<Compare>().unwrap();
    let v = view.read(cx);
    let lines = match &v.state {
        State::Ready(Diff::Text(..)) if v.brief => v.excerpt.len(),
        State::Ready(Diff::Text(d)) => d.rows.len(),
        _ => 0,
    };
    let blocks = match &v.state {
        State::Ready(Diff::Text(d)) => d.blocks.len(),
        _ => 0,
    };
    Shown {
        blocks,
        busy: v.busy || v.saving,
        sides: [0, 1].map(|i| v.files[i].1.path.to_string()),
        lines,
        found: v.found,
        not_found: v.not_found,
        block: v.block,
        shift: v.shift.get(),
        same: v.same,
        sizes: [0, 1].map(|i| v.files[i].1.meta.size),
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
        let r = compare(
            &Work::default().ctx(),
            [a.clone(), b.clone()],
            None,
            Default::default(),
            false,
        )
        .unwrap();
        assert!(matches!(r.diff, Diff::Text(t) if t.blocks == [1]));
        let mut long = vec![0; 100];
        let x = file("x", &long);
        long[20] = 1;
        long.extend([5; 30]);
        let y = file("y", &long);
        let r = compare(&Work::default().ctx(), [x, y], None, Default::default(), false).unwrap();
        let Diff::Bytes { rows, count, .. } = r.diff else { panic!() };
        assert_eq!((rows, count), (vec![1, 6, 7, 8], 31));

        // The first letter with an accent comes late, and differs.
        let late = |b: u8| [&b"plain text\n".repeat(1000)[..], &[b, b'\n']].concat();
        let same = |a: &[u8], b: &[u8]| {
            let files = [file("s", a), file("t", b)];
            let options = TextOptions { ignore_whitespace: true, ..Default::default() };
            let r = compare(&Work::default().ctx(), files, None, options, false).unwrap();
            let Diff::Text(t) = r.diff else { panic!() };
            (t.is_equal(), r.same, r.docs.unwrap()[0].content.file.encoding())
        };
        let old = TextEncoding::Windows1250;
        assert_eq!(same(&late(0x9a), &late(0x9e)), (false, false, old));
        assert_eq!(same(&late(0x9a), &late(0x9a)), (true, true, old));
        // The text is, the files are not.
        assert_eq!(same(b"a\nb\n", b"a\r\nb\r\n"), (true, false, TextEncoding::Utf8));
        assert_eq!(same(b"a\n", b"\xef\xbb\xbfa\n"), (true, false, TextEncoding::Utf8));
        assert_eq!(same(b"a b\n", b"a  b\n"), (true, false, TextEncoding::Utf8));
    }
}
