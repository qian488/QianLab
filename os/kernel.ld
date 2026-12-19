ENTRY(_start)

SECTIONS {
    . = 0x100000;
    .text : ALIGN(16) {
        KEEP(*(.text.entry))
        *(.text .text.*)
    }
    .rodata : ALIGN(16) { *(.rodata .rodata.*) }
    .data : ALIGN(16) { *(.data .data.*) *(.got .got.*) }
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.* COMMON)
        __bss_end = .;
    }
    /DISCARD/ : { *(.eh_frame*) *(.comment) *(.note*) }

    ASSERT(_start == 0x100000, "kernel entry must match Stage-2 high-memory load address")
    /* Keep at least 128 KiB above the kernel image for the extended heap below 2 MiB. */
    ASSERT(__bss_end <= 0x1e0000, "kernel exceeds 896 KiB high-memory window")
}
