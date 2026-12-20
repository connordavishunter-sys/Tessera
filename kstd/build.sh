#!/bin/sh
# Build a project (a directory with a Cargo.toml) for kiln with std:
#   kstd/build.sh kstd/hello [more cargo build arguments]
# The result is build/kstd/target/x86_64-unknown-kiln/release/<name>.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
toolchain=${KSTD_TOOLCHAIN:-nightly}
"$here/setup.sh"
cd "$1"
shift
# cargo reads the standard library from this folder instead of the
# toolchain's (the variable is meant for cargo's own tests; nothing else
# makes build-std take a patched copy).
export __CARGO_TESTS_ONLY_SRC_ROOT=$root/build/kstd/library
export CARGO_TARGET_DIR=$root/build/kstd/target
exec cargo +"$toolchain" build --release -Zjson-target-spec -Zbuild-std=std,panic_abort \
  -Zbuild-std-features=compiler-builtins-mem --target "$here/x86_64-unknown-kiln.json" "$@"
