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
                panic!("timed out waiting for {what}; left, right, windows: {state:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn names(&self, side: usize, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| self.app.read(cx).panel(side).visible().map(|e| e.display_name()).collect())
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

    fn click(&self, window: AnyWindowHandle, id: &'static str, cx: &mut TestAppContext) {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            w.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn has(&self, window: AnyWindowHandle, id: &'static str, cx: &mut TestAppContext) -> bool {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            w.try_find(id).is_some()
        })
        .unwrap()
    }

    /// What the open dialog says.
    fn notes(&self, cx: &mut TestAppContext) -> String {
        cx.update_window(self.main, |_, w, cx| {
            w.render_frame(cx);
            let notes = w.find_all_by_role(Role::Paragraph);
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
    let mut f = Fixture::start(cx, |_, start| start.config.confirm_delete = false);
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

/// Nothing can be stored back into an archive by itself, so the changed copy is
/// the only place where the work is.
#[gpui_kit::test]
fn a_changed_copy_from_an_archive_is_kept(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let main = f.main;
    f.focus(0, "sub", cx);
    f.run(Command::Pack, cx);
    f.keys(main, "enter", cx);
    f.until(cx, "the archive", |f, cx| f.names(1, cx) == ["sub.zip"]);
    f.focus(1, "sub.zip", cx);
    for level in ["sub", "deep", "c.txt"] {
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
        assert!(f.notes(cx).contains(archive), "{}", f.notes(cx));
        f.typed(main, password, cx);
        f.keys(main, "enter", cx);
        f.until(cx, "the answer", |f, cx| f.has(main, "ok", cx));
    }
    assert!(!f.has(main, "password", cx));
    assert_eq!(f.notes(cx), t!("test-ok", what = t!("files", count = 2)));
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
    assert_eq!(manual(&bin, "cs-CZ"), bin.join("manual"));
    let installed = write("share/doc/ultimatecommander/manual", "en-US");
    assert_eq!(manual(&bin, "cs-CZ"), installed);
    let czech = write("bin/manual", "cs-CZ");
    assert_eq!(manual(&bin, "cs-CZ"), czech);
    assert_eq!(manual(&bin, "xx"), installed);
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

    // Other programs get files of the disk, but nothing from an archive.
    let given = |side: usize, f: &Fixture, cx: &mut TestAppContext| {
        let d = DraggedFiles { side, label: String::new(), single: None };
        cx.update(|cx| d.local(f.app.read(cx)))
    };
    f.focus(1, "new.txt", cx);
    assert_eq!(given(1, &f, cx), None);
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
}
