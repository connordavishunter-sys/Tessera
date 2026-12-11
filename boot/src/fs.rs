//! Reading files from the volume this loader was started from (the ESP),
//! through the Simple File System protocol.

use crate::paging::{PAGE, alloc_pages};
use crate::uefi::*;
use core::ffi::c_void;
use core::ptr::null_mut;

/// Files larger than this are refused (the biggest KX image is 16 MiB).
const MAX_FILE: u64 = 64 << 20;

/// A path on the volume, ASCII, `\`-separated: built up with [`Path::push`].
pub struct Path {
    buf: [u8; 128],
    len: usize,
}

impl Path {
    pub fn new(s: &str) -> Path {
        let mut p = Path { buf: [0; 128], len: 0 };
        p.push(s);
        p
    }

    pub fn push(&mut self, s: &str) {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }

    fn utf16(&self) -> [u16; 129] {
        let mut w = [0u16; 129];
        for (i, &b) in self.buf[..self.len].iter().enumerate() {
            w[i] = if b == b'/' { b'\\' as u16 } else { b as u16 };
        }
        w
    }
}

pub struct Volume {
    root: *mut File,
}

/// A file's contents, in zeroed pages below 4 GiB (so the kernel can reach
/// them through its direct map).
pub struct Loaded {
    pub phys: u64,
    pub size: usize,
    pub pages: usize,
}

impl Loaded {
    pub fn bytes(&self) -> &'static [u8] {
        unsafe { core::slice::from_raw_parts(self.phys as *const u8, self.size) }
    }

    /// Give the pages back to the firmware (only before ExitBootServices).
    pub fn free(self) {
        (bs().free_pages)(self.phys, self.pages);
    }
}

fn check(s: Status) -> Result<(), Status> {
    if s == SUCCESS { Ok(()) } else { Err(s) }
}

impl Volume {
    /// The volume `image` (this loader) was loaded from.
    pub fn of_image(image: Handle) -> Result<Volume, Status> {
        unsafe {
            let mut li: *mut c_void = null_mut();
            check((bs().handle_protocol)(image, &LOADED_IMAGE_GUID, &mut li))?;
            let dev = (*(li as *const LoadedImage)).device_handle;
            let mut fs: *mut c_void = null_mut();
            check((bs().handle_protocol)(dev, &SIMPLE_FS_GUID, &mut fs))?;
            let fs = fs as *mut SimpleFileSystem;
            let mut root: *mut File = null_mut();
            check(((*fs).open_volume)(fs, &mut root))?;
            Ok(Volume { root })
        }
    }

    fn open(&self, path: &Path) -> Result<*mut File, Status> {
        let name = path.utf16();
        let mut f: *mut File = null_mut();
        unsafe { check(((*self.root).open)(self.root, &mut f, name.as_ptr(), FILE_MODE_READ, 0))? };
        Ok(f)
    }

    /// Read a whole file into fresh pages.
    pub fn read(&self, path: &Path) -> Result<Loaded, Status> {
        let f = self.open(path)?;
        let r = read_open(f);
        unsafe { ((*f).close)(f) };
        r
    }

    /// Call `each(name)` for every regular file in directory `path`.
    pub fn list(&self, path: &Path, mut each: impl FnMut(&str)) -> Result<(), Status> {
        let d = self.open(path)?;
        let mut info = [0u64; 128]; // 1 KiB, 8-byte aligned
        let r = loop {
            let mut size = core::mem::size_of_val(&info);
            let s = unsafe { ((*d).read)(d, &mut size, info.as_mut_ptr() as *mut u8) };
            if s != SUCCESS {
                break Err(s);
            }
            if size == 0 {
                break Ok(());
            }
            let b = unsafe { core::slice::from_raw_parts(info.as_ptr() as *const u8, size) };
            let attr = u64::from_le_bytes(b[FILE_INFO_ATTRIBUTE..][..8].try_into().unwrap());
            if attr & FILE_DIRECTORY != 0 {
                continue;
            }
            // The UTF-16 name, as ASCII; names with anything else are skipped.
            let mut name = [0u8; 64];
            let mut n = 0;
            let mut ok = true;
            for c in b[FILE_INFO_NAME..].chunks_exact(2) {
                let c = u16::from_le_bytes([c[0], c[1]]);
                if c == 0 {
                    break;
                }
                if c >= 0x80 || n == name.len() {
                    ok = false;
                    break;
                }
                name[n] = c as u8;
                n += 1;
            }
            if ok {
                each(core::str::from_utf8(&name[..n]).unwrap());
            }
        };
        unsafe { ((*d).close)(d) };
        r
    }
}

fn read_open(f: *mut File) -> Result<Loaded, Status> {
    let mut info = [0u64; 64];
    let mut isize = core::mem::size_of_val(&info);
    unsafe { check(((*f).get_info)(f, &FILE_INFO_GUID, &mut isize, info.as_mut_ptr() as *mut u8))? };
    let size = info[FILE_INFO_FILE_SIZE / 8];
    if size > MAX_FILE {
        return Err(BUFFER_TOO_SMALL);
    }
    let size = size as usize;
    let pages = size.div_ceil(PAGE as usize).max(1);
    let phys = alloc_pages(pages);
    let mut done = 0usize;
    while done < size {
        let mut n = size - done;
        let s = unsafe { ((*f).read)(f, &mut n, (phys as *mut u8).add(done)) };
        if s != SUCCESS || n == 0 {
            (bs().free_pages)(phys, pages);
            return Err(if s != SUCCESS { s } else { BUFFER_TOO_SMALL });
        }
        done += n;
    }
    Ok(Loaded { phys, size, pages })
}
