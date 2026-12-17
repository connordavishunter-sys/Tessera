# kiln: the road to a GUI

kiln targets QEMU until it is fully featured. Real hardware waits. This is
the order of work before a GUI, and then the GUI itself.

The routine, lighter since 2026-12-15: implement; one `make test KVM=1`
run (three when the scheduler, interrupts or IPC change); fault-inject
only new kernel paths, parsers and other risky code; update the README in
batches.

## The GUI path (current)

The shortest way to a working GUI, ahead of the rest of "Before the
GUI": R7 to R9, and steps 7 to 11, wait until after it.

- **G1. Waiting on several sources at once** (step 6). Done.
- **G2. A pointer.** USB mouse and tablet (boot protocol, and QEMU's
  `usb-tablet` for absolute positions) in the xHCI driver, and an input
  server that clients subscribe to for keys and pointer events. Done.
- **G3. Frame timing.** A ~60 Hz tick from the timer (step 12; no vsync
  without virtio-gpu). Done: ticks carry their due times, and a tick's
  owner runs next.
- **G4. Compositor** (step 13), drawing on the UEFI framebuffer: clients
  draw into shared surfaces and send damage; it composes, draws the
  cursor, and routes input to the focused window. In four parts:
  1. the display server takes the screen from the console (and gives it
     back), with a background and a pointer from the input server. Done.
  2. surfaces: clients draw into shared memory and send damage; composed
     on the frame tick, clients told when their frame is out. Done.
  3. input routing: focus, raising and dragging windows, keys to the
     focused one. Done.
  4. a restartable compositor: clients keep their surfaces and reattach.
     Done.
- **G5. Toolkit** (step 14), our own widgets on fontdue and tiny-skia. In
  three parts:
  1. text: the fonts (Inter, JetBrains Mono) in the ramdisk, `gfx` (a
     canvas, the theme, text with GPOS kerning) and `toolkit` (an app's
     window, present, its event loop), shown by `fonts`; checked pixel
     for pixel against the host. Done.
  2. windows in the style: transparency in the compositor, so windows
     have rounded corners, a soft shadow and a border; the Clay desktop.
     Done: the frame is the client's (a transparent surface with a
     margin the pointer goes through), with a title bar to drag it by.
  3. widgets: label, button, text field, a text grid for the terminal,
     layout, and a keymap from key codes to characters. Done:
     `gfx::widget` (labels, buttons, text fields, a `Ui` that lays them
     out in rows and handles hover, presses, focus and editing), the
     toolkit's `Keyboard` over `abi::keymap`, and `widgets`, a guest book,
     checked pixel for pixel against the host after the same input (the
     grid and the keymap came with G6).
- **G5½. A desktop**, before G5's widgets, in three parts:
  1. window controls: minimize, maximize and close in the title bar, a
     double click on it to maximize, and resizing by the edges (the
     server asks for a size, the client hands over a buffer that size,
     as Wayland's configure and attach), with resize cursors. Done.
  2. a shell (`shell`, a program of its own, restartable): a taskbar at
     the bottom (a button for each window, to minimize and restore it;
     a clock), kept above the windows, and the room it takes left out of
     maximized windows; the display server tells it what windows there
     are. Done.
  3. a start menu (the apps, and power off) and icons on the desktop,
     double-clicked to start their apps. Done.
- **G6. A terminal running glaze** (step 15). Done: `term`, its console a text
  grid (`gfx::grid`) served on its window's endpoint.

Then: limits (step 7, done), threads (step 8, done), lifecycle cleanup
(step 9, done). virtio-gpu and virtio-input (steps 10 and 11) wait: the UEFI
framebuffer and USB input are enough for now.

## Refactoring, before step 6

kiln is now a whole OS rather than a microkernel and a few test programs,
and its layout should say so. These go after step 5 and before step 6 of
"Before the GUI". Each is its own commit and passes the full test run. The
order is R1 and R2 first, since they cut the work every new service
needs; then R3 and R4; then R5; R6 to R8 whenever convenient. R9 is
optional. R7 to R9 wait until after the GUI path.

- **R1. No hard-coded task and handle numbers.** Every new service now
  shifts fixed numbers across the kernel (`TID_RNG = 11`), init, glaze
  (`H_TIME = 18`) and the tests ("task 20 'glaze'"); the time service
  touched about 30 such places. Programs look services up by name, or init
  passes a small table of name-to-handle at spawn instead of fixed slots.
  The boot tasks come from a manifest the build generates, not constants in
  `task.rs`. The tests match tasks by name, not number. *Done:* every handle a task starts
  with has a name of up to 8 bytes (`self`, `console`, `time`, ...), which
  it finds it by (`handle_find`, system call 41); the boot manifest names
  a boot task's, its spawner a spawned task's (`/etc/init` says
  `time=time/call,...`), and handles made or passed at run time have none.
  The boot tasks are one table, `kernel/src/boot.rs`, checked as the
  kernel builds (a Rust table rather than a generated file: the compiler
  checks it). glaze takes a handle's name wherever it takes a slot. The
  tests find tasks and handles by name, and check the task layout against
  the manifest and `/etc/init`.
- **R2. A module per protocol, with a typed client.** The `PROTO_*` tables
  all sit in `abi/src/lib.rs`, and each request and reply is open-coded by
  every client (glaze's fs calls, its `time` command). Instead,
  `proto::fs`, `proto::time` and so on each hold the labels, the rules
  table and client functions (`time::now(h) -> Result<(i64, u64, Source)>`),
  so a server and its clients share one encoding. *Done:* `abi::proto`
  has a module per protocol (labels, rights, states, rules, and the
  replies that carry several values, such as `time::Now` and
  `fs::Compacted`, which servers write and clients read with the same
  code); `ulib::proto` adds a client function per request, returning a
  `proto::Error` (the kernel's error or the server's, with its reason).
  Every program's requests go through them, glaze's `call` and the tests
  of raw IPC aside. Fault injection turned up two gaps, both fixed:
  `cat` redirected into a full volume stopped without saying so, and
  nothing checked an error's reason (rng now gives one for a bad count).
- **R3. `user/` by role, in a Cargo workspace.** Drivers (xhci, nvme, vblk,
  rng, edu, console), services (init, names, fs, acpi, time, ramdisk) and
  apps (glaze, filter, ping, hello, wasm) in their own folders, and ulib
  split into `ulib` (system calls, IPC, heap), `ulib-virtio` and
  `ulib-disk`. A top-level workspace gives one lock file, one `target/`
  and `cargo test --workspace` for the host tests; the kernel and boot
  crates, with their own targets, may stay outside it. *Done:* a crate
  per program under `user/drivers/`, `user/services/` and `user/apps/`,
  and the root `Cargo.toml` holds them with abi, tools/kx and
  tools/config (the kernel, the loader and xconfig stay out). The
  programs' link flags moved from `user/.cargo/config.toml` into a shared
  build script (`user/build-support`), so the host tools can share the
  workspace and link as usual. `Fail` moved into ulib, and the console
  font into the console driver (the kernel includes it from there).
- **R4. glaze in pieces.** 2,570 lines and 89 functions in one file: the
  shell plus a debug front-end for every service. Split it into
  `main`, `line`, `pipeline` and `fs` modules and a `cmds/` folder with a
  file per service, most of them thin once R2's clients exist. Some
  commands (`pci`, `trace`, `ps`) can become programs of their own now that
  programs live on disk. *Done:* `main` (the commands and help), `line`,
  `pipeline` (with `>` redirects), `fs`, and `cmds/` with a file per
  service or kernel area; none is over 430 lines. `pci`, `trace` and `ps`
  are still glaze's: moving them out is left for when programs on disk
  need it.
- **R5. `abi` only the contract.** Keep syscalls, `SysInfo`, messages,
  rights and protocols in `abi`. Move the host-tested libraries out to
  `lib/`: the file-system format (`fs.rs`), `kx`, the calendar (`time`),
  `heap`, `gpt`, and the device register layouts (`nvme`, `virtio`, `pci`,
  `acpi`). A file-system change then no longer looks like an ABI change.
  *Done:* `lib/kx`, `lib/storage` (fs and gpt), `lib/calendar`, `lib/heap`
  and `lib/hw` (pci, nvme, virtio, acpi, clock), each with its host tests.
  `abi` keeps what system calls and protocols carry, including `PciInfo`
  and the fs protocol's `Stat`; `hw::pci` and `storage::fs` re-export it.
  `tools/kx` is now the `kx-tools` package (its binaries keep their names).
- **R6. The test harness as a package.** `tools/qemu_test.py` is 2,860
  lines. `tools/ktest/` gets a QEMU-session module, a file per area (boot,
  IPC, fs, drivers, time, wasm) and one assertion helper (no more passing
  a tuple to `check()`). `boot_test.py` and `um_test.py` share its driver. *Done:*
  `tools/ktest/` has `session`, `qemu`, `check`, `runner`, helpers
  (`kiln`, `shell`, `images`, `screen`) and `tests/`, twelve area modules
  with the suite's order in `__init__.py`. `check` compares named values
  (`got=`/`want=` dicts). `qemu_test.py`, `um_test.py`, `boot_test.py` and
  `bochs.py` are thin entry points over `runner`.
- **R7. The kernel's core apart from its platform code.** `pci`, `acpi`,
  `fbcon`, `firmware` and `serial` move under `kernel/src/platform/`,
  leaving `task`, `cap`, `mm`, `syscall`, `shm` and `trace` as the core.
  `task.rs` (loading and spawning apart from scheduling) and `syscall.rs`
  (a file per group of calls) split up. *Done:* `platform/` holds the five;
  `task/` is `mod.rs` (the table, kernel stacks), `load.rs`, `sched.rs` and
  `exit.rs`; `syscall/` is `mod.rs` (the dispatch, the user copies),
  `ipc.rs`, `tasks.rs`, `info.rs` and `device.rs`. No behaviour changed.
- **R8. The README into `docs/`.** At 1,630 lines it is the manual. The
  README keeps what kiln is and how to build and run it; architecture, IPC
  and capabilities, protocols, drivers, the shell, testing and
  configuration each get a page, so a feature updates one page.
- **R9. Names (optional).** "kiln" names the kernel; the OS around it could
  be laid out as `kernel/`, `system/` (drivers and services) and `apps/`.

## Bochs

A second emulator for deterministic debugging: Bochs 3.1, built from
source, with its own OVMF build (see the README's "Run in Bochs").

- **`make bochs`**, `bochs-debug` and `bochs-test`. *Done.* Two boots print
  the same bytes: instruction-count time, a fixed `time0` and `TZ`, a
  reproducible disk image, no RDRAND, and Bochs without ASLR (its host
  addresses leaked into the guest).
- **A smoke suite**. *Done.* 42 of `make test`'s tests run unchanged; the
  rest need QEMU's monitor or devices, an instant UART or the host clock.
  What Bochs found: the console busy-waited on a real-speed UART (now an
  interrupt-driven ring, with the kernel's log relayed through it), and
  Bochs itself needs `-fno-strict-aliasing` for a correct 64-bit `idiv`.
- **Replaying a failure**: how to rerun a failing case under the Bochs
  debugger (stop at an instruction count or physical address; dump page
  tables, GDT/IDT/TSS and the LAPIC). This also gives a reference run for
  kiln's own record and replay.

## Before the GUI

1. **virtio library** (`user/ulib-virtio`). *Done.* Modern virtio-pci only (`disable-legacy=on`):
   capability parsing, feature negotiation, split virtqueues in DMA memory,
   and an MSI-X vector per queue. First device: virtio-rng (one queue).
2. **virtio-blk, and programs on disk.** A block driver speaking the same
   protocol as nvme, so fs and `/disk` run on either. It becomes the
   default test disk. Then step 2 of the current work: init mounts `/disk`
   and prefers `/disk/bin`, falling back to the initial ramdisk. Fonts and
   icons will need more room than the ramdisk's ~2.5 MB. *Done:* `vblk`
   and `nvme` share `ulib-disk`; the disk fs takes the virtio disk's kiln
   partition before the NVMe one's; `make run` keeps a virtio disk in
   `build/disk.img`.
3. **FPU/SSE in user programs.** *Done.* The kernel saves and restores FPU
   state (XSAVE with x87, SSE and AVX; FXSAVE on CPUs without it) on task
   switches, lazily: only when a different user task runs. The user
   programs are built for `x86_64-unknown-linux-gnu` without `std` (the
   stable hard-float target), with ulib supplying the memory functions;
   uACPI's C is no longer general-registers-only. Blending, scaling and
   font rasterising need it.
4. **A user heap.** *Done.* A global allocator in ulib on top of
   `mem_alloc`, so programs can use `alloc` (`Vec`, `Box`): `abi::heap`
   (size classes up to 2 KiB, page runs above, host-tested), which the
   ACPI server now uses for uACPI too. A panic exits with status 101.
5. **Shared memory for surfaces.** *Done.* Objects of up to 64 MiB (their
   frames listed in pages of their own), 32 mappings and 32 live objects a
   task (256 in the system), `mem_map(h, first, pages)` for part of an
   object, placed first-fit in an 8 GiB window with a 2 MiB guard after
   each, and `mem_revoke` (the `REVOKE` right) to take an object back:
   other tasks' mappings go and their handles are revoked. Not done:
   resizing in place, and a limit on the memory objects hold (step 7).
6. **Waiting on several sources at once.** One wait across endpoints,
   notifications and timers, or notifications a task can collect in one
   call. A display server waits on input, clients and frame ticks
   together.
7. **Limits and accounting.** Grow, or make configurable, the tables:
   tasks (22 spawned), run-time endpoints (55), handles per task (48),
   shared-memory objects (64), and program size (1 MiB). Count each
   spawned task's memory against a limit. Done: kiln.kconfig's Limits (64
   tasks, 128 endpoints, 64 handles, 256 objects, 4 MiB programs by
   default), and a memory limit per spawned task (`E_LIMIT`).
8. **Threads within a task.** Several schedulable contexts sharing one
   address space and one handle table: a render thread beside the event
   loop. Even on one CPU, ulib's heap then needs a lock, since a thread
   can be preempted mid-allocation. Done: `thread_create` (a thread is a task slot
   sharing its task's address space, handles, memory limit and
   privileges; stacks with guards), `ulib::thread` and a heap behind
   `thread::Lock`.
9. **Lifecycle cleanup.**
   - Task handles that can be passed, so a session manager can end apps.
   - A restart backoff for crash loops.
   - The name server keeping its registrations across a restart, or init
     re-registering its services.
   Done: task handles have `WAIT`, `KILL` and `grant` (a thread's no
   `grant`), and pass by `handle_dup`, in messages and at spawn; a task
   that dies within `RESTART_STABLE_MS` of starting waits
   `RESTART_BACKOFF_MS`, doubling up to `RESTART_BACKOFF_MAX_MS`, before
   its restart; init WATCHes the name server (a call never answered, so it
   fails with `E_DEAD` when the server dies) and registers its services
   again.
10. **virtio-input.** Keyboard (all keys, layouts), mouse and tablet
    events, through an input server that clients subscribe to.
11. **virtio-gpu (2D).** Mode setting, resources backed by shared memory,
    and a transfer and flush per damaged rectangle.
12. **Frame timing and wall-clock time.** A reliable ~60 Hz tick (or the
    device's vsync), and the date and time from the CMOS RTC.

Helpful along the way, not blocking:
- a disk in user mode (`make run-um`): a file on the host as the disk, so
  `/disk` and programs on disk work there too;
- rename and timestamps in the file system; *done:* `RENAME` (glaze's
  `mv`), one chunk, replacing a file; a modification time per node, from
  the CMOS clock, in `stat` and `ls -l`;
- 9p sharing with the host, to push in builds and assets without a new
  image;
- screenshot checks in the test harness (QEMU's `screendump`), so GUI
  tests compare pixels rather than reading serial text.

virtio-net isn't needed for the GUI; it can go before or after. *Done:*
the `net` server (a virtio network card, smoltcp's IPv4, DHCP, DNS, TCP
connections as handles) and `fetch` (HTTP/1.1 and HTTPS through rustls
and ring, certificates checked against webpki-roots). Next for it: UDP
and listening sockets, IPv6, a fast kernel time call (smoltcp's clock is
the TSC for now), and post-quantum key exchange (ring has none).

Packages, on the network: *done.* `tpkg install`, `remove` and `list`
against `tpkg-server` (server/, a Rust host tool) over HTTPS, packages on
/disk with versions and dependencies (server/FORMAT.md). The image keeps
the base system (glaze, the shell, the terminal); demo, fonts, widgets and
fetch are packages; `tpkg upgrade` brings them to the server's newest
versions. Next for it: system
packages (kernel, drivers) installed beside the running ones, booted on
trial with a fallback, and signed (Ed25519) rather than trusted for their
HTTPS alone.

## The GUI

Apps on the toolkit, as packages: *edit*, a text editor (`gfx::editor`,
done: open, change and save, line numbers, the caret keys and the mouse).
Next for it: selection and a clipboard (a protocol of the display
server's, for copying between windows), undo, search, and a wider
character set.

13. **Compositor / display server.** Owns virtio-gpu and the input server.
    Clients draw into shared surfaces and send damage; it composes,
    flushes, and routes input to the focused window.
14. **Toolkit.** Our own, not a port: font rendering (fontdue, with the
    user's OK, and tiny-skia for shapes), basic widgets
    (window, button, text field, a text grid for the terminal), and an
    event loop on top of step 6.
15. **A terminal running glaze**, the first real app.

Style: "Clay" by default, light warm paper tones (desktop `#E9E4DE`,
windows `#FBF9F7`, text `#2A2723`, terracotta accent `#C4572B`), with
"Ember" as its dark mode (desktop `#161514`, windows `#232120`, text
`#E9E2DC`, ember accent `#E8743B`). One accent, used for focus, the
cursor and selections; every colour, radius and spacing in one theme
file. Windows with ~10 px anti-aliased corners, a soft cached shadow
and faint 1 px borders; a 4/8 px spacing grid; 150-200 ms eased
animations (needing step 12's frame tick); logical pixels with a scale
factor from the start. Fonts: Inter for the interface, JetBrains Mono
for the terminal (both OFL; downloading them needs the user's OK).
No live blur on a CPU compositor.

## Later, optional

SMP is not needed for the GUI: one core composes and flushes a 1080p
frame at 60 Hz comfortably. It waits until after the GUI, or for good.
Meanwhile new kernel code keeps it cheap to add later: state lives in the
kernel's tables rather than scattered globals, the current task is reached
through one accessor, and code takes a lock rather than relying on
interrupts being off where either would do.

- **SMP** (QEMU `-smp`). Start the other CPUs, lock the kernel's tables,
  flush TLBs across CPUs (shootdowns), and give each CPU its own run queue
  or a shared one. This is the biggest kernel change, and it gets harder
  with each feature.
