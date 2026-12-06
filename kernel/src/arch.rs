//! x86_64 plumbing: port I/O, GDT/TSS, IDT, legacy PIC + PIT, APIC setup.

use crate::KCell;
use core::arch::asm;
use core::mem::size_of;

// ---------------------------------------------------------------------------
// Port I/O and control registers
// ---------------------------------------------------------------------------

pub fn outb(port: u16, v: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack)) };
}
pub fn inb(port: u16) -> u8 {
    let v: u8;
    unsafe { asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack)) };
    v
}
pub fn read_cr2() -> u64 {
    let v;
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack)) };
    v
}
pub fn read_cr3() -> u64 {
    let v;
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack)) };
    v
}
pub fn write_cr3(v: u64) {
    unsafe { asm!("mov cr3, {}", in(reg) v, options(nostack)) };
}
/// QEMU's `isa-debug-exit` device (enabled by `make test`): writing `code`
/// makes QEMU exit with status `(code << 1) | 1`. Without the device the
/// write goes nowhere and the caller carries on.
pub const QEMU_EXIT_PORT: u16 = 0xF4;
pub fn qemu_exit(code: u8) {
    outb(QEMU_EXIT_PORT, code);
}

fn read_cr0() -> u64 {
    let v;
    unsafe { asm!("mov {}, cr0", out(reg) v, options(nomem, nostack)) };
    v
}
fn write_cr0(v: u64) {
    unsafe { asm!("mov cr0, {}", in(reg) v, options(nostack)) };
}
fn read_cr4() -> u64 {
    let v;
    unsafe { asm!("mov {}, cr4", out(reg) v, options(nomem, nostack)) };
    v
}
fn write_cr4(v: u64) {
    unsafe { asm!("mov cr4, {}", in(reg) v, options(nostack)) };
}
pub fn invlpg(va: u64) {
    unsafe { asm!("invlpg [{}]", in(reg) va, options(nostack)) };
}
fn wrmsr(msr: u32, v: u64) {
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nomem, nostack)) };
}
fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    (hi as u64) << 32 | lo as u64
}

// ---------------------------------------------------------------------------
// GDT + TSS
// ---------------------------------------------------------------------------

pub const KCODE: u64 = 0x08;
pub const KDATA: u64 = 0x10;
pub const UDATA: u64 = 0x18 | 3;
pub const UCODE: u64 = 0x20 | 3;
const TSS_SEL: u16 = 0x28;

const IOMAP_BYTES: usize = 65536 / 8;

#[repr(C, packed)]
struct Tss {
    _r0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    _r1: u64,
    ist: [u64; 7],
    _r2: u64,
    _r3: u16,
    iomap_base: u16,
    /// I/O permission bitmap: bit set = port denied.
    iomap: [u8; IOMAP_BYTES],
    /// Required terminator byte.
    iomap_end: u8,
}

const TSS_HEADER: u16 = 104;

static TSS: KCell<Tss> = KCell::new(Tss {
    _r0: 0,
    rsp0: 0,
    rsp1: 0,
    rsp2: 0,
    _r1: 0,
    ist: [0; 7],
    _r2: 0,
    _r3: 0,
    iomap_base: size_of::<Tss>() as u16, // beyond the limit = no I/O allowed
    iomap: [0xFF; IOMAP_BYTES],
    iomap_end: 0xFF,
});

#[repr(C, align(16))]
struct Gdt([u64; 7]);
static GDT: KCell<Gdt> = KCell::new(Gdt([0; 7]));

/// Stacks for interrupts that may arrive while rsp is not a good kernel
/// stack: IST1 for double faults (e.g. a kernel stack overflow), IST2 for NMI
/// and machine checks (which can hit between `syscall` and the switch to the
/// kernel stack, while rsp is still the user's).
#[repr(C, align(16))]
struct IstStack([u8; 8192]);
static DF_STACK: KCell<IstStack> = KCell::new(IstStack([0; 8192]));
static NMI_STACK: KCell<IstStack> = KCell::new(IstStack([0; 8192]));

#[repr(C, packed)]
struct DescPtr {
    limit: u16,
    base: u64,
}

/// I/O ports that driver tasks (the console server) may touch.
const DRIVER_PORTS: &[(u16, u16)] = &[
    (0x3F8, 0x3FF), // COM1
    (0x60, 0x60),   // PS/2 data
    (0x64, 0x64),   // PS/2 status/command
    (0x604, 0x605), // ACPI PM1a control (QEMU poweroff)
];

fn init_gdt() {
    let tss = TSS.get();
    for &(lo, hi) in DRIVER_PORTS {
        for p in lo..=hi {
            tss.iomap[p as usize / 8] &= !(1 << (p % 8));
        }
    }
    tss.ist[0] = DF_STACK.get().0.as_ptr() as u64 + 8192;
    tss.ist[1] = NMI_STACK.get().0.as_ptr() as u64 + 8192;

    let base = tss as *const Tss as u64;
    let limit = (size_of::<Tss>() - 1) as u64;
    let g = &mut GDT.get().0;
    g[0] = 0;
    g[1] = 0x00AF_9A00_0000_FFFF; // kernel code, 64-bit
    g[2] = 0x00CF_9200_0000_FFFF; // kernel data
    g[3] = 0x00CF_F200_0000_FFFF; // user data (DPL 3)
    g[4] = 0x00AF_FA00_0000_FFFF; // user code (DPL 3), 64-bit
    g[5] = (limit & 0xFFFF)
        | (base & 0xFF_FFFF) << 16
        | 0x89 << 40
        | ((limit >> 16) & 0xF) << 48
        | ((base >> 24) & 0xFF) << 56;
    g[6] = base >> 32;

    let ptr = DescPtr { limit: (size_of::<Gdt>() - 1) as u16, base: g.as_ptr() as u64 };
    unsafe {
        asm!(
            "lgdt [{p}]",
            "push {kc}",
            "lea {t}, [rip + 2f]",
            "push {t}",
            "retfq",
            "2:",
            "mov ds, {kd:x}",
            "mov es, {kd:x}",
            "mov ss, {kd:x}",
            "xor {t:e}, {t:e}",
            "mov fs, {t:x}",
            "mov gs, {t:x}",
            "ltr {ts:x}",
            p = in(reg) &ptr,
            kc = in(reg) KCODE,
            kd = in(reg) KDATA,
            ts = in(reg) TSS_SEL as u64,
            t = out(reg) _,
        );
    }
}

unsafe extern "C" {
    static mut syscall_kernel_rsp: u64;
    fn syscall_entry();
}

/// Kernel stack used when an interrupt or system call arrives from user mode.
pub fn set_kernel_stack(top: u64) {
    TSS.get().rsp0 = top;
    unsafe { (&raw mut syscall_kernel_rsp).write(top) };
}

/// Grant or revoke access to `DRIVER_PORTS` for the task about to run.
pub fn set_io_allowed(allowed: bool) {
    TSS.get().iomap_base = if allowed { TSS_HEADER } else { size_of::<Tss>() as u16 };
}

// ---------------------------------------------------------------------------
// IDT
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    off_lo: u16,
    sel: u16,
    ist: u8,
    attr: u8,
    off_mid: u16,
    off_hi: u32,
    _z: u32,
}

#[repr(C, align(16))]
struct Idt([IdtEntry; 256]);
static IDT: KCell<Idt> = KCell::new(Idt(
    [IdtEntry { off_lo: 0, sel: 0, ist: 0, attr: 0, off_mid: 0, off_hi: 0, _z: 0 }; 256],
));

unsafe extern "C" {
    static isr_table: [u64; 48];
    fn isr_spurious();
}

fn set_gate(v: usize, handler: u64, dpl: u8, ist: u8) {
    IDT.get().0[v] = IdtEntry {
        off_lo: handler as u16,
        sel: KCODE as u16,
        ist,
        attr: 0x8E | (dpl << 5), // present, 64-bit interrupt gate
        off_mid: (handler >> 16) as u16,
        off_hi: (handler >> 32) as u32,
        _z: 0,
    };
}

fn init_idt() {
    for v in 0..48 {
        let h = unsafe { isr_table[v] };
        let ist = match v {
            8 => 1,      // double fault
            2 | 18 => 2, // NMI, machine check
            _ => 0,
        };
        set_gate(v, h, 0, ist);
    }
    // No gate is callable from ring 3: system calls use `syscall`.
    set_gate(0xFF, isr_spurious as *const () as u64, 0, 0);
    let ptr = DescPtr { limit: (size_of::<Idt>() - 1) as u16, base: IDT.get() as *const _ as u64 };
    unsafe { asm!("lidt [{}]", in(reg) &ptr) };
}

// ---------------------------------------------------------------------------
// Interrupt controllers and timer
// ---------------------------------------------------------------------------

pub const IRQ_BASE: u64 = 32;
pub const TIMER_HZ: u64 = 100;
static PIC_MASK: KCell<u16> = KCell::new(0xFFFF);

fn io_wait() {
    outb(0x80, 0);
}

fn pic_write_mask() {
    let m = *PIC_MASK.get();
    outb(0x21, m as u8);
    outb(0xA1, (m >> 8) as u8);
}

pub fn pic_unmask(irq: u8) {
    *PIC_MASK.get() &= !(1 << irq);
    pic_write_mask();
}

pub fn pic_eoi(irq: u8) {
    if irq >= 8 {
        outb(0xA0, 0x20);
    }
    outb(0x20, 0x20);
}

fn init_pic() {
    outb(0x20, 0x11);
    io_wait();
    outb(0xA0, 0x11);
    io_wait();
    outb(0x21, IRQ_BASE as u8); // master: vectors 32..39
    io_wait();
    outb(0xA1, IRQ_BASE as u8 + 8); // slave: vectors 40..47
    io_wait();
    outb(0x21, 4);
    io_wait();
    outb(0xA1, 2);
    io_wait();
    outb(0x21, 1);
    io_wait();
    outb(0xA1, 1);
    io_wait();
    *PIC_MASK.get() = !((1 << 0) | (1 << 2)); // timer + cascade
    pic_write_mask();
}

fn init_pit() {
    let div = 1_193_182 / TIMER_HZ;
    outb(0x43, 0x36);
    outb(0x40, div as u8);
    outb(0x40, (div >> 8) as u8);
}

/// UEFI firmware may leave the local APIC / IO-APIC configured. Put the
/// system into "virtual wire" mode so the legacy 8259 PIC drives the CPU's
/// LINT0 pin, and mask every IO-APIC input so nothing is delivered twice.
fn init_apic() {
    let base = rdmsr(0x1B) & 0xFFFF_F000;
    let lapic = |reg: u64| (abi::PHYS_OFFSET + base + reg) as *mut u32;
    unsafe {
        lapic(0x320).write_volatile(1 << 16); // LVT timer: masked
        lapic(0x350).write_volatile(0x700); // LVT LINT0: ExtINT
        lapic(0x360).write_volatile(0x400); // LVT LINT1: NMI
        lapic(0xF0).write_volatile(0x100 | 0xFF); // enable, spurious vector 0xFF
        lapic(0xB0).write_volatile(0); // EOI anything pending
    }
    let ioapic = (abi::PHYS_OFFSET + 0xFEC0_0000) as *mut u32;
    unsafe {
        let sel = ioapic;
        let win = ioapic.add(4);
        sel.write_volatile(1);
        let max = (win.read_volatile() >> 16) & 0xFF;
        for i in 0..=max {
            sel.write_volatile(0x10 + 2 * i);
            let v = win.read_volatile();
            win.write_volatile(v | 1 << 16);
        }
    }
}

// ---------------------------------------------------------------------------
// Memory protection features
// ---------------------------------------------------------------------------

const EFER: u32 = 0xC000_0080;
const EFER_SCE: u64 = 1 << 0;
const EFER_NXE: u64 = 1 << 11;
const STAR: u32 = 0xC000_0081;
const LSTAR: u32 = 0xC000_0082;
const FMASK: u32 = 0xC000_0084;
const CR0_WP: u64 = 1 << 16;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;
pub const RFLAGS_AC: u64 = 1 << 18;

static SMAP: KCell<bool> = KCell::new(false);

pub fn smap_enabled() -> bool {
    *SMAP.get()
}

/// Run `f` with SMAP lifted, for the kernel's checked copies to and from
/// user memory. Any other kernel access to a user page faults.
#[inline(always)]
pub fn user_access<R>(f: impl FnOnce() -> R) -> R {
    // No `nomem`: these must stay ordered with the accesses in `f`.
    if smap_enabled() {
        unsafe { asm!("stac", options(nostack)) };
    }
    let r = f();
    if smap_enabled() {
        unsafe { asm!("clac", options(nostack)) };
    }
    r
}

/// Clear EFLAGS.AC on kernel entry: an interrupt gate keeps the user's AC,
/// which would otherwise switch SMAP off for the kernel. (`syscall` clears
/// it through FMASK.)
#[inline(always)]
pub fn clac_on_entry() {
    if smap_enabled() {
        unsafe { asm!("clac", options(nostack)) };
    }
}

/// Is the no-execute page bit usable? The loader turns EFER.NXE on when the
/// CPU has it (it needs it for the kernel's own W^X mappings).
pub fn nx_enabled() -> bool {
    rdmsr(EFER) & EFER_NXE != 0
}

/// CPUID leaf 7 (structured extended features), EBX.
fn cpuid7_ebx() -> u32 {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    #[allow(unused_unsafe)]
    unsafe {
        if __cpuid(0).eax >= 7 { __cpuid_count(7, 0).ebx } else { 0 }
    }
}

/// CR0.WP makes read-only pages read-only for the kernel too (kernel text,
/// rodata). SMEP makes the CPU fault if the kernel ever executes a user page,
/// SMAP if it touches one outside `user_access`.
fn init_protection() {
    write_cr0(read_cr0() | CR0_WP);
    let ebx = cpuid7_ebx();
    let (smep, smap) = (ebx & (1 << 7) != 0, ebx & (1 << 20) != 0);
    let mut cr4 = read_cr4();
    if smep {
        cr4 |= CR4_SMEP;
    }
    if smap {
        cr4 |= CR4_SMAP;
    }
    write_cr4(cr4);
    *SMAP.get() = smap;
    let on = |b| if b { "on" } else { "off (not supported by this CPU)" };
    kprintln!(
        "kiln: NX {}, SMEP {}, SMAP {}, kernel write protection on",
        on(nx_enabled()),
        on(smep),
        on(smap)
    );
}

/// `syscall` / `sysret`. STAR picks the segments: kernel CS = 0x08 (SS =
/// 0x10); sysret uses base 0x10, so SS = 0x18|3 and CS = 0x20|3, which is
/// why the GDT has user data before user code.
fn init_syscall() {
    wrmsr(STAR, (0x10 << 48) | (KCODE << 32));
    wrmsr(LSTAR, syscall_entry as *const () as u64);
    // Cleared on entry: TF, IF, DF, AC.
    wrmsr(FMASK, 1 << 8 | 1 << 9 | 1 << 10 | RFLAGS_AC);
    wrmsr(EFER, rdmsr(EFER) | EFER_SCE);
}

pub fn init() {
    init_protection();
    init_gdt();
    init_idt();
    init_syscall();
    init_apic();
    init_pic();
    init_pit();
    kprintln!("kiln: GDT/TSS/IDT loaded, syscall/sysret on, PIC remapped, PIT at {} Hz", TIMER_HZ);
}
