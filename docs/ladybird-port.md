# Porting Ladybird to kiln: a survey

A read-only survey, made on 2026-12-19 from the master branch of
`LadybirdBrowser/ladybird`, read from GitHub without cloning. Nothing was built,
so what follows is what the sources and build files say, not what a port found.
The tree listing was truncated: the libraries and services were seen in full,
but not all of `Tests/` and `UI/`. Sizes are approximate. Ladybird moves fast,
so check the current state before relying on any of this.

## The short version

Ladybird fits kiln better than the other large engines, and is still a large
job. The codebase is now mostly Rust, so the std port (`kstd/`) applies
directly, but a C++23 shell remains and needs a C++ toolchain, libc++ and a
libc. The operating-system surface it uses is small: about 77 `libc` functions
on the Rust side, and a few dozen more in C++. The hard parts are the toolchain,
the dependencies (Skia, ICU, HarfBuzz, FreeType), painting without a GPU, and
a frontend, not the kernel.

## What the code is

| | Non-test source |
| --- | --- |
| Rust | about 75 MB, in about 60 crates: most of LibWeb, LibJS, LibWasm, IPC, the network server, and the compositor core |
| C++ | about 23 MB: LibWeb's rest (8 MB), LibWebView, the UI glue (5 MB), AK, WebContent, the Skia-based painting, LibCore |

The Rust crates need `std`, the `libc` crate and a few others. The C++ half
needs a C++23 compiler (CI uses gcc-16 or clang-22) and a C++ runtime.

## Build and dependencies

CMake 3.30+ drives Cargo, and vcpkg builds the C and C++ dependencies. The only
frontend in `UI/` is Qt 6.10.

**Must be ported:** Skia, ICU (78), HarfBuzz, FreeType, simdjson, simdutf,
fast-float, sqlite, zlib, brotli, zstd, libpng, libjpeg-turbo, libwebp, tiff,
libavif with dav1d, wuffs, libpsl, mimalloc, OpenSSL.

**Droppable or optional:** ffmpeg and the media servers, ANGLE, Vulkan, D-Bus,
fontconfig, SDL3, libedit, the audio and camera servers.

**Unclear:** whether `curl` is still on the main networking path. The network
server now uses Rust crates (`tokio`, `socket2`, `getrandom`).

**Build switches that help**

- `ENABLE_GUI_TARGETS=OFF`: builds the libraries and utilities without LibWeb.
  The JS shell is a first milestone.
- `ENABLE_JS_JIT=OFF`: kiln never maps memory executable, so no JIT. The Wasm
  JIT is a separate crate; its switch wasn't found.
- `BUILD_SHARED_LIBS=OFF`: static builds, which kiln needs.

## The operating-system surface

What the Rust crates (AK, LibCore, LibIPC, LibHTTP, LibDNS, LibGC, LibJS,
RequestServer, the compositor core) call through the `libc` crate:

| Area | Functions |
| --- | --- |
| Memory | `mmap`, `munmap`, `mprotect`, `madvise`, `memfd_create`, `shm_open`, `shm_unlink`, `getrlimit`, `setrlimit`, `prctl`, `sysconf(_SC_PAGESIZE)`, `malloc`, `calloc`, `free` |
| IPC and events | `socketpair`, `sendmsg`, `recvmsg` (with file descriptors passed), `pipe`, `eventfd`, `epoll_create1`, `epoll_ctl`, `epoll_wait`, `kqueue` and `kevent` (macOS), `poll`, `fcntl`, `ioctl`, `dup2`, `shutdown`, `setsockopt` |
| Threads and time | `pthread_self`, `pthread_getattr_np`, `pthread_attr_*`, `clock_gettime`, `usleep`, `alarm`, `gettid`, `getauxval` |
| Files | `fstat`, `fstatfs`, `statvfs`, `lseek`, `sendfile`, `read`, `write`, `close` |
| Process | `getpid`, `_exit` |

The C++ side adds `fork`, `posix_spawn`, `vfork`, `execve`, `waitpid`,
`sigaction`, `sigaltstack`, `sigprocmask`, `accept4`, `getsockopt`, `dup3`,
`openat`, `readdir`, `flock`, `dlopen`, `dlsym`, `getaddrinfo`, `inotify` and
the Linux-only `seccomp`, `landlock` and `SO_PEERCRED`. The sandboxing ones
would be replaced by kiln's handles, not emulated.

Crates that sit between the code and the OS, and will need a kiln backend or
patch: `libc` (no kiln target), `tokio` over `mio` (the selector: epoll or
kqueue today; whether `mio` has a `poll` fallback usable here is unchecked),
`socket2`, `getrandom` (it allows a custom backend, which could be the `rng`
handle), `mimalloc` (optional).

## How it maps onto kiln

- **Processes:** 14 services (WebContent, RequestServer, Compositor,
  ImageDecoder, MediaServer, AudioServer, CameraServer, Hub, ProcessReaper,
  SystemProbe, VideoDecoderServer, WebDriver, WebRTCClient, CrashSymbolizer)
  talk over Unix sockets with fd passing. Kiln tasks, endpoints and handles fit
  that well, and the per-site sandboxing is natural: a renderer with no
  network handle.
- **Shared bitmaps:** kiln memory objects (`mem_create`, `mem_map`). Limits to
  raise: 64 MiB per object, 32 mappings per task, 64 MiB of heap per task. A
  page process typically wants hundreds of MB.
- **IPC transport:** LibIPC has feature flags (`cpp_transport`,
  `local_handle_broker`) that suggest a pluggable transport. A native kiln
  transport might beat emulating sockets; how clean that seam is, wasn't
  checked.
- **No JIT:** kiln's `mem_map` is never executable.

## Painting and the frontend

The compositor service has a CPU path (Skia's raster surfaces,
`initialize_cpu_raster_for_this_cpu`, a `GpuPainting` feature switch) but is
built around Vulkan, Metal and DRM, with shared image buffers for
presentation. A software path that presents to kiln's display server (a kiln
surface in shared memory) would need real work.

Only a Qt frontend exists in `UI/`. A kiln frontend would be written against
LibWebView (the C++ glue layer) and the toolkit, or would speak the
WebContent protocol directly.

## Open risks

- Getting Skia, ICU, HarfBuzz and FreeType to cross-compile for kiln is
  unmeasured. It is probably the largest unknown.
- `tokio`'s need for a `mio` selector.
- A software presentation path for the compositor.
- Upstream churn: patches will need rebasing.
- C++ in a Rust-only repository, and a CMake and vcpkg build next to `make`.

## Order of work

Each step is useful on its own.

1. ~~Kernel futex~~ (done: syscalls 47 and 48, used by std's locks) and
   ~~thread-local storage~~ (done: `set_tls`, syscall 49, a per-thread FS
   base; `user/pie.ld` brackets the template; std's `_start` and thread
   start build each block; `#[thread_local]` and `thread_local!` are plain
   loads). A C library does the same in its startup, as musl's
   `__set_thread_area`.
2. `std::fs`, `std::net`, and waiting on several handles at once for std.
3. A cross sysroot: clang, musl, libc++ and libc++abi, compiler-rt, targeting
   kiln, with a C++ "hello" running.
4. The POSIX layer (about 100 functions) and a kiln target for the `libc` crate.
5. The no-GUI Ladybird build: the JS shell is the first real test.
6. Headless LibWeb, rendering a page to a bitmap.
7. A kiln frontend, and a software presentation path.

## Estimate

Because the Rust side's needs are small, "many months" is a better guess than
"a year or more", for one person. The unknowns above could change that, and
the guess hasn't been tested by building anything.
