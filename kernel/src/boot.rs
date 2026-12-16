//! The boot manifest: the tasks the kernel starts itself, and the handles
//! each one starts with.
//!
//! This table is the one place a boot task is described. A task's number
//! is its place in the table (from 1), and its endpoint, if it has a
//! protocol, is the next boot endpoint; nothing else names either. Tasks
//! reach each other only through the handles listed here, which they find
//! by name (`handle_find`), never by slot: a task's handles fill its slots
//! from 1 in the order given.
//!
//! The drivers and servers are here, and init, which starts the rest (glaze
//! among them) from `/etc/init`. A task kiln.kconfig turns off (or one for
//! a device user mode has none of) isn't loaded: calls to its endpoint get
//! `E_DEAD`, and handles to it are still given.

use abi::*;

/// One boot task.
pub struct BootTask {
    /// Its name (as `ps` shows it) and the program it runs
    /// (`\kiln\<program>.kx`).
    pub name: &'static str,
    pub program: &'static str,
    /// The protocol of its endpoint, if it serves one.
    pub protocol: Option<&'static Protocol>,
    /// Whether it is loaded.
    pub on: bool,
    /// A driver: gets I/O ports, IRQs and the framebuffer.
    pub driver: bool,
    /// May claim PCI devices, map their BARs, get their MSI and allocate
    /// DMA memory.
    pub pci: bool,
    /// May map firmware memory, use most I/O ports, reach any PCI
    /// function's configuration space and take the SCI.
    pub acpi: bool,
    /// May spawn tasks.
    pub spawn: bool,
    /// Which line of the boot log announces it (1 or 2): the log must fit a
    /// small screen. Tasks are loaded line by line.
    pub line: u8,
    pub handles: &'static [Give],
}

/// One handle a boot task starts with.
pub struct Give {
    /// What the task finds it by (`handle_name`, at most 8 bytes).
    pub name: &'static str,
    /// `SELF`: the owner handle of the task's own endpoint. Otherwise a
    /// boot task's name: a client handle to its endpoint.
    pub to: &'static str,
    /// The client handle's rights and badge (an owner handle always gets
    /// `R_RECV | R_MINT`).
    pub rights: u64,
    pub badge: u64,
}

/// `Give::to` for a task's own endpoint.
pub const SELF: &str = "self";

const fn me() -> Give {
    Give { name: "self", to: SELF, rights: R_RECV | R_MINT, badge: 0 }
}

/// A client handle called `name` to boot task `to`'s endpoint.
const fn to(name: &'static str, to: &'static str, rights: u64, badge: u64) -> Give {
    Give { name, to, rights, badge }
}

/// Write-only console access for a server, badged with its name.
const fn console(badge: &str) -> Give {
    to("console", "console", R_CALL, name_badge(badge))
}

/// A shell handle: what glaze gets, held by init under `@<name>` with
/// `R_GRANT`, so it can pass it on (narrowed to the rights `/etc/init`
/// names).
const fn shell(name: &'static str, to: &'static str, rights: u64, badge: u64) -> Give {
    Give { name, to, rights: rights | R_GRANT, badge }
}

const GLAZE: u64 = BADGE_GLAZE;
const ROOT: u64 = fs::ROOT as u64;

/// Whether the drivers for PCI and ACPI devices run: only on a real (or
/// emulated) machine. User mode (arch/um) has none of those devices.
const HW: bool = crate::arch::BARE_METAL;

use abi::config as c;

pub const BOOT: &[BootTask] = &[
    // The console: a driver (the framebuffer, the PS/2 keyboard).
    BootTask {
        name: "console",
        program: "console",
        protocol: Some(&proto::console::PROTOCOL),
        on: true,
        driver: true,
        pci: false,
        acpi: false,
        spawn: false,
        line: 1,
        handles: &[me()],
    },
    // The edu driver owns its endpoint (its MSI arrives there).
    BootTask {
        name: "edu",
        program: "edu",
        protocol: Some(&proto::edu::PROTOCOL),
        on: HW && c::PROG_EDU,
        driver: false,
        pci: true,
        acpi: false,
        spawn: false,
        line: 1,
        handles: &[me()],
    },
    // The USB driver owns its endpoint (MSI arrives there), may write to
    // the console and type into it, and feeds the input server.
    BootTask {
        name: "xhci",
        program: "xhci",
        protocol: Some(&proto::usb::PROTOCOL),
        on: HW && c::PROG_XHCI,
        driver: false,
        pci: true,
        acpi: false,
        spawn: false,
        line: 1,
        handles: &[
            me(),
            to("console", "console", R_CALL | proto::console::R_INPUT, BADGE_USB),
            to("input", "input", R_CALL | proto::input::R_FEED, BADGE_USB),
        ],
    },
    // The ACPI server owns its endpoint (the SCI arrives there) and may
    // write to the console.
    BootTask {
        name: "acpi",
        program: "acpi",
        protocol: Some(&proto::acpi::PROTOCOL),
        on: HW && c::PROG_ACPI,
        driver: false,
        pci: false,
        acpi: true,
        spawn: false,
        line: 1,
        handles: &[me(), console("acpi")],
    },
    // The file system: a ramdisk holding the bytes (it owns its endpoint
    // and nothing else), and the fs server, which keeps its log there,
    // may read and write it, and write to the console.
    BootTask {
        name: "ramdisk",
        program: "ramdisk",
        protocol: Some(&proto::block::PROTOCOL),
        on: true,
        driver: false,
        pci: false,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[me()],
    },
    BootTask {
        name: "fs",
        program: "fs",
        protocol: Some(&proto::fs::PROTOCOL),
        on: true,
        driver: false,
        pci: false,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[me(), to("block", "ramdisk", R_CALL | proto::block::R_WRITE, BADGE_FS), console("fs")],
    },
    // The NVMe driver owns its endpoint (its interrupt arrives there) and
    // may write to the console.
    BootTask {
        name: "nvme",
        program: "nvme",
        protocol: Some(&proto::disk::PROTOCOL),
        on: HW && c::PROG_NVME,
        driver: false,
        pci: true,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[me(), console("nvme")],
    },
    // The name server owns its endpoint and may write to the console.
    BootTask {
        name: "names",
        program: "names",
        protocol: Some(&proto::names::PROTOCOL),
        on: true,
        driver: false,
        pci: false,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[me(), console("names")],
    },
    // init starts the services the initial ramdisk lists, glaze among them,
    // so it may spawn tasks (and let what it starts spawn). Its console and
    // name server handles carry GRANT, so it can hand them on (narrowed
    // first), and it may register names. It reads programs from the root
    // directory, and from the disk volume's, read-only.
    //
    // glaze, the operator's shell, is not a boot task: init starts it (and
    // the servers only it talks to), with the shell handles init holds for
    // the purpose. Its console handle lets it reboot and power off, and
    // trace the servers.
    BootTask {
        name: "init",
        program: "init",
        protocol: None,
        on: true,
        driver: false,
        pci: false,
        acpi: false,
        spawn: true,
        line: 2,
        handles: &[
            to("console", "console", R_CALL | R_GRANT, BADGE_INIT),
            to("names", "names", R_CALL | R_GRANT | proto::names::R_REGISTER, BADGE_INIT),
            to("fs", "fs", R_CALL | R_GRANT, ROOT),
            shell("@console", "console", R_CALL | R_TRACE | proto::console::R_POWER, GLAZE),
            // glaze may run the edu self-test, ask the USB driver what it
            // found, and ask the ACPI server for its report and to power off.
            shell("@edu", "edu", R_CALL | R_TRACE, GLAZE),
            shell("@usb", "xhci", R_CALL | R_TRACE, GLAZE),
            shell("@acpi", "acpi", R_CALL | R_TRACE | proto::acpi::R_POWER, GLAZE),
            // The root directory (its badge is the root's inode number), and
            // the ramdisk, which glaze may read but not write.
            shell("@fs", "fs", R_CALL | R_TRACE | proto::fs::R_WRITE, ROOT),
            shell("@block", "ramdisk", R_CALL | R_TRACE, GLAZE),
            // glaze may read the disks through their drivers.
            shell("@disk", "nvme", R_CALL | R_TRACE, GLAZE),
            shell("@names", "names", R_CALL | R_TRACE | proto::names::R_REGISTER, GLAZE),
            // The disk volume's root directory, shown as /disk.
            shell("@diskfs", "diskfs", R_CALL | R_TRACE | proto::fs::R_WRITE, ROOT),
            shell("@rng", "rng", R_CALL | R_TRACE, GLAZE),
            shell("@vblk", "vblk", R_CALL | R_TRACE, GLAZE),
            // glaze may use the network, and pass it on (to fetch).
            shell("@net", "net", R_CALL | R_TRACE, GLAZE),
            // glaze may subscribe to input (and so see every key typed).
            shell("@input", "input", R_CALL | R_TRACE, GLAZE),
            shell("@display", "display", R_CALL | R_TRACE | proto::display::R_SHOW, GLAZE),
            to("diskfs", "diskfs", R_CALL, ROOT),
        ],
    },
    // The disk fs: the fs program again, with its volume on the kiln
    // partition of either disk (it may write only that: the right is for
    // the PART labels, and the drivers write nowhere else).
    BootTask {
        name: "diskfs",
        program: "fs",
        protocol: Some(&proto::fs::PROTOCOL),
        on: HW && (c::PROG_NVME || c::PROG_VBLK),
        driver: false,
        pci: false,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[
            me(),
            to("nvme", "nvme", R_CALL | proto::disk::R_WRITE, BADGE_DISKFS),
            console("diskfs"),
            to("vblk", "vblk", R_CALL | proto::disk::R_WRITE, BADGE_DISKFS),
        ],
    },
    // The virtio entropy driver owns its endpoint (its interrupt arrives
    // there).
    BootTask {
        name: "rng",
        program: "rng",
        protocol: Some(&proto::rng::PROTOCOL),
        on: HW && c::PROG_RNG,
        driver: false,
        pci: true,
        acpi: false,
        spawn: false,
        line: 1,
        handles: &[me()],
    },
    // The virtio block driver: as the NVMe driver.
    BootTask {
        name: "vblk",
        program: "vblk",
        protocol: Some(&proto::disk::PROTOCOL),
        on: HW && c::PROG_VBLK,
        driver: false,
        pci: true,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[me(), console("vblk")],
    },
    // The network server: a driver for a virtio network card (it owns its
    // endpoint, where the card's interrupt arrives) and IPv4 over it; it
    // may write to the console.
    BootTask {
        name: "net",
        program: "net",
        protocol: Some(&proto::net::PROTOCOL),
        on: HW && c::PROG_NET,
        driver: false,
        pci: true,
        acpi: false,
        spawn: false,
        line: 1,
        handles: &[me(), console("net")],
    },
    // The input server: the input drivers feed it, subscribers (a display
    // server, glaze) read from it. It owns its endpoint and may write to
    // the console.
    BootTask {
        name: "input",
        program: "input",
        protocol: Some(&proto::input::PROTOCOL),
        on: true,
        driver: false,
        pci: false,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[me(), console("input")],
    },
    // The display server: a driver for the framebuffer, which it takes from
    // the console (and gives back) with SCREEN; it subscribes to the input
    // server for the pointer.
    BootTask {
        name: "display",
        program: "display",
        protocol: Some(&proto::display::PROTOCOL),
        on: true,
        driver: true,
        pci: false,
        acpi: false,
        spawn: false,
        line: 2,
        handles: &[
            me(),
            to("console", "console", R_CALL | proto::console::R_SCREEN, name_badge("display")),
            to("input", "input", R_CALL, name_badge("display")),
        ],
    },
];

/// How many boot tasks there are: they are tasks 1 to `BOOT_TASKS`.
pub const BOOT_TASKS: usize = BOOT.len();

/// How many boot endpoints there are: one per boot task with a protocol.
pub const BOOT_EPS: usize = {
    let (mut n, mut i) = (0, 0);
    while i < BOOT.len() {
        n += BOOT[i].protocol.is_some() as usize;
        i += 1;
    }
    n
};

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The boot task called `name`: its task number.
pub const fn tid(name: &str) -> Option<usize> {
    let mut i = 0;
    while i < BOOT.len() {
        if same(BOOT[i].name, name) {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// The endpoint of boot task `tid`, if it has one: boot tasks with a
/// protocol take the boot endpoints in order.
pub const fn endpoint(tid: usize) -> Option<usize> {
    if tid == 0 || tid > BOOT.len() || BOOT[tid - 1].protocol.is_none() {
        return None;
    }
    let (mut n, mut i) = (0, 0);
    while i < tid - 1 {
        n += BOOT[i].protocol.is_some() as usize;
        i += 1;
    }
    Some(n)
}

/// The boot task whose endpoint is boot endpoint `ep`.
pub const fn owner(ep: usize) -> usize {
    let mut tid = 1;
    while tid <= BOOT.len() {
        if let Some(e) = endpoint(tid) {
            if e == ep {
                return tid;
            }
        }
        tid += 1;
    }
    panic!("no boot task owns this endpoint")
}

// The manifest is checked as the kernel is built: names are unique and
// short enough, handles point at boot tasks that have an endpoint, and no
// task has more handles than fit.
const _: () = {
    let mut i = 0;
    while i < BOOT.len() {
        let t = &BOOT[i];
        assert!(t.name.len() < 16, "a boot task's name is at most 15 bytes");
        assert!(t.handles.len() < MAX_HANDLES, "too many handles for one task");
        let mut j = i + 1;
        while j < BOOT.len() {
            assert!(!same(t.name, BOOT[j].name), "two boot tasks have the same name");
            j += 1;
        }
        let mut h = 0;
        while h < t.handles.len() {
            let g = &t.handles[h];
            assert!(g.name.len() <= HANDLE_NAME_MAX, "a handle name is at most 8 bytes");
            if same(g.to, SELF) {
                assert!(t.protocol.is_some(), "'self' for a task without an endpoint");
            } else {
                match tid(g.to) {
                    Some(n) => assert!(BOOT[n - 1].protocol.is_some(), "a handle to a task without an endpoint"),
                    None => panic!("a handle to a task that isn't in the manifest"),
                }
            }
            let mut k = h + 1;
            while k < t.handles.len() {
                assert!(!same(g.name, t.handles[k].name), "two handles of one task have the same name");
                k += 1;
            }
            h += 1;
        }
        i += 1;
    }
};
