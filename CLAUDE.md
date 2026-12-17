# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

kiln is a tiny x86_64 microkernel in Rust (UEFI boot, glaze shell, GUI on its own toolkit). `README.md` is the long manual (design, protocols, every test); `PLAN.md` is the roadmap and the working routine; `docs/apps.md` and `server/FORMAT.md` are design notes for permissions/apps and tpkg packages.

## Rules

- Don't hand-edit `.config`; run `make` or `make defconfig` to update it from `kiln.kconfig`.
- Tests expect default options; check `make test` output for options that differ from defaults.
- Use `KVM=1` or `MEMORY=...` on the make command line to override the configured value for one run.

## Commands

Everything goes through `make` (it brings `.config` up to date first, then builds as needed):

- `make` builds the ESP at `build/esp/`. `make run` is QEMU with a window plus serial in the terminal; `make run-serial` is headless (quit with Ctrl-A X).
- `make test` runs host tests, `tools/boot_test.py` (broken-ESP scenarios), then the main suite `tools/ktest/` (Python, stdlib only) that drives glaze over serial in QEMU. Narrow it with `make test TEST_ARGS="-k crash"` (runs up to and including matching tests). Add `KVM=1` for speed.
- `make kx-test` is host-only: `cargo test --workspace` (KX format, file system, drivers' logic, config). One crate: `cargo test -p storage`; one test: `cargo test -p storage <name>`.
- `make um` / `run-um` / `um-test` build and run kiln as a Linux process (arch/um), with no QEMU. It leaves out PCI, USB, NVMe, ACPI and the framebuffer, so there is no `/disk`.
- `make bochs`, `bochs-test` run under Bochs (`tools/bochs.py`; not part of `make test`).
- `make packages` / `serve-packages` build the tpkg recipes in `server/recipes` and serve them over HTTPS on 10.0.2.2:8443.
- `make config` (terminal) and `make xconfig` (window) edit options; `target/release/kconfig diff` shows non-default options.
- No linter is configured. `./loc.sh` counts lines.

## Architecture

Three separate build targets, which is why the build isn't one `cargo build`:

- **Root workspace** (`Cargo.toml`, one `target/`, one lock): `abi`, `lib/*`, `tools/*`, and every user program under `user/`. User programs are `no_std`, built for `x86_64-unknown-linux-gnu`, linked with `user/pie.ld`, then converted by `elf2kx` (`tools/kx`) into KX images.
- **`kernel/`** (target `x86_64-unknown-none`) and **`boot/`** (UEFI loader, `x86_64-unknown-uefi`) are excluded from the workspace and build in their own folders. So do `tools/xconfig` (egui) and `server/` (`tpkg-server`, uses std).
- Host-testable logic lives in `lib/*` (each with `tests/`) and is `no_std`, shared by the kernel, programs and host tests. Put new parsing/format logic there so `make kx-test` can cover it.

Microkernel shape: the kernel does only address spaces, scheduling, IPC, memory objects and interrupt delivery. Everything else is a user task talking over typed message passing with capability handles (no ambient authority): drivers in `user/drivers/`, servers in `user/services/` (fs, names, init, input, display, net, time, acpi, ramdisk), programs in `user/apps/`. Boot sequence: loader reads the ESP, the kernel starts only the boot programs listed in `kernel/src/boot.rs` (with the handles each gets), then `init` starts the rest from `/etc/init` on the initial ramdisk, and the kernel restarts crashed tasks.

`abi/` is the contract between loader, kernel and programs (`#[repr(C)]`). Protocols are one module each in `abi/src/proto/`. A new service or protocol touches `abi`, the server, its clients, and usually `kernel/src/boot.rs` plus the Makefile's `PROGRAMS`/`BOOT_PROGRAMS`/`SPAWNED` lists.

`kiln.kconfig` options reach code two ways: the Makefile includes `.config` as `KILN_*` variables, and `abi/build.rs` turns them into `abi::config` constants used by the kernel and programs. A new option needs a `kiln.kconfig` entry only.

The GUI stack: `display` (compositor, restartable; clients keep surfaces and reattach), `lib/gfx` (canvas, text, theme, widgets), `user/toolkit` (app window/event loop), and the `shell` program (taskbar). Output of `gfx` is checked pixel for pixel against the host (`tools/gfxref`).

## Working notes

- QEMU under KVM needs `kernel-irqchip=split` (the Makefile sets it) or serial output stalls.
- `make test` currently hangs in `disk_fs_restart` if test images live on btrfs; keep them on tmpfs.
- `.config` on this machine may not be the defaults (for example `RAMDISK_MIB=6`); for a trustworthy `make test`, back it up, run `make defconfig`, test, then restore.
- Routine from `PLAN.md`: one test run (three if scheduler, interrupts or IPC change), fault-inject only new kernel paths and parsers, update the README in batches. After fault injection, `touch` the restored files or make keeps the faulted build.
