//! Boot entry: Multiboot (v1 + v2) headers and the 32-bit -> 64-bit switch.
//!
//! Design decisions:
//! * QEMU's `-kernel` only understands Multiboot v1 (and only 32-bit ELF), so
//!   we ship a v1 header for QEMU and a v2 header for GRUB2. Both land in the
//!   same 32-bit entry point. The build script converts the ELF64 to ELF32
//!   (`objcopy -O elf32-i386`); the `_start` code itself is 32-bit anyway.
//! * We identity-map the first 4 GiB with 2 MiB pages (enough for RAM plus the
//!   PCI framebuffer BAR) and keep the boot GDT forever: everything runs in
//!   ring 0, so no TSS/user segments are required.

use core::arch::global_asm;

global_asm!(
    r#"
.section .multiboot, "a"
.align 4
mbOneStart:
    .long 0x1BADB002
    .long 0x00000003
    .long -(0x1BADB002 + 0x00000003)

.align 8
mbTwoStart:
    .long 0xE85250D6
    .long 0
    .long mbTwoEnd - mbTwoStart
    .long 0x100000000 - (0xE85250D6 + 0 + (mbTwoEnd - mbTwoStart))
    .short 0
    .short 0
    .long 8
mbTwoEnd:

.section .boot, "ax"
.code32
.global _start
_start:
    cli
    movl $bootStackTop, %esp
    movl %eax, %ebp                 # multiboot magic
                                    # ebx keeps the multiboot info pointer

    # PML4[0] -> PDPT
    movl $bootPdpt, %eax
    orl  $3, %eax
    movl %eax, bootPml4

    # PDPT[0..4] -> four consecutive page directories
    xorl %ecx, %ecx
.LpdptLoop:
    movl %ecx, %eax
    shll $12, %eax
    addl $bootPd, %eax
    orl  $3, %eax
    movl %eax, bootPdpt(,%ecx,8)
    incl %ecx
    cmpl $4, %ecx
    jb   .LpdptLoop

    # 2048 PD entries, each a 2 MiB identity-mapped page (present|write|huge)
    xorl %ecx, %ecx
.LpdLoop:
    movl %ecx, %eax
    shll $21, %eax
    orl  $0x83, %eax
    movl %eax, bootPd(,%ecx,8)
    incl %ecx
    cmpl $2048, %ecx
    jb   .LpdLoop

    movl %cr4, %eax
    orl  $0x20, %eax                # PAE
    movl %eax, %cr4

    movl $bootPml4, %eax
    movl %eax, %cr3

    movl $0xC0000080, %ecx          # EFER
    rdmsr
    orl  $0x100, %eax               # LME
    wrmsr

    movl %cr0, %eax
    orl  $0x80000001, %eax          # PG | PE
    movl %eax, %cr0

    lgdt bootGdtDesc
    ljmp $0x08, $longModeEntry

.code64
longModeEntry:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movl %ebp, %edi                 # arg0: multiboot magic (zero-extends)
    movl %ebx, %esi                 # arg1: multiboot info pointer
    xorq %rbp, %rbp
    call kernelMain
.LhaltForever:
    cli
    hlt
    jmp .LhaltForever

.align 8
bootGdt:
    .quad 0x0000000000000000
    .quad 0x00AF9A000000FFFF        # 64-bit code
    .quad 0x00CF92000000FFFF        # data
bootGdtEnd:
bootGdtDesc:
    .word bootGdtEnd - bootGdt - 1
    .long bootGdt

.section .bss.boot, "aw", @nobits
.align 4096
bootPml4:  .skip 4096
bootPdpt:  .skip 4096
bootPd:    .skip 16384
.align 16
bootStackBottom: .skip 65536
bootStackTop:

.section .text
"#,
    options(att_syntax)
);
