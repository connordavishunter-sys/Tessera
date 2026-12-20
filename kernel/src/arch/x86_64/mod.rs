//! x86_64 plumbing: port I/O, GDT/TSS, IDT, the I/O APICs (or, without
//! ACPI, the legacy PIC) for device IRQs, and the local APIC timer and TSC
//! for time. See `arch/mod.rs` for what an architecture provides.

use crate::KCell;
use core::arch::asm;
use core::mem::size_of;

mod fpu;
pub mod power;
mod serial;
pub mod trap;

pub use fpu::{reset as fpu_reset, switch as fpu_switch};

/// IA32_FS_BASE: the thread pointer of user code (`%fs:0`). The kernel is
/// built without thread-locals and never uses FS, and user mode can't write
/// it (CR4.FSGSBASE stays off): `set_tls` is the only way, so the value
/// kept here per thread is the truth.
const IA32_FS_BASE: u32 = 0xC000_0100;
static TLS_BASE: crate::KCell<[u64; crate::task::MAX_TASKS]> = crate::KCell::new([0; crate::task::MAX_TASKS]);
/// What the register holds now.
static TLS_LOADED: crate::KCell<u64> = crate::KCell::new(0);

/// Thread `tid` starts afresh: no thread pointer.
pub fn tls_reset(tid: usize) {
    TLS_BASE.get()[tid] = 0;
}

/// Thread `tid` (the running one) sets its thread pointer.
pub fn tls_set(tid: usize, base: u64) -> bool {
    TLS_BASE.get()[tid] = base;
    tls_switch(tid);
    true
}

/// The scheduler is switching to thread `to` (0, the idle task, runs only
/// kernel code and leaves the register as it is).
pub fn tls_switch(to: usize) {
    let want = TLS_BASE.get()[to];
    if to != 0 && *TLS_LOADED.get() != want {
        wrmsr(IA32_FS_BASE, want);
        *TLS_LOADED.get() = want;
    }
}
pub use serial::{console_init, console_putc};
pub use trap::TrapFrame;

core::arch::global_asm!(include_str!("trap.s"));

/// A PC: the kernel drives real devices (PCI, ACPI, USB, NVMe...).
pub const BARE_METAL: bool = true;

/// The direct map of physical memory, as the loader set it up.
pub use abi::PHYS_OFFSET;

/// Where the kernel keeps copies of restartable tasks' images (`mm`).
pub const IMAGE_VIRT: u64 = 0xFFFF_D080_0000_0000;

// ---------------------------------------------------------------------------
// Kernel stacks and context switches
// ---------------------------------------------------------------------------

/// Each task's kernel stack (above a guard page).
pub const KSTACK_SIZE: usize = 16 * 1024;

unsafe extern "C" {
    fn trap_return();
    /// Save the callee-saved registers on this kernel stack, store its
    /// stack pointer at `old_rsp`, and resume the kernel stack at `new_rsp`.
    pub fn switch_context(old_rsp: *mut u64, new_rsp: u64);
}

/// A new task's first user-mode frame: at `entry`, with stack `rsp`.
pub fn user_frame(entry: u64, rsp: u64) -> TrapFrame {
    TrapFrame {
        rip: entry,
        cs: UCODE,
        rflags: 0x202, // IF set; IOPL 0 (port access comes from the TSS bitmap)
        rsp,
        ss: UDATA,
        ..Default::default()
    }
}

/// Build a kernel stack (top at `top`) that `switch_context` will "return"
/// from into `trap_return`, which then `iretq`s with `tf`. Returns the
/// stack pointer to switch to.
pub fn init_user_kstack(top: u64, tf: TrapFrame) -> u64 {
    push_frame(top, tf)
}

/// A kernel stack that starts kernel code `f` (the idle task), with
/// interrupts on.
pub fn init_kernel_kstack(top: u64, f: extern "C" fn() -> !) -> u64 {
    let tf = TrapFrame {
        rip: f as *const () as u64,
        cs: KCODE,
        rflags: 0x202,
        rsp: top - 8,
        ss: KDATA,
        ..Default::default()
    };
    push_frame(top, tf)
}

fn push_frame(top: u64, tf: TrapFrame) -> u64 {
    let tf_addr = top - size_of::<TrapFrame>() as u64;
    unsafe {
        (tf_addr as *mut TrapFrame).write(tf);
        let mut sp = tf_addr - 8;
        (sp as *mut u64).write(trap_return as *const () as u64);
        for _ in 0..6 {
            sp -= 8;
            (sp as *mut u64).write(0); // rbp rbx r12..r15
        }
        sp
    }
}

/// Make the page at kernel address `va` (a kernel stack's guard) fault.
pub fn guard_page(va: u64) {
    crate::mm::unmap_kernel_page(va);
}

/// The kernel runs with interrupts off; only the idle task waits for one.
pub fn disable_interrupts() {
    unsafe { asm!("cli", options(nomem, nostack)) };
}

/// In the idle task: sleep until an interrupt (which is handled before
/// this returns). `sti` takes effect only after the next instruction, so an
/// interrupt can't slip in between it and `hlt` and be slept through.
pub fn idle() {
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

/// Stop for good (after a panic).
pub fn halt() -> ! {
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

// The page tables are the CPU's: nothing to tell it beyond `invlpg`.
#[inline(always)]
pub fn page_table_changed(_pml4: u64) {}
#[inline(always)]
pub fn kernel_page_mapped(_va: u64, _pa: u64) {}
#[inline(always)]
pub fn address_space_freed(_pml4: u64) {}
pub fn thread_gone(_pml4: u64, _tid: usize) {}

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
pub fn outw(port: u16, v: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack)) };
}
pub fn inw(port: u16) -> u16 {
    let v: u16;
    unsafe { core::arch::asm!("in ax, dx", in("dx") port, out("ax") v, options(nomem, nostack)) };
    v
}
pub fn outl(port: u16, v: u32) {
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") v, options(nomem, nostack)) };
}
pub fn inl(port: u16) -> u32 {
    let v: u32;
    unsafe { asm!("in eax, dx", in("dx") port, out("eax") v, options(nomem, nostack)) };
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
    // Only under QEMU (its ACPI OEM ID): on real hardware port 0xF4 may be
    // something else.
    if crate::platform::acpi::is_qemu() {
        outb(QEMU_EXIT_PORT, code);
    }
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
    static isr_table: [u64; 80];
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
    for v in 0..80 {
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
/// The local APIC timer's vector (above the PIC's 32..47).
pub const TIMER_VECTOR: u64 = 48;
static PIC_MASK: KCell<u16> = KCell::new(0xFFFF);

fn io_wait() {
    outb(0x80, 0);
}

fn pic_write_mask() {
    let m = *PIC_MASK.get();
    outb(0x21, m as u8);
    outb(0xA1, (m >> 8) as u8);
}

/// Remap the 8259 PICs to vectors 32..47 (away from the CPU's exceptions)
/// and leave every input masked but the cascade. With I/O APICs the PICs
/// stay fully masked; remapping them still matters, because a masked PIC
/// can raise a spurious IRQ 7 or 15.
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
    *PIC_MASK.get() = if ioapic_mode() { 0xFFFF } else { !(1 << 2) };
    pic_write_mask();
}

// --- I/O APICs ---------------------------------------------------------------

/// The I/O APICs the MADT lists: their registers (through the direct map)
/// and the GSIs each serves.
#[derive(Clone, Copy)]
struct IoApic {
    regs: u64,
    gsi_base: u32,
    inputs: u32,
}

static IOAPICS: KCell<([Option<IoApic>; hw::acpi::MAX_IOAPICS], usize)> =
    KCell::new(([None; hw::acpi::MAX_IOAPICS], 0));

fn ioapic_read(io: &IoApic, reg: u32) -> u32 {
    unsafe {
        (io.regs as *mut u32).write_volatile(reg);
        ((io.regs + 0x10) as *const u32).read_volatile()
    }
}

fn ioapic_write(io: &IoApic, reg: u32, v: u32) {
    unsafe {
        (io.regs as *mut u32).write_volatile(reg);
        ((io.regs + 0x10) as *mut u32).write_volatile(v);
    }
}

/// Are device interrupts routed through I/O APICs (else through the PIC)?
pub fn ioapic_mode() -> bool {
    IOAPICS.get().1 > 0
}

fn ioapic_for(gsi: u32) -> Option<IoApic> {
    let (list, n) = IOAPICS.get();
    list[..*n].iter().flatten().copied().find(|io| (io.gsi_base..io.gsi_base + io.inputs).contains(&gsi))
}

/// Find the I/O APICs (from the MADT) and mask all their inputs. UEFI
/// firmware may leave some programmed; inputs are unmasked one by one as
/// drivers bind IRQs.
fn init_ioapics() {
    let Some(madt) = crate::platform::acpi::madt() else { return };
    let (list, n) = IOAPICS.get();
    for io in madt.ioapics() {
        if io.addr as u64 >= abi::PHYS_MAP_SIZE {
            kprintln!("kiln: I/O APIC {} at {:#x} is outside the direct map; not used", io.id, io.addr);
            continue;
        }
        let mut a = IoApic { regs: abi::PHYS_OFFSET + io.addr as u64, gsi_base: io.gsi_base, inputs: 0 };
        a.inputs = ((ioapic_read(&a, 1) >> 16) & 0xFF) + 1;
        for i in 0..a.inputs {
            ioapic_write(&a, 0x10 + 2 * i, 1 << 16); // masked
        }
        kinfo!("kiln: I/O APIC {} at {:#x}: GSI {}-{}", io.id, io.addr, a.gsi_base, a.gsi_base + a.inputs - 1);
        list[*n] = Some(a);
        *n += 1;
    }
}

/// The redirection entry of each ISA IRQ routed so far, and which of them
/// are level triggered.
static ROUTES: KCell<[u32; 16]> = KCell::new([0; 16]);
static LEVEL: KCell<u16> = KCell::new(0);

/// Route ISA IRQ `irq` to vector IRQ_BASE + irq on this CPU, wired as `r`
/// says (GSI, polarity, trigger), and unmask it. A level-triggered line
/// stays raised until its driver has serviced the device, so the kernel
/// masks it when it fires (`irq_mask`) and the driver lets it through
/// again with `irq_done` once it has.
fn ioapic_route(irq: u8, r: hw::acpi::IsaRoute) -> bool {
    use hw::acpi::{Polarity, Trigger};
    let Some(io) = ioapic_for(r.gsi) else { return false };
    let low = if r.polarity == Polarity::Low { 1 << 13 } else { 0 };
    let level = if r.trigger == Trigger::Level { 1 << 15 } else { 0 };
    let entry = 0x10 + 2 * (r.gsi - io.gsi_base);
    let dest = lapic_id();
    ioapic_write(&io, entry + 1, dest << 24);
    ioapic_write(&io, entry, (IRQ_BASE as u32 + irq as u32) | low | level); // fixed, physical, unmasked
    ROUTES.get()[irq as usize] = r.gsi;
    if level != 0 {
        *LEVEL.get() |= 1 << irq;
    } else {
        *LEVEL.get() &= !(1 << irq);
    }
    true
}

/// Let ISA IRQ `irq` through to the CPU. False if it can't be routed, or
/// if it is level triggered (only the SCI may be: `sci_enable`).
pub fn irq_enable(irq: u8) -> bool {
    if ioapic_mode() {
        let Some(madt) = crate::platform::acpi::madt() else { return false };
        let r = madt.isa_route(irq);
        return r.trigger == hw::acpi::Trigger::Edge && ioapic_route(irq, r);
    }
    *PIC_MASK.get() &= !(1 << irq);
    pic_write_mask();
    true
}

/// Let the ACPI SCI (ISA IRQ `irq`) through: level triggered, active low,
/// unless the MADT says otherwise. Only with I/O APICs: the 8259s would
/// need their edge/level control registers set, and a machine without a
/// MADT has no SCI to speak of.
pub fn sci_enable(irq: u8) -> bool {
    let Some(madt) = crate::platform::acpi::madt() else { return false };
    if !(ioapic_mode() && irq < 16 && ioapic_route(irq, madt.sci_route(irq))) {
        return false;
    }
    // Read back from the I/O APIC, so the log shows what it was told.
    let gsi = ROUTES.get()[irq as usize];
    if let Some(io) = ioapic_for(gsi) {
        let v = ioapic_read(&io, 0x10 + 2 * (gsi - io.gsi_base));
        kinfo!(
            "kiln: SCI: IRQ {} on GSI {}, {}, active {}",
            irq,
            gsi,
            if v & 1 << 15 != 0 { "level" } else { "edge" },
            if v & 1 << 13 != 0 { "low" } else { "high" }
        );
    }
    true
}

pub fn irq_is_level(irq: u8) -> bool {
    irq < 16 && *LEVEL.get() & (1 << irq) != 0
}

fn set_masked(irq: u8, masked: bool) {
    let gsi = ROUTES.get()[irq as usize];
    let Some(io) = ioapic_for(gsi) else { return };
    let entry = 0x10 + 2 * (gsi - io.gsi_base);
    let v = ioapic_read(&io, entry);
    ioapic_write(&io, entry, if masked { v | 1 << 16 } else { v & !(1 << 16) });
}

/// Hold a level-triggered line until its driver says it is done.
pub fn irq_mask(irq: u8) {
    set_masked(irq, true);
}

pub fn irq_unmask(irq: u8) {
    set_masked(irq, false);
}

/// Is a PIC IRQ 7 or 15 spurious? (A PIC raises one when an interrupt
/// goes away before the CPU takes it; nothing is in service then.) In I/O
/// APIC mode the PICs are cut off (LINT0 masked), so every interrupt on
/// these vectors is a real one from an I/O APIC.
pub fn irq_spurious(irq: u8) -> bool {
    if ioapic_mode() || (irq != 7 && irq != 15) {
        return false;
    }
    let cmd = if irq == 7 { 0x20 } else { 0xA0 };
    outb(cmd, 0x0B); // read the in-service register
    if inb(cmd) & 0x80 != 0 {
        return false;
    }
    if irq == 15 {
        outb(0x20, 0x20); // the master still saw the cascade
    }
    true
}

/// End of interrupt for ISA IRQ `irq`, at whichever controller sent it.
pub fn irq_eoi(irq: u8) {
    if ioapic_mode() {
        lapic_eoi();
        return;
    }
    if irq >= 8 {
        outb(0xA0, 0x20);
    }
    outb(0x20, 0x20);
}

/// Set up the local APIC. With I/O APICs (from the MADT) device interrupts
/// come through them, and LINT0 is masked. Without ACPI the legacy 8259 PIC
/// drives LINT0 ("virtual wire" mode), and the I/O APIC at its usual address
/// is masked so nothing is delivered twice.
fn init_apic() {
    *LAPIC_BASE.get() = abi::PHYS_OFFSET + (rdmsr(0x1B) & 0xFFFF_F000);
    lapic_write(LAPIC_LVT_TIMER, 1 << 16); // masked until init_timer
    init_ioapics();
    lapic_write(0x350, if ioapic_mode() { 1 << 16 } else { 0x700 }); // LVT LINT0: masked, or ExtINT
    lapic_write(0x360, 0x400); // LVT LINT1: NMI
    lapic_write(0xF0, 0x100 | 0xFF); // enable, spurious vector 0xFF
    lapic_write(LAPIC_EOI, 0); // EOI anything pending
    if !ioapic_mode() {
        let a = IoApic { regs: abi::PHYS_OFFSET + 0xFEC0_0000, gsi_base: 0, inputs: 0 };
        let max = (ioapic_read(&a, 1) >> 16) & 0xFF;
        for i in 0..=max {
            ioapic_write(&a, 0x10 + 2 * i, 1 << 16);
        }
    }
}

// ---------------------------------------------------------------------------
// Time: the TSC is the clock, the local APIC timer the alarm
//
// The kernel is tickless: nothing interrupts it at a fixed rate. Time is
// read from the TSC in nanoseconds, and the local APIC timer is armed in
// one-shot mode for the next moment something is due (a timeout, a sleep,
// or the end of a time slice when another task is waiting to run), or not
// at all (see `task::program_timer`). Both are calibrated against the PIT
// once at boot.
// ---------------------------------------------------------------------------

static LAPIC_BASE: KCell<u64> = KCell::new(0);
use hw::clock::TscSource;

const LAPIC_EOI: u64 = 0xB0;
const LAPIC_LVT_TIMER: u64 = 0x320;
const LAPIC_TIMER_INIT: u64 = 0x380;
const LAPIC_TIMER_CUR: u64 = 0x390;
const LAPIC_TIMER_DIV: u64 = 0x3E0;

fn lapic_write(reg: u64, v: u32) {
    unsafe { ((*LAPIC_BASE.get() + reg) as *mut u32).write_volatile(v) };
}
/// This CPU's local APIC ID.
pub fn lapic_id() -> u32 {
    lapic_read(0x20) >> 24
}

fn lapic_read(reg: u64) -> u32 {
    unsafe { ((*LAPIC_BASE.get() + reg) as *const u32).read_volatile() }
}

pub fn lapic_eoi() {
    lapic_write(LAPIC_EOI, 0);
}

/// Reset the machine the way that always works: an interrupt with no valid
/// IDT is a triple fault, and the CPU resets.
pub fn triple_fault() -> ! {
    let empty = DescPtr { limit: 0, base: 0 };
    unsafe { asm!("lidt [{}]", "int3", in(reg) &empty, options(noreturn)) }
}

pub fn rdtsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

struct Clock {
    tsc0: u64,
    tsc_hz: u64,
    /// Nanoseconds per TSC cycle, as a 32.32 fixed-point number.
    ns_per_tsc: u64,
    lapic_hz: u64,
    /// LAPIC timer counts per nanosecond, 32.32 fixed point.
    lapic_per_ns: u64,
    source: TscSource,
}

static CLOCK: KCell<Clock> =
    KCell::new(Clock { tsc0: 0, tsc_hz: 0, ns_per_tsc: 0, lapic_hz: 0, lapic_per_ns: 0, source: TscSource::Pit });

const NS: u64 = 1_000_000_000;

/// Nanoseconds since the clock was calibrated at boot.
#[inline]
pub fn now_ns() -> u64 {
    let c = CLOCK.get();
    ((rdtsc().wrapping_sub(c.tsc0) as u128 * c.ns_per_tsc as u128) >> 32) as u64
}

/// Raise the timer interrupt `ns` nanoseconds from now (at least one LAPIC
/// count, so a deadline already past fires at once). A delay too long for
/// the 32-bit counter fires early, and the kernel just arms it again.
pub fn timer_arm(ns: u64) {
    let counts = ((ns as u128 * CLOCK.get().lapic_per_ns as u128) >> 32) + 1;
    lapic_write(LAPIC_TIMER_INIT, counts.min(u32::MAX as u128) as u32);
}

fn timer_stop() {
    lapic_write(LAPIC_TIMER_INIT, 0);
}

/// The TSC frequency the CPU reports, if it does (see `hw::clock`).
fn tsc_hz_from_cpuid() -> Option<(u64, TscSource)> {
    use core::arch::x86_64::__cpuid;
    #[allow(unused_unsafe)]
    unsafe {
        let max = __cpuid(0).eax;
        let l15 = (max >= 0x15).then(|| __cpuid(0x15)).map(|r| [r.eax, r.ebx, r.ecx]);
        let l16 = (max >= 0x16).then(|| __cpuid(0x16).eax);
        hw::clock::tsc_hz_from_cpuid(l15, l16)
    }
}

/// Give up on the PIT after this many TSC cycles: 5 s at 1 GHz, 0.5 s at
/// 10 GHz, against the 50 ms the measurement needs. Some new machines have
/// no PIT (or a gated one), and its output bit then never rises.
const PIT_TIMEOUT_TSC: u64 = 5_000_000_000;

/// Measure the TSC against 50 ms of PIT channel 2, whose 1.193182 MHz input
/// is the same on every PC. Channel 2 is the one whose output can be read
/// back (port 0x61, bit 5), and its gate starts it (bit 0); the speaker
/// stays off (bit 1). None if the PIT doesn't count.
fn tsc_hz_from_pit() -> Option<u64> {
    const PIT_HZ: u64 = 1_193_182;
    const MS: u64 = 50;
    let count = PIT_HZ * MS / 1000;
    outb(0x61, inb(0x61) & !0x03); // gate low: hold channel 2
    outb(0x43, 0xB0); // channel 2, lo/hi byte, mode 0 (out goes high at 0)
    outb(0x42, count as u8);
    outb(0x42, (count >> 8) as u8);
    let t0 = rdtsc();
    outb(0x61, (inb(0x61) & !0x02) | 0x01); // gate high: count
    // In mode 0 the output is low until the count runs out. High at once
    // means no PIT is there (the port reads back 0xFF, or garbage).
    if inb(0x61) & 0x20 != 0 {
        outb(0x61, inb(0x61) & !0x03);
        return None;
    }
    let mut t1 = t0;
    let mut done = false;
    while t1 - t0 < PIT_TIMEOUT_TSC {
        if inb(0x61) & 0x20 != 0 {
            done = true;
            break;
        }
        t1 = rdtsc();
    }
    let t1 = rdtsc();
    outb(0x61, inb(0x61) & !0x03);
    let hz = (t1 - t0) * 1000 / MS;
    // Anything outside 100 MHz..20 GHz is not a TSC measured by a real PIT.
    (done && (100_000_000..=20_000_000_000).contains(&hz)).then_some(hz)
}

/// The ACPI PM timer counts at 3.579545 MHz on every machine that has one.
const PM_TIMER_HZ: u64 = 3_579_545;

/// Measure the TSC against 50 ms of the ACPI PM timer (its port and width
/// from the FADT). None if there is none, or it doesn't count.
fn tsc_hz_from_pm_timer() -> Option<u64> {
    let (port, wide) = crate::platform::acpi::fadt()?.pm_timer?;
    let mask: u32 = if wide { u32::MAX } else { 0xFF_FFFF };
    let read = || {
        let v: u32;
        unsafe { asm!("in eax, dx", in("dx") port, out("eax") v, options(nomem, nostack)) };
        v & mask
    };
    let ticks = (PM_TIMER_HZ * 50 / 1000) as u32;
    let p0 = read();
    let t0 = rdtsc();
    loop {
        let elapsed = read().wrapping_sub(p0) & mask;
        let t1 = rdtsc();
        if elapsed >= ticks {
            let hz = ((t1 - t0) as u128 * PM_TIMER_HZ as u128 / elapsed as u128) as u64;
            return (100_000_000..=20_000_000_000).contains(&hz).then_some(hz);
        }
        if t1 - t0 > PIT_TIMEOUT_TSC {
            return None;
        }
    }
}

/// Find the TSC's frequency (see `TscSource`), then measure the LAPIC timer
/// (divided by 16) against 10 ms of TSC.
fn init_timer() {
    let (tsc_hz, source) = match tsc_hz_from_cpuid() {
        Some(v) => v,
        // The PIT before the PM timer, as Linux does (and so that QEMU,
        // which has both, tests both: the PIT normally, the PM timer in the
        // boot scenario without a PIT).
        None => match tsc_hz_from_pit() {
            Some(hz) => (hz, TscSource::Pit),
            None => match tsc_hz_from_pm_timer() {
                Some(hz) => (hz, TscSource::PmTimer),
                None => panic!(
                    "cannot find the TSC frequency: the CPU doesn't report it (CPUID 0x15/0x16), \
                     the PIT doesn't count and there is no ACPI PM timer"
                ),
            },
        },
    };

    lapic_write(LAPIC_TIMER_DIV, 0x3); // divide by 16
    lapic_write(LAPIC_TIMER_INIT, u32::MAX);
    let t0 = rdtsc();
    let window = tsc_hz / 100;
    while rdtsc() - t0 < window {}
    let lapic = u32::MAX - lapic_read(LAPIC_TIMER_CUR);
    let t1 = rdtsc();
    timer_stop();

    let c = CLOCK.get();
    c.tsc_hz = tsc_hz;
    c.source = source;
    c.lapic_hz = (lapic as u128 * tsc_hz as u128 / (t1 - t0) as u128) as u64;
    if c.lapic_hz == 0 {
        panic!("the LAPIC timer doesn't count");
    }
    c.ns_per_tsc = ((NS as u128) << 32).div_ceil(c.tsc_hz as u128) as u64;
    c.lapic_per_ns = (((c.lapic_hz as u128) << 32) / NS as u128) as u64;
    c.tsc0 = rdtsc();
    lapic_write(LAPIC_LVT_TIMER, TIMER_VECTOR as u32); // one-shot, unmasked
}

pub fn tsc_hz() -> u64 {
    CLOCK.get().tsc_hz
}

// ---------------------------------------------------------------------------
// The CMOS real-time clock, read once at boot for the time service
// ---------------------------------------------------------------------------

/// What the RTC said (seconds since 1970) and `now_ns` when it said it;
/// (0, 0) if there is no clock or it made no sense.
static WALL: KCell<(i64, u64)> = KCell::new((0, 0));

fn cmos(reg: u8) -> u8 {
    outb(0x70, reg);
    inb(0x71)
}

/// Wait for the RTC to finish updating its registers (it does once a
/// second, for under 2 ms); false if it never does (no clock reads 0xFF).
fn rtc_settled() -> bool {
    let start = now_ns();
    while cmos(calendar::RTC_STATUS_A) & calendar::RTC_UPDATING != 0 {
        if now_ns() - start > 10_000_000 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Read the date twice, until both reads agree, so an update between
/// registers can't give a time that never was.
fn init_rtc() {
    for _ in 0..5 {
        if !rtc_settled() {
            return;
        }
        let a = calendar::RTC_REGS.map(cmos);
        if !rtc_settled() {
            return;
        }
        if a == calendar::RTC_REGS.map(cmos) {
            if let Some(secs) = calendar::rtc_secs(a, cmos(calendar::RTC_STATUS_B)) {
                *WALL.get() = (secs, now_ns().max(1));
            }
            return;
        }
    }
}

/// The RTC's reading at boot: (seconds since 1970, `now_ns` then), or
/// (0, 0) without one.
pub fn wall() -> (i64, u64) {
    *WALL.get()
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

/// Where the kernel finds user address `va` of the current task: right
/// there, with the task's page tables loaded.
#[inline(always)]
pub fn user_addr(va: u64) -> u64 {
    va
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
    kinfo!(
        "kiln: NX {}, SMEP {}, SMAP {}, kernel write protection on",
        on(nx_enabled()),
        on(smep),
        on(smap)
    );
}

/// IA32_PAT: the memory type each PWT/PCD/PAT combination in a page-table
/// entry selects. kiln uses entry 1 (PWT set, PCD and PAT clear) for
/// write-combining instead of the power-on write-through, for the
/// framebuffer: on a real GPU, write-through VRAM is uncached and slow.
const IA32_PAT: u32 = 0x277;
const PAT_WC: u64 = 0x01;

fn init_pat() {
    let pat = (rdmsr(IA32_PAT) & !(0xFF << 8)) | (PAT_WC << 8);
    // Nothing is mapped with PWT yet, but the SDM asks for a cache flush
    // whenever the PAT changes.
    unsafe { asm!("wbinvd", options(nostack)) };
    wrmsr(IA32_PAT, pat);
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

// ---------------------------------------------------------------------------
// Randomness, for load addresses
// ---------------------------------------------------------------------------

static RNG: KCell<u64> = KCell::new(0);
static HAS_RDRAND: KCell<bool> = KCell::new(false);

fn rdrand() -> Option<u64> {
    let (v, ok): (u64, u8);
    unsafe { asm!("rdrand {}", "setc {}", out(reg) v, out(reg_byte) ok, options(nomem, nostack)) };
    (ok != 0).then_some(v)
}

/// Use RDRAND if the CPU has it. Without it the numbers come from the TSC
/// alone: they differ from boot to boot and load to load, but someone who
/// can time the boot closely could narrow them down.
fn init_random() {
    #[allow(unused_unsafe)]
    let ecx = unsafe { core::arch::x86_64::__cpuid(1).ecx };
    *HAS_RDRAND.get() = ecx & (1 << 30) != 0 && rdrand().is_some();
    *RNG.get() = rdtsc();
    let source = if *HAS_RDRAND.get() { "RDRAND" } else { "the TSC (no RDRAND on this CPU)" };
    kinfo!("kiln: task load addresses are random, from {}", source);
}

/// A random 64-bit number.
pub fn random() -> u64 {
    if *HAS_RDRAND.get() {
        for _ in 0..10 {
            if let Some(v) = rdrand() {
                return v;
            }
        }
    }
    // splitmix64, with the TSC stirred in on every call.
    let s = RNG.get();
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15).wrapping_add(rdtsc().rotate_left(29));
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn init() {
    init_protection();
    fpu::init();
    init_pat();
    init_random();
    init_gdt();
    init_idt();
    init_syscall();
    init_apic();
    init_pic();
    init_timer();
    init_rtc();
    let c = CLOCK.get();
    kinfo!(
        "kiln: GDT/TSS/IDT loaded, syscall/sysret on, device IRQs through {}",
        if ioapic_mode() { "the I/O APIC" } else { "the 8259 PIC (no ACPI MADT)" }
    );
    let source = match c.source {
        TscSource::Cpuid15 => "from CPUID 0x15",
        TscSource::Cpuid16 => "from CPUID 0x15/0x16 (base frequency)",
        TscSource::Pit => "measured against the PIT",
        TscSource::PmTimer => "measured against the ACPI PM timer",
    };
    kinfo!(
        "kiln: tickless: TSC {} MHz ({}), LAPIC timer {} kHz (one-shot)",
        c.tsc_hz / 1_000_000,
        source,
        c.lapic_hz / 1000
    );
}
