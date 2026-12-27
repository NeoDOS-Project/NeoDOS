ENTRY(nxl_entry)
SECTIONS
{
    /* Fixed-base NXL: export table must stay at the slot base. */
    . = 0x1e000000;

    .export_table : {
        KEEP(*(.export_table))
    }

    .dynamic : {
        *(.dynamic)
    }

    .got : {
        *(.got)
        *(.got.plt)
    }

    . = ALIGN(4096);
    .text : {
        *(.text.entry)
        *(.text*)
        *(.rodata*)
    }

    . = ALIGN(4096);
    .data : {
        *(.data*)
    }

    .bss : {
        *(.bss*)
        *(COMMON)
    }

}
