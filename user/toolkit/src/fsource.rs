//! `browse::Source` over kiln's file systems: each place is a directory
//! handle (the root, the documents folder, /disk) and whether it may be
//! written.

use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;
use browse::{Entry, Source};
use ulib::proto::{self, fs};
use ulib::*;

pub struct FsSource {
    /// Per place: its directory handle and whether it can be written.
    pub places: Vec<(u64, bool)>,
}

/// What an error from a file system says, to a person.
pub fn describe(e: proto::Error) -> String {
    String::from(match e.code {
        E_NOENT => "no such file or folder",
        E_PERM => "not allowed (read-only)",
        E_EXIST => "that name is taken",
        E_FULL => "the disk is full",
        E_NOTEMPTY => "the folder isn't empty",
        E_INVAL => "not a valid name",
        E_DEAD => "the file system is restarting, try again",
        _ => e.name(),
    })
}

impl Source for FsSource {
    fn list(&mut self, place: usize, path: &str) -> Result<Vec<Entry>, String> {
        let (h, _) = self.places[place];
        let (dir, st) = fs::open(h, path).map_err(describe)?;
        let out = (|| {
            if st.kind != abi::fs::KIND_DIR {
                return Err(String::from("not a folder"));
            }
            let mut out = Vec::new();
            for i in 0..100_000u64 {
                match fs::list(dir, i) {
                    Ok((st, name)) => out.push(Entry { name: String::from(name.as_str()), dir: st.kind == abi::fs::KIND_DIR, size: st.size, mtime: st.mtime }),
                    Err(e) if e.code == E_NOENT => break,
                    Err(e) => return Err(describe(e)),
                }
            }
            Ok(out)
        })();
        handle_close(dir);
        out
    }

    fn mkdir(&mut self, place: usize, path: &str) -> Result<(), String> {
        let (h, _) = fs::open_rw(self.places[place].0, path, fs::CREATE | fs::DIR).map_err(describe)?;
        handle_close(h);
        Ok(())
    }

    fn rename(&mut self, place: usize, from: &str, to: &str) -> Result<(), String> {
        fs::rename(self.places[place].0, from, to).map_err(describe)
    }

    fn remove(&mut self, place: usize, path: &str) -> Result<(), String> {
        fs::unlink(self.places[place].0, path).map_err(describe)
    }

    fn copy_file(&mut self, from_place: usize, from: &str, to_place: usize, to: &str) -> Result<(), String> {
        let (src, st) = fs::open(self.places[from_place].0, from).map_err(describe)?;
        let out = (|| {
            let (dst, _) = fs::open_rw(self.places[to_place].0, to, fs::CREATE | fs::TRUNC).map_err(describe)?;
            let r = (|| {
                let mut buf = [0u8; MSG_DATA];
                let mut off = 0u64;
                while off < st.size {
                    let n = fs::read(src, off, &mut buf).map_err(describe)?;
                    if n == 0 {
                        break;
                    }
                    fs::write(dst, off, &buf[..n]).map_err(describe)?;
                    off += n as u64;
                }
                Ok(())
            })();
            handle_close(dst);
            r
        })();
        handle_close(src);
        out
    }

    fn writable(&self, place: usize) -> bool {
        self.places[place].1
    }
}
