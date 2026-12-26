//! Permissions, owner, group and time of the marked files; on Windows and macOS
//! their attributes.

use crate::{
    commander::Commander,
    dialogs::what,
    form::{self, Form},
    jobs::Show,
    prelude::*,
    volumes::show_properties,
};
use component::{
    IndexPath,
    searchable_list::SearchableListItem,
    select::{SearchableVec, Select, SelectState},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uc_core::{Account, Accounts, FileEntry, VfsRef, format};
use uc_io::security::{AccessList, Rights, access_list};
use uc_ops::{
    Start,
    attributes::{Change, Skip, symbolic},
};

/// `None`: the marked files differ.
type Bit = Option<bool>;

/// Read only, hidden, system, archive, compressed.
#[cfg(not(target_os = "macos"))]
const DOS: [(u32, &str); 5] =
    [(1, "dos-r"), (2, "dos-h"), (4, "dos-s"), (32, "dos-a"), (0x800, "dos-c")];
/// `UF_HIDDEN`, `UF_IMMUTABLE`
#[cfg(target_os = "macos")]
const DOS: [(u32, &str); 2] = [(0x8000, "dos-h"), (2, "locked")];

#[derive(Clone)]
struct Choice {
    id: Option<u32>,
    title: SharedString,
}

impl SearchableListItem for Choice {
    type Value = Option<u32>;
    fn title(&self) -> SharedString {
        self.title.clone()
    }
    fn value(&self) -> &Option<u32> {
        &self.id
    }
}

type List = Entity<SelectState<SearchableVec<Choice>>>;

pub struct Attributes {
    vfs: VfsRef,
    items: Vec<FileEntry>,
    /// As it was and as it is wanted; `None` where there are no permissions.
    mode: Option<([Bit; 12], [Bit; 12])>,
    dos: Option<([Bit; DOS.len()], [Bit; DOS.len()])>,
    octal: Entity<InputState>,
    /// All bits were given by a number.
    typed: bool,
    /// The common owner and group.
    owner: (Option<u32>, Option<u32>),
    accounts: Option<Accounts>,
    lists: [List; 2],
    time: Entity<InputState>,
    set_time: bool,
    /// Who may do what on Windows, for a single file.
    access: Option<Result<AccessList, String>>,
    /// Give up everything that does not come from the directory above.
    reset_access: bool,
    deep: bool,
    exact: bool,
    skip: Skip,
    /// Do it as the administrator; `None` where the system cannot.
    admin: Option<bool>,
    _subscription: Subscription,
}

fn common<T: PartialEq>(mut all: impl Iterator<Item = T>) -> Option<T> {
    let first = all.next()?;
    all.all(|x| x == first).then_some(first)
}

fn bits<const N: usize>(values: &[u32], bit: impl Fn(usize) -> u32) -> Option<[Bit; N]> {
    let one = |i| common(values.iter().map(|v| v & bit(i) != 0));
    (!values.is_empty()).then(|| std::array::from_fn(one))
}

/// What has to be added and taken away to get from `old` to `new`.
fn difference(old: &[Bit], new: &[Bit], all: bool, bit: impl Fn(usize) -> u32) -> (u32, u32) {
    let (mut set, mut clear) = (0, 0);
    for (i, (o, n)) in old.iter().zip(new).enumerate() {
        match n {
            Some(true) if all || o != n => set |= bit(i),
            Some(false) if all || o != n => clear |= bit(i),
            _ => {}
        }
    }
    (set, clear)
}

/// The mode in octal digits, `?` where the files differ.
fn octal(b: &[Bit; 12]) -> String {
    let digits = [9, 6, 3, 0].map(|at| {
        let n = b[at..at + 3].iter().enumerate();
        let n = n.map(|(i, b)| b.map(|b| (b as u32) << i)).sum::<Option<u32>>();
        n.map_or('?', |n| char::from_digit(n, 8).unwrap_or('?'))
    });
    digits.iter().skip((digits[0] == '0') as usize).collect()
}

fn parse_octal(s: &str) -> Option<u32> {
    let s = s.trim();
    let fits = (3..=4).contains(&s.len()) && s.bytes().all(|b| (b'0'..=b'7').contains(&b));
    fits.then(|| u32::from_str_radix(s, 8).ok()).flatten()
}

impl Attributes {
    fn new(
        vfs: VfsRef,
        items: Vec<FileEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let caps = vfs.capabilities();
        let modes: Vec<u32> = items
            .iter()
            .filter(|e| caps.chmod && !e.meta.kind.is_symlink())
            .filter_map(|e| e.meta.mode)
            .collect();
        let mode = bits::<12>(&modes, |i| 1 << i).map(|b| (b, b));
        let dos: Vec<u32> = items.iter().filter_map(|e| e.meta.attributes).collect();
        let dos = bits::<{ DOS.len() }>(&dos, |i| DOS[i].0).map(|b| (b, b));
        let owner =
            |f: fn((u32, u32)) -> u32| common(items.iter().map(|e| e.meta.owner.map(f))).flatten();
        let owner = (owner(|o| o.0), owner(|o| o.1));
        let text = mode.as_ref().map(|m| octal(&m.0)).unwrap_or_default();
        let input = cx.new(|cx| {
            let mut i = InputState::new(window, cx);
            i.set_value(text, window, cx);
            i
        });
        let time = items.first().and_then(|e| e.meta.modified).unwrap_or_else(SystemTime::now);
        let time = cx.new(|cx| {
            let mut i = InputState::new(window, cx);
            i.set_value(format::iso_time(time), window, cx);
            i
        });
        let subscription = cx.listen(&input, window, |this, input, e: &InputEvent, _, cx| {
            let InputEvent::Change = e else { return };
            let text = input.read(cx).value();
            if let Some((_, now)) = &mut this.mode
                && let Some(m) = parse_octal(&text)
                && *text != *octal(now)
            {
                *now = std::array::from_fn(|i| Some(m & (1 << i) != 0));
                this.typed = true;
                cx.notify();
            }
        });
        let mut list = || {
            let empty = SearchableVec::new(Vec::new());
            cx.new(|cx| SelectState::new(empty, None, window, cx).searchable(true))
        };
        let lists = [list(), list()];
        #[cfg(unix)]
        let admin = (!caps.remote && caps.chown && uc_io::root::available()).then_some(false);
        #[cfg(not(unix))]
        let admin = None;
        let mut this = Self {
            vfs,
            items,
            mode,
            dos,
            octal: input,
            typed: false,
            owner,
            accounts: None,
            lists,
            time,
            set_time: false,
            access: None,
            reset_access: false,
            deep: false,
            exact: false,
            skip: Skip::Nothing,
            admin,
            _subscription: subscription,
        };
        if caps.chown {
            this.load_accounts(window, cx);
        }
        if let [one] = &this.items[..]
            && let Some(p) = this.vfs.local_path(&one.path).filter(|_| cfg!(windows))
        {
            // Names may have to come from a server of the network.
            let work = blocking(move || Ok(access_list(&p)?));
            cx.spawn(async move |this, cx| {
                let r = work.await.map_err(|e| e.to_string());
                let _ = this.update(cx, |this, cx| {
                    this.access = Some(r);
                    cx.notify();
                });
            })
            .detach();
        }
        this
    }

    fn access(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let mut out = v_flex().gap_1().child(div().h(px(1.)).bg(c.border));
        match &self.access {
            Some(Ok(a)) => {
                let line = |s: String| div().text_sm().child(s);
                out = out.child(line(format!("{}: {}", t!("file-owner"), a.owner)));
                let rows = a.entries.iter().map(|e| {
                    let rights = match e.rights {
                        Rights::Full => t!("access-full"),
                        Rights::Modify => t!("access-modify"),
                        Rights::ReadExecute => t!("access-read-execute"),
                        Rights::Read => t!("access-read"),
                        Rights::Write => t!("access-write"),
                        Rights::Special => t!("access-special"),
                    };
                    h_flex()
                        .text_xs()
                        .gap_2()
                        .child(div().w(px(260.)).flex_none().truncate().child(e.who.clone()))
                        .child(div().w(px(180.)).flex_none().map(|d| match e.allow {
                            true => d.child(rights),
                            false => {
                                d.text_color(c.error).child(t!("access-denied", what = rights))
                            }
                        }))
                        .when(e.inherited, |d| {
                            d.child(div().text_color(c.dim).child(t!("access-inherited")))
                        })
                });
                out = out.child(
                    div()
                        .id("access")
                        .max_h(px(130.))
                        .overflow_y_scroll()
                        .child(v_flex().children(rows)),
                );
            }
            Some(Err(e)) => out = out.child(div().text_xs().text_color(c.dim).child(e.clone())),
            None => {}
        }
        let paths: Vec<_> =
            self.items.iter().filter_map(|e| self.vfs.local_path(&e.path)).collect();
        out.child(
            h_flex()
                .gap_4()
                .child(
                    Checkbox::new("reset-access")
                        .label(t!("access-reset"))
                        .checked(self.reset_access)
                        .on_click(cx.listener(|a, on: &bool, _, cx| {
                            a.reset_access = *on;
                            cx.notify();
                        })),
                )
                .when(paths.len() == 1, |d| {
                    d.child(Button::new("security").small().label(t!("access-edit")).on_click(
                        move |_, window, cx| {
                            show_properties(paths.clone(), true, window, cx);
                        },
                    ))
                }),
        )
    }

    fn load_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_lists(window, cx);
        let vfs = self.vfs.clone();
        let work = blocking(move || vfs.accounts());
        cx.spawn_in(window, async move |this, cx| {
            // Without names the numbers have to do.
            let accounts = work.await.unwrap_or_default();
            let _ = this.update_here(cx, |this, window, cx| {
                let me = accounts.me;
                let foreign =
                    |e: &FileEntry| e.meta.owner.is_some_and(|o| me.is_some_and(|m| m != o.0));
                if let Some(admin) = &mut this.admin {
                    *admin = this.items.iter().any(foreign);
                }
                this.accounts = Some(accounts);
                this.fill_lists(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn may_give_away(&self) -> bool {
        self.admin == Some(true) || self.accounts.as_ref().is_some_and(|a| a.only_groups.is_none())
    }

    /// Those that may be chosen, and the current one.
    fn fill_lists(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let none = Accounts::default();
        let a = self.accounts.as_ref().unwrap_or(&none);
        let limit = a.only_groups.as_ref().filter(|_| !self.may_give_away());
        let groups = a.groups.iter().filter(|g| limit.is_none_or(|l| l.contains(&g.id)));
        let all: [(Vec<&Account>, &[Account], Option<u32>); 2] = [
            (a.users.iter().collect(), &a.users, self.owner.0),
            (groups.collect(), &a.groups, self.owner.1),
        ];
        let title = |a: &Account| SharedString::from(format!("{} ({})", a.name, a.id));
        let choices = all.map(|(offered, known, current)| {
            let mut out: Vec<Choice> =
                offered.iter().map(|a| Choice { id: Some(a.id), title: title(a) }).collect();
            if out.iter().all(|c| c.id != current) {
                let name = match current {
                    None => t!("values-differ").into(),
                    Some(id) => {
                        let known = known.iter().find(|a| a.id == id);
                        known.map_or_else(|| id.to_string().into(), title)
                    }
                };
                out.insert(0, Choice { id: current, title: name });
            }
            (out, current)
        });
        for (list, (choices, current)) in self.lists.iter().zip(choices) {
            list.update(cx, |l, cx| {
                // What was chosen before stays if it is still there.
                let old = l.selected_value().copied();
                let at = |v: Option<u32>| choices.iter().position(|c| c.id == v);
                let row = old.and_then(at).or_else(|| at(current)).unwrap_or(0);
                l.set_items(SearchableVec::new(choices.clone()), window, cx);
                l.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
            });
        }
    }

    fn change(&self, cx: &App) -> Result<Change, String> {
        let exact = self.deep && self.exact;
        let mut c = Change {
            deep: self.deep,
            skip: self.skip,
            reset_access: self.reset_access,
            ..Change::default()
        };
        if let Some((old, new)) = &self.mode {
            (c.set, c.clear) = difference(old, new, exact || self.deep && self.typed, |i| 1 << i);
        }
        if let Some((old, new)) = &self.dos {
            c.attributes = difference(old, new, exact, |i| DOS[i].0);
        }
        if self.vfs.capabilities().chown {
            let chosen = |i: usize, old: Option<u32>| {
                let id = self.lists[i].read(cx).selected_value().copied().flatten();
                id.filter(|_| id != old || exact)
            };
            (c.uid, c.gid) = (chosen(0, self.owner.0), chosen(1, self.owner.1));
            if !self.may_give_away() {
                c.uid = None;
            }
        }
        if self.set_time {
            let text = self.time.read(cx).value();
            let t = parse_date(&text, false)?.ok_or_else(|| t!("invalid-value"))?;
            let d = Duration::from_secs(t.unsigned_abs());
            c.modified = if t < 0 { UNIX_EPOCH.checked_sub(d) } else { UNIX_EPOCH.checked_add(d) };
        }
        let (typed, now) = (self.octal.read(cx).value(), octal_of(&self.mode));
        // `0644` is `644` as well.
        let same = || parse_octal(&typed).is_some_and(|m| Some(m) == parse_octal(&now));
        if self.mode.is_some() && typed.trim() != now && !same() {
            return Err(t!("invalid-octal"));
        }
        Ok(c)
    }

    /// What is going to happen, in one line.
    fn summary(&self, cx: &App) -> String {
        let c = match self.change(cx) {
            Ok(c) => c,
            Err(e) => return e,
        };
        let mut out = Vec::new();
        if c.set | c.clear != 0 {
            out.push(symbolic(c.set, c.clear));
        }
        let name = |list: &[Account], id: u32| {
            list.iter().find(|a| a.id == id).map_or_else(|| id.to_string(), |a| a.name.clone())
        };
        let none = Accounts::default();
        let a = self.accounts.as_ref().unwrap_or(&none);
        out.extend(c.uid.map(|id| format!("{} {}", t!("file-owner"), name(&a.users, id))));
        out.extend(c.gid.map(|id| format!("{} {}", t!("file-group"), name(&a.groups, id))));
        for (bit, label) in DOS {
            let sign = if c.attributes.0 & bit != 0 { '+' } else { '−' };
            if (c.attributes.0 | c.attributes.1) & bit != 0 {
                out.push(format!("{sign}{}", dos_label(label)));
            }
        }
        out.extend(c.reset_access.then(|| t!("access-reset")));
        out.extend(c.modified.map(format::iso_time));
        match out.is_empty() {
            true => t!("nothing-changes"),
            false => t!("will-change", what = out.join(", ")),
        }
    }

    fn toggle(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((old, now)) = &mut self.mode else { return };
        now[i] = next(old[i], now[i]);
        let text = octal(now);
        self.octal.update(cx, |o, cx| o.set_value(text, window, cx));
        cx.notify();
    }

    fn bit(&self, i: usize, label: String, cx: &mut Context<Self>) -> Checkbox {
        let v = self.mode.as_ref().and_then(|m| m.1[i]);
        Checkbox::new(SharedString::from(format!("permission-{i}")))
            .label(label)
            .checked(v == Some(true))
            .indeterminate(v.is_none())
            .on_click(cx.listener(move |a, _: &bool, w, cx| a.toggle(i, w, cx)))
    }
}

fn octal_of(mode: &Option<([Bit; 12], [Bit; 12])>) -> String {
    mode.as_ref().map(|m| octal(&m.1)).unwrap_or_default()
}

/// On, off, and where the files differ also "leave it".
fn next(old: Bit, now: Bit) -> Bit {
    match now {
        None => Some(true),
        Some(true) => Some(false),
        Some(false) if old.is_none() => None,
        Some(false) => Some(true),
    }
}

fn dos_label(id: &str) -> String {
    match id {
        "dos-r" => t!("dos-readonly"),
        "dos-h" => t!("dos-hidden"),
        "locked" => t!("file-locked"),
        "dos-s" => t!("dos-system"),
        "dos-a" => t!("dos-archive"),
        _ => t!("dos-compressed"),
    }
}

impl Render for Attributes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let label = |s: String| div().w(px(130.)).flex_none().text_sm().child(s);
        let cell = || div().w(px(100.)).flex_none();
        let head = |s: String| cell().text_sm().text_color(c.dim).child(s);
        let mut out = v_flex().gap_2();
        if let Some((_, now)) = &self.mode {
            let row = |who: usize, name: String, extra: String, cx: &mut Context<Self>| {
                let at = 6 - 3 * who;
                h_flex()
                    .child(label(name))
                    .children([2, 1, 0].map(|i| cell().child(self.bit(at + i, String::new(), cx))))
                    .child(self.bit(11 - who, extra, cx))
            };
            let known: u32 =
                now.iter().enumerate().map(|(i, b)| (*b == Some(true)) as u32 * (1 << i)).sum();
            let text: String = format::permissions('-', known).chars().skip(1).collect();
            out = out
                .child(
                    h_flex()
                        .child(label(String::new()))
                        .child(head(t!("may-read")))
                        .child(head(t!("may-write")))
                        .child(head(t!("may-execute")))
                        .child(div().text_sm().text_color(c.dim).child(t!("special-bits"))),
                )
                .child(row(0, t!("file-owner"), "SUID".into(), cx))
                .child(row(1, t!("file-group"), "SGID".into(), cx))
                .child(row(2, t!("file-others"), "Sticky".into(), cx))
                .child(
                    h_flex()
                        .child(label(t!("permissions-octal")))
                        .child(div().w(px(90.)).child(Input::new(&self.octal).id("mode").small()))
                        .child(div().px_3().text_color(c.dim).child(text)),
                );
        }
        if let Some((_, now)) = &self.dos {
            out =
                out.child(h_flex().gap_4().children(DOS.iter().enumerate().map(|(i, (_, id))| {
                    Checkbox::new(*id)
                        .label(dos_label(id))
                        .checked(now[i] == Some(true))
                        .indeterminate(now[i].is_none())
                        .on_click(cx.listener(move |a, _: &bool, _, cx| {
                            if let Some((old, now)) = &mut a.dos {
                                now[i] = next(old[i], now[i]);
                            }
                            cx.notify();
                        }))
                })));
        }
        if self.vfs.capabilities().chown {
            let list = |i: usize, id: &'static str| {
                Select::new(&self.lists[i])
                    .id(id)
                    .small()
                    .search_placeholder(t!("filter"))
                    .disabled(self.accounts.is_none() || i == 0 && !self.may_give_away())
            };
            out = out
                .child(div().h(px(1.)).bg(c.border))
                .child(
                    h_flex()
                        .child(label(t!("file-owner")))
                        .child(div().w(px(260.)).child(list(0, "owner"))),
                )
                .child(
                    h_flex()
                        .child(label(t!("file-group")))
                        .child(div().w(px(260.)).child(list(1, "group"))),
                );
            if self.accounts.is_some() && !self.may_give_away() {
                out = out.child(div().text_xs().text_color(c.dim).child(t!("owner-needs-root")));
            }
        }
        if self.dos.is_some() && cfg!(windows) {
            out = out.child(self.access(cx));
        }
        out = out.child(div().h(px(1.)).bg(c.border)).child(
            h_flex()
                .gap_2()
                .child(
                    Checkbox::new("set-time")
                        .label(t!("set-modified"))
                        .checked(self.set_time)
                        .on_click(cx.listener(|a, on: &bool, _, cx| {
                            a.set_time = *on;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .w(px(180.))
                        .child(Input::new(&self.time).id("time").small().disabled(!self.set_time)),
                )
                .child(Button::new("now").small().label(t!("time-now")).on_click(cx.listener(
                    |a, _, w, cx| {
                        a.set_time = true;
                        let now = format::iso_time(SystemTime::now());
                        a.time.update(cx, |t, cx| t.set_value(now, w, cx));
                        cx.notify();
                    },
                ))),
        );
        if self.items.iter().any(|e| e.meta.is_dir()) {
            let radio = |id: &'static str, text: String, skip: Skip, cx: &mut Context<Self>| {
                Radio::new(id).label(text).checked(self.skip == skip).on_click(cx.listener(
                    move |a, _: &bool, _, cx| {
                        a.skip = skip;
                        cx.notify();
                    },
                ))
            };
            out = out.child(
                Checkbox::new("deep").label(t!("permissions-deep")).checked(self.deep).on_click(
                    cx.listener(|a, on: &bool, _, cx| {
                        (a.deep, a.skip) = (*on, Skip::Nothing);
                        cx.notify();
                    }),
                ),
            );
            if self.deep {
                out = out.child(
                    v_flex()
                        .pl_6()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_4()
                                .child(radio("all", t!("apply-to-all"), Skip::Nothing, cx))
                                .child(radio("files", t!("apply-to-files"), Skip::Directories, cx))
                                .child(radio("dirs", t!("apply-to-dirs"), Skip::Files, cx)),
                        )
                        .child(
                            Checkbox::new("exact")
                                .label(t!("apply-exact"))
                                .checked(self.exact)
                                .on_click(cx.listener(|a, on: &bool, _, cx| {
                                    a.exact = *on;
                                    cx.notify();
                                })),
                        ),
                );
            }
        }
        if let Some(admin) = self.admin {
            out = out.child(
                Checkbox::new("admin").label(t!("as-administrator")).checked(admin).on_click(
                    cx.listener(|a, on: &bool, w, cx| {
                        a.admin = Some(*on);
                        a.fill_lists(w, cx);
                        cx.notify();
                    }),
                ),
            );
        }
        out.child(div().id("summary").text_sm().text_color(c.dim).child(self.summary(cx)))
    }
}

/// The dialog for the marked files.
pub fn open(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let vfs = a.place(a.active).0;
    let items = a.here().targets();
    let known = |e: &FileEntry| e.meta.mode.is_some() || e.meta.attributes.is_some();
    let caps = vfs.capabilities();
    let dos = cfg!(windows) && items.iter().any(|e| vfs.local_path(&e.path).is_some());
    if !items.iter().any(known) || !(caps.chmod || caps.chown || dos) {
        return info(t!("no-permissions-here"), window, cx);
    }
    let this = cx.entity();
    let view = cx.new(|cx| Attributes::new(vfs, items.clone(), window, cx));
    Form::new(crate::commander::command_name(uc_core::keymap::Command::Permissions))
        .width(600.)
        .field(form::note(what(&items)))
        .field(form::view(view.clone()))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, _, window, cx| {
            let v = view.read(cx);
            let change = v.change(cx)?;
            if change.is_empty() {
                return Ok(());
            }
            let (vfs, items, admin) = (v.vfs.clone(), v.items.clone(), v.admin == Some(true));
            this.update(cx, |a, cx| {
                a.start_job(
                    t!("job-permissions", what = what(&items)),
                    vfs.id(),
                    Start::Now,
                    Show::Dialog,
                    window,
                    cx,
                    move |ctx| {
                        #[cfg(unix)]
                        if admin {
                            return as_root(&change, &vfs, &items);
                        }
                        let _ = admin;
                        change.run(ctx, &*vfs, items)
                    },
                    |a, _, w, cx| a.refresh_all(w, cx),
                );
            });
            Ok(())
        });
}

#[cfg(unix)]
fn as_root(c: &Change, vfs: &VfsRef, items: &[FileEntry]) -> uc_core::VfsResult<()> {
    let symbolic_for = |dir: bool| {
        let (set, clear) = c.bits(dir);
        symbolic(set, clear)
    };
    let number = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
    let owner = match c.gid {
        Some(g) => format!("{}:{g}", number(c.uid)),
        None => number(c.uid),
    };
    let seconds = |t: SystemTime| match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let change = uc_io::root::Change {
        owner,
        mode: symbolic_for(false),
        dir_mode: symbolic_for(true),
        modified: c.modified.map(seconds),
        deep: c.deep,
        files: c.skip != Skip::Files,
        dirs: c.skip != Skip::Directories,
    };
    let one = |e: &FileEntry| Some((vfs.local_path(&e.path)?, e.meta.id?));
    let paths: Vec<_> = items.iter().filter_map(one).collect();
    uc_io::root::change(&change, &paths).map_err(|e| match e.to_string() {
        s if s == uc_io::root::REPLACED => uc_core::VfsError::io(t!("error-replaced")),
        _ => e.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn numbers_and_mixed_bits() {
        let b = bits::<12>(&[0o644, 0o664], |i| 1 << i).unwrap();
        assert_eq!(octal(&b), "6?4");
        assert_eq!(octal(&bits(&[0o4755], |i| 1 << i).unwrap()), "4755");
        assert_eq!(
            (parse_octal(" 0750 "), parse_octal("75"), parse_octal("6?4")),
            (Some(0o750), None, None)
        );
        let mut now = b;
        now[4] = next(b[4], now[4]);
        assert_eq!(difference(&b, &now, false, |i| 1 << i), (0o020, 0));
        // Once around and it is left alone again.
        now[4] = next(b[4], next(b[4], now[4]));
        assert_eq!(difference(&b, &now, false, |i| 1 << i), (0, 0));
        assert_eq!(difference(&b, &now, true, |i| 1 << i), (0o644, 0o7113));
    }
}
