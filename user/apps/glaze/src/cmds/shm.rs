//! Shared memory objects: `shm`.

use crate::*;

/// `shm maps`: map object `h` (mapped at `va` already, `pages` long) until
/// the kernel refuses. Every mapping must show the same pages, and none may
/// come within `MEM_GUARD` of another (or of `va`).
pub(crate) fn shm_maps(h: u64, va: u64, pages: u64) {
    let mut vas = [0u64; MEM_MAPS];
    let mut n = 0;
    let why = loop {
        if n == vas.len() {
            break 0;
        }
        let r = mem_map(h);
        if is_err(r) {
            break r;
        }
        vas[n] = r;
        n += 1;
    };
    let len = pages * 4096 + MEM_GUARD;
    let mut problems = 0;
    for (i, &a) in vas[..n].iter().enumerate() {
        let near = |b: u64| a < b + len && b < a + len;
        if near(va) || vas[..i].iter().any(|&b| near(b)) {
            println!("shm maps: the mapping at {:#x} is too close to another", a);
            problems += 1;
        }
        // Write through this one, read through the first.
        unsafe { (a as *mut u64).add(1).write_volatile(0x5EED_0000 + i as u64) };
        if unsafe { (va as *const u64).add(1).read_volatile() } != 0x5EED_0000 + i as u64 {
            println!("shm maps: the mapping at {:#x} isn't the same pages", a);
            problems += 1;
        }
    }
    unsafe { (va as *mut u64).add(1).write_volatile(mem_pattern(pages, 1)) };
    let unmapped = vas[..n].iter().filter(|&&a| mem_unmap(a) == 0).count();
    println!(
        "shm maps: {} more, then {}; {} problems; unmapped {}; the highest ended at {:#x}",
        n, err_name(why), problems, unmapped, vas[..n].iter().max().map_or(0, |a| a + pages * 4096)
    );
}

/// The memory object `shm new` made: its handle, address and size.
pub(crate) struct Shm(core::cell::UnsafeCell<(u64, u64, u64)>);
unsafe impl Sync for Shm {}
pub(crate) static SHM: Shm = Shm(core::cell::UnsafeCell::new((0, 0, 0)));

/// `shm new <pages>`: make a memory object, map it and fill it with the
/// pattern `hello shm` checks. `shm show`: the second word of each page
/// (where `hello shm write` leaves a mark). `shm free`: unmap and close it.
/// `shm churn <n>`: make, map, write, unmap and close n objects, and check
/// nothing is left behind.
/// `shm maps`: map the object again until refused, and check the mappings.
/// `shm revoke`: take it back from everyone else.
pub(crate) fn shm_cmd(mut parts: core::str::SplitWhitespace) {
    let m = unsafe { &mut *SHM.0.get() };
    match parts.next() {
        Some("new") => {
            let pages = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            if m.0 != 0 {
                return println!("shm: already have one (shm free first)");
            }
            let h = mem_create(pages);
            if is_err(h) {
                return println!("shm new: {}", err_name(h));
            }
            let va = mem_map(h);
            if is_err(va) {
                handle_close(h);
                return println!("shm new: map: {}", err_name(va));
            }
            let p = va as *mut u64;
            for i in 0..pages * 512 {
                unsafe { p.add(i as usize).write_volatile(mem_pattern(pages, i)) };
            }
            *m = (h, va, pages);
            println!("shm: {} pages in slot {}, mapped at {:#x}", pages, h, va);
        }
        Some("show") if m.0 != 0 => {
            print!("shm:");
            for n in 0..m.2 as usize {
                print!(" {:#x}", unsafe { (m.1 as *const u64).add(n * 512 + 1).read_volatile() });
            }
            println!();
        }
        Some("free") if m.0 != 0 => {
            let u = mem_unmap(m.1);
            let c = handle_close(m.0);
            *m = (0, 0, 0);
            println!("shm free: unmap {}, close {}", err_name(u), err_name(c));
        }
        Some("churn") => {
            let n: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(100);
            let mut before = SysInfo::default();
            sysinfo(&mut before);
            for i in 0..n {
                let pages = 1 + i % 256;
                let h = mem_create(pages);
                if is_err(h) {
                    return println!("shm churn: round {}: {}", i, err_name(h));
                }
                let va = mem_map(h);
                if is_err(va) {
                    handle_close(h);
                    return println!("shm churn: round {}: map: {}", i, err_name(va));
                }
                let p = va as *mut u64;
                let last = pages * 512 - 1;
                unsafe {
                    if p.read_volatile() != 0 || p.add(last as usize).read_volatile() != 0 {
                        println!("shm churn: round {}: a new object was not zeroed", i);
                    }
                    p.write_volatile(i);
                    p.add(last as usize).write_volatile(i);
                }
                // Close first: the mapping keeps the object alive.
                handle_close(h);
                if unsafe { p.read_volatile() } != i {
                    println!("shm churn: round {}: the object went with its handle", i);
                }
                mem_unmap(va);
            }
            let mut after = SysInfo::default();
            sysinfo(&mut after);
            println!(
                "shm churn: {} objects; free frames {} -> {}, objects {} -> {}",
                n, before.free_frames, after.free_frames, before.mem_objects, after.mem_objects
            );
        }
        Some("maps") if m.0 != 0 => shm_maps(m.0, m.1, m.2),
        Some("revoke") if m.0 != 0 => {
            let r = mem_revoke(m.0);
            if is_err(r) {
                println!("shm revoke: {}", err_name(r));
            } else {
                println!("shm revoke: took back {} mapping{}", r, if r == 1 { "" } else { "s" });
            }
        }
        _ => println!("usage: shm new <pages> | show | free | churn <n> | maps | revoke"),
    }
}
