//! State of one file panel, independent of how it is drawn.

use crate::{
    FileEntry, FileKind, VfsPath, VfsRef, mask::Mask, natural::NaturalKey, text::fold, text::nfc,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ffi::OsString,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

/// What a panel shows and in which order, from the settings.
#[derive(Debug, Clone)]
pub struct Rules {
    pub natural_order: bool,
    pub directories_by_name: bool,
    pub ignore: Option<Mask>,
    pub hide_system: bool,
    /// Times that differ by one hour are the same.
    pub ignore_hour: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            natural_order: true,
            directories_by_name: false,
            ignore: None,
            hide_system: false,
            ignore_hour: false,
        }
    }
}

impl Rules {
    pub fn of(c: &crate::config::Config) -> Self {
        let v = &c.view;
        Self {
            natural_order: v.natural_order,
            directories_by_name: v.directories_by_name,
            ignore: Some(v.ignore.trim()).filter(|m| !m.is_empty()).map(Mask::parse),
            hide_system: v.hide_system,
            ignore_hour: c.io.ignore_hour,
        }
    }

    /// Windows marks its own files as hidden and system at once.
    fn shows(&self, e: &FileEntry) -> bool {
        const OF_THE_SYSTEM: u32 = 2 | 4;
        let system = e.meta.attributes.is_some_and(|a| a & OF_THE_SYSTEM == OF_THE_SYSTEM);
        !(self.hide_system && system)
            && self.ignore.as_ref().is_none_or(|m| !m.matches(&e.name.to_string_lossy()))
    }
}

/// Measured size of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirSize {
    pub bytes: u64,
    pub partial: bool,
}

fn unique() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Ext,
    Size,
    Date,
    Attr,
    /// As the file system lists them.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row<'a> {
    /// The `..` line.
    Parent,
    Entry(&'a FileEntry),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    /// Something in a measured directory could not be read.
    pub partial: bool,
}

pub struct Panel {
    pub vfs: VfsRef,
    pub path: VfsPath,
    pub sort: Sort,
    pub show_hidden: bool,
    rules: Arc<Rules>,
    /// Flat listing of all files below `path`.
    pub branch: bool,
    /// Only from these files and directories.
    pub branch_of: Option<Vec<VfsPath>>,
    /// Prevents the tab from being closed.
    pub locked: bool,
    /// A locked tab that may show other directories, and where it returns.
    pub home: Option<(VfsRef, VfsPath)>,
    /// Only names, in several columns.
    pub brief: bool,
    /// The brief view with pictures.
    pub thumbs: bool,
    filter: String,
    entries: Vec<FileEntry>,
    /// All `entries` in the chosen order, as indices.
    sorted: Vec<usize>,
    /// The part of `sorted` that the filter lets through.
    view: Vec<usize>,
    cursor: usize,
    selected: HashSet<VfsPath>,
    /// Names of the last selection, to bring it back.
    remembered: HashSet<OsString>,
    /// Nothing but these files is shown.
    only: Option<HashSet<VfsPath>>,
    dir_sizes: HashMap<VfsPath, DirSize>,
    /// Changes whenever the sizes above are forgotten. What was being measured
    /// before that is not true any more.
    pub measure: u64,
    /// A newer view of the same file system. The entries are from the old one, so
    /// it comes only with the next list.
    newer: Option<VfsRef>,
    /// Results of [`Panel::totals`], asked for with every frame. Whoever
    /// changes the view, the selection or a size clears them.
    totals: Cell<[Option<Totals>; 2]>,
    back: Vec<(VfsRef, VfsPath)>,
    forward: Vec<(VfsRef, VfsPath)>,
}

const HISTORY: usize = 100;

/// Local disks of these systems do not tell `a` from `A`.
pub fn ignores_case(a: &VfsPath, b: &VfsPath) -> bool {
    crate::keymap::Os::CURRENT != crate::keymap::Os::Linux
        && [a, b].iter().any(|p| p.as_local().is_some())
}

impl Panel {
    pub fn new(vfs: VfsRef, path: VfsPath) -> Self {
        Self {
            vfs,
            path,
            sort: Sort::default(),
            show_hidden: false,
            rules: Arc::default(),
            branch: false,
            branch_of: None,
            locked: false,
            home: None,
            brief: false,
            thumbs: false,
            filter: String::new(),
            entries: Vec::new(),
            sorted: Vec::new(),
            view: Vec::new(),
            cursor: 0,
            selected: HashSet::new(),
            remembered: HashSet::new(),
            only: None,
            dir_sizes: HashMap::new(),
            measure: unique(),
            newer: None,
            totals: Cell::default(),
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    /// A second tab at the same place, without its history.
    pub fn duplicate(&self) -> Self {
        let mut p = Self::new(self.vfs.clone(), self.path.clone());
        p.sort = self.sort;
        p.show_hidden = self.show_hidden;
        p.rules = self.rules.clone();
        (p.brief, p.thumbs) = (self.brief, self.thumbs);
        p.set_entries(self.entries.clone(), None);
        p.cursor = self.cursor.min(p.len().saturating_sub(1));
        p
    }

    /// The same, but it can go back to where this one has been.
    pub fn branch_off(&self) -> Self {
        let (back, forward) = (self.back.clone(), self.forward.clone());
        Self { back, forward, ..self.duplicate() }
    }

    // --- content -----------------------------------------------------------

    /// New location: remember the old one and reset what belonged to it.
    pub fn navigate(&mut self, vfs: VfsRef, path: VfsPath, entries: Vec<FileEntry>) {
        let came_from = path_child(&path, &self.path).filter(|_| vfs.id() == self.vfs.id());
        let changed = vfs.id() != self.vfs.id() || path != self.path;
        if changed {
            self.back.push((self.vfs.clone(), self.path.clone()));
            if self.back.len() > HISTORY {
                self.back.remove(0);
            }
            self.forward.clear();
        }
        self.enter(vfs, path, entries, came_from);
    }

    fn enter(
        &mut self,
        vfs: VfsRef,
        path: VfsPath,
        entries: Vec<FileEntry>,
        focus: Option<OsString>,
    ) {
        self.newer = self.newer.take().filter(|n| n.id() == vfs.id() && !Arc::ptr_eq(n, &vfs));
        self.vfs = vfs;
        self.path = path;
        self.filter.clear();
        self.only = None;
        self.clear_selection();
        self.forget_dir_sizes();
        (self.branch, self.branch_of) = (false, None);
        self.cursor = 0;
        self.set_entries(entries, focus);
    }

    pub fn history_target(&self, forward: bool) -> Option<(VfsRef, VfsPath)> {
        if forward { &self.forward } else { &self.back }.last().cloned()
    }

    /// The place of the next step cannot be entered any more.
    pub fn forget_target(&mut self, forward: bool) {
        if forward { &mut self.forward } else { &mut self.back }.pop();
    }

    /// A newer view of the same file system takes its place, here and in the
    /// history.
    pub fn renew(&mut self, new: &VfsRef) {
        let id = new.id();
        let places = self.back.iter_mut().chain(&mut self.forward).chain(&mut self.home);
        let places = places.map(|(v, _)| v);
        places.filter(|v| v.id() == id).for_each(|v| *v = new.clone());
        if self.vfs.id() == id && !Arc::ptr_eq(&self.vfs, new) {
            self.newer = Some(new.clone());
        }
    }

    /// Where the next list of this directory should come from.
    pub fn newest(&self) -> &VfsRef {
        self.newer.as_ref().unwrap_or(&self.vfs)
    }

    /// The same directory again, as `vfs` sees it.
    pub fn refreshed(&mut self, vfs: VfsRef, entries: Vec<FileEntry>, focus: Option<OsString>) {
        self.newer = self.newer.take().filter(|n| !Arc::ptr_eq(n, &vfs));
        if vfs.id() == self.vfs.id() {
            self.vfs = vfs;
        }
        self.set_entries(entries, focus);
    }

    /// The history without some of the file systems.
    pub fn forget_places(&mut self, gone: &dyn Fn(&VfsRef) -> bool) {
        self.back.retain(|(v, _)| !gone(v));
        self.forward.retain(|(v, _)| !gone(v));
        self.home.take_if(|(v, _)| gone(v));
    }

    /// Complete a history step after its directory was read.
    pub fn navigate_history(&mut self, forward: bool, entries: Vec<FileEntry>) {
        let here = (self.vfs.clone(), self.path.clone());
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        if let Some((vfs, path)) = from.pop() {
            let focus = path_child(&path, &here.1);
            to.push(here);
            self.enter(vfs, path, entries, focus);
        }
    }

    /// Refresh in place. Cursor and selection follow the files.
    pub fn set_entries(&mut self, entries: Vec<FileEntry>, focus: Option<OsString>) {
        let keep = self.current().map(|e| e.path.clone());
        let old_cursor = self.cursor;
        self.entries = entries;
        let alive: HashSet<&VfsPath> = self.entries.iter().map(|e| &e.path).collect();
        self.selected.retain(|p| alive.contains(p));
        self.dir_sizes.retain(|p, _| alive.contains(p));
        self.rebuild();
        self.cursor = old_cursor.min(self.len().saturating_sub(1));
        if let Some(p) = keep {
            self.focus_path(&p);
        }
        if let Some(n) = focus {
            self.focus_name(&n);
        }
    }

    fn rebuild(&mut self) {
        let entries = &self.entries;
        let mut view: Vec<usize> = (0..entries.len()).collect();
        let sizes = &self.dir_sizes;
        let size = |e: &FileEntry| sizes.get(&e.path).map_or(e.meta.size, |s| s.bytes);
        let name = |i: &usize| {
            let e = &entries[*i];
            let key = match self.rules.natural_order {
                true => NaturalKey::new(&e.display_name()),
                false => NaturalKey::plain(&e.display_name()),
            };
            (!e.meta.kind.is_dir_like(), key)
        };
        // Name order first; the stable sorts below keep it for equal keys.
        if self.sort.key != SortKey::None {
            view.sort_by_cached_key(name);
        }
        // Windows has only the second ones.
        let attributes = |i: &usize| (entries[*i].meta.mode, entries[*i].meta.attributes);
        let dir_last = |e: &FileEntry| !e.meta.kind.is_dir_like();
        match (self.sort.key, self.sort.descending) {
            (SortKey::Name | SortKey::None, false) => {}
            (SortKey::Name | SortKey::None, true) => {
                view.sort_by_key(|i| dir_last(&entries[*i]));
                let dirs = view.partition_point(|i| entries[*i].meta.kind.is_dir_like());
                view[..dirs].reverse();
                view[dirs..].reverse();
            }
            (SortKey::Ext, false) => view.sort_by_cached_key(|i| fold(&entries[*i].split_name().1)),
            (SortKey::Ext, true) => {
                view.sort_by_cached_key(|i| Reverse(fold(&entries[*i].split_name().1)))
            }
            (SortKey::Size, false) => view.sort_by_key(|i| size(&entries[*i])),
            (SortKey::Size, true) => view.sort_by_key(|i| Reverse(size(&entries[*i]))),
            (SortKey::Date, false) => view.sort_by_key(|i| entries[*i].meta.modified),
            (SortKey::Date, true) => view.sort_by_key(|i| Reverse(entries[*i].meta.modified)),
            (SortKey::Attr, false) => view.sort_by_key(attributes),
            (SortKey::Attr, true) => view.sort_by_key(|i| Reverse(attributes(i))),
        }
        view.sort_by_key(|i| dir_last(&entries[*i]));
        if self.rules.directories_by_name && !matches!(self.sort.key, SortKey::Name | SortKey::None)
        {
            let dirs = view.partition_point(|i| entries[*i].meta.kind.is_dir_like());
            view[..dirs].sort_by_cached_key(name);
        }
        self.sorted = view;
        self.apply_filter();
    }

    fn apply_filter(&mut self) {
        let mask = Mask::parse_search(&self.filter);
        let shown = |i: &usize| {
            let e = &self.entries[*i];
            (self.show_hidden || !e.meta.hidden)
                && self.rules.shows(e)
                && self.only.as_ref().is_none_or(|l| l.contains(&e.path))
                && (self.filter.is_empty() || mask.matches(&e.name.to_string_lossy()))
        };
        self.view = self.sorted.iter().copied().filter(shown).collect();
        self.totals.take();
    }

    fn keeping_cursor(&mut self, f: impl FnOnce(&mut Self)) {
        let keep = self.current().map(|e| e.path.clone());
        f(self);
        self.cursor = self.cursor.min(self.len().saturating_sub(1));
        if let Some(p) = keep {
            self.focus_path(&p);
        }
    }

    pub fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
        self.keeping_cursor(Self::rebuild);
    }

    /// Column header click: same column flips direction.
    pub fn toggle_sort(&mut self, key: SortKey) {
        let descending = if self.sort.key == key {
            !self.sort.descending
        } else {
            matches!(key, SortKey::Size | SortKey::Date)
        };
        self.set_sort(Sort { key, descending });
    }

    pub fn set_show_hidden(&mut self, on: bool) {
        self.show_hidden = on;
        self.keeping_cursor(Self::apply_filter);
        self.drop_invisible_selection();
    }

    pub fn set_rules(&mut self, rules: &Arc<Rules>) {
        if !Arc::ptr_eq(&self.rules, rules) {
            self.rules = rules.clone();
            self.keeping_cursor(Self::rebuild);
            self.drop_invisible_selection();
        }
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn set_filter(&mut self, f: impl Into<String>) {
        self.filter = f.into();
        self.keeping_cursor(Self::apply_filter);
        self.drop_invisible_selection();
    }

    /// Operations must never touch files the user cannot see.
    fn drop_invisible_selection(&mut self) {
        let visible: HashSet<&VfsPath> = self.view.iter().map(|i| &self.entries[*i].path).collect();
        self.selected.retain(|p| visible.contains(p));
        self.totals.take();
    }

    // --- rows and cursor ----------------------------------------------------

    pub fn has_parent_row(&self) -> bool {
        self.path.parent().is_some() || self.vfs.leave().is_some()
    }

    pub fn len(&self) -> usize {
        self.view.len() + self.has_parent_row() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn row(&self, i: usize) -> Option<Row<'_>> {
        if self.has_parent_row() {
            if i == 0 {
                return Some(Row::Parent);
            }
            return self.view.get(i - 1).map(|i| Row::Entry(&self.entries[*i]));
        }
        self.view.get(i).map(|i| Row::Entry(&self.entries[*i]))
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_cursor(&mut self, i: usize) {
        self.cursor = i.min(self.len().saturating_sub(1));
    }

    pub fn move_cursor(&mut self, delta: isize) {
        self.set_cursor(self.cursor.saturating_add_signed(delta));
    }

    /// Entry under the cursor; `None` on `..`.
    pub fn current(&self) -> Option<&FileEntry> {
        match self.row(self.cursor)? {
            Row::Entry(e) => Some(e),
            Row::Parent => None,
        }
    }

    pub fn visible(&self) -> impl DoubleEndedIterator<Item = &FileEntry> + ExactSizeIterator {
        self.view.iter().map(|i| &self.entries[*i])
    }

    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    fn row_of(&self, f: impl Fn(&FileEntry) -> bool) -> Option<usize> {
        self.visible().position(f).map(|i| i + self.has_parent_row() as usize)
    }

    pub fn focus_name(&mut self, name: &OsString) -> bool {
        let r = self.row_of(|e| e.name == *name);
        self.cursor = r.unwrap_or(self.cursor);
        r.is_some()
    }

    pub fn focus_path(&mut self, path: &VfsPath) -> bool {
        let r = self.row_of(|e| e.path == *path);
        self.cursor = r.unwrap_or(self.cursor);
        r.is_some()
    }

    /// Typing jumps to the next name with this prefix, starting at the cursor.
    /// With `inside` the text may be anywhere in the name.
    pub fn quick_search(&mut self, text: &str, inside: bool) -> bool {
        let p = fold(text);
        let off = self.has_parent_row() as usize;
        let n = self.view.len();
        let start = self.cursor.saturating_sub(off);
        for k in 0..n {
            let i = (start + k) % n;
            let name = fold(&self.entries[self.view[i]].name.to_string_lossy());
            let found = if inside { name.contains(&p) } else { name.starts_with(&p) };
            if found {
                self.cursor = i + off;
                return true;
            }
        }
        false
    }

    // --- selection ----------------------------------------------------------

    pub fn is_selected(&self, e: &FileEntry) -> bool {
        self.selected.contains(&e.path)
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn set_selected_row(&mut self, row: usize, on: bool) {
        let Some(Row::Entry(e)) = self.row(row) else { return };
        let p = e.path.clone();
        if on {
            self.selection().insert(p);
        } else {
            self.selection().remove(&p);
        }
    }

    pub fn toggle_row(&mut self, row: usize) {
        if let Some(Row::Entry(e)) = self.row(row) {
            let on = !self.is_selected(e);
            self.set_selected_row(row, on);
        }
    }

    pub fn select_range(&mut self, a: usize, b: usize, on: bool) {
        for i in a.min(b)..=a.max(b) {
            self.set_selected_row(i, on);
        }
    }

    /// Mask selection concerns files; directories only with `dirs`.
    pub fn select_mask(&mut self, mask: &Mask, on: bool, dirs: bool) {
        let hit: Vec<_> = self
            .visible()
            .filter(|e| dirs || !e.meta.kind.is_dir_like())
            .filter(|e| mask.matches(&e.name.to_string_lossy()))
            .map(|e| e.path.clone())
            .collect();
        self.set_selected(hit, on);
    }

    /// Mark or unmark all that is like the entry under the cursor.
    fn select_like(&mut self, on: bool, part: impl Fn(&FileEntry) -> String) {
        let Some(like) = self.current().map(&part) else { return };
        let files = |e: &&FileEntry| !e.meta.kind.is_dir_like() && part(e) == like;
        let hit: Vec<_> = self.visible().filter(files).map(|e| e.path.clone()).collect();
        self.set_selected(hit, on);
    }

    pub fn select_same_extension(&mut self, on: bool) {
        self.select_like(on, |e| fold(&e.split_name().1));
    }

    /// The name counts without its extension.
    pub fn select_same_name(&mut self) {
        self.select_like(true, |e| fold(&e.split_name().0));
    }

    /// Mark all files or all directories, and nothing else.
    pub fn select_kind(&mut self, dirs: bool) {
        let hit = self.visible().filter(|e| e.meta.kind.is_dir_like() == dirs);
        let hit: HashSet<_> = hit.map(|e| e.path.clone()).collect();
        self.clear_selection();
        *self.selection() = hit;
    }

    /// Mark files from a list of names or paths. Returns how many there are.
    pub fn mark_names<'a>(&mut self, names: impl Iterator<Item = &'a str>) -> usize {
        let names: HashSet<String> = names.map(|n| nfc(n).into_owned()).collect();
        // In lists from elsewhere there may be whole paths.
        let last = |n: &String| n.rsplit(['/', '\\']).next().unwrap_or(n).to_string();
        let lasts: HashSet<String> = names.iter().map(last).collect();
        let hit = self.visible().filter(|e| match &e.label {
            Some(l) => names.contains(nfc(l).as_ref()),
            None => {
                let name = e.name.to_string_lossy();
                names.contains(nfc(&name).as_ref()) || lasts.contains(nfc(&name).as_ref())
            }
        });
        let hit: Vec<_> = hit.map(|e| e.path.clone()).collect();
        let count = hit.len();
        self.set_selected(hit, true);
        count
    }

    fn set_selected(&mut self, hit: Vec<VfsPath>, on: bool) {
        let selection = self.selection();
        for p in hit {
            if on {
                selection.insert(p);
            } else {
                selection.remove(&p);
            }
        }
    }

    /// The cursor goes to the nearest marked file in this direction.
    pub fn to_marked(&mut self, down: bool) -> bool {
        let marked = |i: &usize| match self.row(*i) {
            Some(Row::Entry(e)) => self.is_selected(e),
            _ => false,
        };
        let to = match down {
            true => (self.cursor + 1..self.len()).find(marked),
            false => (0..self.cursor).rev().find(marked),
        };
        self.cursor = to.unwrap_or(self.cursor);
        to.is_some()
    }

    pub fn invert_selection(&mut self) {
        let now: HashSet<_> =
            self.visible().filter(|e| !self.is_selected(e)).map(|e| e.path.clone()).collect();
        *self.selection() = now;
    }

    pub fn clear_selection(&mut self) {
        self.remember_selection();
        self.selection().clear();
    }

    /// Also done by itself whenever a selection ends.
    pub fn remember_selection(&mut self) {
        if !self.selected.is_empty() {
            let names = self.entries.iter().filter(|e| self.is_selected(e));
            self.remembered = names.map(|e| e.name.clone()).collect();
        }
    }

    /// Mark files with the names of the last selection, here or elsewhere.
    pub fn restore_selection(&mut self) {
        let hit: Vec<_> = self
            .visible()
            .filter(|e| self.remembered.contains(&e.name))
            .map(|e| e.path.clone())
            .collect();
        self.selection().extend(hit);
    }

    /// Hide everything but the marked files, or show all again.
    pub fn toggle_only_marked(&mut self) {
        self.only = match self.only {
            Some(_) => None,
            None => Some(self.selected.clone()).filter(|l| !l.is_empty()),
        };
        self.keeping_cursor(Self::apply_filter);
    }

    pub fn only_marked(&self) -> bool {
        self.only.is_some()
    }

    /// Mark files that `other` does not have or has in an older version, and
    /// both when nothing tells which one is newer. Returns how many there are.
    pub fn mark_differences(&mut self, other: &mut Panel) -> usize {
        type Files<'a> = Vec<(String, &'a FileEntry)>;
        // With subdirectories on both sides the paths below them count.
        let flat = |p: &Panel| p.entries.iter().any(|e| e.label.is_some());
        let paths = flat(self) && flat(other);
        let any_case = ignores_case(&self.path, &other.path);
        fn files(p: &Panel, paths: bool, any_case: bool) -> Files<'_> {
            let files = p.visible().filter(|e| !e.meta.kind.is_dir_like());
            let name = |e: &FileEntry| {
                let name = match paths {
                    true => e.display_name(),
                    false => e.name.to_string_lossy().into_owned(),
                };
                if any_case { crate::text::fold(&name) } else { nfc(&name).into_owned() }
            };
            files.map(|e| (name(e), e)).collect()
        }
        let hour = self.rules.ignore_hour;
        let newer = |a: &FileEntry, b: Option<&&FileEntry>| {
            let Some(b) = b else { return true };
            // Some file systems keep only every other second.
            let near = Duration::from_secs(2);
            match (a.meta.modified, b.meta.modified) {
                (Some(x), Some(y)) if hour && an_hour_apart(x, y) => a.meta.size != b.meta.size,
                (Some(x), Some(y)) if x > y + near => true,
                (Some(x), Some(y)) if y > x + near => false,
                _ => a.meta.size != b.meta.size,
            }
        };
        let (a, b) = (files(self, paths, any_case), files(other, paths, any_case));
        let pick = |a: &Files, b: &Files| {
            let b: HashMap<_, _> = b.iter().map(|(n, e)| (n, *e)).collect();
            let hit = a.iter().filter(|(n, e)| newer(e, b.get(n)));
            hit.map(|(_, e)| e.path.clone()).collect::<HashSet<_>>()
        };
        let (mine, theirs) = (pick(&a, &b), pick(&b, &a));
        let count = mine.len() + theirs.len();
        self.clear_selection();
        other.clear_selection();
        *self.selection() = mine;
        *other.selection() = theirs;
        count
    }

    /// What it shows comes from many directories.
    pub fn is_far(&self) -> bool {
        self.branch || self.vfs.capabilities().virtual_list
    }

    /// Files an operation works on: the selection, or the entry at the cursor.
    pub fn targets(&self) -> Vec<FileEntry> {
        if self.selected.is_empty() {
            return self.current().cloned().into_iter().collect();
        }
        self.visible().filter(|e| self.is_selected(e)).cloned().collect()
    }

    // --- sizes --------------------------------------------------------------

    pub fn set_dir_sizes(&mut self, sizes: impl IntoIterator<Item = (VfsPath, DirSize)>) {
        self.dir_sizes.extend(sizes);
        self.totals.take();
    }

    /// Something was changed, so they have to be measured again.
    pub fn forget_dir_sizes(&mut self) {
        self.dir_sizes.clear();
        self.measure = unique();
        self.totals.take();
    }

    /// Something in the directory could not be read, so it has more in it.
    pub fn is_partial(&self, e: &FileEntry) -> bool {
        self.dir_sizes.get(&e.path).is_some_and(|s| s.partial)
    }

    pub fn resort(&mut self) {
        self.keeping_cursor(Self::rebuild);
    }

    /// Size to display; `None` for a directory that was not measured.
    pub fn size_of(&self, e: &FileEntry) -> Option<u64> {
        match e.meta.kind {
            k if k.is_dir_like() => self.dir_sizes.get(&e.path).map(|s| s.bytes),
            FileKind::File | FileKind::Symlink { .. } => Some(e.meta.size),
            _ => None,
        }
    }

    fn selection(&mut self) -> &mut HashSet<VfsPath> {
        self.totals.take();
        &mut self.selected
    }

    pub fn totals(&self, only_selected: bool) -> Totals {
        let mut known = self.totals.get();
        if let Some(t) = known[only_selected as usize] {
            return t;
        }
        let mut t = Totals::default();
        for e in self.visible().filter(|e| !only_selected || self.is_selected(e)) {
            if e.meta.kind.is_dir_like() {
                t.dirs += 1;
            } else {
                t.files += 1;
            }
            t.bytes += self.size_of(e).unwrap_or(0);
            t.partial |= self.is_partial(e);
        }
        known[only_selected as usize] = Some(t);
        self.totals.set(known);
        t
    }
}

/// As daylight saving moves times on some disks.
pub fn an_hour_apart(a: SystemTime, b: SystemTime) -> bool {
    let gap = a.duration_since(b).unwrap_or_else(|e| e.duration());
    // Some file systems keep only every other second.
    gap.abs_diff(Duration::from_secs(3600)) <= Duration::from_secs(2)
}

/// Time and size: is the target older than the source? Servers cut times to
/// seconds and FAT to even ones, so a copy of the same size is no older for that.
pub fn is_older(
    (target, size): (Option<SystemTime>, u64),
    (source, source_size): (Option<SystemTime>, u64),
    ignore_hour: bool,
) -> bool {
    let (Some(t), Some(s)) = (target, source) else { return false };
    let cut = if size == source_size { Duration::from_secs(2) } else { Duration::ZERO };
    s.duration_since(t).is_ok_and(|gap| gap > cut) && !(ignore_hour && an_hour_apart(s, t))
}

/// When `inner` lies below `outer`, the name inside `outer` that leads to it.
fn path_child(outer: &VfsPath, inner: &VfsPath) -> Option<OsString> {
    inner.relative_to(outer)?.into_iter().next()
}

/// Tabs of one side of the window. Never empty.
pub struct Tabs {
    pub items: Vec<Panel>,
    pub active: usize,
}

impl Tabs {
    pub fn new(p: Panel) -> Self {
        Self { items: vec![p], active: 0 }
    }
    pub fn current(&self) -> &Panel {
        &self.items[self.active]
    }
    pub fn current_mut(&mut self) -> &mut Panel {
        &mut self.items[self.active]
    }
    /// Behind all others or next to the current one.
    pub fn open(&mut self, p: Panel, at_end: bool) {
        self.active = if at_end { self.items.len() } else { self.active + 1 };
        self.items.insert(self.active, p);
    }
    /// All that are not locked, but one always stays.
    pub fn close_all(&mut self, but: Option<usize>) {
        for i in (0..self.items.len()).rev().filter(|i| Some(*i) != but) {
            self.close(i);
        }
    }
    pub fn close(&mut self, i: usize) -> bool {
        if self.items.len() < 2 || self.items.get(i).is_none_or(|p| p.locked) {
            return false;
        }
        self.take(i).is_some()
    }
    /// Take a tab away; the last one stays.
    pub fn take(&mut self, i: usize) -> Option<Panel> {
        if self.items.len() < 2 || i >= self.items.len() {
            return None;
        }
        let p = self.items.remove(i);
        if self.active > i || self.active == self.items.len() {
            self.active -= 1;
        }
        Some(p)
    }
    /// Put a tab to the place of another one; it stays or gets in front.
    pub fn move_to(&mut self, from: usize, to: usize) {
        if from < self.items.len() {
            let p = self.items.remove(from);
            self.active = to.min(self.items.len());
            self.items.insert(self.active, p);
        }
    }
    pub fn cycle(&mut self, back: bool) {
        let n = self.items.len();
        self.active = (self.active + if back { n - 1 } else { 1 }) % n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;
    use std::sync::Arc;

    struct Fake;
    impl Vfs for Fake {
        fn id(&self) -> String {
            "fake".into()
        }
        fn capabilities(&self) -> VfsCapabilities {
            VfsCapabilities::READ_ONLY
        }
        fn root(&self) -> VfsPath {
            VfsPath::posix("/")
        }
        fn read_dir(&self, _: &VfsPath) -> VfsResult<Vec<FileEntry>> {
            Ok(vec![])
        }
        fn symlink_metadata(&self, _: &VfsPath) -> VfsResult<FileMetadata> {
            Err(VfsError::unsupported("x"))
        }
        fn open_read(&self, _: &VfsPath, _: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
            Err(VfsError::unsupported("x"))
        }
    }

    fn entry(dir: &str, name: &str, kind: FileKind, size: u64) -> FileEntry {
        let mut m = FileMetadata::new(kind, size);
        m.hidden = name.starts_with('.');
        FileEntry::new(VfsPath::posix(dir).join(name), m)
    }

    fn panel() -> Panel {
        let mut p = Panel::new(Arc::new(Fake), VfsPath::posix("/d"));
        p.set_entries(listing(), None);
        p
    }

    fn listing() -> Vec<FileEntry> {
        vec![
            entry("/d", "b10.txt", FileKind::File, 1),
            entry("/d", "b9.txt", FileKind::File, 5),
            entry("/d", ".hid", FileKind::File, 5),
            entry("/d", "zdir", FileKind::Dir, 0),
            entry("/d", "a.rs", FileKind::File, 3),
        ]
    }

    fn names(p: &Panel) -> Vec<String> {
        p.visible().map(|e| e.display_name()).collect()
    }

    #[test]
    fn sorting_keeps_directories_first() {
        let mut p = panel();
        assert_eq!(names(&p), ["zdir", "a.rs", "b9.txt", "b10.txt"]);
        p.toggle_sort(SortKey::Name);
        assert_eq!(names(&p), ["zdir", "b10.txt", "b9.txt", "a.rs"]);
        p.toggle_sort(SortKey::Size);
        assert_eq!(names(&p), ["zdir", "b9.txt", "a.rs", "b10.txt"]);
        p.set_sort(Sort { key: SortKey::Ext, descending: true });
        assert_eq!(names(&p), ["zdir", "b9.txt", "b10.txt", "a.rs"]);
    }

    #[test]
    fn rules_of_the_settings() {
        let dir = |n: &str, s| entry("/d", n, FileKind::Dir, s);
        let file = |n: &str, s| entry("/d", n, FileKind::File, s);
        let mut p = panel();
        let mut own = file("pagefile.sys", 9);
        own.meta.attributes = Some(2 | 4);
        let mut hidden = file("only-hidden", 8);
        hidden.meta.attributes = Some(2);
        p.set_entries(
            vec![
                dir("a10", 0),
                dir("a9", 0),
                file("b10", 1),
                file("b9", 2),
                file("x.bak", 3),
                own,
                hidden,
            ],
            None,
        );
        assert_eq!(names(&p)[..4], ["a9", "a10", "b9", "b10"]);
        p.select_mask(&Mask::parse("*"), true, true);
        let mut c = crate::config::Config::default();
        c.view.natural_order = false;
        c.view.hide_system = true;
        c.view.ignore = "*.bak; a9".into();
        p.set_rules(&Arc::new(Rules::of(&c)));
        assert_eq!(names(&p), ["a10", "b10", "b9", "only-hidden"]);
        // Nothing may happen to what is out of sight.
        assert_eq!((p.selected_count(), p.targets().len()), (4, 4));

        // The sizes of directories count, unless they are to stay by name.
        let mut p = panel();
        p.set_entries(vec![dir("a", 0), dir("b", 0), dir("c", 0)], None);
        let size = |n: &str, bytes| {
            let path = VfsPath::posix(format!("/d/{n}"));
            (path, DirSize { bytes, partial: false })
        };
        p.set_dir_sizes([size("a", 1), size("b", 3), size("c", 2)]);
        p.set_sort(Sort { key: SortKey::Size, descending: true });
        assert_eq!(names(&p), ["b", "c", "a"]);
        c.view.directories_by_name = true;
        p.set_rules(&Arc::new(Rules::of(&c)));
        assert_eq!(names(&p), ["a", "b", "c"]);
        // Also in a new tab.
        assert_eq!(names(&p.duplicate()), ["a", "b", "c"]);
    }

    #[test]
    fn one_hour_is_no_difference() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let at = |s: u64| t + Duration::from_secs(s);
        assert!(an_hour_apart(t, at(3601)) && an_hour_apart(at(3598), t));
        assert!(!an_hour_apart(t, t) && !an_hour_apart(t, at(3700)) && !an_hour_apart(t, at(7200)));
        // Of the same size, what a server has cut off does not count.
        let older = |gap: u64, size| is_older((Some(t), size), (Some(at(gap)), 5), true);
        assert!(!older(1, 5) && older(1, 6) && older(3, 5) && !older(3600, 6) && !older(0, 6));
    }

    #[test]
    fn history_skips_what_is_gone() {
        let mut p = panel();
        for d in ["/a", "/b"] {
            p.navigate(Arc::new(Fake), VfsPath::posix(d), vec![]);
        }
        let back = |p: &Panel| p.history_target(false).map(|t| t.1.to_string());
        assert_eq!(back(&p.branch_off()).as_deref(), Some("/a"));
        assert_eq!(back(&p.duplicate()), None);
        p.forget_target(false);
        assert_eq!(back(&p).as_deref(), Some("/d"));
        p.navigate_history(false, listing());
        assert_eq!(p.path, VfsPath::posix("/d"));
        assert_eq!(p.history_target(true).unwrap().1, VfsPath::posix("/b"));
    }

    #[test]
    fn sorts_by_attributes_of_windows() {
        let mut p = panel();
        for (e, a) in p.entries.iter_mut().zip([3, 1, 2, 0, 2]) {
            e.meta.attributes = Some(a);
        }
        p.set_sort(Sort { key: SortKey::Attr, descending: false });
        assert_eq!(names(&p), ["zdir", "b9.txt", "a.rs", "b10.txt"]);
    }

    #[test]
    fn selection_comes_back() {
        let mut p = panel();
        p.select_mask(&Mask::parse("b*"), true, false);
        p.toggle_only_marked();
        assert!(p.only_marked());
        assert_eq!(names(&p), ["b9.txt", "b10.txt"]);
        p.clear_selection();
        assert_eq!(p.len(), 3);
        p.toggle_only_marked();
        assert_eq!((names(&p).len(), p.selected_count()), (4, 0));
        p.restore_selection();
        assert_eq!(p.selected_count(), 2);
        // Without anything marked there is nothing to show.
        p.clear_selection();
        p.toggle_only_marked();
        assert!(!p.only_marked());
    }

    #[test]
    fn marks_newer_and_missing_files() {
        let at = |s| Some(std::time::UNIX_EPOCH + Duration::from_secs(s));
        let file = |n: &str, size, time| {
            let mut e = entry("/d", n, FileKind::File, size);
            e.meta.modified = at(time);
            e
        };
        let (mut a, mut b) = (panel(), panel());
        let left = [("same", 1, 100), ("new", 1, 200), ("size", 1, 100), ("left", 1, 100)];
        let right = [("same", 1, 101), ("new", 1, 100), ("size", 2, 100), ("right", 1, 100)];
        a.set_entries(left.map(|(n, s, t)| file(n, s, t)).into(), None);
        b.set_entries(right.map(|(n, s, t)| file(n, s, t)).into(), None);
        assert_eq!(a.mark_differences(&mut b), 5);
        let marked = |p: &Panel| p.targets().iter().map(|e| e.display_name()).collect::<Vec<_>>();
        assert_eq!(marked(&a), ["left", "new", "size"]);
        assert_eq!(marked(&b), ["right", "size"]);
        b.set_entries(left.map(|(n, s, t)| file(n, s, t)).into(), None);
        assert_eq!(a.mark_differences(&mut b), 0);
        assert_eq!(a.selected_count(), 0);
        // The same name in two subdirectories.
        let below = |dirs: &[&str]| {
            let one = |d: &&str| {
                let mut e = entry(&format!("/d/{d}"), "same", FileKind::File, 1);
                e.label = Some(format!("{d}/same"));
                e
            };
            dirs.iter().map(one).collect::<Vec<_>>()
        };
        a.set_entries(below(&["x", "y"]), None);
        b.set_entries(below(&["y"]), None);
        assert_eq!(a.mark_differences(&mut b), 1);
        assert_eq!(marked(&a), ["x/same"]);
        b.set_entries(Vec::new(), None);
        assert_eq!(a.mark_differences(&mut b), 2);
    }

    #[test]
    fn cursor_and_selection_follow_files() {
        let mut p = panel();
        p.focus_name(&"b9.txt".into());
        p.toggle_row(p.cursor());
        let mut l = listing();
        l.push(entry("/d", "aa.txt", FileKind::File, 1));
        p.set_entries(l, None);
        assert_eq!(p.current().unwrap().name, "b9.txt");
        assert_eq!(p.targets().len(), 1);
        p.set_entries(vec![entry("/d", "x", FileKind::File, 1)], None);
        assert_eq!(p.selected_count(), 0);
        assert!(p.cursor() < p.len());
    }

    #[test]
    fn filter_drops_hidden_selection() {
        let mut p = panel();
        p.select_mask(&Mask::parse("*"), true, true);
        assert_eq!(p.selected_count(), 4);
        p.set_filter("*.rs");
        assert_eq!(names(&p), ["a.rs"]);
        assert_eq!(p.targets().len(), 1);
        p.set_filter("");
        assert_eq!(p.selected_count(), 1);
    }

    #[test]
    fn parent_row_is_never_a_target() {
        let mut p = panel();
        p.set_cursor(0);
        assert_eq!(p.row(0), Some(Row::Parent));
        p.toggle_row(0);
        assert!(p.targets().is_empty());
        p.invert_selection();
        assert_eq!(p.selected_count(), 4);
    }

    #[test]
    fn history_restores_focus() {
        let mut p = panel();
        let v = p.vfs.clone();
        p.navigate(v.clone(), VfsPath::posix("/d/zdir"), vec![]);
        // Going up lands on the directory we came from.
        p.navigate(v, VfsPath::posix("/d"), listing());
        assert_eq!(p.current().unwrap().name, "zdir");
        assert_eq!(p.history_target(false).unwrap().1, VfsPath::posix("/d/zdir"));
        p.navigate_history(false, vec![]);
        assert_eq!(p.path, VfsPath::posix("/d/zdir"));
        p.navigate_history(true, listing());
        assert_eq!(p.path, VfsPath::posix("/d"));
        assert!(p.history_target(true).is_none());
    }

    #[test]
    fn quick_search_and_same_ext() {
        let mut p = panel();
        assert!(p.quick_search("B", false));
        assert_eq!(p.current().unwrap().name, "b9.txt");
        assert!(!p.quick_search("nope", false));
        let at = p.cursor();
        assert!(!p.quick_search(".tx", false) && p.quick_search(".TX", true));
        assert_eq!(p.current().unwrap().split_name().1, "txt");
        p.set_cursor(at);
        p.select_same_extension(true);
        assert_eq!(p.totals(true), Totals { files: 2, dirs: 0, bytes: 6, partial: false });
    }

    #[test]
    fn totals_are_never_stale() {
        let mut p = panel();
        let steps: [fn(&mut Panel); 12] = [
            |p| p.toggle_row(2),
            |p| p.select_range(1, 4, true),
            |p| p.invert_selection(),
            |p| p.select_same_extension(true),
            |p| p.set_filter("b"),
            |p| p.set_filter(""),
            |p| p.set_show_hidden(!p.show_hidden),
            |p| p.select_range(1, 4, true),
            |p| {
                let dir = p.visible().find(|e| e.meta.is_dir()).unwrap().path.clone();
                p.set_dir_sizes([(dir, DirSize { bytes: 12_345, partial: false })])
            },
            |p| p.select_range(2, 3, false),
            |p| {
                let fewer = p.visible().skip(1).cloned().collect();
                p.set_entries(fewer, None)
            },
            |p| p.toggle_row(1),
        ];
        for (i, step) in steps.iter().enumerate() {
            let _ = (p.totals(false), p.totals(true));
            step(&mut p);
            let cached = (p.totals(false), p.totals(true));
            p.totals.take();
            assert_eq!(cached, (p.totals(false), p.totals(true)), "step {i}");
        }
    }

    /// Sizes that were asked for before do not belong to what is there now.
    #[test]
    fn measured_sizes_and_their_time() {
        let mut p = panel();
        let dir = p.visible().find(|e| e.meta.is_dir()).unwrap().clone();
        let (first, size) = (p.measure, |partial| DirSize { bytes: 5, partial });
        p.set_dir_sizes([(dir.path.clone(), size(true))]);
        assert!(p.size_of(&dir) == Some(5) && p.is_partial(&dir));
        p.set_dir_sizes([(dir.path.clone(), size(false))]);
        assert!(!p.is_partial(&dir));
        assert_eq!(p.measure, first);
        p.forget_dir_sizes();
        assert_eq!(p.size_of(&dir), None);
        assert!(p.measure != first && panel().measure != p.measure);
    }

    #[test]
    fn tabs_close() {
        let mut t = Tabs::new(panel());
        assert!(!t.close(0));
        t.open(panel(), false);
        assert_eq!(t.active, 1);
        t.cycle(false);
        assert_eq!(t.active, 0);
        t.items[1].locked = true;
        assert!(!t.close(1));
        assert!(t.close(0));
        assert_eq!(t.active, 0);
    }

    /// The entries and the archive that they are from belong together.
    #[test]
    fn a_newer_archive_comes_with_its_list() {
        let new: VfsRef = Arc::new(Fake);
        let mut p = panel();
        p.navigate(p.vfs.clone(), VfsPath::posix("/e"), listing());
        let old = p.vfs.clone();
        p.renew(&new);
        assert!(Arc::ptr_eq(&p.vfs, &old) && Arc::ptr_eq(p.newest(), &new));
        // Nothing goes back to the old one.
        assert!(Arc::ptr_eq(&p.history_target(false).unwrap().0, &new));
        p.refreshed(new.clone(), listing(), None);
        assert!(Arc::ptr_eq(&p.vfs, &new) && Arc::ptr_eq(p.newest(), &new));
        // Another one was opened while this list was on the way.
        let newer: VfsRef = Arc::new(Fake);
        p.renew(&newer);
        p.refreshed(new.clone(), listing(), None);
        assert!(Arc::ptr_eq(&p.vfs, &new) && Arc::ptr_eq(p.newest(), &newer));
    }

    #[test]
    fn a_partial_size_makes_the_sum_partial() {
        let mut p = panel();
        let dir = p.visible().find(|e| e.meta.is_dir()).unwrap().path.clone();
        assert!(!p.totals(false).partial);
        p.set_dir_sizes([(dir, DirSize { bytes: 5, partial: true })]);
        assert!(p.totals(false).partial && !p.totals(true).partial);
        p.select_range(0, 1, true);
        assert!(p.totals(true).partial);
    }
}
