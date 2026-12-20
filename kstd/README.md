# kstd: Rust's `std` on kiln

Programs for kiln are `no_std` Rust on `ulib`. kstd adds a target,
`x86_64-unknown-kiln`, for which the real standard library works: `println!`,
`Vec`, `HashMap`, `Instant`, `Mutex`, `thread::spawn`, `mpsc`, `std::env::args`,
`process::exit`, panics with their messages. A program written against `std`
(any crate that needs it) runs as a kiln task: the same static
position-independent executable, the same KX image, the same handles and
permissions as the ones built without it.

```
kiln> run hello-std threads
threads: results [0, 10, 20, 30], counter 4000
channel: [0, 1, 4, 9, 16]
dropped thread-local of worker
```

## Building

It needs the nightly toolchain and its std sources (`-Zbuild-std`):

```
rustup component add rust-src --toolchain nightly
make KSTD=1 all          # the image, with kstd's programs in the ramdisk
make KSTD=1 test         # and the suite, with their tests
```

Without `KSTD=1` nothing here is built and the default build needs no nightly
(the std tests in the suite say they didn't run). To build one program by
hand: `kstd/build.sh kstd/hello`; the ELF lands in
`build/kstd/target/x86_64-unknown-kiln/release/`, and `elf2kx` makes it a KX
image, as for any program.

A new program is a directory `kstd/<name>` (a Cargo project of its own, with a
`[workspace]` table, and a `build.rs` that links it as `kstd/hello/build.rs`
does) named `<name>-std` in `KSTD_PROGRAMS` in the Makefile.

## How it works

Rust's std chooses its platform in `library/std/src/sys/*`, one `cfg_select!`
per subsystem (allocator, stdio, time, threads, locks...), and an unknown OS
falls back to "unsupported" for most of them. kstd gives `target_os = "kiln"`
its own arm in each, rather than forking std:

- `x86_64-unknown-kiln.json` is the target: baseline x86-64 with SSE (`core`
  is built from source for it, so nothing is soft-float), `os = "kiln"`,
  `panic = "abort"`, native thread-local storage (`pal/kiln/tls.rs`).
- `overlay/` has the new files, laid out as in std's `library/`. `pal/kiln`
  is the platform layer: `_start`, the system calls (`abi.rs`) and the
  runtime hooks. Beside it, `alloc`, `args`, `stdio`, `time`, `thread`,
  `sync/futex`, `thread_local/key`, `io/error` and `random` each implement
  one subsystem.
- `arms.py` adds the `target_os = "kiln"` arms to the lists that pick them. Each
  edit must match exactly once, so a toolchain whose std is laid out
  differently stops there, not half-working.
- `setup.sh` copies the toolchain's std sources to `build/kstd/library`,
  applies both, and adds `lib/heap` as the allocator (the one ulib uses). It
  runs again only when the toolchain or any of these files change.
- `build.sh` runs cargo with `-Zbuild-std` over that copy.

std can't depend on the `abi` crate (the copy has to build with the std
sources alone), so `pal/kiln/abi.rs` repeats the numbers and structures it
needs. `abi/tests/kstd.rs` checks them against `abi`, so they can't drift.

## What each part does today

| std | on kiln |
| --- | --- |
| entry, exit | `_start` calls std's `main`; `process::exit` is `exit`; a panic or `abort` ends the task with status 101, as ulib's panics do |
| `print!`, `io::stdout`, `stderr` | the `console` handle (or the pipe a pipeline gave): WRITE in 192-byte messages; stderr goes to the same place |
| `io::stdin` | the console's READ |
| `env::args` | `task_args` split at white space; argument 0 is the task's name. `env::vars` is empty |
| heap | `lib/heap` over `mem_alloc` (at most `HEAP_MAX`, 64 MiB) |
| `Instant` | nanoseconds since boot |
| `SystemTime` | the CMOS clock at boot, counted on by the same clock (`time set` isn't seen) |
| `thread::spawn`, `join`, `scope` | `thread_create` and `task_wait`; stacks are at most 1 MiB, 256 KiB by default; 16 threads besides the first |
| `Mutex`, `Condvar`, `Once`, `RwLock`, `park` | std's futex-based ones over `sync/futex/kiln.rs`, which calls the kernel's `futex_wait` and `futex_wake`: a blocked thread sleeps in the kernel |
| `thread_local!`, `#[thread_local]` | native: each thread has a block (copied from `.tdata`, zeros for `.tbss`) with the thread pointer (`%fs:0`) at its end, set with the kernel's `set_tls` at `_start` and at each thread's start; an access is a plain load. Destructors run when a thread ends (std's list, run from a key destructor, `thread_local/key/kiln.rs`) |
| `HashMap` seeds, `random` | the `rng` handle (the `random` permission) when there is one; otherwise addresses and the TSC for `HashMap`, and `random` panics |
| `available_parallelism` | 1 (there is one CPU) |

## Not yet

- **Files** (`std::fs`, `Path`, `current_dir`): the fs server's protocol
  (`/disk`, the ramdisk) has to become `File`, `OpenOptions`, `read_dir`.
- **Network** (`TcpStream`, `UdpSocket`, `lookup_host`): the net server's.
- **`process::Command`**: `spawn` takes a KX image from memory and a set of
  handles, not a path and an environment; it will need a mapping.
- **`env::vars`, `current_dir`, `current_exe`**, and std's other OS-ish APIs
  are `unsupported`: they return `ErrorKind::Unsupported`.
- **Unwinding.** `panic = "abort"` only, like the rest of kiln.
- **The `cc` crate** for C in dependencies (`ring`): it needs to know the
  target.
- **Build integration**: the std programs are built in a project of their own
  (`kstd/hello`), not the workspace, since the workspace builds for the host
  target. Packages for `tpkg` aren't made from them yet.
