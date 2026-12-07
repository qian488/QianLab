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
    /* The boot loader's temporary stack starts at 0x9f000. */
    ASSERT(__bss_end <= 0x9e000, "kernel and bootstrap stack overlap")
}
