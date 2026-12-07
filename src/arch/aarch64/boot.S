// Точка входа. x0 = физический адрес DTB.
// Внимание: в этом файле нельзя использовать фигурные скобки (шаблон global_asm!).

.section .text.boot, "ax"
.global _start
_start:
    b       boot_entry
    .long   0
    .quad   0x80000             // text_offset (Linux arm64 Image header)
    .quad   __image_size
    .quad   0x2                 // flags: LE, 4K pages
    .quad   0
    .quad   0
    .quad   0
    .long   0x644d5241          // "ARM\x64"
    .long   0

boot_entry:
    msr     daifset, #0xf       // маскируем все исключения
    mov     x19, x0             // сохранить DTB
    adr     x20, el1_entry      // куда продолжить на EL1
    b       el_common

// Вторичные ядра: PSCI CPU_ON, x0 = адрес SecondaryBoot (stack_top, cpu).
.global secondary_entry
secondary_entry:
    msr     daifset, #0xf
    mov     x19, x0
    adr     x20, el1_sec_entry
    b       el_common

el_common:
    mrs     x1, CurrentEL
    lsr     x1, x1, #2
    and     x1, x1, #3
    cmp     x1, #2
    b.eq    el2_entry
    cmp     x1, #1
    b.ne    1f
    br      x20
1:  wfe                         // EL3/EL0 не поддерживаются
    b       1b

el2_entry:
    mov     x0, #(1 << 31)      // HCR_EL2.RW = 1 (EL1 в AArch64)
    msr     hcr_el2, x0
    mrs     x0, cnthctl_el2
    orr     x0, x0, #3          // EL1 может читать счётчик/таймер
    msr     cnthctl_el2, x0
    msr     cntvoff_el2, xzr
    mrs     x0, midr_el1
    msr     vpidr_el2, x0
    mrs     x0, mpidr_el1
    msr     vmpidr_el2, x0
    mov     x0, #0x33ff         // CPTR_EL2: без ловушек FP/SIMD
    msr     cptr_el2, x0
    msr     hstr_el2, xzr
    mrs     x0, S3_4_C12_C9_5   // ICC_SRE_EL2
    orr     x0, x0, #0xf        // SRE | DFB | DIB | Enable
    msr     S3_4_C12_C9_5, x0
    isb
    mov     w0, #0x0800         // SCTLR_EL1: RES1, MMU и кэши выключены
    movk    w0, #0x30d0, lsl #16
    msr     sctlr_el1, x0
    mov     x0, #0x3c5          // SPSR_EL2: DAIF masked, EL1h
    msr     spsr_el2, x0
    msr     elr_el2, x20
    eret

el1_entry:
    msr     tpidr_el1, xzr
    mov     w0, #0x0800
    movk    w0, #0x30d0, lsl #16
    msr     sctlr_el1, x0
    mov     x0, #(3 << 20)      // CPACR_EL1.FPEN = 0b11
    msr     cpacr_el1, x0
    isb
    adrp    x0, exception_vectors
    add     x0, x0, :lo12:exception_vectors
    msr     vbar_el1, x0
    isb
    msr     spsel, #1
    adrp    x0, __boot_stack_top
    add     x0, x0, :lo12:__boot_stack_top
    mov     sp, x0
    // очистка BSS
    adrp    x0, __bss_start
    add     x0, x0, :lo12:__bss_start
    adrp    x1, __bss_end
    add     x1, x1, :lo12:__bss_end
2:  cmp     x0, x1
    b.hs    3f
    stp     xzr, xzr, [x0], #16
    b       2b
3:  mov     x0, x19
    mov     x29, xzr
    mov     x30, xzr
    bl      kernel_main
4:  wfe
    b       4b

el1_sec_entry:
    mov     w0, #0x0800
    movk    w0, #0x30d0, lsl #16
    msr     sctlr_el1, x0
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0
    isb
    adrp    x0, exception_vectors
    add     x0, x0, :lo12:exception_vectors
    msr     vbar_el1, x0
    isb
    msr     spsel, #1
    ldr     x1, [x19, #0]       // SecondaryBoot.stack_top
    mov     sp, x1
    mov     x0, x19
    mov     x29, xzr
    mov     x30, xzr
    bl      secondary_main
5:  wfe
    b       5b

// Конец кода, который исполняется вторичным ядром с выключенными кэшами.
// Boot-CPU чистит этот диапазон (dc civac) перед PSCI CPU_ON.
.global secondary_code_end
secondary_code_end:

.section .boot_stack, "aw", %nobits
.balign 16
.global __boot_stack_bottom
__boot_stack_bottom:
    .skip   {BOOT_STACK_SIZE}
.global __boot_stack_top
__boot_stack_top:
