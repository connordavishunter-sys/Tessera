use super::*;
use alloc::collections::BTreeMap;
use alloc::string::ToString;
use alloc::vec;

/// A file system in memory: one place's tree, as full path -> is a folder.
#[derive(Default)]
struct Mem {
    nodes: BTreeMap<String, (bool, u64)>,
    read_only: bool,
}

impl Mem {
    fn with(items: &[(&str, bool)]) -> Mem {
        let mut m = Mem::default();
        for &(p, d) in items {
            m.nodes.insert(p.to_string(), (d, if d { 0 } else { 10 }));
        }
        m
    }
}

impl Source for Mem {
    fn list(&mut self, _: usize, path: &str) -> Result<Vec<Entry>, String> {
        if !path.is_empty() && !self.nodes.get(path).is_some_and(|n| n.0) {
            return Err("no such folder".to_string());
        }
        Ok(self
            .nodes
            .iter()
            .filter(|(p, _)| split(p).0 == path)
            .map(|(p, &(dir, size))| Entry { name: split(p).1.to_string(), dir, size, mtime: 0 })
            .collect())
    }
    fn mkdir(&mut self, _: usize, path: &str) -> Result<(), String> {
        self.nodes.insert(path.to_string(), (true, 0));
        Ok(())
    }
    fn rename(&mut self, _: usize, from: &str, to: &str) -> Result<(), String> {
        let n = self.nodes.remove(from).ok_or("no such file")?;
        self.nodes.insert(to.to_string(), n);
        Ok(())
    }
    fn remove(&mut self, _: usize, path: &str) -> Result<(), String> {
        if self.nodes.keys().any(|p| split(p).0 == path) {
            return Err("folder not empty".to_string());
        }
        self.nodes.remove(path).map(|_| ()).ok_or("no such file".to_string())
    }
    fn writable(&self, _: usize) -> bool {
        !self.read_only
    }
}

fn browser() -> Browser {
    Browser::new(vec!["Documents".to_string()])
}

fn names(b: &Browser) -> Vec<&str> {
    b.entries.iter().map(|e| e.name.as_str()).collect()
}

#[test]
fn names_and_paths() {
    assert!(check_name("notes.txt").is_ok());
    for bad in ["", ".", "..", "a/b", "a\nb"] {
        assert!(check_name(bad).is_err(), "{bad:?}");
    }
    assert!(check_name(&"x".repeat(NAME_MAX + 1)).is_err());
    assert_eq!(join("", "a"), "a");
    assert_eq!(join("a/b", "c"), "a/b/c");
    assert_eq!(split("a/b/c"), ("a/b", "c"));
    assert_eq!(split("c"), ("", "c"));
}

#[test]
fn sizes_and_times() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1536), "1.5 KiB");
    assert_eq!(human_size(3 * 1024 * 1024 + 300 * 1024), "3.2 MiB");
    assert_eq!(format_time(0), "");
    assert_eq!(format_time(86_400 * 1_000_000_000 + 3_660 * 1_000_000_000), "1970-01-02 01:01");
}

#[test]
fn listing_is_folders_first_then_by_name_without_hidden() {
    let mut m = Mem::with(&[("b.txt", false), ("A.txt", false), ("zdir", true), (".hidden", false), ("adir", true), ("c", false)]);
    let mut b = browser();
    assert!(b.go(&mut m, 0, ""));
    assert_eq!(names(&b), ["adir", "zdir", "A.txt", "b.txt", "c"]);
    b.hidden = true;
    b.refresh(&mut m);
    assert!(names(&b).contains(&".hidden"));
}

#[test]
fn going_in_and_up() {
    let mut m = Mem::with(&[("docs", true), ("docs/a.txt", false), ("docs/sub", true), ("top.txt", false)]);
    let mut b = browser();
    b.go(&mut m, 0, "");
    assert_eq!(b.open(&mut m, 0), None); // docs
    assert_eq!(b.path, "docs");
    assert_eq!(names(&b), ["sub", "a.txt"]);
    assert_eq!(b.open(&mut m, 1), Some("docs/a.txt".to_string()));
    assert_eq!(b.crumbs().iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["Documents", "docs"]);
    assert!(b.up(&mut m));
    assert_eq!(b.path, "");
    assert_eq!(b.selected().unwrap().name, "docs"); // the folder left
    assert!(!b.up(&mut m));
    // A folder that isn't there: stay, and say.
    assert!(!b.go(&mut m, 0, "nope"));
    assert_eq!(b.path, "");
    assert!(!b.error.is_empty());
}

#[test]
fn selection_moves_and_stops_at_the_ends() {
    let mut m = Mem::with(&[("a", false), ("b", false), ("c", false)]);
    let mut b = browser();
    b.go(&mut m, 0, "");
    b.move_sel(1);
    assert_eq!(b.sel, Some(0));
    b.move_sel(5);
    assert_eq!(b.sel, Some(2));
    b.move_sel(-9);
    assert_eq!(b.sel, Some(0));
    b.select_edge(true);
    assert_eq!(b.sel, Some(2));
    let mut empty = Mem::default();
    b.go(&mut empty, 0, "");
    b.move_sel(1);
    assert_eq!(b.sel, None);
}

#[test]
fn new_folder_rename_and_remove() {
    let mut m = Mem::with(&[("a.txt", false)]);
    let mut b = browser();
    b.go(&mut m, 0, "");
    assert_eq!(b.new_folder(&mut m).unwrap(), "New folder");
    assert_eq!(b.new_folder(&mut m).unwrap(), "New folder 2");
    assert_eq!(b.selected().unwrap().name, "New folder 2");
    let i = b.entries.iter().position(|e| e.name == "a.txt").unwrap();
    assert!(b.rename(&mut m, i, "New folder").unwrap_err().contains("already exists"));
    assert!(b.rename(&mut m, i, "x/y").is_err());
    b.rename(&mut m, i, "b.txt").unwrap();
    assert_eq!(b.selected().unwrap().name, "b.txt");
    assert!(m.nodes.contains_key("b.txt") && !m.nodes.contains_key("a.txt"));
    let i = b.sel.unwrap();
    b.remove(&mut m, i).unwrap();
    assert!(!m.nodes.contains_key("b.txt"));
    assert!(b.sel.is_some()); // the next one along
    // A folder with something in it stays.
    m.nodes.insert("New folder/x".to_string(), (false, 1));
    let i = b.entries.iter().position(|e| e.name == "New folder").unwrap();
    assert!(b.remove(&mut m, i).unwrap_err().contains("not empty"));
}

#[test]
fn read_only_places_refuse_changes() {
    let mut m = Mem::with(&[("a", false)]);
    m.read_only = true;
    let mut b = browser();
    b.go(&mut m, 0, "");
    assert!(b.new_folder(&mut m).is_err());
    assert!(b.rename(&mut m, 0, "z").is_err());
    assert!(b.remove(&mut m, 0).is_err());
    assert_eq!(names(&b), ["a"]);
}

#[test]
fn line_edit() {
    let mut e = LineEdit::new("héllo");
    assert_eq!(e.caret, 5);
    e.left();
    e.left();
    e.insert('X');
    assert_eq!(e.text, "hélXlo");
    e.backspace();
    e.backspace();
    assert_eq!(e.text, "hélo");
    e.home();
    e.delete();
    assert_eq!(e.text, "élo");
    e.end();
    e.insert('\n'); // control: refused
    assert_eq!(e.text, "élo");
    e.home();
    e.backspace(); // at the start: nothing
    assert_eq!(e.text, "élo");
}
