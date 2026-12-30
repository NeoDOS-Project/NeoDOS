use core::arch::global_asm;

global_asm!(
    ".section .text.entry, \"ax\"",
    ".global _start",
    "_start:",
    "cld",
    "mov esp, 0x1FFF0000",
    "and esp, 0xFFFFFFF0",
    // SysV function entry expects RSP % 16 == 8 (as if a return address had
    // been pushed); rust_start is a normal extern "sysv64" function.
    "sub esp, 8",
    "jmp rust_start",
);
