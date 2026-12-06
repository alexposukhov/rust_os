/* Kernel is loaded at 1 MiB, physical == virtual (identity mapped). */
ENTRY(_start)
OUTPUT_FORMAT(elf64-x86-64)

SECTIONS
{
    . = 1M;
    kernelStart = .;

    /* Multiboot headers must sit within the first 8 KiB of the image. */
    .multiboot : { KEEP(*(.multiboot)) }

    /* 32-bit entry code (protected mode -> long mode switch). */
    .boot : { *(.boot) }

    .text   : ALIGN(4096) { *(.text .text.*) }
    .rodata : ALIGN(4096) { *(.rodata .rodata.*) }
    .data   : ALIGN(4096) { *(.data .data.*) }
    .bss    : ALIGN(4096) { *(COMMON) *(.bss .bss.*) }

    kernelEnd = ALIGN(4096);

    /DISCARD/ : { *(.eh_frame*) *(.comment) }
}
