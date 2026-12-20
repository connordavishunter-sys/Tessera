#!/bin/sh
# Make build/kstd/library: the nightly toolchain's std sources with kiln added.
# (kstd/README.md). Idempotent: it does nothing while the copy is current.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
out=$root/build/kstd
toolchain=${KSTD_TOOLCHAIN:-nightly}
src=$(rustc +"$toolchain" --print sysroot)/lib/rustlib/src/rust/library
[ -f "$src/Cargo.toml" ] || { echo "kstd: no std sources: rustup component add rust-src --toolchain $toolchain" >&2; exit 1; }

# Everything the copy is made from: the toolchain, and our files.
stamp=$( (rustc +"$toolchain" -vV; cd "$here" && find overlay arms.py -type f | sort | xargs cat; cat "$root/lib/heap/src/lib.rs") | sha256sum | cut -d' ' -f1)
if [ -f "$out/stamp" ] && [ "$(cat "$out/stamp")" = "$stamp" ]; then exit 0; fi

rm -rf "$out"
mkdir -p "$out"
cp -r "$src" "$out/library"
chmod -R u+w "$out/library"
cp -r "$here/overlay/library/." "$out/library/"
# lib/heap is the heap std's System allocator uses; as a module, not a crate.
sed '/^#!\[no_std\]/d' "$root/lib/heap/src/lib.rs" > "$out/library/std/src/sys/alloc/kiln_heap.rs"
python3 -I "$here/arms.py" "$out/library"
echo "$stamp" > "$out/stamp"
