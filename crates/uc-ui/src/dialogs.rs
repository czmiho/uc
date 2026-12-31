//! Dialogs of the file operations. Each collects the options and hands the
//! work to a background job.

use crate::{
    commander::{Commander, KEPT_MASKS, expand_home, parse_path},
    form::{self, Form},
    jobs::Show,
    pane::Taken,
    prelude::*,
    totals::TotalsView,
};
use std::{collections::HashSet, ffi::OsString, path::PathBuf, sync::Arc};
use uc_archive::{
    ArchiveKind, ArchiveVfs, Changes, Codec, OemCodepage, Originals, PackOptions,
    pack as pack_files,
};
use uc_core::{
    FileEntry, FileKind, Vfs, VfsError, VfsErrorKind, VfsPath, VfsRef, VfsResult,
    config::{Confirm, OnConflict},
    mask::Mask,
    text::{TextEncoding, fold},
    vfs::split_extension,
};
use uc_io::{LocalVfs, hash::Algorithm};
use uc_ops::{
    ConflictPolicy, Start, Transfer, TransferOptions,
    checksum::{self as sums, Verdict},
    delete::guarded,
    split,
};

pub fn dir_text(p: &VfsPath) -> String {
    let s = p.to_string();
    let sep = if p.as_local().is_some() { std::path::MAIN_SEPARATOR } else { '/' };
    if s.ends_with(sep) { s } else { format!("{s}{sep}") }
}

/// What was typed over a prefilled path. Names that text cannot express stay
/// exact as long as they are not touched.
fn typed_path(text: &str, vfs: &dyn Vfs, dir: &VfsPath) -> VfsPath {
    match text.strip_prefix(&dir_text(dir)) {
        Some("") => dir.clone(),
        Some(n) if !n.contains(['/', '\\']) && !matches!(n, "." | "..") => dir.join(n),
        _ => parse_path(text, vfs, dir),
    }
}

/// The directory and the mask in a target such as `/backup/*.bak`.
fn wild(target: &VfsPath) -> Option<(VfsPath, String)> {
    let name = target.file_name()?.to_string_lossy().into_owned();
    Some((target.parent()?, name)).filter(|(_, n)| uc_core::mask::is_wild(n))
}

/// `photos` for `photos.zip`, always a single name.
fn own_dir_name(e: &FileEntry) -> String {
    let name = e.name.to_string_lossy();
    match uc_core::vfs::split_extension(&name).0.as_str() {
        "" | "." | ".." => format!("{name}_"),
        n => n.into(),
    }
}

/// "name" or "12 files", with some names for deleting.
pub fn what(items: &[FileEntry]) -> String {
    match items {
        [one] => one.display_name(),
        many => t!("files", count = many.len() as i64),
    }
}

fn names(items: &[FileEntry]) -> String {
    let mut s = items.iter().take(8).map(|e| e.display_name()).collect::<Vec<_>>().join("\n");
    if items.len() > 8 {
        s += &format!("\n{}", t!("and-more", count = items.len() as i64 - 8));
    }
    s
}

/// Queued operations report to the transfer manager.
fn show(s: Start) -> Show {
    if s == Start::Now { Show::Dialog } else { Show::Quiet }
}

pub fn ensure_dir(vfs: &VfsRef, p: &VfsPath) -> VfsResult<()> {
    if vfs.metadata(p).is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    if let Some(up) = p.parent() {
        ensure_dir(vfs, &up)?;
    }
    vfs.mkdir(p)
}

/// Make the target directory. When not even `shown`, the one in the panel, is
/// there, a disk may be missing, and the files would end up on another one.
fn target_dir(ctx: &uc_ops::JobCtx, vfs: &VfsRef, shown: &VfsPath, p: &VfsPath) -> VfsResult<()> {
    let is_dir = |p: &VfsPath| vfs.metadata(p).is_ok_and(|m| m.is_dir());
    if is_dir(p) {
        return Ok(());
    }
    let expected = match p.starts_with(shown) {
        true => is_dir(shown),
        false => p.parent().is_none_or(|up| is_dir(&up)),
    };
    if !expected {
        let error = VfsError::new(VfsErrorKind::NotFound, t!("error-no-target")).at(p);
        if ctx.ask(uc_ops::Question::Error { error }) != uc_ops::Answer::Retry {
            return Err(VfsError::cancelled());
        }
    }
    ensure_dir(vfs, p)
}

/// The directory named after an archive. A link of this name would lead the
/// files out of the directory that the user has chosen.
fn ensure_own_dir(vfs: &VfsRef, dir: &VfsPath, e: &FileEntry) -> VfsResult<VfsPath> {
    let p = dir.join(own_dir_name(e));
    if vfs.symlink_metadata(&p).is_ok_and(|m| m.kind.is_symlink()) {
        let m = "a symbolic link stands in place of a directory";
        return Err(VfsError::new(VfsErrorKind::NotADirectory, m).at(&p));
    }
    ensure_dir(vfs, &p)?;
    Ok(p)
}

pub fn select_mask(a: &mut Commander, on: bool, window: &mut Window, cx: &mut Context<Commander>) {
    let this = cx.entity();
    // Kept masks come first, then those used last.
    let mut masks = a.earlier(KEPT_MASKS);
    masks.extend(a.earlier("select-mask").into_iter().filter(|m| m != "*"));
    let mut seen = std::collections::HashSet::new();
    masks.retain(|m| seen.insert(m.clone()));
    Form::new(if on { t!("cmd-select-mask") } else { t!("cmd-unselect-mask") })
        .field(form::combo("mask", t!("mask-help"), "*", masks))
        .field(form::check("dirs", t!("mask-dirs"), false))
        .button("ok", t!("ok"))
        .button("keep", t!("mask-keep"))
        .open(window, cx, move |id, v, window, cx| {
            let mask = v.text("mask").trim().to_string();
            if id == "keep" {
                let kept = this.update(cx, |a, _| a.toggle_value(KEPT_MASKS, &mask));
                info(if kept { t!("mask-kept") } else { t!("mask-removed") }, window, cx);
                return Err(String::new());
            }
            this.update(cx, |a, cx| {
                a.keep_value("select-mask", &mask);
                a.here_mut().select_mask(&Mask::parse(&v.text("mask")), on, v.flag("dirs"));
                cx.notify();
            });
            Ok(())
        });
}

pub fn make_dir(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let this = cx.entity();
    let side = a.active;
    let name = a.here().current().map(|e| e.split_name().0).unwrap_or_default();
    let (vfs, dir) = a.place(side);
    let archive = a.archive(&vfs);
    if archive.as_ref().is_some_and(|ar| !ar.can_change()) {
        return form::message(t!("cmd-make-dir"), t!("archive-read-only"), window, cx);
    }
    Form::new(t!("cmd-make-dir"))
        .field(form::text("name", t!("make-dir-help"), name))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let spec = v.text("name");
            if spec.trim().is_empty() {
                return Err(t!("invalid-value"));
            }
            if let Some(ar) = &archive {
                let chains = uc_ops::dir_chains(&spec).map_err(|e| e.to_string())?;
                let dir = ar.stored_dir(&dir);
                let path = |c: &Vec<&str>| c.iter().fold(dir.clone(), |p, n| p.join(n));
                let change = ZipChange {
                    make: chains.iter().map(path).collect(),
                    focus: Some((side, chains[0][0].into())),
                    ..Default::default()
                };
                let title = t!("cmd-make-dir");
                this.update(cx, |a, cx| {
                    alter_zip(a, title, ar.clone(), change, Start::Now, window, cx)
                });
                return Ok(());
            }
            let (vfs, dir) = (vfs.clone(), dir.clone());
            let work = blocking(move || uc_ops::make_dirs(&*vfs, &dir, &spec));
            this.update(cx, |_, cx| {
                cx.spawn_in(window, async move |this, cx| {
                    let r = work.await;
                    let _ = this.update_here(cx, |a, window, cx| {
                        match r {
                            Ok(first) => a.refresh_to(side, Some(first.into()), window, cx),
                            Err(e) => {
                                notify_error(e, window, cx);
                                a.refresh(side, window, cx);
                            }
                        }
                        a.refresh(1 - side, window, cx);
                    });
                })
                .detach();
            });
            Ok(())
        });
}

/// Shift+F4: an empty file, open in the editor at once.
pub fn new_file(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let this = cx.entity();
    let side = a.active;
    let (vfs, dir) = a.place(side);
    let archive = a.archive(&vfs);
    if archive.as_ref().is_some_and(|ar| !ar.can_change()) {
        return form::message(t!("cmd-new-file"), t!("archive-read-only"), window, cx);
    }
    let name = a.here().current().filter(|e| !e.meta.kind.is_dir_like());
    let name = name.map(|e| e.display_name()).unwrap_or_default();
    Form::new(t!("cmd-new-file"))
        .field(form::text("name", t!("new-file-name"), name))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let name = v.text("name").trim().to_string();
            if name.is_empty() {
                return Err(t!("invalid-value"));
            }
            let (vfs, path) = (vfs.clone(), parse_path(&name, &*vfs, &dir));
            let Some(name) = path.file_name() else {
                return Err(t!("invalid-value"));
            };
            if let Some(ar) = &archive {
                let made = || {
                    let p = temp_slot()?.join(&name);
                    std::fs::File::create(&p)?;
                    let p = VfsPath::local(p);
                    let m = uc_core::Vfs::symlink_metadata(&LocalVfs, &p)?;
                    Ok::<_, uc_core::VfsError>(FileEntry::new(p, m))
                };
                let e = made().map_err(|e| e.to_string())?;
                let into = path.parent().unwrap_or_else(|| dir.clone());
                // One that is there already stays.
                let ar = ar.clone();
                let title = t!("cmd-new-file");
                this.update(cx, |a, cx| {
                    // As in Total Commander, it is opened then.
                    if let Ok(m) = vfs.metadata(&path) {
                        if m.is_dir() {
                            return form::message(title, t!("error-exists"), window, cx);
                        }
                        return a.edit_file(vfs, FileEntry::new(path, m), window, cx);
                    }
                    let change = ZipChange {
                        add: Some((Arc::new(LocalVfs), vec![e], into)),
                        focus: Some((side, name)),
                        edit: Some(path),
                        ..Default::default()
                    };
                    alter_zip(a, title, ar, change, Start::Now, window, cx)
                });
                return Ok(());
            }
            let v = vfs.clone();
            let work = blocking(move || {
                match v.create(&path, Default::default()) {
                    Ok(f) => f.finish()?,
                    // As in Total Commander, it is opened then.
                    Err(e) if e.kind == VfsErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                let m = v.metadata(&path)?;
                Ok(FileEntry::new(path, m))
            });
            this.update(cx, |_, cx| {
                cx.spawn_in(window, async move |this, cx| {
                    let r = work.await;
                    let _ = this.update_here(cx, |a, window, cx| match r {
                        Ok(e) => {
                            a.refresh_to(side, Some(name), window, cx);
                            a.refresh(1 - side, window, cx);
                            if !e.meta.is_dir() {
                                a.edit_file(vfs, e, window, cx);
                            }
                        }
                        Err(e) => notify_error(e, window, cx),
                    });
                })
                .detach();
            });
            Ok(())
        });
}

/// A symbolic link; in Windows a shortcut.
pub fn create_link(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let Some(e) = a.here().current().cloned() else { return };
    let (src, dst) = (a.place(a.active).0, a.place(1 - a.active));
    link_to(a, src, vec![e], dst, window, cx);
}

fn link_text(p: &VfsPath) -> OsString {
    match p {
        VfsPath::Local(p) => p.into(),
        VfsPath::Posix(p) => p.into(),
    }
}

/// Links in `dir`. For a single file, its name can be changed.
pub fn link_to(
    _: &mut Commander,
    src: VfsRef,
    items: Vec<FileEntry>,
    (dst, dir): (VfsRef, VfsPath),
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    // A path means nothing on another computer.
    if src.id() != dst.id() || items.is_empty() {
        return form::message(t!("cmd-create-link"), t!("error-unsupported"), window, cx);
    }
    let this = cx.entity();
    let local = dst.local_path(&dir).is_some();
    let ending = if cfg!(windows) && local { ".lnk" } else { "" };
    let text = match &items[..] {
        // Not the label, which may be a path.
        [one] => format!("{}{}{ending}", dir_text(&dir), one.name.to_string_lossy()),
        _ => dir_text(&dir),
    };
    Form::new(t!("cmd-create-link"))
        .width(600.)
        .field(form::text("to", t!("link-to", what = what(&items)), text))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let text = v.text("to");
            if text.trim().is_empty() {
                return Err(t!("invalid-value"));
            }
            let (dst, items) = (dst.clone(), items.clone());
            let to = typed_path(&text, &*dst, &dir);
            let title = t!("job-link", what = what(&items));
            let work = move |ctx: &uc_ops::JobCtx| {
                let into = items.len() > 1 || dst.metadata(&to).is_ok_and(|m| m.is_dir());
                for e in &items {
                    ctx.check()?;
                    let link = match into {
                        true => to.join(format!("{}{ending}", e.name.to_string_lossy())),
                        false => to.clone(),
                    };
                    #[cfg(windows)]
                    if let (Some(from), Some(link)) =
                        (dst.local_path(&e.path), dst.local_path(&link))
                    {
                        uc_io::shell::shortcut(&from, &link)?;
                        continue;
                    }
                    dst.symlink(&link_text(&e.path), &link)?;
                }
                Ok(())
            };
            this.update(cx, |a, cx| {
                a.start_job(
                    title,
                    String::new(),
                    Start::Now,
                    Show::Dialog,
                    window,
                    cx,
                    work,
                    |a, _, w, cx| a.refresh_all(w, cx),
                );
            });
            Ok(())
        });
}

/// Shift+F5: under another name next to the original.
pub fn copy_here(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let side = a.active;
    let (items, (src, base)) = (a.here().targets(), a.place(side));
    let text = match &items[..] {
        [one] => one.display_name(),
        _ => "*.*".into(),
    };
    let to = (src.clone(), base.clone());
    transfer_items(a, src, base, items, false, to, Some(text), false, Some(side), window, cx);
}

pub fn delete(
    a: &mut Commander,
    permanent: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    let (src, items) = (a.place(a.active).0, a.here().targets());
    delete_from(a, a.active, src, items, permanent, window, cx);
}

pub fn delete_from(
    a: &mut Commander,
    side: usize,
    vfs: VfsRef,
    items: Vec<FileEntry>,
    permanent: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    if items.is_empty() {
        return;
    }
    let archive = a.archive(&vfs);
    let no_trash = !permanent && !uc_ops::delete::has_trash(&*vfs, &items);
    // Nobody expects the file to be lost for good without a question.
    let sudden = no_trash && vfs.capabilities().trash;
    let permanent = permanent || no_trash;
    let this = cx.entity();
    let go = {
        let (items, vfs) = (items.clone(), vfs.clone());
        move |a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>| {
            let title = t!("job-delete", what = what(&items));
            let (items, vfs) = (items.clone(), vfs.clone());
            if let Some(ar) = archive.clone() {
                let paths: Vec<_> = items.iter().map(|e| e.path.clone()).collect();
                let change = ZipChange { remove: paths, side: Some(side), ..Default::default() };
                return alter_zip(a, title, ar, change, Start::Now, window, cx);
            }
            let queue = uc_ops::queue_name(&[&vfs]);
            a.panel_mut(side).clear_selection();
            a.start_job(
                title,
                queue,
                Start::Now,
                Show::Dialog,
                window,
                cx,
                move |ctx| uc_ops::delete::delete(ctx, &*vfs, items, permanent),
                |a, _, w, cx| a.refresh_all(w, cx),
            );
        }
    };
    let ask = match a.config.confirm_delete {
        Confirm::Always => true,
        Confirm::Directories => items.iter().any(|e| e.meta.is_dir()),
        Confirm::Never => false,
    };
    if !ask && !sudden {
        return go(a, window, cx);
    }
    let head = if permanent {
        t!("delete-forever", what = what(&items))
    } else {
        t!("delete-to-trash", what = what(&items))
    };
    let form = Form::new(t!("cmd-delete")).field(form::note(head)).field(form::note(names(&items)));
    // How much is in the directories is easily forgotten.
    let form = if permanent && items.iter().any(|e| e.meta.is_dir()) {
        form.field(form::view(TotalsView::new(vfs.clone(), items.clone(), false, cx)))
    } else {
        form
    };
    let form = if sudden { form.field(form::note(t!("no-trash-here"))) } else { form };
    let form =
        if permanent { form.danger("ok", t!("delete")) } else { form.button("ok", t!("delete")) };
    form.open(window, cx, move |_, _, window, cx| {
        this.update(cx, |a, cx| go(a, window, cx));
        Ok(())
    });
}

/// Changes of a ZIP that is shown in a panel.
#[derive(Default)]
pub struct ZipChange {
    pub remove: Vec<VfsPath>,
    pub add: Option<(VfsRef, Vec<FileEntry>, VfsPath)>,
    pub move_files: bool,
    /// Next to the originals, under other names.
    pub beside: bool,
    pub conflict: ConflictPolicy,
    pub follow_links: bool,
    pub verify: bool,
    pub rename_mask: Option<String>,
    pub keep: Option<VfsPath>,
    pub rename: Option<(VfsPath, String)>,
    pub make: Vec<VfsPath>,
    /// Whose selection is done with.
    pub side: Option<usize>,
    /// Where the cursor goes afterwards.
    pub focus: Option<(usize, OsString)>,
    /// A file that the editor opens then.
    pub edit: Option<VfsPath>,
}

pub fn alter_zip(
    a: &mut Commander,
    title: String,
    archive: Arc<ArchiveVfs>,
    change: ZipChange,
    start: Start,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    use uc_core::Vfs as _;
    if !archive.can_change() {
        return form::message(title, t!("archive-read-only"), window, cx);
    }
    let options = PackOptions {
        password: archive.password(),
        move_files: change.move_files,
        rename_mask: change.rename_mask,
        keep_structure_from: change.keep,
        beside: change.beside,
        conflict: change.conflict,
        ignore_hour: a.config.io.ignore_hour,
        follow_links: change.follow_links,
        verify: change.verify,
        temp_dir: temp_dir(),
        ..Default::default()
    };
    let oem = archive.oem();
    let id = archive.id();
    // Data travels where the files come from, or where the archive is.
    let mut places = vec![&archive.file().0];
    places.extend(change.add.iter().map(|a| &a.0));
    places.reverse();
    let queue = uc_ops::queue_name(&places);
    if let Some(side) = change.side {
        a.panel_mut(side).clear_selection();
    }
    let (add, remove, rename, make) = (change.add, change.remove, change.rename, change.make);
    let (focus, edit) = (change.focus, change.edit);
    a.start_job(
        title,
        queue,
        start,
        show(start),
        window,
        cx,
        move |ctx| {
            let (vfs, path) = archive.file();
            // The panel may show a linked directory.
            let add = add.as_ref().map(|(v, items, dir)| (v, items, archive.stored_dir(dir)));
            let changes = Changes {
                remove: (!remove.is_empty()).then_some((&*archive, &remove[..])),
                add: add.as_ref().map(|(v, items, dir)| (*v, (*items).clone(), dir)),
                rename: rename.as_ref().map(|(p, name)| (&*archive, p, &name[..])),
                make: &make,
                ..Default::default()
            };
            uc_archive::change(ctx, vfs, path, changes, oem, &options).map(drop)
        },
        move |a, ok, w, cx| {
            let edit = edit.filter(|_| ok);
            a.reopen_and(id, focus.filter(|_| ok), w, cx, |a, vfs, w, cx| {
                if let Some((p, m)) = edit.and_then(|p| Some((p.clone(), vfs.metadata(&p).ok()?))) {
                    a.edit_file(vfs, FileEntry::new(p, m), w, cx);
                }
            });
            a.refresh_all(w, cx);
        },
    );
}

const POLICIES: [ConflictPolicy; 7] = [
    ConflictPolicy::Ask,
    ConflictPolicy::Overwrite,
    ConflictPolicy::OverwriteOlder,
    ConflictPolicy::OverwriteSmaller,
    ConflictPolicy::OverwriteLarger,
    ConflictPolicy::Skip,
    ConflictPolicy::AutoRename,
];

/// `None` when the mask leaves nothing out.
fn only(mask: &str) -> Option<Mask> {
    Some(Mask::parse(mask)).filter(|m| !m.is_everything())
}

/// The one that the user has chosen in the settings.
fn first_policy(a: &Commander) -> usize {
    let wanted = match a.config.on_conflict {
        OnConflict::Ask => ConflictPolicy::Ask,
        OnConflict::Older => ConflictPolicy::OverwriteOlder,
        OnConflict::Skip => ConflictPolicy::Skip,
    };
    POLICIES.iter().position(|p| *p == wanted).unwrap_or(0)
}

fn policies() -> Vec<String> {
    vec![
        t!("policy-ask"),
        t!("overwrite"),
        t!("policy-older"),
        t!("policy-smaller"),
        t!("policy-larger"),
        t!("skip"),
        t!("policy-rename"),
    ]
}

/// F5 and F6 from `side` to the other one.
pub fn transfer(
    a: &mut Commander,
    side: usize,
    moving: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    let (items, to) = (a.panel(side).targets(), a.place(1 - side));
    transfer_to(a, side, items, to, moving, window, cx);
}

/// `items` of one panel to any directory.
fn transfer_to(
    a: &mut Commander,
    side: usize,
    items: Vec<FileEntry>,
    to: (VfsRef, VfsPath),
    moving: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    let far = a.panel(side).is_far();
    let (src, base) = a.place(side);
    transfer_items(a, src, base, items, far, to, None, moving, Some(side), window, cx);
}

pub fn transfer_taken(
    a: &mut Commander,
    side: usize,
    t: Taken,
    to: (VfsRef, VfsPath),
    moving: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    let Taken { src, base, items, far } = t;
    if !a.config.confirm_drop {
        transfer_now(a, src, items, to, moving, window, cx);
        return;
    }
    transfer_items(a, src, base, items, far, to, None, moving, Some(side), window, cx);
}

/// Linux copies them with the other attributes.
pub const ACCESS_LISTS: bool = cfg!(any(windows, target_os = "macos"));

pub fn access_label() -> String {
    if cfg!(windows) { t!("copy-security") } else { t!("copy-access") }
}

/// Files dropped from another program.
pub fn drop_files(
    _: &mut Commander,
    to: (VfsRef, VfsPath),
    paths: Vec<PathBuf>,
    moving: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    look_at(paths, window, cx, move |a, items, window, cx| {
        let Some(base) = items.first().and_then(|e| e.path.parent()) else { return };
        let from = Arc::new(LocalVfs);
        if !a.config.confirm_drop {
            transfer_now(a, from, items, to, moving, window, cx);
            return;
        }
        transfer_items(a, from, base, items, false, to, None, moving, None, window, cx);
    });
}

/// Files of this computer that another program has named.
pub fn look_at(
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Commander>,
    f: impl FnOnce(&mut Commander, Vec<FileEntry>, &mut Window, &mut Context<Commander>) + 'static,
) {
    use uc_core::Vfs as _;
    // They may come from a slow or a dead network disk.
    let work = blocking(move || {
        let (mut items, mut errors) = (Vec::new(), Vec::new());
        for p in paths.into_iter().map(VfsPath::local) {
            match LocalVfs.symlink_metadata(&p) {
                Ok(m) => items.push(FileEntry::new(p, m)),
                Err(e) => errors.push(e.to_string()),
            }
        }
        Ok((items, errors))
    });
    cx.spawn_in(window, async move |this, cx| {
        let r = work.await;
        let _ = this.update_here(cx, |a, window, cx| {
            let (items, errors) = match r {
                Ok(r) => r,
                Err(e) => return notify_error(e, window, cx),
            };
            if !errors.is_empty() {
                let more = errors.len().saturating_sub(5);
                let mut text = errors[..errors.len() - more].join("\n");
                if more > 0 {
                    text += &format!("\n{}", t!("and-more", count = more as i64));
                }
                notify_error(text, window, cx);
            }
            f(a, items, window, cx);
        });
    })
    .detach();
}

#[allow(clippy::too_many_arguments)]
fn transfer_items(
    a: &mut Commander,
    src: VfsRef,
    base: VfsPath,
    items: Vec<FileEntry>,
    far: bool,
    (dst, dst_dir): (VfsRef, VfsPath),
    // The target to begin with, unless it is that directory.
    text: Option<String>,
    moving: bool,
    // Whose selection is done with.
    side: Option<usize>,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    if items.is_empty() {
        return;
    }
    let this = cx.entity();
    let head = if moving {
        t!("move-to", what = what(&items))
    } else {
        t!("copy-to", what = what(&items))
    };
    let title = if moving { t!("cmd-move") } else { t!("cmd-copy") };
    let label = if dst.label().is_empty() { head } else { format!("{head} {}", dst.label()) };
    let text = text.unwrap_or_else(|| dir_text(&dst_dir));
    let earlier = a.earlier("copy-to");
    // The history holds only directories of this computer.
    let earlier = if dst.local_path(&dst_dir).is_some() { earlier } else { Vec::new() };
    let to = form::directory("to", label, text, earlier, dst.clone(), a.config.show_hidden);
    let mut form = Form::new(title).width(600.).field(to);
    // A single file needs no counting.
    if items.len() > 1 || items.iter().any(|e| e.meta.is_dir()) {
        let count = TotalsView::new(src.clone(), items.clone(), false, cx);
        form = form.field(form::view(count)).field(form::combo(
            "only",
            t!("only-files"),
            "*",
            a.earlier("copy-only"),
        ));
    }
    if far {
        form = form.field(form::check("keep", t!("keep-structure"), false));
    }
    // Files must not be replaced by a choice that is out of sight.
    let policy = first_policy(a);
    let conflict = form::list("conflict", t!("on-conflict"), policies(), policy);
    form = if policy == 0 { form.more().field(conflict) } else { form.field(conflict).more() };
    form = form.field(form::check("follow", t!("follow-links"), false)).field(form::check(
        "verify",
        t!("verify-copy"),
        a.config.io.verify_after_copy,
    ));
    let access =
        ACCESS_LISTS && src.local_path(&base).is_some() && dst.local_path(&dst_dir).is_some();
    if access {
        let on = a.config.io.copy_security;
        form = form.field(form::check("security", access_label(), on));
    }
    // An archive is written as a whole, and files move to one place only.
    if !moving && a.archive(&dst).is_none() {
        form = form.field(form::folders("also", t!("copy-also-to")));
    }
    form.button("ok", t!("ok")).key_button("queue", t!("queue"), "f2").open(
        window,
        cx,
        move |id, v, window, cx| {
            let text = v.text("to");
            if text.trim().is_empty() {
                return Err(t!("invalid-value"));
            }
            let mut options = TransferOptions {
                conflict: POLICIES[v.index("conflict")],
                only: only(&v.text("only")),
                follow_links: v.flag("follow"),
                ..this.read(cx).transfer_options()
            };
            options.io.verify_after_copy = v.flag("verify");
            options.io.copy_security = access && v.flag("security");
            // Absolute paths belong to the other side; relative ones start here,
            // so that "copy.txt" makes a copy next to the original.
            let absolute = match dst.local_path(&dst_dir) {
                Some(_) => expand_home(text.trim()).is_absolute(),
                None => text.trim().starts_with('/'),
            };
            let (dst, target) = if absolute {
                (dst.clone(), typed_path(&text, &*dst, &dst_dir))
            } else {
                (src.clone(), parse_path(&text, &*src, &base))
            };
            let shown = if absolute { dst_dir.clone() } else { base.clone() };
            let also = v.text("also");
            let also: Vec<_> = also.split(';').map(str::trim).filter(|s| !s.is_empty()).collect();
            let also: Vec<_> = also.into_iter().map(expand_home).collect();
            if also.iter().any(|p| !p.is_absolute()) {
                return Err(t!("copy-also-local"));
            }
            let is_dir = text.trim_end().ends_with(['/', std::path::MAIN_SEPARATOR]);
            let order = Order {
                src: src.clone(),
                items: items.clone(),
                dst,
                target,
                also: also.into_iter().map(VfsPath::local).collect(),
                shown,
                is_dir,
                keep: v.flag("keep").then(|| base.clone()),
                moving,
                options,
                side,
                start: if id == "queue" { Start::Queue } else { Start::Now },
            };
            this.update(cx, |a, cx| {
                if order.options.only.is_some() {
                    a.keep_value("copy-only", &v.text("only"));
                }
                if order.dst.local_path(&order.target).is_some() {
                    a.keep_value("copy-to", text.trim());
                }
                send(a, order, window, cx);
            });
            Ok(())
        },
    );
}

/// Files on their way: what F5 and F6, the mouse and the clipboard have in
/// common.
struct Order {
    src: VfsRef,
    items: Vec<FileEntry>,
    dst: VfsRef,
    target: VfsPath,
    /// More directories of this computer for the same files.
    also: Vec<VfsPath>,
    /// The directory that a panel shows; it is not made when it is missing.
    shown: VfsPath,
    /// The target can only be a directory, not a new name.
    is_dir: bool,
    keep: Option<VfsPath>,
    moving: bool,
    options: TransferOptions,
    side: Option<usize>,
    start: Start,
}

/// Without any questions, except those about files that are already there.
/// `false`: there is nothing to do, or it cannot be done.
pub fn transfer_now(
    a: &mut Commander,
    src: VfsRef,
    items: Vec<FileEntry>,
    (dst, dir): (VfsRef, VfsPath),
    moving: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
) -> bool {
    let mut options = a.transfer_options();
    options.conflict = POLICIES[first_policy(a)];
    let here = |e: &FileEntry| src.id() == dst.id() && e.path.parent().as_ref() == Some(&dir);
    let items: Vec<_> = items.into_iter().filter(|e| !moving || !here(e)).collect();
    if items.is_empty() {
        return false;
    }
    let possible = a.archive(&dst).is_none_or(|a| a.can_change());
    // Next to the original there is a second copy with another name.
    if items.iter().any(here) {
        options.conflict = ConflictPolicy::AutoRename;
    }
    let order = Order {
        src,
        items,
        dst,
        target: dir.clone(),
        also: Vec::new(),
        shown: dir,
        is_dir: true,
        keep: None,
        moving,
        options,
        side: None,
        start: Start::Now,
    };
    send(a, order, window, cx);
    possible
}

fn send(a: &mut Commander, o: Order, window: &mut Window, cx: &mut Context<Commander>) {
    let Order { src, items, dst, target, also, shown, is_dir, keep, moving, options, side, start } =
        o;
    let verb = if moving {
        t!("job-move", what = what(&items))
    } else {
        t!("job-copy", what = what(&items))
    };
    if let Some(ar) = a.archive(&dst) {
        if options.only.is_some() {
            return form::message(verb, t!("only-files-not-here"), window, cx);
        }
        // "dir/new-name" without a separator at the end, as elsewhere.
        let exists = uc_core::Vfs::metadata(&*ar, &target).is_ok_and(|m| m.is_dir());
        let one = items.len() == 1;
        let new_name = || {
            wild(&target).or_else(|| {
                let (dir, name) = target.parent().zip(target.file_name()).filter(|_| one)?;
                Some((dir, name.to_string_lossy().into_owned()))
            })
        };
        let (dir, rename_mask) = match (!is_dir && !exists).then(new_name).flatten() {
            Some((dir, mask)) => (dir, Some(mask)),
            None => (target, None),
        };
        let here = |e: &FileEntry| src.id() == dst.id() && e.path.parent().as_ref() == Some(&dir);
        let change = ZipChange {
            beside: !moving
                && options.conflict == ConflictPolicy::AutoRename
                && items.iter().any(here),
            add: Some((src, items, dir)),
            conflict: options.conflict,
            follow_links: options.follow_links,
            verify: options.io.verify_after_copy,
            move_files: moving,
            rename_mask,
            keep,
            side,
            ..Default::default()
        };
        return alter_zip(a, verb, ar, change, start, window, cx);
    }
    let mut t = Transfer {
        src,
        items,
        dst,
        dst_dir: target,
        rename_to: None,
        keep_structure_from: keep,
        remove_source: moving,
        options,
    };
    let queue = t.queue_name();
    if let Some(side) = side {
        a.panel_mut(side).clear_selection();
    }
    a.start_job(
        verb,
        queue,
        start,
        show(start),
        window,
        cx,
        move |ctx| {
            // "dir/new-name" without a separator at the end.
            let exists = t.dst.metadata(&t.dst_dir).is_ok_and(|m| m.is_dir());
            if let Some((dir, mask)) = wild(&t.dst_dir).filter(|_| !is_dir && !exists) {
                (t.dst_dir, t.options.rename_mask) = (dir, Some(mask));
            } else if !is_dir
                && !exists
                && t.items.len() == 1
                && let (Some(dir), Some(name)) = (t.dst_dir.parent(), t.dst_dir.file_name())
            {
                t.rename_to = Some(name.to_string_lossy().into_owned());
                t.dst_dir = dir;
            }
            let others: Vec<_> = also
                .into_iter()
                .map(|dir| Transfer {
                    src: t.src.clone(),
                    items: t.items.clone(),
                    dst: Arc::new(LocalVfs),
                    dst_dir: dir,
                    rename_to: t.rename_to.clone(),
                    keep_structure_from: t.keep_structure_from.clone(),
                    remove_source: false,
                    options: t.options.clone(),
                })
                .collect();
            target_dir(ctx, &t.dst, &shown, &t.dst_dir)?;
            t.run(ctx)?;
            for t in others {
                target_dir(ctx, &t.dst, &t.dst_dir, &t.dst_dir)?;
                t.run(ctx)?;
            }
            Ok(())
        },
        |a, _, w, cx| a.refresh_all(w, cx),
    );
}

const PACKERS: [(&str, ArchiveKind); 7] = [
    ("zip", ArchiveKind::Zip),
    ("7z", ArchiveKind::SevenZ),
    ("tar", ArchiveKind::Tar(None)),
    ("tar.gz", ArchiveKind::Tar(Some(Codec::Gzip))),
    ("tar.bz2", ArchiveKind::Tar(Some(Codec::Bzip2))),
    ("tar.xz", ArchiveKind::Tar(Some(Codec::Xz))),
    ("tar.zst", ArchiveKind::Tar(Some(Codec::Zstd))),
];

pub fn pack(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let side = a.active;
    let (src, base) = a.place(side);
    let items = a.here().targets();
    if items.is_empty() {
        return;
    }
    let (dst, dst_dir) = a.place(1 - side);
    let name = match &items[..] {
        // Not the label, which may be a path.
        [one] if one.meta.kind.is_dir_like() => one.name.to_string_lossy().into_owned(),
        [one] => split_extension(&one.name.to_string_lossy()).0.to_string(),
        _ => {
            base.file_name().map_or_else(|| "archive".into(), |n| n.to_string_lossy().into_owned())
        }
    };
    let this = cx.entity();
    let verify = a.config.io.verify_after_copy;
    let proposed = name.clone();
    Form::new(t!("cmd-pack"))
        .width(600.)
        .field(form::text(
            "to",
            t!("pack-to", what = what(&items)),
            format!("{}{name}", dir_text(&dst_dir)),
        ))
        .field(form::choice(
            "kind",
            t!("pack-kind"),
            PACKERS.iter().map(|p| p.0.to_string()).collect(),
            0,
        ))
        .field(form::choice(
            "level",
            t!("pack-level"),
            vec![t!("level-store"), t!("level-fast"), t!("level-normal"), t!("level-best")],
            2,
        ))
        .field(form::secret("password", t!("pack-password")))
        .field(form::combo("volume", t!("pack-volume"), "", part_sizes(a)))
        .field(form::check("overwrite", t!("pack-overwrite"), false))
        .field(form::check("move", t!("pack-move"), false))
        .fields((items.len() > 1).then(|| form::check("each", t!("pack-each"), false)))
        .button("ok", t!("ok"))
        .key_button("queue", t!("queue"), "f2")
        .open(window, cx, move |id, v, window, cx| {
            let (ext, kind) = PACKERS[v.index("kind")];
            let password = Some(v.text("password")).filter(|p| !p.is_empty());
            if password.is_some() && !matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZ) {
                return Err(t!("pack-no-password"));
            }
            let volume = match v.text("volume").trim() {
                "" => None,
                s => Some(parse_size(s).filter(|n| *n > 0).ok_or_else(|| t!("invalid-value"))?),
            };
            let mut text = v.text("to");
            if text.trim().is_empty() {
                return Err(t!("invalid-value"));
            }
            // Only the directory was given.
            if text.ends_with(std::path::is_separator) {
                text += &proposed;
            }
            if !text.to_lowercase().ends_with(&format!(".{ext}")) {
                text = format!("{text}.{ext}");
            }
            let archive = typed_path(&text, &*dst, &dst_dir);
            let each = v.flag("each").then(|| archive.parent()).flatten();
            let options = PackOptions {
                level: [0, 1, 6, 9][v.index("level")],
                password,
                overwrite: v.flag("overwrite"),
                move_files: v.flag("move"),
                verify,
                volume,
                temp_dir: temp_dir(),
                ..Default::default()
            };
            let (src, items, dst) = (src.clone(), items.clone(), dst.clone());
            let made = match each {
                Some(_) => what(&items),
                None => archive.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            };
            let title = t!("job-pack", what = made);
            let start = if id == "queue" { Start::Queue } else { Start::Now };
            this.update(cx, |a, cx| {
                a.panel_mut(side).clear_selection();
                let queue = uc_ops::queue_name(&[&src, &dst]);
                a.start_job(
                    title,
                    queue,
                    start,
                    show(start),
                    window,
                    cx,
                    move |ctx| {
                        let Some(dir) = each else {
                            return pack_files(ctx, &src, items, &dst, &archive, kind, &options);
                        };
                        // Files of several directories may have the same name.
                        let mut used = HashSet::new();
                        let originals = Originals::new(ctx, &src, &items)?;
                        for e in items {
                            ctx.check()?;
                            let name = e.name.to_string_lossy();
                            let mut to = format!("{name}.{ext}");
                            let mut i = 2;
                            // Nor may an archive replace something that is still
                            // to be packed, such as `a` next to `a.zip`.
                            while !used.insert(fold(&to)) || originals.contain(&dst, &dir.join(&to))
                            {
                                to = format!("{name} ({i}).{ext}");
                                i += 1;
                            }
                            let to = dir.join(to);
                            pack_files(ctx, &src, vec![e], &dst, &to, kind, &options)?;
                        }
                        Ok(())
                    },
                    |a, _, w, cx| a.refresh_all(w, cx),
                );
            });
            Ok(())
        });
}

/// Also behind a link, as with Enter.
fn is_file(e: &FileEntry) -> bool {
    matches!(e.meta.kind, FileKind::File | FileKind::Symlink { to_dir: false })
}

/// Alt+F9: every marked archive into the other panel.
pub fn unpack(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let side = a.active;
    let src = a.place(side).0;
    let items: Vec<_> = a.here().targets().into_iter().filter(is_file).collect();
    if items.is_empty() {
        return info(t!("nothing-chosen"), window, cx);
    }
    let (dst, dst_dir) = a.place(1 - side);
    let this = cx.entity();
    Form::new(t!("cmd-unpack"))
        .width(600.)
        .field(form::directory(
            "to",
            t!("unpack-to", what = what(&items)),
            dir_text(&dst_dir),
            if dst.local_path(&dst_dir).is_some() { a.earlier("copy-to") } else { Vec::new() },
            dst.clone(),
            a.config.show_hidden,
        ))
        .field(form::combo("only", t!("only-files"), "*", a.earlier("copy-only")))
        .field(form::list("conflict", t!("on-conflict"), policies(), first_policy(a)))
        .field(form::check("own-dir", t!("unpack-own-dir"), items.len() > 1))
        .field(form::secret("password", t!("unpack-password")))
        .button("ok", t!("ok"))
        .key_button("queue", t!("queue"), "f2")
        .open(window, cx, move |id, v, window, cx| {
            let to = typed_path(&v.text("to"), &*dst, &dst_dir);
            let password = Some(v.text("password")).filter(|p| !p.is_empty());
            let (conflict, own_dir) = (POLICIES[v.index("conflict")], v.flag("own-dir"));
            let only = only(&v.text("only"));
            let (src, items, dst) = (src.clone(), items.clone(), dst.clone());
            let start = if id == "queue" { Start::Queue } else { Start::Now };
            this.update(cx, |a, cx| {
                let options = a.archive_options(password);
                let transfer = a.transfer_options();
                let title = t!("job-unpack", what = what(&items));
                a.panel_mut(side).clear_selection();
                let queue = uc_ops::queue_name(&[&src, &dst]);
                a.start_job(
                    title,
                    queue,
                    start,
                    show(start),
                    window,
                    cx,
                    move |ctx| {
                        let mut answers = uc_ops::transfer::Answers::default();
                        for e in items {
                            ctx.set_current(e.display_name());
                            // A bad one does not keep the others from the user.
                            let opened = guarded(ctx, &mut answers.skip_all, || {
                                let check = || ctx.check();
                                let ar = ArchiveVfs::open(&src, &e.path, options.clone(), &check)?;
                                ar.check_password(&check)?;
                                let items = ar.read_dir(&ar.root())?;
                                Ok((ar, items))
                            })?;
                            let Some((ar, items)) = opened else { continue };
                            ar.warnings().iter().for_each(|w| ctx.warn(w.clone()));
                            let ar: VfsRef = Arc::new(ar);
                            let dst_dir = guarded(ctx, &mut answers.skip_all, || {
                                ensure_dir(&dst, &to)?;
                                Ok(if own_dir {
                                    ensure_own_dir(&dst, &to, &e)?
                                } else {
                                    to.clone()
                                })
                            })?;
                            let Some(dst_dir) = dst_dir else { continue };
                            let t = Transfer {
                                items,
                                src: ar,
                                dst: dst.clone(),
                                dst_dir,
                                rename_to: None,
                                keep_structure_from: None,
                                remove_source: false,
                                options: TransferOptions {
                                    conflict,
                                    only: only.clone(),
                                    ..transfer.clone()
                                },
                            };
                            t.run_part(ctx, &mut answers)?;
                        }
                        uc_ops::flush(ctx, &dst, &to, &transfer)
                    },
                    |a, _, w, cx| a.refresh_all(w, cx),
                );
            });
            Ok(())
        });
}

pub fn checksum(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let side = a.active;
    let (src, base) = a.place(side);
    let items = a.here().targets();
    if items.is_empty() {
        return;
    }
    let (dst, dst_dir) =
        if src.capabilities().write { (src.clone(), base.clone()) } else { a.place(1 - side) };
    let name = match &items[..] {
        [one] => one.name.to_string_lossy().into_owned(),
        _ => base
            .file_name()
            .map_or_else(|| "checksums".into(), |n| n.to_string_lossy().into_owned()),
    };
    let this = cx.entity();
    Form::new(t!("cmd-checksum"))
        .width(600.)
        .field(form::choice(
            "kind",
            t!("checksum-kind"),
            Algorithm::ALL.iter().map(|k| k.name().to_string()).collect(),
            2,
        ))
        .field(form::text(
            "to",
            t!("checksum-to", what = what(&items)),
            format!("{}{name}", dir_text(&dst_dir)),
        ))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let algorithm = Algorithm::ALL[v.index("kind")];
            let to =
                typed_path(&format!("{}.{}", v.text("to"), algorithm.extension()), &*dst, &dst_dir);
            let (src, base, items, dst) = (src.clone(), base.clone(), items.clone(), dst.clone());
            let title = t!("job-checksum", what = what(&items));
            this.update(cx, |a, cx| {
                let queue = uc_ops::queue_name(&[&src, &dst]);
                a.start_job(
                    title,
                    queue,
                    Start::Now,
                    Show::Dialog,
                    window,
                    cx,
                    move |ctx| {
                        if dst.exists(&to)? {
                            return Err(VfsError::new(
                                VfsErrorKind::AlreadyExists,
                                "the file already exists",
                            )
                            .at(&to));
                        }
                        let text = sums::create(ctx, &*src, &base, items, algorithm)?;
                        uc_core::write_file(&*dst, &to, Default::default(), |f| {
                            Ok(f.write_all(text.as_bytes())?)
                        })
                    },
                    |a, _, w, cx| a.refresh_all(w, cx),
                );
            });
            Ok(())
        });
}

/// Alt+Shift+F9: read everything in the marked archives.
pub fn test_archives(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let src = a.place(a.active).0;
    let is_archive =
        |e: &FileEntry| is_file(e) && ArchiveKind::from_name(&e.name.to_string_lossy()).is_some();
    let items: Vec<_> = a.here().targets().into_iter().filter(is_archive).collect();
    if items.is_empty() {
        return info(t!("test-choose"), window, cx);
    }
    ask_and_test(a, Test { src, items, next: 0, bad: Vec::new() }, None, window, cx);
}

/// Archives to be tested, from `next` on, and what is damaged so far.
#[derive(Clone)]
struct Test {
    src: VfsRef,
    items: Vec<FileEntry>,
    next: usize,
    bad: Vec<String>,
}

fn damaged(bad: &[String]) -> String {
    let shown = bad.iter().take(30).cloned().collect::<Vec<_>>().join("\n");
    format!("{}\n{shown}", t!("test-bad", count = bad.len() as i64))
}

/// The password is asked for only when an archive needs it. It may be right
/// for those after it as well.
fn ask_and_test(
    a: &mut Commander,
    test: Test,
    password: Option<String>,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    let again = password.is_some();
    let options = a.archive_options(password);
    // It stops at an archive that needs another password.
    let result = Arc::new(parking_lot::Mutex::new(test.clone()));
    let out = result.clone();
    let first = test.next;
    let queue = uc_ops::queue_name(&[&test.src]);
    a.start_job(
        t!("job-test", what = what(&test.items)),
        queue,
        Start::Now,
        Show::Dialog,
        window,
        cx,
        move |ctx| {
            for e in &test.items[first..] {
                ctx.set_current(e.display_name());
                let r = (|| {
                    let ar =
                        ArchiveVfs::open(&test.src, &e.path, options.clone(), &|| ctx.check())?;
                    ar.check_password(&|| ctx.check())?;
                    uc_archive::test(ctx, &ar)
                })();
                let name = e.display_name();
                let mut out = out.lock();
                match r {
                    Ok(bad) => out.bad.extend(bad.into_iter().map(|b| format!("{name}: {b}"))),
                    Err(x) if x.is_cancelled() => return Err(x),
                    Err(x) if x.kind == VfsErrorKind::Auth => return Ok(()),
                    Err(x) => out.bad.push(format!("{name}: {x}")),
                }
                out.next += 1;
            }
            Ok(())
        },
        move |_, ok, window, cx| {
            if !ok {
                return;
            }
            let test = result.lock().clone();
            let title = t!("cmd-test-archive");
            if let Some(locked) = test.items.get(test.next) {
                let this = cx.entity();
                let (name, bad) = (locked.display_name(), test.bad.clone());
                let note = match again && test.next == first {
                    true => t!("wrong-password", name = name),
                    false => t!("archive-encrypted", name = name),
                };
                Form::new(title)
                    .field(form::note(note))
                    .field(form::secret("password", t!("password")))
                    .button("ok", t!("ok"))
                    .on_cancel(move |window, cx| {
                        if !bad.is_empty() {
                            form::message(t!("cmd-test-archive"), damaged(&bad), window, cx);
                        }
                    })
                    .open(window, cx, move |_, v, window, cx| {
                        let test = test.clone();
                        this.update(cx, |a, cx| {
                            ask_and_test(a, test, Some(v.text("password")), window, cx)
                        });
                        Ok(())
                    });
                return;
            }
            let Test { items, bad, .. } = test;
            let body = match bad.is_empty() {
                true => t!("test-ok", what = what(&items)),
                false => damaged(&bad),
            };
            form::message(title, body, window, cx);
        },
    );
}

/// Files, directories and bytes of what is marked, or of the whole directory.
pub fn occupied_space(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let (vfs, dir) = a.place(a.active);
    let mut items = a.here().targets();
    let mut title = names(&items);
    if items.is_empty() {
        items = a.here().entries().to_vec();
        title = dir.to_string();
    }
    let count = TotalsView::new(vfs, items, true, cx);
    Form::new(t!("cmd-occupied-space"))
        .field(form::note(title))
        .field(form::view(count))
        .button("ok", t!("ok"))
        .no_cancel()
        .open(window, cx, |_, _, _, _| Ok(()));
}

/// `100 MB`, `1.44 MB`, `4 GB` or a number of bytes.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase().replace(',', ".");
    let at = s.find(|c: char| c.is_alphabetic()).unwrap_or(s.len());
    let (n, unit) = s.split_at(at);
    let unit = match unit.trim_end_matches('b') {
        "" => 1.,
        "k" => 1024.,
        "m" => 1024. * 1024.,
        "g" => 1024. * 1024. * 1024.,
        _ => return None,
    };
    let n: f64 = n.replace([' ', '\u{a0}'], "").parse().ok()?;
    let n = n * unit;
    (1. ..1e18).contains(&n).then_some(n as u64)
}

/// What FTP servers can do beyond the usual, such as `SITE CHOWN`.
pub fn server_command(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let (vfs, dir) = a.place(a.active);
    if !vfs.takes_commands() {
        return info(t!("server-command-not"), window, cx);
    }
    let this = cx.entity();
    let earlier = a.earlier("server-command");
    Form::new(t!("cmd-server-command"))
        .width(560.)
        .field(form::note(vfs.label()))
        .field(form::combo("line", t!("server-command-line"), "", earlier))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let line = v.text("line").trim().to_string();
            if line.is_empty() {
                return Err(t!("invalid-value"));
            }
            let (vfs, dir) = (vfs.clone(), dir.clone());
            this.update(cx, |a, cx| {
                // A password has no place in the history.
                if !line.to_ascii_uppercase().contains("PASS") {
                    a.keep_value("server-command", &line);
                }
                let title = line.clone();
                let work = blocking(move || vfs.command(&dir, &line));
                cx.spawn_in(window, async move |this, cx| {
                    let r = work.await;
                    let _ = this.update_here(cx, |a, window, cx| match r {
                        Ok(text) => {
                            form::message(title, text, window, cx);
                            a.refresh_all(window, cx);
                        }
                        Err(e) => notify_error(e, window, cx),
                    });
                })
                .detach();
            });
            Ok(())
        });
}

fn part_sizes(a: &Commander) -> Vec<String> {
    let mut sizes = a.earlier("split-size");
    for s in ["10 MB", "100 MB", "650 MB", "700 MB", "4095 MB"] {
        if !sizes.iter().any(|x| x == s) {
            sizes.push(s.into());
        }
    }
    sizes
}

/// The names in an archive of an old program say nothing about their encoding.
pub fn archive_names(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let Some(ar) = a.archive(&a.here().vfs) else {
        return info(t!("archive-names-not"), window, cx);
    };
    let (id, now) = (uc_core::Vfs::id(&*ar), ar.oem());
    let all = OemCodepage::ALL;
    let at = all.iter().position(|o| *o == now).unwrap_or(0);
    let (this, names) = (cx.entity(), all.iter().map(|o| o.name().to_string()).collect());
    Form::new(t!("cmd-archive-names"))
        .field(form::note(t!("archive-names-help")))
        .field(form::list("oem", t!("view-encoding"), names, at))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let (id, oem) = (id.clone(), all[v.index("oem")]);
            this.update(cx, |a, cx| {
                a.encodings.insert(id.clone(), oem);
                a.reopen_archive(id, None, window, cx);
            });
            Ok(())
        });
}

pub fn split_file(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let src = a.place(a.active).0;
    let Some(e) = a.here().current().filter(|e| is_file(e)).cloned() else {
        return info(t!("split-choose"), window, cx);
    };
    let (dst, dir) = a.place(1 - a.active);
    let sizes = part_sizes(a);
    let first = sizes.first().cloned().unwrap_or_default();
    let this = cx.entity();
    let label = t!("split-to", what = e.display_name());
    let hidden = a.config.show_hidden;
    Form::new(t!("cmd-split-file"))
        .width(560.)
        .field(form::directory("to", label, dir_text(&dir), Vec::new(), dst.clone(), hidden))
        .field(form::combo("size", t!("split-size"), first, sizes))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let size = parse_size(&v.text("size")).ok_or_else(|| t!("invalid-value"))?;
            let to = typed_path(&v.text("to"), &*dst, &dir);
            let (src, dst, e) = (src.clone(), dst.clone(), e.clone());
            this.update(cx, |a, cx| {
                a.keep_value("split-size", v.text("size").trim());
                a.start_job(
                    t!("job-split", what = e.display_name()),
                    "local".into(),
                    Start::Now,
                    Show::Dialog,
                    window,
                    cx,
                    move |ctx| {
                        ensure_dir(&dst, &to)?;
                        split::split(ctx, (&*src, &e), (&*dst, &to), size)
                    },
                    |a, _, w, cx| a.refresh_all(w, cx),
                );
            });
            Ok(())
        });
}

pub fn combine_files(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let src = a.place(a.active).0;
    let first = a.here().targets().into_iter().find(|e| split::is_first(&e.display_name()));
    let Some(first) = first else { return info(t!("combine-choose"), window, cx) };
    let (dst, dir) = a.place(1 - a.active);
    let (vfs, path) = (src.clone(), first.path);
    let work = blocking(move || split::find_parts(&*vfs, &path));
    cx.spawn_in(window, async move |this, cx| {
        let r = work.await;
        let _ = this.update_here(cx, |_, window, cx| {
            let parts = match r {
                Ok(p) => Arc::new(p),
                Err(e) => return notify_error(e, window, cx),
            };
            let this = cx.entity();
            let label = t!("combine-to", count = parts.files.len() as i64);
            let text = format!("{}{}", dir_text(&dir), parts.name);
            Form::new(t!("cmd-combine-files"))
                .width(560.)
                .field(form::text("to", label, text))
                .button("ok", t!("ok"))
                .open(window, cx, move |_, v, window, cx| {
                    let to = typed_path(&v.text("to"), &*dst, &dir);
                    let (src, dst, parts) = (src.clone(), dst.clone(), parts.clone());
                    this.update(cx, |a, cx| {
                        a.start_job(
                            t!("job-combine", what = parts.name.clone()),
                            "local".into(),
                            Start::Now,
                            Show::Dialog,
                            window,
                            cx,
                            move |ctx| split::combine(ctx, &*src, &parts, (&*dst, &to)),
                            |a, _, w, cx| a.refresh_all(w, cx),
                        );
                    });
                    Ok(())
                });
        });
    })
    .detach();
}

pub fn verify_checksum(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let (vfs, base) = a.place(a.active);
    let Some(e) = a.here().current().cloned() else { return };
    let Some(algorithm) = Algorithm::from_extension(&e.split_name().1) else {
        return info(t!("not-a-checksum-file"), window, cx);
    };
    let base = e.path.parent().unwrap_or(base);
    let result = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (out, title) = (result.clone(), t!("job-verify", what = e.display_name()));
    a.start_job(
        title,
        "local".into(),
        Start::Now,
        Show::Dialog,
        window,
        cx,
        move |ctx| {
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut vfs.open_read(&e.path, 0)?, &mut data)?;
            // Old programs for Windows write names in its code page.
            let text = TextEncoding::detect(&data).decode(&data);
            *out.lock() = sums::verify(ctx, &*vfs, &base, &text, algorithm)?;
            Ok(())
        },
        move |_, ok, window, cx| {
            if !ok {
                return;
            }
            let list = result.lock();
            let bad: Vec<String> = list
                .iter()
                .filter_map(|(name, v)| match v {
                    Verdict::Ok => None,
                    Verdict::Mismatch => Some(t!("sum-mismatch", name = name.clone())),
                    Verdict::Unreadable(e) => {
                        Some(t!("sum-unreadable", name = name.clone(), error = e.clone()))
                    }
                })
                .collect();
            let body = if bad.is_empty() {
                t!("sums-ok", count = list.len() as i64)
            } else {
                let shown = bad.iter().take(30).cloned().collect::<Vec<_>>().join("\n");
                format!(
                    "{}\n{shown}",
                    t!("sums-bad", bad = bad.len() as i64, count = list.len() as i64)
                )
            };
            form::message(t!("cmd-verify-checksum"), body, window, cx);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn sizes_of_parts() {
        assert_eq!(parse_size("1 000"), Some(1000));
        assert_eq!(parse_size("1,5 kB"), Some(1536));
        assert_eq!(parse_size("4095 MB"), Some(4095 << 20));
        for bad in ["", "0", "x", "5 x", "-1"] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn own_directory_of_an_archive_is_no_link() {
        let d = tempfile::tempdir().unwrap();
        let vfs: VfsRef = Arc::new(LocalVfs);
        let to = VfsPath::local(d.path());
        let e = |n: &str| FileEntry::new(to.join(n), uc_core::FileMetadata::new(FileKind::File, 0));
        std::fs::create_dir(d.path().join("real")).unwrap();
        std::os::unix::fs::symlink("real", d.path().join("photos")).unwrap();
        assert!(ensure_own_dir(&vfs, &to, &e("photos.zip")).is_err());
        assert_eq!(ensure_own_dir(&vfs, &to, &e("real.zip")).unwrap(), to.join("real"));
        assert_eq!(ensure_own_dir(&vfs, &to, &e("new.zip")).unwrap(), to.join("new"));
        assert!(d.path().join("new").is_dir());
    }
}
