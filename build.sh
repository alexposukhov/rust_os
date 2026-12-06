#!/usr/bin/env bash
# Builds the kernel and converts it to the ELF32 container QEMU's -kernel loader needs.
set -euo pipefail
cd "$(dirname "$0")"

cargo build --release

SYSROOT="$(rustc --print sysroot)"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
OBJCOPY="$SYSROOT/lib/rustlib/$HOST/bin/rust-objcopy"
if [ ! -x "$OBJCOPY" ]; then
    OBJCOPY="objcopy"
fi

mkdir -p build
"$OBJCOPY" -O elf32-i386 target/x86_64-unknown-none/release/rustos build/kernel32.elf
echo "built build/kernel32.elf"
