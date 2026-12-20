# kiln: a tiny x86_64 microkernel, with the glaze shell, written in Rust

kiln boots through UEFI from its own Rust loader. The kernel only does address
spaces, scheduling, IPC and interrupt delivery. The console driver, the
glaze shell, the filter servers that glaze chains into pipelines, a
WebAssembly runtime, a log-structured file system, a name server, init and
the drivers (USB keyboards and pointers, ACPI, NVMe and virtio disks on a shared
disk-driver library, a virtio entropy driver, the virtio ones on a shared
virtio library), a network server (a virtio network card, and DHCP, DNS
and TCP over it with smoltcp), an input server and a time service are ordinary user-mode
tasks that talk over message passing. The kernel starts only the drivers,
the servers and init. init starts the rest from the file system: glaze,
ping, the filters, the wasm runtime and the time service come from the initial ramdisk the
loader reads, each with the handles `/etc/init` gives it, and the kernel
restarts them if they crash; a program in `/disk/bin` takes the place of the
ramdisk's. glaze spawns more programs at run time, from the
ramdisk or from `/disk`, a volume on a disk's kiln partition that survives
a reboot. The disk drivers write that partition and nothing else.

```
kiln - a tiny x86_64 microkernel (UEFI), shell: glaze
kiln> ps
 TID  NAME        STATE           CPU%  PAGES    MEM  LIMIT  RESTARTS  PRIV  BASE
   0  idle        ready           91.0      0      0      -         0  ----  0x0
   1  console     recv-blocked     8.0     57     57      -         0  d---  0x7b9c5000
   2  edu         recv-blocked     0.0     21     21      -         0  -p--  0x5455000
   ...
   5  ramdisk     recv-blocked     0.0     19   3091      -         0  ----  0x5f852000
   6  fs          recv-blocked     0.1    273    273      -         0  ----  0x6d718000
   ...
   9  init        sleeping         0.3   1056   1056      -         0  ---s  0x3c0c5000
  10  diskfs      recv-blocked     0.0    273    289      -         0  ----  0x505b4000
   ...
  14  display     recv-blocked     0.0     29   1029      -         0  d---  0x55a52000
  15  ping        recv-blocked     0.0     21     21  16384         0  ----  0x6c412000
  16  upper       recv-blocked     0.0     22     22  16384         0  ----  0xd397000
   ...
  20  wasm        recv-blocked     0.0    179    179  16384         0  ----  0x57a8000
  21  shout       recv-blocked     0.0     22     22  16384         0  ----  0x2b173000
  22  time        recv-blocked     0.0     23     23  16384         0  ----  0x1fd2e000
  23  glaze       running          0.0     74     74  65536         0  ---s  0x2e846000
kiln> ps | grep ping | upper
  15  PING        RECV-BLOCKED     0.0     21     21  16384         0  ----  0X6C412000
kiln> rng 8
rng: 8 bytes: 3f 9a 07 c2 51 e8 6d 14
kiln> net resolve example.com
example.com: 172.66.147.243
kiln> tpkg install fetch
tpkg: installed fetch 1.0 (1 file, 1060828 bytes)
kiln> run +net fetch -q https://example.com/
fetch: https://example.com/ 200 OK, 577 bytes over TLS in 90 ms
kiln> time
Sunday 13 December 2026 AD, 20:51:07 UTC (1797195067, from the CMOS clock)
kiln> time set 500 BC
time: set to Tuesday 1 January 500 BC, 00:00:00 UTC (-77914137600)
kiln> time 9223372036854775807
9223372036854775807: Sunday 4 December 292277026596 AD, 15:30:07 UTC
kiln> wasm run fib 25
wasm: main returned 75025 (2792027 instructions)
kiln> wasm run traps.oob
wasm: oob: trap: out-of-bounds memory access (E_TRAP)
kiln> crash
reading kernel memory at 0xffffffff80000000 from user mode...
[glaze restarted by the kernel, restart #1]
kiln>
```

## Build and run (Linux)

You need:

- [rustup](https://rustup.rs). Stable Rust is enough. `rust-toolchain.toml`
  installs the `x86_64-unknown-none` (the kernel) and `x86_64-unknown-uefi`
  (the loader) targets on first build. The user programs are built for
  `x86_64-unknown-linux-gnu` without `std`, so the host must be x86_64 Linux.
- clang and llvm-ar, which build uACPI (C) into the ACPI server, and
  iasl (ACPICA), which `make test` uses to compile its test SSDT.
- QEMU and OVMF (UEFI firmware for QEMU):
  - Debian/Ubuntu: `sudo apt install qemu-system-x86 ovmf clang llvm acpica-tools`
  - Fedora: `sudo dnf install qemu-system-x86 edk2-ovmf clang llvm acpica-tools`
  - Arch: `sudo pacman -S qemu-full edk2-ovmf clang llvm acpica`

```bash
make            # builds the ESP in build/esp: the loader, kernel and boot programs
make run        # QEMU window (framebuffer, PS/2 and USB keyboards, USB tablet), serial log here
                # the GUI: with DESKTOP_AT_BOOT (make config) init starts the desktop;
                # or in glaze, `display on`, then
                # `start -s +display +fs +time +acpi +diskfs shell` (the desktop:
                # icons, the taskbar and the start menu, which starts the apps:
                # Terminal is glaze in a window, Editor edits text files in your
                # documents, Files browses them; installed packages add theirs)
make serve-packages # the package server, for tpkg in make run's kiln (another terminal):
                # then in glaze `tpkg list`, `tpkg install widgets` (or demo,
                # fonts, fetch), `tpkg remove widgets`; packages go to /disk
make run-serial # headless, glaze runs in your terminal (quit: Ctrl-A then X)
                # both give QEMU a virtio disk, build/disk.img, made once and kept:
                # /disk lives there (rm it for a fresh one; DISK=... for another)
make config     # the build options, in a menu in the terminal
make xconfig    # the same in a window, with buttons that build, run and test
```

### Run as a Linux process (user mode)

kiln also builds as an ordinary Linux program, like Linux's own
`arch/um`: no QEMU, no firmware, and no root. It needs an x86_64 Linux
host with kernel 5.11 or later (for syscall user dispatch).

```bash
make um         # builds build/um/kiln, with the programs and the initial ramdisk beside it
make run-um     # glaze runs in your terminal (quit: Ctrl-A then X, or poweroff)
make um-test    # the user-mode tests, and the tests it shares with make test
```

`build/um/kiln` takes `--boot DIR` (the programs, by default `build/um`),
`-m SIZE` (memory, e.g. `-m 256M`) and `--any-cpu` (by default it keeps
itself and its tasks on one CPU, which makes IPC about seven times
faster).

How it works: physical memory is a memfd. Each address space is a Linux
process (the same binary, run as `kiln --um-task`) that maps its pages
from the memfd, and runs the unchanged x86_64 user programs (each of a
task's threads is a process of its own, mapping the same memory). Their
`syscall` instructions reach the kernel through syscall user dispatch
(as SIGSYS); faults arrive as signals with the x86 vector and error code;
`in` and `out` fault and are emulated, with the same port permissions as
the TSS bitmap. The kernel is the parent process: the same scheduler,
IPC, memory objects and restarts, on its own kernel stacks. The timer is
the timeout of its wait for the next event.

What user mode leaves out: PCI, USB, NVMe, ACPI and the framebuffer, so
the drivers for them are not started and there is no `/disk`. The console
is the 16550 on the terminal, and the time service reads the host's clock.

### Configuration

`kiln.kconfig` declares the build options, in a small dialect of Linux's
Kconfig: menus, `bool`, `int` (with a `range`) and `string` options, a
`choice` of one of several, `default`, `depends on` (`!`, `&&`, `||`,
`SYM = value`) and `help`. The choices are saved in `.config`, which is not
in git. Two front ends edit it, and both use the same core
(`tools/config/src/lib.rs`), which parses the file, applies dependencies and
choices, and reads and writes `.config`:

- `make config`: a terminal menu that uses only std. The terminal goes raw
  through `stty` and the drawing is ANSI escapes. Keys: arrows (or hjkl) to
  move, Enter to open a menu or change an option, Space to toggle, `y` or
  `n` to set, `d` for the default, `?` for help, `s` to save, `q` to quit
  (it asks before throwing away changes).
- `make xconfig`: a window (egui, `tools/xconfig`). The menus are on the
  left, the options in the middle and the selected option's help on the
  right. Changed options are bold, each with a button that puts back its
  default. Save, Revert and Defaults are along the top. The build bar runs
  `make`, `make run`, `make run-serial`, `make test`, `make kx-test` or
  `make clean`, saving first, and shows their output as it comes, with a
  Stop button. `xconfig --open "Programs"` starts on a menu.

`make defconfig` resets every option to its default. Every `make` first
brings `.config` up to date with `kiln.kconfig`. A new option gets its
default, and a line that names no option, or a value that doesn't fit, is
dropped with a warning. `.config` is rewritten only when its content
changes, so nothing rebuilds for nothing. The tools also run outside make:
`target/release/kconfig show` prints every value, `diff` the
ones that aren't defaults, and `check` validates.

The options reach the build two ways. The Makefile includes `.config`
(`KILN_NAME=value` lines). abi's build script turns it into constants in
`abi::config` (`abi::config::RAMDISK_MIB`, `PROG_WASM`...), which the kernel
and the programs use:

| Menu | Options |
| --- | --- |
| Running in QEMU | guest memory, KVM, the CPU model (the accelerator's default, `max`, or one you name), `make run` without a window |
| Programs | which optional boot programs are on the ESP and started (edu, xhci, acpi, nvme, rng, vblk, net; the disk fs comes with either disk driver); wasm and hello in the initial ramdisk (glaze, ping, filter and time always are) |
| File system | the ramdisk's size (2 to 16 MiB, 12 by default, with the initial ramdisk image made to match) and the volume's block cache (8 to 256 blocks) |
| Kernel | the scheduler's time slice, the IPC trace ring's size, and the kernel log: quiet (only problems), normal, or verbose (also every call refused for lack of a right) |
| Kernel, Limits | the tables: task slots (64 by default), endpoints (128), handle slots per task (64), memory objects (256); the largest program (4 MiB); and the memory a spawned task gets unless its spawner asks for less (64 MiB) |

The kernel starts only the boot programs the configuration keeps, and
doesn't look for the others on the ESP, so calls to their endpoints get
E_DEAD. Without wasm in the initial ramdisk, init says it can't read
`/bin/wasm.kx` and glaze has no handle to it (`wasm run` gets E_BADHANDLE).
`KVM=1` or `MEMORY=...` on the command line still override the
configuration for one run. The tests expect the defaults: `make test`
prints which options differ before it starts, and runs anyway.

### Run in Bochs

Bochs is slower than QEMU (no KVM, about 100 million instructions a
second), but a run repeats exactly: two boots print the same bytes, with
the same load addresses and the same timings, which makes it useful for
debugging something that happens only sometimes. `tools/bochs.py` boots
the ESP with Bochs's own OVMF build (`fw_cfg`):

```bash
make bochs        # glaze in this terminal (Ctrl-] quits)
make bochs-debug  # the Bochs debugger in this terminal; serial in build/bochs/serial.log
make bochs-test   # two boots must match; then 42 tests shared with make test
```

`BOCHS=/path/to/bochs` picks the binary. It needs Bochs 3.1 or later,
built with x86-64, the debugger and the nogui display. Distribution
packages may lack those, and one built with AVX `-march` flags crashed in
Bochs's CPUID emulation (an aligned vector store to an unaligned object).
Bochs also needs `-fno-strict-aliasing`: its 128-bit division helper casts
between signed and unsigned structs, and at `-O2` without the flag 64-bit
`idiv` gives wrong answers (the wasm test catches it). From the Bochs
3.1 source:

```bash
F="-O2 -fno-strict-aliasing -march=x86-64 -mtune=generic"
CFLAGS="$F" CXXFLAGS="$F" ./configure --prefix=$HOME/.local/opt/bochs \
  --enable-x86-64 --enable-cpu-level=6 --enable-debugger --disable-debugger-gui \
  --enable-x86-debugger --enable-pci --enable-usb --enable-usb-xhci --enable-avx --enable-evex --enable-vmx=2 \
  --enable-configurable-msrs --enable-all-optimizations --with-nogui --with-term
make -j && make install
```

The machine is an i440FX PC: PCI through ports 0xCF8/0xCFC (no MCFG), and
no virtio, NVMe or edu device, so those drivers say so and carry on. What
makes it repeat:

- Bochs keeps time by counting instructions (`clock: sync=none`, a fixed
  `time0` of 1 January 2000, the VGA timer on that clock too), and CPUID
  gives the TSC at that rate.
- The disk is an image of the ESP made the same way each time
  (`mkfs.fat --invariant`, fixed GUIDs and file times), not Bochs's
  vvfat, and `TZ=UTC` (Bochs applies the host's time zone to `time0`).
- RDRAND and RDSEED are hidden: Bochs seeds them from the host clock.
  kiln then draws its load addresses from the TSC.
- Bochs runs under `setarch -R`. With address-space randomization, its
  own host addresses leak into the guest, and boots differed (now and then
  OVMF even crashed).

Typing arrives on host time, so a run with input repeats only up to the
first key. Tests that need QEMU (its monitor, the q35 devices, a UART that
takes bytes instantly, the host's clock) are left out of `bochs-test`.

`make run` gives you two consoles. The QEMU window shows the framebuffer,
and the terminal shows the serial port, which also carries the kernel log.
You can type into either one.

The kernel's log is also drawn on the screen, from its first line until the
console task takes the screen over, so a machine without a serial port
(most laptops) still shows how far the boot got. The console starts by
reprinting that log (it reads it with `klog_read`), so it stays on screen
above glaze's banner. After that the kernel keeps logging lines into its
own buffer, off screen. If the kernel panics, it takes
the screen back and shows the whole log, then the panic in red. Serial is
optional: the kernel and the console check for a UART at COM1 (through its
scratch register) and leave the port alone if there is none.

Add `KVM=1` to any of these, or to `make test`, to use hardware
virtualization (`/dev/kvm`) with the host's CPU model: `make run KVM=1`. It
boots in about half a second instead of about 1.2, and the test suite runs
about twice as fast. Without it QEMU emulates the CPU (TCG), which works
everywhere.

Under KVM, the Makefile passes `-accel kvm,kernel-irqchip=split`. A QEMU
built with io_uring support, as Arch's package is, has a bug that shows with
KVM's default in-kernel interrupt controllers. When OVMF uses the AHCI disk,
QEMU's main loop misses wake-ups and holds back all serial output (8 of 12
boots on the test machine; QEMU 11.0 and 11.1, host kernels 6.18 to 7.4). The
guest keeps running, but nothing appears. Split mode
emulates the PIC and IOAPIC in QEMU instead; the LAPIC, and with it kiln's
timer and IPC timing, stays in the kernel. There were no stalls in 28 boots.

The Makefile looks for OVMF in the usual distro paths. To point it somewhere
else, run `make run OVMF_CODE=/path/OVMF_CODE.fd OVMF_VARS=/path/OVMF_VARS.fd`.

### Tests

```bash
make test                       # boot headless, drive glaze over serial, check the output
make test TEST_ARGS="-k crash"  # run up to (and including) the tests matching "crash"
make test KVM=1                 # the same under KVM (see above)
make boot-test                  # only the broken-ESP boot scenarios (see below)
make bochs-test                 # in Bochs: two boots match, then a smoke suite (not part of make test; see Run in Bochs)
make kx-test                    # only the host tests: cargo test --workspace (KX format, CPUID clock math, dates, the file system, mkvol, NVMe and GPT, the config...; see below)
```

`make test` runs the host tests, then `tools/boot_test.py`, then the
main suite. `boot_test.py` boots copies of the ESP that have been changed:
- the kernel missing, cut short, or replaced by a non-ELF file: the loader
  names the problem and halts;
- a boot program missing: the kernel's panic names the file;
- a boot program corrupted: its SHA-256 check fails and the panic names the
  task;
- extra files: they are ignored, except an extra `.kx`, which becomes a
  module;
- no initial ramdisk (`initrd.img` removed): the drivers and servers come
  up and the fs server makes a new, empty volume, but init says it has no
  `/etc/init` and starts nothing: there is no shell;
- an initial ramdisk whose `/etc/init` gives handles init can't (two
  with one name, an `@` handle init doesn't hold, a service that isn't
  listed): init says which and starts each service with the rest, and a
  service given no handles finds init's console as `console`;
- files on the disk across three boots of one disk image: the first makes
  the volume on the NVMe disk's kiln partition (there is no virtio disk), writes a
  file, copies a program and ping there and powers off; the second finds them,
  init starts ping from `/disk/bin` (and the rest from the ramdisk), it
  runs the program, then QEMU
  is killed while a file is being overwritten 20000 times; the third
  mounts what the log holds (leaving behind the chunk the kill cut short) with
  the file holding one whole write. Nothing outside the partition changes;
- a disk without a kiln partition, like the development laptop's: the
  disk fs has nothing to mount, `/disk` refuses writes, and the image is
  byte for byte what it was;
- a machine without a PS/2 controller (`-machine i8042=off`), like most new
  laptops: the console still starts and answers;
- a panic, looked at on screen: the kernel's log is there, then the panic in
  red;
- a machine without a serial port (`-serial none`), like most laptops: the
  test waits for the prompt on screen, types on the PS/2 keyboard through
  QEMU's monitor (`sendkey`) and reads the answer off the screen;
- 4 GiB of RAM, which makes OVMF load the loader above 4 GiB, as real
  firmware does on a machine with plenty of RAM: the loader's code is still
  running from there when it switches to the kernel's page tables, so they
  map its pages too (this is what stopped the first boot on real hardware);
- a machine without a PIT (`-machine pit=off`) and a CPU that doesn't report
  its TSC frequency: the kernel gives up on the PIT and measures against
  the ACPI PM timer, and kernel time then keeps pace with the host's clock
  across two `stats`. This one always runs under TCG: OVMF doesn't start
  under KVM without a PIT;
- `acpi=off`, where OVMF's own minimal tables have no MADT, FADT or MCFG:
  device IRQs fall back to the 8259 PIC, and typing on serial still works;
  PCI configuration space is read through ports 0xCF8/0xCFC, and the edu
  driver's self-test, MSI and DMA included, still passes, as does the rng
  driver's (its virtio capabilities read through the ports); the ACPI
  server finds no DSDT, says so, and `acpi` reports it;
- no virtio entropy device: the rng driver claims nothing and answers
  `rng` and `rng test` with `E_UNSUPPORTED`;
- a transitional virtio entropy device (1af4:1005, legacy and modern, as
  QEMU makes one without `disable-legacy=on`): the rng driver drives it
  through its modern capabilities;
- a virtio entropy device limited to 100 bytes a minute: three 32-byte
  reads get all they ask for and the fourth the 4 bytes left, so the device
  fills a buffer part way and the driver passes on only what it wrote;
- the CMOS clock at 4 July 2085 and at 31 December 1998 (QEMU's `-rtc
  base=`): `time` shows the date, so the kernel read the clock's BCD
  registers and its century register (the year's last two digits alone
  would make 2085 1985). OVMF keeps the century register only for 1998-2097;
- two PCIe root ports, one empty and one with an xHCI controller behind it:
  the kernel finds the device behind the bridge and reports the empty one;
- no serial port and a full-speed (USB 1.1) keyboard on the xHCI controller,
  the development laptop's situation: the test types on the USB keyboard
  and reads the answer off the screen;
- an xHCI controller with MSI and no MSI-X, like the development
  laptop's: the kernel uses MSI, and typing works;
- an xHCI controller with neither: the driver polls it every 8 ms, and
  typing still works;
- the power button (QEMU's `system_powerdown`): an ACPI fixed event, so the
  SCI, which the ACPI server handles by powering off through `\_S5`, and
  QEMU exits;
- `reboot`: the kernel resets through the FADT's reset register (QEMU's:
  0xF to port 0xCF9), and QEMU, run with `-no-reboot`, exits.

The ACPI parsers (`hw::acpi`) also have host tests, on the MADT, FADT, MCFG
and HPET copied from the development laptop (`lib/hw/tests/acpi/`), and
on damaged tables: every truncation, bad checksums, entries running past the
end. The main suite's `boot` test checks what the kernel reads from QEMU's
tables, and `boot_log_on_screen` that the console starts by reprinting the
kernel's log.

The PCI decoding (`hw::pci`) has host tests on the development laptop's
xHCI and NVMe configuration space (`lib/hw/tests/pci/`; the NVMe's
first 256 bytes only, so no serial number from its extended capabilities)
and on made-up BARs, MSI-X tables and broken capability lists (loops,
pointers into the header, a device that reads all ones). The NVMe drive's
MSI-X table and pending bits are on two pages of their own, which the test
checks are the ones a driver would get read-only. In QEMU, `pci`, `edu` and `edu_restart` check the device
list, the edu driver's self-test, and that a driver's death turns its
device's bus mastering and MSI off and returns its MSI slot and DMA pages.

The heap (the `heap` crate) has host tests (`lib/heap/tests/heap.rs`) on memory
from a pretend system: size classes and alignment, small blocks carved in
order and reused, page runs split from the end and joined again from
either side, chunks that touch joining and chunks with something else's
pages between them staying apart, refusals (alignment above a page, a
system with no more memory) that leave the heap working, and 20000 random
allocations and frees, each block filled with its own byte and checked
before it goes, after which no two free runs touch and a second round
reuses the memory. In QEMU, `heap` runs `hello heap` twice in one task
(the second pass takes nothing more from the kernel, and every byte comes
back) and checks that the kernel gets it all back when the task ends,
and that running out panics and ends the task with status 101.

The HID report descriptor parser (`hw::hid`) has host tests
(`lib/hw/tests/hid.rs`): the specification's boot mouse, a tablet laid out
like QEMU's, a mouse whose pointer is report 2 of two (12-bit motion, a
push and pop), a 0..255 range written as a one-byte 0xFF, a keyboard (not a
pointer), and descriptors cut short or with a pop too many, which fail
without panicking.

The virtio layouts (`hw::virtio`) have host tests (`lib/hw/tests/virtio.rs`):
device types from modern and transitional PCI IDs, the capability walk on a
configuration space laid out like QEMU's (the first capability of a type
wins, one naming BAR 6 or too short is skipped, a looping list ends), each
queue's notify address and the window's end, feature negotiation (only
VERSION_1 and what the driver asks for, never the ring features the library
doesn't do; a legacy-only device or one that needs an IOMMU refused), ring
layouts and their alignment for every size, and index wrap-around. The ring
bookkeeping (`hw::virtio::Ring`) runs against a pretend device in host
memory: 9000 rounds of batches completed in reverse (past 2^16, so the
indexes wrap), chains of several descriptors with the right flags, every
descriptor coming back to the free list, and a device that misbehaves (an
id past the ring, one never submitted, a chain given back twice: skipped,
counted, the free list intact). In QEMU,
`rng` runs the rng driver's self-test (the whole queue filled with one
notify, three rounds, so the ring's indexes wrap; every entry back exactly
once, each buffer filled exactly, no two alike), reads 1, 32 and 192 bytes,
different each time and never all zero, and checks a bad count is refused;
`rng_clients` has four tasks (each given a copy of glaze's rng handle) read
200 times each at the same moment: the driver reports four reads in flight
at once, and the 800 replies are all different and none zero (each came
from its own buffer); `rng_restart` crashes the driver, and the restarted one resets the device,
sets its queue up again and passes all of that again.

The network tests run servers on the host, which the guest reaches at
10.0.2.2: plain HTTP, HTTPS with TLS 1.3, HTTPS with only TLS 1.2, and
HTTPS with a certificate for another name, all signed by a CA the test
makes with openssl. `net` checks the card, the address DHCP gave
(10.0.2.15/24), the router, the DNS server and that frames went both ways;
`tcp` opens a connection that is accepted, one that is refused (a reset:
`E_IO`) and twenty more one after another, each freed; `fetch_http` gets a
page, its headers, a redirect, a chunked body, a 404 and a megabyte into a
file, exactly; `fetch_https` fetches the CA over HTTP, then fetches over
both TLS versions with `--ca` (a megabyte too), and checks that a
certificate from an unknown CA and one for another name are refused;
`internet`, if the host reaches example.com, resolves names through QEMU's
DNS and fetches https://example.com/ with its real certificate checked
against the web's roots (skipped, and it says so, when the host is
offline); `net_restart` crashes the server, which gets its address back and
serves again.

The package tests run `tpkg-server` on the host, serving a copy of what
`make packages` built (demo, fonts, widgets, fetch) and two packages the
test makes: `greet`, which needs demo, and `broken`, changed after the
index was written. `tpkg_list` lists what the server offers, over HTTPS
checked against the CA in the image; `tpkg_install` installs greet (demo
first, as a dependency), checks the records, greet's data and that `run
greet` finds it in /disk/bin, and that installing it again, a package the
server hasn't and broken are refused, broken without writing anything;
`tpkg_remove` is refused demo while greet needs it, removes greet (and its
directories), then recovers from installs stopped partway: one whose file
is still `.tpkg-new` is finished, one with a file missing is undone;
`tpkg_upgrade` adds greet 0.4 to the server (it needs fonts too, drops a
file and adds one), checks that `list` offers it and that `upgrade`
installs fonts first, replaces greet's files, deletes the dropped one and
its directory, then recovers from upgrades stopped before their record (a
`.tpkg-new` file unlike the record's goes) and after it (`removing` files
are deleted);
`tpkg_install_all` installs the four packages the GUI and fetch tests use.
The network tests run after the disk's: tpkg installs to /disk.

The `calendar` crate's host tests check every day from 3000 BC to 3000 AD against a
calendar counted one day at a time (date, weekday, leap days), known dates
(1 January 1 AD was a Monday; 1 BC, a leap year, came just before it, with no
year 0), the first and last second an i64 holds (292277022658 BC and
292277026596 AD), dates read back from what they show across that whole
range, the errors (year 0, 29 February 2001, a month 13, past the range), and
the CMOS clock's registers (BCD or binary, 12 or 24 hours, with and without
a century register, and nonsense). In QEMU, `time` checks the time service
against the host's clock (QEMU's CMOS clock is the host's UTC) and that it
runs on; dates for any second, BC and AD, checked against Python's
`datetime`; dates read back, and the errors; that setting it needs the
`SET` right; `time set 500 BC`; and setting it two seconds before the last
second an i64 holds, after which it runs on into 292277022658 BC.
`time_restart` crashes the service, which forgets what it was set to and
starts again from the CMOS clock.
The main suite runs with a USB keyboard on QEMU's xHCI controller, which
offers only MSI-X (QEMU's default). `usb_poke` has the driver write to its
MSI-X table: the kernel maps it read-only, so the driver dies of a page
fault, the controller is released with MSI-X off, and the restarted driver
binds MSI-X again and still types. `usb` checks the controller's entry 0 holds an
MSI vector, and with `usb_keyboard` and `usb_long_line` the device list, typing
(shift, Ctrl-C, a key held down repeating), and hundreds of reports in a
row, so the transfer and event rings wrap around. The suite also plugs in
QEMU's usb-tablet and usb-mouse: `input` watches the input server while
Shift is pressed, the mouse moved and clicked (`mouse_move`,
`mouse_button` on the monitor) and the tablet set to the middle and a
corner (QMP's `input-send-event`, as HMP has no absolute move), and checks
each device's events in order. `events` (in user mode too) has a child
notify glaze's endpoint while its timer ticks, and sleeps through ticks
to see them counted in one message. `frames` takes 60 ticks of a 60 Hz
timer idle and beside two spinning tasks, and checks none was missed or
off schedule and each came within 2 ms; and a receiver that sleeps
through the first 100 ms gets those six ticks in one message, the rest on
time. `display` turns the display server on and checks the screen pixel
by pixel: the desktop's colour on every row and the pointer in the
middle; the tablet's position and the mouse's motion move it (and the
background comes back where it was); F12 gives the screen back, and every
cell the console redraws matches what it was sent; and a display server
that crashes without the screen leaves it to the console, and one that
crashes with it takes it straight back when it restarts. `surfaces`
shows two of `demo`'s surfaces, one overlapping the other, and checks
their pixels; runs an animated one for 60 frames, which take about a
second as each waits for the last to be on screen; and kills the clients,
whose surfaces go. `windows` clicks, scrolls, types and drags with QMP's
tablet and keys: a press raises the surface under it and gives it the
keyboard (both clients' title bars change colour), the client hears the
press and the wheel where they were in it, keys reach the focused client
and neither the other nor glaze, a press on a title bar drags the surface
and Alt drags one without its client hearing, and when the focused
client is killed the other gets the keyboard. `restart` crashes the
display server under three clients: each shows its surface again where
it was (one dragged elsewhere, which only it knew), an animated one runs
on through it, no surface is shown twice, and input reaches the
surfaces shown again. `text` runs the toolkit's `fonts` program and
compares every pixel of its window, frame and shadow included, with what
`gfxref` draws and blends over the desktop on the host from the same
code: in both themes, with and without the keyboard, after a key has it
draw everything again, and after it is dragged by its title bar; and a
press in a window's shadow goes through to the desktop. `cargo test -p
gfx` checks the drawing itself (blending, rounded corners, kerning,
where text lands, the frame and its shadow, the controls).
`controls` resizes a `fonts` window by a corner and by its edges (the
pointer's arrows in the band, the least size kept), maximizes it,
double-clicks its title bar, minimizes and activates it, and closes it,
comparing every pixel with what `gfxref` draws at each size.
`taskbar` starts the shell and checks its taskbar against `gfxref`'s,
button by button, as windows come, minimize and come back by their
buttons; that clicking the taskbar takes the keyboard from no window;
that a maximized window leaves the taskbar's band free, grows over it
when the shell is killed and shrinks back when it starts again; and that
the taskbar and the windows' titles come back after the display server
restarts. `desktop` checks the desktop's icons and the start menu against
`gfxref`'s: a click selects an icon and a double click starts its app;
the start button opens the menu (which takes no keyboard) and a press on
the desktop, on another program's window or on the start button closes
it; a line of the menu starts its app, and the shell says when it ends;
"Power off", through an ACPI handle without the right, is refused.
`terminal` starts the terminal from its icon and checks its grid against
`gfxref`'s for the same bytes: glaze's banner and prompt, then what is
typed in the window and printed back (`cat etc/apps`, `run hello hi`:
its glaze may spawn), glaze restarted by the kernel after `exit`, and
the same lines after the window is maximized and put back; its close
button ends its glaze too.
`editor` starts the editor from its icon, types two lines, saves them (Ctrl+S, a name
asked in the status line) and checks the file on /disk/home (written beside and
renamed, with a final newline), opens it again with Ctrl+O, and finds that a
change is not lost to Ctrl+Q until the question is answered: n keeps the window,
y closes it. The editor's text model (`lib/edit`) has host tests, among them a
randomized one that undoes and redoes 200 operations on 300 seeds and checks the
text comes back exactly.
`clipboard` checks the shared clipboard: text copied in the editor is what
`display clip` prints, text set with `display clip <text>` is pasted into the
editor (and saved), and in the terminal a triple click selects a line, drawn
highlighted, Ctrl+Shift+C copies it, and Ctrl+Shift+V types the clipboard
into the terminal's glaze, which runs it.
`explorer` starts the file explorer from its icon: it makes a folder and
names it in its row, renames a file, copies it, moves the copy into the folder
it made, opens it in the editor (which it starts), and removes it after asking; the editor test also checks that the
file picker asks before replacing a file.
`console_input_right`
checks that glaze can't type into the console itself.

The main suite also adds an SSDT (`tools/acpi/test-devices.asl`, compiled
with iasl) with a battery, an AC adapter and a lid, and room to hot-add two
CPUs. `acpi` checks what the ACPI server read through uACPI: S5's sleep
type, the power button, the SSDT's read of the host bridge's IDs through
ECAM while it loads, the battery's charge, rate and model computed from
`_BIX` and `_BST`, the AC adapter and the lid. `acpi_sci` hot-adds the two
CPUs: each raises a GPE whose AML sends a Notify, so the SCI, which is
level triggered, must come back after the server acknowledges it, with
about one interrupt per SCI (a line not held masked meanwhile storms),
and the kernel's log must show the line routed level triggered, as read
back from the I/O APIC. `acpi_check`
has the server try what the kernel must refuse it: ordinary RAM, the
interrupt controllers, PCI configuration space as memory, the kernel's and
the console's ports, a device the edu driver claimed, another IRQ and a heap
past its limit. `poweroff` checks that power-off went through the ACPI
server, not the kernel's QEMU-only fallback.

The file system's volume code (`storage::fs`) has host tests on a disk in
memory that can lose power after any number of 4 KiB block writes, so a
run of blocks can stop part way (`lib/storage/tests/fs.rs`). The main one runs
a workload on a 1.25 MiB volume that checkpoints and cleans by itself,
crashes it at every one of its block writes in turn (over a thousand
points), and remounts: each time, exactly the operations that had returned
are there, the segment counts the volume keeps match a recount from
scratch, and the volume goes on working. Another runs random writes,
truncations, checkpoints and remounts over files reaching the double
indirect blocks against a model, auditing the counts after every step and
checking a remount rebuilds the same ones; others check a 6 MiB file, a
cleaner that has to move live blocks to make room (a 1 MiB file
overwritten at random on a 3 MiB volume until the device has been written
over ten times), a full volume (refusing writes, then emptied: a deletion
or a cut can always go), all 4096 nodes, a torn chunk left behind, a
flipped bit or a chunk that doesn't apply stopping the roll-forward there
(a header that fails its CRC, a second entry of a name), a checkpoint whose
blocks fail their CRCs refused, an indirect block a truncate left alone in
a segment moved when the segment is cleaned, losing the newer checkpoint falling back to the older one and the log
after it, a removed node's inode number never handed out again, and holes
and truncation reading zeroes. In QEMU, `fs` through `fs_trace` check
files, directories, redirects and the errors, pipelines into and out of
files, that `..` is refused and a copy of the root without `WRITE` (and
everything opened through it) can't write, that handles from before an fs
restart still work after it, that a restart rolls forward exactly the
chunks since the checkpoint, that 9000 overwrites go round the ramdisk
many times on checkpoints alone, that a 1 MB file and its copy (twice the
old limit for all files) go in and out in 256 KiB calls, that deleting
every other small file leaves segments `fs compact` cleans, that a big
read refuses a missing, read-only or too small buffer, that glaze can read
but not write the ramdisk or take its storage, that the volume outlives a
ramdisk restart (the fs server gives it back its storage) and then an fs
restart too, and the trace of a file write (no messages to the ramdisk).

The NVMe driver's command building and GPT parsing (`hw::nvme`,
`storage::gpt`) have host tests (`lib/hw/tests/nvme.rs`): command and
completion encoding, Identify data, and the whitelist, which is tried
against every opcode on both queues (only Identify, the number of queues,
creating and deleting I/O queues, Read, and Write get through, so Flush,
Write Zeroes, Dataset Management, Format, Sanitize, firmware and namespace
commands can't), and Write against the writable range: allowed only with
Force Unit Access and no other option, only for blocks wholly inside the
range (its first and last block, never one before or after, nor a run
straddling either edge or wrapping past the end of the address space), only
on its namespace, and never at all without a range. A test also checks
that the kiln data type's GUID reads as sfdisk writes it. The GPT tests use a table made by sfdisk
(`lib/hw/tests/gpt/`): partitions, names, GUIDs, and the free space
between and after them as `sfdisk -F` gives it, and both checksums
refusing damage. The virtio block device's whitelist (`hw::virtio::blk_allowed`,
`lib/hw/tests/virtio.rs`) is tried the same way: reads of whole sectors,
the serial number and a flush get through, every other request type
(discard, write zeroes, secure erase...) doesn't, and a write only of whole
sectors wholly inside the range, never past either edge or wrapping.

The main suite gives QEMU two disks, an NVMe one and a virtio one, each an
image laid out like the laptop's (two EFI system partitions, one named
TESSERA, a Linux one, free space after) plus an 8 MiB kiln data partition in
that free space, made fresh by sfdisk for each run. Both drivers go through
the same checks: `nvme` and `vblk` check
the report (MSI-X, with interrupts arriving), `nvme_read` and `vblk_read` the
protective MBR, marked blocks and a read past the end, `nvme_sum` and
`vblk_sum` that hundreds of
blocks read in a row (so the queues wrap around several times)
checksum to what the image holds, `nvme_restart` and `vblk_restart` that the
driver's death releases the device and the restarted driver resets it
and reads the table again. The disk fs takes the virtio disk (both have a
kiln partition; virtio comes first): `disk_fs` checks the volume there
(files, a program copied there and run from it, `/diskette` staying on the
ramdisk, the driver counting its writes, glaze's own handle to the driver
refused `PART_WRITE`, a piece past the partition's end refused, and whole
blocks read through a buffer glaze lends, with a block past either end, a
read-only buffer and block writes refused, and diskfs's own buffer
unaffected), `disk_fs_restart` that the disk fs restarts from the disk,
that the driver's restart cost it nothing but lending its buffer again,
that 17000 overwrites, many times the volume's size, checkpoint and reuse
its segments and survive another restart, and that a 2.5 MB file goes to
the disk and back in 256 KiB calls, survives a restart and copies, and
`disks_unchanged` that
the virtio image, which QEMU would let the driver write anywhere, is byte for byte
what the harness made outside the kiln partition, and the NVMe image is
byte for byte what it was (nothing wrote to it). The disk fs on NVMe is
checked by the boot tests (three boots of one NVMe disk, below).

The main suite's `shm` test shares a memory object between glaze and
spawned tasks: a child given a read-only copy of the handle sees glaze's
pattern and faults when it writes, one given the writable handle leaves
marks glaze sees, one that unmaps it faults when it reads it, and a handle
without `GRANT` can't be passed. When the last handle and mapping are
gone the object is too, and 600 objects made, mapped and dropped leave
free memory where it was; sizes of 0 and 16385 pages and a 33rd object
from one task are refused.

The `shm_surfaces` test checks what a display server will need. A 64 MiB
object, the largest, is checked word for word by a child. Glaze maps one
object 31 more times, until the kernel refuses the 33rd mapping; each sees
the same pages, and none comes within 2 MiB of another. A child maps
part of an object and finds the pattern at the right offset, and faults on
the page after it; ranges past the end are refused. Then glaze revokes the
object while a job has it mapped: the job's handle and glaze's other copy
are revoked, mapping or copying them fails with `E_DEAD`, the job faults
when it next reads its mapping, and glaze's own handle and mapping still
work. Nothing leaks. Four faults injected into the kernel (revoke leaving
other tasks' mappings, no guard between mappings, a partial mapping
starting at page 0, a revoked handle releasing its reference when closed)
each fail it.

The scenarios that look at the screen read it from screenshots taken
through QEMU's monitor, matching each 8x16 cell against the console font.
The main suite's `screen` test checks every text cell against a model of the
console's terminal, after a clear and after the screen has scrolled;
`kernel_log_off_screen` checks that the kernel's log stays off the screen
once the console has it.

Each copy's serial log is in `build/boot-test/<scenario>/`.

`tools/qemu_test.py` boots once and runs the tests in
order: boot (each boot program read from the ESP, at its file size, and
seen by the kernel as a module, and init starting ping to glaze from the
initial ramdisk), shell basics, `ps`, load addresses (every task at its own
random page-aligned base, matching the kernel's log, and glaze finding
itself where `ps` says), glaze's handles (exactly what `/etc/init` gives
it), `stats`, a 5000-call IPC benchmark, register
preservation across 20000 system calls, IPC timeouts (to within 5 ms), protocol enforcement
(unknown labels, out-of-order labels, the wrong operation, and recovery from
the uncertain state), handle minting, narrowing and passing (a console handle
without `POWER` can't power off, ping writes through a passed handle, passing
needs `GRANT`, and a full table fails the whole message), `sleep`, the
tickless timer (one timer interrupt for a 300 ms sleep, none during an
uncontested busy loop, and a preemption when a key arrives), crash and
exit restarts (each at a new base), NX on the user stack, read-only user
text, NX on read-only and writable data, the removed `int 0x80` gate, a
check that no memory leaks over eight restarts (free memory plus page
tables, since how many page tables a task needs depends on its base), a ping server crash in the middle of a session (glaze's
handle keeps working, the endpoint's epoch goes up, nothing leaks), replay
of a call whose server crashed (once, and only for replayable labels), the
IPC trace (each kind of event in order, `R_TRACE` enforced, nothing recorded
while tracing is off, and lost events reported when the ring wraps),
pipelines (filters chained, any command or the keyboard as the source, the
pipe protocol and `WIRE` enforced, an error downstream reaching the caller,
the trace of a chain, and 40 pipelines in a row without leaking a handle or
a page), WebAssembly (the samples' results and output, 374 integer
operations against V8's answers, a module feeding a pipeline, each kind of
trap, exact fuel accounting, a module pasted as base64 over serial with its
start function and fresh globals on every run, malformed and oversized
modules refused, the wasm protocol enforced, and 40 runs in a row with no
restart, leaked handle or page), the file system (see above), spawned
tasks (below), and `poweroff`.

The spawned-task tests:
- `run`: a program from the initial ramdisk runs in a slot above the boot
  tasks, and glaze gets its exit status, the fault that killed it, its
  arguments unchanged, and its output in a pipeline or a file;
- confinement: it holds only a console without `POWER` and the name server
  without `REGISTER`, may not spawn, and glaze can pass it more of its own
  handles only if they carry `GRANT`, never the owner handle of a boot
  endpoint or of one kept for a restartable task (glaze's own);
- handle names: a child finds `console`, `names` and the handles glaze
  passed (`arg1`, `arg2`) by name, and nothing else (a longer, a shorter
  or an empty name); glaze's own are in `/etc/init`'s order; a `dup` and a
  handle that came in a message have no name, and ping sees none on the
  console handle glaze passes it;
- bad images (a text file, a fake KX, a missing file) are refused, and
  leak nothing;
- jobs: waiting with a timeout, killing a sleeping and a running task, and
  their memory coming back;
- restartable tasks (`serve -r`): crashed twice, restarted each time in the
  same slot on the same endpoint, its job's task handle still naming it;
  killed for good (its endpoint dead), a `-r` task exiting with 0 not
  restarted, a memory handle refused, and no memory lost;
- the free task slots (40 by default) filling up, by a few jobs and a
  `hello fill` that may spawn, and being freed;
- memory limits (`memory_limit`): `ps` shows none for the boot tasks,
  256 MiB for glaze and the default for init's other services; `run -m 1
  hello eat` takes a memory object and then heap up to 1 MiB, gets
  `E_LIMIT` for more, and gets the object's pages back once it closes it;
  `hello tight` spawns with a limit of its own, never more than its
  spawner's, and too small for the image refuses the spawn; no memory is
  lost;
- threads (`threads`): four threads churn the heap at once for 300 ms,
  each checking its own blocks (the heap's lock); two answer 200 calls
  the first thread makes on an endpoint of their own task; one sleeps
  while the first runs; the heap and free memory end as they began;
- thread ends (`thread_ends`): a fault and an `exit` in a thread end the
  task; running off a thread's stack faults in the guard below it; a
  thread killed in `recv` and one killed spinning end alone, and the task
  starts another; 16 threads, then `E_NOSPACE`, then 16 again once they
  end; too big a stack refused (`E_INVAL`, and `E_LIMIT` under `-m 1`);
  `ps` listing a task's threads, which end with it; a restartable task
  crashed by one of its threads, restarted, whose new threads keep their
  stacks; no memory lost;
- services: init's `shout`, a spawned task looking it up and using it,
  glaze serving another, a name registered twice refused, and a dead
  service's endpoint failing with `E_DEAD` and its name dropped;
- more services started and killed than there are endpoint slots,
  while a handle to a dead endpoint keeps naming it;
- a restartable task that closes a handle it was given, restarted
  through that churn: each restart's copy still names the dead
  endpoint, never a live new one in its slot;
- a name server restart, which loses the registrations but not the
  services.

The harness is `tools/ktest/`, a Python package (stdlib only):
`session.py` (a running machine: wait on its serial output, type into it),
`qemu.py` (the QEMU command line and its monitor), `check.py` (`check`,
the one assertion: a condition, or `got` and `want`, dicts naming each
value so a failure lists only those that differ), `runner.py` (the
shared `State` and the driver that runs a suite and reports), and the
tests in `tests/`, a module per area (boot, glaze, IPC, memory, tasks,
trace, wasm, fs, disks, drivers, ACPI, clock), whose `__init__.py` has
the suite's order. `qemu_test.py`, `um_test.py`, `boot_test.py` and
`bochs.py` are its entry points; each picks its tests and machine and
hands them to the same driver. `TEST_ARGS="-k name"` stops after that
test.

Before booting, `make test`
runs `tools/wat2wasm.py --check`, so a committed `.wasm` can't drift from
its `.wat`. QEMU gets an `isa-debug-exit` device, so a kernel
panic ends the run right away (QEMU exit status 33) instead of waiting for a
timeout. The full serial output goes to `build/test-serial.log`.

### glaze commands

| command | what it shows |
|---|---|
| `help`, `echo`, `clear` (also ^L) | the basics |
| `<command> \| <filter> [args] [\| …]` | runs a glaze command with its output going through filter servers by IPC, ending at the console: `upper`, `rev` (reverses each line), `grep <text>`, `wc`. `ps \| grep recv \| wc`, `help \| grep trace \| upper` |
| `cat` | prints the lines you type until ^C, so `cat \| rev` makes the keyboard a source |
| `ls [-l] [path]`, `cat <path>`, `stat <path>` | list a directory (`-l`: with when each entry last changed), print a file, show a node's kind, size, inode number and when it last changed (UTC). Paths starting with `/disk` are on the disk's volume, other paths starting with `/` from the root, others from the current directory; there is no `..` |
| `cp <file> <new file>` | copy a file, 256 KiB a call through a memory object, on one volume or between them: `cp /bin/hello.kx /disk/hello.kx`, then `run /disk/hello.kx` after a reboot |
| `mkdir <path>`, `rm <path>` | make a directory, remove a file or an empty directory |
| `mv <path> <new path>` | rename or move a file or directory, in one step, on its volume; a file at the new path is replaced (not a directory), and a directory can't move below itself |
| `<command> > <file>`, `<command> >> <file>` | write (or append) any command's output to a file, pipelines included: `ps \| grep recv > procs`, `cat procs \| wc`, `wasm run primes 50 >> out`; a write that fails (a full volume: `E_FULL`) is reported |
| `cd [path]`, `cd +<h>`, `pwd` | change the current directory: a handle to it (writable only if the one it was opened through was); `cd /` goes back to the root; `cd +h` uses a directory handle glaze holds, such as a read-only copy of the root made with `dup fs call grant` |
| `fs [disk] [compact\|crash\|churn <file> <n>\|fill <file> <KiB>]` | the volume's report (with `disk`, the disk volume's): its size and free segments, the head of the log, the checkpoint and the chunks since, the blocks live, the contents, how the last mount went, and the chunks, checkpoints and cleaning since; `compact` checkpoints and cleans the segments at most half live now; `crash` kills the fs server, which mounts the volume again when it restarts; `churn` overwrites a file `n` times; `fill` writes a file of that size, 256 KiB a call, and reads it back to check it |
| `wasm [list]` | the WebAssembly modules glaze carries: `hello`, `fib`, `primes`, `traps` (ways to fail) and `ops` (374 integer operations checked against V8's answers) |
| `wasm run <module>[.<function>] [args…] [fuel=n]` | sends a module to the wasm server and runs an export (`main` by default) with up to three integer arguments, printing its result and the instructions it used, or its trap. Its output is glaze's output, so `wasm run primes 1000 \| wc` works |
| `wasm load`, `wasm call [<function>] [args…] [fuel=n]` | paste a module as base64 (`tools/wat2wasm.py prog.wat --base64`), ending with an empty line, then run it: programs added at run time, with no new image in the kernel |
| `ps` | tasks, IPC state, CPU share, pages, memory and its limit, restarts, privileges (`d` driver, `p` PCI, `a` ACPI, `s` may spawn) and image base; a task's threads as `name/1`, `name/2`..., with their stacks as their pages |
| `run [-r] [-s] [-m <MiB>] [+h…] <prog> [args]` | (`-r`: the kernel restarts it if it crashes; `-s`: it may spawn tasks itself, as the shell does; `-m`: it may have at most that much memory, less than the default) reads `/disk/bin/<prog>.kx` (installed packages) or else `/bin/<prog>.kx` (or a path) from the file system, spawns it with a copy of glaze's output as `console` (so `run hello \| upper` and `run hello > f` work), the name server without `REGISTER` as `names`, and glaze's handle `h` for each `+h` as `arg1`, `arg2`, ..., and waits for it to end: `run hello exit 7` prints the exit status 7, `run hello crash` the fault |
| `start [+h…] <prog> [args]`, `jobs`, `wait <job> [ms]`, `kill <job>` | the same without waiting: the task becomes a job, which `jobs` lists (running or how it ended), `wait` waits for and `kill` ends |
| `serve <name> <protocol> <prog> [args]` | starts a program as a service: glaze makes an endpoint speaking the protocol, gives the task its owner handle and registers a client handle with the name server. `serve loud pipe filter rev`, then `echo abc \| loud` |
| `names [get <name>\|crash]` | the services registered with the name server; `get` puts a handle to one in glaze's table; `crash` kills the name server, which loses the registrations |
| `stats` | uptime, timer interrupts, free memory, memory objects, context switches, IPC and syscall counts, tasks spawned |
| `shm new <pages>`, `shm show`, `shm free`, `shm churn <n>`, `shm maps`, `shm revoke` | a memory object: make one, map it and fill it with a pattern (`run +<h> hello shm` checks it in a child, `hello shm write` marks each page, which `show` shows), unmap and close it; `churn` makes, maps and drops `n` and checks free memory; `maps` maps it again until the kernel refuses, and checks every mapping; `revoke` takes it back from everyone else |
| `run +<h> hello shm part <first> <pages>`, `start +<h> hello shm hold <ms>`, `run hello hoard` | map part of a memory object and read past it; hold a mapping, then report what a `shm revoke` meanwhile did to it; make memory objects until the kernel refuses |
| `ping [n]` | times `n` IPC round trips (`call`/`reply`) to the ping server |
| `sleep <ms>` | sleeps and shows how long it took |
| `events new\|wait <ms> [period]\|late <ms> <period>\|free` | one endpoint for several sources: `new` makes it and a send-only client handle (`run +<h> hello notify <n> <gap>` notifies through it); `wait` receives for `ms` with the endpoint's timer ticking every `period` ms and counts the ticks, notifications and calls; `late` sleeps through the ticks and gets them in one message |
| `frames <n> [hz] [late_ms]` | a frame tick: `n` ticks of a timer at `hz` (60 by default), checked against their schedule; shows ticks missed (counted together), ticks off schedule, and the wake latency (min, average, max) from when each was due to when glaze got it; `late_ms` sleeps first, to fall behind |
| `display [on\|off\|crash\|activate <s>\|minimize <s>\|list]` | the display server: on or off, the screen's size, where the pointer is, the surfaces shown and the focused one, frames drawn (and how many had clients' damage), input events taken, frame ticks (and how many found nothing to draw); `on` has it take the screen (F12 or `display off` gives it back); `crash` kills it; the restarted one takes the screen back if the dead one had it, and clients show their surfaces again. `activate <s>` shows surface `s` if minimized, raises it and gives it the keyboard, `minimize <s>` hides it, and `list` lists the windows with their titles. `run +display demo <w> <h> <x> <y> [frames]` (or `start`) shows a client's surface (it says what input it gets; drag it by its title bar, or anywhere with Alt; it shows its surface again after a display server restart). `start +display +fs fonts <x> <y> [clay\|ember]` shows the toolkit's text and shapes (a window with minimize, maximize and close, resized by its edges). `start -s +display +fs +time +acpi shell [clay\|ember]` shows the desktop: icons, the taskbar, the start menu |
| `input`, `input watch <ms>` | the input server's counts (events fed, messages, subscribers, events dropped); `watch` subscribes for `ms` and prints each key, motion, position, button and wheel event as it comes |
| `timeout` | tries IPC timeouts: a `recv` nobody answers, a `call` the ping server drops, a poll |
| `spin [ms]` | busy-loops, then shows how many timer interrupts and context switches happened meanwhile (none, unless another task became ready) |
| `handles` | glaze's handle table: slot, name, kind, badge, endpoint, protocol state, epoch and rights |
| `dup <h> <rights>`, `mint <h> <badge> <rights>`, `close <h>` | copy a client handle with fewer rights, mint a badged client handle for glaze's own endpoint, free a slot |
| `call <h> <label> [ms] [=n…] [+h…] [text]`, `send …` | send any label (by name, such as `BEGIN`, or number) through handle `h`, optionally with up to four arguments (`=n` fills `args[0]`, the next `args[1]`…), passed handles and text, and show the result and the handle's state afterwards, and the slots of any handles the reply carried (`call fs OPEN =0 notes` opens a file). `call ping PRINT +console hi` has ping write "hi" through a copy of glaze's console handle. Wherever a command takes a handle `h`, it is a slot or a handle's name (`handles` shows both) |
| `trace <command>` | runs a command with the console, ping, filter, wasm, fs, ramdisk, nvme, diskfs, rng, time and vblk endpoints traced, then shows every message it caused: sent, refused, delivered, answered (with the round-trip time), failed or replayed. `trace call ping FLAKY =1` shows ping taking the call, dying, the kernel replaying it and the new ping answering |
| `trace on\|off [console\|ping\|<h>]`, `trace show` | trace in the background (key presses, say), then show what came in |
| `regs [n]` | checks that `n` system calls preserve every register except `rax`, `rcx` and `r11` |
| `run hello heap [oom]` | uses the heap (vectors, strings, a map, random boxes), checks it all and says what the heap holds; `oom` asks for more than a task may have |
| `run hello fpu <seed> <rounds> <spins>` | (or `start`) fills the SSE or AVX registers, MXCSR and the x87 control word, and checks after each round of spinning and yielding or sleeping that they are still its own |
| `run hello threads [crash\|exit\|overflow\|kill\|many\|big\|hold\|restart]` | threads: four churning the heap at once, two answering calls from the first, one sleeping; or a thread that faults, exits, runs off its stack, is killed; as many as a task may have; stacks too big; three that sleep (for `ps`); with `-r`, a task one of its threads crashes |
| `pci`, `pci claim <n>` | the PCI devices: address, vendor:device, what it is, memory BARs, MSI/MSI-X and the task that claimed it; `claim` shows glaze (not a PCI task) being refused |
| `acpi [check]` | the ACPI server's report: S5's sleep type, the power button, the embedded controller, the lid, the AC adapter, each battery (charge, capacity, rate, model) and how often the SCI fired; `check` has the server try what the kernel must refuse it |
| `usb [poke]` | the xHCI controllers (MSI, MSI-X with its vector, or polled) and the devices on their ports: vendor:device, speed, what it is, and for a keyboard or pointer (absolute or relative) how many reports it has sent; `poke` has the driver write its MSI-X table, which kills it, and the kernel restarts it |
| `vblk [read <lba>\|sum <lba> <n>\|crash]` | the virtio disk, as `nvme` shows the NVMe one: the device (features, its queue, interrupts, flushes), its serial number and size, blocks read and written, the partitions and free space |
| `nvme`, `nvme read <lba>`, `nvme sum <lba> <n>`, `nvme crash` | the NVMe disk: controller (model, firmware, MSI or MSI-X and how many interrupts came), namespace (blocks read and written, and where writes go: the kiln partition, or nowhere), the GPT's partitions (type and name) and the free space between them; `read` shows a block in hex; `sum` checksums `n` blocks and times the reads; `crash` kills the driver, and the kernel resets the controller's DMA and restarts it |
| `rng [n\|test\|crash]` | `n` random bytes (1-192; 32 by default) from the virtio entropy driver; `test` runs its self-test (features, the queue, the whole queue filled at once, three rounds over); `crash` kills the driver, and the restarted one resets the device and sets it up again |
| `net`, `net resolve <name>`, `net connect <host> <port>`, `net crash` | the network server's report: the card (its MAC, interrupt and buffers), the address DHCP gave and the router, the DNS servers, frames in and out, TCP connections; `resolve` asks DNS for a name's IPv4 addresses; `connect` opens a TCP connection and closes it; `crash` kills the server, and the restarted one resets the card and asks DHCP again |
| `tpkg [--server <url>] [--ca <file>] install <package>\|upgrade [<package>]\|remove <package>\|list` | the package manager (runs `+net +fs +diskfs tpkg`): `install` gets a package and what it needs from the server `/etc/tpkg.conf` names, over HTTPS checked against its CA, checks each against the index and in full, and puts its programs in `/disk/bin` and its data in `/disk/share/<package>`; `upgrade` brings one package, or all, to the server's newest version, with what the new versions need; `remove` takes one away (not while another needs it); `list` shows what is installed and what the server offers |
| `run +net [+rng] [+fs] fetch [-i] [-q] [--ca <file>] [-o <file>] <url>` | (a package: `tpkg install fetch`) gets a web page over HTTP or HTTPS (HTTP/1.1, following redirects) and prints it or writes it to a file; `-i` shows the headers, `-q` only the summary; HTTPS checks the server's certificate against the web's roots, or only `--ca`'s |
| `time [<when>]`, `time set <when>`, `time crash` | the time now (and whether it came from the CMOS clock or a `set`); the date of `<when>`, which is seconds since 1970 (any i64, so 292 billion BC to 292 billion AD) or a date, `YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC\|AD]`, shown as seconds; `set` sets the clock (`time set 500 BC`), which runs on from there; `crash` kills the time service, and the restarted one has forgotten |
| `edu [crash]` | the edu driver's self-test on QEMU's `edu` device: its registers, a factorial that ends in an MSI, DMA there and back, and the config writes the kernel refuses; `crash` kills the driver, so the kernel releases the device and the restarted driver claims it again |
| `crash [kernel\|nx\|wx\|rodata\|data\|int80]` | glaze faults on purpose (reads kernel memory, runs code on its stack, writes to its own code, runs its read-only or writable data, or uses the removed `int 0x80` gate); the kernel kills and respawns it |
| `exit` | glaze exits (with status 1), and the kernel respawns it |
| `reboot`, `poweroff` | `reboot` is sent to the console driver, which asks the kernel (`power`) to reset through the FADT's reset register (or fallbacks); `poweroff` asks the ACPI server (`\_PTS`, then `\_S5`'s sleep type into PM1 control), and if it can't, the kernel, which knows only QEMU's sleep type |

## Layout

```
abi/     the contract: what the loader, the kernel and the programs must agree on (#[repr(C)])
  src/lib.rs      BootInfo, Message, syscall numbers, errors, rights, SysInfo
  src/proto/      the protocols, one module each: labels, rights, rules, reply encodings
  src/pci.rs      what the PCI calls carry: PciInfo, Bar, DmaBuf
  src/fs.rs       what the fs protocol carries: Stat, node kinds, the root, pieces
lib/     libraries, each tested on the host (lib/*/tests/) and no_std for the kernel and programs
  kx/             KX, the kiln executable format: encodings, SHA-256, validation; with
                  the host feature, writing images and elf2kx
  tpk/            tpkg's formats (server/FORMAT.md): packages (.tpk), the index, the
                  records of what is installed, versions, and the install plan
  storage/        on-disk formats: the file system's volume (fs.rs: a log of chunks,
                  checkpoints, roll-forward, cleaning) and the GUID partition table (gpt.rs)
  calendar/       dates BC and AD for any i64 of seconds, and the CMOS clock's registers
  heap/           the allocator ulib makes global
  browse/         the model of the file explorer and the file picker: places, a
                  folder's sorted entries, the selection, making, renaming and
                  copying and moving (folders with all in them), removing, the rules for names, and a one-line text editor
  edit/           the text editor's model (no_std): lines, the cursor and selection,
                  tabs, auto-indent, word movement, undo and redo in groups, find,
                  and loading and saving UTF-8 with LF or CRLF
  gfx/            the toolkit's drawing: a canvas (tiny-skia), text (fontdue, with GPOS
                  kerning), the theme (Clay, Ember), widgets and their layout, and the
                  sample scenes (fonts' and the guest book)
  hw/             device and firmware layouts: pci.rs (BARs, the capability walk, class
                  names), nvme.rs and virtio.rs (registers, commands, split rings, the
                  whitelists), acpi.rs (RSDP, XSDT, MADT, FADT, MCFG, HPET), clock.rs (the
                  TSC frequency from CPUID leaves 0x15/0x16), hid.rs (HID report
                  descriptors: where a pointer's fields are, and its reports decoded)
boot/    BOOTX64.EFI: hand-written UEFI bindings (uefi.rs), ESP file reading (fs.rs),
         kernel ELF checks and loading (elf.rs), page tables (paging.rs)
kernel/  the microkernel
  src/arch/       what depends on the machine, one directory per architecture (as in Linux);
                  arch/mod.rs lists what each provides
    x86_64/mod.rs   GDT, TSS + I/O bitmap, IDT, I/O APICs (8259 PIC without ACPI), LAPIC timer + TSC
                    clock, the CMOS clock (read once at boot), kernel stacks and the idle wait
    x86_64/trap.s   interrupt stubs, trap_return, switch_context
    x86_64/trap.rs  the trap frame; exception / IRQ / syscall dispatch
    x86_64/fpu.rs   user tasks' FPU, SSE and AVX registers: XSAVE (or FXSAVE) areas, switched with tasks
    x86_64/power.rs reset (FADT register, 8042, 0xCF9, triple fault) and QEMU power-off
    x86_64/serial.rs the early console: COM1, polled
    x86_64/linker.ld the higher-half link address
    um/mod.rs       user mode: kiln as a Linux process; the clock, timer and virtual PIC, kernel stacks
    um/boot.rs      start-up: the memfd that is physical memory, loading build/um, the boot info
    um/process.rs   one Linux process per address space: mapping its pages, running it, its events
    um/task.rs      the child side: syscall user dispatch, the signal restorer, signals to events
    um/switch.s     switch_context and um_trap_return
    um/ports.rs     port I/O, emulated: the UART, QEMU's debug exit, power-off
    um/uart.rs      a 16550 on the terminal (raw mode; Ctrl-A X quits)
    um/power.rs     reset (exec itself again) and power-off (exit)
  The core:
  src/mm.rs       frame allocator, per-task page tables, user pointer checks, image copies of restartable tasks
  src/shm.rs      memory objects: shared pages, their references and mappings
  src/task/       tasks: the task table and kernel stacks (mod.rs); KX loading, the boot tasks,
                  spawning and threads (load.rs); the scheduler, timer, timeouts and event
                  delivery (sched.rs); death, reaping, restarts and their backoff (exit.rs)
  src/syscall/    system calls: the dispatch and the user-memory copies (mod.rs); IPC, its trace
                  events, notifications and endpoint timers (ipc.rs); spawn, wait, kill, threads,
                  arguments and the ramdisk (tasks.rs); handles, the kernel log, sleep, task and
                  system info (info.rs); power, PCI, DMA, IRQs, the serial port and the
                  framebuffer (device.rs)
  src/boot.rs     the boot manifest: the boot tasks, their privileges and the handles each starts with
  src/cap.rs      handles (and their names), endpoints (boot and run-time)
  src/trace.rs    the IPC trace ring
  The PC platform (src/platform/):
    acpi.rs       the static ACPI tables: MADT, FADT, MCFG, HPET (parsed by hw::acpi)
    pci.rs        PCI enumeration, device claims, BAR mapping, MSI and MSI-X, the DMA pool
    firmware.rs   the ACPI server's privileges: heap, firmware memory, ports, PCI config by address
    serial.rs     kernel log output: the early console (COM1, if there is one), the screen, the log ring
    fbcon.rs      the kernel's log on the framebuffer, and the panic screen
Cargo.toml   the workspace: the user crates, lib/ and the host tools (abi, tools/kx, tools/config, tools/gfxref),
             one lock file and one target/; the kernel and loader build in their own folders
user/        user space, a crate per program
  ulib/          the runtime every program links: system calls, IPC, the entry point and
                 panic handler (lib.rs); console.rs, print! and the console client;
                 proto.rs, a typed client for each protocol; heap.rs, the global allocator
                 (the heap crate on mem_alloc); arch/x86_64.rs, the syscall instruction, rdtsc,
                 port I/O, the C memory functions
  ulib-virtio/   virtio devices: finding one, setting it up, its split virtqueues
  ulib-http/     HTTP/1.1 and HTTPS (rustls, ring) over the net server, for fetch and tpkg;
                 shim.rs, the C calls ring makes
  ulib-disk/     what whole-disk drivers share: the GPT, the kiln partition, lent buffers,
                 the disk protocol
  toolkit/       GUI programs' window, present, event loop and fonts (drawing is lib/gfx)
  build-support/ the build script every program shares: how it is linked, and its permissions
                 (Cargo.toml's [package.metadata.kiln]) as a .kx.manifest section
  pie.ld         linker script: static position-independent programs, a page per segment
  drivers/       the boot programs that drive devices
    console/     framebuffer + serial + PS/2 keyboard; font.rs, the 8x16 font (the kernel's too)
    edu/         QEMU's edu PCI device: MMIO, MSI and DMA
    xhci/        xHCI host controllers, USB boot keyboards, mice and HID pointers
    nvme/        NVMe, on ulib-disk: the controller, Identify and its queues
    rng/         the virtio entropy device, on ulib-virtio
    vblk/        the virtio block device, on ulib-virtio and ulib-disk
  services/      the boot programs that serve the rest
    net/         the network server: the virtio network card (on ulib-virtio) as smoltcp's
                 device, DHCP, DNS, TCP connections as handles
    ramdisk/     memory as a block device (16 MiB by default), its storage shared with fs
    fs/          the fs server: storage::fs over the fs protocol, its log on the ramdisk; also
                 the disk fs, its log on a disk's kiln partition (virtio's first, else NVMe's)
    names/       the name server
    input/       the input server: events from the drivers, queued per subscriber
    display/     the display server: takes the screen from the console, background, pointer
    init/        starts the services /etc/init lists (from /disk/bin if there, else the
                 ramdisk's /bin), with the handles it gives each
    acpi/        the ACPI server: uACPI's kernel API, events, the report; glue.c, its use
                 of uACPI (start-up, embedded controller, power button, lid, AC,
                 batteries, power-off)
    time/        the time service (in the initial ramdisk, started by init)
  apps/          in the initial ramdisk, started by init (in /etc/init's order) or by glaze
    glaze/       the shell: main.rs (the commands and help), line.rs (editing),
                 pipeline.rs (| and >), fs.rs (files and the current directory), and
                 cmds/, a file per service or kernel area (jobs, trace, wasm, disk, ...)
    ping/        IPC echo server
    filter/      a pipeline stage: upper, rev, grep or wc, by task name or argument (and shout)
    wasm/        the WebAssembly runtime server; samples/, the .wat modules glaze
                 carries and their assembled .wasm
    hello/       the test program, for run and start
    shell/       the desktop: icons, the taskbar, the start menu
    term/        the terminal: a glaze of its own, its console a text grid in a window
    explorer/    the file explorer: Documents, the disk and the system's files as a
                 list; makes, renames, copies, moves and removes; opens a file in the editor
    edit/        the text editor: a window on lib/edit with line numbers, a status line
                 that also asks for names, Ctrl+S/O/N/Z/Y/F/G/L; saves to /disk/home
    tpkg/        the package manager: install, remove, list
    (packages, built by make packages from server/recipes, not in the image:)
    demo/        a display client: a surface in shared memory, still or animated
    fonts/       the toolkit's first program: gfx's sample scene in a window
    widgets/     the toolkit's widgets: gfx's guest book in a window
    fetch/       HTTP and HTTPS client, on ulib-http
server/      tpkg-server (built on its own, std): FORMAT.md (the design), recipes/ (a
             package each), state/ (its CA and certificate, made by the first build;
             not in git); the repository goes to build/repo
initrd/      files for the initial ramdisk besides the programs: etc/init, etc/apps,
             etc/tpkg.conf (the package server; its CA, server/state/ca.pem, goes to
             /etc/tpkg/ca.pem)
kstd/        Rust's std on kiln (x86_64-unknown-kiln), for programs that need it: the target,
             the platform layer std gets (overlay/), its build (setup.sh, build.sh) and
             hello/, a program that uses it; built only with KSTD=1 (see kstd/README.md)
third_party/uacpi/ uACPI 7.0.0 (MIT), unchanged: include/ and source/ (see VERSION)
third_party/fonts/ Inter 4.1 and JetBrains Mono 2.304 (OFL), unchanged (see README.md there)
tools/acpi/        the test SSDT: a battery, an AC adapter and a lid
tools/genfont.py   renders the 8x16 console font from DejaVu Sans Mono
tools/wat2wasm.py  assembles WebAssembly text (stdlib Python): --samples, --check, --base64
tools/ktest/       the test harness (see Testing): machine sessions, the driver, and the tests by area
tools/qemu_test.py the main suite, in QEMU (make test)
tools/boot_test.py boots altered ESPs (missing or corrupt files)
tools/um_test.py   the tests for user mode: boot, ps, power-off, and the QEMU suite's tests that apply
tools/bochs.py     kiln in Bochs: run, debug, and a smoke suite
tools/kx/          host tools (kx-tools): elf2kx (ELF to KX), kxinfo, mkvol (the initial ramdisk)
tools/gfxref/      draws gfx's sample scene on the host: the text test's reference
tools/config/      the configuration's core (kiln.kconfig, .config, abi::config) and the terminal menu (kconfig)
tools/xconfig/     the configuration in a window (egui), with make's targets
kiln.kconfig       the build options (see Configuration)
```

The build has three independent parts:
- the user programs, which are static position-independent executables that
  `elf2kx` converts to KX images in `build/kx`. They are built for
  the host's own target, `x86_64-unknown-linux-gnu`, without `std`: the
  stable target whose prebuilt `core` uses SSE (`x86_64-unknown-none` is
  soft-float). Each program's build script (`user/build-support`) links it
  with lld against `user/pie.ld`, without the C start files or libraries,
  so nothing of Linux is used and ulib has the entry point and `memcpy`
  and its kin. As those flags are per program rather than in a
  `.cargo/config.toml`, the host tools share the workspace and link as
  usual;
- the kernel;
- the loader.

They are then copied onto the ESP:

```
build/esp/EFI/BOOT/BOOTX64.EFI   the loader (about 30 KB)
build/esp/kiln/kernel.elf        the kernel (about 110 KiB)
build/esp/kiln/*.kx              the boot programs: console, edu, xhci, acpi, ramdisk, fs, nvme, names, init, rng, vblk, input, display
                                 (edu, xhci, acpi, nvme, rng and vblk unless the configuration leaves them out)
build/esp/kiln/initrd.img        the initial ramdisk: a kiln volume holding /etc/init, the fonts in
                                 /fonts and, in /bin, glaze, ping, filter, time, wasm, hello (wasm
                                 and hello unless left out), shell, term, edit, explorer and tpkg
```

The initial ramdisk is built by `mkvol` (`tools/kx`), which writes the
programs in `INITRD_BIN` (Makefile; the configuration picks them) to `/bin`, the files
under `initrd/` to the same paths and the fonts to `/fonts`, with `storage::fs` itself, so the volume is
exactly what the fs server mounts. To change a program, replace its `.kx`
file (or rebuild `initrd.img`); neither the loader nor the kernel needs
rebuilding.

## Design

### Boot (UEFI)

`boot` is a UEFI application. It uses no crates, only about 250 lines of UEFI
struct definitions. It does the following:

1. Gets the GOP framebuffer. It may be anywhere in physical memory: on a
   laptop with a discrete GPU it is in the GPU's 64-bit BAR, far above 4 GiB.
   Its size is computed from the mode (stride × height × 4), because some
   GOP drivers report the whole BAR.
2. Reads `\kiln\kernel.elf` from the volume it was started from (the ESP).
   It checks the ELF (machine, segment bounds, entry point inside the code)
   and copies the segments into pages it allocates below 4 GiB. A bad or
   missing kernel gives a message and a halt, not a crash.
3. Reads every `\kiln\*.kx` into pages below 4 GiB. The kernel gets these as
   *modules* in `BootInfo`, each named by its file stem. The kernel looks the
   boot programs up by name, validates each one on every load as before, and
   never reuses those pages, so a restart reloads from the same copy. It
   also reads `\kiln\initrd.img`, if it is there, as the module `initrd`:
   the ramdisk's starting contents.
4. Builds page tables:
   - an identity map of 0–4 GiB, needed only for the moment CR3 switches
   - the same 4 GiB at `0xFFFF_8000_0000_0000` (the kernel's direct map)
   - the kernel image at `0xFFFF_FFFF_8000_0000`
5. Copies the UEFI memory map into a `BootInfo`. `BootInfo` carries a
   version number, and the kernel refuses a loader from a different build.
6. Calls `ExitBootServices` and jumps to the kernel with `rdi = &BootInfo`.
   From here on there is no console to print to, so the loader shows its
   progress as squares in the screen's top-left corner: red for each failed
   `ExitBootServices` attempt, yellow when boot services are gone, blue just
   before the jump. The kernel adds a green one as its very first act, then
   clears the screen for its log. On a machine without a serial port, the
   squares left on a frozen screen say where the boot stopped.

### Kernel

- **Memory.** Usable UEFI regions go onto an intrusive free list of 4 KiB
  frames. Each task has its own PML4. The lower half is private to the task,
  and the upper-half entries point at the kernel's shared, supervisor-only
  tables. User programs are KX images. Each time the kernel loads a task it
  picks a new random page-aligned base for the image between `0x400000` and
  1 MiB below `0x8000_0000` (RDRAND when the CPU has it, else the TSC) and
  applies the image's relocations; the stack (64 KiB unless the image asks
  for another size) sits below `0x8000_0000`.
- **Protection.** Kernel and user pages are W^X, with permissions taken from
  each segment: text is read-only and executable, rodata is read-only,
  and data, bss, stacks and the direct map are no-execute. CR0.WP makes
  read-only pages apply to the kernel too. SMEP stops the kernel from ever
  executing a user page, and SMAP from touching one outside the two checked
  copy functions in `syscall/mod.rs` (which bracket the copy with `stac`/`clac`).
  QEMU's default CPU lacks both, so the Makefile passes
  `-cpu qemu64,+smep,+smap`; the kernel enables each only if CPUID reports it. Each
  16 KiB kernel stack sits above an unmapped guard page. An overflow becomes a
  double fault on its own IST stack, which panics and names the task. NMI and
  machine checks also get an IST stack, because they can arrive in the first
  instructions of `syscall_entry`, before it has left the user stack.
- **Scheduling.** Preemptive round-robin with 10 ms time slices (`KERNEL_TIMESLICE_MS`),
  except that a task woken by its endpoint's timer runs next, at once, so a
  frame tick isn't kept waiting by busy tasks' slices (only a task blocked
  receiving is woken that way, so spinning never earns it). And
  *tickless*: there is no periodic timer interrupt. The TSC is the clock
  (kernel time is in nanoseconds), and the local APIC timer is armed in
  one-shot mode for the next moment the kernel has to act: the earliest
  timeout or sleep, and the end of the running task's slice if another task
  is ready to take over. With neither, the timer is off, and the CPU sleeps
  in `hlt` until a device interrupt. The kernel only ever moves the alarm
  earlier: one that is no longer needed goes off once and finds nothing to
  do, because cancelling it would cost a LAPIC write, and under KVM every
  LAPIC write is a VM exit (an IPC round trip would arm and cancel the slice
  timer once each, tripling its cost). The TSC's frequency comes from the
  CPU when it reports one: CPUID leaf 0x15 (crystal frequency × ratio), or
  that ratio with leaf 0x16's base frequency, the same rules as Linux. That
  is the case on recent Intel CPUs (this repository's development laptop, an
  i9-13900H, reports 38.4 MHz × 156/2 = 2995.2 MHz) but not under QEMU,
  which zeroes those leaves. Otherwise the kernel measures the TSC against
  50 ms of PIT channel 2, giving up after about a second if the PIT doesn't
  count, then against the ACPI PM timer (3.579545 MHz, its port from the
  FADT); with none of these, it panics and says so. The PIT comes before
  the PM timer as in Linux, and so that QEMU, which has both, tests both. The LAPIC timer is then
  measured against 10 ms of TSC. The PIT and its IRQ 0 are unused after
  boot, and the boot log names the clock's source. `stats` counts
  timer interrupts, and `spin` shows a busy task left alone until something
  else wants the CPU. Each task has its own kernel stack, and
  `switch_context` swaps callee-saved registers xv6-style. The idle task
  runs in ring 0: it hands the CPU to any task that became ready, then
  `sti; hlt`.
- **FPU.** User programs use SSE (and may use AVX), so each task has its own
  x87, SSE and AVX registers, saved in a 1 KiB area per task
  (`arch/x86_64/fpu.rs`). The kernel is built soft-float and never touches
  them, so they always hold the last user task's: a switch saves them only
  when a different user task is about to run, never for the idle task
  (a task that waits for an interrupt and runs again costs nothing). XSAVE
  saves x87, SSE and AVX (XCR0 enables no more, so the area stays at
  CPUID's 832 bytes); a CPU without XSAVE (QEMU's default `qemu64`) gets
  FXSAVE, x87 and SSE. A task starts, and restarts, with FNINIT's state and
  MXCSR 0x1F80 (every exception masked); one that unmasks an exception and
  raises it gets #MF or #XM, and is killed like any other fault. Under user
  mode each thread is a Linux process of its own, which Linux gives its own
  registers. Threads (see Threads) have save areas of their own too. The `fpu` test runs tasks that fill every register with
  values of their own and check them after each yield and sleep, then two
  that spin at once and are preempted mid-spin (the TSC jumps in a loop
  with no system calls), and checks that each started with the default
  state.
- **Kernel concurrency.** The kernel itself never runs with interrupts
  enabled, because every IDT entry is an interrupt gate. This single-CPU model
  is why global state is just `KCell<T>`.
- **System calls.** System calls use `syscall`/`sysret`. `rax` holds the
  number, `rdi`, `rsi` and `rdx` hold the arguments, and the result comes back
  in `rax`. `rcx` and `r11` are clobbered (the CPU uses them for the return
  address and flags), and every other register is preserved. The entry stub
  builds the same trap frame an interrupt would, so blocking and context
  switches work the same either way. It returns with `sysretq`, or with
  `iretq` if the return address isn't a canonical user address. There is no
  `int 0x80` gate any more.

| # | call | |
|---|---|---|
| 0 | `send(h, msg, timeout)` | through client handle `h`; blocks until the endpoint's owner receives |
| 1 | `recv(h, msg, timeout)` | on owner handle `h`; blocks until a message or IRQ arrives, returns a reply handle (0 for a one-way send or an IRQ) |
| 2 | `call(h, msg, timeout)` | send, then wait for the reply as one operation |
| 3 | `reply(r, msg)` | never blocks; uses up reply handle `r` |
| 4–5 | `yield`, `exit(code)` | `code` (0-255) is what `task_wait` returns; a boot task is restarted whatever it is, a restartable spawned task unless it is 0 |
| 6 | `irq_register(n, h)` | drivers only; binds IRQ *n* to the endpoint behind owner handle `h`, where it arrives with badge `IRQ_BADGE \| n` |
| 7–8 | `task_info(tid, info)`, `sysinfo` | for `ps` and `stats`; introspection only (`TASK_SELF` names the caller) |
| 9 | `map_framebuffer` | drivers only |
| 10 | `sleep(ms)` | blocks for at least `ms` milliseconds (0: yields; `TIMEOUT_NEVER`: for good) |
| 11 | `ep_create(protocol)` | a new endpoint speaking `PROTOCOLS[protocol]`, and an owner handle to it; it dies with its owner |
| 12 | `handle_mint(owner, rights, badge)` | a client handle for the owner's endpoint, in the caller's table; needs `mint` |
| 13 | `handle_dup(h, rights)` | a copy of client or memory handle `h` with at most `rights` |
| 14 | `handle_close(h)` | frees a slot; a server that won't answer a call closes its reply handle |
| 15 | `handle_info(h, info)` | kind, name, rights, badge, endpoint, protocol name and epoch of a slot; for a reply handle, how many times its call was replayed; whether an endpoint's owner is gone for good, or a task has ended and how |
| 16 | `trace(h, on)` | turns tracing of `h`'s endpoint on or off; needs `trace`. Returns whether it was on |
| 17 | `trace_read(h, out, cursor)` | up to 16 trace events of `h`'s endpoint from `cursor` on, the next cursor and how many events were lost; needs `trace` |
| 18 | `power(op)` | `POWER_RESET` (returns only if every method failed) or `POWER_OFF` (`E_UNSUPPORTED` where the kernel doesn't know the S5 sleep type); drivers only |
| 19 | `klog_read(cursor, buf, len)` | the kernel's log from byte `cursor` on (the last 16 KiB are kept); drivers only |
| 20 | `pci_info(index, out)` | the `index`th PCI function: address, IDs, class, BARs, MSI/MSI-X, owner; anyone |
| 21 | `pci_claim(index)` | make the device the caller's; PCI tasks only, `E_PERM` if another task has it |
| 22 | `pci_config_read(index, offset, size)` | 1, 2 or 4 bytes of a claimed device's configuration space |
| 23 | `pci_config_write(index, offset \| size << 16, value)` | the same, written; `E_PERM` for the BARs, ROM and MSI/MSI-X registers |
| 24 | `pci_map_bar(index, bar)` | maps a claimed device's memory BAR, uncached; returns its address |
| 25 | `pci_msi(index, h)` | delivers the claimed device's MSI (without MSI, MSI-X entry 0) to the endpoint owned through `h`; returns the IRQ number in its messages |
| 26 | `dma_alloc(pages, out)` | contiguous, zeroed DMA memory from the pool: its address and physical address; freed when the task dies |
| 27–31 | `mem_alloc`, `phys_map`, `port_io`, `pci_addr_config`, `irq_done` | a heap that only grows (anyone); the rest for the ACPI server |
| 32 | `spawn(args)` | starts a task from a KX image in the caller's memory, with a name, an argument string and up to 24 handles (each with rights it may go without); returns a task handle. With `SPAWN_RESTART` the kernel keeps a copy of the image and the handles, and restarts the task when it crashes. Tasks given the right only (init, and glaze, which init lets spawn) |
| 33 | `task_wait(h, ms)` | waits for the task behind task handle `h` (`WAIT`) to end; its exit status: the code, `EXIT_FAULT` or `EXIT_KILLED` |
| 34 | `task_kill(h)` | ends the task behind `h` (`KILL`), for good: a restartable task isn't restarted |
| 35 | `task_args(buf, len)` | the argument string the caller was spawned with |
| 36 | `initrd_read(offset, buf, len)` | bytes of the initial ramdisk image; anyone |
| 37 | `mem_create(pages)` | a memory object of up to 16384 zeroed pages (64 MiB), and a handle to it with `grant`, `WRITE` and `REVOKE` (see Shared memory) |
| 38 | `mem_map(h, first, pages)` | maps pages `first..first+pages` of the object behind memory handle `h` (`pages` 0: to its end), writable only with `WRITE`, never executable; returns their address |
| 39 | `mem_unmap(va)` | removes that mapping |
| 40 | `mem_revoke(h)` | needs `REVOKE`: unmaps the object from every other task and revokes every other handle to it; returns how many mappings it took back |
| 41 | `handle_find(name)` | the slot of the caller's handle called `name` (up to 8 bytes), or `E_NOENT`: how a task finds the handles it was given |
| 42 | `klog_serial(h)` | the kernel stops writing its log to COM1 and sends `IRQ_BADGE \| KLOG_IRQ` (32) to the endpoint behind owner handle `h` when the log grows; returns the log's end, to relay from. A panic, or the task's death, gives the port back to the kernel; drivers only (the console) |
| 43 | `notify(h, bits)` | needs a client handle with `R_SEND`; never blocks: ORs `bits` into the endpoint's pending ones, which its owner receives all at once as `IRQ_BADGE \| NOTIFY_IRQ` (33) with the bits in `args[0]` |
| 44 | `timer(h, first_us, period_us)` | arms the endpoint behind owner handle `h` to receive `IRQ_BADGE \| TIMER_IRQ` (34) after `first_us`, then every `period_us` (0: once; at least 100 µs), with the ticks since the last such message in `args[0]`, when the last of them was due in `args[1]` and when the next is in `args[2]` (ns since boot); the owner runs next when a tick wakes it; `TIMEOUT_NEVER` disarms it, as does the owner's death |
| 45 | `thread_create(entry, arg, stack_pages)` | another thread in the caller's task, at `entry` with `arg` in its first argument register, on a stack of its own (at most 256 pages, a guard below it); returns a task handle naming the thread (see Threads) |
| 46 | `thread_exit(code)` | ends the calling thread; from a task's first thread, the task |
| 47 | `futex_wait(addr, expected, timeout_ms)` | if the 32-bit word at `addr` (4-aligned) still holds `expected`, blocks until a thread of the task calls `futex_wake` on `addr` (0) or the timeout passes (`E_TIMEOUT`; `TIMEOUT_NEVER` waits for good); `E_AGAIN` at once if it holds anything else. The check and the block are one step |
| 48 | `futex_wake(addr, count)` | wakes up to `count` threads of the caller's task blocked in `futex_wait` on `addr`; returns how many |
| 49 | `set_tls(base)` | sets the calling thread's thread pointer (x86_64 FS base, what `%fs:0` reads) to `base`, a user address below 2^47; each thread has its own, starting at 0, kept across context switches. The program makes the block itself (`user/pie.ld` brackets `.tdata`/`.tbss` and has a `__tls_info` table); `E_UNSUPPORTED` under `um` |

Timeouts are in milliseconds. A wait lasts at least the timeout, and ends
as soon after as the one-shot timer's interrupt can be taken (well under a
millisecond in QEMU). `TIMEOUT_NEVER` waits
forever. 0 fails with `E_TIMEOUT` instead of blocking, which isn't allowed for
`call`. A `call` timeout covers the whole operation, reply included. If it
expires after the server took the message, the server's late `reply` gets
`E_NOT_WAITING`.

**One wait, several sources.** A server that must hear from clients, from
a timer and from servers it must never block on (a compositor: its
clients' calls, a frame tick, the input server) waits on one endpoint for
all three. `notify` posts bits on an endpoint without blocking, and the
endpoint's own `timer` ticks; both arrive like interrupts (badge
`IRQ_BADGE | n`), pending until the owner receives, so many notifications
or ticks become one message carrying them all. Neither needs a thread or
a timeout loop.

**Frame timing.** A 60 Hz `timer` is the frame tick (there is no vsync
without virtio-gpu). Its ticks are due on a fixed schedule, each a period
after the one before, however late the owner gets to them, and each
message says when its last tick was due and when the next is, so a client
times a frame by the schedule rather than by when it woke. Under KVM a
tick reaches its owner within about 0.3 ms idle (the CPU wakes from `hlt`)
and within 10 µs beside busy tasks. Wall-clock time comes from the time
service.

**IPC** is synchronous and rendezvous-based, in the style of L4/QNX, with
fixed 256-byte messages copied by the kernel. A message carries a badge, a
label, four argument words, two handle slots and 192 bytes
of data.

**Handles and endpoints.** Tasks don't name each other by task ID: no IPC
call takes one, `abi` defines no task numbers, and a server can't choose
which client to receive from, only which endpoint. Task IDs appear only in
`ps` and the kernel's log. Each task has a table of 64 handles
(kiln.kconfig's `TASK_HANDLES`), and IPC goes
through them:

- an *owner* handle receives on an endpoint;
- a *client* handle sends or calls to one, and stamps every message with the
  handle's *badge*, so the server knows who is asking (glaze's handles carry
  the badge `'glaze'`);
- a *reply* handle answers one call. `recv` puts it in the server's table when
  the message came from a `call`, and `reply` uses it up. If the caller timed
  out or died in the meantime, `reply` gets `E_NOT_WAITING`, and a reply
  handle nobody answers is reclaimed when the table fills up;
- a *task* handle names a task its holder spawned (see Spawning tasks);
- a *memory* handle names a memory object (see Shared memory).

Each handle also carries rights: `send`, `call`, `recv`, `mint`, `grant` and
`trace` (see below), plus up to eight protocol rights such as the console's `POWER` (reboot and
power off). The boot tasks come from a *boot manifest*, one table in
`kernel/src/boot.rs`: each task's program, endpoint protocol, privileges
(driver, PCI, ACPI, spawn), whether kiln.kconfig loads it, and the handles
it starts with. Its task number is its place in the table, and its
endpoint the next boot endpoint; nothing else names either, and the
kernel's build checks the table (unique names, handles only to tasks with
an endpoint). A restarted boot task gets its manifest handles again, and a
restarted spawned task the handles it was spawned with.

Every handle a task starts with has a *name* of up to 8 bytes (`self` for
its own endpoint, `console`, `names`, `time`, ...), and a task finds its
handles by name (`handle_find`), never by slot number: the boot manifest
names a boot task's, its spawner a spawned task's, and `handles` shows
them. ulib finds `self` and `console` before `main` (`service()`, and
where `print!` goes). A handle made or received at run time (a `dup`, a
mint, one passed in a message) has no name. glaze takes a name wherever it
takes a slot: `call ping BEGIN`, `dup console call`, `+fs`.

Endpoints outlive the instances of their owner. When a server crashes and
is restarted, its endpoint stays, with its *epoch* (shown by `handles`) one
higher. Clients blocked sending to it whose message it never took keep
waiting, and the new instance receives them. Clients waiting for a reply get
`E_DEAD` (in a multi-state protocol their handle becomes uncertain, since
the server may have acted on the request), unless their call is replayable
(see below). Every client handle keeps
working. `call ping CRASH` makes the ping server fault, to try it.

An owner can *mint* client handles for its endpoint, each with its own badge
and rights. Any client handle can be copied with *dup*, but rights only
shrink: glaze can make a console handle without `POWER`, and nobody can add
it back. A message passes up to two client (or memory) handles in
`handles`: each needs `grant`. The kernel copies them into the receiver's table and rewrites the
slots to the receiver's numbers. The sender keeps its own handle. Delivery is
all or nothing: if the receiver's table can't take every passed handle plus
the reply handle, the message fails with `E_NOSPACE` and nothing is copied. A
minted, copied or passed handle starts its own protocol session in state 0.
Creating new endpoints at run time comes later.

**Protocols.** Each endpoint has a protocol: rules saying which label a
client may send in which state, whether as a `call` or a one-way `send`,
which protocol right it needs, and the state it leads to. Each protocol is
a module of `abi::proto` (`proto::time`, `proto::fs`...) holding its
labels, rights, states and rule table, and the encoding of its replies
that carry several values (`time::Now`, `fs::get_stat`), which the server
and its clients share. `ulib::proto` adds a client function per request,
so no program builds a request by hand: `proto::time::now(h)` gives the
time and its date, `proto::fs::open(dir, path)` a handle and what it is.
Each returns a `proto::Error` when it fails: the kernel's error (`E_DEAD`
from a dead server) or the server's, with its reason where the protocol
gives one (a wasm trap, a date that won't parse).
The kernel checks every message before delivery. A label with no matching
rule, or sent with the wrong operation, fails with `E_PROTOCOL`, and a
missing protocol right fails with `E_PERM`; either way the server never
sees the message. State is kept per client handle. A one-way send moves it
when delivered, and a call moves it when answered with a non-error label.

- `console` has one state, so it enforces the label set and the `POWER`
  right on `REBOOT` and `POWEROFF`.
- `ping` is a two-state test protocol: idle `BEGIN`→ session `END`→ idle,
  with `ECHO`, `DROP` (never answered) and `RESET` allowed in any state.
- `pipe`, spoken by the filter servers: `CONNECT` (needs the `WIRE` right)
  while idle, idle `OPEN`→ streaming, `DATA` only while streaming, and `END`
  back to idle from any state (see *Pipelines*).
- `wasm`, spoken by the WebAssembly runtime: `BEGIN` from any state →
  loading, `CHUNK` only while loading, `RUN` → loaded, and `RUN` again
  while loaded (see *WebAssembly tasks*).

If a call is delivered but never answered (it timed out, or the server
died) in a protocol with more than one state, the kernel can't know
whether the server acted on it. The handle becomes *uncertain*: only
any-state rules match until one sets a known state again (`RESET` for
ping). glaze's `handles` shows each handle's state.

**Replay after a restart.** A rule can mark a call as safe to perform twice
(`OP_REPLAY`). If the server dies holding such a call and is restarted, the
kernel doesn't fail it: it puts the caller back in line on the endpoint, and
the new instance receives the same message again, passed handles included.
The caller just gets the answer, and its handle's state moves as for any
answered call. The original timeout still applies. A call is replayed at
most once (`MAX_REPLAYS`), so a request that kills its server every time
ends in `E_DEAD` instead of a crash loop. The server can tell a replay:
`handle_info` on the reply handle reports how many times the call was
replayed, so it can skip side effects a dead instance may already have had.
The console's `READ` and `CLEAR` replay; `WRITE` doesn't, since it could
print twice. In ping, `ECHO`, `RESET` and `FLAKY` replay, but not `BEGIN`,
`END` or `CRASH`. `call ping FLAKY =1` makes ping crash once on the call and
answer the replay; `=2` crashes the replay too, and the call fails.

**Pipelines.** glaze composes servers like Unix pipes, but the stages are
servers wired together with handles, and text moves between them as IPC
calls rather than through byte-stream buffers. Four tasks init starts,
`upper`, `rev`, `grep` and `wc`, run one `filter` program that picks its job
by its argument, each with an endpoint that speaks `pipe`. For `ps | grep recv | wc`,
glaze:

1. wires the chain from the end. It `CONNECT`s `wc` to a copy of its console
   handle without `POWER`, then `grep` to a copy of its `wc` handle without
   `WIRE`, with `recv` as `grep`'s arguments. Each filter keeps the handle
   it was passed as its downstream. Since connecting needs `WIRE`, which
   the copies lack, no filter can rewire another.
2. `OPEN`s `grep`, which opens `wc` before answering, so the whole chain is
   streaming.
3. points its own `print!` output at `grep` and runs `ps`. Each write
   becomes a `DATA` call. `grep` passes matching lines to `wc` as `DATA`
   calls of its own, and the last stage writes to the console: `DATA` is
   the same label as the console's `WRITE`, so a console handle is a valid
   downstream.
4. `END`s the stream: each stage flushes what it holds (a partial line,
   `wc`'s counts), ends its downstream and lets go of it.

Because every hop is a call, a stage answers only after everything
downstream has taken the text, so a slow console holds the whole chain
back, and an error anywhere (a stage that died, a protocol refusal) comes
back up as the result of glaze's write. The kernel enforces the order
(no `DATA` before `OPEN`) through the pipe protocol, so the filters never
check it. Since each filter is one server, a filter appears at most once in
a pipeline. `trace` shows a pipeline's calls nested stage by stage.

**Spawning tasks.** The boot tasks are fixed in the boot manifest, but more
can start at run time. `spawn` takes a KX image from the caller's memory
(the kernel validates it and loads it at a random base, as it does a boot
program), a name, an argument string and up to 24 of the caller's
handles, which go into the new task's slots 1 to 24, each with a name and
with any rights the caller names taken away. A client or memory handle must carry `GRANT`
and is copied; an owner handle of an endpoint made at run time is moved, so
the new task receives on it. Nothing else reaches it: a spawned task is
never a driver, a PCI or ACPI task, and may spawn only if its spawner may
and asks. It goes into a slot after the boot tasks' (theirs are never
handed out), and its caller gets a *task handle*, which `task_wait`
waits on (it needs `WAIT`), with a timeout, for the exit status, and
`task_kill` (`KILL`) uses to end the task, wherever it is blocked. A task
handle with `grant` can be copied with fewer rights (`handle_dup`) and
passed on, in a message or to a task being spawned, so a session manager
can end apps another task started: in glaze, `run +%1 hello end` gives
hello job 1's handle, and hello kills it. When a spawned task ends, the
kernel marks every task handle to it, in any table, with how, so a later
wait still gets the status, and the slot's serial number changes, so a
stale handle never names its next tenant.

A spawned task isn't restarted when it dies, unless its spawner asks for
`SPAWN_RESTART`. Then the kernel copies the image into memory of its own
(the spawner's may change or go) and keeps the handles it gave the task.
When the task crashes, it is restarted as a boot task is: from that copy,
at a new base, with those handles again, its restart counted in `ps`. The
endpoints it was given owner handles to are kept, like boot endpoints:
their epoch goes up, clients' handles keep working and calls the dead
instance took are replayed. Its task handles name it through the restarts.
It ends for good when it exits with 0 or is killed (or can't be restarted);
then the kernel frees the copy and its kept endpoints die. Such a task
can't be given memory or task handles (the kernel would have to keep the
object too, or a copy that never learns its task ended), and a kept
endpoint's owner handle can't be moved on.

**Crash loops.** A restartable task (boot or spawned) that dies within
`RESTART_STABLE_MS` (500 ms) of starting is in a crash loop: the kernel
frees what it held at once but waits `RESTART_BACKOFF_MS` (50 ms) before
restarting it, and twice as long each time it dies that soon again, up to
`RESTART_BACKOFF_MAX_MS` (5 s), saying so in its log. One that ran longer
is restarted at once. Callers wait meanwhile, as for any restart, and
killing it while it waits ends it for good.

`ep_create` makes an endpoint for any protocol. It belongs to its creator,
or to the task its owner handle is moved to, and dies with it: whoever is
blocked on it gets `E_DEAD`, as does anyone who sends to it later, and
`handle_info` reports it dead. Its slot (10 to 63) is reused only once no
handle names it (nor one the kernel keeps for a restart), so a handle to a
dead endpoint can't come to reach a new one; slots are handed out round
robin, so reuse comes late anyway.

**Shared memory.** Messages carry 192 bytes; for more, two tasks share
pages. `mem_create` makes a *memory object* of up to 16384 zeroed pages
(64 MiB: a 3840x2160 surface of 32-bit pixels is 32) and a memory handle
to it, with `grant`, `WRITE` and `REVOKE`. The handle is passed in
messages and to spawned tasks like a client handle (it needs `grant`), and
`handle_dup` narrows it: without `WRITE`, `mem_map` maps the object
read-only, and a write to it faults. `mem_map` maps the whole object or a
run of its pages. Mappings are never executable, and go in the task's 8
GiB shared-memory window from `0x600000000`, each at the lowest address
with room for it and 2 MiB of unmapped space after it, so running off its
end faults. A task has at most 32 mappings, and the window is big enough
that the largest object always fits however the others lie. The kernel
counts references: one per handle, wherever it is, and one per mapping.
The pages go back when the last of them does, so a mapping keeps working
after its handle is closed, and nothing is freed while anyone can still
reach it. A task's mappings are dropped when it dies, and its handles
with its table. Each task may have 32 objects alive that it made, wherever
their handles went, so no task can fill the kernel's table of 256. An
object's frames are listed in pages of their own, 512 to a page, so the
table stays small however big the objects are. `stats` counts objects and
their pages.

`mem_revoke` takes an object back from everyone else, for a display
server whose client died or whose buffer was resized: it needs `REVOKE`
(`handle_dup` can leave it out of the copies given away). Every mapping of
the object in another task is unmapped, and every other handle to it, in
any table, is *revoked*: it stays in its slot, so its number isn't reused
under the task, but holds no reference, and mapping, copying or passing it
fails with `E_DEAD` (a handle revoked while its message waited to be
delivered arrives revoked). A task that touches a mapping it lost faults:
a well-behaved client unmaps a buffer when asked, and revoking is for
those that don't. The revoker's own handle and mappings stay, and the
pages go once it lets them go. (The other tasks' address spaces aren't
loaded on the one CPU, so no TLB holds their entries; with more CPUs this
would need a shootdown.)

Programs come from the file system. The build makes an *initial ramdisk*,
a kiln volume holding `/etc/init` and, in `/bin`, glaze, ping, filter, time,
wasm and hello; the loader reads it, the kernel hands it to whoever asks
(`initrd_read`), and the ramdisk starts out holding it, so the fs server
mounts it instead of a new volume. `init` reads `/etc/init`, where
each entry names a service, its protocol, a program, options and arguments.
For each it makes an endpoint, and spawns the program with the handles the
entry gives it. The program is `/disk/bin/<program>.kx` if the disk volume
has it, else the initial ramdisk's `/bin/<program>.kx`: init holds its own
read-only handle to `/disk` (`diskfs`), so a newer build of a
service, or a program too big for the ramdisk, can live on the disk, and
`init: started ... from /disk` says which ones did. With no disk volume
(no disk driver, no kiln partition, or user mode) the disk fs isn't there
or answers at once, and everything comes from the ramdisk. Each handle
an entry gives is `NAME=HANDLE`: the program finds it by NAME, and the
handles fill its slots in the order listed. `self` is the owner handle of
its own endpoint. `@name` is one of the handles init holds only to pass
on, named so in the boot manifest: the shell's (its console with `POWER`,
edu, usb, acpi, the root directory with `WRITE`, the ramdisk, the disk,
the name server with `REGISTER`, `/disk`, rng, the virtio disk, the input
server, the display server with `SHOW`), each
given to init with `GRANT` added. A service listed above means a new
client handle to its endpoint, badged with this service's name. Each can
be narrowed (`/call,trace`). `restart` makes the task restartable, and `spawn` lets it
spawn. So the boot manifest no longer says who gets what: `/etc/init` does.

```
ping     ping      ping     restart private self=self
upper    pipe      filter   restart private self=self  upper
...
shout    pipe      filter   upper
time     time      time     restart private self=self
glaze    glaze     glaze    restart private spawn mem=256
         console=@console/call,grant,trace,POWER  ping=ping/send,call,grant,trace  self=self
         upper=upper/call,grant,trace,WIRE  ...  diskfs=@diskfs/call,grant,trace,WRITE
         rng=@rng/call,grant,trace  time=time/call,grant,trace,SET  vblk=@vblk/call,trace
```

An entry that gives no handles gets its endpoint (`self`), init's console
(`console`) and the name server without `REGISTER` (`names`), and unless it is `private`, init registers a client
handle to its endpoint under its name; `mem=MiB` sets its memory limit
(see Memory limits). The `names` server keeps
those handles: `REGISTER` (which needs a right only init and glaze have)
stores one under a name, and `LOOKUP` hands out a copy. So `/etc/init`'s
`shout pipe filter upper` starts a fifth filter, in upper-case mode, that
any task can find: `echo hi | shout`. glaze does the same with `serve`, and
runs plain programs with `run` and `start`; `-r` makes any of them
restartable. A restarted init skips the services still running.

The name server holds the registrations in its own handle table, so a
restart loses them; a name whose endpoint has died is dropped the next time
anyone asks. A registrar learns of a restart with `WATCH`, a call the
server never answers: when the instance dies, the kernel fails it with
`E_DEAD` (it isn't replayed). init keeps the handles it registered and
watches, so after `names crash` it registers its services again; what
glaze registered with `serve` is lost.

**Memory limits.** Every spawned task has a memory limit
(`TaskInfo::mem_limit`), which `ps` shows in pages (`LIMIT`, `-` for the
boot tasks, which have none) beside what counts against it (`MEM`): its
image and stack, its heap, and the memory objects it made that are
alive. Past it, `mem_alloc` and `mem_create` fail with `E_LIMIT`, and a
program whose image and stack wouldn't fit isn't loaded (`spawn`:
`E_LIMIT`). A spawner sets it (`SpawnArgs::mem_pages`; 0 for
kiln.kconfig's `TASK_MEM_MIB`, 64 MiB), never higher than its own: init
gives glaze 256 MiB (`mem=256` in `/etc/init`), glaze its programs the
default or less (`run -m <MiB>`). A restart starts the count again.

**Threads.** A task may run up to 16 more threads (`MAX_THREADS`) beside
its first: `thread_create` starts one at an address with one argument,
on a stack of up to 1 MiB that the kernel maps with at least 1 MiB
unmapped below it (in the upper half of the heap window, where
`mem_alloc` never reaches), so running off it faults. A thread is a
task slot of its own: its registers, kernel stack, FPU state, IPC state
and CPU time are its own, and the scheduler runs it like a task (there
is one CPU, so a task's threads take turns). Everything else is its
task's: the address space, the handle table, the memory limit (stacks
count against it), the privileges. Any thread may receive on the task's
endpoints and answer the calls another received; a call may go to an
endpoint of the caller's own task, when another of its threads can
receive it. `thread_create` returns a task handle naming the thread:
`task_wait` waits for it, and `task_kill` ends that thread alone. A
thread ends by `thread_exit` (or returning, in ulib); `exit`, a fault or
a panic in any thread ends the task, and every thread with it, and a
restartable task restarts with one. `ulib::thread::spawn(pages, closure)`
runs a closure in a new thread and `join` waits for its status;
`thread::Lock` guards shared data (a thread that finds it taken yields,
since the holder may have been preempted), and ulib's heap is behind
one.

**The heap.** Programs can use `alloc` (`Vec`, `Box`, `String`,
`BTreeMap`...): ulib's global allocator (`ulib::heap`) is the `heap` crate over
`mem_alloc`, the system call that grows a task's memory (zeroed pages from
`0x4_0000_0000`, up to `HEAP_MAX`, 64 MiB). Requests up to 2 KiB,
alignment included, come from eight power-of-two size classes, each a free
list of blocks carved from whole pages; bigger ones take whole pages from
a list of free runs kept in address order, first fit from the end of a
run, joined again with their neighbours when freed. Rust's allocator says
the size of a block when it frees it, so blocks carry no header. The heap
grows by at least 64 KiB at a time and never gives memory back: the
kernel frees it when the task ends. `try_reserve` and the like report
running out; anything else panics, and a panic ends the task with exit
status 101 (Rust's). A task's threads share it, behind a lock. The ACPI
server keeps uACPI's namespace on it.

**WebAssembly tasks.** The `wasm` task is a runtime server that runs WebAssembly modules sent
to it over IPC. A client sends a module in 192-byte `CHUNK`s after a
`BEGIN`, up to 32 KiB, then `RUN`s an export with up to three integer
arguments, a fuel budget and a handle for the module's output. The server
checks the module the first time it runs (sections, types, imports, every
function body decoded and its blocks matched), gives it fresh memory,
globals and data on every `RUN`, runs its start function and then the
export, and answers with the result and the fuel used, a trap (`E_TRAP`,
with the reason), or `E_INVAL` with what is wrong with the module.

It runs the integer part of WebAssembly 1.0: i32 and i64 with every integer
instruction and the sign-extension operators, functions and calls, blocks,
loops, `if`, `br_table`, locals and globals, one memory of up to four 64 KiB
pages with `memory.grow`, data segments and a start function. A module can
import two host functions, `env.print(ptr, len)` and `env.print_i64(v)`,
which write to the output handle. Floats, tables (`call_indirect`), multiple
results and later proposals are refused at the check. The module, its
memory and the interpreter's value, label, local and call stacks are
fixed-size buffers (written before programs had a heap). The interpreter
decodes instructions in place, with a side table, built at the check, that
gives each block's `else` and `end`; under KVM it runs about 80 million
instructions a second.

A module is confined twice. The interpreter checks every load and store
against the module's memory, bounds every stack (512 calls deep), and
counts fuel, so a module that loops forever runs out (50 million
instructions by default). Each of those is a trap that ends the `RUN`, and
the server goes on to the next request. Behind that, the server is an
ordinary task with only its own endpoint: if the interpreter itself had a
bug, the module could at worst crash the server, which the kernel restarts.
And all a module can reach is the one output handle it was given, a copy of
glaze's output without `POWER` or `WIRE`, which the server closes after the
`RUN`. When that handle is a pipe, the server opens a session of its own
(protocol state is per handle) that joins the stream glaze opened, so a
module can be a pipeline's source: `wasm run primes 1000 | wc`.

The samples are written in WebAssembly text in `user/apps/wasm/samples/`. No wasm
toolchain is needed: `tools/wat2wasm.py` assembles the text format's
common subset, and the `.wasm` files are committed. `ops.wat` holds 374
integer expressions with the values V8 computed for them, so `wasm run ops`
compares kiln's interpreter with a production engine instruction by
instruction.

**IPC tracing.** The kernel can record what happens to every message sent
to an endpoint: a client sends a call or a one-way send (with its handle's
protocol state before and after), the protocol refuses one, the server takes
it (and whether it is a replay), the server answers, the call fails
(`E_TIMEOUT`, `E_DEAD`, `E_NOSPACE`, and the handle's state afterwards), the
kernel replays it for a restarted server, a reply comes too late, or an
interrupt arrives. Events carry a sequence number, a TSC timestamp, the
client and server tasks, the badge, the label, `args[0]` and the client's
call number, which ties a call's events together. They go into one ring of
the last 256 events in the kernel (`IPC_TRACE_RING`).

Tracing is a capability like everything else: a handle with the `trace`
right turns it on for its endpoint and reads that endpoint's events, from
every client, so it reveals badges and labels and is granted on purpose.
`/etc/init` gives it to glaze's console and ping handles; an owner can
mint it, and `dup` can drop it. A reader keeps a cursor (passing `u64::MAX`
skips to the present) and is told how many events the ring overwrote before
it got to them. An endpoint that isn't traced costs one flag test per
message. glaze decodes events with the endpoint's protocol, so labels and
states appear by name, and pauses tracing while it prints so that the
printing doesn't trace itself.

A server does `recv(service())` followed by `reply`, and a client uses
`call`. The console uses a *deferred reply* for `console::READ`: it keeps the
reader's reply handle and replies only when a key arrives. Its input
buffer holds 256 bytes; when it is full, the console leaves serial input in
the UART instead of dropping it, so QEMU waits, and text pasted faster
than glaze reads it (such as a module for `wasm load`) arrives whole.

**Drivers in user space.** The console task gets three privileges:

- IRQs 1 (keyboard) and 4 (COM1), bound to its service endpoint and
  delivered there as IPC messages. An interrupt that arrives while the
  console isn't receiving waits on the endpoint, so it survives a console
  restart too.
- I/O-port access through the TSS I/O permission bitmap. The kernel switches
  the bitmap on and off per task, so glaze gets #GP if it tries `out`.
- the framebuffer mapped into its address space, page by page and
  write-combining (the kernel sets PAT entry 1 to WC). The console keeps a
  copy of every character cell and redraws from it, scrolling included: it
  never reads the framebuffer back, which on a real GPU means slow reads
  across PCIe.

**A fast or a slow serial port.** QEMU's UART takes each byte at once, so
the console writes it and moves on. A real 16550 (or Bochs's) sends at
115200 baud, about 87 µs a byte, and waiting for each one would keep the
console busy for most of every line glaze prints. The console tells them
apart by the UART's own behaviour: after each of its first bytes it reads
the line status, and if the transmitter is still busy three times in a
row, it switches to interrupts. From then on its output goes into an
8 KiB ring, the FIFO (16 bytes, where the UART has one) is filled on each
transmit interrupt, and `WRITE` returns at once. A full ring falls back to
waiting byte by byte, and reboot and power-off drain the ring first.

The kernel's own log would then cut into the middle of queued lines, so
on that switch the console takes the port over with `klog_serial`: the
kernel stops writing COM1 and notifies the console (as interrupt 32) when
its log grows, at the end of a trap or before it schedules, never while
it holds a lock. The console reads the new lines with `klog_read` into the
same ring, so the two come out in order. A panic takes the port back and
writes to it directly, as does the console's death.

**PCI drivers in user space.** The kernel lists the PCI functions at boot,
reading configuration space through the ACPI MCFG's window (ECAM), which
it maps uncached in its own half, or through ports 0xCF8/0xCFC on a machine
without one. It sizes each BAR and finds the MSI and MSI-X capabilities. The boot log
names each function by vendor and class (`01:00.0 10de:2860 NVIDIA VGA
display controller`), gives each bridge's bus range, and says when nothing
answers behind a bridge (an empty slot, or a device that is powered off).
Anyone may list the devices (`pci_info`); a task with the PCI privilege
(only the drivers `edu`, `xhci`, `nvme`, `rng` and `vblk`,
which have no I/O ports or ISA IRQs) may also:

- claim a device, which no other task can then claim;
- read its configuration space and write it, except for the BARs, the
  expansion ROM and the MSI and MSI-X capabilities, which stay the
  kernel's (`E_PERM`);
- map a memory BAR into its address space, uncached; the pages holding the
  device's MSI-X table or pending bits map read-only;
- have its MSI delivered to an endpoint it owns, as messages like the
  console's IRQs (vectors 64-79, IRQ numbers 16-31). A device without MSI
  gets MSI-X instead: entry 0 aimed at the vector, every other entry
  masked. The kernel maps each MSI-X table into its own half at boot
  (`MSIX_VIRT`), so it alone writes it: a driver that could would be able
  to aim its device's interrupts at any vector;
- allocate DMA memory: physically contiguous, zeroed pages from a 4 MiB pool
  the kernel sets aside at boot below 256 MiB (QEMU's edu device can only
  address 28 bits).

When the owner dies, the kernel turns the device's bus mastering and MSI
(or MSI-X) off
before it frees the task's DMA pages, so the device can't write into pages
that go to someone else; the log says what the device reports afterwards.
The restarted driver claims the device again. QEMU's `edu` device (`make
test` adds it, and an xHCI controller) shows all of it: the edu driver
checks its registers through the mapped BAR, has it compute 10! and waits
for the MSI, and has it copy a page from memory into the device and back out
by DMA.

**virtio.** `ulib-virtio` is the part every virtio driver shares, on
`hw::virtio`'s layouts. It drives modern virtio 1.x PCI devices (and
transitional ones, through their modern side): it finds the device's
vendor-specific capabilities (the common configuration, where to notify,
the device's own configuration), maps the BARs they point into, resets the
device, negotiates features (VERSION_1, and what the driver asks for of
what is offered), and has its interrupt delivered: MSI-X entry 0, which
the device's configuration changes and every queue share. Its queues are
split virtqueues of up to 256 entries in DMA memory: a driver submits a
chain of buffers, notifies, and on the interrupt takes back the chains the
device has used, with how many bytes it wrote. The bookkeeping is
`hw::virtio::Ring`, so the host tests run it too. It keeps the free
descriptors as a list, knows which chains the device holds (a used entry
naming any other is skipped and counted), and keeps the order the spec asks
for with compiler fences (x86 doesn't reorder stores with stores) and a
full fence before each notify. Packed rings, event indexes and indirect
descriptors aren't done yet, so they are never negotiated.

The first driver on it is `rng`, for a virtio entropy device (`make test`
and `make run` add `-device virtio-rng-pci,disable-legacy=on`). Each READ
gets a queue entry of its own and is answered when the device has filled
it, so several clients' reads can be in flight at once; one more than the
queue holds gets `E_FULL`, and a count outside 1 to 192 gets `E_INVAL`
with the reason. Its self-test fills the whole queue with one
notify, three rounds over.

**Network.** One boot task, `net`, is the whole network: the driver for a
virtio network card and the IP stack, smoltcp, over it (`make run` and
`make test` give QEMU `-netdev user`, its user networking: a NAT to the
host's network, with a DHCP server, a DNS server at 10.0.2.3, and the host
at 10.0.2.2). The card has two queues, frames in and frames out, each
buffer a 12-byte virtio-net header and up to 1514 bytes of frame; no
offloads are asked for, so the header going out is all zero and smoltcp
does every checksum. The receive queue is kept full; a frame the device
filled is copied out and its buffer goes straight back. smoltcp's `Device`
is the two queues: a frame to send gets a free buffer, or is dropped when
the queue is full (TCP sends it again).

The server's loop polls smoltcp, then answers what can be answered, then
waits for a message, the card's interrupt, or the moment smoltcp next needs
to run (a retransmission, DHCP's renewal), whichever comes first. Its clock
is the TSC, from the rate `sysinfo` gives once, so a poll costs no system
call. DHCP sets the address, the default route and the DNS servers;
RESOLVE asks those for a name's A records. CONNECT opens a TCP connection
(64 KiB in, 32 KiB out) and answers once it is up, with a handle the server
minted for it (its badge names the connection and a generation, so a handle
to a connection that was closed, or to one from before a restart, names
nothing). Calls on it move the bytes: SEND and RECV in the message (192
bytes), SEND_MEM and RECV_MEM through a memory object the caller lends,
mapped for the copy. A call that has to wait (for the connection, for data,
for room, for DHCP or DNS) is kept with its reply handle and answered from
the loop, or with `E_TIMEOUT` at its deadline; one call at a time per
connection. CLOSE lets smoltcp send what is buffered and the FIN, and frees
the connection when that is done. Crashed, the server comes back with no
connections: it resets the card and asks DHCP again.

`fetch` is an HTTP/1.1 client (`ulib-http`, which tpkg uses too): it resolves the URL's host, connects, sends
a GET and reads until the response is whole (by its Content-Length, its
last chunk, or the end of the connection). Over `https:` the bytes go
through rustls, the TLS library (1.3 and 1.2), with ring's cryptography,
in rustls's unbuffered form, which needs no `std`: it says what it needs
next (bytes to send, bytes in, data to hand over) and fetch does it. The
server's certificate is checked against the web's root authorities
(`webpki-roots`), or only those in `--ca`'s file, for the CMOS clock's time,
and for the URL's host name or address. ring is partly C and assembly; it
is built without the stack protector (`.cargo/config.toml`: a task has no
thread pointer for the canary), and its random numbers come through
getrandom, which on Linux makes a `getrandom` system call. kiln has no C
library, so `ulib-http/src/shim.rs` gives it the handful of C calls it makes:
the system call is answered from RDRAND (or the entropy driver, with
`+rng`, on a CPU without it), and the rest fail.

**Packages.** The image holds the base system: the servers, drivers and
services, glaze, the shell and the terminal. Everything else is a package,
installed by `tpkg` from a server on `/disk` (the design, with the format,
is `server/FORMAT.md`). A package (`.tpk`) is a header, its metadata as
text (name, version, description, what it needs, its apps) and its files,
each with its SHA-256 and the whole hashed; programs go to `bin/` (and must
be valid KX images), data to `share/<package>/`, nothing else. The server's
`/index` lists each package's metadata, file, size and SHA-256. Trust is
HTTPS: `/etc/tpkg.conf` names the server and the CA it is checked against
(the build makes one, `server/state/`, and puts it in the image). An
install plans the packages (what it needs first, a cycle or a missing
dependency refused before anything is fetched), fetches and checks every
one against the index and in full, and refuses a file that is there
already; then, for each, it writes the files as `<path>.tpkg-new`, its
record (`/disk/var/tpkg/<name>`: the metadata, explicit or a dependency,
the package's hash and each file's), and renames the files into place.
`tpkg upgrade` plans the newest versions the same way, upgrading too-old
dependencies rather than refusing them; the record, written aside and
renamed over the old one, lists the old files the new version drops
(`removing`), deleted once the new files are in place. Every run first
puts right a stop partway: a `.tpkg-new` file whose SHA-256 is what the
record says goes into place, any other is deleted (the old version
stands); a package with a file missing is undone; `removing` files are
deleted. The shell reads the records' `app` lines for its menu and icons
(again each time the menu opens), and runs those apps from `/disk/bin`, as
glaze's `run` and init do. `tpkg-server` (`server/`, std, outside the
workspace) builds packages from recipes (TOML: the metadata and which
build files go where), writes the index, checks a package, and serves the
repository over HTTPS (rustls).

**Time.** The kernel reads the CMOS clock once at boot (twice over, until
two reads agree, so an update between registers can't give a time that
never was), and `sysinfo` reports what it said and when. The `time`
service (started by init) counts on from there with the kernel's
uptime, to the nanosecond. It also shows dates for any i64 of seconds since
1970, from 292277022658 BC to 292277026596 AD, in the proleptic Gregorian
calendar (today's leap years carried back, as ISO 8601 does) with years
written the usual way: 1 BC is followed by 1 AD, with no year 0. It reads
dates back as well. glaze's handle has the `SET` right, which setting the
clock needs, so `time set 500 BC` makes it 500 BC, and the clock runs on
from there. Set two seconds before the last second an i64 holds, it runs
on into 292 billion BC.

**USB keyboards.** The `xhci` driver takes each xHCI controller
from the firmware (the legacy-support handoff, which also stops the
firmware's SMIs), resets it, and gives it a command ring, one event ring
and the device context array in DMA memory. It reads the supported-protocol
capabilities to know which ports are USB 2 (they need a port reset) and
which USB 3. For each connected port it enables a slot, addresses the
device, reads its device and configuration descriptors (fixing endpoint 0's
packet size for full-speed devices first), and lists it. A HID keyboard
with the boot protocol (the laptop's internal one is a full-speed ITE
keyboard on root port 9 of the chipset's controller) gets its configuration
set, the boot protocol selected and its interrupt endpoint configured, with
eight report buffers queued. Each report (modifiers and up to six keys) is
compared with the last: new keys become characters (US layout: shift, caps
lock, Ctrl-letter as control codes, the keypad), a key held repeats after
500 ms every 33 ms, and the bytes go to the console as `console::INPUT`, so
glaze reads them like PS/2 or serial input. Only a handle with the INPUT
right may send that, and only the driver has one. Interrupts arrive as MSI
or MSI-X messages; a controller with neither is polled every 8 ms. Devices plugged in
later are brought up on their port-change event, and unplugged ones are
dropped. A mouse with the boot protocol gets the same (buttons and X and Y
motion as signed bytes). Another HID pointer, such as QEMU's usb-tablet, is
left in the report protocol: the driver fetches its report descriptor, and
`hw::hid` finds where the buttons, X, Y and the wheel are in its reports
(report IDs, logical ranges, absolute or relative). Hubs and storage are
only listed.

**Input server.** Every key down and up (modifiers as their usages,
0xE0-0xE7) and every pointer report also goes, as events of 16 bytes
(kind, code, value, x, y), to the `input` server (`proto::input::FEED`,
which only the USB driver may send), gathered into one message per round
of the event rings. A tablet's position is scaled to 0..32767. Up to four
subscribers each hand it a client handle to their own endpoint; each has
a queue of 256 events (the oldest go when it is full, and are counted),
and the server `notify`s a subscriber when its queue stops being empty, so
it never waits on one. The subscriber then `READ`s up to 12 events a call.
A subscriber that has died is dropped on the next feed.

**Display server.** The `display` server is the compositor. It
starts idle: the console has the screen. `display on` (glaze) has it take
the screen, with the console's `SCREEN` call (a right only it holds): the
console stops drawing but keeps its text, and serial goes on as before.
The display server then draws the desktop (Clay's colour), the clients'
surfaces and a pointer, composed in a back buffer in memory and copied to the
framebuffer only where something changed, since reading video memory
back is very slow on real hardware. It waits on one endpoint for calls,
the input server's notifications and its own 60 Hz frame tick, and draws
only on the tick: the pointer follows the tablet's positions and the
mouse's motion, and is redrawn on the next tick if it moved (the scene
put back where it was).

A client shows a surface (`CREATE`): a memory object it draws into
(pixels 0x00RRGGBB), which the server maps, and a send-only handle to the
client's own endpoint. New surfaces go on top; up to eight at once. A
surface may be transparent (`ALPHA`: premultiplied 0xAARRGGBB, blended
over what is below) and have a margin, a band around the window inside
it for the window's shadow, which the pointer goes through (as Wayland's
window geometry).

Windows change size the way Wayland's do. A `RESIZABLE` surface is
resized by dragging the band just outside its window's edges, where the
pointer turns to arrows: the server asks the client for the new size
(`CONFIGURE`, coalesced while the pointer moves), and the client draws
itself at that size in a new memory object and hands it over (`ATTACH`);
the server places it so the edges not dragged stay put, and no smaller
than the least size the client gave. A client asks to be maximized (the
same, to the screen's size, and put back to where it was after),
or minimized (`SET_STATE`): a minimized surface is neither drawn nor
given input, and the keyboard goes to the window below, until it is
activated (`ACTIVATE`, glaze's `display activate <surface>`). The
client says what it changed (`DAMAGE`); on the next tick the server
composes the union of everything damaged (the background, then each
surface bottom to top), shows it, puts the pointer back on top, and
notifies each client whose damage went out (`FRAME_BIT`). A client that
draws its next frame when told runs at the screen's pace and never
faster. A surface whose client has died goes, and what was under it comes
back: the server finds out when a notification fails, and checks every
surface's client once a second. `demo` (in the ramdisk) is such a client:
`run +display demo <w> <h> <x> <y> [frames]` shows a picture, or animates
a bar across it, damaging only the columns that changed.

Input goes to surfaces. The pointer's events go to the surface under it,
or, while a button is held, to the one it went down on; keys go to the
focused surface, and while the display server has the screen the USB
keyboard no longer types into the console. Each surface has a queue of
32 events, positions in its own pixels, and the server notifies its
client (`INPUT_BIT`) when there are new ones; the client fetches them
(`READ`). Pressing a button on a surface raises it and gives it the
keyboard, which a new surface also gets, and the one left on top when
the focused one goes. A drag moves a surface: when its client asks
(`GRAB`, as `demo` does for a press on its title bar), or when Alt is
held, for any surface, whose client then hears nothing of that press.
`demo` says what it hears, and draws its title bar blue while it has the
keyboard.

F12 or `display off`
gives the screen back, and the console redraws all of its text, what was
written meanwhile included.

The display server may crash, and the kernel restarts it: its endpoint
lives on, one epoch on, but the new instance knows nothing of the
surfaces. The clients still have them (the memory is theirs) and show
them again. A surface's id carries the epoch of the instance that made
it, so the new one answers an old id with `E_NOENT`; and since a client
waiting for input makes no calls, each also checks the endpoint's epoch
once a second. ulib's `display::Window` does both, and creates the
surface again where it last was: it hears where drags leave it
(`PLACED`). A restarted display server asks the console whether the
screen is still hidden: if so, the dead one had it, and the new one takes
it straight back and draws; the surfaces come back within a second. The
stacking order and the focus start afresh. Until there is a terminal window (G6) the GUI is
something to turn on, not where the machine starts.

**The shell.** `shell` (`start -s +display +fs +time +acpi shell`) is
the desktop, a program of its own that can be killed and started again
(the apps it started live on). It makes its taskbar's surface, along the bottom of the screen, a panel
(`SET_ROLE`, which needs `R_SHOW`): the display server keeps panels above
the windows, gives them no keyboard (clicking the taskbar leaves the
focus where it was), and leaves the band a panel covers along the top or
bottom edge out of the work area, where windows are maximized to;
when that changes (the shell starts, or dies) maximized windows are asked
for the new size. Panels hear when the windows change (`WINDOWS`: one
came or went, or its title, state or focus changed) and list them
(`LIST`, `TITLE`); the toolkit names each window after its title
(`SET_TITLE`). The taskbar has a button for each window, in the order
they came: its title, lit under the pointer, with an accent bar below it
while the window has the keyboard and muted while it is minimized; a
click shows the window and gives it the keyboard, or minimizes it if it
had it already (`ACTIVATE`, `MINIMIZE`). At the right is the clock,
hours and minutes from the time service. A restarted display server gets
the panel back, and the windows their titles: `display::Window` gives
both again with the surface.

The display server also keeps the clipboard (`CLIP_SET`, `CLIP_GET`): UTF-8
text up to 256 KiB, passed in pieces, with a generation number so a reader
that sees it change meanwhile reads again. Any client of the display server
may read and write it (it is not tied to the focused window), and it is lost
if the server restarts. The editor's Ctrl+C/X/V use it, and so does the
terminal: a drag selects (a double click a word, a triple click a line),
Ctrl+Shift+C or Ctrl+Insert copies, Ctrl+Shift+V or Shift+Insert pastes, and
Ctrl+C alone is still the interrupt. `display clip [text]` in glaze shows or
sets it.

A program that needs a file name from the person uses the file picker
(`toolkit::picker`): a dialog it draws over its own window, listing the
places the program was given (not more: it is the program's own code, so it
asks nothing the program couldn't), with a name field. `Picker::event` takes
the program's input events and answers `Poll::Chosen(place, path)` or
`Cancelled`; Open takes a click or a typed name, Save asks before replacing a
file and refuses a read-only place. The editor uses it for Ctrl+O, Ctrl+S on
a new file, and Ctrl+Shift+S. The explorer and the picker draw the same list
(`toolkit::fileview`) over the same model (`lib/browse`, with host tests).

Behind the windows is the shell's desktop surface (role `DESKTOP`, below
every window): an icon for each app `/etc/apps` lists (a name, a
program and its arguments), a tile in the accent colour with the app's
initial and its name below, in columns from the top left. A click
selects an icon, a double click starts its app. The start button, at the
taskbar's left, opens the start menu above it: a `POPUP`, above the
panels and given no keyboard, with the apps and "Power off". The
display server tells a popup when a button goes down on another
program's surface, or on none (`DISMISS`: programs are told apart by
the endpoint they are notified through, since the apps the shell starts
share its display handle), and the menu closes; the shell closes it
itself for a press on its desktop or taskbar, and the start button
toggles it. The shell starts an app itself (glaze's `start -s` lets it
spawn), with its output as the app's console, the display server as
`arg1` and the root as `arg2`, and says when it ends; an app whose line
has `-s` before its program may spawn too (the terminal). "Power off" asks
the ACPI server, through the handle glaze passed it (glaze's may be
passed on, for this).

**The terminal.** `term` (Terminal on the desktop; `term [<cols> <rows>
[<x> <y>]] [clay|ember]`, 80x24 by default) is glaze in a window. Its
window's endpoint serves the console protocol as well as hearing from
the display server (`App::serve`: calls come as `Event::Call`), and it
starts a glaze of its own with a handle to it as glaze's `console`, the
root as `fs` and the display server as `display`, restartable: `exit`
or a crash and the kernel starts it again, the window's close button
ends it. What glaze and the programs it runs print (`WRITE`, `CLEAR`)
goes into a text grid (`gfx::grid`), which takes the same bytes as the
console (its escapes for colour, clearing and home), drawn in JetBrains
Mono at 14 px, the cursor a block in the accent colour (an outline
without the keyboard); only the rows that changed are drawn, at most a
frame at a time. Keys typed in the window answer glaze's `READ`s, held
until it asks, through the US keymap the USB keyboard driver uses (now
in `abi::keymap`), with the same repeat (half a second, then 30 a
second, on a tick the toolkit gives an app that asks: `set_tick`). 500
lines that scroll off the top are kept, and the wheel scrolls back
through them; a key brings the view back down. Resized, the grid takes
as many cells as fit, the cursor's line kept on the screen (lines are
not wrapped again).

**Toolkit.** GUI programs draw with `gfx` (`lib/gfx`): a canvas that is
a tiny-skia pixmap (anti-aliased shapes: rounded rectangles, outlines),
which remembers what changed; text with fontdue, glyphs rasterised once
per size and kept, kerned from the font's GPOS table (fontdue reads only
the old `kern` table, which Inter doesn't have; ttf-parser reads the
pairs once, for printable ASCII); and the theme, every colour and size
in one place: "Clay", light warm paper tones with a terracotta accent,
and "Ember", its dark mode. No shaping: one glyph per character, left to
right. The fonts are Inter (the interface) and JetBrains Mono (the
terminal), unmodified, in the ramdisk's `/fonts` (`third_party/fonts`,
both under the OFL). `toolkit` (`user/toolkit`) is the kiln side: an
app's window (a `display::Window`, so it survives a display server
restart), `present` (the canvas's damage copied into the surface and
sent), an event loop that waits for frames, input and the restart check,
and fonts read from the file system. Its windows have a frame (`gfx`'s
`Frame`), drawn by the program, as Wayland's clients draw theirs: a
transparent surface with a soft shadow in its margin (the body's shape
moved down and blurred, worked out once for the size), the body with
10 px rounded corners and a faint border, and a title bar, its title
dark while the window has the keyboard and muted while not, by which
the window is dragged (`GRAB`), and a double click on which maximizes it
or puts it back. At its right are the controls, minimize, maximize
(restore, while maximized) and close, lit under the pointer (close in
the accent colour) and acting when the button comes up on them; close
is the app's to act on (`Event::Close`). Resized, the toolkit draws the
frame at the new size in a new buffer, the app draws its content again
(`Event::Resized`), and the next `present` hands the buffer over. A
maximized window has square corners and no shadow. What the app draws
is clipped to its content, inside the border and the rounded bottom
corners (gfx's `Clip`, a mask every drawing call keeps to), so a window
made smaller than what is drawn in it cuts it off at its edge. The program draws in the content area
below it, and gets its events with positions there. The `fonts` program
shows gfx's sample scene with it: `start +display +fs fonts <x> <y> [clay|ember]`.
The same `gfx` builds on the host, where `gfxref` draws that scene too,
so the tests compare kiln's screen with it pixel for pixel.

**Widgets.** `gfx::widget` has labels (heading, body, muted), buttons
(the accent's colour for the one to press, or outlined) and one-line
text fields (a placeholder while empty; typing, Backspace, Delete, the
arrows, Home and End; printable ASCII, at most 64 characters, scrolled
so the caret stays in view). A `Ui` lays them out in rows, `PAD` from the
area's edges and `GAP` apart: a `Fill` row shares the width, a `Start` or
`End` row packs its widgets at their own widths, and it does it again for
a new size. It takes the window's input and says what came of it
(`Clicked`, `Changed`, `Submitted`): a button lights under the pointer
and darkens while pressed, and is clicked when the button comes up on
it. Keyboard focus moves with Tab and Shift+Tab, or to what is clicked;
it shows (an accent ring around a button, an accent border and caret in
a field) only while the window has the keyboard, where Enter or Space
clicks a button and Enter submits a field. After the first `draw`,
`draw_changed` draws only the widgets whose look changed, so a key
press damages one field. gfx knows nothing of key codes: the toolkit's
`Keyboard` turns the input server's into the widgets' input, through
the same keymap as the USB keyboard's and the terminal's
(`abi::keymap`). The `widgets` program (the desktop's "Widgets") shows
gfx's guest book: a name and a message, Clear and Sign, and a line that
says what happened; `gfxref widgets` replays the same input on the host
for the tests. No key repeat, selection, clipboard, or text beyond ASCII
yet.

**ACPI.** Power-off, the power button, the lid, AC and batteries are all
described by AML, the bytecode in the firmware's DSDT and SSDTs (637 KB of
it on the development laptop). The `acpi` server runs it with
[uACPI](https://github.com/uACPI/uACPI) 7.0.0, a C library kept unchanged in
`third_party/uacpi` and built with clang into that one program
(freestanding and position independent). The server provides uACPI's
kernel API, through system calls only it may use:

- `phys_map`: firmware memory (tables, operation regions, device
  registers): write-back where the memory map lists it as reserved,
  uncached where it lists nothing. The kernel refuses memory it hands out,
  its own image, the interrupt controllers, PCI configuration space as
  memory (ECAM), the framebuffer, and the BARs of a device another task
  claimed.
- `port_io`: one port access at a time, except the interrupt controllers',
  the timer's, PCI configuration's and the console's (PS/2, COM1).
- `pci_addr_config`: configuration space by address, for PCI operation
  regions; writes neither to a device another task claimed nor to the
  registers the kernel keeps (BARs, ROM, MSI).
- the SCI, ACPI's interrupt: level triggered (active low unless the MADT
  says otherwise), so the kernel masks it in the I/O APIC when it fires
  and the server unmasks it with `irq_done` once uACPI has dealt with it.
- SystemMemory regions over PCI configuration space: firmware often reads
  a device's registers that way (the laptop's DSDT does for its Wi-Fi
  while loading a table). The kernel won't map ECAM, so the server replaces
  uACPI's SystemMemory handler with one that sends those accesses through
  `pci_addr_config`, and maps everything else.
- memory: uACPI's namespace lives on ulib's heap (see The heap, above),
  which grows with `mem_alloc`; uACPI gives the size back when it frees,
  as the heap needs.

uACPI's locks never wait (the server is single-threaded), and its deferred
work (GPE methods, notifications) runs from the main loop after each SCI.
The server's C glue (`user/services/acpi/glue.c`) finds the embedded controller (from
the ECDT, or the PNP0C09 device's `_CRS`) and drives it: the
EmbeddedControl address space the AML reads the battery and lid through,
and its GPE, whose events (`_Qxx` methods) are how most laptops report the
lid, AC and battery changing. It takes the power button (the fixed event,
and a PNP0C0C device), the lid (PNP0C0D, `_LID`), AC adapters (ACPI0003,
`_PSR`) and batteries (PNP0C0A, `_BIX` or `_BIF`, and `_BST`), and counts
every other Notify. The power button powers off. `acpi` also shows how
many interrupts the kernel took on the SCI's line, next to how many SCIs
the server handled. `acpi` reports it all;
`poweroff` runs `\_PTS(5)` and writes `\_S5`'s sleep type to PM1 control.
At start the server prints one line: how long the namespace took to load,
how much memory it uses, the SCI's IRQ, and how many warnings uACPI gave
(the first eight are printed).

**Files.** The file system is two servers. The `ramdisk` holds
16 MiB of memory, sixteen memory objects of 1 MiB, starting out with the
initial ramdisk's volume (see Spawning tasks), and serves it over the
block protocol: glaze may read it a 128-byte piece at a time. The `fs`
server serves the fs protocol. It asks the ramdisk for handles
to its storage (`block::STORAGE`, which only it may, `block::R_WRITE`) and maps
them, so it reads and writes the device as memory, with no message per
block. The same program runs again as the disk fs (below), with a
second volume on the disk.

Every handle to the fs server names one file or directory: its badge is
the node's inode number. Opening a path through a directory handle mints
a new handle, read-only (`OPEN`) or writable (`OPEN_RW`, which itself
needs the `WRITE` right); the server passes it back with its reply and
closes its own copy. `WRITE`, `APPEND`, `TRUNCATE`, `UNLINK` and
`COMPACT` need the right too, and the kernel checks it, so a copy without
it, and everything opened through that copy, is read-only whatever the
server does. Names can't be `.` or `..` and paths can't go up, so a
directory handle reaches only what is below it: hand a task `/home/x`
and it has that subtree, nothing else. glaze's root handle comes from the
boot manifest (badge 1, the root). `APPEND` is label 1, the console's
`WRITE`, so a file handle takes any task's output: `>` just points glaze's
output at one, and a pipeline's last filter writes into it. A message
holds 192 bytes, so big reads and writes go through memory instead:
`READ_MEM` and `WRITE_MEM` carry a memory object, which the server maps
for that call only, and move up to all of it (glaze's `cp` and `fs fill`
use 256 KiB). It must be writable to be read into.

The volume is log-structured, after Sprite LFS. The device is 4 KiB
blocks: two checkpoint slots, then segments of 32 blocks (128 KiB), which
the log runs through. Every change is one *chunk*: a header block and up
to 15 payload blocks after it in one segment. The payload is file data and
the indirect blocks that point to it; the header holds the sequence
number, where the next chunk goes, up to 16 inodes (a node's name, parent,
size, when it last changed, and block pointers: 16 direct, one indirect
and one double indirect, so a file can reach 4 GiB), the truncations and deletions it makes, and a
CRC-32 of itself and of each payload block. A chunk goes to the disk
before the change is made in memory, so whatever a client was told
happened survives a crash; a big write is several chunks, each atomic.
Nothing is overwritten in place: a new version of a block goes at the
head of the log, with new versions of the indirect blocks on its path
and of the inode, and the old ones are dead. Only metadata is kept in
memory (up to 4096 nodes, the live-block count of every segment, and a
cache of 32 blocks by default, `FS_CACHE_BLOCKS`); file data stays on the device.

A *checkpoint* writes the node table and the segment counts into the log,
then the checkpoint block naming them, into the slot the last one didn't
use: until that one block is written, the old checkpoint stands. Mounting
reads the newer valid one and rolls the log forward from its head,
applying each chunk with the next sequence number whose checksums hold;
it stops at the first that isn't there, at one a crash cut short (a
payload checksum fails) or at one that doesn't apply, and goes on in a
fresh segment, so what is left of that chunk is never read again. A
segment is reused only if it held nothing live at the last checkpoint, so
a roll-forward never finds its log overwritten. When few segments are
free, a checkpoint frees those whose blocks have all died, and the
*cleaner* copies the live blocks of the emptiest segments to the head and
checkpoints again. Some segments are always kept back for that, so a full
volume refuses writes but can still checkpoint, clean, and take a
deletion or a cut. Inode numbers only go up (the checkpoint carries the
next one), so a handle never comes to name someone else's file.

A directory's entries are the nodes that name it as their parent, so a
rename (`RENAME`, glaze's `mv`) is one chunk: the node's new inode, with
its new parent and name, and with it the deletion of a file it replaces
and the new inodes of the directories it leaves and enters. A crash
leaves either the old names or the new. Each node has the time it last
changed (nanoseconds since 1970, in its inode's spare bytes, so older
volumes mount and show `-`): a file's when it was written or cut, a
directory's when an entry was made, removed or renamed in or out of it
(a move doesn't change the file's). The fs server takes the time from the
CMOS clock the kernel read at boot and the uptime, as the time service
starts out; a time set there later isn't seen. `mkvol` gives the
ramdisk's files their host files' times. Handles to a moved node keep
working: their badge is its inode number.

The fs server can crash and restart without its clients noticing: the new
instance mounts the volume again, and every badge still names the same
node (`fs crash`; glaze's current directory keeps working). Reads, writes
and opens are replayed to it if it died answering them (`UNLINK`,
`RENAME` and `APPEND` are not: doing them twice is different, nor `READ_MEM` and
`WRITE_MEM`, which carry a handle: the client sends those again). If the
ramdisk restarts, the fs server still holds its storage: it notices the
ramdisk's endpoint epoch change and hands the objects to the new ramdisk
(`block::ADOPT`), which serves the same bytes again, so nothing is lost.

**Disks.** Two drivers serve disks: `nvme` for an NVMe
controller and `vblk` for a virtio disk. Everything that
doesn't depend on the device is one library both are built on,
`ulib-disk`: the partition table, finding the kiln partition, the buffers
clients lend, the report and the disk protocol's server loop. A driver
supplies a `Device`: its size, "move these blocks between the disk and
this DMA page", what its interrupt looks like, and the first lines of its
report. Each driver reads the whole disk and writes
one partition, the first of kiln's own type (`gpt::KILN_DATA`, a GUID made
for kiln), and nothing else, three times over: the only labels that write
(`disk::PART_WRITE`) address that partition in 128-byte pieces and refuse
a piece past its end; every command the driver sends goes through one
function that refuses anything `hw::nvme::allowed` doesn't let through
(Identify, the number of queues, creating and deleting its I/O queue,
Read, and Write with Force Unit Access to blocks wholly inside the
partition, which the library hands it as the only writable range); and one
function builds the Write. The virtio driver has the same guard,
`hw::virtio::blk_allowed`: reads, the serial number, a flush, and writes
of whole sectors inside the range, nothing else (no discard, no write
zeroes). On a disk without a kiln partition, such as the
development laptop's until one is made, nothing is ever written.

The NVMe driver resets the first NVMe controller, sets up an admin queue and one I/O
queue pair of 64 entries, reads Identify for the controller (the serial
number is left out) and the first active namespace, and then the GUID
partition table: the header, with its checksum, and the entries, with
theirs. It waits for a command by watching its completion queue; the
controller also interrupts, by MSI or by MSI-X through the kernel's
read-only table, and the report counts how many interrupts came. At start
it prints one line (model, size, partitions, the largest free space);
`nvme` shows the rest. A client reads any byte range through `disk::READ`,
a block at a time (blocks of 512 bytes to 4 KiB, no metadata). If the
driver dies, the kernel turns the controller's bus mastering off and
releases it, and the new driver resets it and starts again.

The virtio driver sets up the first virtio block device on `ulib-virtio`
(one queue of up to 16 entries, MSI-X), asks it for its serial number,
and sends each request as a chain of three buffers: the header, the data,
and the status byte the device writes. Sectors are 512 bytes. A request
is waited for by watching the used ring, one at a time. A device with a
write cache (QEMU's has one) gets a flush after every write, so a write is
on the medium when the reply comes, as with NVMe's Force Unit Access; a
read-only device is never written.

The kiln partition is the disk fs's device. The disk fs holds a handle to
each driver and mounts the first kiln partition it finds, the virtio
disk's before the NVMe disk's: a driver that isn't running, or has no
disk, answers at once, so on the laptop it is the NVMe disk, and under
QEMU (`make run`, and the tests) the virtio one. `disk::PART_INFO`, `READ` and
`WRITE` take the block protocol's messages, a piece at a time (glaze reads
the partition with them); the fs program, as the disk fs, which
alone has the write right (`disk::R_WRITE`), moves whole blocks (below).
Every block is written with Force Unit Access (NVMe) or followed by a flush (virtio): the reply comes when the
data is on the medium, which is the promise the volume's log needs, and a
block is written whole or not at all. The volume uses up to the first
4 GiB of the partition; mounting reads only the checkpoint and the log
after it, so a big partition mounts as quickly as a small one.
glaze shows the volume as `/disk`: its own root handle to the disk fs
(`diskfs`), next to the ramdisk's (`fs`); init gets one too, read-only (below). Files there survive a reboot, and a
crash at any moment loses at most the chunk being written. If the driver
restarts, the disk fs has nothing to do (the disk still holds the volume;
it says so, `block::PERSISTENT`) but lend its buffer again, and a write the
driver died doing is replayed to the new one by the kernel.

Pieces of 128 bytes in 192-byte messages would be slow, so the disk fs
moves whole 4 KiB blocks, through shared memory. It lends the driver a memory object of 16 pages
(`disk::PART_BUF`); `disk::PART_READ_BLOCKS` and `disk::PART_WRITE_BLOCKS`
then name blocks of the partition and of that buffer, and the driver
copies between the buffer and its DMA page, one command per block (a
block is written whole or not at all). The buffer is a window onto 16
blocks of the partition: reads fill it 16 blocks a call, and a chunk, at
most 16 blocks, is written in one call. Under KVM, 17000 overwrites take
about a second, and a 2.5 MB file is written in about 20 ms and read back
in about 25. The driver
keeps one buffer per client badge and maps only writable objects of up to
64 pages, so glaze, which can lend one too and read blocks with it,
can't make diskfs's reads land in, or its writes come from, memory glaze
chose. A restarted driver has no buffers: a block call answers
`E_BADHANDLE`, and the disk fs lends its buffer again and retries.

**Fault isolation.** A user exception never takes the kernel down. The
kernel logs it, marks the task a zombie and fails calls waiting for its
reply with `E_DEAD`, or queues them for replay. Then, on another task's stack, it frees the address
space and reloads the task from its KX image, at a new base, with its boot handles and its
endpoints (see above).

**KX, the kiln executable format.** User programs are in kiln's own format
rather than ELF. A KX image carries a capability manifest: the
handles a program asks for (by slot, service, protocol and rights), the
endpoints it serves with their protocols' rule tables, the devices it
needs, and (since KX 1.1) the permissions it asks the shell for, each with
a reason (`docs/apps.md`: network, documents, disk, start-programs, power,
clock, random). The format is also deliberately small: one header, at most eight
segments that never share a page and are read-only, read-execute or
read-write (never writable and executable), one relocation kind so each
task can load at its own address, and a SHA-256 of the whole file.

The `kx` crate (`lib/kx`) defines the format and validates images; the
kernel's loader uses the same code, which never panics and never
allocates. With its `host` feature it also writes images, and `tools/kx`
converts the position-independent builds of the user programs with
`elf2kx` and describes images with `kxinfo`. The kernel validates an image
(hash included) each time it loads it, so a restart can't run a corrupted
one, maps each segment with exactly its permission, and relocates it to a
random base. The manifest's handle tables are not used yet: the boot
programs still get their handles from the kernel's boot manifest, the
programs init starts from `/etc/init`. A program asks for permissions in
its `Cargo.toml`, under `[package.metadata.kiln]` (`permissions = [{ name =
"network", reason = "..." }]`); `build-support` checks the list, encodes
it, and links it in as a `.kx.manifest` section that isn't loaded (an ELF
object it writes itself), and `elf2kx` copies it into the image. fetch and
tpkg ask for theirs; `kxinfo` shows them. The shell doesn't act on them
yet (`docs/apps.md`, step 3).

`make kx-test` (part of `make test`) checks SHA-256 against the standard
vectors, refuses a crafted image for each validation rule, fuzzes the
validator with 200,000 mutated images, and checks that each converted
program, loaded at two different bases, gives exactly the memory its ELF
file gives with its relocations applied. It also checks `hw::clock`'s TSC frequency from CPUID
leaves 0x15/0x16 against real CPUs' values, since no VM takes that path.

## Limits (by design, to stay small)

- It is single-CPU. Device interrupts are ISA IRQs (edge triggered),
  through the I/O APIC, the SCI (level triggered), and MSI or MSI-X (one
  vector per device: MSI-X entry 0 only); other level-triggered lines and
  legacy PCI interrupts aren't supported yet.
- There is no IOMMU support: a PCI driver can point its device's DMA at any
  physical memory, so PCI tasks are trusted. A memory BAR smaller than a
  page is mapped with the rest of its page, which may hold another
  device's registers. The clock assumes a constant-rate TSC, as on any recent
  x86 CPU.
- virtio: one driver so far (entropy); split virtqueues only (no packed
  rings, event indexes or indirect descriptors), and one MSI-X vector for
  a whole device, as the kernel binds entry 0 only. A device that needs
  `ACCESS_PLATFORM` (an IOMMU) is refused, and so are legacy-only devices.
- USB: only devices on the root ports (no hubs); keyboards only with the
  boot protocol, and one HID interface per device (a keyboard's if it has
  one, else the first pointer's); no LEDs (caps lock's light stays off), no arrow
  or function keys, and US layout only.
- ACPI: no sleep states but S5 (no suspend), no thermal zones, fans,
  backlight or processor power states, and the embedded controller ignores
  the global lock (`_GLK`). The ACPI server is trusted with the power,
  the embedded controller and whatever ports and firmware memory the AML
  uses, outside what the kernel keeps for itself.
- Files: the ramdisk's volume is lost at a reboot (or if the ramdisk and
  the fs server both die); `/disk` survives one, but exists only where
  the disk has a kiln data partition (the test disk does; the laptop's
  doesn't, and making one there is the next step on real hardware). Each
  volume: at most 4096 nodes and 4 GiB of device, files up to 4 GiB; the
  ramdisk's 16 MiB fills at about 10 MB of files (6 MB of them the programs and fonts), as some segments are
  kept back for the cleaner and it can't pack a volume tight; names up
  to 48 printable ASCII characters; one time per node (no access or
  creation time); a rename stays within the directory handle it is sent
  through, so `mv` can't move between volumes; no links or permissions
  beyond the handle's rights. A write of more than 15 blocks
  (or 13, past the direct blocks) is several chunks, each atomic, not the
  whole. Small writes cost a chunk each (a header, the block, and its
  indirect blocks): nothing gathers them. The cleaner picks the emptiest
  segment, not the oldest or coldest.
- NVMe: writes only to the first kiln data partition, a block per
  piece written, each with Force Unit Access (simple and safe, slow on a
  real disk); the first controller and its first active namespace only;
  one block per command, one command at a time; blocks up to 4 KiB without
  metadata; no flush, trim or write cache use. Other partitions are listed,
  not mounted (no FAT or other file systems).
- virtio disks: the first device only; one request at a time (a 4 KiB
  block is one request, plus a flush after each write); no discard or
  write zeroes. The disk fs takes one disk, the first with a kiln
  partition (virtio before NVMe); the other's partition is left alone.
  User mode has no disk yet.
- The boot tasks (the drivers, the servers and init), their endpoints and
  their handles are fixed in the boot manifest, built into the kernel.
  The kernel's tables are fixed at build time (kiln.kconfig's Limits:
  by default 64 task slots, 49 of them for spawned tasks, init's nine
  among them; 128 endpoints, about 118 for run time; programs of at most
  4 MiB). A spawned task's memory limit counts what it maps and the
  objects it made, not the kernel memory it costs (its slot, page
  tables, a restartable one's image copy), and nothing limits a task's
  children together: each may have up to its spawner's limit. Boot tasks
  have none. Spawned tasks outlive their spawner: once it is gone (glaze
  restarted, say) only a task it passed their handles to can end them. A
  crash loop is slowed down, never stopped: there is no limit on
  restarts. Only init registers again after the name server restarts,
  and a restarted init has nothing to register again for the services it
  skipped. init starts its services once (a restarted init skips those
  still running, and can't give a new one a handle to a service it didn't
  start this time).
  Programs come from the initial ramdisk the build makes, or files written
  later, on `/disk` too. WebAssembly modules run in
  the one `wasm` server, one at a time, without floats or tables.
- Time: UTC only, no time zones; no leap seconds (as in Unix time); the
  CMOS clock is read once, at boot, to the second, and never written, so
  `time set` lasts until the time service restarts (it starts again from
  the CMOS clock) or the machine reboots. Only glaze may set it: the
  service is private, as the name server would hand out its `SET` right
  with every lookup.
- The heap: memory goes back to the kernel only when the task ends, and
  pages carved for small blocks stay with their size class; no alignment
  above a page; one lock for all of a task's threads.
- Threads: one CPU, so a task's threads never run at once; 16 per task,
  each taking a task slot; stacks of at most 1 MiB, fixed at creation; the
  kernel keeps a thread pointer for each, but only programs that set one up
  (kstd's std does; ulib's don't) have thread-local storage. Only ulib's heap and console are safe from any
  thread: a program's own statics, and the toolkit's `App`, are the
  program's to guard. A task handle to a thread can't be passed (it has
  no `grant`).
- Shared memory: objects of up to 64 MiB (16384 pages), 256 in the
  system and 32 alive per creating task, up to 32 mappings per task; no
  resizing (make a new object and revoke the old one). Making an object
  zeroes all of it in the system call. An object counts against the
  memory limit of the task that made it while it lives, wherever its
  handles went; once that task ends or restarts, it counts against no
  one.
- RAM must lie below 4 GiB, the size of the direct map. (The framebuffer
  may be anywhere.)

The console font is generated from DejaVu Sans Mono (Bitstream Vera / DejaVu
font license).
