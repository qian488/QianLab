ENTRY(_start)

SECTIONS {
    . = 0x10000;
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

    ASSERT(_start == 0x10000, "kernel entry must match BIOS load address")
    ASSERT(__bss_end <= 0x90000, "kernel and heap overlap the stack reserve")
}
