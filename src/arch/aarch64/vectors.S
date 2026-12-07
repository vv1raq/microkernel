// EL1 vector table. Entry: reserve a TrapFrame (304 bytes) on the stack,
// save x0,x1, put the vector number in x0 and jump to the common handler.
// TrapFrame: x0..x30 (0..247), sp@248, elr@256, spsr@264, esr@272, far@280,
// sp_el0@288 (288..295 — reserved up to 16-byte alignment).

.macro vector idx, handler
    .balign 0x80
    sub     sp, sp, #304
    stp     x0, x1, [sp, #0]
    mov     x0, #\idx
    b       \handler
.endm

.macro save_regs
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    str     x30, [sp, #240]
    add     x2, sp, #304
    mrs     x3, elr_el1
    mrs     x4, spsr_el1
    mrs     x5, esr_el1
    mrs     x6, far_el1
    stp     x2, x3, [sp, #248]
    stp     x4, x5, [sp, #264]
    str     x6, [sp, #280]
    mrs     x7, sp_el0
    str     x7, [sp, #288]
.endm

.macro restore_regs
    ldp     x21, x22, [sp, #256]
    msr     elr_el1, x21
    msr     spsr_el1, x22
    ldr     x23, [sp, #288]
    msr     sp_el0, x23
    ldp     x0, x1, [sp, #0]
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x19, [sp, #144]
    ldp     x20, x21, [sp, #160]
    ldp     x22, x23, [sp, #176]
    ldp     x24, x25, [sp, #192]
    ldp     x26, x27, [sp, #208]
    ldp     x28, x29, [sp, #224]
    ldr     x30, [sp, #240]
    add     sp, sp, #304
.endm

.section .text.vectors, "ax"
.balign 0x800
.global exception_vectors
exception_vectors:
    vector 0, exc_common
    vector 1, exc_common
    vector 2, exc_common
    vector 3, exc_common
    vector 4, svc_common
    vector 5, irq_common
    vector 6, exc_common
    vector 7, exc_common
    vector 8, svc_common
    vector 9, irq_common
    vector 10, exc_common
    vector 11, exc_common
    vector 12, exc_common
    vector 13, exc_common
    vector 14, exc_common
    vector 15, exc_common

.section .text, "ax"
exc_common:
    save_regs
    mov     x1, sp
    bl      exception_dispatch
1:  wfe
    b       1b

// IRQ: after returning from irq_dispatch (possibly after a thread switch)
// restore the frame of this same stack and do an eret.
irq_common:
    save_regs
    mov     x0, sp
    bl      irq_dispatch
    restore_regs
    eret

// SVC (vector 4 — Current EL/SPx, vector 8 — Lower EL/AArch64).
// svc_dispatch checks ESR.EC; non-SVC synchronous exceptions go to the
// common handler. The result of the call is already in frame.x[0].
svc_common:
    save_regs
    mov     x1, x0              // vector number (0..15)
    mov     x0, sp
    bl      svc_dispatch
    restore_regs
    eret

// First entry of a user thread: x0 = address of a prepared TrapFrame,
// SP already points to this thread's kernel stack. After restoring the frame
// SP_EL1 is raised to the top of the stack, and eret goes to EL0.
.global user_enter
user_enter:
    mov     sp, x0
    restore_regs
    eret
