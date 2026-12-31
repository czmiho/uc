//! Lister (F3) and quick view: text, hex and images. Text and hex read only
//! the lines on the screen, so the size of the file does not matter.

use crate::{
    commander::{Commander, in_main},
    form::{self, Form},
    prelude::*,
};
use component::menu::DropdownMenu as _;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::Read,
    ops::Range,
    rc::Rc,
    sync::{Arc, LazyLock},
};
use syntect::{
    easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet, util::LinesWithEndings,
};
use uc_core::{
    FileEntry, FileKind, FileMetadata, ReadSeek, Vfs, VfsError, VfsPath, VfsRef, VfsResult, format,
    text::TextEncoding,
    viewer::{HEX_WIDTH, ViewLine, ViewMode, Viewer},
};

use tempfile::TempPath;
use uc_io::LocalVfs;
use uc_ops::JobCtx;
use uc_search::{TextMode, TextQuery, content::ContentMatcher};

const LINE: Pixels = px(18.);
const TEXT: Pixels = px(13.);
const MAX_IMAGE: u64 = 64 << 20;
const MAX_HIGHLIGHT: u64 = 1 << 20;
const MAX_CLIPBOARD: u64 = 16 << 20;
/// Larger files are not transferred only because the cursor is on them.
const MAX_QUICK: u64 = 32 << 20;

/// Colours of a line, by the offset the line starts at.
type Paint = BTreeMap<u64, Vec<(Range<usize>, Hsla)>>;

/// Of a file from a server. Lines are read while drawing, which must never wait
/// for the network.
type LocalCopy = Option<Arc<TempPath>>;

enum Content {
    Nothing,
    Loading,
    /// With the file as it was when it was opened.
    File(Box<Viewer>, Paint, LocalCopy, FileMetadata),
    Image(Shown),
    Message(String),
}

/// A picture on the screen.
struct Shown {
    /// Can be turned.
    pixels: Option<Arc<RenderImage>>,
    /// Moving pictures and drawings.
    other: Option<Arc<Image>>,
    /// Width and height, when they are known.
    size: Option<[u32; 2]>,
    bytes: u64,
}

/// Graphics cards do not take larger ones.
const LONGEST: u32 = 8192;
const LARGEST_ZOOM: f32 = 32.;

impl Shown {
    fn new(format: ImageFormat, data: Vec<u8>) -> Self {
        let (bytes, at) = (data.len() as u64, || std::io::Cursor::new(&data));
        let still = !matches!(format, ImageFormat::Svg | ImageFormat::Gif);
        let decode = || crate::thumbs::decode(image::ImageReader::new(at()), LONGEST);
        // Damaged files must not end the program.
        let decode = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).ok()?;
        if let Some((pixels, size)) = still.then(decode).flatten() {
            return Self { pixels: Some(pixels), other: None, size: Some(size), bytes };
        }
        let size = image::ImageReader::new(at()).with_guessed_format().ok();
        let size = size.and_then(|r| r.into_dimensions().ok()).map(|(w, h)| [w, h]);
        let other = Some(Arc::new(Image::from_bytes(format, data)));
        Self { pixels: None, other, size, bytes }
    }

    fn turned(&self, right: bool) -> Option<Self> {
        let old = self.pixels.as_ref()?;
        let size = old.size(0);
        let (w, h) = (size.width.0 as u32, size.height.0 as u32);
        let data = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w, h, old.as_bytes(0)?)?;
        let turn = if right { image::imageops::rotate90 } else { image::imageops::rotate270 };
        let new = Arc::new(RenderImage::new(vec![image::Frame::new(turn(&data))]));
        let size = self.size.map(|[w, h]| [h, w]);
        Some(Self { pixels: Some(new), other: None, size, bytes: self.bytes })
    }

    fn source(&self) -> Option<ImageSource> {
        let pixels = self.pixels.clone().map(ImageSource::from);
        pixels.or_else(|| self.other.clone().map(ImageSource::from))
    }
}

pub struct Lister {
    /// For editing; `None` in the quick view.
    app: Option<Entity<Commander>>,
    vfs: Option<VfsRef>,
    entry: Option<FileEntry>,
    siblings: Vec<FileEntry>,
    content: Content,
    request: u64,
    work: Work,
    /// Part of the main window, which keeps the keyboard.
    embedded: bool,
    wrap: bool,
    shift: f32,
    /// Part of a line that the wheel has gone.
    wheel: f32,
    /// Width of a character, as drawn the last time.
    column: f32,
    /// Of a picture; `None` when it fits the window.
    zoom: Option<f32>,
    pan: ScrollHandle,
    /// Where the mouse took hold of the picture.
    held: Option<Point<Pixels>>,
    focus: FocusHandle,
    area: Rc<Cell<Bounds<Pixels>>>,
    lines: Vec<ViewLine>,
    /// Where they were drawn the last time.
    drawn: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    asked: Option<Asked>,
    found: Option<Range<u64>>,
    /// First and last selected line, as byte ranges.
    selection: Option<(Range<u64>, Range<u64>)>,
}

/// What to find, as the user has typed it.
#[derive(Clone)]
struct Asked {
    text: String,
    hex: bool,
    case: bool,
}

enum Place {
    Part(f64),
    Byte(u64),
}

impl Asked {
    /// `None` when there is nothing to look for in this encoding.
    fn matcher(&self, e: TextEncoding) -> Option<ContentMatcher> {
        let mode = if self.hex { TextMode::Hex } else { TextMode::Plain };
        let query = TextQuery {
            pattern: self.text.clone(),
            mode,
            case_sensitive: self.case,
            encodings: vec![e],
            ..Default::default()
        };
        ContentMatcher::new(&query).ok().filter(|_| !self.text.is_empty())
    }
}

/// `50 %`, `1234` or `0x4d2`.
fn parse_place(s: &str) -> Option<Place> {
    let s = s.trim().to_lowercase();
    if let Some(p) = s.strip_suffix('%') {
        let p: f64 = p.trim().replace(',', ".").parse().ok()?;
        return (0. ..=100.).contains(&p).then_some(Place::Part(p / 100.));
    }
    let digits = s.replace([' ', '\u{a0}'], "");
    match digits.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => digits.parse().ok(),
    }
    .map(Place::Byte)
}

pub fn open(
    app: Entity<Commander>,
    vfs: VfsRef,
    siblings: Vec<FileEntry>,
    entry: FileEntry,
    cx: &mut App,
) {
    let title = format!("{}{}", vfs.label(), entry.path);
    crate::tool_window(&title, 900., 700., cx, move |window, cx| {
        cx.new(|cx| {
            let mut l = Lister::empty(window, cx);
            l.embedded = false;
            l.app = Some(app);
            l.siblings = siblings;
            l.focus.focus(window, cx);
            l.show(Some((vfs, entry)), window, cx);
            l
        })
    });
}

pub fn image_format(name: &str) -> Option<ImageFormat> {
    Some(match name.rsplit_once('.')?.1.to_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" | "jpe" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}

/// How to show a file.
#[derive(Clone, Copy)]
struct How {
    dark: bool,
    as_image: bool,
    /// Chosen by the content when it is `None`.
    mode: Option<ViewMode>,
    quick: bool,
}

fn load(ctx: &JobCtx, vfs: &VfsRef, e: &FileEntry, how: How) -> VfsResult<Content> {
    // Reading a pipe or a device could block forever.
    let meta = vfs.metadata(&e.path)?;
    if meta.kind != FileKind::File {
        return Err(VfsError::unsupported("viewing this kind of file").at(&e.path));
    }
    // From an archive, too: unpacking has to end when the user goes on, and
    // searching must not unpack it again.
    let fetched = vfs.capabilities().remote || !vfs.capabilities().random_access;
    if fetched && how.quick && meta.size > MAX_QUICK {
        return Ok(Content::Message(t!("quick-view-large")));
    }
    let mut copy: LocalCopy = None;
    if fetched {
        let max = if how.quick { MAX_QUICK } else { u64::MAX };
        match fetch(ctx, vfs, &e.path, max)? {
            Some(c) => copy = Some(Arc::new(c)),
            None => return Ok(Content::Message(t!("quick-view-large"))),
        }
    }
    let src = source(vfs, e, &copy)?;
    let name = e.name.to_string_lossy();
    if how.as_image
        && meta.size <= MAX_IMAGE
        && let Some(f) = image_format(&name)
    {
        let mut b = Vec::new();
        src.take(MAX_IMAGE).read_to_end(&mut b)?;
        return Ok(Content::Image(Shown::new(f, b)));
    }
    let mut v = Viewer::new(src)?;
    v.mode = how.mode.unwrap_or(v.mode);
    let text =
        v.mode == ViewMode::Text && v.encoding == TextEncoding::Utf8 && v.size <= MAX_HIGHLIGHT;
    let paint = if text {
        highlight(&name, &v.read_at(0, v.size as usize)?, how.dark)
    } else {
        Paint::new()
    };
    Ok(Content::File(Box::new(v), paint, copy, meta))
}

fn source(vfs: &VfsRef, e: &FileEntry, copy: &LocalCopy) -> VfsResult<Box<dyn ReadSeek>> {
    match copy {
        Some(c) => LocalVfs.open_seek(&VfsPath::local(&***c)),
        None => vfs.open_seek(&e.path),
    }
}

fn highlight(name: &str, data: &[u8], dark: bool) -> Paint {
    static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
    static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
    let mut out = Paint::new();
    let Ok(text) = std::str::from_utf8(data) else { return out };
    let ext = name.rsplit('.').next().unwrap_or("");
    let syntax = SYNTAXES
        .find_syntax_by_extension(name)
        .or_else(|| SYNTAXES.find_syntax_by_extension(ext))
        .or_else(|| SYNTAXES.find_syntax_by_first_line(text.lines().next()?));
    let Some(syntax) = syntax.filter(|s| s.name != "Plain Text") else { return out };
    let theme = &THEMES.themes[if dark { "base16-ocean.dark" } else { "InspiredGitHub" }];
    let mut h = HighlightLines::new(syntax, theme);
    let mut offset = 0;
    for line in LinesWithEndings::from(text) {
        // Minified files would take ages.
        if line.len() > 4000 {
            break;
        }
        let Ok(parts) = h.highlight_line(line, &SYNTAXES) else { break };
        let mut at = 0;
        let runs = parts
            .into_iter()
            .map(|(style, s)| {
                let c = style.foreground;
                at += s.len();
                (at - s.len()..at, rgb(u32::from_be_bytes([0, c.r, c.g, c.b])).into())
            })
            .collect();
        out.insert(offset, runs);
        offset += line.len() as u64;
    }
    out
}

impl Lister {
    pub fn empty(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            app: None,
            vfs: None,
            entry: None,
            siblings: Vec::new(),
            content: Content::Nothing,
            request: 0,
            work: Work::default(),
            embedded: true,
            wrap: false,
            shift: 0.,
            wheel: 0.,
            column: 8.,
            zoom: None,
            pan: ScrollHandle::new(),
            held: None,
            focus: cx.focus_handle(),
            area: Rc::default(),
            lines: Vec::new(),
            drawn: Rc::default(),
            asked: None,
            found: None,
            selection: None,
        }
    }

    #[cfg(test)]
    pub fn size(&self) -> Option<u64> {
        match &self.content {
            Content::File(v, ..) => Some(v.size),
            _ => None,
        }
    }

    pub fn show(
        &mut self,
        file: Option<(VfsRef, FileEntry)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = match (&file, &self.vfs, &self.entry) {
            (Some((v, e)), Some(vfs), Some(old)) => {
                e.path == old.path && v.id() == vfs.id() && e.meta.is_same_version(&old.meta)
            }
            _ => false,
        };
        if same && self.embedded {
            return;
        }
        (self.found, self.selection, self.shift, self.zoom) = (None, None, 0., None);
        (self.vfs, self.entry) = match file {
            Some((v, e)) => (Some(v), Some(e)),
            None => (None, None),
        };
        self.reload(true, None, window, cx);
    }

    fn reload(
        &mut self,
        as_image: bool,
        mode: Option<ViewMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request += 1;
        self.work = Work::default();
        self.replace(Content::Nothing, window, cx);
        cx.notify();
        let (Some(vfs), Some(e)) = (self.vfs.clone(), self.entry.clone()) else { return };
        self.content = Content::Loading;
        let request = self.request;
        let how = How { dark: cx.theme().is_dark(), as_image, mode, quick: self.embedded };
        let ctx = self.work.ctx();
        let work = blocking(move || load(&ctx, &vfs, &e, how));
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.request != request {
                    return;
                }
                this.content = r.unwrap_or_else(|e| Content::Message(e.to_string()));
                cx.notify();
            });
        })
        .detach();
    }

    fn replace(&mut self, new: Content, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.content, new);
        if let Content::Image(Shown { pixels: Some(p), .. }) = old {
            // The graphics card has a copy.
            cx.drop_image(p, Some(window));
        }
    }

    fn turn(&mut self, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Image(i) = &self.content
            && let Some(new) = i.turned(right)
        {
            self.replace(Content::Image(new), window, cx);
            cx.notify();
        }
    }

    /// It can be made larger, and turned. Others are drawn by the system as they
    /// are.
    fn picture(&self) -> (bool, bool) {
        match &self.content {
            Content::Image(i) => (i.size.is_some(), i.pixels.is_some()),
            _ => (false, false),
        }
    }

    /// How large the picture is now against its own size.
    fn scale(&self) -> f32 {
        let Content::Image(Shown { size: Some([w, h]), .. }) = &self.content else { return 1. };
        let area = self.area.get().size;
        let fit = (area.width / px(*w as f32)).min(area.height / px(*h as f32));
        self.zoom.unwrap_or(fit.clamp(0.001, 1.))
    }

    fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        let old = self.scale();
        self.zoom = zoom.map(|z| z.clamp(0.02, LARGEST_ZOOM));
        // What is in the middle stays there.
        let (by, area) = (self.scale() / old, self.area.get().size);
        let at = self.pan.offset();
        let middle = |o: Pixels, a: Pixels| (o - a / 2.) * by + a / 2.;
        let to = point(middle(at.x, area.width), middle(at.y, area.height));
        self.pan.set_offset(point(to.x.min(px(0.)), to.y.min(px(0.))));
        cx.notify();
    }

    fn move_picture(&mut self, by: Point<Pixels>, cx: &mut Context<Self>) {
        let (to, max) = (self.pan.offset() + by, self.pan.max_offset());
        let limit = |v: Pixels, max: Pixels| v.max(-max).min(px(0.));
        self.pan.set_offset(point(limit(to.x, max.x), limit(to.y, max.y)));
        cx.notify();
    }

    /// Keys that mean something else for a picture. False for all others.
    fn image_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.content, Content::Image(_)) {
            return false;
        }
        let page = self.area.get().size.height - px(40.);
        let by = |x: Pixels, y: Pixels| point(x, y);
        let zero = px(0.);
        match key {
            "+" | "=" | "add" => self.set_zoom(Some(self.scale() * 1.25), cx),
            "-" | "subtract" => self.set_zoom(Some(self.scale() / 1.25), cx),
            "0" => self.set_zoom(Some(1.), cx),
            "f" => self.set_zoom(None, cx),
            "r" => self.turn(true, window, cx),
            "l" => self.turn(false, window, cx),
            "down" => self.move_picture(by(zero, px(-60.)), cx),
            "up" => self.move_picture(by(zero, px(60.)), cx),
            "right" => self.move_picture(by(px(-60.), zero), cx),
            "left" => self.move_picture(by(px(60.), zero), cx),
            "pagedown" => self.move_picture(by(zero, -page), cx),
            "pageup" => self.move_picture(by(zero, page), cx),
            _ => return false,
        }
        true
    }

    fn page(&self) -> usize {
        ((self.area.get().size.height / LINE) as usize).max(1)
    }

    fn viewer(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Viewer, usize) -> VfsResult<()>,
    ) {
        let page = self.page();
        if let Content::File(v, ..) = &mut self.content {
            if let Err(e) = f(v, page) {
                self.content = Content::Message(e.to_string());
            }
            cx.notify();
        }
    }

    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &self.entry else { return };
        let at = self.siblings.iter().position(|s| s.path == e.path);
        let next = at
            .and_then(|i| i.checked_add_signed(delta))
            .and_then(|i| self.siblings.get(i))
            .cloned();
        if let (Some(n), Some(v)) = (next, self.vfs.clone()) {
            // The user may have left the server while this window was open.
            if let Some(app) = &self.app {
                app.update(cx, |a, _| a.net.is_open_again(&v));
            }
            window.set_window_title(&format!("{}{}", v.label(), n.path));
            self.show(Some((v, n)), window, cx);
        }
    }

    fn set_mode(&mut self, mode: ViewMode, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.content, Content::Image(_)) {
            return self.reload(false, Some(mode), window, cx);
        }
        self.viewer(cx, |v, _| {
            v.mode = mode;
            v.seek_line_containing(v.offset)
        });
    }

    fn encoding(&self) -> Option<TextEncoding> {
        match &self.content {
            Content::File(v, ..) => Some(v.encoding),
            _ => None,
        }
    }

    fn next_encoding(&mut self, cx: &mut Context<Self>) {
        let i = TextEncoding::ALL.iter().position(|e| Some(*e) == self.encoding()).unwrap_or(0);
        self.set_encoding(TextEncoding::ALL[(i + 1) % TextEncoding::ALL.len()], cx);
    }

    fn set_encoding(&mut self, e: TextEncoding, cx: &mut Context<Self>) {
        self.viewer(cx, |v, _| {
            v.encoding = e;
            // Two-byte encodings read from an even place.
            v.offset -= v.offset % v.encoding.unit() as u64;
            Ok(())
        });
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Content::File(v, ..) = &self.content {
            self.selection = Some((0..0, v.size..v.size));
            cx.notify();
        }
    }

    /// To a part of the file in percent, or to a byte.
    fn go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.encoding().is_none() {
            return;
        }
        let this = cx.entity();
        Form::new(t!("go-to-place"))
            .field(form::text("at", t!("go-to-place-help"), "50 %"))
            .button("ok", t!("ok"))
            .open(window, cx, move |_, v, _, cx| {
                let place = parse_place(&v.text("at")).ok_or_else(|| t!("invalid-value"))?;
                this.update(cx, |l, cx| {
                    l.viewer(cx, |v, _| match place {
                        Place::Part(f) => v.seek_fraction(f),
                        Place::Byte(n) => v.seek_line_containing(n.min(v.size)),
                    })
                });
                Ok(())
            });
    }

    fn edit(&mut self, cx: &mut Context<Self>) {
        let (Some(app), Some(v), Some(e)) =
            (self.app.clone(), self.vfs.clone(), self.entry.clone())
        else {
            return;
        };
        in_main(&app, cx, move |a, window, cx| a.edit_file(v, e, window, cx));
    }

    fn menus(&self, cx: &mut Context<Self>) -> impl IntoElement {
        type Do = fn(&mut Lister, &mut Window, &mut Context<Lister>);
        // Label, key, whether it is on, what it does.
        type Entry = Option<(String, &'static str, bool, Do)>;
        let mode = match &self.content {
            Content::File(v, ..) => Some(v.mode),
            _ => None,
        };
        let image = matches!(self.content, Content::Image(_));
        let menus: [(&'static str, String, Vec<Entry>); 3] = [
            (
                "menu-file",
                t!("lister-file"),
                vec![
                    Some((t!("lister-next"), "N", false, |l, w, cx| l.step(1, w, cx))),
                    Some((t!("lister-previous"), "P", false, |l, w, cx| l.step(-1, w, cx))),
                    Some((t!("cmd-edit"), "F4", false, |l, _, cx| l.edit(cx))),
                    None,
                    Some((t!("close"), "Esc", false, |_, w, _| w.remove_window())),
                ],
            ),
            (
                "menu-edit",
                t!("lister-edit"),
                vec![
                    Some((t!("copy"), "Ctrl+C", false, |l, w, cx| l.copy(w, cx))),
                    Some((t!("select-all"), "Ctrl+A", false, |l, _, cx| l.select_all(cx))),
                    None,
                    Some((t!("find"), "F7", false, |l, w, cx| l.find_dialog(w, cx))),
                    Some((t!("find-next"), "F3", false, |l, w, cx| l.find_next(w, cx))),
                    Some((t!("go-to-place"), "Ctrl+G", false, |l, w, cx| l.go_to(w, cx))),
                ],
            ),
            (
                "menu-view",
                t!("lister-view"),
                vec![
                    Some((t!("view-text"), "1", mode == Some(ViewMode::Text), |l, w, cx| {
                        l.set_mode(ViewMode::Text, w, cx)
                    })),
                    Some(("Hex".into(), "3", mode == Some(ViewMode::Hex), |l, w, cx| {
                        l.set_mode(ViewMode::Hex, w, cx)
                    })),
                    Some((t!("view-image"), "5", image, |l, w, cx| l.reload(true, None, w, cx))),
                    None,
                    Some((t!("view-wrap"), "W", self.wrap, |l, _, cx| {
                        l.wrap = !l.wrap;
                        cx.notify();
                    })),
                    None,
                    Some((t!("image-larger"), "+", false, |l, w, cx| {
                        l.image_key("+", w, cx);
                    })),
                    Some((t!("image-smaller"), "−", false, |l, w, cx| {
                        l.image_key("-", w, cx);
                    })),
                    Some((t!("image-original"), "0", self.zoom == Some(1.), |l, w, cx| {
                        l.image_key("0", w, cx);
                    })),
                    Some((t!("image-fit"), "F", image && self.zoom.is_none(), |l, w, cx| {
                        l.image_key("f", w, cx);
                    })),
                    Some((t!("image-left"), "L", false, |l, w, cx| l.turn(false, w, cx))),
                    Some((t!("image-right"), "R", false, |l, w, cx| l.turn(true, w, cx))),
                ],
            ),
        ];
        let (zooms, turns) = self.picture();
        let this = cx.entity();
        let button =
            |id: &'static str, label: String| Button::new(id).ghost().xsmall().label(label);
        h_flex().h(px(24.)).px_1().children(menus.map(|(id, label, entries)| {
            let this = this.clone();
            button(id, label).dropdown_menu(move |mut menu, _, _| {
                for e in &entries {
                    let Some((label, key, on, run)) = e.clone() else {
                        menu = menu.separator();
                        continue;
                    };
                    let this = this.clone();
                    let row = move |_: &mut Window, _: &mut App| {
                        h_flex()
                            .w_full()
                            .gap_6()
                            .justify_between()
                            .child(label.clone())
                            .child(div().opacity(0.6).child(key))
                    };
                    let off = match key {
                        "+" | "−" | "0" | "F" => !zooms,
                        "L" | "R" => !turns,
                        _ => false,
                    };
                    let item = PopupMenuItem::element(row).checked(on).disabled(off);
                    menu = menu.item(item.on_click(move |_, window, cx| {
                        this.update(cx, |l, cx| {
                            l.focus.focus(window, cx);
                            run(l, window, cx);
                        })
                    }));
                }
                menu
            })
        }))
    }

    /// The encoding in use, and the others below it.
    fn encodings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (now, this) = (self.encoding(), cx.entity());
        Button::new("encoding")
            .ghost()
            .xsmall()
            .label(now.map_or_else(|| t!("view-encoding"), |e| e.name().to_string()))
            .tooltip(format!("E {}", t!("view-encoding")))
            .dropdown_caret(true)
            .disabled(now.is_none())
            .dropdown_menu(move |mut menu, _, _| {
                for e in TextEncoding::ALL {
                    let this = this.clone();
                    let item = PopupMenuItem::new(e.name()).checked(Some(e) == now);
                    menu = menu.item(item.on_click(move |_, _, cx| {
                        this.update(cx, |l, cx| l.set_encoding(e, cx));
                    }));
                }
                menu
            })
    }

    fn find_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Content::File(v, ..) = &self.content else { return };
        let (encoding, this) = (v.encoding, cx.entity());
        let old =
            self.asked.clone().unwrap_or(Asked { text: String::new(), hex: false, case: false });
        Form::new(t!("find"))
            .field(form::text("text", t!("find-text"), old.text))
            .field(form::check("hex", t!("find-hex"), old.hex))
            .field(form::check("case", t!("case-sensitive"), old.case))
            .button("ok", t!("find"))
            .open(window, cx, move |_, v, window, cx| {
                let (hex, case) = (v.flag("hex"), v.flag("case"));
                let asked = Asked { text: v.text("text"), hex, case };
                asked.matcher(encoding).ok_or_else(|| t!("invalid-value"))?;
                this.update(cx, |l, cx| {
                    (l.asked, l.found) = (Some(asked), None);
                    l.find_next(window, cx);
                });
                Ok(())
            });
    }

    fn find_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The encoding may be another one by now.
        let matcher = |a: &Asked| a.matcher(self.encoding()?);
        let Some(matcher) = self.asked.as_ref().and_then(matcher) else {
            return self.find_dialog(window, cx);
        };
        let (Some(vfs), Some(e)) = (self.vfs.clone(), self.entry.clone()) else { return };
        let Content::File(v, _, copy, seen) = &self.content else { return };
        let (copy, seen) = (copy.clone(), seen.clone());
        // Text in two-byte encodings is found at even places only.
        let step = if self.asked.as_ref().is_some_and(|a| a.hex) { 1 } else { v.encoding.unit() };
        let from = self.found.as_ref().map_or(v.offset, |f| f.start + step as u64);
        self.request += 1;
        let request = self.request;
        // With a handle of its own, as the lines are being drawn meanwhile.
        self.work = Work::default();
        let ctx = self.work.ctx();
        let work = blocking(move || {
            let mut v = Viewer::new(source(&vfs, &e, &copy)?)?;
            // Places in another file would mean nothing in the one on the screen.
            // A log may grow, but another file is another one, even of the same
            // size and time.
            if copy.is_none() {
                let now = vfs.metadata(&e.path)?;
                let same = match (now.id, seen.id) {
                    (Some(a), Some(b)) => a == b,
                    _ => now.is_same_file(&seen),
                };
                if !same {
                    return Ok(Err(()));
                }
            }
            let r = matcher.find_range(v.read_from(from)?, &|| ctx.check())?;
            Ok(Ok(r.map(|r| r.start + from..r.end + from)))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |l, window, cx| {
                if l.request != request {
                    return;
                }
                match r {
                    Ok(Err(())) => {
                        (l.found, l.selection) = (None, None);
                        l.reload(true, None, window, cx);
                        info(t!("error-replaced"), window, cx);
                    }
                    Ok(Ok(Some(at))) => {
                        l.found = Some(at.clone());
                        let mut column = 0;
                        l.viewer(cx, |v, page| {
                            column = v.show_range(at, page / 3)?;
                            Ok(())
                        });
                        // To the side only when it cannot be seen otherwise.
                        let width = f32::from(l.area.get().size.width);
                        let end = (column + 2) as f32 * l.column;
                        l.shift = if l.wrap || end < width { 0. } else { end - width * 0.7 };
                    }
                    Ok(Ok(None)) => info(t!("not-found"), window, cx),
                    Err(e) => notify_error(e, window, cx),
                }
            });
        })
        .detach();
    }

    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((a, b)) = self.selection.clone() else { return };
        let (start, end) = (a.start.min(b.start), a.end.max(b.end));
        if end - start > MAX_CLIPBOARD {
            return notify_error(t!("selection-too-large"), window, cx);
        }
        let Content::File(v, ..) = &mut self.content else { return };
        match v.read_at(start, (end - start) as usize) {
            Ok(d) => {
                let s = match v.mode {
                    ViewMode::Text => v.encoding.decode(&d),
                    ViewMode::Hex => d
                        .chunks(HEX_WIDTH as usize)
                        .enumerate()
                        .map(|(i, c)| {
                            uc_core::viewer::hex_line(start + i as u64 * HEX_WIDTH, c) + "\n"
                        })
                        .collect(),
                };
                cx.write_to_clipboard(ClipboardItem::new_string(s));
            }
            Err(e) => notify_error(e, window, cx),
        }
    }

    /// Bytes of the line at this height.
    fn line_at(&self, y: Pixels) -> Option<Range<u64>> {
        // A wrapped line takes several rows.
        let drawn = self.drawn.borrow();
        let i = drawn.iter().take_while(|b| b.bottom() <= y).count();
        let i = i.min(self.lines.len().checked_sub(1)?);
        let Content::File(v, ..) = &self.content else { return None };
        Some(self.lines[i].offset..self.lines.get(i + 1).map_or(v.size, |n| n.offset))
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let ctrl = k.modifiers.secondary(cx);
        if !ctrl && self.image_key(&k.key, window, cx) {
            return cx.stop_propagation();
        }
        match k.key.as_str() {
            "escape" | "q" => window.remove_window(),
            "down" => self.viewer(cx, |v, _| v.scroll(1)),
            "up" => self.viewer(cx, |v, _| v.scroll(-1)),
            "pagedown" | "space" => self.viewer(cx, |v, p| v.scroll(p as i64 - 1)),
            "pageup" => self.viewer(cx, |v, p| v.scroll(1 - p as i64)),
            "home" => self.viewer(cx, |v, _| {
                v.offset = 0;
                Ok(())
            }),
            "end" => self.viewer(cx, |v, p| v.seek_end(p)),
            "right" => self.shift += 80.,
            "left" => self.shift = (self.shift - 80.).max(0.),
            "f" if ctrl => self.find_dialog(window, cx),
            "c" if ctrl => self.copy(window, cx),
            "a" if ctrl => self.select_all(cx),
            "g" if ctrl => self.go_to(window, cx),
            "f4" => self.edit(cx),
            "f7" => self.find_dialog(window, cx),
            "f3" | "f5" => self.find_next(window, cx),
            "1" => self.set_mode(ViewMode::Text, window, cx),
            "3" => self.set_mode(ViewMode::Hex, window, cx),
            "5" => self.reload(true, None, window, cx),
            "w" => self.wrap = !self.wrap,
            "e" => self.next_encoding(cx),
            "n" => self.step(1, window, cx),
            "p" => self.step(-1, window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn line(&self, l: &ViewLine, text: Option<TextEncoding>, paint: &Paint, c: &Colors) -> Div {
        let hex = text.is_none();
        // Several spans may start where another one ends, never overlapping.
        let clip = |r: &Range<usize>| {
            let r = l.text_range(text?, r.clone());
            let end = r.end.min(l.text.len());
            (r.start < end && l.text.is_char_boundary(r.start) && l.text.is_char_boundary(end))
                .then_some(r.start..end)
        };
        // It may be only a part of a line, which was wrapped.
        let whole = paint.range(..=l.offset).next_back().filter(|_| !hex);
        let mut runs: Vec<(Range<usize>, HighlightStyle)> = whole
            .into_iter()
            .flat_map(|(at, runs)| runs.iter().map(move |r| ((l.offset - at) as usize, r)))
            .filter_map(|(skip, (r, color))| {
                let r = r.start.saturating_sub(skip)..r.end.saturating_sub(skip);
                Some((clip(&r)?, HighlightStyle { color: Some(*color), ..Default::default() }))
            })
            .collect();
        let selected = self
            .selection
            .as_ref()
            .is_some_and(|(a, b)| l.offset >= a.start.min(b.start) && l.offset < a.end.max(b.end));
        let len = l.bytes.len().max(1) as u64;
        let hit = self.found.as_ref().filter(|f| f.start < l.offset + len && f.end > l.offset);
        if let Some(f) = hit.filter(|_| !hex) {
            let r = f.start.saturating_sub(l.offset) as usize..(f.end - l.offset) as usize;
            if let Some(r) = clip(&r) {
                let style = HighlightStyle {
                    background_color: Some(c.mark),
                    color: Some(c.text),
                    ..Default::default()
                };
                let mut cut = Vec::new();
                for (x, s) in runs {
                    cut.extend((x.start < r.start).then(|| (x.start..x.end.min(r.start), s)));
                    cut.extend((x.end > r.end).then(|| (x.start.max(r.end)..x.end, s)));
                }
                cut.push((r, style));
                cut.sort_by_key(|(r, _)| r.start);
                runs = cut;
            }
        }
        div()
            .when(!self.wrap || hex, |d| d.h(LINE).whitespace_nowrap())
            .min_h(LINE)
            .when(selected, |d| d.bg(c.cursor))
            .when(hit.is_some() && hex, |d| d.bg(c.mark))
            .child(StyledText::new(SharedString::from(l.text.clone())).with_highlights(runs))
    }
}

impl Render for Lister {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let (area, me) = (self.area.clone(), cx.entity_id());
        // The first frame does not know its size yet.
        let height = match self.area.get().size.height {
            h if h > px(0.) => h,
            _ => window.viewport_size().height,
        };
        let count = (height / LINE) as usize + 2;
        let mut status = self.entry.as_ref().map(|e| e.display_name()).unwrap_or_default();
        let scale = self.scale();
        let mut thumb = None;
        let mono = cx.theme().mono_font_family.clone();
        let text = window.text_system();
        let advance = text.em_advance(text.resolve_font(&font(mono)), TEXT);
        self.column = advance.map_or(self.column, f32::from).max(1.);
        let width = match self.area.get().size.width {
            w if w > px(0.) => w,
            _ => window.viewport_size().width,
        };
        // Beside the edge, and with a place for the blank after the last word.
        let columns = (f32::from(width - px(4.)) / self.column) as usize;
        let columns = self.wrap.then_some(columns.saturating_sub(1).max(8));
        let body = match &mut self.content {
            Content::Nothing => div(),
            Content::Loading => div().p_4().text_color(c.dim).child(t!("loading")),
            Content::Message(m) => div().p_4().text_color(c.error).child(m.clone()),
            Content::Image(i) => {
                status += &format!("   {} B", format::grouped(i.bytes));
                if let Some([w, h]) = i.size {
                    status += &format!("   {w} × {h}   {:.0} %", scale * 100.);
                }
                let Some(source) = i.source() else { unreachable!() };
                let picture = img(source);
                match i.size {
                    Some([w, h]) => {
                        let [w, h] = [w, h].map(|n| px(n as f32 * scale));
                        let all = self.area.get().size;
                        // In the middle while it is smaller than the window.
                        let edge = |all: Pixels, one: Pixels| ((all - one) / 2.).max(px(0.));
                        let picture = picture.size_full().object_fit(ObjectFit::Fill);
                        let picture = div()
                            .flex_none()
                            .w(w)
                            .h(h)
                            .ml(edge(all.width, w))
                            .mt(edge(all.height, h))
                            .child(picture);
                        let view = div().id("picture").size_full().overflow_scroll();
                        div().size_full().child(view.track_scroll(&self.pan).child(picture))
                    }
                    _ => div()
                        .size_full()
                        .child(picture.size_full().object_fit(ObjectFit::ScaleDown)),
                }
            }
            Content::File(v, ..) => match v.wrap(columns).and_then(|()| v.lines(count)) {
                Ok(l) => {
                    self.lines = l;
                    let end = self.lines.last().map_or(v.size, |l| l.offset);
                    let at = v.offset as f64 / v.size.max(1) as f64;
                    let part = (end.saturating_sub(v.offset)) as f64 / v.size.max(1) as f64;
                    let whole = v.offset == 0 && self.lines.len() < count - 1;
                    thumb = (!whole).then_some((at as f32, (part as f32).max(0.03)));
                    let hex = v.mode == ViewMode::Hex;
                    let kind = if hex { "Hex" } else { v.encoding.name() };
                    status +=
                        &format!("   {} B   {kind}   {:.0} %", format::grouped(v.size), at * 100.);
                    let text = (!hex).then_some(v.encoding);
                    let Content::File(_, paint, ..) = &self.content else { unreachable!() };
                    let lines: Vec<_> =
                        self.lines.iter().map(|l| self.line(l, text, paint, &c)).collect();
                    let drawn = self.drawn.clone();
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(TEXT)
                        .line_height(LINE)
                        .pl_1()
                        .ml(px(if self.wrap { 0. } else { -self.shift }))
                        .on_children_prepainted(move |b, _, _| *drawn.borrow_mut() = b)
                        .children(lines)
                }
                Err(e) => div().p_4().text_color(c.error).child(e.to_string()),
            },
        };
        let track = self.area.clone();
        let button =
            |id: &'static str, label: String| Button::new(id).ghost().xsmall().label(label);
        v_flex()
            .id("lister")
            .size_full()
            .bg(c.panel)
            .text_color(c.text)
            .when(!self.embedded, |d| {
                d.track_focus(&self.focus)
                    .on_key_down(cx.listener(|l, e, w, cx| l.key(e, w, cx)))
                    .child(self.menus(cx))
            })
            .child(
                h_flex()
                    .h(px(28.))
                    .px_1()
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.border)
                    .child(
                        button("text", format!("1 {}", t!("view-text")))
                            .on_click(cx.listener(|l, _, w, cx| l.set_mode(ViewMode::Text, w, cx))),
                    )
                    .child(
                        button("hex", "3 Hex".into())
                            .on_click(cx.listener(|l, _, w, cx| l.set_mode(ViewMode::Hex, w, cx))),
                    )
                    .child(
                        button("image", format!("5 {}", t!("view-image")))
                            .on_click(cx.listener(|l, _, w, cx| l.reload(true, None, w, cx))),
                    )
                    .child(self.encodings(cx))
                    .child(
                        button("wrap", format!("W {}", t!("view-wrap")))
                            .selected(self.wrap)
                            .on_click(cx.listener(|l, _, _, cx| {
                                l.wrap = !l.wrap;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("find", format!("F7 {}", t!("find")))
                            .on_click(cx.listener(|l, _, w, cx| l.find_dialog(w, cx))),
                    )
                    .child(
                        button("next", format!("F3 {}", t!("find-next")))
                            .on_click(cx.listener(|l, _, w, cx| l.find_next(w, cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(
                        div()
                            .id("content")
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(
                                canvas(
                                    move |b, w, _| {
                                        if area.replace(b).size != b.size {
                                            // This frame is being drawn already.
                                            w.on_next_frame(move |_, cx| cx.notify(me));
                                        }
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full(),
                            )
                            .child(body)
                            .on_scroll(cx.listener(|l, e: &ScrollEvent, w, cx| {
                                if matches!(l.content, Content::Image(_)) {
                                    // Without a key the picture moves by itself.
                                    if w.modifiers().secondary(cx) {
                                        let up = e.delta.pixel_delta(LINE).y > px(0.);
                                        l.image_key(if up { "+" } else { "-" }, w, cx);
                                    }
                                    return;
                                }
                                let d = e.delta.pixel_delta(LINE);
                                if !l.wrap && d.x != px(0.) {
                                    l.shift = (l.shift - f32::from(d.x)).max(0.);
                                    cx.notify();
                                }
                                // Touchpads send small parts of a line.
                                l.wheel += d.y / LINE;
                                let n = l.wheel.trunc();
                                if n != 0. {
                                    l.wheel -= n;
                                    l.viewer(cx, |v, _| v.scroll(-n as i64));
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|l, e: &MouseDownEvent, _, cx| {
                                    if matches!(l.content, Content::Image(_)) {
                                        l.held = Some(e.position);
                                        if e.click_count == 2 {
                                            let fits = l.zoom.is_none();
                                            l.set_zoom(fits.then_some(1.), cx);
                                        }
                                        return;
                                    }
                                    l.selection = l
                                        .line_at(e.position.y)
                                        .filter(|_| e.click_count > 1)
                                        .map(|r| (r.clone(), r));
                                    cx.notify();
                                }),
                            )
                            .on_mouse_move(cx.listener(|l, e: &MouseMoveEvent, _, cx| {
                                if e.pressed_button != Some(MouseButton::Left) {
                                    l.held = None;
                                    return;
                                }
                                if let Some(from) = l.held.replace(e.position) {
                                    if matches!(l.content, Content::Image(_)) {
                                        l.move_picture(e.position - from, cx);
                                    }
                                    return;
                                }
                                l.held = None;
                                if let Some(r) = l.line_at(e.position.y) {
                                    let from =
                                        l.selection.take().map_or_else(|| r.clone(), |s| s.0);
                                    l.selection = Some((from, r));
                                    cx.notify();
                                }
                            })),
                    )
                    .children(thumb.map(|(at, part)| {
                        let seek = move |l: &mut Self, y: Pixels, cx: &mut Context<Self>| {
                            let a = track.get();
                            let f = (y - a.origin.y) / a.size.height;
                            l.viewer(cx, |v, _| v.seek_fraction(f as f64));
                        };
                        let drag = seek.clone();
                        div()
                            .id("scroll")
                            .relative()
                            .w(px(12.))
                            .h_full()
                            .bg(c.stripe)
                            .child(
                                div()
                                    .absolute()
                                    .left(px(2.))
                                    .w(px(8.))
                                    .rounded_full()
                                    .bg(c.dim.opacity(0.6))
                                    .top(relative(at.min(1. - part)))
                                    .h(relative(part)),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |l, e: &MouseDownEvent, _, cx| {
                                    seek(l, e.position.y, cx)
                                }),
                            )
                            .on_mouse_move(cx.listener(move |l, e: &MouseMoveEvent, _, cx| {
                                if e.pressed_button == Some(MouseButton::Left) {
                                    drag(l, e.position.y, cx);
                                }
                            }))
                    })),
            )
            .child(
                div()
                    .id("status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .test_support()
                    .h(px(22.))
                    .px_2()
                    .truncate()
                    .bg(c.bar)
                    .border_t_1()
                    .border_color(c.border)
                    .child(status),
            )
    }
}

/// Lines on the screen, what was found, and how far to the side it is.
#[cfg(test)]
pub fn seen(window: AnyWindowHandle, cx: &App) -> (Vec<String>, Option<Range<u64>>, f32) {
    let root = window.downcast::<gpui_kit::base::Root>().unwrap().read(cx).unwrap();
    let l = root.view().clone().downcast::<Lister>().unwrap().read(cx);
    (l.lines.iter().map(|l| l.text.clone()).collect(), l.found.clone(), l.shift)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn places() {
        assert!(matches!(parse_place(" 50 %"), Some(Place::Part(p)) if p == 0.5));
        assert!(matches!(parse_place("1 000"), Some(Place::Byte(1000))));
        assert!(matches!(parse_place("0x10"), Some(Place::Byte(16))));
        assert!(parse_place("101%").is_none() && parse_place("x").is_none());
    }

    #[test]
    fn highlights_by_line_offset() {
        let src = "fn main() {\n    let x = 1;\n}\n";
        let p = highlight("a.rs", src.as_bytes(), false);
        assert_eq!(p.len(), 3);
        let second = &p[&12];
        assert!(second.len() > 2, "{second:?}");
        assert_eq!(second.last().unwrap().0.end, "    let x = 1;\n".len());
        assert!(highlight("a.unknown", b"plain", false).is_empty());
        assert!(!highlight("Makefile", b"all:\n\techo hi\n", true).is_empty());
    }
}
