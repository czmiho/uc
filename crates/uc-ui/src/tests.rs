//! Whole workflows in windows without a screen: real files, real keys.

use crate::{Commander, Start, commander::Goto, prelude::*};
use core::prelude::v1::test;
use gpui_kit::{
    TestAppContext,
    base::Root,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uc_core::{VfsPath, config::Config, keymap::Command};
use uc_io::LocalVfs;

struct Fixture {
    dir: tempfile::TempDir,
    app: Entity<Commander>,
    main: AnyWindowHandle,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::with(cx, |_| {})
    }

    fn with(cx: &mut TestAppContext, prepare: impl FnOnce(&Path)) -> Self {
        Self::start(cx, |p, _| prepare(p))
    }

    fn start(cx: &mut TestAppContext, prepare: impl FnOnce(&Path, &mut Start)) -> Self {
        // Work runs in real threads.
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        for d in ["left/sub/deep", "right", "config"] {
            std::fs::create_dir_all(p.join(d)).unwrap();
        }
        for (f, text) in [
            ("a.txt", "alpha\nbeta\n"),
            ("b.txt", "bbb"),
            ("sub/deep/c.txt", "needle in hay"),
            (".hidden", ""),
        ] {
            std::fs::write(p.join("left").join(f), text).unwrap();
        }
        // There, a dot does not hide anything.
        if cfg!(windows) {
            let f = p.join("left/.hidden");
            assert!(
                std::process::Command::new("attrib").arg("+h").arg(f).status().unwrap().success()
            );
        }
        let mut start = Start {
            dir: p.join("config"),
            config: Config { language: "en-US".into(), ..Default::default() },
            config_problem: None,
            state: Default::default(),
            paths: vec![p.join("left"), p.join("right")],
        };
        prepare(p, &mut start);
        cx.update(|cx| {
            crate::init(&start.config, cx);
            cx.set_reduce_motion(true);
        });
        let mut app = None;
        let window = cx.open_window(size(px(1200.), px(760.)), |window, cx| {
            let view = cx.new(|cx| Commander::new(start, window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let mut f = Self { dir, app: app.unwrap(), main: window.into() };
        f.until(cx, "the first listing", |f, cx| {
            let ready = cx.update(|cx| f.app.read(cx).sides.iter().all(|s| !s.loading));
            ready && f.names(0, cx).len() == 3
        });
        f
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn read(&self, p: &str) -> String {
        std::fs::read_to_string(self.path(p)).unwrap_or_default()
    }

    /// Let threads, timers and the UI go on until something becomes true.
    #[track_caller]
    fn until(
        &mut self,
        cx: &mut TestAppContext,
        what: &str,
        mut f: impl FnMut(&Self, &mut TestAppContext) -> bool,
    ) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            if f(self, cx) {
                return;
            }
            if Instant::now() > end {
                let state = (self.names(0, cx), self.names(1, cx), cx.windows().len());
                let main = self.main;
                let more = cx.update_window(main, |_, w, cx| {
                    let a = self.app.read(cx);
                    let clip = a.clip.is_some();
                    let read = [0, 1].map(|i| a.sides[i].is_read());
                    (a.active, a.jobs.active(), clip, read, w.has_active_dialog(cx))
                });
                let notes = self.notes(cx);
                panic!(
                    "timed out waiting for {what}; left, right, windows: {state:?}; \
                     side, jobs, clip, read, dialog: {more:?}, {notes:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Without unfinished files, which are not hidden on Windows.
    fn names(&self, side: usize, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            let names = self.app.read(cx).panel(side).visible().map(|e| e.display_name());
            names.filter(|n| !n.starts_with(uc_core::vfs::TEMP_PREFIX)).collect()
        })
    }

    fn keys(&self, window: AnyWindowHandle, keys: &str, cx: &mut TestAppContext) {
        for k in keys.split(' ') {
            cx.update_window(window, |_, w, cx| {
                w.render_frame(cx);
                w.press(k, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    }

    fn typed(&self, window: AnyWindowHandle, text: &str, cx: &mut TestAppContext) {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            w.input(text, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn click(
        &self,
        window: AnyWindowHandle,
        id: impl Into<gpui::ElementId>,
        cx: &mut TestAppContext,
    ) {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            w.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn has(
        &self,
        window: AnyWindowHandle,
        id: impl Into<gpui::ElementId>,
        cx: &mut TestAppContext,
    ) -> bool {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            w.try_find(id).is_some()
        })
        .unwrap()
    }

    /// What the open dialog says.
    fn notes(&self, cx: &mut TestAppContext) -> String {
        self.said(self.main, Role::Paragraph, cx)
    }

    fn said(&self, window: AnyWindowHandle, role: Role, cx: &mut TestAppContext) -> String {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            let notes = w.find_all_by_role(role);
            notes.iter().filter_map(|n| n.label()).collect::<Vec<_>>().join("\n")
        })
        .unwrap()
    }

    fn run(&self, c: Command, cx: &mut TestAppContext) {
        cx.update_window(self.main, |_, w, cx| self.app.update(cx, |a, cx| a.run(c, w, cx)))
            .unwrap();
        cx.run_until_parked();
    }

    fn focus(&self, side: usize, name: &str, cx: &mut TestAppContext) {
        cx.update_window(self.main, |_, w, cx| {
            self.app.update(cx, |a, cx| {
                a.focus_side(side, w, cx);
                assert!(a.panel_mut(side).focus_name(&name.into()), "no {name}");
                a.cursor_moved(w, cx);
            })
        })
        .unwrap();
    }

    /// Where a file is drawn.
    fn row(&self, side: usize, name: &str, cx: &mut TestAppContext) -> Point<Pixels> {
        let i = self.names(side, cx).iter().position(|x| x == name).unwrap() + 1;
        let width = cx.update_window(self.main, |_, w, _| w.viewport_size().width).unwrap();
        point(width * (0.5 * side as f32) + px(100.), px(153. + 20. * i as f32))
    }

    fn drag(&self, from: Point<Pixels>, to: Point<Pixels>, cx: &mut TestAppContext) {
        cx.update_window(self.main, |_, w, cx| {
            w.render_frame(cx);
            w.pointer_down(from, MouseButton::Left, cx);
            for at in [from + point(px(6.), px(0.)), from + point(px(9.), px(0.)), to, to] {
                w.pointer_move(at, Some(MouseButton::Left), cx);
                w.render_frame(cx);
            }
            w.pointer_up(to, MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn focus_side(&self, side: usize, cx: &mut TestAppContext) {
        cx.update_window(self.main, |_, w, cx| {
            self.app.update(cx, |a, cx| a.focus_side(side, w, cx))
        })
        .unwrap();
    }

    fn go(&mut self, side: usize, p: &str, cx: &mut TestAppContext) {
        let to = VfsPath::local(self.path(p));
        cx.update_window(self.main, |_, w, cx| {
            self.app.update(cx, |a, cx| {
                let vfs = a.place(side).0;
                a.go(side, vfs, to.clone(), Goto::Normal(None), w, cx);
            })
        })
        .unwrap();
        self.until(cx, "the directory", |f, cx| {
            cx.update(|cx| {
                let a = f.app.read(cx);
                !a.sides[side].loading && a.place(side).1 == to
            })
        });
    }

    /// The window a command has opened.
    fn tool(&mut self, cx: &mut TestAppContext) -> AnyWindowHandle {
        let main = self.main;
        self.until(cx, "the window", |_, cx| cx.windows().len() > 1);
        cx.windows().into_iter().find(|w| *w != main).unwrap()
    }
}

#[gpui_kit::test]
fn moves_around_and_marks(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    assert_eq!(f.names(0, cx), ["sub", "a.txt", "b.txt"]);
    f.run(Command::ToggleHidden, cx);
    assert_eq!(f.names(0, cx).len(), 4);
    f.run(Command::ToggleHidden, cx);
    // Into the directory and back, the cursor returns to it.
    f.keys(main, "down enter", cx);
    f.until(cx, "sub", |f, cx| f.names(0, cx) == ["deep"]);
    f.keys(main, "backspace", cx);
    f.until(cx, "left", |f, cx| f.names(0, cx).len() == 3);
    let current = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).here().current().map(|e| e.display_name()))
    };
    assert_eq!(current(&f, cx).as_deref(), Some("sub"));
    f.keys(main, "down insert insert", cx);
    assert_eq!(cx.update(|cx| f.app.read(cx).here().selected_count()), 2);
    f.keys(main, "tab", cx);
    assert_eq!(cx.update(|cx| f.app.read(cx).active), 1);
}

/// More than one level may be gone at once.
#[gpui_kit::test]
fn copies_cuts_and_pastes(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    // Two files and what is in a directory, into the other panel.
    f.focus(0, "sub", cx);
    f.keys(f.main, "insert insert secondary-c tab secondary-v", cx);
    f.until(cx, "the pasted copies", |f, cx| f.names(1, cx).len() == 2);
    assert_eq!(f.read("right/sub/deep/c.txt"), "needle in hay");
    // Next to the original it gets another name.
    f.focus(0, "b.txt", cx);
    f.run(Command::UnselectAll, cx);
    f.keys(f.main, "secondary-c secondary-v", cx);
    f.until(cx, "a second copy", |f, cx| f.names(0, cx).len() == 4);
    // What was cut goes away, but only once it has another place.
    f.focus(0, "b.txt", cx);
    f.keys(f.main, "secondary-x secondary-v", cx);
    f.keys(f.main, "tab secondary-v", cx);
    f.until(cx, "the moved file", |f, _| {
        f.read("right/b.txt") == "bbb" && !f.path("left/b.txt").exists()
    });
    f.until(cx, "the end of it", |f, cx| cx.update(|cx| f.app.read(cx).clip.is_none()));
    // Out of an archive and into one.
    packed(&f, "left/sub/deep", "right/p.zip", uc_archive::ArchiveKind::Zip);
    f.run(Command::Refresh, cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx).contains(&"p.zip".into()));
    f.focus(1, "b.txt", cx);
    f.keys(f.main, "secondary-c", cx);
    f.focus(1, "p.zip", cx);
    f.keys(f.main, "enter", cx);
    f.until(cx, "inside", |f, cx| f.names(1, cx) == ["c.txt"]);
    f.keys(f.main, "secondary-v", cx);
    f.until(cx, "the packed file", |f, cx| f.names(1, cx).len() == 2);
    std::fs::create_dir(f.path("left/new")).unwrap();
    f.focus(1, "b.txt", cx);
    f.keys(f.main, "secondary-c", cx);
    f.go(0, "left/new", cx);
    f.keys(f.main, "tab secondary-v", cx);
    f.until(cx, "the unpacked file", |f, _| f.read("left/new/b.txt") == "bbb");
    // A second copy inside of the archive, also of a directory.
    f.go(0, "left", cx);
    f.focus(0, "new", cx);
    f.keys(f.main, "secondary-c tab secondary-v", cx);
    f.until(cx, "the packed directory", |f, cx| f.names(1, cx).contains(&"new".into()));
    f.focus(1, "new", cx);
    f.keys(f.main, "secondary-c secondary-v", cx);
    f.until(cx, "the second one", |f, cx| f.names(1, cx).contains(&"new (2)".into()));
}

/// A directory next to itself, and files of one name from several directories.
#[gpui_kit::test]
fn copies_what_has_the_same_name(cx: &mut TestAppContext) {
    use crate::pane::DraggedFiles;
    let mut f = Fixture::with(cx, |p| {
        std::fs::create_dir_all(p.join("both/one")).unwrap();
        std::fs::create_dir_all(p.join("both/two")).unwrap();
        std::fs::write(p.join("both/one/same"), "1").unwrap();
        std::fs::write(p.join("both/two/same"), "2").unwrap();
    });
    f.focus(0, "sub", cx);
    f.keys(f.main, "secondary-c secondary-v", cx);
    f.until(cx, "the second directory", |f, cx| f.names(0, cx).contains(&"sub (2)".into()));
    f.until(cx, "what is in it", |f, _| f.path("left/sub (2)/deep/c.txt").exists());
    assert_eq!(f.read("left/sub (2)/deep/c.txt"), "needle in hay");

    packed(&f, "both", "right/p.zip", uc_archive::ArchiveKind::Zip);
    f.focus_side(1, cx);
    f.run(Command::Refresh, cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx).contains(&"p.zip".into()));
    f.focus(1, "p.zip", cx);
    f.keys(f.main, "enter", cx);
    f.until(cx, "inside", |f, cx| f.names(1, cx) == ["one", "two"]);
    f.run(Command::BranchView, cx);
    f.until(cx, "all files", |f, cx| f.names(1, cx).iter().all(|n| n.ends_with("same")));
    f.run(Command::SelectAll, cx);
    f.keys(f.main, "secondary-c", cx);
    let taken: std::rc::Rc<std::cell::OnceCell<_>> = Default::default();
    let given = |f: &Fixture, cx: &mut TestAppContext| {
        let (taken, label) = (taken.clone(), String::new());
        let d = DraggedFiles { side: 1, label, single: None, taken };
        cx.update(|cx| d.local(f.app.read(cx)))
    };
    f.until(cx, "the copies", |f, cx| given(f, cx).is_some());
    let texts = |f: &Fixture, cx: &mut TestAppContext| {
        let l = given(f, cx).unwrap();
        l.iter().map(|p| std::fs::read_to_string(&p.0).unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(texts(&f, cx), ["1", "2"]);
    // What the mouse has taken stays the same.
    f.run(Command::UnselectAll, cx);
    assert_eq!(texts(&f, cx), ["1", "2"]);
}

#[gpui_kit::test]
fn new_files_links_and_marking_by_keys(cx: &mut TestAppContext) {
    let mut f = Fixture::start(cx, |p, s| {
        // An editor that only leaves a trace.
        s.config.editor = format!("sh -c \"cp $0 {}\"", p.join("right").display());
        for i in 0..50 {
            std::fs::write(p.join(format!("right/{i:02}")), "").unwrap();
        }
    });
    f.focus(1, "00", cx);
    f.keys(f.main, "shift-end", cx);
    let marked = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(1).selected_count())
    };
    assert_eq!(marked(&f, cx), 50);
    f.keys(f.main, "shift-home", cx);
    assert_eq!(marked(&f, cx), 0);
    f.keys(f.main, "down shift-pagedown", cx);
    let n = marked(&f, cx);
    f.keys(f.main, "shift-pagedown", cx);
    assert!(n > 5 && marked(&f, cx) > n);

    f.focus(0, "a.txt", cx);
    f.keys(f.main, "shift-f5", cx);
    f.typed(f.main, "z.txt", cx);
    f.keys(f.main, "enter", cx);
    f.until(cx, "a copy in place", |f, cx| f.names(0, cx).contains(&"z.txt".into()));
    f.focus(0, "sub", cx);
    f.keys(f.main, "secondary-up", cx);
    f.until(cx, "a tab with the directory", |f, cx| f.names(0, cx) == ["deep"]);
    f.run(Command::CloseTab, cx);
    f.until(cx, "the first tab", |f, cx| f.names(0, cx).len() == 4);
    f.keys(f.main, "shift-f10", cx);
    assert!(cx.update(|cx| f.app.read(cx).menu.is_some()));
    f.keys(f.main, "escape", cx);
    if cfg!(unix) {
        f.focus(0, "a.txt", cx);
        f.keys(f.main, "shift-f4", cx);
        f.typed(f.main, "n.txt", cx);
        f.keys(f.main, "enter", cx);
        f.until(cx, "the editor", |f, _| f.path("right/n.txt").exists());
        assert!(f.path("left/n.txt").exists());
        f.focus(0, "sub", cx);
        f.run(Command::CreateLink, cx);
        f.keys(f.main, "enter", cx);
        f.until(cx, "the link", |f, _| {
            std::fs::read_link(f.path("right/sub")).is_ok_and(|t| t == f.path("left/sub"))
        });
    }
}

#[gpui_kit::test]
fn follows_other_programs(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.focus(0, "b.txt", cx);
    // Watching starts a moment after the directory was read, so more files come.
    let mut n = 0;
    f.until(cx, "the new file", |f, cx| {
        n += 1;
        std::fs::write(f.path(&format!("left/a{n}")), "").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        f.names(0, cx).contains(&"a1".into())
    });
    let under = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(0).current().map(|e| e.display_name()))
    };
    assert_eq!(under(&f, cx).as_deref(), Some("b.txt"));
    // Not while a name is being typed.
    f.keys(f.main, "shift-f6", cx);
    std::fs::remove_file(f.path("left/a.txt")).unwrap();
    let start = Instant::now();
    f.until(cx, "some time", |_, _| start.elapsed() > Duration::from_millis(500));
    assert!(f.names(0, cx).contains(&"a.txt".into()));
    f.keys(f.main, "escape", cx);
    f.until(cx, "the end of it", |f, cx| !f.names(0, cx).contains(&"a.txt".into()));
}

#[gpui_kit::test]
fn marks_by_lists_and_goes_along(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let marked = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let l = f.app.read(cx).panel(0).targets();
            l.iter().map(|e| e.display_name()).collect::<Vec<_>>()
        })
    };
    f.focus(0, "sub", cx);
    let text = "\"a.txt\"\r\n/somewhere/b.txt\nmissing\n";
    cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
    f.run(Command::SelectionFromClip, cx);
    assert_eq!(marked(&f, cx), ["a.txt", "b.txt"]);
    f.run(Command::NextMarked, cx);
    f.run(Command::NextMarked, cx);
    f.run(Command::PrevMarked, cx);
    let under = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(0).current().map(|e| e.display_name()))
    };
    assert_eq!(under(&f, cx).as_deref(), Some("a.txt"));
    f.run(Command::UnselectSameExt, cx);
    f.run(Command::SelectDirs, cx);
    assert_eq!(marked(&f, cx), ["sub"]);
    f.run(Command::SelectSameName, cx);
    assert_eq!(marked(&f, cx), ["sub", "a.txt"]);

    // Only what is marked with its subdirectories.
    f.run(Command::SelectDirs, cx);
    f.run(Command::BranchMarked, cx);
    f.until(cx, "the branch", |f, cx| {
        let l = f.names(0, cx);
        !l.is_empty() && l.iter().all(|n| n.starts_with("sub/"))
    });
    f.run(Command::BranchMarked, cx);
    f.until(cx, "the directory", |f, cx| f.names(0, cx).contains(&"a.txt".into()));

    // The other panel goes the same way as long as it can.
    std::fs::create_dir_all(f.path("right/sub")).unwrap();
    f.run(Command::SyncBrowsing, cx);
    f.go(0, "left/sub", cx);
    let at = |f: &Fixture, side: usize, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).place(side).1.file_name().unwrap())
    };
    f.until(cx, "both", |f, cx| at(f, 1, cx) == "sub");
    f.go(0, "left/sub/deep", cx);
    f.until(cx, "the end of it", |f, cx| cx.update(|cx| !f.app.read(cx).together));
    assert_eq!(at(&f, 1, cx), "sub");
}

#[gpui_kit::test]
fn tabs_are_locked_and_closed(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.focus(0, "a.txt", cx);
    cx.update(|cx| {
        f.app.update(cx, |a, _| {
            let p = a.sides[0].tabs.current_mut();
            (p.locked, p.home) = (true, Some((p.vfs.clone(), p.path.clone())));
        })
    });
    let tabs = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).sides[0].tabs.items.len())
    };
    // Directories may change in it, and it finds its way back.
    f.go(0, "left/sub", cx);
    assert_eq!(tabs(&f, cx), 1);
    cx.update_window(f.main, |_, w, cx| f.app.update(cx, |a, cx| a.tab_home(0, 0, w, cx))).unwrap();
    f.until(cx, "the way back", |f, cx| f.names(0, cx).contains(&"a.txt".into()));
    f.run(Command::NewTab, cx);
    f.run(Command::NewTab, cx);
    assert_eq!(tabs(&f, cx), 3);
    f.run(Command::TabList, cx);
    assert!(cx.update(|cx| f.app.read(cx).menu.is_some()));
    f.keys(f.main, "escape", cx);
    f.run(Command::CloseAllTabs, cx);
    assert_eq!(tabs(&f, cx), 1);
}

#[gpui_kit::test]
fn columns_tree_and_thumbnails(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    // The line between size and date to the left: size is narrower, date wider.
    let line = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update_window(f.main, |_, w, cx| {
            w.render_frame(cx);
            let c = f.app.read(cx).columns();
            let (x, width) = f.app.read(cx).panel_box(0, w);
            let right = x + width - px(5.);
            (right - c[3] - c[2] + px(1.), c.map(f32::from))
        })
        .unwrap()
    };
    let (x, before) = line(&f, cx);
    let y = f.row(0, "sub", cx).y - px(40.);
    f.drag(point(x, y), point(x - px(30.), y), cx);
    let (_, after) = line(&f, cx);
    assert_eq!(after, [before[0], before[1] - 30., before[2] + 30., before[3]]);

    // The tree is where the panel is, and the panels leave room for it.
    f.run(Command::TreePanel, cx);
    f.until(cx, "the tree", |f, cx| f.has(main, "tree-panel", cx));
    let at = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).tree.as_ref().unwrap().read(cx).here())
    };
    let left = VfsPath::local(f.path("left"));
    f.until(cx, "the directory", |f, cx| at(f, cx) == Some(left.clone()));
    f.go(0, "left/sub", cx);
    f.until(cx, "the next one", |f, cx| at(f, cx) == Some(left.join("sub")));
    let x = cx.update_window(main, |_, w, cx| f.app.read(cx).panel_box(0, w).0).unwrap();
    assert!(x > px(100.));
    f.run(Command::TreePanel, cx);

    // Pictures of images; what is none has its icon.
    f.go(0, "left", cx);
    image::RgbaImage::from_pixel(600, 300, image::Rgba([1, 2, 3, 255]))
        .save(f.path("left/p.png"))
        .unwrap();
    std::fs::write(f.path("left/bad.png"), "none").unwrap();
    f.run(Command::ViewThumbs, cx);
    f.run(Command::Refresh, cx);
    f.until(cx, "the pictures", |f, cx| {
        cx.update_window(main, |_, w, cx| w.render_frame(cx)).unwrap();
        cx.update(|cx| f.app.read(cx).thumbs.count()) == (1, 2)
    });
    f.run(Command::ViewFull, cx);
}

/// Asked to go in, the program does not start another one instead.
#[gpui_kit::test]
fn what_is_no_archive_is_not_opened_elsewhere(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| std::fs::write(p.join("right/x.zip"), "no zip").unwrap());
    for (n, (side, name)) in [(0, "a.txt"), (1, "x.zip")].into_iter().enumerate() {
        f.focus(side, name, cx);
        f.keys(f.main, "secondary-pagedown", cx);
        f.until(cx, "an error", |f, cx| {
            cx.update_window(f.main, |_, w, cx| w.notifications(cx).len()).unwrap() == n + 1
        });
    }
}

/// The tree beside the panels knows what happens to directories, and the quick
/// view what happens to its file.
#[gpui_kit::test]
fn tree_and_quick_view_follow_changes(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.run(Command::TreePanel, cx);
    let left = VfsPath::local(f.path("left"));
    let shown = |f: &Fixture, name: &str, cx: &mut TestAppContext| {
        let p = left.join(name);
        cx.update(|cx| f.app.read(cx).tree.as_ref().unwrap().read(cx).shows(&p))
    };
    f.until(cx, "the tree", |f, cx| shown(f, "sub", cx));
    std::fs::create_dir(f.path("left/new")).unwrap();
    std::fs::create_dir(f.path("left/.secret")).unwrap();
    f.run(Command::Refresh, cx);
    f.until(cx, "the new directory", |f, cx| shown(f, "new", cx));
    std::fs::remove_dir(f.path("left/new")).unwrap();
    f.run(Command::Refresh, cx);
    f.until(cx, "no directory", |f, cx| !shown(f, "new", cx));
    if !cfg!(windows) {
        assert!(!shown(&f, ".secret", cx));
        f.run(Command::ToggleHidden, cx);
        f.until(cx, "the hidden one", |f, cx| shown(f, ".secret", cx));
        f.run(Command::ToggleHidden, cx);
    }
    f.run(Command::TreePanel, cx);

    f.focus(0, "a.txt", cx);
    f.run(Command::QuickView, cx);
    let size = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).quick_view.as_ref().unwrap().read(cx).size())
    };
    f.until(cx, "the file", |f, cx| size(f, cx) == Some(11));
    std::fs::write(f.path("left/a.txt"), "changed by others").unwrap();
    cx.update_window(f.main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            let (v, p) = a.place(0);
            a.go(0, v, p, Goto::Quiet, w, cx);
        })
    })
    .unwrap();
    f.until(cx, "the new content", |f, cx| size(f, cx) == Some(17));
}

#[gpui_kit::test]
fn pictures_are_zoomed_and_turned(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    image::RgbaImage::from_pixel(3000, 200, image::Rgba([1, 2, 3, 255]))
        .save(f.path("left/p.png"))
        .unwrap();
    f.run(Command::Refresh, cx);
    f.until(cx, "the file", |f, cx| f.names(0, cx).contains(&"p.png".into()));
    f.focus(0, "p.png", cx);
    f.run(Command::View, cx);
    let w = f.tool(cx);
    let status = |f: &Fixture, cx: &mut TestAppContext| f.said(w, Role::Status, cx);
    f.until(cx, "the picture", |f, cx| status(f, cx).contains("3000 × 200"));
    f.keys(w, "0", cx);
    assert!(status(&f, cx).ends_with("100 %"), "{}", status(&f, cx));
    f.keys(w, "r", cx);
    assert!(status(&f, cx).contains("200 × 3000"), "{}", status(&f, cx));
    f.keys(w, "down l f", cx);
    let now = status(&f, cx);
    assert!(now.contains("3000 × 200") && !now.contains("100 %"), "{now}");
}

#[gpui_kit::test]
fn favourites_are_put_in_order(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    let place = cx.update(|cx| f.app.read(cx).hot_place(0)).unwrap();
    assert_eq!((place.name.as_str(), &place.server), ("left", &None));
    let other = uc_core::config::HotDir { name: "other".into(), ..place.clone() };
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            a.config.hotlist = vec![place, other];
            crate::hotlist::edit(a, w, cx);
        })
    })
    .unwrap();
    f.until(cx, "the editor", |f, cx| f.has(main, "hot-down", cx));
    f.click(main, "hot-down", cx);
    let names = |f: &Fixture, cx: &mut TestAppContext| {
        let list = |cx: &mut App| f.app.read(cx).config.hotlist.clone();
        cx.update(list).into_iter().map(|h| h.name).collect::<Vec<_>>()
    };
    assert_eq!(names(&f, cx), ["left", "other"]);
    f.click(main, "ok", cx);
    f.until(cx, "the new order", |f, cx| names(f, cx) == ["other", "left"]);

    // On a server that is not in the list any more nothing is opened.
    let gone = uc_core::config::HotDir {
        name: "x".into(),
        path: "/x".into(),
        server: Some([String::new(), "gone".into()]),
    };
    cx.update(|cx| {
        assert_eq!(crate::hotlist::shown(&gone), "gone: /x");
        assert!(f.app.read(cx).net.open_for("", "gone").is_none());
    });
}

#[gpui_kit::test]
fn the_line_between_the_panels_moves(cx: &mut TestAppContext) {
    let f = Fixture::new(cx);
    let widths = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update_window(f.main, |_, w, cx| {
            w.render_frame(cx);
            [0, 1].map(|i| f32::from(f.app.read(cx).panel_box(i, w).1))
        })
        .unwrap()
    };
    assert_eq!(widths(&f, cx), [598., 598.]);
    f.drag(point(px(600.), px(400.)), point(px(300.), px(400.)), cx);
    let [a, b] = widths(&f, cx);
    assert!((a - 298.).abs() < 2. && a + b == 1196., "{a} {b}");
    cx.update_window(f.main, |_, w, cx| {
        let at = point(px(a + 2.), px(400.));
        for count in [1, 2] {
            let e = MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: count,
                first_mouse: false,
            };
            w.dispatch_event(PlatformInput::MouseDown(e), cx);
            w.pointer_up(at, MouseButton::Left, cx);
        }
    })
    .unwrap();
    assert_eq!(widths(&f, cx), [598., 598.]);
}

/// The tab in front is in sight, however many there are.
#[gpui_kit::test]
fn many_tabs_scroll(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    for _ in 0..40 {
        f.run(Command::NewTab, cx);
    }
    let seen = |f: &Fixture, i: usize, cx: &mut TestAppContext| {
        cx.update_window(f.main, |_, w, cx| w.render_frame(cx)).unwrap();
        cx.update(|cx| {
            let s = &f.app.read(cx).sides[0];
            let (row, tab) = (s.tab_scroll.bounds(), s.tab_scroll.bounds_for_item(i));
            let tab = tab.unwrap() + s.tab_scroll.offset();
            assert!(row.right() < px(585.), "no room for the button: {row:?}");
            tab.left() >= row.left() - px(1.) && tab.right() <= row.right() + px(1.)
        })
    };
    f.until(cx, "the last tab in sight", |f, cx| seen(f, 40, cx));
    assert!(!seen(&f, 0, cx));
    f.run(Command::NextTab, cx);
    f.until(cx, "the first tab in sight", |f, cx| seen(f, 0, cx));
}

#[gpui_kit::test]
fn a_panel_leaves_a_deleted_tree(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        std::fs::create_dir_all(p.join("right/one/two/three")).unwrap();
        std::fs::write(p.join("right/one/two/three/f"), "").unwrap();
    });
    f.go(1, "right/one/two/three", cx);
    f.until(cx, "the directory", |f, cx| f.names(1, cx) == ["f"]);
    std::fs::remove_dir_all(f.path("right/one")).unwrap();
    std::fs::write(f.path("right/here"), "").unwrap();
    f.focus_side(1, cx);
    f.run(Command::Refresh, cx);
    f.until(cx, "the nearest directory", |f, cx| f.names(1, cx) == ["here"]);
}

#[gpui_kit::test]
fn copies_and_asks_before_overwriting(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "a.txt", cx);
    f.keys(main, "f5", cx);
    assert!(f.has(main, "to", cx));
    f.keys(main, "enter", cx);
    f.until(cx, "the copy", |f, cx| f.names(1, cx) == ["a.txt"]);
    assert_eq!(f.read("right/a.txt"), "alpha\nbeta\n");

    std::fs::write(f.path("right/a.txt"), "other").unwrap();
    f.keys(main, "f5 enter", cx);
    f.until(cx, "the question", |f, cx| f.has(main, "overwrite", cx));
    // Longer than it takes until the progress dialog appears: it must not
    // cover the question.
    let start = Instant::now();
    f.until(cx, "some time", |_, _| start.elapsed() > Duration::from_millis(700));
    // Comparing leaves the question open.
    f.click(main, "compare", cx);
    f.tool(cx);
    f.click(main, "rename", cx);
    f.until(cx, "the second copy", |f, cx| f.names(1, cx).len() == 2);
    assert_eq!(
        (f.read("right/a.txt").as_str(), f.read("right/a (2).txt").as_str()),
        ("other", "alpha\nbeta\n")
    );

    // A name without a directory makes a copy next to the original.
    f.keys(main, "f5 secondary-a", cx);
    f.typed(main, "copy.txt", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the copy next to it", |f, cx| f.names(0, cx).contains(&"copy.txt".into()));
    assert_eq!(f.read("left/copy.txt"), "alpha\nbeta\n");
}

#[gpui_kit::test]
fn copies_only_one_type_of_files(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    std::fs::write(f.path("left/sub/x.bin"), "x").unwrap();
    f.keys(main, "secondary-a f5", cx);
    assert!(!f.has(main, "verify", cx));
    f.click(main, "more", cx);
    assert!(f.has(main, "verify", cx));
    f.click(main, "only", cx);
    f.keys(main, "secondary-a", cx);
    f.typed(main, "c.*", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the copy", |f, cx| f.names(1, cx) == ["sub"]);
    assert!(f.path("right/sub/deep/c.txt").exists() && !f.path("right/sub/x.bin").exists());
    assert_eq!(cx.update(|cx| f.app.read(cx).earlier("copy-only")), ["c.*"]);
}

#[gpui_kit::test]
fn creates_moves_and_deletes(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.keys(main, "f7 secondary-a", cx);
    f.typed(main, "x/y", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the directory", |f, cx| f.names(0, cx).contains(&"x".into()));
    assert!(f.path("left/x/y").is_dir());
    f.focus(0, "sub", cx);
    f.keys(main, "f6 enter", cx);
    f.until(cx, "the move", |f, cx| {
        f.names(1, cx) == ["sub"] && !f.names(0, cx).contains(&"sub".into())
    });
    assert_eq!(f.read("right/sub/deep/c.txt"), "needle in hay");
    f.focus(1, "sub", cx);
    f.run(Command::DeletePermanent, cx);
    assert!(f.path("right/sub").exists(), "asks first");
    f.click(main, "ok", cx);
    f.until(cx, "the deletion", |f, cx| f.names(1, cx).is_empty());
    assert!(!f.path("right/sub").exists());
}

/// This computer, with a trash made of a directory. `deep` has none, like some
/// network disks.
struct SomeTrash(PathBuf);

impl uc_core::Vfs for SomeTrash {
    fn id(&self) -> String {
        LocalVfs.id()
    }
    fn capabilities(&self) -> uc_core::VfsCapabilities {
        uc_core::VfsCapabilities { trash: true, ..LocalVfs.capabilities() }
    }
    fn root(&self) -> VfsPath {
        LocalVfs.root()
    }
    fn read_dir(&self, p: &VfsPath) -> uc_core::VfsResult<Vec<uc_core::FileEntry>> {
        LocalVfs.read_dir(p)
    }
    fn symlink_metadata(&self, p: &VfsPath) -> uc_core::VfsResult<uc_core::FileMetadata> {
        LocalVfs.symlink_metadata(p)
    }
    fn open_read(&self, p: &VfsPath, at: u64) -> uc_core::VfsResult<Box<dyn std::io::Read + Send>> {
        LocalVfs.open_read(p, at)
    }
    fn remove_file(&self, p: &VfsPath) -> uc_core::VfsResult<()> {
        LocalVfs.remove_file(p)
    }
    fn has_trash(&self, p: &VfsPath) -> bool {
        p.file_name().is_none_or(|n| n != "deep")
    }
    fn trash(&self, p: &VfsPath) -> uc_core::VfsResult<()> {
        let to = self.0.join(p.file_name().unwrap());
        Ok(std::fs::rename(p.as_local().unwrap(), to)?)
    }
}

/// Files must not be lost for good by a key that usually only throws them away.
#[gpui_kit::test]
fn asks_where_there_is_no_trash(cx: &mut TestAppContext) {
    let mut f = Fixture::start(cx, |_, start| {
        start.config.confirm_delete = uc_core::config::Confirm::Never
    });
    let main = f.main;
    cx.update(|cx| {
        f.app.update(cx, |a, _| {
            a.panel_mut(0).vfs = std::sync::Arc::new(SomeTrash(f.path("right")));
        })
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::Delete, cx);
    f.until(cx, "the trash", |f, _| f.path("right/a.txt").exists());
    assert!(!f.path("left/a.txt").exists());
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));

    f.go(0, "left/sub/deep", cx);
    let file = "left/sub/deep/c.txt";
    f.focus(0, "c.txt", cx);
    f.run(Command::Delete, cx);
    assert!(f.has(main, "ok", cx) && f.path(file).exists());
    f.keys(main, "escape", cx);
    assert!(!f.has(main, "ok", cx) && f.path(file).exists());
    f.run(Command::Delete, cx);
    f.click(main, "ok", cx);
    f.until(cx, "the deletion", |f, _| !f.path(file).exists());
    assert!(!f.path("right/c.txt").exists());
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));

    // Results of a search from both places: one of them is enough to ask.
    std::fs::write(f.path(file), "again").unwrap();
    let vfs: uc_core::VfsRef = std::sync::Arc::new(SomeTrash(f.path("right")));
    let entry = |p: &str| {
        let p = VfsPath::local(f.path(p));
        uc_core::FileEntry::new(p.clone(), vfs.symlink_metadata(&p).unwrap())
    };
    let files = vec![entry("left/b.txt"), entry(file)];
    let origin = VfsPath::local(f.path("left"));
    let list = uc_search::ListVfs::new(vfs.clone(), "found".into(), origin, files);
    let list: uc_core::VfsRef = std::sync::Arc::new(list);
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| a.go(0, list, VfsPath::posix("/"), Goto::Normal(None), w, cx))
    })
    .unwrap();
    f.until(cx, "the list", |f, cx| f.names(0, cx).len() == 2 && f.names(0, cx)[0] != "a.txt");
    f.run(Command::SelectAll, cx);
    f.run(Command::Delete, cx);
    assert!(f.has(main, "ok", cx));
    f.keys(main, "escape", cx);
    assert_eq!((f.read("left/b.txt"), f.read(file)), ("bbb".into(), "again".into()));
    assert!(!f.path("right/b.txt").exists() && !f.path("right/c.txt").exists());
}

/// Pack directories and files of the fixture without the dialog.
fn packed(f: &Fixture, from: &str, to: &str, kind: uc_archive::ArchiveKind) {
    let v: uc_core::VfsRef = std::sync::Arc::new(LocalVfs);
    let items = v.read_dir(&VfsPath::local(f.path(from))).unwrap();
    let ctx = uc_ops::JobCtx::detached(|_| uc_ops::Answer::Cancel);
    let to = VfsPath::local(f.path(to));
    uc_archive::pack(&ctx, &v, items, &v, &to, kind, &Default::default()).unwrap();
}

#[gpui_kit::test]
fn works_inside_a_zip(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    // Enter would open a document in its program.
    packed(&f, "left/sub", "right/x.docx", uc_archive::ArchiveKind::Zip);
    f.focus_side(1, cx);
    f.run(Command::Refresh, cx);
    f.until(cx, "the document", |f, cx| f.names(1, cx) == ["x.docx"]);
    f.focus(1, "x.docx", cx);
    f.keys(main, "secondary-pagedown", cx);
    f.until(cx, "its content", |f, cx| f.names(1, cx) == ["deep"]);

    f.run(Command::MakeDir, cx);
    f.typed(main, "new/inner|other", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "new directories", |f, cx| f.names(1, cx) == ["deep", "new", "other"]);
    f.focus(1, "deep", cx);
    f.run(Command::RenameInline, cx);
    f.typed(main, "low", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the new name", |f, cx| f.names(1, cx) == ["low", "new", "other"]);
    let cursor = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(1).current().map(|e| e.display_name()))
    };
    f.until(cx, "the cursor", |f, cx| cursor(f, cx).as_deref() == Some("low"));
    f.keys(main, "enter", cx);
    f.until(cx, "the file", |f, cx| f.names(1, cx) == ["c.txt"]);

    // New names by a mask.
    f.focus(0, "a.txt", cx);
    f.keys(main, "insert insert f5", cx);
    f.until(cx, "the question", |f, cx| f.has(main, "to", cx));
    let to = format!("{}/*.bak", "/low");
    f.keys(main, "secondary-a", cx);
    f.typed(main, &to, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the copies", |f, cx| f.names(1, cx) == ["a.bak", "b.bak", "c.txt"]);

    // Under one new name, also next to the original.
    f.focus(1, "c.txt", cx);
    f.keys(main, "shift-f5", cx);
    f.until(cx, "the question", |f, cx| f.has(main, "to", cx));
    f.keys(main, "secondary-a", cx);
    f.typed(main, "second.txt", cx);
    f.keys(main, "enter", cx);
    let names = ["a.bak", "b.bak", "c.txt", "second.txt"];
    f.until(cx, "the second one", |f, cx| f.names(1, cx) == names);
    f.focus(1, "second.txt", cx);
    f.keys(main, "f8 enter", cx);
    f.until(cx, "the rest", |f, cx| f.names(1, cx) == names[..3]);

    // A changed file goes back.
    f.focus(1, "c.txt", cx);
    let copy = std::rc::Rc::new(std::cell::RefCell::new(None::<PathBuf>));
    let found = copy.clone();
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            let (vfs, e) = (a.place(1).0, a.panel(1).current().unwrap().clone());
            a.with_local_copy(vfs, e, true, w, cx, move |_, p, _, _| {
                *found.borrow_mut() = Some(p.to_path_buf());
            });
        })
    })
    .unwrap();
    f.until(cx, "the copy", |_, _| copy.borrow().is_some());
    let path = copy.take().unwrap();
    let content = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let (v, p) = f.app.read(cx).place(1);
            let mut s = String::new();
            // It may be another file by now, before the panel has read it.
            if let Ok(mut r) = v.open_read(&p.join("c.txt"), 0) {
                std::io::Read::read_to_string(&mut r, &mut s).unwrap();
            }
            s
        })
    };
    for text in ["changed here", "and once more"] {
        std::fs::write(&path, text).unwrap();
        f.until(cx, "the question", |f, cx| f.has(main, "ok", cx));
        f.click(main, "ok", cx);
        f.until(cx, "the stored file", |f, cx| content(f, cx) == text);
        f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).unsaved_copies().is_empty()));
    }
    assert_eq!(f.names(1, cx), ["a.bak", "b.bak", "c.txt"]);
}

/// Nothing can be stored back into other archives by itself, so the changed
/// copy is the only place where the work is.
#[gpui_kit::test]
fn a_changed_copy_from_an_archive_is_kept(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    packed(&f, "left/sub", "right/sub.tar", uc_archive::ArchiveKind::Tar(None));
    f.focus_side(1, cx);
    f.run(Command::Refresh, cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["sub.tar"]);
    f.focus(1, "sub.tar", cx);
    for level in ["deep", "c.txt"] {
        f.keys(main, "enter", cx);
        f.until(cx, "the way in", |f, cx| f.names(1, cx).contains(&level.into()));
        f.focus(1, level, cx);
    }
    let copies = std::rc::Rc::new(std::cell::RefCell::new(Vec::<PathBuf>::new()));
    for n in 1..=2 {
        let found = copies.clone();
        cx.update_window(main, |_, w, cx| {
            f.app.update(cx, |a, cx| {
                let vfs = a.place(1).0;
                let e = a.panel(1).visible().find(|e| e.name == "c.txt").unwrap().clone();
                // The second one is only opened, which may change it as well.
                a.with_local_copy(vfs, e, n == 1, w, cx, move |_, p, _, _| {
                    found.borrow_mut().push(p.to_path_buf());
                });
            })
        })
        .unwrap();
        f.until(cx, "the copy", |_, _| copies.borrow().len() == n);
    }
    let unsaved = |f: &Fixture, cx: &mut TestAppContext| -> Vec<PathBuf> {
        cx.update(|cx| f.app.read(cx).unsaved_copies().into_iter().map(Into::into).collect())
    };
    assert!(unsaved(&f, cx).is_empty());
    let changed = copies.borrow()[1].clone();
    std::fs::write(&changed, "changed here").unwrap();
    f.until(cx, "the message", |f, cx| f.has(main, "ok", cx));
    // Also after the user was told about it.
    f.click(main, "ok", cx);
    assert_eq!(unsaved(&f, cx), [changed]);
}

#[gpui_kit::test]
fn packs_enters_and_changes_archives(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "sub", cx);
    f.run(Command::Pack, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["sub.zip"]);
    f.focus(1, "sub.zip", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "its content", |f, cx| f.names(1, cx) == ["sub"]);
    // Into the archive.
    f.focus(0, "b.txt", cx);
    f.keys(main, "f5 enter", cx);
    f.until(cx, "the added file", |f, cx| f.names(1, cx) == ["sub", "b.txt"]);
    // Out of it.
    f.focus(0, "b.txt", cx);
    std::fs::remove_file(f.path("left/b.txt")).unwrap();
    f.focus(1, "b.txt", cx);
    f.keys(main, "f5 enter", cx);
    f.until(cx, "the extracted file", |f, _| f.read("left/b.txt") == "bbb");
    f.keys(main, "backspace", cx);
    f.until(cx, "the way out", |f, cx| f.names(1, cx) == ["sub.zip"]);
}

/// Two tabs with one ZIP that was replaced in between: each of them deletes only
/// what it shows.
#[gpui_kit::test]
fn each_panel_changes_the_archive_it_has_seen(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    let zip = |f: &Fixture, text: &str| {
        let src = f.path("new");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), text).unwrap();
        std::fs::write(src.join("b.txt"), "b").unwrap();
        let v: uc_core::VfsRef = std::sync::Arc::new(LocalVfs);
        let items = v.read_dir(&VfsPath::local(&src)).unwrap();
        let to = VfsPath::local(f.path("right/x.zip"));
        let ctx = uc_ops::JobCtx::detached(|_| uc_ops::Answer::Cancel);
        let o = uc_archive::PackOptions { overwrite: true, ..Default::default() };
        uc_archive::pack(&ctx, &v, items, &v, &to, uc_archive::ArchiveKind::Zip, &o).unwrap();
        std::fs::remove_dir_all(src).unwrap();
        std::fs::read(f.path("right/x.zip")).unwrap()
    };
    zip(&f, "seen");
    f.go(0, "right", cx);
    f.run(Command::Refresh, cx);
    f.focus_side(1, cx);
    f.run(Command::Refresh, cx);
    let names = ["a.txt", "b.txt"];
    let opened = |f: &Fixture, side: usize, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let a = f.app.read(cx);
            let vfs = a.place(side).0;
            // Exactly the one that the panel shows.
            a.archive(&vfs).filter(|a| std::ptr::addr_eq(std::sync::Arc::as_ptr(&vfs), &**a))
        })
    };
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["x.zip"] && f.names(0, cx) == ["x.zip"]);
    f.focus(1, "x.zip", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the first view", |f, cx| f.names(1, cx) == names);
    let old = opened(&f, 1, cx).unwrap();
    let data = zip(&f, "seen by nobody on the right");
    f.focus(0, "x.zip", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the second view", |f, cx| f.names(0, cx) == names);
    let new = opened(&f, 0, cx).unwrap();
    assert!(new.is_current() && !std::sync::Arc::ptr_eq(&old, &new));
    let size = |f: &Fixture, side: usize, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(side).visible().next().unwrap().meta.size)
    };
    // Without a new list the panel does not get the new archive.
    let still = opened(&f, 1, cx);
    assert!(still.is_some_and(|a| std::sync::Arc::ptr_eq(&a, &old)));
    assert_eq!(size(&f, 1, cx), 4);
    f.focus(1, "a.txt", cx);
    f.run(Command::DeletePermanent, cx);
    f.click(main, "ok", cx);
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    assert!(std::fs::read(f.path("right/x.zip")).unwrap() == data, "deleted unseen");
}

#[gpui_kit::test]
fn finds_text_and_feeds_the_panel(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.run(Command::Search, cx);
    let w = f.tool(cx);
    f.typed(w, "*.txt", cx);
    f.keys(w, "enter", cx);
    let ready = |f: &Fixture, id: &'static str, cx: &mut TestAppContext| {
        f.has(w, id, cx)
            && cx.update_window(w, |_, w, _| w.find(id).disabled() != Some(true)).unwrap()
    };
    f.until(cx, "text files", |f, cx| ready(f, "again", cx));
    // Go on with what was found.
    f.keys(w, "f2", cx);
    assert!(f.has(w, "all-files", cx));
    f.click(w, "with-text", cx);
    f.typed(w, "NEEDLE", cx);
    f.keys(w, "enter", cx);
    f.until(cx, "a hit", |f, cx| ready(f, "feed", cx));
    assert_eq!(cx.update(|cx| f.app.read(cx).earlier("search-text")), ["NEEDLE"]);
    f.click(w, "feed", cx);
    f.until(cx, "the list", |f, cx| f.names(0, cx).len() == 1);
    assert!(f.names(0, cx)[0].ends_with("c.txt"));
    // Files of the list are real files.
    f.keys(f.main, "down f5 enter", cx);
    f.until(cx, "the copy", |f, _| f.read("right/c.txt") == "needle in hay");
}

#[gpui_kit::test]
fn renames_many_and_takes_it_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.focus(0, "a.txt", cx);
    f.keys(f.main, "insert insert", cx);
    f.run(Command::MultiRename, cx);
    let w = f.tool(cx);
    f.keys(w, "secondary-a", cx);
    f.typed(w, "f[C]", cx);
    let ready = |f: &Fixture, cx: &mut TestAppContext, id: &'static str| {
        f.has(w, id, cx)
            && cx.update_window(w, |_, w, _| w.find(id).disabled() != Some(true)).unwrap()
    };
    f.until(cx, "the preview", |f, cx| ready(f, cx, "rename"));
    f.click(w, "rename", cx);
    f.until(cx, "new names", |f, cx| f.names(0, cx) == ["sub", "f1.txt", "f2.txt"]);
    f.until(cx, "undo", |f, cx| ready(f, cx, "undo"));
    f.click(w, "undo", cx);
    f.until(cx, "old names", |f, cx| f.names(0, cx) == ["sub", "a.txt", "b.txt"]);
    assert_eq!(f.read("left/b.txt"), "bbb");
}

#[gpui_kit::test]
fn synchronizes_directories(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| std::fs::write(p.join("right/only-right.txt"), "r").unwrap());
    f.run(Command::SyncDirs, cx);
    let w = f.tool(cx);
    f.click(w, "compare", cx);
    f.until(cx, "the comparison", |f, cx| {
        f.has(w, "compare", cx)
            && cx
                .update_window(w, |_, w, _| w.find("synchronize").disabled() != Some(true))
                .unwrap()
    });
    // A plan made with other options is not offered any more.
    let off = |f: &Fixture, cx: &mut TestAppContext| {
        let _ = f;
        cx.update_window(w, |_, w, _| w.find("synchronize").disabled() == Some(true)).unwrap()
    };
    f.click(w, "no-time", cx);
    assert!(off(&f, cx));
    f.click(w, "no-time", cx);
    f.click(w, "compare", cx);
    f.until(cx, "another comparison", |f, cx| f.has(w, "compare", cx) && !off(f, cx));
    f.click(w, "synchronize", cx);
    f.click(w, "ok", cx);
    f.until(cx, "both sides equal", |f, _| {
        f.path("left/only-right.txt").exists() && f.path("right/sub/deep/c.txt").exists()
    });
    f.until(cx, "the panels", |f, cx| f.names(1, cx).len() == 4);
}

/// A program for DOS wrote the names, and the user knows where.
#[gpui_kit::test]
fn names_in_an_old_zip(cx: &mut TestAppContext) {
    let mut f =
        Fixture::with(cx, |p| std::fs::create_dir_all(p.join("left/sub/deep/QQQ")).unwrap());
    packed(&f, "left/sub/deep", "right/x.zip", uc_archive::ArchiveKind::Zip);
    let zip = f.path("right/x.zip");
    let mut b = std::fs::read(&zip).unwrap();
    for i in 0..b.len() - 3 {
        if &b[i..i + 3] == b"QQQ" {
            b[i..i + 3].copy_from_slice(&[0xfd, 0xe7, 0xa7]);
        }
    }
    std::fs::write(&zip, b).unwrap();
    f.go(1, "right", cx);
    f.focus(1, "x.zip", cx);
    f.run(Command::Open, cx);
    f.until(cx, "its content", |f, cx| f.names(1, cx).contains(&"c.txt".into()));
    f.run(Command::ArchiveNames, cx);
    let at = uc_archive::OemCodepage::ALL.iter().position(|o| o.name().starts_with("CP852"));
    f.click(f.main, "oem", cx);
    f.keys(f.main, &["down"; 11][..=at.unwrap()].join(" "), cx);
    f.keys(f.main, "enter", cx);
    f.click(f.main, "ok", cx);
    f.until(cx, "the right names", |f, cx| f.names(1, cx).contains(&"řšž".into()));
}

/// The real one belongs to the user, and is different on every system.
#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct FakeCan(std::sync::Mutex<Vec<uc_io::trashcan::Trashed>>);

#[cfg(not(target_os = "macos"))]
impl uc_io::trashcan::Trashcan for FakeCan {
    fn list(&self) -> uc_core::VfsResult<Vec<uc_io::trashcan::Trashed>> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn restore(&self, t: &uc_io::trashcan::Trashed) -> uc_core::VfsResult<()> {
        if t.name == "stuck" {
            return Err(uc_core::VfsError::io("something is in the way"));
        }
        std::fs::write(t.from.join(&t.name), "back").unwrap();
        self.purge(t)
    }
    fn purge(&self, t: &uc_io::trashcan::Trashed) -> uc_core::VfsResult<()> {
        self.0.lock().unwrap().retain(|x| x.id != t.id);
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn restores_from_the_trash(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let item = |n: &str| uc_io::trashcan::Trashed {
        name: n.into(),
        from: f.path("left"),
        deleted: Some(std::time::SystemTime::now()),
        size: Some(4),
        id: n.into(),
    };
    let can = std::sync::Arc::new(FakeCan::default());
    *can.0.lock().unwrap() = ["one", "stuck", "three", "four"].map(item).into();
    let left = |c: &FakeCan| c.0.lock().unwrap().iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let mine = can.clone();
    cx.update(|cx| f.app.update(cx, |a, _| a.trashcan = mine));
    f.run(Command::TrashCan, cx);
    let w = f.tool(cx);
    f.until(cx, "the list", |f, cx| f.said(w, Role::ListItem, cx).contains("four"));
    // Two of them; the second one has a problem.
    f.keys(w, "down shift-down", cx);
    f.click(w, "restore", cx);
    f.until(cx, "the file", |f, cx| f.names(0, cx).contains(&"one".into()));
    f.until(cx, "the problem", |f, cx| f.has(w, "trash-error", cx));
    assert_eq!(left(&can), ["stuck", "three", "four"]);

    // Deleting asks, and only what the filter shows can be chosen.
    f.typed(w, "thr", cx);
    f.keys(w, "down f8", cx);
    f.click(w, "ok", cx);
    f.until(cx, "the deletion", |_, _| left(&can) == ["stuck", "four"]);
    f.click(w, "purge-all", cx);
    f.click(w, "ok", cx);
    f.until(cx, "an empty trash", |_, _| left(&can).is_empty());
    assert!(!f.path("left/three").exists());
}

#[gpui_kit::test]
fn copies_to_several_places(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        std::fs::create_dir(p.join("x")).unwrap();
        std::fs::create_dir(p.join("y")).unwrap();
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::Copy, cx);
    f.click(f.main, "more", cx);
    f.click(f.main, "also", cx);
    f.typed(f.main, "relative", cx);
    f.click(f.main, "ok", cx);
    assert!(f.has(f.main, "ok", cx), "only whole paths");
    f.click(f.main, "also", cx);
    f.keys(f.main, "secondary-a", cx);
    let to = format!("{}; {}", f.path("x").display(), f.path("y").display());
    f.typed(f.main, &to, cx);
    f.click(f.main, "ok", cx);
    f.until(cx, "all copies", |f, _| {
        ["right", "x", "y"].iter().all(|d| f.path(&format!("{d}/a.txt")).exists())
    });
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    assert!(f.path("left/a.txt").exists());
}

#[gpui_kit::test]
fn synchronizes_into_a_zip(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    packed(&f, "left/sub", "right/x.zip", uc_archive::ArchiveKind::Zip);
    f.go(1, "right", cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx).contains(&"x.zip".into()));
    f.focus(1, "x.zip", cx);
    f.run(Command::Open, cx);
    f.until(cx, "its content", |f, cx| f.names(1, cx) == ["deep"]);
    f.run(Command::SyncDirs, cx);
    let w = f.tool(cx);
    f.click(w, "asymmetric", cx);
    // Saved under a name, and found again.
    f.click(w, "presets", cx);
    f.keys(w, "down enter", cx);
    f.until(cx, "the name", |f, cx| f.has(w, "name", cx));
    f.typed(w, "Backup", cx);
    f.keys(w, "enter", cx);
    f.until(cx, "the settings", |f, cx| {
        cx.update(|cx| f.app.read(cx).config.sync.first().is_some_and(|p| p.asymmetric))
    });
    f.click(w, "asymmetric", cx);
    f.click(w, "presets", cx);
    f.keys(w, "down down enter", cx);
    // What was found gets into the window a little after the work has ended.
    let found = |f: &Fixture, cx: &mut TestAppContext| {
        let ready = |w: &mut Window| w.find("synchronize").disabled() != Some(true);
        f.has(w, "compare", cx) && cx.update_window(w, |_, w, _| ready(w)).unwrap()
    };
    f.click(w, "compare", cx);
    f.until(cx, "the comparison", |f, cx| found(f, cx));
    f.click(w, "synchronize", cx);
    f.click(w, "ok", cx);
    f.until(cx, "the panel with the archive", |f, cx| f.names(1, cx).contains(&"b.txt".into()));
    // The same window goes on with the new archive.
    for name in ["second.txt", "third.txt"] {
        std::fs::write(f.path(&format!("left/{name}")), name).unwrap();
        let ready = |f: &Fixture, cx: &mut TestAppContext| {
            f.has(w, "compare", cx) && cx.update(|cx| f.app.read(cx).jobs.active() == 0)
        };
        f.until(cx, "the end", |f, cx| ready(f, cx));
        f.click(w, "compare", cx);
        f.until(cx, "the comparison", |f, cx| found(f, cx));
        f.click(w, "synchronize", cx);
        f.click(w, "ok", cx);
        f.until(cx, "the next file", |f, cx| f.names(1, cx).contains(&name.into()));
    }
    // A preset keeps the place, however often it was compared.
    let left = f.path("left");
    cx.update(|cx| assert_eq!(f.app.read(cx).config.sync[0].left[1], left.display().to_string()));
}

/// Both sides see what has changed, and so do the panels.
#[gpui_kit::test]
fn synchronizes_within_one_archive(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        std::fs::create_dir_all(p.join("both/one")).unwrap();
        std::fs::create_dir_all(p.join("both/two")).unwrap();
        std::fs::write(p.join("both/one/same"), "1").unwrap();
    });
    packed(&f, "both", "right/p.zip", uc_archive::ArchiveKind::Zip);
    for (side, dir) in [(0, "one"), (1, "two")] {
        f.go(side, "right", cx);
        f.until(cx, "the archive", |f, cx| f.names(side, cx).contains(&"p.zip".into()));
        f.focus(side, "p.zip", cx);
        f.keys(f.main, "enter", cx);
        f.until(cx, "inside", |f, cx| f.names(side, cx) == ["one", "two"]);
        f.focus(side, dir, cx);
        f.keys(f.main, "enter", cx);
        f.until(cx, "the directory", |f, cx| !f.names(side, cx).contains(&"two".into()));
    }
    f.run(Command::SyncDirs, cx);
    let w = f.tool(cx);
    let found = |f: &Fixture, cx: &mut TestAppContext| {
        let ready = |w: &mut Window| w.find("synchronize").disabled() != Some(true);
        f.has(w, "compare", cx) && cx.update_window(w, |_, w, _| ready(w)).unwrap()
    };
    f.click(w, "content", cx);
    f.click(w, "compare", cx);
    f.until(cx, "the comparison", |f, cx| found(f, cx));
    f.click(w, "synchronize", cx);
    f.click(w, "ok", cx);
    f.until(cx, "the panel", |f, cx| f.names(1, cx) == ["same"]);
    // Reading the contents fails in an archive that was changed.
    f.until(cx, "the end", |f, cx| found(f, cx));
    f.click(w, "compare", cx);
    f.until(cx, "the comparison", |f, cx| found(f, cx));
    let id = |a: &Commander, side: usize| std::sync::Arc::as_ptr(&a.panel(side).vfs).cast::<()>();
    cx.update(|cx| assert_eq!(id(f.app.read(cx), 0), id(f.app.read(cx), 1)));

    // What could not be opened again is opened by the panel.
    let old = cx.update(|cx| {
        f.app.update(cx, |a, _| {
            let name = a.panel(1).vfs.id();
            a.stale_archives.insert(name);
            id(a, 1)
        })
    });
    f.run(Command::Refresh, cx);
    f.until(cx, "another one", |f, cx| cx.update(|cx| id(f.app.read(cx), 1) != old));
    cx.update(|cx| assert!(f.app.read(cx).stale_archives.is_empty()));
}

#[gpui_kit::test]
fn keeps_connections_in_the_vault(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    cx.update(|cx| {
        f.app.update(cx, |a, _| a.net.kdf = uc_vault::KdfParams { memory: 64, passes: 1, lanes: 1 })
    });
    f.run(Command::Connections, cx);
    f.typed(main, "secret", cx);
    f.click(main, "again", cx);
    f.typed(main, "secret", cx);
    f.keys(main, "enter", cx);
    let w = f.tool(cx);
    f.click(w, "new", cx);
    f.click(w, "host", cx);
    f.typed(w, "server.example", cx);
    f.click(w, "password", cx);
    f.typed(w, "hunter2", cx);
    let (key, dir) = (f.path("left/a.txt"), f.path("left"));
    let asks = [("password", "find-key", false, &key), ("find-key", "find-local", true, &dir)];
    for (above, button, directory, path) in asks {
        // They are further down in the form.
        cx.update_window(w, |_, w, cx| {
            w.render_frame(cx);
            w.scroll(above, ScrollDelta::Pixels(point(px(0.), px(-150.))), cx);
        })
        .unwrap();
        f.click(w, button, cx);
        cx.simulate_path_prompt_response(|o| {
            assert_eq!((o.files, o.directories), (!directory, directory));
            Some(vec![path.clone()])
        });
        cx.run_until_parked();
    }
    f.click(w, "ok", cx);
    let file = std::fs::read(f.path("config/connections.ucvault")).unwrap();
    assert!(!String::from_utf8_lossy(&file).contains("server.example"));
    let c = cx.update(|cx| f.app.read(cx).net.vault.connections().unwrap().to_vec());
    assert_eq!((c[0].host.as_str(), c[0].password.expose()), ("server.example", "hunter2"));
    let paths = [&key, &dir].map(|p| p.display().to_string());
    assert_eq!([c[0].key_file.clone(), c[0].local_dir.clone()], paths);

    // A new token that comes while the vault is locked waits.
    let new = uc_vault::Secret::new("new");
    cx.update(|cx| {
        f.app.update(cx, |a, _| {
            a.net.vault.lock();
            a.keep_token(&c[0], &[c[0].token.clone()], new.clone(), String::new()).unwrap();
        })
    });
    f.run(Command::Connections, cx);
    f.until(cx, "the question", |f, cx| f.has(main, "password", cx));
    f.typed(main, "secret", cx);
    f.keys(main, "enter", cx);
    let kept = |a: &Commander| a.net.vault.connections().is_ok_and(|c| c[0].token == new);
    f.until(cx, "the token", |f, cx| cx.update(|cx| kept(f.app.read(cx))));
}

/// The browser is played by the test, the service by a few fixed answers.
#[gpui_kit::test]
fn signs_in_to_a_cloud(cx: &mut TestAppContext) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use uc_vault::{Connection, Protocol, Secret};
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let mut size = 0;
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                match h.to_lowercase().trim().strip_prefix("content-length: ") {
                    Some(n) => size = n.parse().unwrap(),
                    None if h.trim().is_empty() => break,
                    None => {}
                }
            }
            r.read_exact(&mut vec![0; size]).unwrap();
            let body = match line.split(['?', ' ']).nth(1).unwrap().rsplit('/').next().unwrap() {
                "token" => r#"{"access_token":"a","refresh_token":"later","expires_in":3600}"#,
                "about" => r#"{"user":{"emailAddress":"joe@example.com"}}"#,
                "root" => r#"{"id":"top"}"#,
                _ => r#"{"files":[{"id":"1","name":"cloudy.txt","mimeType":"text/plain"}]}"#,
            };
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: ";
            write!(s, "{head}{}\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut f = Fixture::new(cx);
    let main = f.main;
    let c = Connection {
        name: "disk".into(),
        protocol: Protocol::GoogleDrive,
        client_id: "id".into(),
        client_secret: Secret::new("hidden"),
        ..Default::default()
    };
    cx.update(|cx| {
        f.app.update(cx, |a, _| {
            a.net.options.cloud_server = Some(server);
            let kdf = uc_vault::KdfParams { memory: 64, passes: 1, lanes: 1 };
            a.net.vault.create("secret", kdf).unwrap();
            let add = |l: &mut Vec<_>| {
                l.push(c.clone());
                Ok::<_, ()>(())
            };
            a.net.vault.update(add).unwrap().unwrap();
        })
    });
    let saved = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).net.vault.connections().unwrap()[0].clone())
    };
    let connect = |f: &mut Fixture, cx: &mut TestAppContext| {
        let (app, c) = (f.app.clone(), saved(f, cx));
        cx.update_window(main, |_, w, cx| app.update(cx, |a, cx| a.connect(c, w, cx))).unwrap();
        f.until(cx, "the question", |f, cx| f.has(main, "copy-link", cx));
    };
    connect(&mut f, cx);
    f.click(main, "copy-link", cx);
    assert!(f.has(main, "copy-link", cx));
    f.keys(main, "escape", cx);
    f.until(cx, "the end", |f, cx| !f.has(main, "copy-link", cx));
    assert!(saved(&f, cx).token.is_empty());

    connect(&mut f, cx);
    let url = cx.opened_url().unwrap();
    let get = |name: &str| {
        let v = url.split(['?', '&']).find_map(|p| p.strip_prefix(name)).unwrap();
        v.replace("%3A", ":").replace("%2F", "/")
    };
    let back = get("redirect_uri=").replace("http://", "");
    let mut s = TcpStream::connect(back).unwrap();
    write!(s, "GET /?code=x&state={} HTTP/1.1\r\n\r\n", get("state=")).unwrap();
    f.until(cx, "the panel", |f, cx| f.names(0, cx).contains(&"cloudy.txt".to_string()));
    assert!(!f.has(main, "copy-link", cx));
    let c = saved(&f, cx);
    assert_eq!((c.token.expose(), c.user.as_str()), ("later", "joe@example.com"));

    // Only what a cloud needs is there, and what is not shown stays.
    f.run(Command::Connections, cx);
    let w = f.tool(cx);
    f.click(w, "edit", cx);
    for (field, there) in [("google-id", true), ("tenant", false), ("host", false)] {
        assert_eq!(f.has(w, field, cx), there, "{field}");
    }
    f.click(w, "ok", cx);
    assert_eq!(saved(&f, cx), c);
}

#[gpui_kit::test]
fn branch_view_copies_with_structure(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.go(0, "left", cx);
    f.run(Command::BranchView, cx);
    f.until(cx, "the flat list", |f, cx| f.names(0, cx).iter().any(|n| n.ends_with("c.txt")));
    f.run(Command::SelectAll, cx);
    f.keys(f.main, "f5", cx);
    f.click(f.main, "keep", cx);
    f.click(f.main, "ok", cx);
    f.until(cx, "the copies", |f, _| {
        f.read("right/sub/deep/c.txt") == "needle in hay" && f.read("right/b.txt") == "bbb"
    });
}

/// The whole way over the network: host key, listing, viewing, copying.
#[cfg(unix)]
#[gpui_kit::test]
fn connects_over_ssh_and_copies(cx: &mut TestAppContext) {
    use std::process::{Child, Command as Run, Stdio};
    use uc_core::Vfs as _;
    let sshd = Path::new("/usr/sbin/sshd");
    if !sshd.exists() {
        assert!(std::env::var_os("CI").is_none(), "no sshd");
        return eprintln!("skipped: no sshd");
    }
    struct Kill(Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut f = Fixture::new(cx);
    let main = f.main;
    for k in ["host", "user"] {
        let ok = Run::new("ssh-keygen")
            .args(["-qt", "ed25519", "-N", "", "-f"])
            .arg(f.path(k))
            .status()
            .unwrap();
        assert!(ok.success());
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let _server = Kill(
        Run::new(sshd)
            .args(["-D", "-f", "/dev/null", "-p", &port.to_string(), "-h"])
            .arg(f.path("host"))
            .args([
                "-o",
                "ListenAddress=127.0.0.1",
                "-o",
                "StrictModes=no",
                "-o",
                "PidFile=none",
                "-o",
                "UsePAM=no",
            ])
            .args(["-o", "Subsystem=sftp internal-sftp", "-o"])
            .arg(format!("AuthorizedKeysFile={}", f.path("user.pub").display()))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    f.until(cx, "the server", |_, _| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    let c = uc_vault::Connection {
        name: "test".into(),
        host: "127.0.0.1".into(),
        port,
        user: String::from_utf8(Run::new("id").arg("-un").output().unwrap().stdout)
            .unwrap()
            .trim()
            .into(),
        password: uc_vault::Secret::new("not used"),
        key_file: f.path("user").to_string_lossy().into(),
        use_agent: false,
        remote_dir: f.path("left").to_string_lossy().into(),
        ..Default::default()
    };
    let options =
        uc_net::NetOptions { known_hosts: Some(f.path("known_hosts")), ..Default::default() };
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            a.net.options = options;
            a.focus_side(1, w, cx);
            a.connect(c, w, cx);
        })
    })
    .unwrap();
    f.until(cx, "the unknown key", |f, cx| f.has(main, "trust", cx));
    f.click(main, "trust", cx);
    f.until(cx, "the remote listing", |f, cx| f.names(1, cx) == ["sub", "a.txt", "b.txt"]);
    assert!(f.read("known_hosts").contains("ssh-ed25519"));
    f.go(0, "config", cx);
    f.focus(1, "sub", cx);
    f.keys(main, "f5 enter", cx);
    f.until(cx, "the download", |f, _| f.read("config/sub/deep/c.txt") == "needle in hay");

    let c = cx.update(|cx| f.app.read(cx).net.connected.values().next().cloned().unwrap());
    assert!(c.password.expose().is_empty(), "a password that nobody needs any more");

    // A file edited here, while somebody else changes it there.
    let quit = |f: &Fixture, cx: &mut TestAppContext| {
        f.run(Command::Quit, cx);
        f.run(Command::Quit, cx);
        assert!(f.has(main, "quit", cx));
        f.keys(main, "escape", cx);
        assert!(!f.has(main, "quit", cx), "asked twice");
    };
    let copy = std::rc::Rc::new(std::cell::RefCell::new(PathBuf::new()));
    let found = copy.clone();
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            let vfs = a.place(1).0;
            let e = a.panel(1).visible().find(|e| e.name == "a.txt").unwrap().clone();
            a.with_local_copy(vfs, e, true, w, cx, move |_, p, _, _| {
                *found.borrow_mut() = p.to_path_buf();
            });
        })
    })
    .unwrap();
    f.until(cx, "the copy", |_, _| copy.borrow().exists());
    std::fs::write(f.path("left/a.txt"), "theirs").unwrap();
    for (text, answer, there) in [
        ("mine 0", Some("rename"), "theirs"),
        // Theirs has not become ours by that.
        ("mine 1", Some("skip"), "theirs"),
        ("mine 22", Some("overwrite"), "mine 22"),
        ("mine 333", None, "mine 333"),
    ] {
        std::fs::write(&*copy.borrow(), text).unwrap();
        f.until(cx, "the offer to upload", |f, cx| f.has(main, "ok", cx));
        quit(&f, cx);
        f.click(main, "ok", cx);
        if let Some(answer) = answer {
            f.until(cx, "the warning", |f, cx| f.has(main, "overwrite", cx));
            assert!(!f.has(main, "overwrite-all", cx));
            assert_eq!(f.read("left/a.txt"), "theirs");
            f.click(main, answer, cx);
        }
        f.until(cx, "the end", |f, cx| {
            cx.update(|cx| f.app.read(cx).jobs.active() == 0) && f.read("left/a.txt") == there
        });
        f.until(cx, "the closed dialog", |f, cx| {
            let open = f.has(main, "ok", cx);
            if open {
                f.click(main, "ok", cx);
            }
            !open
        });
    }
    // All of it is on the server.
    assert!(cx.update(|cx| f.app.read(cx).unsaved_copies().is_empty()));
    f.run(Command::Disconnect, cx);
    f.until(cx, "the local panel", |f, cx| {
        cx.update(|cx| f.app.read(cx).place(1).0.local_path(&VfsPath::local("/")).is_some())
    });
    // Nothing leads back there and logs in again.
    f.run(Command::HistoryBack, cx);
    f.until(cx, "the end", |f, cx| cx.update(|cx| !f.app.read(cx).sides[1].loading));
    cx.update(|cx| {
        let a = f.app.read(cx);
        assert!(a.net.open.is_empty() && a.place(1).0.id() == LocalVfs.id());
        assert!(a.recent.iter().all(|(v, _)| v.id() == LocalVfs.id()));
    });
}

#[gpui_kit::test]
fn small_things_of_the_panel(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    // Right button marks, row 0 is "..".
    let right = |f: &Fixture, row: usize, cx: &mut TestAppContext| {
        cx.update_window(main, |_, w, cx| {
            w.render_frame(cx);
            // Rows are 20 pixels high, the one of ".." is centred at 153.
            let at = point(px(100.), px(153. + 20. * row as f32));
            w.pointer_down(at, MouseButton::Right, cx);
            w.pointer_up(at, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| f.app.read(cx).panel(0).selected_count())
    };
    assert_eq!(right(&f, 2, cx), 1);
    assert_eq!(right(&f, 3, cx), 2);
    assert_eq!(right(&f, 2, cx), 1);
    f.run(Command::UnselectAll, cx);

    f.focus(0, "a.txt", cx);
    f.keys(main, "shift-f6 secondary-a", cx);
    f.typed(main, "žluť.txt", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the new name", |f, cx| f.names(0, cx).contains(&"žluť.txt".into()));
    assert!(f.path("left/žluť.txt").exists());

    // Esc gives up and returns the keyboard to the panel.
    f.focus(0, "b.txt", cx);
    f.keys(main, "shift-f6", cx);
    f.typed(main, "nothing", cx);
    f.keys(main, "escape insert", cx);
    assert_eq!(cx.update(|cx| f.app.read(cx).here().selected_count()), 1);
    assert!(f.path("left/b.txt").exists());
    f.run(Command::UnselectAll, cx);

    // Typing jumps to a file, the filter hides the others.
    f.focus(0, "sub", cx);
    f.typed(main, "b", cx);
    let at = cx.update(|cx| f.app.read(cx).here().current().map(|e| e.display_name()));
    assert_eq!(at.as_deref(), Some("b.txt"));
    f.keys(main, "escape secondary-s", cx);
    f.typed(main, "ŽLUŤ", cx);
    assert_eq!(f.names(0, cx), ["žluť.txt"]);
    f.keys(main, "escape", cx);
    f.until(cx, "all files again", |f, cx| f.names(0, cx).len() == 3);

    f.click(main, "command-line", cx);
    f.typed(main, "cd sub", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "cd", |f, cx| f.names(0, cx) == ["deep"]);

    // Tabs survive a restart.
    f.focus(0, "deep", cx);
    f.run(Command::NewTab, cx);
    f.run(Command::OpenInLeft, cx);
    f.go(0, "left/sub/deep", cx);
    f.run(Command::Quit, cx);
    let state: uc_core::config::State =
        uc_core::config::load(&f.path("config/state.toml")).unwrap();
    let text = format!("{state:?}");
    assert!(text.contains("left/sub/deep") && text.contains("right"), "{text}");
}

#[gpui_kit::test]
fn menus_and_views_of_the_main_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    let open = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).menu.as_ref().and_then(|m| m.main))
    };
    // Letters and arrows walk through the menu bar.
    if !cfg!(target_os = "macos") {
        f.keys(main, "alt-f", cx);
        assert_eq!(open(&f, cx), Some(0));
        f.keys(main, "escape", cx);
        assert_eq!(open(&f, cx), None);
    }
    f.run(Command::MainMenu, cx);
    f.keys(main, "right right", cx);
    assert_eq!(open(&f, cx), Some(2));
    f.keys(main, "left escape", cx);
    assert_eq!(open(&f, cx), None);

    // After a dialog opened from a menu the keys belong to the panel again.
    f.focus(0, "sub", cx);
    f.run(Command::MainMenu, cx);
    f.keys(main, "down down down enter", cx);
    f.until(cx, "the dialog", |f, cx| f.has(main, "ok", cx));
    f.keys(main, "escape", cx);
    f.until(cx, "no dialog", |f, cx| !f.has(main, "ok", cx));
    f.keys(main, "down", cx);
    let name = cx.update(|cx| f.app.read(cx).here().current().map(|e| e.display_name()));
    assert_eq!(name.as_deref(), Some("a.txt"));

    // The brief view keeps the cursor and the order.
    f.keys(main, "secondary-f1", cx);
    assert!(cx.update(|cx| f.app.read(cx).here().brief));
    f.focus(0, "a.txt", cx);
    f.keys(main, "down", cx);
    let current = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).here().current().map(|e| e.display_name()))
    };
    assert_eq!(current(&f, cx).as_deref(), Some("b.txt"));
    f.keys(main, "secondary-f2", cx);
    assert!(!cx.update(|cx| f.app.read(cx).here().brief));
    f.run(Command::SortReverse, cx);
    assert_eq!(f.names(0, cx), ["sub", "b.txt", "a.txt"]);
    f.run(Command::SortReverse, cx);

    // Visited directories are offered, the newest first.
    f.go(0, "left/sub", cx);
    f.go(0, "right", cx);
    let first = cx.update(|cx| f.app.read(cx).recent[1].1.clone());
    assert_eq!(first, VfsPath::local(f.path("left/sub")));
    f.keys(main, "alt-down down enter", cx);
    f.until(cx, "the visited directory", |f, cx| f.names(0, cx) == ["deep"]);
}

#[cfg(unix)]
#[gpui_kit::test]
fn changes_permissions_of_a_tree(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new(cx);
    let main = f.main;
    let mode =
        |f: &Fixture, p: &str| std::fs::metadata(f.path(p)).unwrap().permissions().mode() & 0o7777;
    let set = |f: &Fixture, p: &str, m: u32| {
        std::fs::set_permissions(f.path(p), std::fs::Permissions::from_mode(m)).unwrap()
    };
    for (p, m) in [("left/a.txt", 0o644), ("left/b.txt", 0o600)] {
        set(&f, p, m);
    }
    for p in ["left/sub", "left/sub/deep"] {
        set(&f, p, 0o755);
    }
    set(&f, "left/sub/deep/c.txt", 0o604);
    f.run(Command::Refresh, cx);
    let group_write = "permission-4";
    // Only the bit that was changed, in both files.
    f.focus(0, "a.txt", cx);
    f.keys(main, "insert insert", cx);
    f.run(Command::Permissions, cx);
    f.click(main, group_write, cx);
    f.click(main, "ok", cx);
    f.until(cx, "the new modes", |f, _| mode(f, "left/a.txt") == 0o664);
    f.until(cx, "the second one", |f, _| mode(f, "left/b.txt") == 0o620);
    f.run(Command::UnselectAll, cx);

    // A number for a whole tree: directories stay open.
    f.focus(0, "sub", cx);
    f.run(Command::Permissions, cx);
    f.click(main, "mode", cx);
    f.keys(main, "secondary-a", cx);
    f.typed(main, "0640", cx);
    f.click(main, "deep", cx);
    f.click(main, "ok", cx);
    f.until(cx, "the file inside", |f, _| mode(f, "left/sub/deep/c.txt") == 0o640);
    f.until(cx, "the directories", |f, _| {
        mode(f, "left/sub") == 0o750 && mode(f, "left/sub/deep") == 0o750
    });
}

#[gpui_kit::test]
fn compares_files(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        let same = "same\n".repeat(40);
        std::fs::write(p.join("left/a.txt"), format!("alpha\n{same}beta\n")).unwrap();
        std::fs::write(p.join("right/a.txt"), format!("alpha\n{same}BETA!\n")).unwrap();
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::CompareContent, cx);
    let w = f.tool(cx);
    let shown = |cx: &mut TestAppContext| cx.update(|cx| crate::compare::shown(w, cx));
    f.until(cx, "the comparison", |_, cx| shown(cx).lines == 42);
    let sides = shown(cx).sides;
    assert!(sides[0].contains("left") && sides[1].contains("right"), "{sides:?}");
    f.click(w, "brief", cx);
    assert!((1..20).contains(&shown(cx).lines));

    f.click(w, "find", cx);
    f.typed(w, "nowhere", cx);
    f.keys(w, "enter", cx);
    assert!(shown(cx).not_found);
    // Typed letters are no commands, and F3 goes on.
    f.click(w, "brief", cx);
    f.click(w, "find", cx);
    f.keys(w, "secondary-a", cx);
    f.typed(w, "sam", cx);
    f.keys(w, "enter", cx);
    assert_eq!(shown(cx).found, Some(1));
    f.keys(w, "f3", cx);
    assert_eq!(shown(cx).found, Some(2));
    // On either side, whatever the case.
    f.keys(w, "secondary-a", cx);
    f.typed(w, "beta!", cx);
    f.keys(w, "enter", cx);
    assert_eq!(shown(cx).found, Some(41));
    assert!(!shown(cx).not_found);

    f.click(w, "swap", cx);
    f.until(cx, "the other order", |_, cx| shown(cx).lines == 42);
    assert_eq!(shown(cx).sides, [sides[1].clone(), sides[0].clone()]);
}

#[gpui_kit::test]
fn carries_differences_over(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        std::fs::write(p.join("left/a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(p.join("right/a.txt"), "ONE\r\ntwo\r\nfour\r\nfive\r\n").unwrap();
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::CompareContent, cx);
    let w = f.tool(cx);
    let blocks = |cx: &mut TestAppContext| cx.update(|cx| crate::compare::shown(w, cx)).blocks;
    let quiet = |cx: &mut TestAppContext| !cx.update(|cx| crate::compare::shown(w, cx)).busy;
    f.until(cx, "the comparison", |_, cx| blocks(cx) == 3);
    f.click(w, "to-right", cx);
    f.until(cx, "the first one", |_, cx| blocks(cx) == 2 && quiet(cx));
    // The next one is chosen already, and is taken back.
    f.keys(w, "alt-right", cx);
    f.until(cx, "the second one", |_, cx| blocks(cx) == 1 && quiet(cx));
    f.keys(w, "secondary-z", cx);
    f.until(cx, "the way back", |_, cx| blocks(cx) == 2 && quiet(cx));
    f.keys(w, "alt-right", cx);
    f.until(cx, "the second one again", |_, cx| blocks(cx) == 1 && quiet(cx));
    f.keys(w, "alt-left", cx);
    f.until(cx, "all of them", |_, cx| blocks(cx) == 0 && quiet(cx));
    let read = |f: &Fixture, n: &str| std::fs::read_to_string(f.path(n)).unwrap();
    assert_eq!(read(&f, "left/a.txt"), "one\ntwo\nthree\nfour\n");

    // Not without a question while there are changes.
    f.keys(w, "escape", cx);
    assert!(f.has(w, "drop", cx));
    f.keys(w, "escape", cx);
    assert_eq!(cx.windows().len(), 2);
    // Somebody else was faster.
    std::fs::write(f.path("right/a.txt"), "theirs").unwrap();
    f.keys(w, "secondary-s", cx);
    f.until(cx, "the question", |f, cx| f.has(w, "overwrite", cx));
    assert_eq!(read(&f, "right/a.txt"), "theirs");
    f.click(w, "overwrite", cx);
    f.until(cx, "the files", |f, cx| read(f, "right/a.txt") != "theirs" && quiet(cx));
    assert_eq!(read(&f, "left/a.txt"), "one\ntwo\nthree\nfour\nfive\n");
    assert_eq!(read(&f, "right/a.txt"), "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
    f.keys(w, "escape", cx);
    assert_eq!(cx.windows().len(), 1);
}

/// Each side has its own question, and nothing on the screen gets lost.
#[gpui_kit::test]
fn a_comparison_loses_no_changes(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        std::fs::write(p.join("left/a.txt"), "one\nsame\ntwo \n").unwrap();
        std::fs::write(p.join("right/a.txt"), "ONE\nsame\ntwo\n").unwrap();
        #[cfg(unix)]
        for n in ["left/a.txt", "right/a.txt"] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o640);
            std::fs::set_permissions(p.join(n), mode).unwrap();
        }
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::CompareContent, cx);
    let w = f.tool(cx);
    let blocks = |cx: &mut TestAppContext| cx.update(|cx| crate::compare::shown(w, cx)).blocks;
    let quiet = |cx: &mut TestAppContext| !cx.update(|cx| crate::compare::shown(w, cx)).busy;
    f.until(cx, "the comparison", |_, cx| blocks(cx) == 2);
    // Nothing differs any more, and nothing can be carried over.
    f.click(w, "blanks", cx);
    f.click(w, "case", cx);
    f.until(cx, "no differences", |_, cx| blocks(cx) == 0 && quiet(cx));
    f.click(w, "brief", cx);
    f.click(w, "brief", cx);
    f.keys(w, "alt-right", cx);
    f.click(w, "blanks", cx);
    f.click(w, "case", cx);
    f.until(cx, "the differences", |_, cx| blocks(cx) == 2 && quiet(cx));
    f.keys(w, "alt-right", cx);
    // At once, also before it is compared again.
    f.keys(w, "escape", cx);
    assert!(f.has(w, "drop", cx));
    f.keys(w, "escape", cx);
    f.until(cx, "the first one", |_, cx| blocks(cx) == 1 && quiet(cx));
    f.keys(w, "alt-left", cx);
    f.until(cx, "the second one", |_, cx| blocks(cx) == 0 && quiet(cx));
    for n in ["left/a.txt", "right/a.txt"] {
        std::fs::write(f.path(n), format!("theirs {n}")).unwrap();
    }
    f.keys(w, "secondary-s", cx);
    f.until(cx, "the question", |f, cx| f.has(w, "overwrite", cx));
    f.click(w, "overwrite", cx);
    f.until(cx, "the first file", |f, _| f.read("left/a.txt") == "one\nsame\ntwo\n");
    f.until(cx, "the other question", |f, cx| f.has(w, "overwrite", cx) && quiet(cx));
    assert_eq!(f.read("right/a.txt"), "theirs right/a.txt");
    f.click(w, "overwrite", cx);
    f.until(cx, "the second file", |f, _| f.read("right/a.txt") == "one\nsame\ntwo\n");
    #[cfg(unix)]
    for n in ["left/a.txt", "right/a.txt"] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(f.path(n)).unwrap().permissions().mode() & 0o777, 0o640);
    }
    f.until(cx, "the end", |_, cx| quiet(cx));
    // Stored, and then read again.
    f.keys(w, "secondary-z", cx);
    f.until(cx, "the way back", |_, cx| blocks(cx) == 1 && quiet(cx));
    std::fs::write(f.path("left/a.txt"), "one\nsame\ntwo\nmore\nand\n").unwrap();
    f.keys(w, "escape", cx);
    f.click(w, "drop", cx);
    f.until(cx, "the closed window", |_, cx| cx.windows().len() == 1);
}

#[gpui_kit::test]
fn finds_a_directory_in_the_tree(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.run(Command::DirTree, cx);
    // The tree starts here: into the first directory, then into the one below.
    for key in ["right", "right", "right", "enter"] {
        f.until(cx, "the directories", |f, cx| f.has(main, "tree-status", cx));
        f.keys(main, key, cx);
    }
    f.until(cx, "the directory", |f, cx| f.names(0, cx) == ["c.txt"]);
    assert!(!f.has(main, "tree-list", cx));
}

/// The path is written in another way than the name on the disk.
#[gpui_kit::test]
fn the_tree_knows_other_spellings(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    if !f.path("LEFT").exists() {
        return;
    }
    f.go(0, "LEFT", cx);
    f.run(Command::DirTree, cx);
    for key in ["right", "right", "right", "enter"] {
        f.until(cx, "the directories", |f, cx| f.has(main, "tree-status", cx));
        f.keys(main, key, cx);
    }
    f.until(cx, "the directory", |f, cx| f.names(0, cx) == ["c.txt"]);
}

#[gpui_kit::test]
fn splits_and_combines(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "a.txt", cx);
    f.run(Command::SplitFile, cx);
    f.click(main, "size", cx);
    f.keys(main, "secondary-a", cx);
    f.typed(main, "4", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the parts", |f, cx| f.names(1, cx).contains(&"a.crc".into()));
    assert_eq!(f.names(1, cx), ["a.001", "a.002", "a.003", "a.crc"]);
    std::fs::remove_file(f.path("left/a.txt")).unwrap();
    f.focus(1, "a.001", cx);
    f.run(Command::CombineFiles, cx);
    f.until(cx, "the question", |f, cx| f.has(main, "to", cx));
    f.keys(main, "enter", cx);
    // It is there before all of it is written.
    f.until(cx, "the file", |f, _| f.read("left/a.txt") == "alpha\nbeta\n");
}

#[gpui_kit::test]
fn marks_what_differs(cx: &mut TestAppContext) {
    let f = Fixture::with(cx, |p| {
        std::fs::copy(p.join("left/a.txt"), p.join("right/a.txt")).unwrap();
    });
    f.run(Command::CompareDirs, cx);
    let marked = |side: usize, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(side).selected_count())
    };
    assert_eq!((marked(0, cx), marked(1, cx)), (1, 0));
    f.run(Command::OnlyMarked, cx);
    assert_eq!(f.names(0, cx), ["b.txt"]);
    f.run(Command::OnlyMarked, cx);
    f.run(Command::UnselectAll, cx);
    f.run(Command::RestoreSelection, cx);
    assert_eq!(marked(0, cx), 1);
}

#[gpui_kit::test]
fn tests_an_archive(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "a.txt", cx);
    f.keys(main, "alt-f5 enter", cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["a.zip"]);
    f.focus(1, "a.zip", cx);
    f.run(Command::TestArchive, cx);
    f.until(cx, "the result", |f, cx| f.has(main, "ok", cx));
    assert_eq!(f.notes(cx), t!("test-ok", what = "a.zip"));
    f.keys(main, "enter", cx);
    assert!(!f.has(main, "ok", cx));
    // One byte of the data is wrong.
    let mut data = std::fs::read(f.path("right/a.zip")).unwrap();
    // Behind the name and other things about the file.
    let start = 30 + data[26] as usize + data[28] as usize;
    data[start + 3] ^= 1;
    std::fs::write(f.path("right/a.zip"), data).unwrap();
    f.run(Command::Refresh, cx);
    f.focus(1, "a.zip", cx);
    f.run(Command::TestArchive, cx);
    f.until(cx, "the damage", |f, cx| f.has(main, "ok", cx));
    let notes = f.notes(cx);
    assert!(notes.starts_with(&t!("test-bad", count = 1)) && notes.contains("a.zip: "), "{notes}");
    f.keys(main, "enter", cx);
    f.run(Command::OccupiedSpace, cx);
    assert!(f.has(main, "ok", cx));
}

/// Each archive has its own password, and none is tested twice.
#[gpui_kit::test]
fn tests_archives_with_passwords(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    for (n, name) in ["a.txt", "b.txt"].into_iter().enumerate() {
        f.focus(0, name, cx);
        f.run(Command::Pack, cx);
        f.click(main, "password", cx);
        f.typed(main, name, cx);
        f.click(main, "ok", cx);
        f.until(cx, "the archive", |f, cx| f.names(1, cx).len() == n + 1);
    }
    f.focus(1, "a.zip", cx);
    f.run(Command::SelectAll, cx);
    f.run(Command::TestArchive, cx);
    for (password, archive) in [("wrong", "a.zip"), ("a.txt", "a.zip"), ("b.txt", "b.zip")] {
        f.until(cx, "the question", |f, cx| f.has(main, "password", cx));
        let asked = f.notes(cx);
        assert!(asked.contains(archive), "{asked}");
        f.typed(main, password, cx);
        f.keys(main, "enter", cx);
        // Not the button of the question that is just closing.
        f.until(cx, "the answer", |f, cx| f.has(main, "ok", cx) && f.notes(cx) != asked);
    }
    assert!(!f.has(main, "password", cx));
    assert_eq!(f.notes(cx), t!("test-ok", what = t!("files", count = 2)));
}

/// What is being typed must not end up in a window that has just appeared.
#[gpui_kit::test]
fn progress_waits_for_an_open_dialog(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let app = f.app.clone();
    cx.update(|cx| {
        crate::commander::in_main(&app, cx, move |a, w, cx| {
            let work = move |_: &uc_ops::JobCtx| {
                let _ = wait.recv();
                Ok(())
            };
            let queue = uc_ops::queue_name(&[]);
            let (now, show) = (uc_ops::Start::Now, crate::jobs::Show::Dialog);
            a.start_job("slow".into(), queue, now, show, w, cx, work, |_, _, _, _| {});
        })
    });
    cx.run_until_parked();
    f.run(Command::MakeDir, cx);
    std::thread::sleep(Duration::from_millis(300));
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(!f.has(main, "background", cx));
    f.typed(main, "typed", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the directory", |f, _| f.path("left/typed").is_dir());
    f.until(cx, "the progress", |f, cx| f.has(main, "background", cx));
    go_on.send(()).unwrap();
    f.until(cx, "the end", |f, cx| !f.has(main, "background", cx));
}

/// A question goes away when somebody else has answered it.
#[gpui_kit::test]
fn answered_questions_go_away(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let app = f.app.clone();
    let job = std::rc::Rc::new(std::cell::RefCell::new(None));
    let j = job.clone();
    cx.update(|cx| {
        crate::commander::in_main(&app, cx, move |a, w, cx| {
            let work = |ctx: &uc_ops::JobCtx| {
                let error = uc_core::VfsError::io("odd");
                ctx.ask(uc_ops::Question::Error { error });
                Ok(())
            };
            let queue = uc_ops::queue_name(&[]);
            let (start, show) = (uc_ops::Start::Now, crate::jobs::Show::Dialog);
            let job = a.start_job("asks".into(), queue, start, show, w, cx, work, |_, _, _, _| {});
            *j.borrow_mut() = Some(job);
        })
    });
    let main = f.main;
    f.until(cx, "the question", |f, cx| f.has(main, "retry", cx));
    let job = job.take().unwrap();
    job.answer(job.question().unwrap().0, uc_ops::Answer::Skip);
    f.until(cx, "its end", |f, cx| !f.has(main, "retry", cx));
}

/// Letters of a search and the start of a range belong to one tab.
#[gpui_kit::test]
fn tabs_do_not_share_a_search(cx: &mut TestAppContext) {
    let f = Fixture::new(cx);
    f.focus(0, "b.txt", cx);
    cx.update(|cx| {
        f.app.update(cx, |a, _| (a.sides[0].quick, a.sides[0].anchor) = ("b".into(), Some((1, 2))));
    });
    f.run(Command::NewTab, cx);
    f.focus(0, "sub", cx);
    f.run(Command::NextTab, cx);
    cx.update(|cx| {
        let s = &f.app.read(cx).sides[0];
        assert_eq!((s.quick.as_str(), s.anchor), ("", None));
    });
}

/// What a job in the background has left out can be read afterwards.
#[gpui_kit::test]
fn warnings_of_quiet_jobs_can_be_read(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let app = f.app.clone();
    cx.update(|cx| {
        crate::commander::in_main(&app, cx, move |a, w, cx| {
            let work = |ctx: &uc_ops::JobCtx| {
                (0..32).for_each(|n| ctx.warn(format!("left out {n}")));
                Ok(())
            };
            let queue = uc_ops::queue_name(&[]);
            let (start, show) = (uc_ops::Start::Queue, crate::jobs::Show::Quiet);
            a.start_job("quiet".into(), queue, start, show, w, cx, work, |_, _, _, _| {});
        })
    });
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    f.run(Command::Transfers, cx);
    let window = f.tool(cx);
    let n = cx.update(|cx| f.app.read(cx).jobs.jobs()[0].id as usize);
    f.click(window, ("warnings", n), cx);
    let said = f.said(window, Role::Paragraph, cx);
    assert!(said.contains("left out 0\n") && said.contains("left out 29"), "{said}");
    assert!(!said.contains("left out 30") && said.contains('2'), "{said}");
}

/// The target may be a directory only.
#[gpui_kit::test]
fn packs_into_a_directory(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "a.txt", cx);
    f.run(Command::Pack, cx);
    f.click(main, "to", cx);
    f.keys(main, "secondary-a", cx);
    let dir = format!("{}{}", f.path("left").display(), std::path::MAIN_SEPARATOR);
    f.typed(main, &dir, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the archive", |f, _| f.path("left/a.zip").exists());
    assert!(!f.path("left/.zip").exists());
}

/// A range begins at the cursor, however it got there, and may be changed.
#[gpui_kit::test]
fn a_click_with_shift_marks_from_the_cursor(cx: &mut TestAppContext) {
    let f = Fixture::with(cx, |p| {
        (0..9).for_each(|i| std::fs::write(p.join(format!("right/{i}")), "").unwrap());
    });
    let click = |name: &str, cx: &mut TestAppContext| {
        let at = f.row(1, name, cx);
        cx.update_window(f.main, |_, w, cx| {
            w.render_frame(cx);
            let e = MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers { shift: true, ..Default::default() },
                click_count: 1,
                first_mouse: false,
            };
            w.dispatch_event(PlatformInput::MouseDown(e), cx);
            w.pointer_up(at, MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| f.app.read(cx).panel(1).selected_count())
    };
    f.focus(1, "5", cx);
    assert_eq!(click("7", cx), 3);
    assert_eq!(click("4", cx), 4);
}

/// The other list stays where the user has scrolled it.
#[gpui_kit::test]
fn lists_do_not_run_away(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        (0..200).for_each(|i| std::fs::write(p.join(format!("right/{i:03}")), "").unwrap());
    });
    let main = f.main;
    f.until(cx, "the files", |f, cx| f.names(1, cx).len() == 200);
    let top = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update_window(main, |_, w, cx| {
            w.render_frame(cx);
            w.render_frame(cx);
            f32::from(f.app.read(cx).sides[1].scroll.0.borrow().base_handle.offset().y)
        })
        .unwrap()
    };
    cx.update(|cx| {
        let s = &f.app.read(cx).sides[1];
        s.scroll.scroll_to_item(150, gpui::ScrollStrategy::Top);
    });
    let before = top(&f, cx);
    assert!(before < -1000., "{before}");
    f.focus(0, "b.txt", cx);
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| a.refresh_all(w, cx));
    })
    .unwrap();
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).sides.iter().all(|s| !s.loading)));
    assert_eq!(top(&f, cx), before);
}

/// But the cursor of another tab is in sight, wherever the list was before.
#[gpui_kit::test]
fn another_tab_shows_its_cursor(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        (0..400).for_each(|i| std::fs::write(p.join(format!("right/{i:03}")), "").unwrap());
    });
    let main = f.main;
    f.until(cx, "the files", |f, cx| f.names(1, cx).len() == 400);
    f.focus(1, "000", cx);
    for view in [Command::ViewBrief, Command::ViewFull] {
        f.run(view, cx);
        f.run(Command::NewTab, cx);
        f.until(cx, "the tab", |f, cx| f.names(1, cx).len() == 400);
        f.focus(1, "390", cx);
        for want in ["000", "390"] {
            f.run(Command::NextTab, cx);
            let seen = |f: &Fixture, cx: &mut TestAppContext| {
                cx.update_window(main, |_, w, cx| {
                    w.render_frame(cx);
                    w.render_frame(cx);
                    let s = &f.app.read(cx).sides[1];
                    let at = s.tabs.current().current().map(|e| e.display_name());
                    !s.loading && at.as_deref() == Some(want) && s.sees_cursor()
                })
                .unwrap()
            };
            f.until(cx, "the cursor", |f, cx| seen(f, cx));
        }
        f.run(Command::CloseTab, cx);
        f.focus(1, "000", cx);
    }
}

/// Some directories let people only pass through.
#[cfg(unix)]
#[gpui_kit::test]
fn the_tree_passes_through_closed_directories(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::with(cx, |p| std::fs::create_dir_all(p.join("home/joe/web")).unwrap());
    let mode = |f: &Fixture, m| {
        std::fs::set_permissions(f.path("home"), std::fs::Permissions::from_mode(m)).unwrap()
    };
    f.go(0, "home/joe", cx);
    mode(&f, 0o311);
    f.run(Command::DirTree, cx);
    let main = f.main;
    for key in ["right", "right", "enter"] {
        f.until(cx, "the directories", |f, cx| f.has(main, "tree-status", cx));
        f.keys(main, key, cx);
    }
    let web = f.path("home/joe/web");
    f.until(cx, "the directory", |f, cx| {
        cx.update(|cx| f.app.read(cx).panel(0).path.as_local() == Some(web.as_path()))
    });
    mode(&f, 0o755);
}

/// Files with the same name from two directories, moved into archives.
#[gpui_kit::test]
fn packs_each_file_on_its_own(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| std::fs::write(p.join("left/sub/a.txt"), "other").unwrap());
    let main = f.main;
    f.go(0, "left", cx);
    f.run(Command::BranchView, cx);
    f.until(cx, "the flat list", |f, cx| f.names(0, cx).iter().any(|n| n.ends_with("c.txt")));
    f.run(Command::SelectAll, cx);
    f.run(Command::Pack, cx);
    for id in ["each", "move", "overwrite", "ok"] {
        f.click(main, id, cx);
    }
    let all = ["a.txt (2).zip", "a.txt.zip", "b.txt.zip", "c.txt.zip"];
    f.until(cx, "the archives", |f, cx| {
        let mut names = f.names(1, cx);
        names.sort();
        names == all && !f.path("left/sub/a.txt").exists()
    });
}

#[gpui_kit::test]
fn plugins_stay_in_settings(cx: &mut TestAppContext) {
    let mut f = Fixture::start(cx, |_, s| {
        s.config.plugins = vec![uc_core::config::PluginConfig {
            file: "/x/a.wcx64".into(),
            extensions: "mht;b64".into(),
            enabled: true,
        }];
    });
    f.run(Command::Settings, cx);
    let w = f.tool(cx);
    f.click(w, "page-plugins", cx);
    assert!(f.has(w, "add-plugin", cx));
    f.click(w, "ok", cx);
    f.until(cx, "the closed window", |_, cx| cx.windows().len() == 1);
    cx.update(|cx| {
        let p = &f.app.read(cx).config.plugins;
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].file.as_str(), p[0].enabled), ("/x/a.wcx64", true));
        assert!(p[0].handles("B64") && !p[0].handles("b"));
    });
}

#[gpui_kit::test]
fn settings_take_effect(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    assert!(f.has(main, "pack", cx));
    f.run(Command::Settings, cx);
    let w = f.tool(cx);
    // A second one does not open.
    f.run(Command::Settings, cx);
    assert_eq!(cx.windows().len(), 2);
    let fill = |f: &Fixture, id: &'static str, text: &str, cx: &mut TestAppContext| {
        f.click(w, id, cx);
        f.keys(w, "secondary-a", cx);
        f.typed(w, text, cx);
    };
    f.click(w, "bar-tools", cx);
    f.click(w, "bar-line", cx);
    fill(&f, "font-size", "20", cx);
    f.click(w, "page-files", cx);
    f.click(w, "hidden", cx);
    f.click(w, "add-color", cx);
    f.typed(w, "a.*", cx);
    f.click(w, "page-connections", cx);
    fill(&f, "timeout", "0", cx);
    // Something is wrong on this page, and it is shown again.
    f.click(w, "page-look", cx);
    f.click(w, "ok", cx);
    assert!(f.has(w, "timeout", cx));
    fill(&f, "timeout", "7", cx);
    f.click(w, "ok", cx);
    f.until(cx, "the closed window", |_, cx| cx.windows().len() == 1);
    assert!(!f.has(main, "pack", cx));
    assert_eq!(f.names(0, cx).len(), 4);
    cx.update(|cx| {
        let a = f.app.read(cx);
        assert_eq!(a.net.options.timeout, Duration::from_secs(7));
        assert_eq!((a.type_colors.len(), a.config.view.font_size), (1, 20));
        assert_eq!(f32::from(a.sides[0].row()), 31.);
    });
    let saved = f.read("config/config.toml");
    assert!(saved.contains("timeout_seconds = 7") && saved.contains("mask = \"a.*\""), "{saved}");
    // The hidden command line comes when it is called.
    assert!(!f.has(main, "command-line", cx));
    f.run(Command::CommandLine, cx);
    assert!(f.has(main, "command-line", cx));
}

#[gpui_kit::test]
fn history_is_limited_and_cleared(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |_| {});
    f.run(Command::Settings, cx);
    let w = f.tool(cx);
    let app = f.app.clone();
    app.update(cx, |a, _| {
        a.config.history.fields = 2;
        for v in ["1", "2", "3"] {
            a.keep_value("copy-to", v);
        }
        a.toggle_value(crate::commander::KEPT_MASKS, "*.rs");
        assert_eq!(a.earlier("copy-to"), ["3", "2"]);
    });
    f.click(w, "page-history", cx);
    f.click(w, "clear-history", cx);
    f.until(cx, "the empty history", |f, cx| {
        cx.update(|cx| f.app.read(cx).earlier("copy-to").is_empty())
    });
    app.update(cx, |a, _| {
        assert!(a.recent.is_empty());
        assert_eq!(a.earlier(crate::commander::KEPT_MASKS), ["*.rs"]);
    });
    assert!(f.read("config/state.toml").contains("*.rs"));
}

#[gpui_kit::test]
fn starts_in_the_chosen_directories(cx: &mut TestAppContext) {
    let f = Fixture::start(cx, |p, s| {
        s.paths.clear();
        s.config.startup = uc_core::config::Startup {
            fixed: true,
            left: p.join("left").display().to_string(),
            right: p.join("left/sub").display().to_string(),
        };
        s.state.left.tabs = vec![uc_core::config::TabState {
            path: VfsPath::local(p.join("right")).encode(),
            sort: Default::default(),
            locked: false,
            brief: true,
            home: None,
            thumbs: false,
        }];
    });
    assert_eq!(f.names(1, cx), ["deep"]);
    cx.update(|cx| {
        let p = f.app.read(cx).panel(0);
        assert!(p.brief && f.app.read(cx).sides[0].tabs.items.len() == 1);
    });
}

#[gpui_kit::test]
fn offers_the_chosen_answer_to_conflicts(cx: &mut TestAppContext) {
    let mut f = Fixture::start(cx, |p, s| {
        std::fs::write(p.join("right/a.txt"), "old").unwrap();
        s.config.on_conflict = uc_core::config::OnConflict::Skip;
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::Copy, cx);
    // Not hidden behind the button with the options.
    assert!(f.has(f.main, "conflict", cx));
    f.keys(f.main, "enter", cx);
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    assert_eq!(f.read("right/a.txt"), "old");
}

/// Enter in the field for another name takes that name.
#[gpui_kit::test]
fn typed_name_is_not_an_order_to_overwrite(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| std::fs::write(p.join("right/a.txt"), "old").unwrap());
    f.focus(0, "a.txt", cx);
    f.keys(f.main, "f5 enter", cx);
    f.until(cx, "the question", |f, cx| f.has(f.main, "overwrite", cx));
    f.keys(f.main, "secondary-a", cx);
    f.typed(f.main, "new.txt", cx);
    f.keys(f.main, "enter", cx);
    f.until(cx, "the copy", |f, _| f.read("right/new.txt") == "alpha\nbeta\n");
    assert_eq!(f.read("right/a.txt"), "old");
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    // Other buttons keep their Enter.
    f.keys(f.main, "f5 enter", cx);
    f.until(cx, "the question", |f, cx| f.has(f.main, "overwrite", cx));
    f.keys(f.main, "tab tab enter", cx);
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    assert_eq!(f.read("right/a.txt"), "old");
}

#[gpui_kit::test]
fn commands_do_not_run_where_there_is_no_directory(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "sub", cx);
    f.run(Command::Pack, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["sub.zip"]);
    f.focus(1, "sub.zip", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "its content", |f, cx| f.names(1, cx) == ["sub"]);
    let line = format!("echo x > \"{}\"", f.path("ran").display());
    let run = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update_window(main, |_, w, cx| {
            f.app.update(cx, |a, cx| {
                a.command_line.update(cx, |i, cx| i.set_value(line.clone(), w, cx));
                a.run_command_line(w, cx);
            })
        })
        .unwrap();
        cx.update(|cx| f.app.read(cx).command_line.read(cx).value().to_string())
    };
    assert_eq!(run(&f, cx), line);
    f.focus(0, "sub", cx);
    assert_eq!(run(&f, cx), "");
    f.until(cx, "the command", |f, _| f.path("ran").exists());
}

/// Somebody replaces the file while the user is typing its new name.
#[cfg(unix)]
#[gpui_kit::test]
fn renames_only_the_file_that_was_chosen(cx: &mut TestAppContext) {
    use std::os::unix::ffi::OsStrExt;
    let odd = std::ffi::OsStr::from_bytes(b"bad\xff.txt");
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "a.txt", cx);
    f.keys(main, "shift-f6 secondary-a", cx);
    f.typed(main, "new.txt", cx);
    std::fs::write(f.path("other"), "another").unwrap();
    std::fs::rename(f.path("other"), f.path("left/a.txt")).unwrap();
    f.keys(main, "enter", cx);
    f.until(cx, "the question", |f, cx| f.has(main, "retry", cx));
    assert_eq!(f.read("left/a.txt"), "another");
    f.click(main, "retry", cx);
    f.until(cx, "the new name", |f, _| f.read("left/new.txt") == "another");

    // The same with many at once.
    f.focus(0, "b.txt", cx);
    f.keys(main, "insert insert", cx);
    f.run(Command::MultiRename, cx);
    let w = f.tool(cx);
    f.keys(w, "secondary-a", cx);
    f.typed(w, "f[C]", cx);
    let ready = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update_window(w, |_, w, _| w.find("rename").disabled() != Some(true)).unwrap()
            && f.has(w, "rename", cx)
    };
    f.until(cx, "the preview", |f, cx| f.has(w, "rename", cx) && ready(f, cx));
    std::fs::write(f.path("other"), "another b").unwrap();
    std::fs::rename(f.path("other"), f.path("left/b.txt")).unwrap();
    f.click(w, "rename", cx);
    f.until(cx, "the warning", |f, cx| f.has(w, "ok", cx));
    assert_eq!(f.read("left/b.txt"), "another b");
    f.click(w, "ok", cx);
    f.until(cx, "the preview", |f, cx| !f.has(w, "ok", cx) && ready(f, cx));
    f.click(w, "rename", cx);
    f.until(cx, "all new names", |f, _| f.read("left/f1.txt") == "another b");

    // A name that cannot be typed is not damaged by Enter.
    if std::fs::write(f.path("left").join(odd), "x").is_err() {
        return;
    }
    cx.update_window(main, |_, w, cx| f.app.update(cx, |a, cx| a.refresh_all(w, cx))).unwrap();
    f.until(cx, "the odd name", |f, cx| f.names(0, cx).len() == 4);
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            a.focus_side(0, w, cx);
            assert!(a.panel_mut(0).focus_name(&odd.into()));
        })
    })
    .unwrap();
    f.keys(main, "shift-f6 enter", cx);
    f.until(cx, "nothing", |f, cx| cx.update(|cx| f.app.read(cx).sides[0].rename.is_none()));
    assert!(f.path("left").join(odd).exists());
}

#[gpui_kit::test]
fn odd_moments_are_explained(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    // The way back leads past what is gone, also out of a locked tab.
    std::fs::create_dir(f.path("left/gone")).unwrap();
    for d in ["left/sub", "left/gone", "left/sub/deep"] {
        f.go(0, d, cx);
    }
    std::fs::remove_dir(f.path("left/gone")).unwrap();
    f.focus(0, "c.txt", cx);
    cx.update(|cx| f.app.update(cx, |a, _| a.sides[0].tabs.current_mut().locked = true));
    f.run(Command::HistoryBack, cx);
    f.until(cx, "the way back", |f, cx| f.names(0, cx) == ["deep"]);
    f.run(Command::HistoryBack, cx);
    f.until(cx, "the first directory", |f, cx| f.names(0, cx).len() == 3);

    // Nothing opens for the row "..".
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            a.focus_side(0, w, cx);
            a.panel_mut(0).set_cursor(0);
        })
    })
    .unwrap();
    for c in [Command::MultiRename, Command::Copy, Command::Delete, Command::Pack] {
        f.run(c, cx);
        assert!(!f.has(main, "ok", cx), "{c:?}");
    }
    assert_eq!(cx.windows().len(), 1);

    // The directory of the other panel is on a disk that has been taken away.
    f.go(1, "right", cx);
    std::fs::remove_dir(f.path("right")).unwrap();
    f.focus(0, "a.txt", cx);
    f.keys(main, "f5 enter", cx);
    f.until(cx, "the question", |f, cx| f.has(main, "retry", cx));
    assert!(!f.path("right").exists());
    f.click(main, "retry", cx);
    f.until(cx, "the copy", |f, _| f.read("right/a.txt") == "alpha\nbeta\n");
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));

    // Dropped on a directory of the same panel, from a row that is not marked.
    f.focus(0, "a.txt", cx);
    f.keys(main, "insert", cx);
    let (from, to) = (f.row(0, "b.txt", cx), f.row(0, "sub", cx));
    f.drag(from, to, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the dropped file", |f, _| f.read("left/sub/b.txt") == "bbb");
    assert!(!f.path("left/sub/a.txt").exists());
}

#[test]
fn finds_the_manual() {
    use crate::commander::manual;
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    let write = |dir: &str, tag: &str| {
        let dir = root.path().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{tag}.html")), "").unwrap();
        dir.join(format!("{tag}.html"))
    };
    // Named in the message when there is none.
    assert_eq!(manual(&bin, "cs-CZ", ""), bin.join("manual"));
    let installed = write("share/doc/ultimatecommander/manual", "en-US");
    assert_eq!(manual(&bin, "cs-CZ", ""), installed);
    let czech = write("bin/manual", "cs-CZ");
    assert_eq!(manual(&bin, "cs-CZ", ""), czech);
    assert_eq!(manual(&bin, "xx", ""), installed);
    let place = write("bin/manual", "en-US.onedrive");
    assert_eq!(manual(&bin, "cs-CZ", "onedrive"), place);
}

#[gpui_kit::test]
fn tells_about_a_new_version(cx: &mut TestAppContext) {
    use uc_net::releases::Release;
    let mut f = Fixture::new(cx);
    let main = f.main;
    let found = |list: &[&str]| -> Vec<Release> {
        let one = |v: &&str| Release {
            version: v.parse().unwrap(),
            date: "2027-01-10".into(),
            notes: "* **new** thing".into(),
        };
        list.iter().map(one).collect()
    };
    let answer = |f: &Fixture, found, asked, cx: &mut TestAppContext| {
        cx.update_window(main, |_, w, cx| {
            f.app.update(cx, |a, cx| a.checked(found, asked, w, cx));
            w.render_frame(cx);
            (w.has_active_dialog(cx), w.notifications(cx).len())
        })
        .unwrap()
    };
    let error = || Err(uc_core::VfsError::io("no network"));
    // By itself it only says something when there is a new version, and does
    // not take the keyboard.
    assert_eq!(answer(&f, error(), false, cx), (false, 0));
    assert_eq!(cx.update(|cx| f.app.read(cx).updates_checked), 0);
    assert_eq!(answer(&f, Ok(found(&[])), false, cx), (false, 0));
    let state = uc_core::config::load::<uc_core::config::State>(&f.path("config/state.toml"));
    let now = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    let stored = state.unwrap().updates_checked;
    assert!((now - 60..=now).contains(&stored), "{stored} {now}");
    assert_eq!(cx.update(|cx| f.app.read(cx).updates_checked), stored);
    assert_eq!(answer(&f, Ok(found(&["9.1.0", "9.0.0"])), false, cx), (false, 1));
    assert!(answer(&f, Ok(found(&["9.1.0", "9.0.0"])), true, cx).0);
    f.keys(main, "escape", cx);
    f.until(cx, "the end of the dialog", |f, cx| {
        let open = cx.update_window(f.main, |_, w, cx| w.has_active_dialog(cx));
        !open.unwrap()
    });
    assert_eq!(answer(&f, error(), true, cx), (false, 2));
}

/// Other windows show things of the main one. Its work must not end up there,
/// nor get lost with them.
#[gpui_kit::test]
fn work_stays_in_its_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.run(Command::Settings, cx);
    let w = f.tool(cx);
    // The answers come after the window is gone.
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| a.run(Command::Refresh, w, cx));
    })
    .unwrap();
    cx.update_window(w, |_, w, cx| {
        w.render_frame(cx);
        w.remove_window();
    })
    .unwrap();
    assert!(cx.update(|cx| f.app.read(cx).sides.iter().any(|s| s.loading)));
    f.until(cx, "the listing", |f, cx| {
        cx.update(|cx| f.app.read(cx).sides.iter().all(|s| !s.loading))
    });
    // The same with a window that stays: the question belongs to the main one.
    f.run(Command::Settings, cx);
    let w = f.tool(cx);
    cx.update_window(w, |_, w, cx| w.render_frame(cx)).unwrap();
    let asked = std::rc::Rc::new(std::cell::Cell::new(None));
    let got = asked.clone();
    cx.update_window(main, |_, window, cx| {
        f.app.update(cx, |_, cx| {
            cx.later(window, move |_, window, _| got.set(Some(window.window_handle())));
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(asked.get() == Some(main));
}

#[gpui_kit::test]
fn a_file_is_chosen_in_the_dialog_of_the_system(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    let file = f.path("left/a.txt");
    // Giving up leaves the field as it was.
    for (chosen, want) in [(None, "old".into()), (Some(file.clone()), file.display().to_string())] {
        let got = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = got.clone();
        cx.update_window(main, |_, window, cx| {
            crate::form::Form::new("Import".into())
                .field(crate::form::file("file", "File".into(), "old"))
                .button("ok", "OK".into())
                .open(window, cx, move |_, v, _, _| {
                    *result.borrow_mut() = Some(v.text("file"));
                    Ok(())
                });
        })
        .unwrap();
        cx.run_until_parked();
        f.click(main, "find-file", cx);
        cx.simulate_path_prompt_response(|o| {
            assert!(o.files && !o.directories && !o.multiple);
            chosen.map(|c| vec![c])
        });
        cx.run_until_parked();
        f.click(main, "ok", cx);
        f.until(cx, "the answer", |_, _| got.borrow().is_some());
        assert_eq!(got.take(), Some(want));
    }
}

/// Between panels, archives and other programs.
#[gpui_kit::test]
fn drags_files_everywhere(cx: &mut TestAppContext) {
    use crate::pane::DraggedFiles;
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "sub", cx);
    f.run(Command::Pack, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["sub.zip"]);
    f.focus(1, "sub.zip", cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the content", |f, cx| f.names(1, cx) == ["sub"]);
    let below = point(px(0.), px(200.));

    // Dropped by another program when the keyboard was used last.
    let (outside, at) = (f.path("config/new.txt"), f.row(1, "sub", cx) + below);
    std::fs::write(&outside, "new").unwrap();
    cx.update_window(main, |_, w, cx| {
        w.render_frame(cx);
        let paths = ExternalPaths([outside].into_iter().collect());
        for e in [
            FileDropEvent::Entered { position: at, paths },
            FileDropEvent::Pending { position: at },
            FileDropEvent::Submit { position: at },
        ] {
            w.dispatch_event(PlatformInput::FileDrop(e), cx);
            w.render_frame(cx);
        }
    })
    .unwrap();
    f.until(cx, "the question", |f, cx| f.has(main, "to", cx));
    f.keys(main, "enter", cx);
    f.until(cx, "the new file", |f, cx| f.names(1, cx) == ["sub", "new.txt"]);

    // Out of the archive.
    let (from, to) = (f.row(1, "new.txt", cx), f.row(0, "b.txt", cx) + below);
    f.drag(from, to, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the unpacked file", |f, cx| f.names(0, cx).contains(&"new.txt".into()));
    assert_eq!(f.read("left/new.txt"), "new");

    // Other programs get files of the disk, and copies of those in an archive.
    let given = |side: usize, f: &Fixture, cx: &mut TestAppContext| {
        let d =
            DraggedFiles { side, label: String::new(), single: None, taken: Default::default() };
        cx.update(|cx| d.local(f.app.read(cx)))
    };
    f.focus(1, "new.txt", cx);
    f.until(cx, "the copy", |f, cx| given(1, f, cx).is_some());
    let copy = given(1, &f, cx).unwrap().remove(0).0;
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "new");
    f.focus(0, "sub", cx);
    assert_eq!(given(0, &f, cx), Some(vec![(f.path("left/sub"), true)]));

    // All files marked with the left button go, and a click unmarks them.
    cx.update(|cx| f.app.update(cx, |a, _| a.config.mark_with = uc_core::config::MarkButton::Left));
    f.focus(0, "a.txt", cx);
    f.keys(main, "insert insert", cx);
    let marked = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).panel(0).selected_count())
    };
    let (from, to) = (f.row(0, "a.txt", cx), f.row(0, "sub", cx));
    f.drag(from, to, cx);
    assert_eq!(marked(&f, cx), 2);
    assert_eq!(given(0, &f, cx).map(|l| l.len()), Some(2));
    f.keys(main, "enter", cx);
    f.until(cx, "both files", |f, _| {
        ["a.txt", "b.txt"].iter().all(|n| f.path(&format!("left/sub/{n}")).exists())
    });
    f.until(cx, "the end", |f, cx| cx.update(|cx| f.app.read(cx).jobs.active() == 0));
    f.focus(0, "a.txt", cx);
    f.keys(main, "insert insert", cx);
    let at = f.row(0, "a.txt", cx);
    cx.update_window(main, |_, w, cx| {
        w.render_frame(cx);
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
    })
    .unwrap();
    assert_eq!(marked(&f, cx), 0);

    // The right button asks what to do.
    std::fs::write(f.path("left/r.txt"), "r").unwrap();
    f.focus(1, "new.txt", cx);
    f.run(Command::GoUp, cx);
    f.until(cx, "the directory", |f, cx| f.names(1, cx).contains(&"sub.zip".into()));
    f.focus_side(0, cx);
    f.run(Command::Refresh, cx);
    f.until(cx, "the file", |f, cx| f.names(0, cx).contains(&"r.txt".into()));
    let (from, to) = (f.row(0, "r.txt", cx), f.row(1, "sub.zip", cx) + below);
    let right = |from, to: Point<Pixels>, cx: &mut TestAppContext| {
        cx.update_window(main, |_, w, cx| {
            w.render_frame(cx);
            w.pointer_down(from, MouseButton::Right, cx);
            for at in [from + point(px(9.), px(0.)), to, to] {
                w.pointer_move(at, Some(MouseButton::Right), cx);
                w.render_frame(cx);
            }
            w.pointer_up(to, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    right(from, to, cx);
    f.keys(main, "down down enter", cx);
    f.until(cx, "the question", |f, cx| f.has(main, "to", cx));
    f.keys(main, "enter", cx);
    f.until(cx, "the moved file", |f, _| {
        f.read("right/r.txt") == "r" && !f.path("left/r.txt").exists()
    });
    // Without moving it is the usual menu, elsewhere it is nothing.
    f.focus(0, "a.txt", cx);
    let from = f.row(0, "a.txt", cx);
    right(from, point(px(500.), px(110.)), cx);
    assert!(cx.update(|cx| f.app.read(cx).menu.is_none()));

    // A file on a tab, with Shift; then the tab goes to the other panel.
    f.run(Command::NewTab, cx);
    f.go(0, "left/sub", cx);
    f.until(cx, "sub", |f, cx| f.names(0, cx).contains(&"deep".into()));
    let tab = |f: &Fixture, i: usize, cx: &mut TestAppContext| {
        cx.update_window(main, |_, w, cx| w.render_frame(cx)).unwrap();
        cx.update(|cx| {
            let s = &f.app.read(cx).sides[0];
            s.tab_scroll.bounds_for_item(i).unwrap().center() + s.tab_scroll.offset()
        })
    };
    let (from, to) = (f.row(0, "a.txt", cx), tab(&f, 0, cx));
    std::fs::remove_file(f.path("left/a.txt")).unwrap();
    f.drag(from, to, cx);
    f.until(cx, "the question", |f, cx| f.has(main, "to", cx));
    f.keys(main, "enter", cx);
    f.until(cx, "the copy", |f, _| f.path("left/a.txt").exists());
    let (from, to) = (tab(&f, 1, cx), f.row(1, "r.txt", cx) - point(px(60.), px(80.)));
    f.drag(from, to, cx);
    f.until(cx, "the tab", |f, cx| f.names(1, cx).contains(&"deep".into()));
    cx.update(|cx| {
        let s = &f.app.read(cx).sides;
        assert_eq!((s[0].tabs.items.len(), s[1].tabs.items.len()), (1, 2));
    });
}

/// Each choice of the settings changes what a key or the mouse does.
#[gpui_kit::test]
fn choices_change_keys_and_mouse(cx: &mut TestAppContext) {
    use uc_core::config::{Confirm, QuickSearch};
    let mut f = Fixture::start(cx, |p, s| {
        std::fs::write(p.join("left/p.zip"), "").unwrap();
        s.config.quick_search = QuickSearch::Alt;
        s.config.search_inside = true;
        s.config.bars.command_line = false;
        s.config.tabs.show_single = false;
        s.config.tabs.at_end = true;
        s.config.single_click = true;
        s.config.delete_to_trash = false;
        s.config.confirm_delete = Confirm::Directories;
        s.config.view.ignore = "p.*".into();
    });
    let main = f.main;
    // Out of sight, whatever else is shown.
    assert_eq!(f.names(0, cx), ["sub", "a.txt", "b.txt"]);
    let current = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).here().current().map(|e| e.display_name()))
    };
    // With Alt the letters search, and go on without it.
    f.keys(main, "alt-t", cx);
    assert_eq!(current(&f, cx).as_deref(), Some("a.txt"));
    f.keys(main, "escape alt-b", cx);
    f.typed(main, ".", cx);
    assert_eq!(current(&f, cx).as_deref(), Some("b.txt"));
    cx.update(|cx| assert_eq!(f.app.read(cx).sides[0].quick, "b."));
    f.keys(main, "escape", cx);
    // Alone they belong to the command line, which comes along.
    assert!(!f.has(main, "command-line", cx));
    f.typed(main, "l", cx);
    f.typed(main, "s", cx);
    assert!(f.has(main, "command-line", cx));
    cx.update(|cx| assert_eq!(f.app.read(cx).command_line.read(cx).value(), "ls"));
    f.keys(main, "escape", cx);

    // The line with tabs comes with the second one, which is the last.
    assert!(!f.has(main, "new-tab", cx));
    f.run(Command::NewTab, cx);
    assert!(f.has(main, "new-tab", cx));
    f.run(Command::PrevTab, cx);
    f.run(Command::NewTab, cx);
    cx.update(|cx| {
        let t = &f.app.read(cx).sides[0].tabs;
        assert_eq!((t.active, t.items.len()), (2, 3));
    });
    f.run(Command::CloseAllTabs, cx);

    // Files go for good and without a question, directories do not.
    f.focus(0, "b.txt", cx);
    f.run(Command::Delete, cx);
    f.until(cx, "the deleted file", |f, _| !f.path("left/b.txt").exists());
    f.focus(0, "sub", cx);
    f.run(Command::Delete, cx);
    f.until(cx, "the question", |f, cx| {
        cx.update_window(f.main, |_, w, cx| w.has_active_dialog(cx)).unwrap()
    });
    f.keys(main, "escape", cx);
    assert!(f.path("left/sub").exists());

    // One click is enough. Without the line of tabs the files are higher.
    let at = f.row(0, "sub", cx) - point(px(0.), px(24.));
    cx.update_window(main, |_, w, cx| {
        w.render_frame(cx);
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
    })
    .unwrap();
    f.until(cx, "the directory", |f, cx| f.names(0, cx) == ["deep"]);
}

#[gpui_kit::test]
fn dropped_files_are_copied_at_once(cx: &mut TestAppContext) {
    let mut f = Fixture::start(cx, |_, s| {
        s.config.confirm_drop = false;
        s.config.follow_changes = false;
    });
    let from = f.row(0, "a.txt", cx);
    let to = from + point(px(600.), px(100.));
    f.drag(from, to, cx);
    f.until(cx, "the copy", |f, _| f.path("right/a.txt").exists());
    // Nobody tells about changes of other programs.
    cx.update(|cx| assert!(f.app.read(cx).sides.iter().all(|s| s.watched.is_none())));
}

/// Names, columns and colours of the lists.
#[gpui_kit::test]
fn choices_change_the_lists(cx: &mut TestAppContext) {
    use uc_core::config::DirStyle;
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.run(Command::Settings, cx);
    let w = f.tool(cx);
    f.click(w, "page-files", cx);
    for id in ["joined-ext", "seconds"] {
        f.click(w, id, cx);
    }
    f.click(w, "brief-width", cx);
    f.keys(w, "secondary-a", cx);
    f.typed(w, "7", cx);
    // Too narrow: the page stays, with the reason.
    f.click(w, "page-system", cx);
    f.click(w, "clone", cx);
    f.click(w, "ignore-hour", cx);
    f.click(w, "ok", cx);
    assert!(f.has(w, "brief-width", cx));
    f.click(w, "brief-width", cx);
    f.keys(w, "secondary-a", cx);
    f.typed(w, "300", cx);
    f.click(w, "ok", cx);
    f.until(cx, "the closed window", |_, cx| cx.windows().len() == 1);
    cx.update(|cx| {
        let c = &f.app.read(cx).config;
        assert!(!c.io.use_clone && c.io.ignore_hour && c.view.seconds);
        assert_eq!((c.view.brief_width, f.app.read(cx).columns()[0]), (300, px(0.)));
    });

    let app = f.app.clone();
    cx.update_window(main, |_, w, cx| {
        app.update(cx, |a, cx| {
            let v = &mut a.config.view;
            (v.directories, v.icon_size) = (DirStyle::Brackets, 32);
            v.light.text = "#112233".into();
            v.light.cursor = "#000080".into();
            v.dark = v.light.clone();
            a.apply_config(w, cx);
            // The icon needs higher rows.
            assert_eq!(a.sides[0].row(), px(36.));
            let (c, usual) = (a.list_colors(cx), colors(cx));
            assert_eq!(c.text, rgb(0x112233).into());
            assert_eq!((c.cursor_text, c.panel), (rgb(0xffffff).into(), usual.panel));
        });
        // Styles of names are only for the eyes.
        w.render_frame(cx);
    })
    .unwrap();
    assert_eq!(f.names(0, cx), ["sub", "a.txt", "b.txt"]);
    f.run(Command::ViewBrief, cx);
    cx.update_window(main, |_, w, cx| w.render_frame(cx)).unwrap();
    f.until(cx, "the brief view", |f, cx| cx.update(|cx| f.app.read(cx).sides[0].grid().1 == 1));
}

/// Nobody knows how many digits there are behind dots.
#[gpui_kit::test]
fn sizes_get_units_when_they_do_not_fit(cx: &mut TestAppContext) {
    use uc_core::format::{grouped, human_size};
    let f = Fixture::new(cx);
    cx.update_window(f.main, |_, w, _| {
        let n = 1_234_567_890;
        let text = |room| crate::widgets::size_text(n, "≥ ", px(room), true, w);
        assert_eq!(text(500.), format!("≥ {}", grouped(n)));
        assert_eq!(text(75.), format!("≥ {}", human_size(n)));
        // The least there is, however narrow.
        assert_eq!(text(3.), "≥ 1 GB");
    })
    .unwrap();
}

/// The tool bar has what the user wants there, also programs.
#[gpui_kit::test]
fn tool_bar_is_changed(cx: &mut TestAppContext) {
    use uc_core::config::{ToolButton, ToolProgram};
    let mut f = Fixture::new(cx);
    let main = f.main;
    let buttons = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).config.bars.buttons.clone())
    };
    // Two commands are on the bar already, so nothing is added twice.
    let settings = uc_core::keymap::Command::Settings;
    f.run(Command::ToolBar, cx);
    f.click(main, "tool-filter", cx);
    f.typed(main, "synchronize dir", cx);
    f.click(main, "tool-add", cx);
    f.click(main, "ok", cx);
    assert_eq!(buttons(&f, cx), None);

    // A new one, a line and a program.
    f.run(Command::ToolBar, cx);
    f.click(main, "tool-filter", cx);
    f.typed(main, "swap", cx);
    f.click(main, "tool-add", cx);
    f.click(main, "tool-line", cx);
    f.click(main, "tool-up", cx);
    f.click(main, "tool-program", cx);
    let line = match cfg!(windows) {
        true => "echo %N> done.txt",
        false => "printf %%s %N > done.txt",
    };
    f.typed(main, line, cx);
    f.click(main, "ok", cx);
    f.until(cx, "no dialog", |f, cx| !f.has(main, "ok", cx));
    let list = buttons(&f, cx).unwrap();
    let tail = |s: &str| ToolButton::Command(s.into());
    let program = ToolButton::Program(ToolProgram { command: line.into(), ..Default::default() });
    assert_eq!(
        list[list.len() - 4..],
        [tail(settings.id()), tail(ToolButton::LINE), program.clone(), tail("swap-panels")]
    );
    assert!(f.has(main, "swap-panels", cx));
    let text = f.read("config/config.toml");
    assert!(text.contains("swap-panels") && text.contains("done.txt"), "{text}");

    f.focus(0, "a.txt", cx);
    let ToolButton::Program(p) = program else { unreachable!() };
    let app = f.app.clone();
    cx.update_window(main, |_, w, cx| app.update(cx, |a, cx| a.run_tool(&p, w, cx))).unwrap();
    f.until(cx, "the program", |f, _| f.read("left/done.txt").trim() == "a.txt");

    // A directory dropped on the bar is a button that goes there.
    let from = f.row(0, "sub", cx);
    f.drag(from, point(px(1150.), px(40.)), cx);
    f.until(cx, "the button", |f, cx| buttons(f, cx).unwrap().len() == list.len() + 1);
    let Some(ToolButton::Program(p)) = buttons(&f, cx).unwrap().pop() else { panic!() };
    assert_eq!(p.name, "sub");
    cx.update_window(main, |_, w, cx| app.update(cx, |a, cx| a.run_tool(&p, w, cx))).unwrap();
    f.until(cx, "the directory", |f, cx| f.names(0, cx) == ["deep"]);

    // From its menu a button goes away.
    let at = cx
        .update_window(main, |_, w, cx| {
            w.render_frame(cx);
            w.find("swap-panels").bounds().center()
        })
        .unwrap();
    cx.update_window(main, |_, w, cx| {
        w.pointer_down(at, MouseButton::Right, cx);
        w.pointer_up(at, MouseButton::Right, cx);
    })
    .unwrap();
    f.keys(main, "down down enter", cx);
    f.until(cx, "it is gone", |f, cx| !f.has(main, "swap-panels", cx));
    f.run(Command::ToolBar, cx);
    f.click(main, "tool-usual", cx);
    f.click(main, "ok", cx);
    assert_eq!(buttons(&f, cx), None);
}

/// The arrow opens a branch of the tree and does not go there.
#[gpui_kit::test]
fn arrows_of_the_tree_only_open_branches(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| std::fs::create_dir_all(p.join("left/sub/deep")).unwrap());
    f.run(Command::TreePanel, cx);
    let left = VfsPath::local(f.path("left"));
    let line = |f: &Fixture, p: &VfsPath, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).tree.as_ref().unwrap().read(cx).line_of(p))
    };
    let (sub, deep) = (left.join("sub"), left.join("sub").join("deep"));
    f.until(cx, "the tree", |f, cx| line(f, &sub, cx).is_some());
    for open in [true, false] {
        let i = line(&f, &sub, cx).unwrap();
        cx.update_window(f.main, |_, w, cx| {
            w.render_frame(cx);
            w.click(("arrow", i), cx);
        })
        .unwrap();
        cx.run_until_parked();
        f.until(cx, "the branch", |f, cx| line(f, &deep, cx).is_some() == open);
        assert_eq!(cx.update(|cx| f.app.read(cx).place(0).1), left);
    }
}

#[gpui_kit::test]
fn tabs_and_filters_stay_in_order(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    // What cannot be opened leaves no other tab behind.
    cx.update(|cx| f.app.update(cx, |a, _| a.sides[0].tabs.current_mut().locked = true));
    let tabs = |f: &Fixture, cx: &mut TestAppContext| {
        cx.update(|cx| f.app.read(cx).sides[0].tabs.items.len())
    };
    let to = VfsPath::local(f.path("left/a.txt"));
    cx.update_window(main, |_, w, cx| {
        f.app.update(cx, |a, cx| {
            let vfs = a.place(0).0;
            a.go(0, vfs, to, Goto::Normal(None), w, cx);
        })
    })
    .unwrap();
    f.until(cx, "the error", |f, cx| !cx.update(|cx| f.app.read(cx).sides[0].loading));
    assert_eq!(tabs(&f, cx), 1);
    f.go(0, "left/sub", cx);
    assert_eq!(tabs(&f, cx), 2);
    f.go(0, "left", cx);

    f.run(Command::QuickFilter, cx);
    assert!(cx.update(|cx| f.app.read(cx).sides[0].filter.is_some()));
    f.run(Command::SwapPanels, cx);
    cx.update(|cx| assert!(f.app.read(cx).sides.iter().all(|s| s.filter.is_none())));
}

#[test]
fn commands_that_only_go_somewhere() {
    use crate::toolbar::{directory_of, goes_to};
    for (command, to) in [
        ("cd ~/x y", Some("~/x y")),
        ("cd", Some("~")),
        ("cd '/a && b'", Some("'/a && b'")),
        ("cd ~/project && git pull", None),
        ("cd \"/a b\" && echo \"c\"", None),
        ("cdrecord x", None),
    ] {
        assert_eq!(goes_to(command), to, "{command}");
    }
    for (command, to) in [
        ("cd..", Some("..")),
        ("CD\\", Some("\\")),
        ("CD Projects", Some("Projects")),
        ("cd /d D:\\data", Some("D:\\data")),
        ("cd /data", Some("/data")),
        ("cdrecord x", None),
        ("CDEX.exe", None),
    ] {
        assert_eq!(directory_of(command, true), to, "{command}");
    }
    assert_eq!(directory_of("cd..", false), None);
}

#[gpui_kit::test]
fn a_preset_of_searching_is_saved_by_enter(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.run(Command::Search, cx);
    let w = f.tool(cx);
    f.typed(w, "*.txt", cx);
    f.click(w, "presets", cx);
    f.click(w, "preset", cx);
    f.typed(w, "Texts", cx);
    f.keys(w, "enter", cx);
    let dir = cx.update(|cx| f.app.read(cx).dir.clone());
    let saved = std::fs::read_to_string(dir.join("search-presets.toml")).unwrap();
    assert!(saved.contains("Texts") && saved.contains("*.txt"), "{saved}");
    assert_eq!(cx.update(|cx| f.app.read(cx).jobs.active()), 0);
}

/// A file may be one line of any length.
#[gpui_kit::test]
fn differences_and_words_in_very_long_lines(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        let line = |s: &str| format!("{}{s} needle{}", "x ".repeat(100_000), " y".repeat(50_000));
        std::fs::write(p.join("left/a.txt"), line("one")).unwrap();
        std::fs::write(p.join("right/a.txt"), line("two")).unwrap();
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::CompareContent, cx);
    let w = f.tool(cx);
    f.until(cx, "the comparison", |_, cx| {
        cx.update(|cx| crate::compare::shown(w, cx)).shift > 199_000.
    });
    let before = cx.update(|cx| crate::compare::shown(w, cx)).shift;
    f.keys(w, "left", cx);
    assert_eq!(cx.update(|cx| crate::compare::shown(w, cx)).shift, before - 8.);
    f.keys(w, "escape", cx);

    f.run(Command::View, cx);
    let w = f.tool(cx);
    f.until(cx, "the text", |_, cx| !cx.update(|cx| crate::lister::seen(w, cx)).0.is_empty());
    f.keys(w, "f7", cx);
    f.typed(w, "needle", cx);
    f.keys(w, "enter", cx);
    f.until(cx, "the word", |_, cx| {
        cx.update_window(w, |_, w, cx| w.render_frame(cx)).unwrap();
        let (lines, found, _) = cx.update(|cx| crate::lister::seen(w, cx));
        found == Some(200_004..200_010) && lines.iter().any(|l| l.contains("needle"))
    });
}

/// Whatever ends the typing, the line stays; only Esc drops it.
#[gpui_kit::test]
fn a_typed_line_is_not_lost(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        std::fs::write(p.join("left/a.txt"), "one\nsame\ntwo\nsame\nthree\n").unwrap();
        std::fs::write(p.join("right/a.txt"), "ONE\nsame\nTWO\nsame\nTHREE\n").unwrap();
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::CompareContent, cx);
    let w = f.tool(cx);
    let shown = |cx: &mut TestAppContext| cx.update(|cx| crate::compare::shown(w, cx));
    // Only an active window tells that something has lost the focus.
    cx.update_window(w, |_, w, _| w.activate_window()).unwrap();
    f.until(cx, "the comparison", |_, cx| shown(cx).blocks == 3);
    let typed = |f: &Fixture, line: usize, text: &str, cx: &mut TestAppContext| {
        cx.update(|cx| crate::compare::edit(w, 1, line, cx));
        f.keys(w, "secondary-a", cx);
        f.typed(w, text, cx);
    };
    // The difference that is chosen stays chosen, although one before it is gone.
    f.keys(w, "f8", cx);
    f.keys(w, "f8", cx);
    assert_eq!(shown(cx).block, Some(2));
    typed(&f, 0, "one", cx);
    f.click(w, "find", cx);
    f.until(cx, "the line", |_, cx| shown(cx).blocks == 2 && !shown(cx).busy);
    assert_eq!(shown(cx).block, Some(1));
    f.click(w, "swap", cx);
    f.until(cx, "the other order", |_, cx| !shown(cx).busy);
    assert_eq!(shown(cx).block, Some(1));
    f.click(w, "swap", cx);
    f.until(cx, "the first order", |_, cx| !shown(cx).busy);

    typed(&f, 2, "nothing", cx);
    f.keys(w, "escape", cx);
    typed(&f, 2, "a longer line", cx);
    f.keys(w, "secondary-s", cx);
    let stored = "one\nsame\na longer line\nsame\nTHREE\n";
    f.until(cx, "the file", |f, cx| f.read("right/a.txt") == stored && !shown(cx).busy);
    assert_eq!(shown(cx).sizes[1], stored.len() as u64);

    // Buttons do not take the focus from the line. Undo takes back the typing.
    typed(&f, 2, "kept", cx);
    f.click(w, "to-right", cx);
    f.until(cx, "the kept line", |_, cx| !shown(cx).busy);
    f.keys(w, "secondary-s", cx);
    f.until(cx, "the file", |f, cx| f.read("right/a.txt").contains("kept") && !shown(cx).busy);
    typed(&f, 2, "dropped", cx);
    f.click(w, "undo", cx);
    f.keys(w, "secondary-s", cx);
    f.until(cx, "nothing", |f, cx| f.read("right/a.txt").contains("kept") && !shown(cx).busy);

    typed(&f, 4, "three", cx);
    f.click(w, "case", cx);
    f.until(cx, "the comparison", |_, cx| shown(cx).blocks == 1 && !shown(cx).busy);
    typed(&f, 2, "two", cx);
    f.keys(w, "enter", cx);
    f.until(cx, "no difference", |_, cx| shown(cx).blocks == 0 && !shown(cx).busy);
    assert!(shown(cx).same);
}

#[gpui_kit::test]
fn finds_and_wraps_in_the_viewer(cx: &mut TestAppContext) {
    let mut f = Fixture::with(cx, |p| {
        let far = format!("{}ŽLUŤ konec", "x ".repeat(1500));
        let paragraph = format!("{}\n", "slovo ".repeat(100));
        let text = format!("začátek\n{far}\n{}poslední", paragraph.repeat(60));
        std::fs::write(p.join("left/a.txt"), text).unwrap();
    });
    f.focus(0, "a.txt", cx);
    f.run(Command::View, cx);
    let w = f.tool(cx);
    let seen = |cx: &mut TestAppContext| {
        cx.update_window(w, |_, w, cx| w.render_frame(cx)).unwrap();
        cx.update(|cx| crate::lister::seen(w, cx))
    };
    f.until(cx, "the text", |_, cx| !seen(cx).0.is_empty());
    let text = f.read("left/a.txt");
    let at = text.find("ŽLUŤ").unwrap() as u64;
    // In whatever case, and far to the right.
    f.keys(w, "f7", cx);
    f.typed(w, "žluť", cx);
    f.keys(w, "enter", cx);
    f.until(cx, "the word", |_, cx| seen(cx).1 == Some(at..at + 6));
    assert!(seen(cx).2 > 1000.);
    f.keys(w, "w", cx);
    let lines = seen(cx).0;
    assert!(lines.iter().all(|l| l.chars().count() < 300) && lines.len() > 10);
    // One page follows the other, to the very end.
    f.keys(w, "home", cx);
    let mut all = String::new();
    for _ in 0..200 {
        let (lines, ..) = seen(cx);
        let page = lines.len() - 2;
        if lines.last().is_some_and(|l| l == "poslední") {
            all += &lines.concat();
            break;
        }
        all += &lines[..page - 1].concat();
        f.keys(w, "pagedown", cx);
    }
    assert_eq!(all, text.replace('\n', ""));
    f.keys(w, "home", cx);
    f.keys(w, "end", cx);
    assert_eq!(seen(cx).0.last().unwrap(), "poslední");
}
