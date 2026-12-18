//! shell: the desktop. `shell [clay|ember]`, started by init (DESKTOP_AT_BOOT)
//! or with the right to
//! spawn (`start -s`), given the display server (with `R_SHOW`), the root
//! directory (the fonts, the apps and `/etc/apps`) and, if it may, the
//! time service (for the clock), the ACPI server (to power off) and
//! `/disk` (for the apps installed packages bring): spawn's `argN`
//! handles, told apart by protocol, the first fs handle being the root
//! and the second `/disk` (`start -s +display +fs +time +acpi +diskfs
//! shell`). It shows three surfaces:
//!
//! - the taskbar, a panel along the bottom of the screen: the start
//!   button, a button for each window in the order they came, and the
//!   time (hours and minutes). A click on a window's button shows the
//!   window and gives it the keyboard, or, if it had it, minimizes it;
//! - the start menu, a popup above the start button while it is open:
//!   the apps `/etc/apps` lists and those of the installed packages (their
//!   records' `app` lines, in `/disk/var/tpkg`, read again each time the
//!   menu opens), then "Power off". A click on an app
//!   starts it; a click anywhere else, or on the start button again,
//!   closes the menu;
//! - the desktop, behind every window: an icon for each app. A click
//!   selects one, a double click starts it.
//!
//! An app is started with my output as its console, the display server
//! as `display` and the root as `root`, and the arguments `/etc/apps` gives
//! it; I say when it ends. The display server keeps the taskbar above the
//! windows and leaves its band out of maximized ones, and tells me when
//! the windows change; I list them again then. Killed, the shell's
//! surfaces go (its apps live on), and maximized windows grow back over
//! the taskbar's band; started again, it finds the windows there are. If
//! the display server restarts, it shows its surfaces again.
#![no_std]
#![no_main]

use toolkit::gfx::taskbar::{self, Button};
use toolkit::gfx::prompt::{self, Button as Btn};
use toolkit::gfx::{Canvas, Font, Rect, Theme, desktop, menu};
use ulib::alloc::string::String;
use ulib::alloc::vec;
use ulib::alloc::vec::Vec;
use ulib::proto::{acpi, display, fs, input, time};
use ulib::*;

ulib::entry!(main);

/// Two presses on an icon this close are a double click.
const DOUBLE_NS: u64 = 500_000_000;

/// A window, as the taskbar shows it.
struct Entry {
    id: u64,
    title: String,
    flags: u32,
}

/// An app `/etc/apps` lists, or an installed package.
#[derive(Clone, PartialEq)]
struct App {
    name: String,
    prog: String,
    args: String,
    /// It may start programs itself (`-s` before the program).
    may_spawn: bool,
    /// Its program is in /disk/bin (a package's), not the ramdisk's /bin.
    on_disk: bool,
    /// The package it came from (`image` for `/etc/apps`'s): its `data` and
    /// `files` folders are named for it.
    package: String,
}

/// One of my surfaces: its window at the display server, what I draw on,
/// and its pixels there.
struct Surf {
    win: display::Window,
    canvas: Canvas,
    mem: u64,
    px: &'static mut [u32],
}

impl Surf {
    /// A `w` x `h` surface at (x, y) in `role`, drawn by `draw` before it
    /// is shown, notified through `to`.
    #[allow(clippy::too_many_arguments)]
    fn new(disp: u64, to: u64, w: i32, h: i32, x: i32, y: i32, role: u64, alpha: bool, draw: impl FnOnce(&mut Canvas)) -> Result<Surf, u64> {
        let mut canvas = Canvas::new(w as u32, h as u32).ok_or(E_INVAL)?;
        draw(&mut canvas);
        let mem = mem_create((w as u64 * h as u64 * 4).div_ceil(4096));
        if is_err(mem) {
            return Err(mem);
        }
        let va = mem_map(mem);
        if is_err(va) {
            handle_close(mem);
            return Err(va);
        }
        let px = unsafe { core::slice::from_raw_parts_mut(va as *mut u32, (w * h) as usize) };
        canvas.take_damage();
        canvas.copy_to(Rect::new(0, 0, w, h), px, w as usize);
        let style = display::Style { flags: if alpha { display::ALPHA } else { 0 }, ..Default::default() };
        let free = |e: abi::proto::Error| {
            mem_unmap(va);
            handle_close(mem);
            e.code
        };
        let mut win = display::Window::styled(disp, mem, to, w as u32, h as u32, x, y, style).map_err(free)?;
        if let Err(e) = win.set_role(role) {
            let _ = win.destroy();
            mem_unmap(va);
            handle_close(mem);
            return Err(e.code);
        }
        Ok(Surf { win, canvas, mem, px })
    }

    /// Show what was drawn since the last time.
    fn present(&mut self) {
        let Some(r) = self.canvas.take_damage() else { return };
        self.canvas.copy_to(r, self.px, self.canvas.w() as usize);
        let _ = self.win.damage(r.x0 as u32, r.y0 as u32, r.w() as u32, r.h() as u32);
    }

    /// Take it away.
    fn close(self) {
        let _ = self.win.destroy();
        mem_unmap(self.px.as_ptr() as u64);
        handle_close(self.mem);
    }
}

/// Where a press went down, to act on when it comes up there.
#[derive(Clone, Copy, PartialEq)]
enum Press {
    Start,
    Window(usize),
    Item(usize),
}

/// One permission a program's manifest asks for.
struct Ask {
    name: &'static str,
    /// The user is asked (the others are only listed).
    asked: bool,
    reason: String,
}

/// What the KX image `image` asks for (none if it isn't a valid image).
fn requests(image: &[u8]) -> Vec<Ask> {
    let Ok(k) = kx::validate(image) else { return Vec::new() };
    k.requests().map(|r| Ask { name: r.permission().name, asked: r.permission().asked, reason: String::from(k.str(r.reason)) }).collect()
}

/// What the prompt calls a permission.
fn permission_text(name: &str) -> &'static str {
    match name {
        "network" => "Use the network",
        "documents" => "Read and write your documents",
        "disk" => "Read and write everything on the disk",
        "start-programs" => "Start other programs",
        "power" => "Power off and restart",
        _ => "Something unknown",
    }
}

/// A permission prompt that is up: whose, what for, and its surface.
struct Prompt {
    surf: Surf,
    app: App,
    image: Vec<u8>,
    asks: Vec<Ask>,
    /// How many items it lists, and whether it has a small line (for its
    /// buttons' places).
    n: usize,
    small: bool,
    hover: Option<Btn>,
    pressed: Option<Btn>,
}

struct Shell {
    disp: u64,
    root: u64,
    power: u64,
    /// /disk (arg5): where installed packages and their records are; 0 without it.
    disk: u64,
    to: u64,
    screen: (i32, i32),
    theme: Theme,
    ui: Font,
    bar: Surf,
    desk: Surf,
    menu: Option<Surf>,
    /// The permission prompt, while one is up.
    prompt: Option<Prompt>,
    /// My handles to the network, the entropy driver and the time service,
    /// which apps are given copies of (0: none).
    net: u64,
    rng: u64,
    time: u64,
    apps: Vec<App>,
    windows: Vec<Entry>,
    /// On the taskbar: the window's button under the pointer, and whether
    /// the start button is; on the menu, its line under the pointer.
    hover: Option<usize>,
    start_hover: bool,
    item_hover: Option<usize>,
    pressed: Option<Press>,
    /// The selected icon, and the last press on an icon: when, which.
    selected: Option<usize>,
    last_icon: (u64, usize),
    /// The apps I started that haven't ended: their task handles, names.
    tasks: Vec<(u64, String)>,
    /// Seconds since 1970 at boot (the clock), if the time service said;
    /// and the clock as drawn.
    base: Option<i64>,
    clock: String,
    /// What the last line printed said of the windows.
    said: String,
}

/// The file at `path` below directory `dir`.
fn read_file(dir: u64, path: &str) -> Result<Vec<u8>, u64> {
    let (h, st) = fs::open(dir, path).map_err(|e| e.code)?;
    let mut data = vec![0u8; st.size as usize];
    let mut off = 0;
    while off < data.len() {
        let end = (off + MSG_DATA).min(data.len());
        match fs::read(h, off as u64, &mut data[off..end]) {
            Ok(0) => break,
            Ok(n) => off += n,
            Err(e) => {
                handle_close(h);
                return Err(e.code);
            }
        }
    }
    handle_close(h);
    data.truncate(off);
    Ok(data)
}

/// `handle_dup`, or 0 if `h` is.
fn handle_dup_or_0(h: u64, rights: u64) -> u64 {
    if h == 0 {
        return 0;
    }
    let d = handle_dup(h, rights);
    if is_err(d) { 0 } else { d }
}

/// The prompt's small line: the permissions that are only listed.
fn small_line(asks: &[Ask]) -> String {
    let names: Vec<&str> = asks.iter().filter(|k| !k.asked).map(|k| k.name).collect();
    if names.is_empty() {
        return String::new();
    }
    let mut s = String::from("Also uses: ");
    s.push_str(&names.join(", "));
    s
}

const GRANTS: &str = "var/grants";

/// The permissions `prog` of `package` was allowed (`var/grants/<package>`:
/// a line `<program> <permission>` for each).
fn read_grants(disk: u64, package: &str, prog: &str) -> Vec<String> {
    if disk == 0 {
        return Vec::new();
    }
    let mut path = String::from(GRANTS);
    path.push('/');
    path.push_str(package);
    let Ok(text) = read_file(disk, &path) else { return Vec::new() };
    let text = core::str::from_utf8(&text).unwrap_or("");
    text.lines().filter_map(|l| l.split_once(' ')).filter(|(p, _)| *p == prog).map(|(_, n)| String::from(n.trim())).collect()
}

/// Allow `prog` of `package` the permissions `names`, besides those it has.
fn save_grants(disk: u64, package: &str, prog: &str, names: &[&str]) -> Result<(), String> {
    if disk == 0 {
        return Err(String::from("no /disk"));
    }
    let fail = |e: abi::proto::Error| String::from(err_name(e.code));
    for dir in ["var", GRANTS] {
        let (h, _) = fs::open_rw(disk, dir, fs::CREATE | fs::DIR).map_err(fail)?;
        handle_close(h);
    }
    let mut path = String::from(GRANTS);
    path.push('/');
    path.push_str(package);
    let mut text = String::from_utf8(read_file(disk, &path).unwrap_or_default()).unwrap_or_default();
    for n in names {
        let mut line = String::from(prog);
        line.push(' ');
        line.push_str(n);
        if !text.lines().any(|l| l == line) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    let (h, _) = fs::open_rw(disk, &path, fs::CREATE | fs::TRUNC).map_err(fail)?;
    let r = text.as_bytes().chunks(MSG_DATA).enumerate().try_for_each(|(i, c)| fs::write(h, (i * MSG_DATA) as u64, c));
    handle_close(h);
    r.map_err(fail)
}

/// `/etc/apps`: a line for each app, its name, program (after `-s` if it
/// may start programs itself) and arguments.
fn read_apps(root: u64) -> Vec<App> {
    let Ok(text) = read_file(root, "etc/apps") else { return Vec::new() };
    let text = core::str::from_utf8(&text).unwrap_or("");
    let mut apps = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        // The name and the program are words; the rest are the arguments.
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let mut rest = rest.trim_start();
        let may_spawn = rest.starts_with("-s ");
        if may_spawn {
            rest = rest[3..].trim_start();
        }
        let (prog, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if prog.is_empty() {
            continue;
        }
        apps.push(App { name: String::from(name), prog: String::from(prog), args: String::from(args.trim()), may_spawn, on_disk: false, package: String::from("image") });
    }
    apps
}

/// The apps of the packages installed on `/disk` (none without it): each
/// record's `app: title | program | arguments` lines.
fn package_apps(disk: u64) -> Vec<App> {
    let mut apps = Vec::new();
    let Ok((dir, _)) = fs::open(disk, "var/tpkg") else { return apps };
    let mut names = Vec::new();
    for i in 0.. {
        match fs::list(dir, i) {
            Ok((_, name)) => names.push(String::from(name.as_str())),
            Err(_) => break,
        }
    }
    handle_close(dir);
    names.sort();
    for n in names {
        let mut path = String::from("var/tpkg/");
        path.push_str(&n);
        let Ok(text) = read_file(disk, &path) else { continue };
        for (k, v) in tpk::fields(core::str::from_utf8(&text).unwrap_or("")) {
            if let (true, Ok(a)) = (k == "app", tpk::App::parse(v)) {
                apps.push(App { name: a.title, prog: a.program, args: a.args, may_spawn: false, on_disk: true, package: n.clone() });
            }
        }
    }
    apps
}

fn all_apps(root: u64, disk: u64) -> Vec<App> {
    let mut apps = read_apps(root);
    apps.extend(package_apps(disk));
    apps
}

impl Shell {
    /// Ask the display server what windows there are, in the order they
    /// came (their ids), and draw them.
    fn relist(&mut self) {
        let mut ws = [(0u64, 0u32); display::MAX_SURFACES];
        let Ok(n) = display::list(self.disp, &mut ws) else { return };
        let mut buf = [0u8; display::TITLE_MAX];
        self.windows.clear();
        for &(id, flags) in &ws[..n] {
            let len = display::title(self.disp, id, &mut buf).unwrap_or(0);
            let title = String::from(core::str::from_utf8(&buf[..len]).unwrap_or("?"));
            self.windows.push(Entry { id, title, flags });
        }
        self.windows.sort_by_key(|e| e.id);
        if matches!(self.pressed, Some(Press::Window(_))) {
            self.pressed = None;
        }
        self.hover = self.hover.filter(|&i| i < self.windows.len());
        self.draw_bar();
        let mut said = String::new();
        for e in &self.windows {
            if !said.is_empty() {
                said.push_str(", ");
            }
            said.push('\'');
            said.push_str(&e.title);
            said.push('\'');
            if e.flags & display::LIST_MINIMIZED != 0 {
                said.push_str(" minimized");
            }
            if e.flags & display::LIST_FOCUSED != 0 {
                said.push_str(" focused");
            }
        }
        if said.is_empty() {
            said.push_str("no windows");
        }
        if said != self.said {
            println!("shell: {}", said);
            self.said = said;
        }
    }

    fn draw_bar(&mut self) {
        let buttons: Vec<Button> = self
            .windows
            .iter()
            .map(|e| Button { title: &e.title, focused: e.flags & display::LIST_FOCUSED != 0, minimized: e.flags & display::LIST_MINIMIZED != 0 })
            .collect();
        let lit = self.start_hover || self.menu.is_some();
        taskbar::draw(&mut self.bar.canvas, &self.theme, &mut self.ui, &buttons, self.hover, lit, &self.clock);
        self.bar.present();
    }

    fn draw_menu(&mut self) {
        let names: Vec<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        if let Some(m) = self.menu.as_mut() {
            menu::draw(&mut m.canvas, &self.theme, &mut self.ui, &names, self.item_hover);
            m.present();
        }
    }

    /// The time, hours and minutes ("" without the time service).
    fn now(&self) -> String {
        let Some(base) = self.base else { return String::new() };
        let mins = (base + (now_ns() / 1_000_000_000) as i64).rem_euclid(86_400) / 60;
        let mut s = String::new();
        let _ = core::fmt::write(&mut s, format_args!("{:02}:{:02}", mins / 60, mins % 60));
        s
    }

    /// Once a second: the clock, apps that ended, a restarted display
    /// server.
    fn tick(&mut self) {
        let c = self.now();
        if c != self.clock {
            self.clock = c;
            taskbar::draw_clock(&mut self.bar.canvas, &self.theme, &mut self.ui, &self.clock);
            self.bar.present();
        }
        self.tasks.retain(|(h, name)| {
            let status = task_wait(*h, 0);
            if status == E_TIMEOUT {
                return true;
            }
            println!("shell: {} ended", name);
            handle_close(*h);
            false
        });
        let mut again = false;
        for s in [Some(&mut self.desk), Some(&mut self.bar), self.menu.as_mut(), self.prompt.as_mut().map(|p| &mut p.surf)].into_iter().flatten() {
            again |= matches!(s.win.check(), Ok(true));
        }
        if again {
            println!("shell: shown again");
            self.relist();
        }
    }

    /// Read the apps again: a package may have come or gone. If they
    /// changed, the desktop's icons are drawn again.
    fn reload_apps(&mut self) {
        let apps = all_apps(self.root, self.disk);
        if apps == self.apps {
            return;
        }
        self.apps = apps;
        self.selected = None;
        let names: Vec<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        desktop::draw(&mut self.desk.canvas, &self.theme, &mut self.ui, taskbar::H, &names, None);
        drop(names);
        self.desk.present();
        println!("shell: {} apps", self.apps.len());
    }

    fn open_menu(&mut self) {
        self.reload_apps();
        let (w, h) = menu::size(self.apps.len());
        let x = taskbar::start_rect().x0;
        let y = self.screen.1 - taskbar::H - h - 4;
        let names: Vec<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        let (t, ui) = (self.theme, &mut self.ui);
        let r = Surf::new(self.disp, self.to, w, h, x, y, display::POPUP, true, |cv| menu::draw(cv, &t, ui, &names, None));
        drop(names);
        match r {
            Ok(s) => {
                self.menu = Some(s);
                self.item_hover = None;
                println!("shell: menu open");
            }
            Err(e) => println!("shell: the menu: {}", err_name(e)),
        }
        self.draw_bar();
    }

    fn close_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            m.close();
            if matches!(self.pressed, Some(Press::Item(_))) {
                self.pressed = None;
            }
            println!("shell: menu closed");
            self.draw_bar();
        }
    }

    /// Start app `i`: at once if it asks for nothing that isn't granted
    /// (apps in the image are trusted: everything they ask for is), else
    /// after the user has been asked.
    fn launch(&mut self, i: usize) {
        let app = self.apps[i].clone();
        let mut path = String::from("bin/");
        path.push_str(&app.prog);
        path.push_str(".kx");
        let image = match read_file(if app.on_disk { self.disk } else { self.root }, &path) {
            Ok(img) => img,
            Err(e) => return println!("shell: {}: {}", app.name, err_name(e)),
        };
        let asks = requests(&image);
        let new = self.ungranted(&app, &asks);
        if new.is_empty() {
            self.start(&app, &image, &asks);
        } else {
            self.show_prompt(app, image, asks, new);
        }
    }

    /// Which of `asks` (indexes) are for the user to decide on and haven't
    /// been allowed yet. Apps in the image are trusted: none.
    fn ungranted(&self, app: &App, asks: &[Ask]) -> Vec<usize> {
        if app.package == "image" {
            return Vec::new();
        }
        let granted = read_grants(self.disk, &app.package, &app.prog);
        (0..asks.len()).filter(|&k| asks[k].asked && !granted.iter().any(|g| g == asks[k].name)).collect()
    }

    /// Spawn `app` with the handles its permissions (`asks`, all granted
    /// by now) mean.
    fn start(&mut self, app: &App, image: &[u8], asks: &[Ask]) {
        let mut a = spawn_args(image, &app.prog, app.args.as_bytes());
        let spawn_ok = asks.iter().any(|k| k.name == "start-programs");
        if app.may_spawn || spawn_ok {
            a.flags |= SPAWN_MAY_SPAWN;
        }
        let out = handle_dup(console::output(), R_CALL | R_GRANT);
        let mut given = vec![(0, "self"), (if is_err(out) { 0 } else { out }, "console")];
        // By name (docs/apps.md): the display server without SHOW, the root
        // read-only, its own folder on /disk and its package's read-only
        // data, then a handle for each permission. Copies of mine, closed
        // once it has its own.
        let mut mine = Vec::new();
        for (h, name) in self.app_handles(app, asks) {
            mine.push(h);
            given.push((h, name));
        }
        for (k, (h, name)) in given.into_iter().enumerate() {
            a.handles[k] = h as u32;
            a.names[k] = handle_name(name);
            // An app that can't start programs can't hand these on either.
            if k >= 2 && !spawn_ok {
                a.strip[k] = R_GRANT as u16;
            }
        }
        let h = spawn(&a);
        for c in mine.into_iter().chain([out]) {
            if !is_err(c) {
                handle_close(c); // the app has its own copy
            }
        }
        if is_err(h) {
            return println!("shell: {}: {}", app.name, err_name(h));
        }
        println!("shell: started {}", app.name);
        let name = app.name.clone();
        self.tasks.push((h, name));
    }

    /// The handles app `app` is started with besides `self` and `console`,
    /// new ones to close afterwards.
    fn app_handles(&self, app: &App, asks: &[Ask]) -> Vec<(u64, &'static str)> {
        let rights = R_CLIENT;
        let mut v = Vec::new();
        let mut add = |h: u64, name: &'static str| {
            if !is_err(h) && h != 0 {
                v.push((h, name));
            }
        };
        add(handle_dup(self.disp, rights & !display::R_SHOW), "display");
        add(handle_dup(self.root, rights & !fs::R_WRITE), "root");
        if self.disk != 0 {
            // Each level of var/apps/<package>; the last is its `data`.
            let mut path = String::new();
            for part in ["var", "apps", app.package.as_str()] {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(part);
                match fs::open_rw(self.disk, &path, fs::CREATE | fs::DIR) {
                    Ok((h, _)) if part == app.package => add(h, "data"),
                    Ok((h, _)) => {
                        handle_close(h);
                    }
                    Err(_) => break,
                }
            }
            let mut share = String::from("share/");
            share.push_str(&app.package);
            if let Ok((h, _)) = fs::open(self.disk, &share) {
                add(handle_dup(h, rights & !fs::R_WRITE), "files");
                handle_close(h);
            }
        }
        for k in asks {
            let (h, name, what) = match k.name {
                "network" => (self.net, "net", "network"),
                "documents" => {
                    let h = if self.disk == 0 { Err(E_BADHANDLE) } else { fs::open_rw(self.disk, "home", fs::CREATE | fs::DIR).map(|(h, _)| h).map_err(|e| e.code) };
                    (h.unwrap_or(0), "documents", "/disk")
                }
                "disk" => (handle_dup_or_0(self.disk, rights), "disk", "/disk"),
                "power" => (handle_dup_or_0(self.power, rights), "acpi", "power control"),
                "clock" => (handle_dup_or_0(self.time, rights & !time::R_SET), "time", "time service"),
                "random" => (handle_dup_or_0(self.rng, rights), "rng", "entropy driver"),
                _ => continue, // start-programs: a flag, not a handle
            };
            if h == 0 {
                println!("shell: {}: no {} to give", app.name, what);
            } else if k.name == "network" {
                add(handle_dup(h, rights), name);
            } else {
                add(h, name);
            }
        }
        v
    }

    // The permission prompt.

    fn show_prompt(&mut self, app: App, image: Vec<u8>, asks: Vec<Ask>, new: Vec<usize>) {
        self.close_prompt();
        let small = small_line(&asks);
        let (w, h) = prompt::size(new.len(), !small.is_empty());
        let at = ((self.screen.0 - w) / 2, (self.screen.1 - h) / 2);
        let items: Vec<prompt::Item> = new.iter().map(|&k| prompt::Item { what: permission_text(asks[k].name), reason: &asks[k].reason }).collect();
        let (t, ui) = (self.theme, &mut self.ui);
        let r = Surf::new(self.disp, self.to, w, h, at.0, at.1, display::POPUP, true, |cv| prompt::draw(cv, &t, ui, &app.name, &items, &small, None));
        drop(items);
        match r {
            Ok(surf) => {
                let names: Vec<&str> = new.iter().map(|&k| asks[k].name).collect();
                println!("shell: {} asks for: {}", app.name, names.join(", "));
                let (a, d) = (prompt::button_rect(new.len(), !small.is_empty(), Btn::Allow), prompt::button_rect(new.len(), !small.is_empty(), Btn::Deny));
                println!(
                    "shell: prompt at {},{} {}x{}: allow {},{},{},{} deny {},{},{},{}",
                    at.0, at.1, w, h, at.0 + a.x0, at.1 + a.y0, at.0 + a.x1, at.1 + a.y1, at.0 + d.x0, at.1 + d.y0, at.0 + d.x1, at.1 + d.y1
                );
                self.prompt = Some(Prompt { surf, app, image, n: new.len(), small: !small.is_empty(), asks, hover: None, pressed: None });
            }
            Err(e) => println!("shell: the prompt: {}", err_name(e)),
        }
    }

    fn draw_prompt(&mut self) {
        let Some(p) = self.prompt.as_mut() else { return };
        let granted = read_grants(self.disk, &p.app.package, &p.app.prog);
        let items: Vec<prompt::Item> =
            p.asks.iter().filter(|k| k.asked && !granted.iter().any(|g| g == k.name)).map(|k| prompt::Item { what: permission_text(k.name), reason: &k.reason }).collect();
        prompt::draw(&mut p.surf.canvas, &self.theme, &mut self.ui, &p.app.name, &items, &small_line(&p.asks), p.hover);
        p.surf.present();
    }

    /// Take the prompt away without deciding (the app isn't started).
    fn close_prompt(&mut self) {
        if let Some(p) = self.prompt.take() {
            p.surf.close();
            println!("shell: {} not started", p.app.name);
        }
    }

    /// Allow (save what was asked, start the app) or not.
    fn decide(&mut self, allow: bool) {
        if !allow {
            return self.close_prompt();
        }
        let Some(p) = self.prompt.take() else { return };
        let Prompt { surf, app, image, asks, .. } = p;
        surf.close();
        let names: Vec<&str> = asks.iter().filter(|k| k.asked).map(|k| k.name).collect();
        match save_grants(self.disk, &app.package, &app.prog, &names) {
            Ok(()) => println!("shell: {} allowed: {}", app.name, names.join(", ")),
            Err(e) => return println!("shell: {}: saving what it may do: {}", app.name, e),
        }
        self.start(&app, &image, &asks);
    }

    fn prompt_point(&mut self, at: Option<(i32, i32)>) {
        let Some(p) = self.prompt.as_mut() else { return };
        let h = at.and_then(|(x, y)| prompt::button_at(p.n, p.small, x, y));
        if h != p.hover {
            p.hover = h;
            self.draw_prompt();
        }
    }

    fn prompt_button(&mut self, down: bool) {
        let Some(p) = self.prompt.as_mut() else { return };
        if down {
            p.pressed = p.hover;
        } else if let Some(b) = p.pressed.take()
            && p.hover == Some(b)
        {
            self.decide(b == Btn::Allow);
        }
    }

    fn power_off(&mut self) {
        println!("shell: power off");
        let e = acpi::poweroff(self.power);
        println!("shell: power off: {}", e);
    }

    // The taskbar's input.

    /// The pointer is at (x, y) in the bar, or gone (`None`).
    fn bar_point(&mut self, at: Option<(i32, i32)>) {
        let w = self.bar.canvas.w();
        let h = at.and_then(|(x, y)| taskbar::button_at(w, self.windows.len(), x, y));
        let s = at.is_some_and(|(x, y)| taskbar::on_start(x, y));
        if h != self.hover || s != self.start_hover {
            (self.hover, self.start_hover) = (h, s);
            self.draw_bar();
        }
    }

    fn bar_button(&mut self, down: bool) {
        if down {
            self.pressed = if self.start_hover { Some(Press::Start) } else { self.hover.map(Press::Window) };
            if self.pressed != Some(Press::Start) {
                self.close_menu();
            }
            return;
        }
        match self.pressed.take() {
            Some(Press::Start) if self.start_hover => {
                if self.menu.is_some() {
                    self.close_menu()
                } else {
                    self.open_menu()
                }
            }
            Some(Press::Window(i)) if self.hover == Some(i) => {
                let e = &self.windows[i];
                let active = e.flags & display::LIST_FOCUSED != 0 && e.flags & display::LIST_MINIMIZED == 0;
                let r = if active { display::minimize(self.disp, e.id) } else { display::activate(self.disp, e.id) };
                if let Err(err) = r {
                    println!("shell: window {}: {}", e.id, err);
                }
            }
            _ => {}
        }
    }

    // The menu's input.

    fn menu_point(&mut self, at: Option<(i32, i32)>) {
        let h = at.and_then(|(x, y)| menu::item_at(self.apps.len(), x, y));
        if h != self.item_hover {
            self.item_hover = h;
            self.draw_menu();
        }
    }

    fn menu_button(&mut self, down: bool) {
        if down {
            self.pressed = self.item_hover.map(Press::Item);
            return;
        }
        if let Some(Press::Item(i)) = self.pressed.take()
            && self.item_hover == Some(i)
        {
            self.close_menu();
            if i == self.apps.len() {
                self.power_off();
            } else {
                self.launch(i);
            }
        }
    }

    // The desktop's input: a press selects an icon (or none), a second on
    // the same one soon after starts its app.

    fn desk_press(&mut self, x: i32, y: i32) {
        self.close_menu();
        let i = desktop::icon_at(self.screen.1, taskbar::H, self.apps.len(), x, y);
        let t = now_ns();
        if let Some(i) = i
            && self.last_icon.1 == i
            && t.saturating_sub(self.last_icon.0) < DOUBLE_NS
        {
            self.last_icon = (0, usize::MAX);
            self.launch(i);
            return;
        }
        self.last_icon = (t, i.unwrap_or(usize::MAX));
        if i != self.selected {
            let names: Vec<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
            let (cv, t) = (&mut self.desk.canvas, &self.theme);
            for (k, on) in [(self.selected, false), (i, true)] {
                if let Some(k) = k {
                    desktop::redraw(cv, t, &mut self.ui, taskbar::H, &names, k, on);
                }
            }
            drop(names);
            self.selected = i;
            self.desk.present();
        }
    }

    fn input(&mut self) {
        let mut evs = [input::Event::default(); input::EVENTS_PER_MSG];
        for which in 0..4 {
            loop {
                let s = match which {
                    0 => &mut self.bar,
                    1 => &mut self.desk,
                    2 => match self.menu.as_mut() {
                        Some(m) => m,
                        None => break,
                    },
                    _ => match self.prompt.as_mut() {
                        Some(p) => &mut p.surf,
                        None => break,
                    },
                };
                let Ok((n, _, left)) = s.win.read(&mut evs) else { break };
                for e in &evs[..n] {
                    self.event(which, e);
                }
                if left == 0 || n == 0 {
                    break;
                }
            }
        }
    }

    fn event(&mut self, which: usize, e: &input::Event) {
        let at = Some((e.x, e.y));
        match (which, e.kind) {
            (_, display::WINDOWS) => self.relist(),
            (2, display::DISMISS) => self.close_menu(),
            (3, display::DISMISS) => self.close_prompt(),
            (3, display::POINTER) => self.prompt_point(at),
            (3, display::LEAVE) => self.prompt_point(None),
            (3, input::BUTTON) if e.code == 1 && self.prompt.is_some() => {
                self.prompt_point(at);
                self.prompt_button(e.value != 0);
            }
            (0, display::POINTER) => self.bar_point(at),
            (0, display::LEAVE) => self.bar_point(None),
            (0, input::BUTTON) if e.code == 1 => {
                self.bar_point(at);
                self.bar_button(e.value != 0);
            }
            (2, display::POINTER) => self.menu_point(at),
            (2, display::LEAVE) => self.menu_point(None),
            (2, input::BUTTON) if e.code == 1 && self.menu.is_some() => {
                self.menu_point(at);
                self.menu_button(e.value != 0);
            }
            (1, input::BUTTON) if e.code == 1 && e.value != 0 => self.desk_press(e.x, e.y),
            _ => {}
        }
    }
}

/// My `nth` spawn handle (`argN`) that speaks `protocol`, or 0.
fn arg_handle(protocol: &str, nth: usize) -> u64 {
    let mut seen = 0;
    for i in 1..=8u8 {
        let name = [b'a', b'r', b'g', b'0' + i];
        let h = handle(core::str::from_utf8(&name).unwrap());
        if h == 0 {
            break;
        }
        let mut hi = HandleInfo::default();
        if handle_info(h, &mut hi) == 0 && hi.protocol.split(|&c| c == 0).next() == Some(protocol.as_bytes()) {
            if seen == nth {
                return h;
            }
            seen += 1;
        }
    }
    0
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let name = args.split_whitespace().next().unwrap_or("clay");
    let Some(theme) = Theme::by_name(name) else { return println!("shell: no theme {}", name) };
    let (disp, root) = (arg_handle("display", 0), arg_handle("fs", 0));
    // Started at boot (DESKTOP_AT_BOOT) nobody has run `display on`; if it
    // is on already, this changes nothing.
    let _ = display::on(disp);
    let mut ui = match toolkit::load_font(root, "fonts/inter.ttf") {
        Ok(f) => f,
        Err(e) => return println!("shell: fonts/inter.ttf: {}", e),
    };
    let info = match display::info(disp) {
        Ok(i) if i.width > 0 => i,
        Ok(_) => return println!("shell: no screen"),
        Err(e) => return println!("shell: {}", e),
    };
    let (w, h) = (info.width as i32, info.height as i32);
    let base = match arg_handle("time", 0) {
        0 => None,
        t => time::now(t).ok().map(|(n, _)| n.secs - (now_ns() / 1_000_000_000) as i64),
    };
    let disk = arg_handle("fs", 1);
    let apps = all_apps(root, disk);
    // My endpoint, where the display server notifies me.
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    let to = if is_err(ep) { ep } else { handle_mint(ep, R_SEND | R_GRANT, 0) };
    if is_err(to) {
        return println!("shell: {}", err_name(to));
    }
    let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    let desk = match Surf::new(disp, to, w, h, 0, 0, display::DESKTOP, false, |cv| desktop::draw(cv, &theme, &mut ui, taskbar::H, &names, None)) {
        Ok(s) => s,
        Err(e) => return println!("shell: the desktop: {}", err_name(e)),
    };
    drop(names);
    let y = h - taskbar::H;
    let bar = match Surf::new(disp, to, w, taskbar::H, 0, y, display::PANEL, false, |_| {}) {
        Ok(s) => s,
        Err(e) => {
            desk.close();
            return println!("shell: the taskbar: {}", err_name(e));
        }
    };
    let mut sh = Shell {
        disp,
        root,
        power: arg_handle("acpi", 0),
        disk,
        to,
        screen: (w, h),
        theme,
        ui,
        bar,
        desk,
        menu: None,
        prompt: None,
        net: arg_handle("net", 0),
        rng: arg_handle("rng", 0),
        time: arg_handle("time", 0),
        apps,
        windows: Vec::new(),
        hover: None,
        start_hover: false,
        item_hover: None,
        pressed: None,
        selected: None,
        last_icon: (0, usize::MAX),
        tasks: Vec::new(),
        base,
        clock: String::new(),
        said: String::new(),
    };
    sh.clock = sh.now();
    sh.relist();
    println!("shell: desktop, {} apps", sh.apps.len());
    println!("shell: taskbar {}x{} at 0,{}{}", w, taskbar::H, y, if sh.base.is_some() { "" } else { ", no clock" });
    // Once a second: the clock, apps that ended, a restarted display server.
    timer(ep, 1_000_000, 1_000_000);
    let mut m = Message::new(0);
    loop {
        if recv(ep, &mut m) != 0 {
            continue;
        }
        if m.badge == IRQ_BADGE | TIMER_IRQ {
            sh.tick();
        } else if m.badge == IRQ_BADGE | NOTIFY_IRQ && m.args[0] & display::INPUT_BIT != 0 {
            sh.input();
        }
    }
}
