/* EL0 framebuffer demo.
 *
 * Linked at the loader's fixed code address (config::USER_CODE_BASE =
 * USER_VA_BASE + 0x1_0000 = 0x10_0001_0000). The loader copies the raw binary
 * to that VA and maps it RX, so any absolute address the compiler emits is
 * correct at run time. The image contains no writable data: all mutable state
 * lives on the EL0 stack or in an anonymous mmap.
 */
ENTRY(_start)

SECTIONS
{
    . = 0x1000010000;

    .text : {
        *(.text._start)
        *(.text .text.*)
    }
    .rodata : {
        *(.rodata .rodata.*)
        *(.got .got.*)
    }
    .data : {
        *(.data .data.*)
    }
    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    }

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.ARM.exidx* .ARM.extab*)
        *(.note .note.*)
    }

    /* The loader maps the image RX and copies only file bytes, so writable
     * data would fault at run time. All mutable state belongs on the stack or
     * in an anonymous mmap; fail the link if that invariant breaks. */
    ASSERT(SIZEOF(.data) == 0, "EL0 image must not contain .data")
    ASSERT(SIZEOF(.bss) == 0, "EL0 image must not contain .bss")
}
