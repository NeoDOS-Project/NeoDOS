ENTRY(nxl_entry)
SECTIONS
{
    /* PIE: link at virtual 0.  Segments are page-separated so writable and
     * executable pages never overlap (strict W^X). */
    . = 0;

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
    .dynsym : { *(.dynsym) }
    .gnu.hash : { *(.gnu.hash) }
    .hash : { *(.hash) }
    .dynstr : { *(.dynstr) }
    .rela.dyn : { *(.rela.dyn) }
    .rela.plt : { *(.rela.plt) }
    .rodata : { *(.rodata*) }

    . = ALIGN(4096);
    .text : {
        *(.text.entry)
        *(.text*)
        *(.plt*)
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
