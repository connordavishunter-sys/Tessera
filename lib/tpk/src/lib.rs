//! tpkg's packages: the `.tpk` file (`server/FORMAT.md` is the spec, this
//! is its executable form), the repository's index, the records of
//! installed packages, versions, and working out what an install needs.
//!
//! `no_std` with `alloc`: tpkg (in kiln) and tpkg-server (on the host)
//! share it. [`read`] never panics, whatever the input: every offset is
//! checked, and all arithmetic is checked for overflow.
#![no_std]

extern crate alloc;

use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

pub use kx::sha256;

pub const MAGIC: [u8; 8] = *b"\x7fTPK\r\n\x1a\n";
pub const MAJOR: u16 = 1;
pub const MINOR: u16 = 0;
pub const HEADER_SIZE: usize = 80;
pub const ENTRY_SIZE: usize = 48;
pub const MAX_FILE: usize = 64 << 20;
pub const MAX_META: usize = 16 << 10;
pub const MAX_FILES: usize = 256;
pub const MAX_PATH: usize = 200;
pub const MAX_COMPONENT: usize = 64;
pub const MAX_NAME: usize = 32;
pub const MAX_DESCRIPTION: usize = 80;

/// File kinds.
pub const KIND_PROGRAM: u8 = 1;
pub const KIND_DATA: u8 = 2;

/// Header offsets.
pub mod hdr {
    pub const MAGIC: usize = 0;
    pub const MAJOR: usize = 8;
    pub const MINOR: usize = 10;
    pub const HEADER_SIZE: usize = 12;
    pub const FILE_SIZE: usize = 16;
    pub const META_OFF: usize = 20;
    pub const META_LEN: usize = 24;
    pub const FILES_OFF: usize = 28;
    pub const FILE_COUNT: usize = 32;
    pub const NAMES_OFF: usize = 36;
    pub const NAMES_LEN: usize = 40;
    pub const DATA_OFF: usize = 44;
    pub const HASH: usize = 48;
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// What is wrong, in words for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error(s.into()))
}

// ---------------------------------------------------------------------------
// Versions and dependencies
// ---------------------------------------------------------------------------

/// 1 to 4 numbers; a missing number counts as 0 when compared.
#[derive(Clone, Copy, Debug)]
pub struct Version {
    parts: [u16; 4],
    len: u8,
}

impl Version {
    pub fn parse(s: &str) -> Result<Version, Error> {
        let mut v = Version { parts: [0; 4], len: 0 };
        for p in s.split('.') {
            if v.len == 4 || p.is_empty() || p.len() > 5 || !p.bytes().all(|c| c.is_ascii_digit()) {
                return err(format!("bad version '{}': 1 to 4 numbers joined by dots", s));
            }
            v.parts[v.len as usize] = p.parse::<u16>().map_err(|_| Error(format!("bad version '{}': a number past 65535", s)))?;
            v.len += 1;
        }
        Ok(v)
    }
}

impl PartialEq for Version {
    fn eq(&self, o: &Version) -> bool {
        self.parts == o.parts
    }
}
impl Eq for Version {}
impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Version) -> Option<core::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Version {
    fn cmp(&self, o: &Version) -> core::cmp::Ordering {
        self.parts.cmp(&o.parts)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for i in 0..self.len as usize {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{}", self.parts[i])?;
        }
        Ok(())
    }
}

/// A package another needs, at least at `min` if it says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    pub name: String,
    pub min: Option<Version>,
}

impl Dep {
    pub fn parse(s: &str) -> Result<Dep, Error> {
        let s = s.trim();
        let (name, min) = match s.split_once('(') {
            Some((n, rest)) => {
                let inner = rest.strip_suffix(')').ok_or_else(|| Error(format!("bad dependency '{}'", s)))?;
                let v = inner.trim().strip_prefix(">=").ok_or_else(|| Error(format!("bad dependency '{}': only (>= version)", s)))?;
                (n.trim(), Some(Version::parse(v.trim())?))
            }
            None => (s, None),
        };
        check_name(name)?;
        Ok(Dep { name: name.to_string(), min })
    }

    pub fn allows(&self, v: Version) -> bool {
        self.min.is_none_or(|m| v >= m)
    }
}

impl fmt::Display for Dep {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.min {
            Some(v) => write!(f, "{} (>= {})", self.name, v),
            None => f.write_str(&self.name),
        }
    }
}

pub fn check_name(n: &str) -> Result<(), Error> {
    let b = n.as_bytes();
    if b.is_empty() || b.len() > MAX_NAME || !b[0].is_ascii_lowercase() || !b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-') {
        return err(format!("bad package name '{}': 1 to 32 of a-z, 0-9 and -, starting with a letter", n));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

/// A package's metadata: what its `.tpk` says about it, and its index
/// block too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub name: String,
    pub version: Version,
    pub description: String,
    pub depends: Vec<Dep>,
    /// Start-menu entries: `title | program | arguments`.
    pub apps: Vec<App>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub title: String,
    pub program: String,
    pub args: String,
}

impl App {
    pub fn parse(s: &str) -> Result<App, Error> {
        let mut p = s.split('|').map(str::trim);
        let (Some(title), Some(program)) = (p.next(), p.next()) else { return err(format!("bad app '{}': title | program | arguments", s)) };
        let args = p.next().unwrap_or("");
        if p.next().is_some() || title.is_empty() || program.is_empty() || title.len() > 32 {
            return err(format!("bad app '{}': title | program | arguments", s));
        }
        // The title is one word on the start menu's line in /etc/apps.
        if title.contains(char::is_whitespace) || program.contains(char::is_whitespace) {
            return err(format!("bad app '{}': the title and program are single words", s));
        }
        Ok(App { title: title.to_string(), program: program.to_string(), args: args.to_string() })
    }
}

impl fmt::Display for App {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.args.is_empty() { write!(f, "{} | {}", self.title, self.program) } else { write!(f, "{} | {} | {}", self.title, self.program, self.args) }
    }
}

/// `key: value` lines.
pub fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|l| {
        let (k, v) = l.split_once(':')?;
        Some((k.trim(), v.trim()))
    })
}

impl Meta {
    /// From `key: value` lines (others than these are skipped).
    pub fn parse(text: &str) -> Result<Meta, Error> {
        let (mut name, mut version, mut description) = (None, None, None);
        let (mut depends, mut apps) = (Vec::new(), Vec::new());
        for (k, v) in fields(text) {
            match k {
                "name" => name = Some(v),
                "version" => version = Some(Version::parse(v)?),
                "description" => description = Some(v),
                "depends" => {
                    for d in v.split(',').filter(|d| !d.trim().is_empty()) {
                        depends.push(Dep::parse(d)?);
                    }
                }
                "app" => apps.push(App::parse(v)?),
                _ => {}
            }
        }
        let name = name.ok_or_else(|| Error("no name".into()))?;
        check_name(name)?;
        let version = version.ok_or_else(|| Error("no version".into()))?;
        let description = description.ok_or_else(|| Error("no description".into()))?;
        if description.is_empty() || description.chars().count() > MAX_DESCRIPTION {
            return err("the description is empty or longer than 80 characters");
        }
        if depends.iter().any(|d| d.name == name) {
            return err(format!("{} depends on itself", name));
        }
        Ok(Meta { name: name.to_string(), version, description: description.to_string(), depends, apps })
    }

    /// The metadata as lines, in the order the format gives.
    pub fn text(&self) -> String {
        let mut s = format!("name: {}\nversion: {}\ndescription: {}\n", self.name, self.version, self.description);
        if !self.depends.is_empty() {
            let d: Vec<String> = self.depends.iter().map(|d| d.to_string()).collect();
            s += &format!("depends: {}\n", d.join(", "));
        }
        for a in &self.apps {
            s += &format!("app: {}\n", a);
        }
        s
    }

    /// `name-version.tpk`.
    pub fn file_name(&self) -> String {
        format!("{}-{}.tpk", self.name, self.version)
    }
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Check a path in package `pkg`, for a file of `kind`.
pub fn check_path(path: &str, kind: u8, pkg: &str) -> Result<(), Error> {
    if path.is_empty() || path.len() > MAX_PATH {
        return err(format!("bad path '{}': 1 to 200 bytes", path));
    }
    for c in path.split('/') {
        if c.is_empty() || c.len() > MAX_COMPONENT || c == "." || c == ".." || !c.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            return err(format!("bad path '{}'", path));
        }
    }
    let parts: Vec<&str> = path.split('/').collect();
    match kind {
        KIND_PROGRAM => {
            if parts.len() != 2 || parts[0] != "bin" || !parts[1].ends_with(".kx") || parts[1].len() == 3 {
                return err(format!("'{}': a program goes in bin/<name>.kx", path));
            }
        }
        KIND_DATA => {
            if parts.len() < 3 || parts[0] != "share" || parts[1] != pkg {
                return err(format!("'{}': a data file goes in share/{}/", path, pkg));
            }
        }
        _ => return err(format!("'{}': unknown kind {}", path, kind)),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading a package
// ---------------------------------------------------------------------------

pub struct File<'a> {
    pub path: &'a str,
    pub kind: u8,
    pub data: &'a [u8],
    pub sha256: [u8; 32],
}

pub struct Package<'a> {
    pub meta: Meta,
    pub meta_text: &'a str,
    pub files: Vec<File<'a>>,
    /// SHA-256 of the whole file (what the index lists).
    pub sha256: [u8; 32],
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

/// Check `b` against the format (the spec's checks 1 to 8) and read it.
pub fn read(b: &[u8]) -> Result<Package<'_>, Error> {
    // 1. Header.
    if b.len() < HEADER_SIZE {
        return err("shorter than the 80-byte header");
    }
    if b[..8] != MAGIC {
        return err("not a tpkg package (bad magic)");
    }
    if u16_at(b, hdr::MAJOR) != MAJOR {
        return err(format!("format version {}, not {}", u16_at(b, hdr::MAJOR), MAJOR));
    }
    if u32_at(b, hdr::HEADER_SIZE) != HEADER_SIZE {
        return err("header_size is not 80");
    }
    // 2. Size.
    if b.len() > MAX_FILE {
        return err("larger than 64 MiB");
    }
    if u32_at(b, hdr::FILE_SIZE) != b.len() {
        return err(format!("file_size says {} bytes, the file has {}", u32_at(b, hdr::FILE_SIZE), b.len()));
    }
    // 3. Sections, in order and contiguous.
    let (meta_off, meta_len) = (u32_at(b, hdr::META_OFF), u32_at(b, hdr::META_LEN));
    let (files_off, count) = (u32_at(b, hdr::FILES_OFF), u32_at(b, hdr::FILE_COUNT));
    let (names_off, names_len) = (u32_at(b, hdr::NAMES_OFF), u32_at(b, hdr::NAMES_LEN));
    let data_off = u32_at(b, hdr::DATA_OFF);
    if meta_len > MAX_META {
        return err("the metadata is larger than 16 KiB");
    }
    if count > MAX_FILES {
        return err("more than 256 files");
    }
    let chained = meta_off == HEADER_SIZE
        && files_off == meta_off + meta_len
        && names_off == files_off + count * ENTRY_SIZE
        && Some(data_off) == names_off.checked_add(names_len)
        && data_off <= b.len();
    if !chained {
        return err("the sections are out of place");
    }
    // 4. The hash.
    let sha = sha256(&b[HEADER_SIZE..]);
    if b[hdr::HASH..hdr::HASH + 32] != sha {
        return err("SHA-256 mismatch (damaged or changed)");
    }
    // 5. Metadata.
    let meta_text = core::str::from_utf8(&b[meta_off..files_off]).map_err(|_| Error("the metadata isn't UTF-8".into()))?;
    let meta = Meta::parse(meta_text)?;
    // 6. Entries.
    let names = &b[names_off..data_off];
    let data = &b[data_off..];
    let mut files: Vec<File> = Vec::with_capacity(count);
    let mut next = 0usize;
    for i in 0..count {
        let e = &b[files_off + i * ENTRY_SIZE..files_off + (i + 1) * ENTRY_SIZE];
        let (noff, nlen, kind) = (u32_at(e, 0), u16_at(e, 4) as usize, e[6]);
        let (doff, size) = (u32_at(e, 8), u32_at(e, 12));
        if e[7] != 0 {
            return err("a file entry's reserved byte isn't 0");
        }
        let Some(name) = noff.checked_add(nlen).filter(|&end| end <= names.len()).map(|end| &names[noff..end]) else {
            return err("a path runs past the names");
        };
        let path = core::str::from_utf8(name).map_err(|_| Error("a path isn't UTF-8".into()))?;
        check_path(path, kind, &meta.name)?;
        if let Some(prev) = files.last() {
            if prev.path >= path {
                return err(format!("'{}' and '{}' are out of order, or the same", prev.path, path));
            }
        }
        if doff != next {
            return err(format!("'{}': its data isn't right after the file before it", path));
        }
        let Some(end) = doff.checked_add(size).filter(|&end| end <= data.len()) else {
            return err(format!("'{}': its data runs past the end", path));
        };
        next = end;
        let f = File { path, kind, data: &data[doff..end], sha256: e[16..48].try_into().unwrap() };
        // 7. Each file's hash; programs are KX images.
        if sha256(f.data) != f.sha256 {
            return err(format!("'{}': SHA-256 mismatch", path));
        }
        if kind == KIND_PROGRAM {
            if let Err(e) = kx::validate(f.data) {
                return err(format!("'{}': not a valid program: {}", path, e.message()));
            }
        }
        files.push(f);
    }
    if next != data.len() {
        return err("there are bytes after the last file's data");
    }
    if names_len != files.iter().map(|f| f.path.len()).sum::<usize>() {
        return err("the names section holds more than the paths");
    }
    // 8. Apps name programs in the package.
    for a in &meta.apps {
        let p = format!("bin/{}.kx", a.program);
        if !files.iter().any(|f| f.path == p) {
            return err(format!("app '{}' starts '{}', which isn't in the package", a.title, p));
        }
    }
    Ok(Package { meta, meta_text, files, sha256: sha256(b) })
}

// ---------------------------------------------------------------------------
// Writing a package
// ---------------------------------------------------------------------------

/// A package's file before it is written: path, kind, bytes.
pub struct NewFile {
    pub path: String,
    pub kind: u8,
    pub data: Vec<u8>,
}

/// The `.tpk` for `meta` and `files`, checked as a reader would.
pub fn write(meta: &Meta, mut files: Vec<NewFile>) -> Result<Vec<u8>, Error> {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let text = meta.text();
    let names_len: usize = files.iter().map(|f| f.path.len()).sum();
    let meta_off = HEADER_SIZE;
    let files_off = meta_off + text.len();
    let names_off = files_off + files.len() * ENTRY_SIZE;
    let data_off = names_off + names_len;
    let total = data_off + files.iter().map(|f| f.data.len()).sum::<usize>();
    if total > MAX_FILE || u32::try_from(total).is_err() {
        return err("the package would be larger than 64 MiB");
    }
    let mut b = Vec::with_capacity(total);
    let put32 = |b: &mut Vec<u8>, v: usize| b.extend_from_slice(&(v as u32).to_le_bytes());
    b.extend_from_slice(&MAGIC);
    b.extend_from_slice(&MAJOR.to_le_bytes());
    b.extend_from_slice(&MINOR.to_le_bytes());
    for v in [HEADER_SIZE, total, meta_off, text.len(), files_off, files.len(), names_off, names_len, data_off] {
        put32(&mut b, v);
    }
    b.extend_from_slice(&[0; 32]); // the hash, below
    b.extend_from_slice(text.as_bytes());
    let (mut noff, mut doff) = (0, 0);
    for f in &files {
        put32(&mut b, noff);
        b.extend_from_slice(&(f.path.len() as u16).to_le_bytes());
        b.push(f.kind);
        b.push(0);
        put32(&mut b, doff);
        put32(&mut b, f.data.len());
        b.extend_from_slice(&sha256(&f.data));
        noff += f.path.len();
        doff += f.data.len();
    }
    for f in &files {
        b.extend_from_slice(f.path.as_bytes());
    }
    for f in &files {
        b.extend_from_slice(&f.data);
    }
    let h = sha256(&b[HEADER_SIZE..]);
    b[hdr::HASH..hdr::HASH + 32].copy_from_slice(&h);
    read(&b)?;
    Ok(b)
}

// ---------------------------------------------------------------------------
// Hex
// ---------------------------------------------------------------------------

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

pub fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// The index
// ---------------------------------------------------------------------------

pub const INDEX_FIRST_LINE: &str = "tpkg-index 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub meta: Meta,
    /// Its path on the server, e.g. `packages/hello-1.0.tpk`.
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// What each program asks the user for (`asks:` lines), so a list can
    /// show it before an install.
    pub asks: Vec<Ask>,
}

/// The permissions (by name, the ones the user is asked about) one
/// program of a package asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub program: String,
    pub permissions: Vec<String>,
}

/// What the programs in `files` ask for, in path order: only programs
/// that ask for something the user is asked about.
pub fn asks(files: &[File]) -> Vec<Ask> {
    let mut out = Vec::new();
    for f in files.iter().filter(|f| f.kind == KIND_PROGRAM) {
        let Ok(k) = kx::validate(f.data) else { continue };
        let permissions: Vec<String> = k.requests().map(|r| r.permission()).filter(|p| p.asked).map(|p| p.name.to_string()).collect();
        let program = f.path.rsplit('/').next().unwrap_or(f.path).trim_end_matches(".kx");
        if !permissions.is_empty() {
            out.push(Ask { program: program.to_string(), permissions });
        }
    }
    out
}

pub fn read_index(text: &str) -> Result<Vec<Offer>, Error> {
    let mut lines = text.split('\n');
    if lines.next().map(str::trim) != Some(INDEX_FIRST_LINE) {
        return err("not a tpkg index (no 'tpkg-index 1' line)");
    }
    let rest: String = lines.collect::<Vec<_>>().join("\n");
    let mut offers = Vec::new();
    for block in rest.split("\n\n").map(str::trim).filter(|b| !b.is_empty()) {
        let meta = Meta::parse(block)?;
        let (mut file, mut size, mut sha) = (None, None, None);
        let mut asks = Vec::new();
        for (k, v) in fields(block) {
            match k {
                "asks" => {
                    let (program, list) = v.split_once(':').ok_or_else(|| Error(format!("index: bad asks '{}'", v)))?;
                    let permissions: Vec<String> = list.split(',').map(|n| n.trim().to_string()).collect();
                    if program.trim().is_empty() || permissions.iter().any(|n| kx::permission_id(n).is_none()) {
                        return err(format!("index: bad asks '{}'", v));
                    }
                    asks.push(Ask { program: program.trim().to_string(), permissions });
                }
                "file" => file = Some(v.to_string()),
                "size" => size = v.parse::<u64>().ok(),
                "sha256" => sha = unhex32(v),
                _ => {}
            }
        }
        let (Some(file), Some(size), Some(sha256)) = (file, size, sha) else {
            return err(format!("index: {} has no good file, size or sha256", meta.name));
        };
        if file.contains("..") || file.starts_with('/') {
            return err(format!("index: bad file '{}'", file));
        }
        if offers.iter().any(|o: &Offer| o.meta.name == meta.name && o.meta.version == meta.version) {
            return err(format!("index: {} {} twice", meta.name, meta.version));
        }
        offers.push(Offer { meta, file, size, sha256, asks });
    }
    Ok(offers)
}

pub fn write_index(offers: &[Offer]) -> String {
    let mut s = String::from(INDEX_FIRST_LINE);
    s.push('\n');
    for o in offers {
        s += &format!("\n{}file: {}\nsize: {}\nsha256: {}\n", o.meta.text(), o.file, o.size, hex(&o.sha256));
        for a in &o.asks {
            s += &format!("asks: {}: {}\n", a.program, a.permissions.join(", "));
        }
    }
    s
}

/// The highest version of `name` in `offers` that `dep` allows.
pub fn best<'a>(offers: &'a [Offer], dep: &Dep) -> Option<&'a Offer> {
    offers.iter().filter(|o| o.meta.name == dep.name && dep.allows(o.meta.version)).max_by_key(|o| o.meta.version)
}

// ---------------------------------------------------------------------------
// Install records: /disk/var/tpkg/<name>
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub meta: Meta,
    /// Asked for by name (else installed as a dependency).
    pub explicit: bool,
    pub package_sha256: [u8; 32],
    pub files: Vec<(String, [u8; 32])>,
    /// An upgrade's old files that the new version doesn't have, still to
    /// delete (`removing:` lines, gone once they are).
    pub removing: Vec<String>,
}

impl Record {
    pub fn text(&self) -> String {
        let mut s = self.meta.text();
        s += &format!("installed: {}\npackage-sha256: {}\n", if self.explicit { "explicit" } else { "dependency" }, hex(&self.package_sha256));
        for (p, h) in &self.files {
            s += &format!("file: {} {}\n", p, hex(h));
        }
        for p in &self.removing {
            s += &format!("removing: {}\n", p);
        }
        s
    }

    pub fn parse(text: &str) -> Result<Record, Error> {
        let meta = Meta::parse(text)?;
        let (mut explicit, mut sha, mut files, mut removing) = (None, None, Vec::new(), Vec::new());
        for (k, v) in fields(text) {
            match k {
                "installed" => explicit = Some(v == "explicit"),
                "package-sha256" => sha = unhex32(v),
                "file" => {
                    let (p, h) = v.split_once(' ').ok_or_else(|| Error(format!("bad file line '{}'", v)))?;
                    let h = unhex32(h.trim()).ok_or_else(|| Error(format!("bad file line '{}'", v)))?;
                    let kind = if p.starts_with("bin/") { KIND_PROGRAM } else { KIND_DATA };
                    check_path(p, kind, &meta.name)?;
                    files.push((p.to_owned(), h));
                }
                "removing" => {
                    let kind = if v.starts_with("bin/") { KIND_PROGRAM } else { KIND_DATA };
                    check_path(v, kind, &meta.name)?;
                    removing.push(v.to_owned());
                }
                _ => {}
            }
        }
        let (Some(explicit), Some(package_sha256)) = (explicit, sha) else { return err("a record without 'installed' or 'package-sha256'") };
        Ok(Record { meta, explicit, package_sha256, files, removing })
    }
}

// ---------------------------------------------------------------------------
// Planning an install, and checking a remove
// ---------------------------------------------------------------------------

/// What installing `name` takes: the offers to install, dependencies
/// first, the one asked for last. Installed packages that satisfy a
/// dependency are left as they are; one that is too old stops it (`tpkg
/// upgrade` first), as does a dependency nobody offers, or a cycle.
pub fn plan<'a>(offers: &'a [Offer], installed: &[Record], name: &str) -> Result<Vec<&'a Offer>, Error> {
    let want = Dep { name: name.to_string(), min: None };
    if installed.iter().any(|r| r.meta.name == name) {
        return err(format!("{} is installed already", name));
    }
    let mut order = Vec::new();
    let mut state = BTreeMap::new(); // name -> visiting (false) / done (true)
    visit(offers, installed, false, &want, &mut order, &mut state, &mut Vec::new())?;
    Ok(order)
}

/// What upgrading takes: `name`'s package, or every installed one, to the
/// newest version the server has, with what those versions need: an
/// installed dependency too old for them is upgraded as well, a missing
/// one installed. Dependencies first; offers for installed packages
/// replace them, the others are new. Empty if nothing is newer.
pub fn plan_upgrade<'a>(offers: &'a [Offer], installed: &[Record], name: Option<&str>) -> Result<Vec<&'a Offer>, Error> {
    if let Some(n) = name {
        if !installed.iter().any(|r| r.meta.name == n) {
            return err(format!("{} isn't installed", n));
        }
    }
    let mut order = Vec::new();
    let mut state = BTreeMap::new();
    for r in installed.iter().filter(|r| name.is_none_or(|n| r.meta.name == n)) {
        let Some(newest) = best(offers, &Dep { name: r.meta.name.clone(), min: None }) else { continue };
        if newest.meta.version > r.meta.version {
            let want = Dep { name: r.meta.name.clone(), min: Some(newest.meta.version) };
            visit(offers, installed, true, &want, &mut order, &mut state, &mut Vec::new())?;
        }
    }
    Ok(order)
}

fn visit<'a>(
    offers: &'a [Offer],
    installed: &[Record],
    upgrade: bool,
    dep: &Dep,
    order: &mut Vec<&'a Offer>,
    state: &mut BTreeMap<String, bool>,
    path: &mut Vec<String>,
) -> Result<(), Error> {
    if let Some(r) = installed.iter().find(|r| r.meta.name == dep.name) {
        if dep.allows(r.meta.version) && !state.contains_key(&dep.name) {
            return Ok(());
        }
    }
    if let (Some(r), false) = (installed.iter().find(|r| r.meta.name == dep.name), upgrade) {
        return err(format!(
            "{} needs {}, but {} {} is installed (tpkg upgrade {} first)",
            path.last().map_or("it", |s| s.as_str()),
            dep,
            r.meta.name,
            r.meta.version,
            r.meta.name
        ));
    }
    match state.get(&dep.name) {
        Some(true) => {
            // Planned already: the version chosen must suit this one too.
            let o = order.iter().find(|o| o.meta.name == dep.name).unwrap();
            if !dep.allows(o.meta.version) {
                return err(format!("two packages need different versions of {}", dep.name));
            }
            return Ok(());
        }
        Some(false) => {
            path.push(dep.name.clone());
            return err(format!("a dependency cycle: {}", path.join(" -> ")));
        }
        None => {}
    }
    let Some(o) = best(offers, dep) else {
        return err(match path.last() {
            Some(p) => format!("{} needs {}, which the server doesn't offer", p, dep),
            None => format!("the server has no package '{}'", dep.name),
        });
    };
    state.insert(dep.name.clone(), false);
    path.push(dep.name.clone());
    for d in &o.meta.depends {
        visit(offers, installed, upgrade, d, order, state, path)?;
    }
    path.pop();
    state.insert(dep.name.clone(), true);
    order.push(o);
    Ok(())
}

/// The installed packages that need `name` (removing it is refused while
/// there are any).
pub fn needed_by<'a>(installed: &'a [Record], name: &str) -> Vec<&'a str> {
    installed.iter().filter(|r| r.meta.depends.iter().any(|d| d.name == name)).map(|r| r.meta.name.as_str()).collect()
}
