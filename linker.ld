/* База загрузки: 0x40080000 для QEMU virt; для реального устройства
 * LOAD_BASE=0x80080000 (кратно 2 MiB + 0x80000). Передаётся через build.rs. */
ENTRY(_start)

KERNEL_BASE = DEFINED(LOAD_BASE) ? LOAD_BASE : 0x40080000;

SECTIONS
{
    . = KERNEL_BASE;
    __kernel_start = .;

    .text : ALIGN(4K) {
        __text_start = .;
        KEEP(*(.text.boot))
        *(.text .text.*)
        . = ALIGN(4K);
        __text_end = .;
    }

    .rodata : ALIGN(4K) {
        __rodata_start = .;
        *(.rodata .rodata.*)
        *(.got .got.*)
        . = ALIGN(4K);
        __rodata_end = .;
    }

    .data : ALIGN(4K) {
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4K);
        __data_end = .;
    }

    .bss (NOLOAD) : ALIGN(4K) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    /* Стек загрузки вне BSS, чтобы очистка BSS его не трогала. */
    .boot_stack (NOLOAD) : ALIGN(4K) {
        *(.boot_stack)
    }

    . = ALIGN(4K);
    __kernel_end = .;
    __image_size = __kernel_end - __kernel_start;

    /DISCARD/ : { *(.comment) *(.eh_frame*) *(.note*) }
}
