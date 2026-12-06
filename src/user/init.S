// Первый EL0-образ. Позиционно-независимый: копируется загрузчиком по
// фиксированному VA, поэтому внутри только PC-relative адреса.
//
// Вход: x0 = mode (0 — обычный прогон, 1 — тест page fault).
// syscalls: x8 = номер, x0..x3 = аргументы, результат в x0.

.section .rodata.user, "a"
.balign 16
.global __user_init_start
__user_init_start:

    mov     x19, x0                 // mode

    // ---- stack demand paging ----
    mov     x9, sp
    sub     x9, x9, #16
    mov     x10, #0x5a5a
    str     x10, [x9]
    ldr     x11, [x9]
    cmp     x10, x11
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_stack
    add     x1, x1, :lo12:msg_stack
    mov     x2, #(msg_stack_end - msg_stack)
    mov     x8, #70                 // SYS_WRITE
    svc     #0

    // ---- mmap / munmap ----
    mov     x0, #4096               // len
    mov     x1, #3                  // PROT_READ | PROT_WRITE
    mov     x2, #0                  // hint
    mov     x8, #68                 // SYS_MMAP
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x20, x0

    mov     w10, #0x1234
    str     w10, [x20]
    ldr     w11, [x20]
    mov     w12, #0x1234
    cmp     w11, w12
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_mmap
    add     x1, x1, :lo12:msg_mmap
    mov     x2, #(msg_mmap_end - msg_mmap)
    mov     x8, #70
    svc     #0

    mov     x0, x20
    mov     x1, #4096
    mov     x8, #69                 // SYS_MUNMAP
    svc     #0

    // ---- shm + futex ----
    mov     x0, #1
    mov     x8, #64                 // SYS_SHM_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x21, x0                 // handle

    mov     x0, x21
    mov     x1, #0
    mov     x2, #3
    mov     x8, #65                 // SYS_SHM_MAP
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x22, x0                 // va

    mov     w10, #0x1234
    str     w10, [x22]

    mov     x0, x22
    mov     x1, #1                  // FUTEX_WAKE
    mov     x2, #1
    mov     x3, #0
    mov     x8, #98
    svc     #0
    cmp     x0, #0
    b.ne    fail

    mov     x0, x22
    mov     x1, #0                  // FUTEX_WAIT
    mov     x2, #0xdead             // заведомо не совпадает со словом
    mov     x3, #0
    mov     x8, #98
    svc     #0
    cmn     x0, #11                 // ожидаем -EAGAIN
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_shm
    add     x1, x1, :lo12:msg_shm
    mov     x2, #(msg_shm_end - msg_shm)
    mov     x8, #70
    svc     #0

    mov     x0, x22
    mov     x8, #66                 // SYS_SHM_UNMAP
    svc     #0
    mov     x0, x21
    mov     x8, #67                 // SYS_SHM_CLOSE
    svc     #0

    // ---- capability / IPC (этап 7) ----
    mov     x0, #0x3ff              // Rights::ALL
    mov     x8, #72                 // SYS_ENDPOINT_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x23, x0                 // endpoint

    mov     x0, x23
    mov     x1, #0x3ff
    mov     x8, #78                 // SYS_CAP_DUP
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x24, x0                 // dup

    mov     x0, x23
    mov     x1, #0x3ff
    mov     x2, #0x42                // badge
    mov     x8, #79                 // SYS_CAP_MINT
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x25, x0                 // minted

    mov     x0, x24
    mov     x1, #0                  // wait = Poll
    mov     x2, #0
    mov     x3, #0
    mov     x8, #75                 // SYS_RECV: отправителя нет → -EAGAIN
    svc     #0
    cmn     x0, #11
    b.ne    fail

    mov     x0, x25
    mov     x8, #81                 // SYS_CAP_REVOKE
    svc     #0
    cmp     x0, #0
    b.ne    fail

    mov     x0, x24                 // отозванный handle → -EACCES
    mov     x1, #0
    mov     x2, #0
    mov     x3, #0
    mov     x8, #75
    svc     #0
    cmn     x0, #13
    b.ne    fail

    mov     x0, x25
    mov     x8, #73                 // SYS_ENDPOINT_CLOSE
    svc     #0
    cmp     x0, #0
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_cap
    add     x1, x1, :lo12:msg_cap
    mov     x2, #(msg_cap_end - msg_cap)
    mov     x8, #70
    svc     #0

    cbnz    x19, fault_test

    mov     x0, #0
    mov     x8, #93                 // SYS_EXIT(0)
    svc     #0
    b       fail

fault_test:
    // USER_STACK_TOP = USER_VA_BASE (64 GiB) + 4 GiB, VMA нет:
    // ядро должно убить процесс.
    mov     x9, #0x11
    lsl     x9, x9, #32
    ldr     x10, [x9]
    b       fail

fail:
    mov     x0, #1
    adrp    x1, msg_fail
    add     x1, x1, :lo12:msg_fail
    mov     x2, #(msg_fail_end - msg_fail)
    mov     x8, #70
    svc     #0

    mov     x0, #1
    mov     x8, #93                 // SYS_EXIT(1)
    svc     #0
1:  b       1b

msg_stack:
    .ascii "user: EL0 up, stack demand-paged\n"
msg_stack_end:
msg_mmap:
    .ascii "user: mmap + write ok\n"
msg_mmap_end:
msg_shm:
    .ascii "user: shm + futex ok\n"
msg_shm_end:
msg_cap:
    .ascii "user: endpoint + dup/mint/revoke ok\n"
msg_cap_end:
msg_fail:
    .ascii "user: FAILED\n"
msg_fail_end:

.balign 16
.global __user_init_end
__user_init_end:
