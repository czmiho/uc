//! Disks: the list of them, their menus, and what happens when one is gone.

use crate::{
    commander::{Commander, Goto},
    form,
    menus::{Entry, item},
    pane::{DIVIDER, LINE, MENU_BAR},
    prelude::*,
};
use std::{path::PathBuf, sync::Arc};
use uc_core::{SpaceInfo, VfsPath, format::human_size};
use uc_io::{
    LocalVfs, Volume, VolumeKind,
    volumes::{eject, find, volumes, watch},
};

fn simple(kind: VolumeKind) -> IconName {
    match kind {
        VolumeKind::Fixed => IconName::HardDrive,
        VolumeKind::Removable => IconName::Usb,
        VolumeKind::Optical => IconName::Disc,
        VolumeKind::Network => IconName::Network,
        VolumeKind::Memory => IconName::MemoryStick,
        VolumeKind::Home => IconName::House,
    }
}

/// `USB-DISK, FAT32, 1.2 GB of 8 GB free`
fn details(v: &Volume) -> String {
    let space = v
        .space
        .map(|s| t!("free-of", free = human_size(s.free), total = human_size(s.total)))
        .unwrap_or_default();
    let all = [v.name.clone(), v.file_system.clone(), space];
    all.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
}

/// The sheet of the system; other systems than Windows have none.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn show_properties(paths: Vec<PathBuf>, security: bool, window: &mut Window, cx: &mut App) {
    #[cfg(windows)]
    if let Err(e) = uc_io::shell::show_properties(paths, security) {
        notify_error(e, window, cx);
    }
}

/// What the shell and other programs offer for the files; only on Windows.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn system_menu(paths: Vec<PathBuf>, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    #[cfg(windows)]
    {
        let [x, y] = [at.x, at.y].map(|n| (f32::from(n) * window.scale_factor()) as i32);
        if let Err(e) = uc_io::shell::system_menu(paths, x, y, report(window, cx)) {
            notify_error(e, window, cx);
        }
    }
}

impl Commander {
    /// From now on the bar follows what is plugged in.
    pub fn watch_volumes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded(1);
        watch(move || !matches!(tx.try_send(()), Err(async_channel::TrySendError::Closed(_))));
        cx.spawn_in(window, async move |this, cx| {
            while rx.recv().await.is_ok() {
                if this.update_here(cx, |a, window, cx| a.load_volumes(window, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        self.load_volumes(window, cx);
    }

    pub fn load_volumes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.volumes_asked += 1;
        let asked = self.volumes_asked;
        let work = blocking(|| Ok(volumes()));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(new) = work.await else { return };
            let _ = this.update_here(cx, |a, window, cx| {
                // A slower answer to an older question.
                if a.volumes_asked == asked {
                    a.volumes_changed(new, window, cx);
                }
            });
        })
        .detach();
    }

    fn volumes_changed(&mut self, new: Vec<Volume>, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.volumes, new);
        cx.notify();
        // Free space changes all the time.
        let plain = |all: &[Volume]| -> Vec<Volume> {
            let total = |v: &Volume| v.space.map(|s| SpaceInfo { free: 0, ..s });
            all.iter().map(|v| Volume { space: total(v), ..v.clone() }).collect()
        };
        if plain(&old) == plain(&self.volumes) {
            return;
        }
        if let Some(side) = self.volume_menu.filter(|_| self.menu.is_some()) {
            self.volume_menu(side, window, cx);
        }
        for side in 0..2 {
            let Some(dir) = self.local_dir(side) else { continue };
            let was = find(&old, &dir).map(|v| &v.path);
            if was.is_some() && was != find(&self.volumes, &dir).map(|v| &v.path) {
                // Finds out by itself that the directory is not there.
                self.refresh(side, window, cx);
            }
        }
    }

    /// The panel shows something that does not exist any more.
    pub fn go_home(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let home = std::env::home_dir().map_or_else(|| VfsPath::local("/"), VfsPath::local);
        self.go(side, Arc::new(LocalVfs), home, Goto::Normal(None), window, cx);
    }

    /// A letter in the list of volumes chooses one, as in Total Commander.
    pub fn volume_by_letter(&self, letter: &str) -> Option<Volume> {
        let letter = letter.to_lowercase();
        self.volumes.iter().find(|v| v.label.to_lowercase().starts_with(&letter)).cloned()
    }

    pub fn go_volume(
        &mut self,
        side: usize,
        v: &Volume,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go(side, Arc::new(LocalVfs), VfsPath::local(&v.path), Goto::Normal(None), window, cx);
        self.focus_side(side, window, cx);
    }

    fn eject(&mut self, v: Volume, window: &mut Window, cx: &mut Context<Self>) {
        // Nobody can stay on it.
        for side in 0..2 {
            let (mut vfs, mut path) = self.place(side);
            // An archive on it counts too.
            while let Some((v, d, _)) = vfs.leave() {
                (vfs, path) = (v, d);
            }
            if vfs.local_path(&path).is_some_and(|d| d.starts_with(&v.path)) {
                self.go_home(side, window, cx);
            }
        }
        let name = v.label.clone();
        let work = blocking(move || Ok(eject(&v)?));
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |a, window, cx| {
                match r {
                    Ok(()) => info(t!("ejected", name = name), window, cx),
                    Err(e) => {
                        form::message(t!("eject-failed", name = name), e.to_string(), window, cx)
                    }
                }
                a.load_volumes(window, cx);
            });
        })
        .detach();
    }

    pub fn map_drive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        let work = blocking(|| Ok(uc_io::shell::map_drive()?));
        #[cfg(not(windows))]
        let work = async { Err::<(), _>(uc_core::VfsError::unsupported("a drive letter")) };
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |a, window, cx| {
                if let Err(e) = r {
                    notify_error(e, window, cx);
                }
                a.load_volumes(window, cx);
            });
        })
        .detach();
    }

    /// The server wants to know who we are: Windows asks for it.
    #[cfg(windows)]
    pub fn log_in(
        &mut self,
        side: usize,
        path: VfsPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use std::path::{Component, Prefix};
        let share = path.as_local().and_then(|p| {
            if uc_core::path::is_server(p) {
                // What every server has for its own purposes.
                return Some(format!(r"{}\IPC$", p.display().to_string().trim_end_matches('\\')));
            }
            let Some(Component::Prefix(p)) = p.components().next() else { return None };
            match p.kind() {
                Prefix::UNC(server, name) => {
                    Some(format!(r"\\{}\{}", server.to_string_lossy(), name.to_string_lossy()))
                }
                Prefix::Disk(_) => uc_io::shell::share_of(&p.as_os_str().to_string_lossy()),
                _ => None,
            }
        });
        let Some(share) = share else { return };
        let work = blocking(move || Ok(uc_io::shell::log_in(&share)?));
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |a, window, cx| match r {
                Ok(true) => a.go(side, Arc::new(LocalVfs), path, Goto::Normal(None), window, cx),
                Ok(false) => {}
                Err(e) => notify_error(e, window, cx),
            });
        })
        .detach();
    }

    pub fn volume_icon(&self, v: &Volume, cx: &mut Context<Self>) -> AnyElement {
        let kind = uc_io::icons::Kind::Volume(v.kind, v.path.clone());
        let plain = || Icon::from(simple(v.kind)).size(px(14.)).flex_none().into_any_element();
        self.system_icon(kind, px(16.), plain, cx)
    }

    /// The buttons in the volume bar.
    pub fn volume_buttons(&self, side: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let here = self.local_dir(side);
        let on = here.and_then(|d| find(&self.volumes, &d)).map(|v| v.path.clone());
        let mut out = Vec::new();
        for (i, v) in self.volumes.iter().enumerate() {
            let tip = match details(v) {
                d if d.is_empty() => v.path.display().to_string(),
                d => format!("{}  {d}", v.path.display()),
            };
            let (go, menu) = (v.clone(), v.clone());
            let button = Button::new(("volume", i))
                .ghost()
                .xsmall()
                .child(h_flex().gap_1().child(self.volume_icon(v, cx)).child(v.label.clone()))
                .selected(on.as_ref() == Some(&v.path))
                .tooltip(tip)
                .on_click(cx.listener(move |a, _, w, cx| a.go_volume(side, &go, w, cx)));
            let to = VfsPath::local(&v.path);
            let button = div().id(("volume-place", i)).flex_none().child(button).on_mouse_down(
                MouseButton::Right,
                cx.listener(move |a, e: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    let entries = a.volume_entries(side, &menu);
                    a.show_menu(e.position, entries, w, cx);
                }),
            );
            let place = move |_: &Self| Some((Arc::new(LocalVfs) as uc_core::VfsRef, to.clone()));
            out.push(self.accept(button, place, cx).into_any_element());
        }
        out
    }

    fn volume_entries(&self, side: usize, v: &Volume) -> Vec<Entry> {
        let (go, gone) = (v.clone(), v.clone());
        let mut out = vec![item(t!("cmd-open"), "", false, move |a, w, cx| {
            a.go_volume(side, &go, w, cx);
        })];
        if cfg!(windows) {
            let path = v.path.clone();
            out.push(item(t!("cmd-properties"), "", false, move |_, w, cx| {
                show_properties(vec![path.clone()], false, w, cx);
            }));
        }
        if v.can_eject() {
            let text = match v.kind {
                VolumeKind::Network => t!("volume-disconnect"),
                _ => t!("volume-eject"),
            };
            out.push(Entry::Separator);
            out.push(item(text, "", false, move |a, w, cx| a.eject(gone.clone(), w, cx)));
        }
        out
    }

    /// Left edge and width of a panel.
    pub fn panel_box(&self, side: usize, window: &Window) -> (Pixels, Pixels) {
        let tree = self.tree_width(window);
        let all = window.viewport_size().width - tree - DIVIDER;
        let left = (all * self.split).round();
        if side == 0 { (tree, left) } else { (tree + left + DIVIDER, all - left) }
    }

    pub fn tree_width(&self, window: &Window) -> Pixels {
        match self.tree {
            Some(_) => (window.viewport_size().width * 0.2).clamp(px(120.), px(280.)).round(),
            None => px(0.),
        }
    }

    pub fn below_header(&self, side: usize, window: &Window) -> Point<Pixels> {
        let b = &self.config.bars;
        let lines = 1 + b.volumes as u8 + self.shows_tabs(side) as u8;
        let tools = if b.tools { self.tool_bar_height() } else { px(0.) };
        point(self.panel_box(side, window).0 + px(6.), MENU_BAR + tools + LINE * lines as f32)
    }

    /// Below the file under the cursor.
    pub fn at_cursor(&self, side: usize, window: &Window) -> Point<Pixels> {
        let s = &self.sides[side];
        let (p, row) = (s.tabs.current(), s.row());
        let top = self.below_header(side, window) + point(px(0.), LINE * 2.);
        let at = if p.brief {
            let ((rows, columns), i) = (s.grid(), p.cursor());
            let column = (i / rows).saturating_sub(s.first_column);
            let x = s.area.width / columns as f32 * column as f32;
            point(x, row * (i % rows + 1) as f32)
        } else {
            point(
                px(24.),
                row * (p.cursor() + 1) as f32 + s.scroll.0.borrow().base_handle.offset().y,
            )
        };
        top + at
    }

    pub fn volume_menu(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut entries: Vec<Entry> = Vec::new();
        for v in &self.volumes {
            let v = v.clone();
            let label = match v.path.to_string_lossy() {
                p if p.trim_end_matches('\\') == v.label => v.label.clone(),
                p => format!("{}  {p}", v.label),
            };
            entries.push(item(label, details(&v), false, move |a, w, cx| {
                a.go_volume(side, &v, w, cx);
            }));
        }
        // Open servers are places too.
        let servers: Vec<_> = self.net.open.values().cloned().collect();
        if !servers.is_empty() {
            entries.push(Entry::Separator);
        }
        for (vfs, home) in servers {
            entries.push(item(vfs.label(), "", false, move |a, w, cx| {
                a.go(side, vfs.clone(), home.clone(), Goto::Normal(None), w, cx);
                a.focus_side(side, w, cx);
            }));
        }
        entries.push(Entry::Separator);
        let places = [
            (t!("place-desktop"), dirs::desktop_dir()),
            (t!("place-documents"), dirs::document_dir()),
            (t!("place-downloads"), dirs::download_dir()),
        ];
        for (name, dir) in places {
            // Whoever wants none of them has the home directory there.
            let Some(dir) = dir.filter(|d| Some(d) != std::env::home_dir().as_ref()) else {
                continue;
            };
            entries.push(item(name, "", false, move |a, w, cx| {
                a.focus_side(side, w, cx);
                a.go_to_local(side, VfsPath::local(&dir), w, cx);
            }));
        }
        entries.push(item(t!("cmd-trash-can"), "", false, crate::trashcan::open));
        let at = self.below_header(side, window);
        self.show_menu(at, entries, window, cx);
        self.volume_menu = Some(side);
        // What is shown may be old by now.
        self.load_volumes(window, cx);
    }
}
