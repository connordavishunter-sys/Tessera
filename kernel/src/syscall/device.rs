//! Calls for drivers: power, PCI, DMA, interrupts, the serial port and
//! the framebuffer.

use super::*;

pub(super) fn power(op: u64) -> u64 {
    if !task::k().tasks[task::me()].driver {
        return E_PERM;
    }
    match op {
        POWER_RESET => arch::power::reset(),
        POWER_OFF => arch::power::power_off(),
        _ => E_INVAL,
    }
}

/// Anyone may list the PCI devices.
pub(super) fn pci_info(index: u64, uptr: u64) -> u64 {
    match crate::platform::pci::info(index as usize) {
        Some(i) => {
            if write_user(uptr, i) { 0 } else { E_FAULT }
        }
        None => E_INVAL,
    }
}

/// The rest of the PCI calls are for PCI tasks only.
pub(super) fn pci_call(f: impl FnOnce(usize) -> u64) -> u64 {
    let cur = task::me();
    if !task::k().tasks[cur].pci {
        return E_PERM;
    }
    f(cur)
}

pub(super) fn pci_msi(cur: usize, index: usize, h: u64) -> u64 {
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    crate::platform::pci::msi(cur, index, hd.object)
}

pub(super) fn dma_alloc(cur: usize, pages: u64, uptr: u64) -> u64 {
    // Check the destination first, so a bad pointer doesn't leak pages.
    if !mm::user_range_ok(cur_pml4(), uptr, size_of::<hw::pci::DmaBuf>() as u64, true) {
        return E_FAULT;
    }
    match crate::platform::pci::dma_alloc(cur, pages) {
        Ok(b) => {
            if write_user(uptr, b) { 0 } else { E_FAULT }
        }
        Err(e) => e,
    }
}

/// Hand the serial port over from the kernel's log (see `SYS_KLOG_SERIAL`).
pub(super) fn klog_serial(h: u64) -> u64 {
    let k = task::k();
    let cur = task::me();
    if !k.tasks[cur].driver {
        return E_PERM;
    }
    if !crate::platform::serial::present() {
        return E_INVAL; // no UART: nothing to hand over
    }
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    k.irq_ep[KLOG_IRQ as usize] = Some(hd.object);
    crate::platform::serial::log_end()
}

/// Bind IRQ `irq` to the endpoint behind owner handle `h`: it then arrives
/// there as a message with badge `IRQ_BADGE | irq`. Drivers only, and the
/// ACPI task for the SCI (level triggered: see `irq_done`).
pub(super) fn irq_register(irq: u64, h: u64) -> u64 {
    let k = task::k();
    let cur = task::me();
    let sci = crate::platform::acpi::fadt().map(|f| f.sci_irq as u64);
    let is_sci = k.tasks[cur].acpi && sci == Some(irq);
    if !k.tasks[cur].driver && !is_sci {
        return E_PERM;
    }
    if irq == 0 || irq == 2 || irq >= 16 {
        return E_INVAL;
    }
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    let routed = if is_sci { crate::arch::sci_enable(irq as u8) } else { crate::arch::irq_enable(irq as u8) };
    if !routed {
        return E_INVAL; // not routable (or level triggered, other than the SCI)
    }
    k.irq_ep[irq as usize] = Some(hd.object);
    0
}

/// The task that owns IRQ `irq`'s endpoint has dealt with it: unmask the
/// line if it is level triggered (the kernel masked it when it fired).
pub(super) fn irq_done(irq: u64) -> u64 {
    let k = task::k();
    if irq >= 16 {
        return E_INVAL;
    }
    match k.irq_ep[irq as usize] {
        Some(ep) if cap::endpoint(ep as usize).owner == task::me() => {
            if crate::arch::irq_is_level(irq as u8) {
                crate::arch::irq_unmask(irq as u8);
            }
            0
        }
        _ => E_PERM,
    }
}

/// Map the GOP framebuffer into the calling driver's address space.
pub(super) fn map_framebuffer(uptr: u64) -> u64 {
    let k = task::k();
    let cur = task::me();
    if !k.tasks[cur].driver {
        return E_PERM;
    }
    let Some(fb) = k.fb else { return E_INVAL };
    let pml4 = k.tasks[cur].pml4;
    // The framebuffer may start part-way into a page and may be anywhere in
    // physical memory (a GPU's BAR is often far above 4 GiB): it is mapped
    // page by page, write-combining, never through the direct map.
    let offset = fb.phys % PAGE;
    let base = fb.phys - offset;
    let pages = (offset + fb.size).div_ceil(PAGE);
    if pages > mm::FB_MAX_PAGES {
        return E_INVAL;
    }
    for i in 0..pages {
        let va = mm::FB_VADDR + i * PAGE;
        if mm::lookup(pml4, va).is_none()
            && !mm::map(pml4, va, base + i * PAGE, PTE_U | PTE_W | PTE_WC | PTE_DEVICE | mm::nx())
        {
            return E_INVAL;
        }
    }
    // The screen is the console's now; the kernel log goes back on it only
    // if the kernel panics.
    crate::platform::fbcon::release();
    let m = FbMapping {
        vaddr: mm::FB_VADDR + offset,
        width: fb.width as u64,
        height: fb.height as u64,
        stride: fb.stride as u64,
        format: fb.format as u64,
    };
    if write_user(uptr, m) { 0 } else { E_FAULT }
}
