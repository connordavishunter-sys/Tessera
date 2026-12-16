//! Making tasks: loading KX images, the boot tasks, spawned tasks and
//! threads.

use super::*;

/// Images go between `USER_BASE` and the lowest a stack can reach (256
/// pages below its top), so the largest image KX allows fits.
pub(super) const IMAGE_LIMIT: u64 = mm::USER_STACK_TOP - 0x10_0000;
const _: () = assert!(IMAGE_LIMIT - mm::USER_BASE == kx::MAX_IMAGE as u64);

/// What loading an image produced.
pub(super) struct Loaded {
    base: u64,
    entry: u64,
    stack_pages: u64,
}

/// Validate a KX image and load it into `pml4` at a random page-aligned
/// base. Everything allocated is mapped into `pml4`, so on failure the
/// caller frees it all at once.
pub(super) fn load_kx(pml4: u64, img: &[u8], pages: &mut u64, limit: u64) -> Result<Loaded, &'static str> {
    let k = kx::validate(img).map_err(|e| e.message())?;
    if (k.image_size as u64).div_ceil(PAGE) + k.stack_pages as u64 > limit {
        return Err(OVER_LIMIT);
    }
    let slots = (IMAGE_LIMIT - mm::USER_BASE - k.image_size as u64) / PAGE + 1;
    let base = mm::USER_BASE + arch::random() % slots * PAGE;
    for s in k.segments() {
        let data = k.segment_data(&s);
        let flags = PTE_U
            | match s.perm {
                kx::PERM_RX => 0,
                kx::PERM_RW => PTE_W | mm::nx(),
                _ => mm::nx(),
            };
        // Validation guarantees page-aligned segments that don't overlap.
        for off in (0..s.mem_size as usize).step_by(PAGE as usize) {
            let pa = mm::alloc_frame().ok_or("out of memory")?;
            if !mm::map(pml4, base + s.addr as u64 + off as u64, pa, flags) {
                mm::free_frame(pa);
                return Err("out of memory");
            }
            *pages += 1;
            if off < data.len() {
                let src = &data[off..data.len().min(off + PAGE as usize)];
                unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), mm::p2v::<u8>(pa), src.len()) };
            }
        }
    }
    // Each relocation adds the base to the 8 bytes at an image offset.
    // Validation put each inside a segment's file bytes, so their pages are
    // mapped; they're written through the direct map, read-only or not.
    for off in k.relocs() {
        let va = base + off as u64;
        let byte = |i: u64| -> *mut u8 {
            let at = va + i;
            let pte = mm::lookup(pml4, at & !(PAGE - 1)).expect("relocation outside the image");
            mm::p2v::<u8>(mm::pte_addr(pte) + (at & (PAGE - 1)))
        };
        let mut v = [0u8; 8];
        for i in 0..8 {
            v[i] = unsafe { *byte(i as u64) };
        }
        let v = u64::from_le_bytes(v).wrapping_add(base).to_le_bytes();
        for i in 0..8 {
            unsafe { *byte(i as u64) = v[i] };
        }
    }
    Ok(Loaded { base, entry: base + k.entry as u64, stack_pages: k.stack_pages as u64 })
}

// ---------------------------------------------------------------------------
// Creating tasks
// ---------------------------------------------------------------------------

pub(super) fn set_name(t: &mut Task, name: &str) {
    t.name = [0; 16];
    let n = name.len().min(15);
    t.name[..n].copy_from_slice(&name.as_bytes()[..n]);
}

pub(super) fn spawn_idle() {
    let t = &mut k().tasks[0];
    set_name(t, "idle");
    t.pml4 = mm::kernel_pml4();
    t.ksp = arch::init_kernel_kstack(kstack_top(0), idle_loop);
    t.state = State::Ready;
}

/// Runs when no other task is ready. With no periodic tick, idle itself
/// hands the CPU to anything that became ready, then sleeps until an
/// interrupt (`arch::idle`).
extern "C" fn idle_loop() -> ! {
    loop {
        arch::disable_interrupts();
        schedule();
        arch::idle();
    }
}

/// (Re)create boot task `tid` from its KX image, at a new random base. On
/// failure nothing is left allocated and `pml4` is 0.
pub(super) fn load_user(tid: usize) -> bool {
    let img = k().tasks[tid].image;
    match load_image(tid, img) {
        Ok(()) => true,
        Err(why) => {
            kprintln!("kiln: could not load '{}': {}", name(tid), why);
            false
        }
    }
}

/// Load task `tid` from KX image `img` (which may be in the current task's
/// memory: the caller lifts SMAP) and make it ready, with the handles the
/// boot manifest gives it (or its spawner gave it: `spawn_handles`). On
/// failure nothing is left allocated.
pub(super) fn load_image(tid: usize, img: &[u8]) -> Result<(), &'static str> {
    let kk = k();
    kk.serial += 1;
    let serial = kk.serial;
    let t = &mut kk.tasks[tid];
    t.serial = serial;
    t.exit_code = 0;
    t.msg = Message::new(0);
    t.target = NOBODY;
    t.cpu_ns = 0;
    t.user_pages = 0;
    t.obj_pages = 0; // what the last instance made is no longer counted
    t.pml4 = 0;
    t.base = 0;
    t.mmio_used = 0;
    t.dma_used = 0;
    t.heap_used = 0;
    t.phys_used = 0;
    t.leader = tid;
    t.thread = 0;
    t.threads = 0;
    debug_assert!(t.shm_maps.iter().all(|m| m.obj == 0));
    let Some(pml4) = mm::new_address_space() else { return Err("out of memory") };
    let entry = match build_user_image(pml4, img, &mut t.user_pages, t.mem_limit) {
        Ok(l) => {
            t.base = l.base;
            l.entry
        }
        Err(why) => {
            mm::free_address_space(pml4);
            t.user_pages = 0;
            return Err(why);
        }
    };
    t.pml4 = pml4;
    let tf = arch::user_frame(entry, mm::USER_STACK_TOP - 8);
    t.ksp = init_kstack(tid, tf);
    t.fresh = true;
    t.state = State::Ready;
    t.started_ns = arch::now_ns();
    t.restart_at = 0;
    cap::install_handles(tid);
    Ok(())
}

/// Why an image wasn't loaded: it and its stack are more than the task's
/// memory limit.
pub(super) const OVER_LIMIT: &str = "over its memory limit";

/// Load the program and its stack into `pml4`. Everything allocated is
/// mapped into `pml4`, so on failure the caller frees it all at once.
pub(super) fn build_user_image(pml4: u64, img: &[u8], pages: &mut u64, limit: u64) -> Result<Loaded, &'static str> {
    let l = load_kx(pml4, img, pages, limit)?;
    // From the bottom up, so the pages are usually contiguous (see mm::init).
    for i in (1..=l.stack_pages).rev() {
        let f = mm::alloc_frame().ok_or("out of memory")?;
        if !mm::map(pml4, mm::USER_STACK_TOP - i * PAGE, f, PTE_U | PTE_W | mm::nx()) {
            mm::free_frame(f);
            return Err("out of memory");
        }
        *pages += 1;
    }
    Ok(l)
}

/// Load a task without saying so (`announce` does).
pub(super) fn load_task(tid: usize, name: &str, image: &'static [u8], driver: bool, pci: bool, restart: bool) {
    let t = &mut k().tasks[tid];
    set_name(t, name);
    t.image = image;
    t.driver = driver;
    t.pci = pci;
    t.restart = restart;
    if !load_user(tid) {
        panic!("failed to start task '{}'", name);
    }
}

/// Spawn a task for `parent` from the image at `img` (in `parent`'s memory,
/// checked to be mapped), as `a` describes. The caller has checked the
/// handles `a` passes; this installs them in the new task (with the rights
/// `a.strip` names taken away). Returns its slot.
pub fn spawn_task(parent: usize, a: &SpawnArgs, img: &[u8]) -> Result<usize, u64> {
    let kk = k();
    let Some(tid) = (FIRST_SPAWNED..MAX_TASKS).find(|&i| kk.tasks[i].state == State::Free) else { return Err(E_NOSPACE) };
    let may_spawn = kk.tasks[parent].may_spawn && a.flags & abi::SPAWN_MAY_SPAWN != 0;
    let restart = a.flags & abi::SPAWN_RESTART != 0;
    // A restartable task is loaded from the kernel's own copy, kept for
    // its restarts: the parent's may change or go.
    let image: &'static [u8] = if restart {
        let Some(copy) = mm::image_alloc(tid, img.len() as u64) else { return Err(E_FULL) };
        // The image is user memory: read it with SMAP lifted (interrupts
        // are off in a system call, so nothing changes it meanwhile).
        arch::user_access(|| copy.copy_from_slice(img));
        copy
    } else {
        &[] // never restarted
    };
    let t = &mut kk.tasks[tid];
    t.name = a.name;
    t.name[15] = 0;
    t.image = image;
    t.own_image = restart;
    t.driver = false;
    t.pci = false;
    t.acpi = false;
    t.restart = restart;
    t.may_spawn = may_spawn;
    t.args_len = (a.args_len as usize).min(ARGS_MAX);
    t.args = a.args;
    t.restarts = 0;
    t.backoff_ms = 0;
    // As much memory as asked for, or the default; never more than the
    // spawner's own limit.
    let asked = if a.mem_pages == 0 { abi::SPAWN_MEM_PAGES } else { a.mem_pages };
    t.mem_limit = asked.min(k().tasks[parent].mem_limit);
    for (i, &h) in a.handles.iter().enumerate() {
        let given = match h {
            0 => Handle::FREE,
            h => {
                let hd = k().tasks[parent].handles[h as usize];
                Handle { state: hd.fresh_state(), rights: hd.rights & !a.strip[i], name: a.names[i], ..hd }
            }
        };
        k().tasks[tid].spawn_handles[i] = given;
    }
    let r = if restart { load_image(tid, image) } else { arch::user_access(|| load_image(tid, img)) };
    if let Err(why) = r {
        kprintln!("kiln: task {} '{}' could not spawn '{}': {}", parent, name(parent), name(tid), why);
        let t = &mut k().tasks[tid];
        t.state = State::Free;
        t.spawn_handles = [Handle::FREE; SPAWN_HANDLES];
        if t.own_image {
            mm::image_free(tid, image.len() as u64);
            t.own_image = false;
        }
        t.image = &[];
        return Err(match why {
            "out of memory" => E_FULL,
            OVER_LIMIT => abi::E_LIMIT,
            _ => E_INVAL,
        });
    }
    let kk = k();
    kk.tasks[tid].handle_serial = kk.tasks[tid].serial;
    // Owner handles move: the child receives on the endpoint now (and a
    // restartable child's endpoint outlives its instances).
    for (i, &h) in a.handles.iter().enumerate().filter(|(_, h)| **h != 0) {
        let hd = kk.tasks[tid].spawn_handles[i];
        if hd.kind == cap::Kind::Owner {
            cap::free(parent, h as u64);
            let e = cap::endpoint(hd.object as usize);
            e.owner = tid;
            e.kept = restart;
        }
    }
    if !restart {
        // Given once (`install_handles` took the references it needs).
        kk.tasks[tid].spawn_handles = [Handle::FREE; SPAWN_HANDLES];
    }
    kk.spawned += 1;
    let t = &kk.tasks[tid];
    kinfo!("kiln: task {} '{}' spawned task {} '{}' ({} pages) at {:#x}", parent, name(parent), tid, name(tid), t.user_pages, t.base);
    Ok(tid)
}

/// A boot program's KX image: the module the loader read from
/// `\kiln\<name>.kx`, seen through the direct map. The loader's pages are
/// never reused, so the slice lives as long as the kernel (restarts reload
/// from it).
pub(super) fn module(bi: &BootInfo, name: &str) -> &'static [u8] {
    let n = (bi.module_count as usize).min(MAX_MODULES);
    match bi.modules[..n].iter().find(|m| m.name() == name.as_bytes()) {
        Some(m) => unsafe { core::slice::from_raw_parts(mm::p2v::<u8>(m.phys), m.size as usize) },
        None => panic!("boot program '{}' is missing: no \\kiln\\{}.kx on the boot volume", name, name),
    }
}

/// The initial ramdisk image, if the loader read one.
pub(super) fn initrd(bi: &BootInfo) -> &'static [u8] {
    let n = (bi.module_count as usize).min(MAX_MODULES);
    match bi.modules[..n].iter().find(|m| m.name() == b"initrd") {
        Some(m) => unsafe { core::slice::from_raw_parts(mm::p2v::<u8>(m.phys), m.size as usize) },
        None => &[],
    }
}

pub fn init(bi: &BootInfo) {
    init_guard_pages();
    // No framebuffer (user mode has none): map_framebuffer says so.
    k().fb = (bi.fb.size != 0).then_some(bi.fb);
    k().initrd = initrd(bi);
    spawn_idle();
    // The boot tasks, a line of the boot log at a time (`ps` has the
    // details). Those that are off aren't loaded (or looked for): calls to
    // their endpoints get E_DEAD.
    use crate::boot::BOOT;
    for line in 1..=2 {
        for (i, b) in BOOT.iter().enumerate().filter(|(_, b)| b.line == line && b.on) {
            let tid = i + 1;
            k().tasks[tid].acpi = b.acpi;
            k().tasks[tid].may_spawn = b.spawn;
            load_task(tid, b.name, module(bi, b.program), b.driver, b.pci, true);
        }
        announce(line);
    }
}

/// The boot log line for the boot tasks on line `line`: their numbers (all
/// of them, as ranges), then the name and base of each one loaded.
pub(super) fn announce(line: u8) {
    use crate::boot::BOOT;
    let on_line = |tid: usize| tid >= 1 && tid <= BOOT.len() && BOOT[tid - 1].line == line;
    kinfo_print!("kiln: started tasks ");
    let mut first = true;
    let mut tid = 1;
    while tid <= BOOT.len() {
        if !on_line(tid) {
            tid += 1;
            continue;
        }
        let mut last = tid;
        while on_line(last + 1) {
            last += 1;
        }
        kinfo_print!("{}{}", if first { "" } else { ", " }, tid);
        if last > tid {
            kinfo_print!("-{}", last);
        }
        first = false;
        tid = last + 1;
    }
    for tid in (1..=BOOT.len()).filter(|&t| on_line(t) && k().tasks[t].state != State::Free) {
        kinfo_print!(" '{}' at {:#x}", name(tid), k().tasks[tid].base);
    }
    kinfo!();
}

/// Enter the first task (idle); interrupts take it from there.
pub fn start() -> ! {
    let kk = k();
    kk.current = 0;
    kk.tasks[0].state = State::Running;
    arch::set_kernel_stack(kstack_top(0));
    kinfo!("kiln: starting scheduler");
    let mut boot_rsp = 0u64;
    unsafe { switch_context(&mut boot_rsp, kk.tasks[0].ksp) };
    unreachable!()
}


/// Start a thread in the current task at `entry`, with `arg` in its first
/// argument register and a new stack of `pages` pages. Returns its slot.
pub fn thread_create(entry: u64, arg: u64, pages: u64) -> Result<usize, u64> {
    // Threads that just ended (killed, then joined without the caller
    // blocking) give their slots and stacks back first.
    reap();
    let kk = k();
    let me = me();
    if pages == 0 || pages > abi::THREAD_STACK_MAX_PAGES || entry >= mm::USER_TOP {
        return Err(E_INVAL);
    }
    let used = kk.tasks[me].threads;
    let idx = used.trailing_ones() as u64; // the lowest free stack
    if idx as usize >= abi::MAX_THREADS {
        return Err(E_NOSPACE);
    }
    let Some(tid) = (FIRST_SPAWNED..MAX_TASKS).find(|&i| kk.tasks[i].state == State::Free) else { return Err(E_NOSPACE) };
    if !kk.tasks[me].mem_fits(pages) {
        return Err(abi::E_LIMIT);
    }
    // Thread i + 1's stack ends at the top of stride i + 1; stride 0 stays
    // unmapped, under the first stack.
    let pml4 = kk.tasks[me].pml4;
    let top = mm::THREAD_STACKS_VADDR + (idx + 1) * mm::THREAD_STRIDE;
    for i in 1..=pages {
        let va = top - i * PAGE;
        let ok = match mm::alloc_frame() {
            Some(f) if mm::map(pml4, va, f, PTE_U | PTE_W | mm::nx()) => true,
            Some(f) => {
                mm::free_frame(f);
                false
            }
            None => false,
        };
        if !ok {
            for j in 1..i {
                let va = top - j * PAGE;
                let pte = mm::lookup(pml4, va).expect("just mapped");
                mm::unmap_user_page(pml4, va);
                mm::free_frame(mm::pte_addr(pte));
            }
            return Err(E_FULL);
        }
    }
    kk.serial += 1;
    let serial = kk.serial;
    let leader_serial = kk.tasks[me].serial;
    let (name, base, driver) = (kk.tasks[me].name, kk.tasks[me].base, kk.tasks[me].driver);
    kk.tasks[me].user_pages += pages;
    kk.tasks[me].threads |= 1 << idx;
    let t = &mut kk.tasks[tid];
    debug_assert!(t.handles.iter().all(|h| h.kind == cap::Kind::Free));
    t.name = name;
    t.pml4 = pml4;
    t.base = base;
    t.driver = driver; // its I/O port access: the TSS follows the running slot
    t.pci = false;
    t.acpi = false;
    t.may_spawn = false;
    t.restart = false;
    t.restarts = 0;
    t.image = &[];
    t.own_image = false;
    t.args_len = 0;
    t.leader = me;
    t.thread = idx as u8 + 1;
    t.leader_serial = leader_serial;
    t.serial = serial;
    t.handle_serial = serial;
    t.exit_code = 0;
    t.msg = Message::new(0);
    t.target = NOBODY;
    t.call_seq = 0;
    t.deadline = 0;
    t.cpu_ns = 0;
    t.user_pages = pages; // its stack (counted in its task's)
    t.obj_pages = 0;
    t.mem_limit = 0;
    let mut tf = arch::user_frame(entry, top - 8);
    tf.rdi = arg;
    t.ksp = init_kstack(tid, tf);
    t.fresh = true;
    t.state = State::Ready;
    Ok(tid)
}
