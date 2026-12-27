ENTRY(_start)
SECTIONS
{
    . = 0;
    __user_start = .;

    .text : {
        *(.text.entry)
        *(.text*)
        *(.plt*)
    }

    /* Page-separate read-only and writable segments so the loader can enforce
     * strict page-granular W^X (a page is never both writable and executable). */
    . = ALIGN(4096);
    .dynsym : { *(.dynsym) }
    .gnu.hash : { *(.gnu.hash) }
    .hash : { *(.hash) }
    .dynstr : { *(.dynstr) }
    .rela.dyn : { *(.rela.dyn) }
    .rela.plt : { *(.rela.plt) }
    .rodata : {
        *(.rodata*)
    }

    .note : {
        *(.note*)
    }

    . = ALIGN(4096);
    .dynamic : {
        *(.dynamic)
    }

    .got : {
        *(.got)
        *(.got.plt)
    }

    .data : {
        *(.data*)
    }

    .bss : {
        *(.bss*)
        *(COMMON)
    }

    __user_end = .;
}
