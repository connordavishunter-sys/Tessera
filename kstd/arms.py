#!/usr/bin/env python3
"""Add kiln to the places in std's sys/ that choose a platform by `target_os`.

Each edit replaces text that must occur exactly once, so a toolchain whose
std is laid out differently stops here rather than half-working. Run by
kstd/setup.sh on a fresh copy of the library, after the overlay is in place.
"""
import sys
from pathlib import Path

SYS = Path(sys.argv[1]) / "std" / "src" / "sys"


def edit(rel, old, new):
    p = SYS / rel
    t = p.read_text()
    n = t.count(old)
    if n != 1:
        sys.exit(f"kstd/arms.py: {rel}: expected one {old[:60]!r}, found {n}")
    p.write_text(t.replace(old, new))


def arm(rel, before, name, body):
    """Put a `target_os = "kiln"` arm before the arm that starts with `before`."""
    edit(rel, before, f'    target_os = "kiln" => {{\n{body}    }}\n' + before)


# The platform layer itself.
arm("pal/mod.rs", "    _ => {\n        mod unsupported;\n        pub use self::unsupported::*;",
    "pal", "        mod kiln;\n        pub use self::kiln::*;\n")

# The heap.
arm("alloc/mod.rs", '    target_os = "hermit" => {\n        mod hermit;\n        use hermit as imp;',
    "alloc", "        mod kiln;\n        use kiln as imp;\n")
edit("alloc/mod.rs", 'any(target_os = "hermit", target_os = "solid_asp3", target_os = "uefi", target_os = "zkvm") => {',
     'any(target_os = "hermit", target_os = "kiln", target_os = "solid_asp3", target_os = "uefi", target_os = "zkvm") => {')

# Arguments: std's own container for them.
edit("args/mod.rs", '    target_os = "hermit",\n    target_os = "motor",\n    target_os = "uefi",\n    target_os = "wasi",\n    target_os = "xous",\n))]\nmod common;',
     '    target_os = "hermit",\n    target_os = "kiln",\n    target_os = "motor",\n    target_os = "uefi",\n    target_os = "wasi",\n    target_os = "xous",\n))]\nmod common;')
arm("args/mod.rs", "    _ => {\n        mod unsupported;\n        pub use unsupported::*;",
    "args", "        mod kiln;\n        pub use kiln::*;\n")

# exit(): a system call.
edit("exit.rs", '        target_os = "hermit" => unsafe { hermit_abi::exit(code) },',
     '        target_os = "hermit" => unsafe { hermit_abi::exit(code) },\n        target_os = "kiln" => crate::sys::pal::abi::exit(code as u8),')

# Errors, random numbers, standard I/O, the clock.
arm("io/error/mod.rs", '    target_os = "hermit" => {\n        mod hermit;', "io",
    "        mod kiln;\n        pub use kiln::*;\n")
edit("io/mod.rs", "pub use error::{decode_error_kind, errno, format_error, is_interrupted};",
     'pub use error::{decode_error_kind, errno, format_error, is_interrupted};\n#[cfg(target_os = "kiln")]\npub use error::from_code;')
arm("random/mod.rs", '    target_os = "hermit" => {\n        mod hermit;', "random",
    "        mod kiln;\n        pub use kiln::{fill_bytes, hashmap_random_keys};\n")
edit("random/mod.rs", '#[cfg(not(any(\n    target_os = "linux",\n    target_os = "android",',
     '#[cfg(not(any(\n    target_os = "kiln",\n    target_os = "linux",\n    target_os = "android",')
arm("stdio/mod.rs", "    _ => {\n        mod unsupported;", "stdio", "        mod kiln;\n        pub use kiln::*;\n")
edit("time/mod.rs", "    _ => {\n        mod unsupported;\n        use unsupported as imp;",
     '    target_os = "kiln" => {\n        mod kiln;\n        use kiln as imp;\n    }\n    _ => {\n        mod unsupported;\n        use unsupported as imp;')

# Threads: sleep and yield are real, the rest is still unsupported.
edit("thread/mod.rs", '    _ => {\n        mod unsupported;\n        pub use unsupported::{\n            DEFAULT_MIN_STACK_SIZE, Thread, available_parallelism, current_os_id, set_name, sleep,\n            yield_now,\n        };',
     '    target_os = "kiln" => {\n        mod kiln;\n        pub use kiln::{DEFAULT_MIN_STACK_SIZE, Thread, available_parallelism, sleep, yield_now};\n\n        #[expect(dead_code)]\n        mod unsupported;\n        pub use unsupported::{current_os_id, set_name};\n    }\n    _ => {\n        mod unsupported;\n        pub use unsupported::{\n            DEFAULT_MIN_STACK_SIZE, Thread, available_parallelism, current_os_id, set_name, sleep,\n            yield_now,\n        };')

# Locks: the futex ones, over sys/sync/futex/kiln.rs.
arm("sync/futex/mod.rs", '    target_os = "hermit" => {\n        mod hermit;', "futex", "        mod kiln;\n        pub use kiln::*;\n")
for f in ("mutex", "condvar", "once", "rwlock", "thread_parking"):
    edit(f"sync/{f}/mod.rs", '        target_os = "hermit",\n', '        target_os = "hermit",\n        target_os = "kiln",\n')

# Thread-local keys, and the guard that runs their destructors.
edit("thread_local/mod.rs", "        all(not(target_thread_local), target_os = \"windows\") => {\n            #[cfg(test)]\n            mod tests;\n            mod windows;",
     '        target_os = "kiln" => {\n            mod racy;\n            mod kiln;\n            pub(super) use racy::LazyKey;\n            pub(super) use kiln::{Key, get, set};\n            pub(crate) use kiln::run_dtors;\n            use kiln::{create, destroy};\n        }\n        all(not(target_thread_local), target_os = "windows") => {\n            #[cfg(test)]\n            mod tests;\n            mod windows;')

# std's build script calls the targets it knows "supported"; others get the
# `restricted_std` gate on use.
edit("../../build.rs", '        || target_os == "hermit"\n', '        || target_os == "hermit"\n        || target_os == "kiln"\n')
