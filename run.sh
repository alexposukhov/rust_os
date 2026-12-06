#!/usr/bin/env bash
# Launches RustOS in QEMU.
#
# Usage:
#   ./run.sh              window + serial on this terminal (shell works in both)
#   ./run.sh --headless   no window, serial only (the `gui` command is unavailable)
#   ./run.sh [--headless] EXTRA_QEMU_ARGS...
#
# Environment: MEM=256M ./run.sh   (default 128M)
#              SHARE=/some/dir ./run.sh   host folder offered to the guest over
#                                         virtio-9p (default: ./share, created if
#                                         missing); in RustOS: mount -t 9p hostshare /mnt
#              FULLSCREEN=1 ./run.sh      start the QEMU window fullscreen (then use e.g.
#                                         `gui 1920 1080` to match your monitor)
#              NO9P=1 ./run.sh            do not attach the 9p device
#              NONET=1 ./run.sh           do not attach the virtio network card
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
if [ "${FULLSCREEN:-0}" = "1" ]; then
    DISPLAY_ARGS+=(-full-screen)
fi
if [ "${1:-}" = "--headless" ]; then
    DISPLAY_ARGS=(-display none)
    shift
fi

SHARE_ARGS=()
if [ "${NO9P:-0}" != "1" ]; then
    SHARE="${SHARE:-$PWD/share}"
    mkdir -p "$SHARE"
    # Legacy (disable-modern) virtio: the kernel driver uses the I/O-port interface.
    SHARE_ARGS=(
        -fsdev "local,id=hostshare,path=$SHARE,security_model=none"
        -device "virtio-9p-pci,fsdev=hostshare,mount_tag=hostshare,disable-modern=on"
    )
fi

NET_ARGS=()
if [ "${NONET:-0}" != "1" ]; then
    # User-mode (SLIRP) networking: guest 10.0.2.15, gateway 10.0.2.2, no root needed.
    NET_ARGS=(
        -netdev "user,id=net0"
        -device "virtio-net-pci,netdev=net0,disable-modern=on"
    )
fi

# -machine vmport=on: enables the VMware backdoor so the GUI can use an absolute mouse
# -vga std     : Bochs VGA, required by the `gui` command
# -serial stdio: shell also usable from this terminal
# -no-reboot   : `reboot` exits QEMU instead of looping
exec qemu-system-x86_64 \
    -kernel "$KERNEL" \
    -m "$MEM" \
    -machine vmport=on \
    "${DISPLAY_ARGS[@]}" \
    -serial stdio \
    -no-reboot \
    ${SHARE_ARGS[@]+"${SHARE_ARGS[@]}"} \
    ${NET_ARGS[@]+"${NET_ARGS[@]}"} \
    "$@"
