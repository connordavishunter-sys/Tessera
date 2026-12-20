//! The file the editor has: where a path is, and reading and writing it.
//!
//! A path without a leading `/` is in the documents folder (`documents`, the
//! permission), which is writable; `/etc/init` is below the root, which is
//! read-only, and `/disk/x` below the disk if the app was given it. With no
//! documents folder, everything is read-only.

use edit_model::MAX_BYTES;
use ulib::alloc::format;
use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;
use ulib::proto::{self, fs};
use toolkit::fsource::FsSource;
use ulib::*;

pub struct Files {
    pub root: u64,
    /// The documents folder, or 0.
    pub docs: u64,
    /// All of /disk, or 0.
    pub disk: u64,
}

/// What an error from the file system says, for a status line.
fn describe(e: proto::Error) -> String {
    String::from(match e.code {
        E_NOENT => "no such file or folder",
        E_PERM => "not allowed (read-only)",
        E_EXIST => "already exists",
        E_FULL => "the disk is full",
        E_NOTEMPTY => "folder not empty",
        E_INVAL => "not a valid name",
        E_DEAD => "the file system is restarting, try again",
        _ => return String::from(e.name()),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Docs,
    Disk,
    Root,
}

impl Files {
    /// The places the picker shows, in order: the documents, the disk, and
    /// the system (the root, read-only), for those there are handles for.
    fn places(&self) -> Vec<Place> {
        let mut v = Vec::new();
        if self.docs != 0 {
            v.push(Place::Docs);
        }
        if self.disk != 0 {
            v.push(Place::Disk);
        }
        v.push(Place::Root);
        v
    }

    pub fn place_names(&self) -> Vec<String> {
        self.places().iter().map(|p| String::from(match p { Place::Docs => "Documents", Place::Disk => "Disk", Place::Root => "System" })).collect()
    }

    /// The places as file systems to browse.
    pub fn source(&self) -> FsSource {
        FsSource {
            places: self.places().iter().map(|p| match p { Place::Docs => (self.docs, true), Place::Disk => (self.disk, true), Place::Root => (self.root, false) }).collect(),
        }
    }

    /// The place and folder (in it) of the file at `path`, as the editor
    /// spells paths: a bare path is in the documents, "/disk/..." on the
    /// disk, any other "/..." in the system.
    pub fn locate(&self, path: &str) -> (usize, String) {
        let (kind, rest) = match path.strip_prefix('/') {
            Some(r) => match r.strip_prefix("disk/") {
                Some(d) if self.disk != 0 => (Place::Disk, d),
                _ => (Place::Root, r),
            },
            None if self.docs != 0 => (Place::Docs, path),
            None => (Place::Root, path),
        };
        let place = self.places().iter().position(|&p| p == kind).unwrap_or(0);
        (place, String::from(toolkit::browse::split(rest).0))
    }

    /// The editor's spelling of `path` in picker place `place`.
    pub fn path_of(&self, place: usize, path: &str) -> String {
        match self.places().get(place) {
            Some(Place::Docs) => String::from(path),
            Some(Place::Disk) => format!("/disk/{}", path),
            _ => format!("/{}", path),
        }
    }

    /// The folder `path` is below, the rest of it, and whether it can be
    /// written there.
    fn resolve<'a>(&self, path: &'a str) -> Result<(u64, &'a str, bool), String> {
        let (dir, rest, rw) = match path.strip_prefix('/') {
            Some(rest) => match rest.strip_prefix("disk/") {
                Some(r) if self.disk != 0 => (self.disk, r, true),
                _ => (self.root, rest, false),
            },
            None if self.docs != 0 => (self.docs, path, true),
            None => (self.root, path, false),
        };
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() || rest.ends_with('/') {
            return Err(String::from("that is a folder"));
        }
        if rest.split('/').any(|p| p == "." || p == "..") {
            return Err(String::from("'.' and '..' aren't allowed in a path"));
        }
        Ok((dir, rest, rw))
    }

    /// The bytes of the file, and whether it can be written back.
    pub fn read(&self, path: &str) -> Result<(Vec<u8>, bool), String> {
        let (dir, rest, rw) = self.resolve(path)?;
        let (h, st) = fs::open(dir, rest).map_err(describe)?;
        if st.kind != abi::fs::KIND_FILE {
            handle_close(h);
            return Err(String::from("that is a folder"));
        }
        if st.size as usize > MAX_BYTES {
            handle_close(h);
            return Err(format!("too big ({} KiB; at most {} KiB)", st.size / 1024, MAX_BYTES / 1024));
        }
        let mut data = ulib::alloc::vec![0u8; st.size as usize];
        let mut off = 0;
        while off < data.len() {
            let end = (off + MSG_DATA).min(data.len());
            match fs::read(h, off as u64, &mut data[off..end]) {
                Ok(0) => break, // it got shorter
                Ok(n) => off += n,
                Err(e) => {
                    handle_close(h);
                    return Err(describe(e));
                }
            }
        }
        handle_close(h);
        data.truncate(off);
        Ok((data, rw))
    }

    /// Write `data` as the file at `path`, whole: into a file beside it,
    /// then renamed over it, so a crash leaves the old one or the new one.
    pub fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
        let (dir, rest, rw) = self.resolve(path)?;
        if !rw {
            return Err(String::from("read-only here: save under a name in your documents"));
        }
        let tmp = format!("{}.tmp~", rest);
        let flags = fs::CREATE | fs::TRUNC;
        let Ok((h, _)) = fs::open_rw(dir, &tmp, flags) else {
            // No room for a second name, or the folder is missing: write in
            // place (and say why it failed, if it does).
            let (h, _) = fs::open_rw(dir, rest, flags).map_err(describe)?;
            let r = put(h, data);
            handle_close(h);
            return r;
        };
        let r = put(h, data);
        handle_close(h);
        if let Err(e) = r {
            let _ = fs::unlink(dir, &tmp);
            return Err(e);
        }
        fs::rename(dir, &tmp, rest).map_err(|e| {
            let _ = fs::unlink(dir, &tmp);
            describe(e)
        })
    }
}

fn put(h: u64, data: &[u8]) -> Result<(), String> {
    let mut off = 0;
    while off < data.len() {
        let end = (off + MSG_DATA).min(data.len());
        fs::write(h, off as u64, &data[off..end]).map_err(describe)?;
        off = end;
    }
    Ok(())
}
