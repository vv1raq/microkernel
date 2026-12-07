// cpu_switch(prev: *mut Context, next: *const Context)
// Context: x19..x30 (12 words) + sp.
.section .text, "ax"
.global cpu_switch
cpu_switch:
    stp     x19, x20, [x0, #0]
    stp     x21, x22, [x0, #16]
    stp     x23, x24, [x0, #32]
    stp     x25, x26, [x0, #48]
    stp     x27, x28, [x0, #64]
    stp     x29, x30, [x0, #80]
    mov     x9, sp
    str     x9, [x0, #96]
    ldp     x19, x20, [x1, #0]
    ldp     x21, x22, [x1, #16]
    ldp     x23, x24, [x1, #32]
    ldp     x25, x26, [x1, #48]
    ldp     x27, x28, [x1, #64]
    ldp     x29, x30, [x1, #80]
    ldr     x9, [x1, #96]
    mov     sp, x9
    ret

// First entry of a new thread: x19 = entry, x20 = arg.
.global thread_start
thread_start:
    bl      sched_finish_switch
    msr     daifclr, #2
    mov     x0, x20
    blr     x19
    mov     x0, #0
    bl      sched_thread_exit
1:  wfe
    b       1b
