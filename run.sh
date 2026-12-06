#!/usr/bin/env bash
# Launches RustOS in QEMU.
#
# Usage:
#   ./run.sh              window + serial on this terminal (shell works in both)
#   ./run.sh --headless   no window, serial only (the `gui` command is unavailable)
#   ./run.sh [--headless] EXTRA_QEMU_ARGS...
#
# Environment: MEM=256M ./run.sh   (default 128M)
set -euo pipefail
cd "$(dirname "$0")"

KERNEL="build/kernel32.elf"
MEM="${MEM:-128M}"

if ! command -v qemu-system-x86_64 >/dev/null 2>&1; then
    echo "error: qemu-system-x86_64 not found; install QEMU first" >&2
    exit 1
fi
if [ ! -f "$KERNEL" ]; then
    echo "error: $KERNEL not found; run ./build.sh first" >&2
    exit 1
fi
if [ -n "$(find src linker.ld Cargo.toml -newer "$KERNEL" -print -quit)" ]; then
    echo "warning: sources are newer than $KERNEL; run ./build.sh to rebuild" >&2
fi

DISPLAY_ARGS=(-vga std)
if [ "${1:-}" = "--headless" ]; then
    DISPLAY_ARGS=(-display none)
    shift
fi

# -vga std     : Bochs VGA, required by the `gui` command
# -serial stdio: shell also usable from this terminal
# -no-reboot   : `reboot` exits QEMU instead of looping
exec qemu-system-x86_64 \
    -kernel "$KERNEL" \
    -m "$MEM" \
    "${DISPLAY_ARGS[@]}" \
    -serial stdio \
    -no-reboot \
    "$@"
