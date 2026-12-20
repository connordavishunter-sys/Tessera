//! The model behind the file explorer and the file picker, with no
//! drawing and no kiln in it: a few *places* (each the root of a file
//! system the program may use, writable or not), a folder in one of them,
//! the sorted entries of that folder, a selection, and what can be done
//! there (go into a folder, up, make a folder, rename, remove). The file
//! system is behind `Source`, so the host tests use one in memory.
//!
//! Paths are relative to their place's root, with `/` between names and
//! none at the ends: "" is the root, "a/b" a folder or file in it.
#![no_std]
extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Longest name kiln's file systems take, in bytes.
pub const NAME_MAX: usize = 180;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    /// Bytes (a file) or entries (a folder).
    pub size: u64,
    /// ns since 1970, 0 if not known.
    pub mtime: u64,
}

/// What the model needs of the file systems. Errors are texts for the
/// person, short ("no such file or folder").
pub trait Source {
    fn list(&mut self, place: usize, path: &str) -> Result<Vec<Entry>, String>;
    fn mkdir(&mut self, place: usize, path: &str) -> Result<(), String>;
    fn rename(&mut self, place: usize, from: &str, to: &str) -> Result<(), String>;
    /// A file, or an empty folder.
    fn remove(&mut self, place: usize, path: &str) -> Result<(), String>;
    /// Write the file `from` (in place `from_place`) as `to` (in `to_place`),
    /// whole; `to` is new.
    fn copy_file(&mut self, from_place: usize, from: &str, to_place: usize, to: &str) -> Result<(), String>;
    fn writable(&self, place: usize) -> bool;
}

/// Why `name` can't be the name of a file or folder, if it can't.
pub fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        Err("a name is needed")
    } else if name == "." || name == ".." {
        Err("'.' and '..' aren't names")
    } else if name.contains('/') {
        Err("a name can't have a '/'")
    } else if name.chars().any(|c| c.is_control()) {
        Err("a name can't have control characters")
    } else if name.len() > NAME_MAX {
        Err("that name is too long")
    } else {
        Ok(())
    }
}

/// `name` in folder `dir`.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { String::from(name) } else { format!("{}/{}", dir, name) }
}

/// The folder `path` is in, and its own name.
pub fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// "812 B", "1.5 KiB", "3.2 MiB".
pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{} B", n);
    }
    let mut v = n as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    let tenths = (v * 10.0) as u64;
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[u])
}

/// "2026-12-20 14:03" (UTC), or "" if the time isn't known.
pub fn format_time(ns: u64) -> String {
    if ns == 0 {
        return String::new();
    }
    let c = calendar::Civil::from_secs((ns / 1_000_000_000) as i64);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute)
}

fn order(a: &Entry, b: &Entry) -> core::cmp::Ordering {
    let key = |e: &Entry| e.name.bytes().map(|c| c.to_ascii_lowercase()).collect::<Vec<u8>>();
    b.dir.cmp(&a.dir).then_with(|| key(a).cmp(&key(b))).then_with(|| a.name.cmp(&b.name))
}

/// What Copy or Cut took: an entry, to be put in a folder by `Browser::paste`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub place: usize,
    pub path: String,
    pub dir: bool,
    /// Cut: it moves, rather than being copied.
    pub cut: bool,
}

/// `name`, or if `entries` has it, "name copy", "name copy 2", ... (before
/// the extension: "a copy.txt").
pub fn unique_name(entries: &[Entry], name: &str) -> String {
    let taken = |n: &str| entries.iter().any(|e| e.name == n);
    if !taken(name) {
        return String::from(name);
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut n = 1;
    loop {
        let cand = if n == 1 { format!("{} copy{}", stem, ext) } else { format!("{} copy {}{}", stem, n, ext) };
        if !taken(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// How deep a folder tree may be copied or removed.
const DEPTH_MAX: usize = 32;

fn copy_tree(src: &mut dyn Source, fp: usize, from: &str, dir: bool, tp: usize, to: &str, depth: usize) -> Result<(), String> {
    if depth > DEPTH_MAX {
        return Err(String::from("folders nested too deeply"));
    }
    if !dir {
        return src.copy_file(fp, from, tp, to);
    }
    src.mkdir(tp, to)?;
    for e in src.list(fp, from)? {
        copy_tree(src, fp, &join(from, &e.name), e.dir, tp, &join(to, &e.name), depth + 1)?;
    }
    Ok(())
}

fn remove_tree(src: &mut dyn Source, place: usize, path: &str, dir: bool, depth: usize) -> Result<(), String> {
    if depth > DEPTH_MAX {
        return Err(String::from("folders nested too deeply"));
    }
    if dir {
        for e in src.list(place, path)? {
            remove_tree(src, place, &join(path, &e.name), e.dir, depth + 1)?;
        }
    }
    src.remove(place, path)
}

pub struct Browser {
    /// What each place is called.
    pub places: Vec<String>,
    pub place: usize,
    pub path: String,
    /// Folders first, then by name; without hidden ones (a dot) unless
    /// `hidden`.
    pub entries: Vec<Entry>,
    pub sel: Option<usize>,
    pub hidden: bool,
    /// What went wrong last (shown until something works).
    pub error: String,
}

impl Browser {
    pub fn new(places: Vec<String>) -> Browser {
        Browser { places, place: 0, path: String::new(), entries: Vec::new(), sel: None, hidden: false, error: String::new() }
    }

    fn load(&mut self, src: &mut dyn Source, place: usize, path: &str) -> Result<(), String> {
        let mut list = src.list(place, path)?;
        if !self.hidden {
            list.retain(|e| !e.name.starts_with('.'));
        }
        list.sort_by(order);
        self.place = place;
        self.path = String::from(path);
        self.entries = list;
        self.sel = None;
        Ok(())
    }

    /// Go to `path` in `place`. False, with `error` set and nowhere
    /// changed, if it can't be listed.
    pub fn go(&mut self, src: &mut dyn Source, place: usize, path: &str) -> bool {
        match self.load(src, place, path) {
            Ok(()) => {
                self.error.clear();
                true
            }
            Err(e) => {
                self.error = e;
                false
            }
        }
    }

    /// List the folder again, keeping the selection if it is still there.
    pub fn refresh(&mut self, src: &mut dyn Source) {
        let keep = self.selected().map(|e| e.name.clone());
        let (place, path) = (self.place, self.path.clone());
        self.go(src, place, &path);
        if let Some(n) = keep {
            self.select_name(&n);
        }
    }

    pub fn selected(&self) -> Option<&Entry> {
        self.sel.and_then(|i| self.entries.get(i))
    }

    pub fn select_name(&mut self, name: &str) -> bool {
        self.sel = self.entries.iter().position(|e| e.name == name);
        self.sel.is_some()
    }

    /// Move the selection by `d` rows (from nothing: to the first or last).
    pub fn move_sel(&mut self, d: i32) {
        if self.entries.is_empty() {
            return self.sel = None;
        }
        let last = self.entries.len() as i32 - 1;
        let at = match self.sel {
            Some(i) => (i as i32 + d).clamp(0, last),
            None if d < 0 => last,
            None => 0,
        };
        self.sel = Some(at as usize);
    }

    pub fn select_edge(&mut self, last: bool) {
        self.sel = if self.entries.is_empty() { None } else { Some(if last { self.entries.len() - 1 } else { 0 }) };
    }

    /// The path of `name` in this folder.
    pub fn full(&self, name: &str) -> String {
        join(&self.path, name)
    }

    /// Open entry `i`: a folder is entered (None); a file's path is
    /// returned.
    pub fn open(&mut self, src: &mut dyn Source, i: usize) -> Option<String> {
        let e = self.entries.get(i)?.clone();
        let path = self.full(&e.name);
        if e.dir {
            self.go(src, self.place, &path);
            None
        } else {
            Some(path)
        }
    }

    /// Up one folder (the one left is selected). False at the root.
    pub fn up(&mut self, src: &mut dyn Source) -> bool {
        if self.path.is_empty() {
            return false;
        }
        let (parent, name) = split(&self.path);
        let (parent, name) = (String::from(parent), String::from(name));
        if self.go(src, self.place, &parent) {
            self.select_name(&name);
        }
        true
    }

    /// The places, then each folder of the path, as (label, place, path):
    /// what a path bar shows, each a place to go to.
    pub fn crumbs(&self) -> Vec<(String, usize, String)> {
        let mut out = Vec::new();
        out.push((self.places[self.place].clone(), self.place, String::new()));
        let mut at = String::new();
        for part in self.path.split('/').filter(|p| !p.is_empty()) {
            at = join(&at, part);
            out.push((String::from(part), self.place, at.clone()));
        }
        out
    }

    /// Make a folder here ("New folder", then "New folder 2", ...), select
    /// it; its name.
    pub fn new_folder(&mut self, src: &mut dyn Source) -> Result<String, String> {
        if !src.writable(self.place) {
            return Err(String::from("this place is read-only"));
        }
        let mut name = String::from("New folder");
        let mut n = 1;
        while self.entries.iter().any(|e| e.name == name) {
            n += 1;
            name = format!("New folder {}", n);
        }
        src.mkdir(self.place, &self.full(&name))?;
        self.refresh(src);
        self.select_name(&name);
        Ok(name)
    }

    /// Rename entry `i`; the selection follows it.
    pub fn rename(&mut self, src: &mut dyn Source, i: usize, new: &str) -> Result<(), String> {
        let old = self.entries.get(i).ok_or_else(|| String::from("nothing is selected"))?.name.clone();
        if new == old {
            return Ok(());
        }
        check_name(new).map_err(String::from)?;
        if !src.writable(self.place) {
            return Err(String::from("this place is read-only"));
        }
        if self.entries.iter().any(|e| e.name == new) {
            return Err(format!("{} already exists", new));
        }
        src.rename(self.place, &self.full(&old), &self.full(new))?;
        self.refresh(src);
        self.select_name(new);
        Ok(())
    }

    /// Take entry `i` for `paste`: copied, or (`cut`) moved.
    pub fn take(&self, i: usize, cut: bool) -> Option<Clip> {
        let e = self.entries.get(i)?;
        Some(Clip { place: self.place, path: self.full(&e.name), dir: e.dir, cut })
    }

    /// Put what `clip` holds in this folder, under a new name if the name
    /// is taken (`unique_name`); a cut one is moved (a rename within a
    /// place, else a copy and then the removal of the original, so a
    /// failure leaves the original). The new entry is selected; its name.
    pub fn paste(&mut self, src: &mut dyn Source, clip: &Clip) -> Result<String, String> {
        if !src.writable(self.place) {
            return Err(String::from("this place is read-only"));
        }
        if clip.cut && !src.writable(clip.place) {
            return Err(String::from("can't move out of a read-only place: copy instead"));
        }
        let same = clip.place == self.place;
        if same && clip.dir && (self.path == clip.path || self.path.starts_with(&format!("{}/", clip.path))) {
            return Err(String::from("can't put a folder inside itself"));
        }
        let (parent, name) = split(&clip.path);
        if same && clip.cut && parent == self.path {
            self.select_name(name);
            return Ok(String::from(name)); // already here
        }
        let new = unique_name(&self.entries, name);
        let to = self.full(&new);
        if clip.cut && same {
            src.rename(self.place, &clip.path, &to)?;
        } else {
            if let Err(e) = copy_tree(src, clip.place, &clip.path, clip.dir, self.place, &to, 0) {
                let _ = remove_tree(src, self.place, &to, clip.dir, 0); // not half a copy
                return Err(e);
            }
            if clip.cut {
                remove_tree(src, clip.place, &clip.path, clip.dir, 0)?;
            }
        }
        self.refresh(src);
        self.select_name(&new);
        Ok(new)
    }

    /// Remove entry `i` (a folder must be empty); the selection stays near.
    pub fn remove(&mut self, src: &mut dyn Source, i: usize) -> Result<(), String> {
        let name = self.entries.get(i).ok_or_else(|| String::from("nothing is selected"))?.name.clone();
        if !src.writable(self.place) {
            return Err(String::from("this place is read-only"));
        }
        src.remove(self.place, &self.full(&name))?;
        self.refresh(src);
        self.sel = if self.entries.is_empty() { None } else { Some(i.min(self.entries.len() - 1)) };
        Ok(())
    }
}

/// One line of text being edited: the characters and a caret between them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineEdit {
    pub text: String,
    /// In characters.
    pub caret: usize,
}

impl LineEdit {
    pub fn new(s: &str) -> LineEdit {
        LineEdit { text: String::from(s), caret: s.chars().count() }
    }

    fn byte(&self, chars: usize) -> usize {
        self.text.char_indices().nth(chars).map_or(self.text.len(), |(i, _)| i)
    }

    pub fn set(&mut self, s: &str) {
        self.text = String::from(s);
        self.caret = s.chars().count();
    }

    pub fn insert(&mut self, c: char) {
        if c.is_control() || self.text.len() + c.len_utf8() > NAME_MAX * 2 {
            return;
        }
        let at = self.byte(self.caret);
        self.text.insert(at, c);
        self.caret += 1;
    }

    pub fn backspace(&mut self) {
        if self.caret > 0 {
            self.caret -= 1;
            let at = self.byte(self.caret);
            self.text.remove(at);
        }
    }

    pub fn delete(&mut self) {
        if self.caret < self.text.chars().count() {
            let at = self.byte(self.caret);
            self.text.remove(at);
        }
    }

    pub fn left(&mut self) {
        self.caret = self.caret.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.caret = (self.caret + 1).min(self.text.chars().count());
    }

    pub fn home(&mut self) {
        self.caret = 0;
    }

    pub fn end(&mut self) {
        self.caret = self.text.chars().count();
    }
}

#[cfg(test)]
mod tests;
