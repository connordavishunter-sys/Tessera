//! kiln's build configuration: the options `kiln.kconfig` declares, the
//! values `.config` holds, and what the build makes of them.
//!
//! `kiln.kconfig` is a small dialect of Linux's Kconfig:
//!
//! ```text
//! mainmenu "kiln configuration"
//!
//! menu "Running in QEMU"
//!
//! config QEMU_KVM
//!     bool "Use KVM"
//!     default n
//!     help
//!       Hardware virtualization (needs /dev/kvm).
//!
//! config QEMU_MEMORY
//!     string "Guest memory"
//!     default "256M"
//!
//! config RAMDISK_MIB
//!     int "Ramdisk size (MiB)"
//!     range 2 8
//!     default 4
//!     depends on !QEMU_KVM || RAMDISK_BIG
//!
//! choice QEMU_CPU
//!     prompt "CPU model"
//!     default QEMU_CPU_DEFAULT
//! config QEMU_CPU_DEFAULT
//!     bool "QEMU's default"
//! config QEMU_CPU_HOST
//!     bool "The host's"
//! endchoice
//!
//! endmenu
//! ```
//!
//! Options are `bool`, `int` (with an optional `range`) and `string`; a
//! `choice` is a group of bools of which exactly one is set, and is itself
//! a string symbol whose value is the chosen option's name. `depends on`
//! takes `!`, `&&`, `||`, parentheses and `SYM = value` / `SYM != value`,
//! and applies to a menu (so to all it holds) or an option. An option
//! whose dependencies don't hold is hidden and takes its default (`n` for
//! a bool). `help` text runs on while lines are indented as deep as its
//! first line, or blank.
//!
//! `.config` is `KILN_<NAME>=value` lines (bools `y`, or a
//! `# KILN_<NAME> is not set` comment), which the Makefile includes, so
//! values are written unquoted. `rust()` renders the values as Rust
//! constants, which abi's build script puts in `abi::config`.

use std::fmt::Write as _;
use std::path::Path;

/// The prefix of every name in `.config`.
pub const PREFIX: &str = "KILN_";

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Int { min: i64, max: i64 },
    Str,
    /// A choice: its options, the indices of their (bool) symbols.
    Choice(Vec<usize>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl Value {
    /// As `.config` holds it (for a bool: `y` or `n`).
    pub fn text(&self) -> String {
        match self {
            Value::Bool(b) => if *b { "y" } else { "n" }.into(),
            Value::Int(i) => i.to_string(),
            Value::Str(s) => s.clone(),
        }
    }

    fn truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Str(s) => !s.is_empty(),
        }
    }
}

/// A `depends on` expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Sym(String),
    Eq(String, String),
    Ne(String, String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

impl std::fmt::Display for Expr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Expr::Sym(s) => write!(f, "{s}"),
            Expr::Eq(s, v) => write!(f, "{s} = \"{v}\""),
            Expr::Ne(s, v) => write!(f, "{s} != \"{v}\""),
            Expr::Not(e) => write!(f, "!{e}"),
            Expr::And(a, b) => write!(f, "({a} && {b})"),
            Expr::Or(a, b) => write!(f, "({a} || {b})"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Symbol {
    pub name: String,
    pub kind: Kind,
    pub prompt: String,
    /// The default as written (a bool's `y`/`n`, a choice's option name).
    pub default: Option<String>,
    pub help: String,
    /// Its own `depends on` and its menus', all of which must hold.
    pub depends: Vec<Expr>,
    /// The choice it is an option of.
    pub choice: Option<usize>,
    /// Where it is declared, for messages.
    pub line: usize,
}

/// What a menu shows, in order.
#[derive(Clone, Debug)]
pub enum Entry {
    Menu(Menu),
    /// A symbol (a choice's options are in its `Kind::Choice`, not here).
    Sym(usize),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct Menu {
    pub title: String,
    pub depends: Vec<Expr>,
    pub entries: Vec<Entry>,
}

/// The options a `kiln.kconfig` declares.
#[derive(Clone, Debug)]
pub struct Kconfig {
    pub root: Menu,
    pub syms: Vec<Symbol>,
}

/// A parse error: where, and what.
#[derive(Debug)]
pub struct Error {
    pub line: usize,
    pub msg: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.line == 0 { write!(f, "{}", self.msg) } else { write!(f, "line {}: {}", self.line, self.msg) }
    }
}

fn err<T>(line: usize, msg: impl Into<String>) -> Result<T, Error> {
    Err(Error { line, msg: msg.into() })
}

/// Words of a line: bare words, quoted strings (with `\"` and `\\`), and
/// the operators `! && || ( ) = !=`.
fn words(line: &str, n: usize) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    let c: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            ' ' | '\t' => i += 1,
            '#' => break,
            '"' => {
                let mut s = String::new();
                i += 1;
                loop {
                    match c.get(i) {
                        None => return err(n, "unterminated string"),
                        Some('"') => break,
                        Some('\\') if i + 1 < c.len() => {
                            s.push(c[i + 1]);
                            i += 2;
                            continue;
                        }
                        Some(&ch) => s.push(ch),
                    }
                    i += 1;
                }
                i += 1;
                // Quoted, so a word that looks like an operator stays a word.
                out.push(format!("\"{s}"));
            }
            '&' | '|' if c.get(i + 1) == Some(&c[i]) => {
                out.push(c[i..i + 2].iter().collect());
                i += 2;
            }
            '!' if c.get(i + 1) == Some(&'=') => {
                out.push("!=".into());
                i += 2;
            }
            '!' | '(' | ')' | '=' => {
                out.push(c[i].to_string());
                i += 1;
            }
            _ => {
                let start = i;
                while i < c.len() && !" \t#\"!()=&|".contains(c[i]) {
                    i += 1;
                }
                out.push(c[start..i].iter().collect());
            }
        }
    }
    Ok(out)
}

/// A word's text: a quoted string without its mark.
fn text(w: &str) -> &str {
    w.strip_prefix('"').unwrap_or(w)
}

fn is_name(w: &str) -> bool {
    !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !w.starts_with(|c: char| c.is_ascii_digit())
}

/// Parse a `depends on` expression.
pub fn parse_expr(ws: &[String], n: usize) -> Result<Expr, Error> {
    let mut at = 0;
    let e = or(ws, &mut at, n)?;
    if at != ws.len() {
        return err(n, format!("unexpected '{}' in expression", text(&ws[at])));
    }
    Ok(e)
}

fn or(ws: &[String], at: &mut usize, n: usize) -> Result<Expr, Error> {
    let mut e = and(ws, at, n)?;
    while ws.get(*at).map(String::as_str) == Some("||") {
        *at += 1;
        e = Expr::Or(Box::new(e), Box::new(and(ws, at, n)?));
    }
    Ok(e)
}

fn and(ws: &[String], at: &mut usize, n: usize) -> Result<Expr, Error> {
    let mut e = unary(ws, at, n)?;
    while ws.get(*at).map(String::as_str) == Some("&&") {
        *at += 1;
        e = Expr::And(Box::new(e), Box::new(unary(ws, at, n)?));
    }
    Ok(e)
}

fn unary(ws: &[String], at: &mut usize, n: usize) -> Result<Expr, Error> {
    let Some(w) = ws.get(*at) else { return err(n, "expression ends too soon") };
    *at += 1;
    match w.as_str() {
        "!" => Ok(Expr::Not(Box::new(unary(ws, at, n)?))),
        "(" => {
            let e = or(ws, at, n)?;
            if ws.get(*at).map(String::as_str) != Some(")") {
                return err(n, "missing ')'");
            }
            *at += 1;
            Ok(e)
        }
        name if is_name(name) => match ws.get(*at).map(String::as_str) {
            Some(op @ ("=" | "!=")) => {
                let op = op.to_string();
                let Some(v) = ws.get(*at + 1) else { return err(n, format!("nothing after '{op}'")) };
                *at += 2;
                let (s, v) = (name.to_string(), text(v).to_string());
                Ok(if op == "=" { Expr::Eq(s, v) } else { Expr::Ne(s, v) })
            }
            _ => Ok(Expr::Sym(name.to_string())),
        },
        other => err(n, format!("unexpected '{}' in expression", text(other))),
    }
}

/// The prompt of a config whose type line hasn't come yet.
const NO_TYPE: &str = "\0";

fn indent(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').map(|c| if c == '\t' { 8 } else { 1 }).sum()
}

impl Kconfig {
    pub fn load(path: &Path) -> Result<Kconfig, Error> {
        let src = std::fs::read_to_string(path).map_err(|e| Error { line: 0, msg: format!("{}: {e}", path.display()) })?;
        Kconfig::parse(&src)
    }

    pub fn parse(src: &str) -> Result<Kconfig, Error> {
        let lines: Vec<&str> = src.lines().collect();
        let mut syms: Vec<Symbol> = Vec::new();
        // The menus being filled, innermost last, and the choice being
        // filled, if any.
        let mut stack = vec![Menu { title: "kiln configuration".into(), depends: vec![], entries: vec![] }];
        let mut choice: Option<usize> = None;
        // What `bool`, `default`, `help`... apply to: a symbol, or a menu.
        enum Target {
            None,
            Sym(usize),
            Menu,
        }
        let mut target = Target::None;
        let mut i = 0;
        while i < lines.len() {
            let n = i + 1;
            let line = lines[i];
            i += 1;
            let ws = words(line, n)?;
            let Some(key) = ws.first() else { continue };
            let arg = |k: usize| ws.get(k).map(|w| text(w).to_string());
            let sym = |t: &Target| match t {
                Target::Sym(s) => Ok(*s),
                _ => err(n, format!("'{key}' outside a config or choice")),
            };
            match key.as_str() {
                "mainmenu" => stack[0].title = arg(1).ok_or(Error { line: n, msg: "mainmenu needs a title".into() })?,
                "menu" => {
                    let title = arg(1).ok_or(Error { line: n, msg: "menu needs a title".into() })?;
                    if choice.is_some() {
                        return err(n, "a menu inside a choice");
                    }
                    stack.push(Menu { title, depends: vec![], entries: vec![] });
                    target = Target::Menu;
                }
                "endmenu" => {
                    if stack.len() == 1 {
                        return err(n, "endmenu without menu");
                    }
                    let m = stack.pop().unwrap();
                    stack.last_mut().unwrap().entries.push(Entry::Menu(m));
                    target = Target::None;
                }
                "comment" => {
                    let t = arg(1).ok_or(Error { line: n, msg: "comment needs text".into() })?;
                    stack.last_mut().unwrap().entries.push(Entry::Comment(t));
                    target = Target::None;
                }
                "config" | "choice" => {
                    let name = ws.get(1).map(String::as_str).unwrap_or("");
                    if !is_name(name) {
                        return err(n, format!("'{key}' needs a name (letters, digits, _)"));
                    }
                    if syms.iter().any(|s| s.name == name) {
                        return err(n, format!("{name} is declared twice"));
                    }
                    let is_choice = key == "choice";
                    if is_choice && choice.is_some() {
                        return err(n, "a choice inside a choice");
                    }
                    let depends = stack.iter().flat_map(|m| m.depends.clone()).collect();
                    syms.push(Symbol {
                        name: name.into(),
                        kind: if is_choice { Kind::Choice(vec![]) } else { Kind::Str },
                        prompt: String::new(),
                        default: None,
                        help: String::new(),
                        depends,
                        choice: if is_choice { None } else { choice },
                        line: n,
                    });
                    let s = syms.len() - 1;
                    match choice {
                        Some(c) if !is_choice => {
                            if let Kind::Choice(opts) = &mut syms[c].kind {
                                opts.push(s);
                            }
                        }
                        _ => stack.last_mut().unwrap().entries.push(Entry::Sym(s)),
                    }
                    if is_choice {
                        choice = Some(s);
                    }
                    // A config's type comes next: until then, its prompt is
                    // NO_TYPE.
                    target = Target::Sym(s);
                    if !is_choice {
                        syms[s].prompt = NO_TYPE.into();
                    }
                }
                "endchoice" => {
                    let Some(c) = choice.take() else { return err(n, "endchoice without choice") };
                    let Kind::Choice(opts) = &syms[c].kind else { unreachable!() };
                    if opts.is_empty() {
                        return err(n, format!("choice {} has no options", syms[c].name));
                    }
                    target = Target::None;
                }
                "bool" | "int" | "string" => {
                    let s = sym(&target)?;
                    if syms[s].prompt != NO_TYPE {
                        return err(n, format!("{} already has a type", syms[s].name));
                    }
                    syms[s].kind = match key.as_str() {
                        "bool" => Kind::Bool,
                        "int" => Kind::Int { min: i64::MIN, max: i64::MAX },
                        _ => Kind::Str,
                    };
                    if syms[s].choice.is_some() && syms[s].kind != Kind::Bool {
                        return err(n, "a choice's options are bools");
                    }
                    syms[s].prompt = arg(1).unwrap_or_default();
                }
                "prompt" => {
                    let s = sym(&target)?;
                    syms[s].prompt = arg(1).ok_or(Error { line: n, msg: "prompt needs text".into() })?;
                }
                "default" => {
                    let s = sym(&target)?;
                    syms[s].default = Some(arg(1).ok_or(Error { line: n, msg: "default needs a value".into() })?);
                }
                "range" => {
                    let s = sym(&target)?;
                    let num = |k| arg(k).and_then(|v| v.parse::<i64>().ok());
                    let (Some(min), Some(max)) = (num(1), num(2)) else { return err(n, "range needs two numbers") };
                    match &mut syms[s].kind {
                        Kind::Int { min: a, max: b } if min <= max => (*a, *b) = (min, max),
                        Kind::Int { .. } => return err(n, "range's low end is above its high end"),
                        _ => return err(n, "range is for int options"),
                    }
                }
                "depends" => {
                    if ws.get(1).map(String::as_str) != Some("on") {
                        return err(n, "expected 'depends on'");
                    }
                    let e = parse_expr(&ws[2..], n)?;
                    match target {
                        Target::Sym(s) => syms[s].depends.push(e),
                        Target::Menu => stack.last_mut().unwrap().depends.push(e),
                        Target::None => return err(n, "'depends on' outside a menu, config or choice"),
                    }
                }
                "help" => {
                    let s = sym(&target)?;
                    let mut first: Option<usize> = None;
                    let mut text = Vec::new();
                    while i < lines.len() {
                        let l = lines[i];
                        if l.trim().is_empty() {
                            text.push(String::new());
                            i += 1;
                            continue;
                        }
                        let d = indent(l);
                        let at = *first.get_or_insert(d);
                        if d < at || d <= indent(line) {
                            break;
                        }
                        // Indentation past the first line's is kept.
                        text.push(" ".repeat(d - at) + l.trim_start());
                        i += 1;
                    }
                    while text.last().is_some_and(|t| t.is_empty()) {
                        text.pop();
                    }
                    syms[s].help = text.join("\n");
                }
                other => return err(n, format!("unknown keyword '{other}'")),
            }
        }
        if choice.is_some() {
            return err(lines.len(), "choice without endchoice");
        }
        if stack.len() != 1 {
            return err(lines.len(), format!("menu \"{}\" without endmenu", stack.last().unwrap().title));
        }
        let kc = Kconfig { root: stack.pop().unwrap(), syms };
        kc.check()?;
        Ok(kc)
    }

    /// Everything a symbol refers to exists, and every default is a value
    /// of its type.
    fn check(&self) -> Result<(), Error> {
        for s in &self.syms {
            if s.prompt == NO_TYPE {
                return err(s.line, format!("{} has no type (bool, int or string)", s.name));
            }
            for e in &s.depends {
                self.check_expr(e, s.line)?;
            }
            if let Some(d) = &s.default {
                match &s.kind {
                    Kind::Choice(opts) if !opts.iter().any(|&o| self.syms[o].name == *d) => {
                        return err(s.line, format!("{}'s default {d} isn't one of its options", s.name));
                    }
                    Kind::Bool if d != "y" && d != "n" => return err(s.line, format!("{}: a bool's default is y or n", s.name)),
                    Kind::Int { min, max } => match d.parse::<i64>() {
                        Ok(v) if (*min..=*max).contains(&v) => {}
                        _ => return err(s.line, format!("{}'s default {d} isn't a number in {min}..={max}", s.name)),
                    },
                    _ => {}
                }
            }
            if s.choice.is_some() && s.default.is_some() {
                return err(s.line, format!("{}: a choice's option has no default (the choice has)", s.name));
            }
        }
        let mut stack = vec![&self.root];
        while let Some(m) = stack.pop() {
            for e in &m.depends {
                self.check_expr(e, 0)?;
            }
            stack.extend(m.entries.iter().filter_map(|e| if let Entry::Menu(m) = e { Some(m) } else { None }));
        }
        Ok(())
    }

    fn check_expr(&self, e: &Expr, line: usize) -> Result<(), Error> {
        match e {
            Expr::Sym(s) | Expr::Eq(s, _) | Expr::Ne(s, _) if self.find(s).is_none() => {
                err(line, format!("depends on {s}, which isn't declared"))
            }
            Expr::Not(a) => self.check_expr(a, line),
            Expr::And(a, b) | Expr::Or(a, b) => {
                self.check_expr(a, line)?;
                self.check_expr(b, line)
            }
            _ => Ok(()),
        }
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.syms.iter().position(|s| s.name == name)
    }

    /// Symbol `s`'s default value.
    pub fn default(&self, s: usize) -> Value {
        let sym = &self.syms[s];
        let d = sym.default.as_deref();
        match &sym.kind {
            Kind::Bool => Value::Bool(d == Some("y")),
            Kind::Int { min, .. } => Value::Int(d.and_then(|d| d.parse().ok()).unwrap_or((*min).max(0))),
            Kind::Str => Value::Str(d.unwrap_or("").into()),
            Kind::Choice(opts) => Value::Str(d.map(String::from).unwrap_or_else(|| self.syms[opts[0]].name.clone())),
        }
    }

    /// The values every symbol takes if nothing is set.
    pub fn defaults(&self) -> Config {
        let mut c = Config { values: (0..self.syms.len()).map(|s| self.default(s)).collect() };
        self.settle(&mut c);
        c
    }

    /// Make the values consistent: each choice's options set to match it.
    pub fn settle(&self, c: &mut Config) {
        for (i, s) in self.syms.iter().enumerate() {
            if let Kind::Choice(opts) = &s.kind {
                let chosen = c.values[i].text();
                let chosen = if opts.iter().any(|&o| self.syms[o].name == chosen) { chosen } else { self.default(i).text() };
                c.values[i] = Value::Str(chosen.clone());
                for &o in opts {
                    c.values[o] = Value::Bool(self.syms[o].name == chosen);
                }
            }
        }
    }

    pub fn eval(&self, c: &Config, e: &Expr) -> bool {
        self.eval_depth(c, e, 0)
    }

    /// Whether symbol `s` is shown and may be set: its dependencies hold
    /// (and its choice's).
    pub fn visible(&self, c: &Config, s: usize) -> bool {
        self.visible_depth(c, s, 0)
    }

    fn visible_depth(&self, c: &Config, s: usize, depth: usize) -> bool {
        if depth > 32 {
            return false; // a dependency loop: hidden
        }
        let sym = &self.syms[s];
        sym.choice.is_none_or(|ch| self.visible_depth(c, ch, depth + 1))
            && sym.depends.iter().all(|e| self.eval_depth(c, e, depth + 1))
    }

    fn eval_depth(&self, c: &Config, e: &Expr, depth: usize) -> bool {
        let val = |name: &str| self.find(name).map(|s| self.effective_depth(c, s, depth + 1));
        match e {
            Expr::Sym(s) => val(s).is_some_and(|v| v.truthy()),
            Expr::Eq(s, v) => val(s).is_some_and(|x| x.text() == *v),
            Expr::Ne(s, v) => val(s).is_none_or(|x| x.text() != *v),
            Expr::Not(a) => !self.eval_depth(c, a, depth + 1),
            Expr::And(a, b) => self.eval_depth(c, a, depth + 1) && self.eval_depth(c, b, depth + 1),
            Expr::Or(a, b) => self.eval_depth(c, a, depth + 1) || self.eval_depth(c, b, depth + 1),
        }
    }

    /// The value the build sees: the set value if the symbol is visible,
    /// else its default (`n` for a bool, a choice's option included).
    pub fn effective(&self, c: &Config, s: usize) -> Value {
        self.effective_depth(c, s, 0)
    }

    fn effective_depth(&self, c: &Config, s: usize, depth: usize) -> Value {
        if self.visible_depth(c, s, depth) {
            c.values[s].clone()
        } else if self.syms[s].kind == Kind::Bool {
            Value::Bool(false)
        } else {
            self.default(s)
        }
    }

    pub fn menu_visible(&self, c: &Config, m: &Menu) -> bool {
        m.depends.iter().all(|e| self.eval(c, e))
    }

    /// Set symbol `s` from text (as `.config` or a user writes it).
    /// Setting a choice's option sets the choice.
    pub fn set(&self, c: &mut Config, s: usize, v: &str) -> Result<(), String> {
        let sym = &self.syms[s];
        let value = match &sym.kind {
            Kind::Bool => match v {
                "y" | "Y" | "1" | "true" => Value::Bool(true),
                "n" | "N" | "0" | "false" | "" => Value::Bool(false),
                _ => return Err(format!("{} is a bool: y or n, not '{v}'", sym.name)),
            },
            Kind::Int { min, max } => match v.trim().parse::<i64>() {
                Ok(i) if (*min..=*max).contains(&i) => Value::Int(i),
                Ok(_) => return Err(format!("{} must be in {min}..={max}", sym.name)),
                Err(_) => return Err(format!("{} is a number, not '{v}'", sym.name)),
            },
            Kind::Str => {
                if v.contains('\n') || v.contains('#') {
                    return Err(format!("{} can't hold a newline or '#'", sym.name));
                }
                Value::Str(v.into())
            }
            Kind::Choice(opts) => {
                if !opts.iter().any(|&o| self.syms[o].name == v) {
                    return Err(format!("{} is one of {}", sym.name, opts.iter().map(|&o| self.syms[o].name.as_str()).collect::<Vec<_>>().join(", ")));
                }
                Value::Str(v.into())
            }
        };
        if let (Some(ch), Value::Bool(b)) = (sym.choice, &value) {
            if *b {
                c.values[ch] = Value::Str(sym.name.clone());
            } else if c.values[ch].text() == sym.name {
                return Err(format!("{}: a choice always has one option set; set another", sym.name));
            }
        } else {
            c.values[s] = value;
        }
        self.settle(c);
        Ok(())
    }

    /// Read `.config` over the defaults: names it doesn't declare, and
    /// values that don't fit, are reported and skipped; what it lacks keeps
    /// the default (so new options appear with theirs).
    pub fn read_config(&self, text: &str) -> (Config, Vec<String>) {
        let mut c = self.defaults();
        let mut warnings = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            let (name, v) = if let Some(rest) = line.strip_prefix("# ").and_then(|l| l.strip_suffix(" is not set")) {
                (rest, "n")
            } else if line.is_empty() || line.starts_with('#') {
                continue;
            } else if let Some((k, v)) = line.split_once('=') {
                (k.trim(), v.trim())
            } else {
                warnings.push(format!("line {}: not NAME=value", n + 1));
                continue;
            };
            let Some(name) = name.strip_prefix(PREFIX) else {
                warnings.push(format!("line {}: {name} doesn't start with {PREFIX}", n + 1));
                continue;
            };
            let Some(s) = self.find(name) else {
                warnings.push(format!("line {}: {name} isn't an option any more", n + 1));
                continue;
            };
            if self.syms[s].choice.is_some() {
                continue; // the choice's own line says which
            }
            if let Err(e) = self.set(&mut c, s, v) {
                warnings.push(format!("line {}: {e}", n + 1));
            }
        }
        (c, warnings)
    }

    /// `.config`'s text: every symbol's effective value, by menu.
    pub fn write_config(&self, c: &Config) -> String {
        let mut out = String::from("# kiln build configuration: written by `make config` / `make xconfig`.\n# Edit with them, or by hand (`make` checks it).\n");
        fn walk(kc: &Kconfig, c: &Config, m: &Menu, out: &mut String, path: &str) {
            for e in &m.entries {
                match e {
                    Entry::Menu(sub) => {
                        let p = if path.is_empty() { sub.title.clone() } else { format!("{path} > {}", sub.title) };
                        let _ = write!(out, "\n# {p}\n");
                        walk(kc, c, sub, out, &p);
                    }
                    Entry::Comment(_) => {}
                    Entry::Sym(s) => {
                        line(kc, c, *s, out);
                        if let Kind::Choice(opts) = &kc.syms[*s].kind {
                            for &o in opts {
                                line(kc, c, o, out);
                            }
                        }
                    }
                }
            }
        }
        fn line(kc: &Kconfig, c: &Config, s: usize, out: &mut String) {
            let name = &kc.syms[s].name;
            match kc.effective(c, s) {
                Value::Bool(false) => {
                    let _ = writeln!(out, "# {PREFIX}{name} is not set");
                }
                v => {
                    let _ = writeln!(out, "{PREFIX}{name}={}", v.text());
                }
            }
        }
        walk(self, c, &self.root, &mut out, "");
        out
    }

    /// The values as Rust constants (for `abi::config`): bools as `bool`,
    /// ints as `i64` and `u64` (`NAME` and, when it can't be negative,
    /// `NAME` is a `u64`), strings and choices as `&str`.
    pub fn rust(&self, c: &Config) -> String {
        let mut out = String::from("// Generated from kiln.kconfig and .config by abi's build script: don't edit.\n");
        for (s, sym) in self.syms.iter().enumerate() {
            let v = self.effective(c, s);
            let first = sym.prompt.lines().next().unwrap_or("");
            let _ = writeln!(out, "/// {first}");
            let _ = match (&sym.kind, v) {
                (Kind::Int { min, .. }, Value::Int(i)) if *min >= 0 => writeln!(out, "pub const {}: u64 = {i};", sym.name),
                (_, Value::Int(i)) => writeln!(out, "pub const {}: i64 = {i};", sym.name),
                (_, Value::Bool(b)) => writeln!(out, "pub const {}: bool = {b};", sym.name),
                (_, Value::Str(t)) => writeln!(out, "pub const {}: &str = {:?};", sym.name, t),
            };
        }
        out
    }
}

/// A value for every symbol, by index.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub values: Vec<Value>,
}

/// Find the tree's root from the current directory: the first directory up
/// that holds `kiln.kconfig`.
pub fn find_root() -> Option<std::path::PathBuf> {
    let mut d = std::env::current_dir().ok()?;
    loop {
        if d.join("kiln.kconfig").is_file() {
            return Some(d);
        }
        if !d.pop() {
            return None;
        }
    }
}

/// `kiln.kconfig` and `.config` under `root`: the options, the values, and
/// what reading `.config` had to skip.
pub fn load(root: &Path) -> Result<(Kconfig, Config, Vec<String>), String> {
    let kc = Kconfig::load(&root.join("kiln.kconfig")).map_err(|e| format!("kiln.kconfig: {e}"))?;
    let (c, w) = match std::fs::read_to_string(root.join(".config")) {
        Ok(t) => kc.read_config(&t),
        Err(_) => (kc.defaults(), vec![]),
    };
    Ok((kc, c, w))
}

/// Write `.config` under `root` (through a temporary file, so a crash
/// leaves the old one).
pub fn save(root: &Path, kc: &Kconfig, c: &Config) -> std::io::Result<()> {
    let tmp = root.join(".config.tmp");
    std::fs::write(&tmp, kc.write_config(c))?;
    std::fs::rename(&tmp, root.join(".config"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"
mainmenu "test"
menu "A"
config KVM
    bool "Use KVM"
    default n
    help
      First line.
        Indented.

      After a blank.
config MEM
    string "Memory"
    default "256M"
config SIZE
    int "Size"
    range 2 8
    default 4
    depends on !KVM || MEM = "1G"
choice CPU
    prompt "CPU"
    default CPU_B
config CPU_A
    bool "a"
config CPU_B
    bool "b"
endchoice
config MODEL
    string "Model"
    depends on CPU_A
    default "max"
endmenu
menu "Hidden"
    depends on KVM
config DEEP
    bool "Deep"
    default y
endmenu
"#;

    #[test]
    fn parses_and_defaults() {
        let kc = Kconfig::parse(SRC).unwrap();
        assert_eq!(kc.root.title, "test");
        let c = kc.defaults();
        let v = |n: &str| kc.effective(&c, kc.find(n).unwrap()).text();
        assert_eq!((v("KVM"), v("MEM"), v("SIZE"), v("CPU"), v("CPU_A"), v("CPU_B")), ("n".into(), "256M".into(), "4".into(), "CPU_B".into(), "n".into(), "y".into()));
        assert_eq!(kc.syms[kc.find("KVM").unwrap()].help, "First line.\n  Indented.\n\nAfter a blank.");
        // DEEP's menu depends on KVM: hidden, so n.
        assert_eq!(v("DEEP"), "n");
        assert!(!kc.visible(&c, kc.find("MODEL").unwrap()));
    }

    #[test]
    fn dependencies_and_choices() {
        let kc = Kconfig::parse(SRC).unwrap();
        let mut c = kc.defaults();
        let s = |n: &str| kc.find(n).unwrap();
        kc.set(&mut c, s("KVM"), "y").unwrap();
        assert!(!kc.visible(&c, s("SIZE")));
        assert!(kc.visible(&c, s("DEEP")));
        kc.set(&mut c, s("MEM"), "1G").unwrap();
        assert!(kc.visible(&c, s("SIZE")));
        assert!(kc.set(&mut c, s("SIZE"), "9").is_err());
        kc.set(&mut c, s("CPU_A"), "y").unwrap();
        assert_eq!(c.values[s("CPU")].text(), "CPU_A");
        assert_eq!(c.values[s("CPU_B")], Value::Bool(false));
        assert!(kc.visible(&c, s("MODEL")));
        assert!(kc.set(&mut c, s("CPU_A"), "n").is_err(), "a choice keeps one option");
    }

    #[test]
    fn config_round_trips() {
        let kc = Kconfig::parse(SRC).unwrap();
        let mut c = kc.defaults();
        // SIZE is set, then hidden (KVM without MEM = "1G"): the build, and
        // .config, see its default.
        kc.set(&mut c, kc.find("SIZE").unwrap(), "6").unwrap();
        kc.set(&mut c, kc.find("KVM").unwrap(), "y").unwrap();
        kc.set(&mut c, kc.find("DEEP").unwrap(), "n").unwrap();
        kc.set(&mut c, kc.find("CPU").unwrap(), "CPU_A").unwrap();
        kc.set(&mut c, kc.find("MODEL").unwrap(), "Skylake-Client").unwrap();
        let text = kc.write_config(&c);
        assert!(text.contains("KILN_KVM=y\n") && text.contains("# KILN_CPU_B is not set\n") && text.contains("KILN_MODEL=Skylake-Client\n"), "{text}");
        assert!(text.contains("KILN_SIZE=4\n") && text.contains("# KILN_DEEP is not set\n"), "{text}");
        let (back, w) = kc.read_config(&text);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(kc.write_config(&back), text);
        let (_, w) = kc.read_config("KILN_GONE=y\nKILN_SIZE=x\nnonsense\n");
        assert_eq!(w.len(), 3, "{w:?}");
        let rs = kc.rust(&c);
        assert!(rs.contains("pub const KVM: bool = true;") && rs.contains("pub const SIZE: u64 = 4;") && rs.contains("pub const CPU: &str = \"CPU_A\";"), "{rs}");
    }

    #[test]
    fn errors_name_the_line() {
        for (src, line, what) in [
            ("config A\n    bool \"a\"\n    default x\n", 1, "y or n"),
            ("config A\n    int \"a\"\n    range 5 1\n", 3, "low end"),
            ("config A\n    bool \"a\"\n    depends on B\n", 1, "isn't declared"),
            ("menu \"m\"\nconfig A\n    bool \"a\"\n", 3, "without endmenu"),
            ("config A\n    bool \"a\"\nconfig A\n    bool \"b\"\n", 3, "twice"),
            ("config A\n    bool \"a\"\n    depends on (A\n", 3, "')'"),
            ("frob\n", 1, "unknown keyword"),
            ("config A\n    default y\n", 1, "no type"),
        ] {
            let e = Kconfig::parse(src).unwrap_err();
            assert!(e.line == line && e.msg.contains(what), "{src:?}: {e}");
        }
    }
}
