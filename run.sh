#!/usr/bin/env bash
# Launches the kernel in QEMU. Shell is usable in the QEMU window AND on this terminal (serial).
set -euo pipefail
cd "$(dirname "$0")"

exec qemu-system-x86_64 \
    -kernel build/kernel32.elf \
    -m 128M \
    -vga std \
    -serial stdio \
    -no-reboot
