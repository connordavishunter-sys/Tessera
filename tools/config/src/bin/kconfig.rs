//! kconfig: kiln's build configuration in the terminal.
//!
//!   kconfig [menu]        the menu (`make config`)
//!   kconfig olddefconfig  write .config: its values, defaults for options it lacks
//!   kconfig defconfig     write .config with every default
//!   kconfig check         check kiln.kconfig and .config
//!   kconfig show          print the effective values
//!   kconfig diff          print the options not at their defaults (exit 1 if any)
//!
//! It runs from anywhere in the tree (it looks up for kiln.kconfig), or
//! `--root DIR`. The menu uses only std: the terminal goes raw through
//! `stty`, and drawing is ANSI escape codes.

use kconfig::{Config, Entry, Kconfig, Kind, Menu, Value};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("kconfig: {msg}");
    std::process::exit(1);
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let root = match args.iter().position(|a| a == "--root") {
        Some(i) => {
            let r = args.get(i + 1).cloned().unwrap_or_else(|| fail("--root needs a directory"));
            args.drain(i..i + 2);
            PathBuf::from(r)
        }
        None => kconfig::find_root().unwrap_or_else(|| fail("no kiln.kconfig here or in a directory above")),
    };
    let (kc, c, warnings) = kconfig::load(&root).unwrap_or_else(|e| fail(e));
    let cmd = args.first().map(String::as_str).unwrap_or("menu");
    match cmd {
        "menu" => {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                fail("the menu needs a terminal (or use `make xconfig` for a window)");
            }
            menu(&root, kc, c, warnings);
        }
        "olddefconfig" | "defconfig" => {
            let c = if cmd == "defconfig" { kc.defaults() } else { c };
            for w in &warnings {
                eprintln!("kconfig: .config {w} (dropped)");
            }
            let old = std::fs::read_to_string(root.join(".config")).unwrap_or_default();
            if cmd == "defconfig" || old != kc.write_config(&c) {
                kconfig::save(&root, &kc, &c).unwrap_or_else(|e| fail(format!(".config: {e}")));
                eprintln!("kconfig: wrote .config");
            }
        }
        "check" => {
            for w in &warnings {
                eprintln!("kconfig: .config {w}");
            }
            if !warnings.is_empty() {
                std::process::exit(1);
            }
            println!("kiln.kconfig: {} options; .config is fine", kc.syms.len());
        }
        "diff" => {
            let mut n = 0;
            for s in 0..kc.syms.len() {
                let (now, def) = (kc.effective(&c, s), kc.effective(&kc.defaults(), s));
                if kc.syms[s].choice.is_none() && now != def {
                    println!("  {}{} = {} (default {})", kconfig::PREFIX, kc.syms[s].name, now.text(), def.text());
                    n += 1;
                }
            }
            std::process::exit(if n == 0 { 0 } else { 1 });
        }
        "show" => {
            for s in 0..kc.syms.len() {
                if kc.syms[s].choice.is_none() {
                    println!("{} = {}", kc.syms[s].name, kc.effective(&c, s).text());
                }
            }
        }
        other => fail(format!("unknown command '{other}' (menu, olddefconfig, defconfig, check, show, diff)")),
    }
}

// ---------------------------------------------------------------------------
// The terminal
// ---------------------------------------------------------------------------

fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty").args(args).stdin(Stdio::inherit()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Raw mode, the alternate screen and a hidden cursor, until dropped (or
/// a panic).
struct Term {
    saved: String,
}

const LEAVE: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";

impl Term {
    fn new() -> Term {
        let saved = stty(&["-g"]).unwrap_or_else(|| fail("stty can't read the terminal's settings"));
        // Reads return after a tenth of a second with nothing: how a lone
        // Esc is told from the start of an arrow key.
        stty(&["raw", "-echo", "min", "0", "time", "1"]);
        let restore = saved.clone();
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            print!("{LEAVE}");
            let _ = std::io::stdout().flush();
            stty(&[&restore]);
            hook(info);
        }));
        print!("\x1b[?1049h\x1b[?25l");
        Term { saved }
    }

    fn size() -> (usize, usize) {
        stty(&["size"])
            .and_then(|s| {
                let mut it = s.split_whitespace().map(|n| n.parse::<usize>().ok());
                Some((it.next()??, it.next()??))
            })
            .unwrap_or((24, 80))
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        print!("{LEAVE}");
        let _ = std::io::stdout().flush();
        stty(&[&self.saved]);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Backspace,
    Char(char),
}

/// The next key; None after a tenth of a second without one.
fn key(input: &mut std::io::Stdin, pending: &mut Vec<u8>) -> Option<Key> {
    let mut buf = [0u8; 64];
    if pending.is_empty() {
        let n = input.read(&mut buf).unwrap_or(0);
        pending.extend_from_slice(&buf[..n]);
    }
    if pending.is_empty() {
        return None;
    }
    let take = |p: &mut Vec<u8>, n: usize| {
        p.drain(..n);
    };
    let b = pending[0];
    if b == 0x1b {
        if pending.len() == 1 {
            // Maybe the rest of a sequence is on its way.
            let n = input.read(&mut buf).unwrap_or(0);
            pending.extend_from_slice(&buf[..n]);
        }
        if pending.len() >= 3 && (pending[1] == b'[' || pending[1] == b'O') {
            let seqs: &[(&[u8], Key)] = &[
                (b"A", Key::Up),
                (b"B", Key::Down),
                (b"C", Key::Right),
                (b"D", Key::Left),
                (b"H", Key::Home),
                (b"F", Key::End),
                (b"5~", Key::PageUp),
                (b"6~", Key::PageDown),
                (b"1~", Key::Home),
                (b"4~", Key::End),
                (b"3~", Key::Backspace),
            ];
            for (s, k) in seqs {
                if pending[2..].starts_with(s) {
                    take(pending, 2 + s.len());
                    return Some(*k);
                }
            }
            // Something else: drop the sequence.
            let end = pending[2..].iter().position(|c| (0x40..0x7f).contains(c)).map_or(pending.len(), |i| i + 3);
            take(pending, end);
            return None;
        }
        take(pending, 1);
        return Some(Key::Esc);
    }
    // A UTF-8 character, whole.
    let len = match b {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
    .min(pending.len());
    let ch = std::str::from_utf8(&pending[..len]).ok().and_then(|s| s.chars().next());
    take(pending, len);
    Some(match (b, ch) {
        (b'\r' | b'\n', _) => Key::Enter,
        (0x7f | 0x08, _) => Key::Backspace,
        (_, Some(c)) => Key::Char(c),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// The menu
// ---------------------------------------------------------------------------

/// A line of a menu.
#[derive(Clone)]
enum Row {
    Menu(Vec<usize>),
    Sym(usize),
    Comment(String),
}

/// What is on the screen: a menu (by the path of entry indices from the
/// root), a choice's options, or help.
#[derive(Clone)]
enum View {
    Menu { path: Vec<usize>, cursor: usize, top: usize },
    Choice { sym: usize, cursor: usize },
    Help { title: String, text: Vec<String>, top: usize },
}

struct App {
    root: PathBuf,
    kc: Kconfig,
    c: Config,
    saved: Config,
    views: Vec<View>,
    status: String,
    /// Editing a value: the symbol and the text so far.
    edit: Option<(usize, String)>,
    /// Asked whether to save before quitting.
    asking: bool,
    quit: bool,
}

fn menu_at<'a>(kc: &'a Kconfig, path: &[usize]) -> &'a Menu {
    let mut m = &kc.root;
    for &i in path {
        if let Entry::Menu(sub) = &m.entries[i] {
            m = sub;
        }
    }
    m
}

fn menu(root: &Path, kc: Kconfig, c: Config, warnings: Vec<String>) {
    let status = match warnings.first() {
        Some(w) => format!(".config {w} ({} problem{} skipped)", warnings.len(), if warnings.len() == 1 { "" } else { "s" }),
        None => String::new(),
    };
    let mut app = App {
        root: root.to_path_buf(),
        saved: c.clone(),
        kc,
        c,
        views: vec![View::Menu { path: vec![], cursor: 0, top: 0 }],
        status,
        edit: None,
        asking: false,
        quit: false,
    };
    let _term = Term::new();
    let mut input = std::io::stdin();
    let mut pending = Vec::new();
    let mut size = (0, 0);
    let mut dirty = true;
    let mut idle = 0;
    while !app.quit {
        // The size, now and then (resizes need no signal handler).
        if dirty || idle % 5 == 0 {
            let s = Term::size();
            dirty |= s != size;
            size = s;
        }
        if dirty {
            app.draw(size.0, size.1);
            dirty = false;
        }
        match key(&mut input, &mut pending) {
            Some(k) => {
                app.key(k, size.0);
                dirty = true;
                idle = 0;
            }
            None => idle += 1,
        }
    }
}

impl App {
    fn modified(&self) -> bool {
        self.kc.write_config(&self.c) != self.kc.write_config(&self.saved)
    }

    fn rows(&self, path: &[usize]) -> Vec<Row> {
        let m = menu_at(&self.kc, path);
        let mut rows = Vec::new();
        for (i, e) in m.entries.iter().enumerate() {
            match e {
                Entry::Menu(sub) if self.kc.menu_visible(&self.c, sub) => {
                    let mut p = path.to_vec();
                    p.push(i);
                    rows.push(Row::Menu(p));
                }
                Entry::Menu(_) => {}
                Entry::Sym(s) if self.kc.visible(&self.c, *s) => rows.push(Row::Sym(*s)),
                Entry::Sym(_) => {}
                Entry::Comment(t) => rows.push(Row::Comment(t.clone())),
            }
        }
        rows
    }

    fn row_text(&self, r: &Row) -> String {
        match r {
            Row::Menu(p) => format!("    {}  --->", menu_at(&self.kc, p).title),
            Row::Comment(t) => format!("    *** {t} ***"),
            Row::Sym(s) => {
                let sym = &self.kc.syms[*s];
                match (&sym.kind, &self.c.values[*s]) {
                    (Kind::Bool, Value::Bool(b)) => format!("[{}] {}", if *b { '*' } else { ' ' }, sym.prompt),
                    (Kind::Choice(opts), v) => {
                        let chosen = opts.iter().find(|&&o| self.kc.syms[o].name == v.text()).map(|&o| self.kc.syms[o].prompt.as_str()).unwrap_or("?");
                        format!("    {} ({})  --->", sym.prompt, chosen)
                    }
                    (_, v) => format!("({}) {}", v.text(), sym.prompt),
                }
            }
        }
    }

    fn help_of(&self, s: usize) -> (String, Vec<String>) {
        let sym = &self.kc.syms[s];
        let mut t = Vec::new();
        t.push(format!("{}{}", kconfig::PREFIX, sym.name));
        let kind = match &sym.kind {
            Kind::Bool => "bool".to_string(),
            Kind::Int { min, max } => format!("int, {min} to {max}"),
            Kind::Str => "string".to_string(),
            Kind::Choice(_) => "choice".to_string(),
        };
        t.push(format!("Type: {kind}"));
        t.push(format!("Default: {}", self.kc.default(s).text()));
        t.push(format!("Now: {}", self.kc.effective(&self.c, s).text()));
        let deps: Vec<String> = sym.depends.iter().map(|e| e.to_string()).collect();
        if !deps.is_empty() {
            t.push(format!("Depends on: {}", deps.join(" && ")));
        }
        t.push(String::new());
        let help = if sym.help.is_empty() { sym.choice.map(|ch| self.kc.syms[ch].help.clone()).unwrap_or_default() } else { sym.help.clone() };
        if help.is_empty() {
            t.push("(no help text)".into());
        }
        t.extend(help.lines().map(String::from));
        (sym.prompt.clone(), t)
    }

    fn draw(&mut self, h: usize, w: usize) {
        let mut out = String::from("\x1b[H\x1b[2J");
        let fit = |s: &str, n: usize| -> String {
            let mut t: String = s.chars().take(n).collect();
            let len = t.chars().count();
            t.extend(std::iter::repeat_n(' ', n - len));
            t
        };
        let at = |out: &mut String, row: usize| out.push_str(&format!("\x1b[{};1H", row + 1));
        let title = format!(" {}{}", self.kc.root.title, if self.modified() { " (modified)" } else { "" });
        at(&mut out, 0);
        out.push_str(&format!("\x1b[1;37;44m{}\x1b[0m", fit(&title, w)));
        let crumbs: Vec<String> = self
            .views
            .iter()
            .filter_map(|v| match v {
                View::Menu { path, .. } if !path.is_empty() => Some(menu_at(&self.kc, path).title.clone()),
                View::Choice { sym, .. } => Some(self.kc.syms[*sym].prompt.clone()),
                View::Help { title, .. } => Some(format!("Help: {title}")),
                _ => None,
            })
            .collect();
        at(&mut out, 1);
        out.push_str(&format!("\x1b[1m{}\x1b[0m", fit(&format!(" {}", if crumbs.is_empty() { "Main menu".into() } else { crumbs.join(" > ") }), w)));
        let keys = match self.views.last() {
            Some(View::Help { .. }) => " Up/Down scroll   any other key: back",
            Some(View::Choice { .. }) => " Up/Down move   Enter/Space choose   Left/Esc back   ? help",
            _ => " Up/Down move  Enter open/change  Space toggle  Left/Esc back  ? help  d default  s save  q quit",
        };
        at(&mut out, 2);
        out.push_str(&format!("\x1b[2m{}\x1b[0m", fit(keys, w)));
        let list_top = 4;
        let help_lines = 4;
        let list_h = h.saturating_sub(list_top + help_lines + 2).max(1);
        let mut info = String::new();
        match self.views.last_mut().cloned() {
            Some(View::Menu { path, mut cursor, mut top }) => {
                let rows = self.rows(&path);
                cursor = cursor.min(rows.len().saturating_sub(1));
                if cursor < top {
                    top = cursor;
                }
                if cursor >= top + list_h {
                    top = cursor + 1 - list_h;
                }
                for (i, r) in rows.iter().enumerate().skip(top).take(list_h) {
                    at(&mut out, list_top + i - top);
                    let text = fit(&format!(" {}", self.row_text(r)), w);
                    if i == cursor {
                        out.push_str(&format!("\x1b[7m{text}\x1b[0m"));
                    } else if matches!(r, Row::Comment(_)) {
                        out.push_str(&format!("\x1b[2m{text}\x1b[0m"));
                    } else {
                        out.push_str(&text);
                    }
                }
                if rows.is_empty() {
                    at(&mut out, list_top);
                    out.push_str("    (nothing here is available with the current settings)");
                }
                if let Some(Row::Sym(s)) = rows.get(cursor) {
                    info = self.kc.syms[*s].help.clone();
                    if info.is_empty() && matches!(self.kc.syms[*s].kind, Kind::Choice(_)) {
                        info = "Enter: pick one.".into();
                    }
                } else if let Some(Row::Menu(_)) = rows.get(cursor) {
                    info = "Enter: open this menu.".into();
                }
                if let Some(View::Menu { cursor: c, top: t, .. }) = self.views.last_mut() {
                    (*c, *t) = (cursor, top);
                }
            }
            Some(View::Choice { sym, cursor }) => {
                let Kind::Choice(opts) = &self.kc.syms[sym].kind else { return };
                for (i, &o) in opts.iter().enumerate().take(list_h) {
                    at(&mut out, list_top + i);
                    let on = self.c.values[o] == Value::Bool(true);
                    let text = fit(&format!(" ({}) {}", if on { 'X' } else { ' ' }, self.kc.syms[o].prompt), w);
                    out.push_str(&if i == cursor { format!("\x1b[7m{text}\x1b[0m") } else { text });
                }
                info = self.kc.syms[opts[cursor]].help.clone();
                if info.is_empty() {
                    info = self.kc.syms[sym].help.clone();
                }
            }
            Some(View::Help { text, top, .. }) => {
                for (i, l) in text.iter().skip(top).take(list_h + help_lines).enumerate() {
                    at(&mut out, list_top + i);
                    out.push_str(&fit(&format!("  {l}"), w));
                }
            }
            None => {}
        }
        if !matches!(self.views.last(), Some(View::Help { .. })) {
            let base = list_top + list_h + 1;
            at(&mut out, base - 1);
            out.push_str(&format!("\x1b[2m{}\x1b[0m", "─".repeat(w)));
            for (i, l) in info.lines().take(help_lines).enumerate() {
                at(&mut out, base + i);
                out.push_str(&format!("\x1b[36m{}\x1b[0m", fit(&format!(" {l}"), w)));
            }
        }
        at(&mut out, h.saturating_sub(1));
        let bottom = if let Some((s, text)) = &self.edit {
            format!(" {}: {text}_   (Enter set, Esc cancel)", self.kc.syms[*s].prompt)
        } else if self.asking {
            " Save the changes to .config?  y: yes   n: no, quit   Esc: back".into()
        } else {
            format!(" {}", self.status)
        };
        out.push_str(&format!("\x1b[1;33m{}\x1b[0m", fit(&bottom, w)));
        print!("{out}");
        let _ = std::io::stdout().flush();
    }

    fn save(&mut self) {
        match kconfig::save(&self.root, &self.kc, &self.c) {
            Ok(()) => {
                self.saved = self.c.clone();
                self.status = format!("saved {}", self.root.join(".config").display());
            }
            Err(e) => self.status = format!("can't save .config: {e}"),
        }
    }

    fn set(&mut self, s: usize, v: &str) {
        match self.kc.set(&mut self.c, s, v) {
            Ok(()) => self.status.clear(),
            Err(e) => self.status = e,
        }
    }

    fn key(&mut self, k: Key, h: usize) {
        let page = h.saturating_sub(10).max(1);
        if let Some((s, text)) = &mut self.edit {
            match k {
                Key::Enter => {
                    let (s, text) = (*s, text.clone());
                    self.edit = None;
                    self.set(s, &text);
                }
                Key::Esc => self.edit = None,
                Key::Backspace => {
                    text.pop();
                }
                Key::Char(c) if !c.is_control() => text.push(c),
                _ => {}
            }
            return;
        }
        if self.asking {
            match k {
                Key::Char('y') | Key::Char('Y') => {
                    self.save();
                    self.quit = self.status.starts_with("saved");
                }
                Key::Char('n') | Key::Char('N') => self.quit = true,
                Key::Esc => {}
                _ => return,
            }
            self.asking = false;
            return;
        }
        let quit = |app: &mut App| {
            if app.modified() { app.asking = true } else { app.quit = true }
        };
        match self.views.last().cloned() {
            Some(View::Help { text, top, .. }) => match k {
                Key::Up | Key::Char('k') => self.scroll_help(top.saturating_sub(1)),
                Key::Down | Key::Char('j') => self.scroll_help((top + 1).min(text.len().saturating_sub(1))),
                _ => {
                    self.views.pop();
                }
            },
            Some(View::Choice { sym, cursor }) => {
                let Kind::Choice(opts) = self.kc.syms[sym].kind.clone() else { return };
                let mut c = cursor;
                match k {
                    Key::Up | Key::Char('k') => c = c.saturating_sub(1),
                    Key::Down | Key::Char('j') => c = (c + 1).min(opts.len() - 1),
                    Key::Home => c = 0,
                    Key::End => c = opts.len() - 1,
                    Key::Enter | Key::Char(' ') | Key::Right => {
                        let name = self.kc.syms[opts[c]].name.clone();
                        self.set(sym, &name);
                        self.views.pop();
                        return;
                    }
                    Key::Char('?') => {
                        let (t, text) = self.help_of(opts[c]);
                        self.views.push(View::Help { title: t, text, top: 0 });
                        return;
                    }
                    Key::Left | Key::Esc | Key::Backspace | Key::Char('h') => {
                        self.views.pop();
                        return;
                    }
                    Key::Char('q') => return quit(self),
                    _ => {}
                }
                if let Some(View::Choice { cursor, .. }) = self.views.last_mut() {
                    *cursor = c;
                }
            }
            Some(View::Menu { path, cursor, .. }) => {
                let rows = self.rows(&path);
                let n = rows.len();
                let mut c = cursor;
                let row = rows.get(cursor).cloned();
                match k {
                    Key::Up | Key::Char('k') => c = c.saturating_sub(1),
                    Key::Down | Key::Char('j') => c = (c + 1).min(n.saturating_sub(1)),
                    Key::PageUp => c = c.saturating_sub(page),
                    Key::PageDown => c = (c + page).min(n.saturating_sub(1)),
                    Key::Home => c = 0,
                    Key::End => c = n.saturating_sub(1),
                    Key::Left | Key::Esc | Key::Backspace | Key::Char('h') => {
                        if self.views.len() > 1 {
                            self.views.pop();
                        } else {
                            quit(self);
                        }
                        return;
                    }
                    Key::Char('q') => return quit(self),
                    Key::Char('s') => return self.save(),
                    Key::Char('?') => {
                        if let Some(Row::Sym(s)) = row {
                            let (t, text) = self.help_of(s);
                            self.views.push(View::Help { title: t, text, top: 0 });
                        }
                        return;
                    }
                    Key::Char('d') => {
                        if let Some(Row::Sym(s)) = row {
                            let d = self.kc.default(s).text();
                            self.set(s, &d);
                            self.status = format!("{} back to its default", self.kc.syms[s].prompt);
                        }
                        return;
                    }
                    Key::Char('y') | Key::Char('n') => {
                        if let Some(Row::Sym(s)) = row
                            && self.kc.syms[s].kind == Kind::Bool
                        {
                            let v = if k == Key::Char('y') { "y" } else { "n" };
                            self.set(s, v);
                        }
                        return;
                    }
                    Key::Enter | Key::Right | Key::Char(' ') | Key::Char('l') => {
                        match row {
                            Some(Row::Menu(p)) if k != Key::Char(' ') => self.views.push(View::Menu { path: p, cursor: 0, top: 0 }),
                            Some(Row::Sym(s)) => match &self.kc.syms[s].kind {
                                Kind::Bool => {
                                    let v = if self.c.values[s] == Value::Bool(true) { "n" } else { "y" };
                                    self.set(s, v);
                                }
                                Kind::Choice(opts) => {
                                    let at = opts.iter().position(|&o| self.c.values[o] == Value::Bool(true)).unwrap_or(0);
                                    self.views.push(View::Choice { sym: s, cursor: at });
                                }
                                Kind::Int { .. } | Kind::Str if k != Key::Char(' ') => {
                                    self.edit = Some((s, self.c.values[s].text()));
                                }
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    _ => {}
                }
                if let Some(View::Menu { cursor, .. }) = self.views.last_mut() {
                    *cursor = c;
                }
            }
            None => {}
        }
    }

    fn scroll_help(&mut self, to: usize) {
        if let Some(View::Help { top, .. }) = self.views.last_mut() {
            *top = to;
        }
    }
}
