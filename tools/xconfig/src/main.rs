//! xconfig: kiln's build configuration in a window (`make xconfig`).
//!
//! The menus of kiln.kconfig on the left, the open menu's options in the
//! middle, the selected option's help on the right; Save writes .config.
//! The build bar runs `make`, `make run`, `make test`... in the tree (saving
//! first) and shows their output as it comes. The options, their rules and
//! .config are the shared core's (tools/config), as in the terminal menu.

use eframe::egui;
use kconfig::{Config, Entry, Kconfig, Kind, Menu, Value};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

fn main() -> eframe::Result {
    let usage = || -> ! {
        eprintln!("usage: xconfig [--root DIR] [--open MENU]");
        std::process::exit(2)
    };
    let (mut root, mut open) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => root = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            "--open" => open = Some(args.next().unwrap_or_else(|| usage())),
            _ => usage(),
        }
    }
    let root = root.or_else(kconfig::find_root).unwrap_or_else(|| {
        eprintln!("xconfig: no kiln.kconfig here or in a directory above");
        std::process::exit(1)
    });
    let (kc, c, warnings) = kconfig::load(&root).unwrap_or_else(|e| {
        eprintln!("xconfig: {e}");
        std::process::exit(1)
    });
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 760.0]).with_title("kiln configuration").with_app_id("kiln-xconfig"),
        ..Default::default()
    };
    let mut app = App::new(root, kc, c, warnings);
    if let Some(title) = open {
        app.menu = find_menu(&app.kc.root, &title).unwrap_or_else(|| {
            eprintln!("xconfig: no menu \"{title}\"");
            std::process::exit(1)
        });
    }
    eframe::run_native("kiln configuration", options, Box::new(move |_cc| Ok(Box::new(app))))
}

/// The path to the menu titled `title` (case ignored).
fn find_menu(m: &Menu, title: &str) -> Option<Vec<usize>> {
    for (i, e) in m.entries.iter().enumerate() {
        if let Entry::Menu(sub) = e {
            if sub.title.eq_ignore_ascii_case(title) {
                return Some(vec![i]);
            }
            if let Some(mut p) = find_menu(sub, title) {
                p.insert(0, i);
                return Some(p);
            }
        }
    }
    None
}

/// A `make` run: its output, line by line, and whether it has finished.
struct Job {
    target: String,
    child: Option<Child>,
    lines: Arc<Mutex<Vec<String>>>,
    status: Option<String>,
    started: std::time::Instant,
}

struct App {
    root: PathBuf,
    kc: Kconfig,
    c: Config,
    saved: Config,
    /// The open menu: entry indices from the root.
    menu: Vec<usize>,
    /// The option whose help is shown.
    selected: Option<usize>,
    /// Text being typed into int and string options, by symbol.
    drafts: std::collections::HashMap<usize, String>,
    message: String,
    job: Option<Job>,
    /// Whether options whose dependencies don't hold are shown (greyed).
    show_hidden: bool,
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

const TARGETS: &[(&str, &str)] = &[
    ("Build", "all"),
    ("Run", "run"),
    ("Run (serial)", "run-serial"),
    ("Test", "test"),
    ("Host tests", "kx-test"),
    ("Clean", "clean"),
];

impl App {
    fn new(root: PathBuf, kc: Kconfig, c: Config, warnings: Vec<String>) -> App {
        let message = match warnings.len() {
            0 => String::new(),
            n => format!(".config: {} ({n} problem{} skipped; Save writes it clean)", warnings[0], if n == 1 { "" } else { "s" }),
        };
        App {
            root,
            saved: c.clone(),
            kc,
            c,
            menu: vec![],
            selected: None,
            drafts: Default::default(),
            message,
            job: None,
            show_hidden: false,
        }
    }

    fn modified(&self) -> bool {
        self.kc.write_config(&self.c) != self.kc.write_config(&self.saved)
    }

    fn save(&mut self) -> bool {
        match kconfig::save(&self.root, &self.kc, &self.c) {
            Ok(()) => {
                self.saved = self.c.clone();
                self.message = format!("Saved {}", self.root.join(".config").display());
                true
            }
            Err(e) => {
                self.message = format!("Can't save .config: {e}");
                false
            }
        }
    }

    fn set(&mut self, s: usize, v: &str) {
        match self.kc.set(&mut self.c, s, v) {
            Ok(()) => self.message.clear(),
            Err(e) => self.message = e,
        }
    }

    fn running(&mut self) -> bool {
        let Some(job) = &mut self.job else { return false };
        let Some(child) = &mut job.child else { return false };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(st)) => {
                let secs = job.started.elapsed().as_secs_f32();
                job.status = Some(if st.success() { format!("make {} finished in {secs:.1} s", job.target) } else { format!("make {} failed ({st}) after {secs:.1} s", job.target) });
                job.child = None;
                false
            }
            Err(e) => {
                job.status = Some(format!("make {}: {e}", job.target));
                job.child = None;
                false
            }
        }
    }

    fn start(&mut self, target: &str, ctx: &egui::Context) {
        if self.running() {
            return;
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        if self.modified() {
            if !self.save() {
                return;
            }
            lines.lock().unwrap().push("(saved .config first)".to_string());
        }
        lines.lock().unwrap().push(format!("$ make {target}"));
        // In a process group of its own, so Stop reaches what it starts
        // (cargo, the test runner, QEMU).
        let spawned = Command::new("make")
            .arg(target)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                self.message = format!("Can't run make: {e}");
                return;
            }
        };
        let pipe = |r: Box<dyn Read + Send>, lines: Arc<Mutex<Vec<String>>>, ctx: egui::Context| {
            std::thread::spawn(move || {
                for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
                    // Drop terminal escapes (QEMU's, cargo's colour).
                    let text = String::from_utf8_lossy(&line).replace('\r', "");
                    let mut clean = String::new();
                    let mut esc = false;
                    for ch in text.chars() {
                        match (esc, ch) {
                            (false, '\x1b') => esc = true,
                            (true, c) if c.is_ascii_alphabetic() => esc = false,
                            (true, _) => {}
                            (false, c) => clean.push(c),
                        }
                    }
                    lines.lock().unwrap().push(clean);
                    ctx.request_repaint();
                }
            });
        };
        pipe(Box::new(child.stdout.take().unwrap()), lines.clone(), ctx.clone());
        pipe(Box::new(child.stderr.take().unwrap()), lines.clone(), ctx.clone());
        self.job = Some(Job { target: target.into(), child: Some(child), lines, status: None, started: std::time::Instant::now() });
    }

    fn stop(&mut self) {
        if let Some(Job { child: Some(c), lines, .. }) = &mut self.job {
            // The whole group: make and everything under it.
            let _ = Command::new("kill").args(["-TERM", "--", &format!("-{}", c.id())]).status();
            lines.lock().unwrap().push("(stopped)".into());
        }
    }

    // -- drawing ----------------------------------------------------------

    fn menu_tree(&mut self, ui: &mut egui::Ui, path: Vec<usize>) {
        let m = menu_at(&self.kc, &path).clone();
        for (i, e) in m.entries.iter().enumerate() {
            if let Entry::Menu(sub) = e {
                let mut p = path.clone();
                p.push(i);
                let visible = self.kc.menu_visible(&self.c, sub);
                let has_sub = sub.entries.iter().any(|e| matches!(e, Entry::Menu(_)));
                let label = egui::RichText::new(&sub.title);
                let label = if visible { label } else { label.weak() };
                if has_sub {
                    let id = ui.make_persistent_id(("menu", &p));
                    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
                        .show_header(ui, |ui| {
                            if ui.selectable_label(self.menu == p, label).clicked() {
                                self.menu = p.clone();
                            }
                        })
                        .body(|ui| self.menu_tree(ui, p.clone()));
                } else if ui.selectable_label(self.menu == p, label).clicked() {
                    self.menu = p;
                }
            }
        }
    }

    fn options(&mut self, ui: &mut egui::Ui) {
        let path = self.menu.clone();
        let m = menu_at(&self.kc, &path).clone();
        if path.is_empty() {
            ui.heading(&self.kc.root.title);
            ui.label("Pick a menu on the left. Save writes .config, which make reads; the build bar below saves and runs make.");
            ui.add_space(8.0);
        } else {
            ui.heading(&m.title);
            if !self.kc.menu_visible(&self.c, &m) {
                let deps: Vec<String> = m.depends.iter().map(|e| e.to_string()).collect();
                ui.colored_label(ui.visuals().warn_fg_color, format!("This menu is off: it needs {}.", deps.join(" && ")));
            }
            ui.add_space(6.0);
        }
        egui::Grid::new(("opts", &path)).num_columns(2).spacing([16.0, 8.0]).striped(true).show(ui, |ui| {
            for e in &m.entries {
                match e {
                    Entry::Menu(sub) => {
                        if ui.link(format!("{}  ›", sub.title)).clicked() {
                            let i = m.entries.iter().position(|x| std::ptr::eq(x, e)).unwrap();
                            self.menu.push(i);
                        }
                        ui.label("");
                        ui.end_row();
                    }
                    Entry::Comment(t) => {
                        ui.label(egui::RichText::new(t).italics().weak());
                        ui.label("");
                        ui.end_row();
                    }
                    Entry::Sym(s) => self.option_row(ui, *s),
                }
            }
        });
        ui.add_space(8.0);
        ui.checkbox(&mut self.show_hidden, "Show options that are off (their dependencies don't hold)");
    }

    fn option_row(&mut self, ui: &mut egui::Ui, s: usize) {
        let visible = self.kc.visible(&self.c, s);
        if !visible && !self.show_hidden {
            return;
        }
        let sym = self.kc.syms[s].clone();
        let changed = self.c.values[s] != self.kc.default(s);
        let mut name = egui::RichText::new(&sym.prompt);
        if changed {
            name = name.strong();
        }
        let r = ui.add_enabled(visible, egui::Label::new(name).sense(egui::Sense::click()));
        if r.clicked() {
            self.selected = Some(s);
        }
        r.on_hover_text(format!("{}{}", kconfig::PREFIX, sym.name));
        ui.add_enabled_ui(visible, |ui| {
            let mut focus = false;
            match &sym.kind {
                Kind::Bool => {
                    let mut b = self.c.values[s] == Value::Bool(true);
                    let r = ui.checkbox(&mut b, "");
                    focus |= r.clicked() || r.has_focus();
                    if r.changed() {
                        self.set(s, if b { "y" } else { "n" });
                    }
                }
                Kind::Choice(opts) => {
                    let now = self.c.values[s].text();
                    let label = opts.iter().find(|&&o| self.kc.syms[o].name == now).map(|&o| self.kc.syms[o].prompt.clone()).unwrap_or_default();
                    let mut pick = None;
                    let r = egui::ComboBox::from_id_salt(("choice", s)).selected_text(label).width(380.0).show_ui(ui, |ui| {
                        for &o in opts {
                            let r = ui.selectable_label(self.kc.syms[o].name == now, &self.kc.syms[o].prompt);
                            if r.clicked() {
                                pick = Some(o);
                            }
                            r.on_hover_text(&self.kc.syms[o].help);
                        }
                    });
                    focus |= r.response.clicked();
                    if let Some(o) = pick {
                        let name = self.kc.syms[o].name.clone();
                        self.set(s, &name);
                    }
                }
                Kind::Int { min, max } => {
                    let Value::Int(mut v) = self.c.values[s] else { return };
                    let r = ui.add(egui::DragValue::new(&mut v).range(*min..=*max).speed(0.1));
                    focus |= r.clicked() || r.has_focus();
                    if r.changed() {
                        self.set(s, &v.to_string());
                    }
                    if *min != i64::MIN {
                        ui.label(egui::RichText::new(format!("{min} to {max}")).weak());
                    }
                }
                Kind::Str => {
                    let draft = self.drafts.entry(s).or_insert_with(|| self.c.values[s].text());
                    let r = ui.add(egui::TextEdit::singleline(draft).desired_width(260.0));
                    focus |= r.has_focus();
                    if r.changed() {
                        let d = draft.clone();
                        self.set(s, &d);
                    }
                }
            }
            if changed && ui.small_button("↺").on_hover_text(format!("Back to the default ({})", self.kc.default(s).text())).clicked() {
                let d = self.kc.default(s).text();
                self.drafts.remove(&s);
                self.set(s, &d);
            }
            if focus {
                self.selected = Some(s);
            }
        });
        ui.end_row();
    }

    fn help(&self, ui: &mut egui::Ui) {
        let Some(s) = self.selected else {
            ui.label(egui::RichText::new("Click an option to see its help.").weak());
            return;
        };
        let sym = &self.kc.syms[s];
        ui.heading(&sym.prompt);
        ui.monospace(format!("{}{}", kconfig::PREFIX, sym.name));
        ui.add_space(4.0);
        let kind = match &sym.kind {
            Kind::Bool => "bool".to_string(),
            Kind::Int { min, max } => format!("int, {min} to {max}"),
            Kind::Str => "string".to_string(),
            Kind::Choice(_) => "choice".to_string(),
        };
        egui::Grid::new("facts").num_columns(2).show(ui, |ui| {
            ui.label("Type");
            ui.label(kind);
            ui.end_row();
            ui.label("Default");
            ui.monospace(self.kc.default(s).text());
            ui.end_row();
            ui.label("Build sees");
            ui.monospace(self.kc.effective(&self.c, s).text());
            ui.end_row();
            if !sym.depends.is_empty() {
                ui.label("Depends on");
                ui.monospace(sym.depends.iter().map(|e| e.to_string()).collect::<Vec<_>>().join(" && "));
                ui.end_row();
            }
        });
        ui.separator();
        let help = if sym.help.is_empty() { sym.choice.map(|c| self.kc.syms[c].help.as_str()).unwrap_or("") } else { &sym.help };
        // Paragraphs reflow; lines indented past the first stay as they are.
        for para in help.split("\n\n") {
            let text = para.lines().map(str::trim).collect::<Vec<_>>().join(" ");
            ui.label(if text.is_empty() { "(no help text)".to_string() } else { text });
            ui.add_space(4.0);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        let running = self.running();
        if running {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("kiln");
                ui.separator();
                if ui.add_enabled(self.modified(), egui::Button::new("💾 Save")).on_hover_text("Write .config").clicked() {
                    self.save();
                }
                if ui.add_enabled(self.modified(), egui::Button::new("Revert")).on_hover_text("Back to what .config holds").clicked() {
                    self.c = self.saved.clone();
                    self.drafts.clear();
                    self.message = "Reverted to .config".into();
                }
                if ui.button("Defaults").on_hover_text("Every option back to its default (Save to keep)").clicked() {
                    self.c = self.kc.defaults();
                    self.drafts.clear();
                    self.message = "Every option is back to its default; Save to keep it".into();
                }
                ui.separator();
                if self.modified() {
                    ui.colored_label(ui.visuals().warn_fg_color, "modified");
                }
                ui.label(&self.message);
            });
        });
        egui::Panel::bottom("build").resizable(true).default_size(230.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Build");
                for (label, target) in TARGETS {
                    let r = ui.add_enabled(!running, egui::Button::new(*label)).on_hover_text(format!("make {target} (saves first)"));
                    if r.clicked() {
                        self.start(target, ctx);
                    }
                }
                if running && ui.button("■ Stop").clicked() {
                    self.stop();
                }
                if let Some(job) = &self.job {
                    ui.separator();
                    match &job.status {
                        Some(s) => ui.label(s),
                        None => ui.label(format!("make {}: {:.0} s…", job.target, job.started.elapsed().as_secs_f32())),
                    };
                }
            });
            ui.separator();
            let lines = self.job.as_ref().map(|j| j.lines.lock().unwrap().clone()).unwrap_or_default();
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                if lines.is_empty() {
                    ui.label(egui::RichText::new("make's output shows here.").weak());
                }
                for l in &lines {
                    let t = egui::RichText::new(l).monospace();
                    ui.label(if l.starts_with("error") || l.contains("FAIL") { t.color(ui.visuals().error_fg_color) } else { t });
                }
            });
        });
        egui::Panel::left("menus").resizable(true).default_size(200.0).show(ui, |ui| {
            ui.add_space(4.0);
            if ui.selectable_label(self.menu.is_empty(), egui::RichText::new(&self.kc.root.title).strong()).clicked() {
                self.menu.clear();
            }
            ui.separator();
            egui::ScrollArea::vertical().show(ui, |ui| self.menu_tree(ui, vec![]));
        });
        egui::Panel::right("help").resizable(true).default_size(320.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.help(ui));
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.options(ui));
        });
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S)) && self.modified() {
            self.save();
        }
    }

    fn on_exit(&mut self) {
        self.stop();
    }
}
