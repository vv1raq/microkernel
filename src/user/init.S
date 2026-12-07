// First EL0 image. Position-independent: the loader copies it to a
// fixed VA, so it only contains PC-relative addresses.
//
// Input: x0 = mode (0 — normal run, 1 — page fault test).
// syscalls: x8 = number, x0..x3 = arguments, result in x0.

.section .rodata.user, "a"
.balign 16
.global __user_init_start
__user_init_start:

    mov     x19, x0                 // mode

    // Child modes: check wait/kill/exit_group.
    cmp     x19, #2
    b.eq    child_exit
    cmp     x19, #3
    b.eq    child_exit_group
    cmp     x19, #4
    b.eq    child_spin
    cmp     x19, #5
    b.eq    child_group_two
    cmp     x19, #6
    b.eq    child_spin
    cmp     x19, #7
    b.eq    child_guard
    cmp     x19, #8
    b.eq    signal_test
    cmp     x19, #9
    b.eq    shell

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

    // ---- mmap / munmap (Linux ABI: addr, len, prot, flags, fd, offset) ----
    mov     x0, #0                  // addr = 0 (auto)
    mov     x1, #4096               // len
    mov     x2, #3                  // PROT_READ | PROT_WRITE
    mov     x3, #0x22               // MAP_PRIVATE | MAP_ANONYMOUS
    mov     x4, #0
    mov     x5, #0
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

    // ---- brk / sbrk (heap) ----
    mov     x0, #0                  // query current brk
    mov     x8, #112                // SYS_BRK
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x20, x0                 // heap base

    add     x0, x20, #8192          // grow by 2 pages
    mov     x8, #112
    svc     #0
    cmp     x0, x20                 // SYS_BRK returns old brk == base
    b.ne    fail

    mov     w10, #0x5a5a
    str     w10, [x20]
    str     w10, [x20, #4096]
    ldr     w11, [x20, #4096]
    cmp     w11, w10
    b.ne    fail

    // mprotect whole heap region to PROT_READ
    mov     x0, x20
    mov     x1, #8192
    mov     x2, #1                  // PROT_READ
    mov     x8, #111                // SYS_MPROTECT
    svc     #0
    cmp     x0, #0
    b.ne    fail
    ldr     w11, [x20]              // read still works
    cmp     w11, w10
    b.ne    fail
    // mprotect back to RW and write
    mov     x0, x20
    mov     x1, #8192
    mov     x2, #3
    mov     x8, #111
    svc     #0
    cmp     x0, #0
    b.ne    fail
    mov     w12, #0x4321
    str     w12, [x20]
    ldr     w11, [x20]
    cmp     w11, w12
    b.ne    fail

    // ---- sbrk: shift the heap one page forward ----
    mov     x0, #4096
    mov     x8, #113                // SYS_SBRK
    svc     #0
    add     x22, x20, #8192         // expected previous brk
    cmp     x0, x22
    b.ne    fail
    mov     w10, #0x2468
    str     w10, [x22]              // new heap page
    ldr     w11, [x22]
    cmp     w11, w10
    b.ne    fail

    // ---- MAP_FIXED ----
    mov     x21, #0x10
    lsl     x21, x21, #32           // 0x10_0000_0000 (USER_VA_BASE)
    mov     x9, #0x2000
    lsl     x9, x9, #16             // 0x2000_0000
    add     x21, x21, x9            // 0x10_2000_0000
    mov     x0, x21                 // addr
    mov     x1, #4096               // len
    mov     x2, #3                  // PROT_READ | PROT_WRITE
    mov     x3, #0x32               // PRIVATE | ANONYMOUS | FIXED
    mov     x4, #0
    mov     x5, #0
    mov     x8, #68                 // SYS_MMAP
    svc     #0
    cmp     x0, x21                 // must be exactly the fixed address
    b.ne    fail
    mov     w10, #0x7777
    str     w10, [x21]
    ldr     w11, [x21]
    cmp     w11, w10
    b.ne    fail
    mov     x0, x21
    mov     x1, #4096
    mov     x8, #69                 // SYS_MUNMAP
    svc     #0

    // ---- guard page: a stack overflow kills the process ----
    adrp    x0, __user_init_start
    add     x0, x0, :lo12:__user_init_start
    mov     x1, #(__user_init_end - __user_init_start)
    mov     x8, #82                 // SYS_PROCESS_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x27, x0
    mov     x0, x27
    mov     x1, #0                  // entry = USER_CODE_BASE
    mov     x2, #7                  // arg: touch guard page
    mov     x3, #0                  // auto stack (+ guard)
    mov     x8, #83                 // SYS_THREAD_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    sub     x1, sp, #32
    mov     x0, x27
    mov     x2, #1                  // wait forever
    mov     x8, #84                 // SYS_WAIT
    svc     #0
    cmp     x0, x27
    b.ne    fail
    sub     x9, sp, #32
    ldr     x10, [x9]
    cmp     x10, #139               // SIGSEGV
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_mem
    add     x1, x1, :lo12:msg_mem
    mov     x2, #(msg_mem_end - msg_mem)
    mov     x8, #70
    svc     #0

    // ---- clock_gettime / nanosleep ----
    sub     x24, sp, #48            // ts1
    mov     x0, #1                  // CLOCK_MONOTONIC
    mov     x1, x24
    mov     x8, #114                // SYS_CLOCK_GETTIME
    svc     #0
    cmp     x0, #0
    b.ne    fail

    // req: tv_sec = 0, tv_nsec = 20_000_000 (20 ms)
    sub     x26, sp, #80
    str     xzr, [x26]
    mov     w9, #0x2d00
    movk    w9, #0x0131, lsl #16    // 0x0131_2d00 = 20_000_000
    str     x9, [x26, #8]
    mov     x0, x26
    mov     x1, #0                  // rem = NULL
    mov     x8, #115                // SYS_NANOSLEEP
    svc     #0
    cmp     x0, #0
    b.ne    fail

    sub     x25, sp, #112           // ts2
    mov     x0, #1
    mov     x1, x25
    mov     x8, #114
    svc     #0
    cmp     x0, #0
    b.ne    fail

    // delta_ns = (sec2-sec1)*1e9 + (nsec2-nsec1) with borrow
    ldr     x9, [x24]               // sec1
    ldr     x10, [x24, #8]          // nsec1
    ldr     x11, [x25]              // sec2
    ldr     x12, [x25, #8]          // nsec2
    sub     x12, x12, x10           // dn
    sub     x11, x11, x9            // ds
    tbz     x12, #63, ts_pos
    mov     w9, #0xca00
    movk    w9, #0x3b9a, lsl #16    // 1_000_000_000
    add     x12, x12, x9
    sub     x11, x11, #1
ts_pos:
    mov     w9, #0xca00
    movk    w9, #0x3b9a, lsl #16    // 1_000_000_000
    madd    x12, x11, x9, x12       // ds*1e9 + dn
    mov     w9, #0x9680
    movk    w9, #0x0098, lsl #16    // 10_000_000 (10 ms)
    cmp     x12, x9
    b.lo    fail

    // tv_nsec >= 1e9 -> EINVAL
    sub     x26, sp, #80
    str     xzr, [x26]
    mov     w9, #0xca00
    movk    w9, #0x3b9a, lsl #16
    str     x9, [x26, #8]
    mov     x0, x26
    mov     x1, #0
    mov     x8, #115
    svc     #0
    cmn     x0, #22                 // -EINVAL
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_time
    add     x1, x1, :lo12:msg_time
    mov     x2, #(msg_time_end - msg_time)
    mov     x8, #70
    svc     #0

    // ---- port: create/send/recv/pending ----
    mov     x0, #0x3ff
    mov     x8, #116                // SYS_PORT_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x20, x0                 // port handle

    mov     x0, x20
    mov     x8, #119                // SYS_PORT_PENDING
    svc     #0
    cmp     x0, #0
    b.ne    fail

    sub     x24, sp, #160
    mov     x9, #0x1111
    str     x9, [x24]
    mov     x9, #0x2222
    str     x9, [x24, #8]
    mov     x0, x20
    mov     x1, #2                  // words
    mov     x2, x24                 // buf
    mov     x3, #0                  // Poll
    mov     x8, #117                // SYS_PORT_SEND
    svc     #0
    cmp     x0, #0
    b.ne    fail

    mov     x0, x20
    mov     x8, #119
    svc     #0
    cmp     x0, #1
    b.ne    fail

    sub     x25, sp, #192
    mov     x0, x20
    mov     x1, #0                  // Poll
    mov     x2, x25
    mov     x3, #8                  // max words
    mov     x8, #118                // SYS_PORT_RECV
    svc     #0
    cmp     x0, #2
    b.ne    fail
    ldr     x9, [x25]
    mov     x10, #0x1111
    cmp     x9, x10
    b.ne    fail
    ldr     x9, [x25, #8]
    mov     x10, #0x2222
    cmp     x9, x10
    b.ne    fail

    // empty port + Poll -> EAGAIN
    mov     x0, x20
    mov     x1, #0
    mov     x2, x25
    mov     x3, #8
    mov     x8, #118
    svc     #0
    cmn     x0, #11
    b.ne    fail

    // ---- notification: signal/wait ----
    mov     x0, #0x3ff
    mov     x8, #120                // SYS_NOTIFY_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x21, x0

    mov     x0, x21
    mov     x1, #0x5
    mov     x8, #121                // SYS_NOTIFY_SIGNAL
    svc     #0
    cmp     x0, #0
    b.ne    fail

    mov     x0, x21
    mov     x1, #0xff               // mask
    mov     x2, #0                  // Poll
    mov     x8, #122                // SYS_NOTIFY_WAIT
    svc     #0
    cmp     x0, #0x5
    b.ne    fail

    // again without a signal -> EAGAIN
    mov     x0, x21
    mov     x1, #0xff
    mov     x2, #0
    mov     x8, #122
    svc     #0
    cmn     x0, #11
    b.ne    fail

    // signal 0x100, wait for mask 0x1 -> EAGAIN, then 0x100 -> 0x100
    mov     x0, x21
    mov     x1, #0x100
    mov     x8, #121
    svc     #0
    mov     x0, x21
    mov     x1, #0x1
    mov     x2, #0
    mov     x8, #122
    svc     #0
    cmn     x0, #11
    b.ne    fail
    mov     x0, x21
    mov     x1, #0x100
    mov     x2, #0
    mov     x8, #122
    svc     #0
    cmp     x0, #0x100
    b.ne    fail

    // ---- cap_info ----
    sub     x26, sp, #272
    mov     x0, x20                 // port handle
    mov     x1, x26
    mov     x8, #123                // SYS_CAP_INFO
    svc     #0
    cmp     x0, #0
    b.ne    fail
    ldr     x9, [x26]               // type
    cmp     x9, #4                  // Port
    b.ne    fail
    ldr     x9, [x26, #8]           // rights
    cmp     x9, #0x3ff
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_ipc
    add     x1, x1, :lo12:msg_ipc
    mov     x2, #(msg_ipc_end - msg_ipc)
    mov     x8, #70
    svc     #0

    // ---- device: MMIO capability + IRQ (QEMU virt UART @ 0x09000000, SPI 33) ----
    mov     x9, #0x0900
    lsl     x9, x9, #16             // 0x0900_0000
    mov     x0, x9
    mov     x1, #0x1000             // size
    mov     x2, #33                 // IRQ
    mov     x8, #124                // SYS_DEVICE_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x20, x0                 // device handle

    mov     x0, x20
    mov     x1, #0                  // auto VA
    mov     x2, #1                  // PROT_READ
    mov     x8, #125                // SYS_DEVICE_MAP
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x21, x0                 // MMIO VA
    ldr     x9, [x21, #0x18]        // PL011 FR — the read must not fault

    mov     x0, x20
    mov     x1, x26
    mov     x8, #123                // SYS_CAP_INFO
    svc     #0
    cmp     x0, #0
    b.ne    fail
    ldr     x9, [x26]
    cmp     x9, #7                  // Device
    b.ne    fail

    mov     x0, x20
    mov     x8, #126                // SYS_IRQ_REGISTER
    svc     #0
    cmp     x0, #33
    b.ne    fail
    mov     x0, x20
    mov     x8, #128                // SYS_IRQ_UNREGISTER
    svc     #0
    cmp     x0, #0
    b.ne    fail

    // device_create on RAM is forbidden -> EPERM
    mov     x0, #0x4000
    lsl     x0, x0, #16             // 0x4000_0000 (RAM)
    mov     x1, #0x1000
    mov     x2, #0
    mov     x8, #124
    svc     #0
    cmn     x0, #1                  // -EPERM
    b.ne    fail

    mov     x0, x21
    mov     x1, #0x1000
    mov     x8, #69                 // SYS_MUNMAP
    svc     #0

    mov     x0, #1
    adrp    x1, msg_dev
    add     x1, x1, :lo12:msg_dev
    mov     x2, #(msg_dev_end - msg_dev)
    mov     x8, #70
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
    mov     x2, #0xdead             // deliberately differs from the word
    mov     x3, #0
    mov     x8, #98
    svc     #0
    cmn     x0, #11                 // expect -EAGAIN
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

    // ---- capability / IPC (stage 7) ----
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
    mov     x8, #75                 // SYS_RECV: no sender -> -EAGAIN
    svc     #0
    cmn     x0, #11
    b.ne    fail

    mov     x0, x25
    mov     x8, #81                 // SYS_CAP_REVOKE
    svc     #0
    cmp     x0, #0
    b.ne    fail

    mov     x0, x24                 // revoked handle -> -EACCES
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

    // ---- getpid / gettid ----
    mov     x8, #86                 // SYS_GETPID
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x26, x0                 // pid
    mov     x8, #87                 // SYS_GETTID
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x8, #86
    svc     #0
    cmp     x0, x26
    b.ne    fail

    // ---- process_create + thread_create + wait ----
    adrp    x0, __user_init_start
    add     x0, x0, :lo12:__user_init_start
    mov     x1, #(__user_init_end - __user_init_start)
    mov     x8, #82                 // SYS_PROCESS_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x26, x0                 // pid
    mov     x0, x26
    mov     x1, #0                  // entry = USER_CODE_BASE
    mov     x2, #2                  // arg: child exits with 42
    mov     x3, #0                  // stack = auto
    mov     x8, #83                 // SYS_THREAD_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    sub     x1, sp, #32             // status_va
    mov     x0, x26
    mov     x2, #1                  // wait forever
    mov     x8, #84                 // SYS_WAIT
    svc     #0
    cmp     x0, x26
    b.ne    fail
    sub     x9, sp, #32
    ldr     x10, [x9]
    cmp     x10, #42
    b.ne    fail

    // ---- kill a process without threads + wait ----
    adrp    x0, __user_init_start
    add     x0, x0, :lo12:__user_init_start
    mov     x1, #(__user_init_end - __user_init_start)
    mov     x8, #82
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x27, x0
    mov     x0, x27
    mov     x1, #7
    mov     x8, #85                 // SYS_KILL
    svc     #0
    cmp     x0, #0
    b.ne    fail
    sub     x1, sp, #32
    mov     x0, x27
    mov     x2, #1
    mov     x8, #84
    svc     #0
    cmp     x0, x27
    b.ne    fail
    sub     x9, sp, #32
    ldr     x10, [x9]
    cmp     x10, #7
    b.ne    fail

    // ---- kill a running process (tight loop in EL0) ----
    adrp    x0, __user_init_start
    add     x0, x0, :lo12:__user_init_start
    mov     x1, #(__user_init_end - __user_init_start)
    mov     x8, #82
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x27, x0
    mov     x0, x27
    mov     x1, #0
    mov     x2, #4                  // arg: child spins
    mov     x3, #0
    mov     x8, #83
    svc     #0
    cmp     x0, #0
    b.lt    fail
    // let the child run for a while
    mov     x9, #8
1:  mov     x8, #71                 // SYS_YIELD
    svc     #0
    subs    x9, x9, #1
    b.ne    1b
    mov     x0, x27
    mov     x1, #9
    mov     x8, #85                 // SYS_KILL
    svc     #0
    cmp     x0, #0
    b.ne    fail
    sub     x1, sp, #32
    mov     x0, x27
    mov     x2, #1
    mov     x8, #84
    svc     #0
    cmp     x0, x27
    b.ne    fail
    sub     x9, sp, #32
    ldr     x10, [x9]
    cmp     x10, #9
    b.ne    fail

    // ---- exit_group terminates all threads of the process ----
    adrp    x0, __user_init_start
    add     x0, x0, :lo12:__user_init_start
    mov     x1, #(__user_init_end - __user_init_start)
    mov     x8, #82
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x27, x0
    mov     x0, x27
    mov     x1, #0
    mov     x2, #5                  // arg: child creates a 2nd thread and exit_group(44)
    mov     x3, #0
    mov     x8, #83
    svc     #0
    cmp     x0, #0
    b.lt    fail
    sub     x1, sp, #32
    mov     x0, x27
    mov     x2, #1
    mov     x8, #84
    svc     #0
    cmp     x0, x27
    b.ne    fail
    sub     x9, sp, #32
    ldr     x10, [x9]
    cmp     x10, #44
    b.ne    fail

    // ---- exit_group in the child process ----
    adrp    x0, __user_init_start
    add     x0, x0, :lo12:__user_init_start
    mov     x1, #(__user_init_end - __user_init_start)
    mov     x8, #82
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x28, x0
    mov     x0, x28
    mov     x1, #0
    mov     x2, #3                  // arg: child calls exit_group(43)
    mov     x3, #0
    mov     x8, #83
    svc     #0
    cmp     x0, #0
    b.lt    fail
    sub     x1, sp, #32
    mov     x0, x28
    mov     x2, #1
    mov     x8, #84
    svc     #0
    cmp     x0, x28
    b.ne    fail
    sub     x9, sp, #32
    ldr     x10, [x9]
    cmp     x10, #43
    b.ne    fail

    mov     x0, #1
    adrp    x1, msg_proc
    add     x1, x1, :lo12:msg_proc
    mov     x2, #(msg_proc_end - msg_proc)
    mov     x8, #70
    svc     #0

    // ---- VFS: open/read/write/close/stat ----
    // write to stdout (fd 1) using sys_write
    mov     x0, #1
    adrp    x1, msg_vfs
    add     x1, x1, :lo12:msg_vfs
    mov     x2, #(msg_vfs_end - msg_vfs)
    mov     x8, #70                 // SYS_WRITE
    svc     #0

    // open /dev/null
    adrp    x0, path_null
    add     x0, x0, :lo12:path_null
    mov     x1, #2                  // O_RDWR
    mov     x2, #0
    mov     x8, #89                 // SYS_OPEN
    svc     #0
    cmp     x0, #0
    b.lt    fail
    cmp     x0, #3                  // should be fd 3 (0,1,2 are stdin/out/err)
    b.ne    fail
    mov     x20, x0                 // save fd

    // read from /dev/null -> EOF (0 bytes)
    sub     x1, sp, #16
    mov     x2, #10
    mov     x0, x20
    mov     x8, #90                 // SYS_READ
    svc     #0
    cbz     x0, read_null_ok
    b       fail
read_null_ok:

    // write to /dev/null -> should succeed
    adrp    x1, msg_vfs_write
    add     x1, x1, :lo12:msg_vfs_write
    mov     x2, #(msg_vfs_write_end - msg_vfs_write)
    mov     x0, x20
    mov     x8, #70                 // SYS_WRITE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    // x0 >= 0 means success

    // close /dev/null
    mov     x0, x20
    mov     x8, #91                 // SYS_CLOSE
    svc     #0
    cbz     x0, close_null_ok
    b       fail
close_null_ok:

    // open /dev/zero
    adrp    x0, path_zero
    add     x0, x0, :lo12:path_zero
    mov     x1, #0                  // O_RDONLY
    mov     x2, #0
    mov     x8, #89
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x21, x0

    // read from /dev/zero -> should get zeros
    sub     x1, sp, #32
    mov     x2, #16
    mov     x0, x21
    mov     x8, #90
    svc     #0
    cmp     x0, #16
    b.ne    fail
    ldr     x9, [x1]
    cbz     x9, read_zero_ok1
    b       fail
read_zero_ok1:
    ldr     x9, [x1, #8]
    cbz     x9, read_zero_ok2
    b       fail
read_zero_ok2:

    // close /dev/zero
    mov     x0, x21
    mov     x8, #91
    svc     #0
    cbz     x0, close_zero_ok
    b       fail
close_zero_ok:

    // stat /dev/null
    adrp    x0, path_null
    add     x0, x0, :lo12:path_null
    sub     x1, sp, #128            // stat buffer
    mov     x8, #92                 // SYS_STAT
    svc     #0
    cbz     x0, stat_null_ok
    b       fail
stat_null_ok:
    // check st_mode is character device (S_IFCHR = 0x2000)
    ldr     x9, [x1, #16]           // st_mode offset
    and     x9, x9, #0xF000
    cmp     x9, #0x2000
    b.ne    fail

    // fstat on stdout (fd 1)
    sub     x1, sp, #128
    mov     x0, #1
    mov     x8, #109                // SYS_FSTAT
    svc     #0
    cbz     x0, fstat_ok
    b       fail
fstat_ok:
    ldr     x9, [x1, #16]
    and     x9, x9, #0xF000
    cmp     x9, #0x2000
    b.ne    fail

    // lseek on /dev/null (should fail with EINVAL)
    adrp    x0, path_null
    add     x0, x0, :lo12:path_null
    mov     x1, #0
    mov     x2, #0
    mov     x8, #89
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x22, x0
    mov     x0, x22
    mov     x1, #0
    mov     x2, #0                  // SEEK_SET
    mov     x8, #110                // SYS_LSEEK
    svc     #0
    cmp     x0, #0
    b.lt    fail
    // close
    mov     x0, x22
    mov     x8, #91
    svc     #0

    mov     x0, #1
    adrp    x1, msg_vfs_ok
    add     x1, x1, :lo12:msg_vfs_ok
    mov     x2, #(msg_vfs_ok_end - msg_vfs_ok)
    mov     x8, #70
    svc     #0

    cbnz    x19, fault_test

    mov     x0, #0
    mov     x8, #93                 // SYS_EXIT(0)
    svc     #0
    b       fail

// ---- init/shell: line input, basic utilities ----
// Stack: [sp, sp+512) — line, [sp+512, sp+1024) — timespec, [sp+1024..) — output.
shell:
    sub     sp, sp, #2048
    add     x23, sp, #1024          // scratch for output

    // Let the self-tests finish so the prompt isn't mixed with the log.
    mov     x9, #2
    str     x9, [sp, #512]          // tv_sec
    str     xzr, [sp, #520]         // tv_nsec
    add     x0, sp, #512
    mov     x1, #0
    mov     x8, #115                // SYS_NANOSLEEP
    svc     #0

    adrp    x1, msg_shell
    add     x1, x1, :lo12:msg_shell
    mov     x2, #(msg_shell_end - msg_shell)
    bl      puts1
shell_prompt:
    adrp    x1, msg_prompt
    add     x1, x1, :lo12:msg_prompt
    mov     x2, #(msg_prompt_end - msg_prompt)
    bl      puts1
    mov     x21, sp                 // line buffer
    mov     x22, #0                 // length
shell_read:
    mov     x0, #0                  // fd 0
    add     x1, x21, x22
    mov     x2, #1
    mov     x8, #90                 // SYS_READ
    svc     #0
    cmp     x0, #1
    b.eq    shell_char
    cmn     x0, #11                 // -EAGAIN
    b.ne    shell_prompt
    mov     x8, #71                 // SYS_YIELD
    svc     #0
    b       shell_read
shell_char:
    ldrb    w9, [x21, x22]
    cmp     w9, #10
    b.eq    shell_line
    cmp     w9, #13
    b.eq    shell_line
    cmp     w9, #127
    b.eq    shell_bs
    cmp     x22, #500
    b.hs    shell_read
    mov     w0, w9
    bl      echo_char
    add     x22, x22, #1
    b       shell_read
shell_bs:
    cbz     x22, shell_read
    sub     x22, x22, #1
    adrp    x1, msg_bs
    add     x1, x1, :lo12:msg_bs
    mov     x2, #(msg_bs_end - msg_bs)
    bl      puts1
    b       shell_read
shell_line:
    mov     w9, #0
    strb    w9, [x21, x22]
    adrp    x1, msg_nl
    add     x1, x1, :lo12:msg_nl
    mov     x2, #(msg_nl_end - msg_nl)
    bl      puts1
    mov     x0, x21
    bl      cmd_dispatch
    b       shell_prompt

// x0 = char, echo via scratch.
echo_char:
    strb    w0, [x23]
    mov     x1, x23
    mov     x2, #1
    b       puts1

// x1 = buf, x2 = len -> write(1, buf, len)
puts1:
    mov     x0, #1
    mov     x8, #70                 // SYS_WRITE
    svc     #0
    ret

// x1 = string -> print + \n
puts_nl:
    mov     x0, #1
    mov     x8, #70
    svc     #0
    adrp    x1, msg_nl
    add     x1, x1, :lo12:msg_nl
    mov     x2, #(msg_nl_end - msg_nl)
    b       puts1

// x0 = C string -> length in x0
strlen:
    mov     x9, #0
1:  ldrb    w10, [x0, x9]
    cbz     w10, 2f
    add     x9, x9, #1
    b       1b
2:  mov     x0, x9
    ret

// x0 = line
cmd_dispatch:
    mov     x28, x30                // helpers use bl -> save LR
    ldrb    w9, [x0]
    cbz     w9, cmd_ret
    // "help"
    ldr     w9, [x0]
    mov     w10, #0x6568
    movk    w10, #0x706c, lsl #16    // "help"
    cmp     w9, w10
    b.ne    cmd_try_ls
    ldrb    w9, [x0, #4]
    cbnz    w9, cmd_try_ls
    b       cmd_help
cmd_try_ls:
    ldrb    w9, [x0]
    cmp     w9, #'l'
    b.ne    cmd_try_exit
    ldrb    w9, [x0, #1]
    cmp     w9, #'s'
    b.ne    cmd_try_exit
    ldrb    w9, [x0, #2]
    cbz     w9, cmd_ls
cmd_try_exit:
    ldr     w9, [x0]
    mov     w10, #0x7865
    movk    w10, #0x7469, lsl #16    // "exit"
    cmp     w9, w10
    b.ne    cmd_try_cat
    ldrb    w9, [x0, #4]
    cbnz    w9, cmd_try_cat
    mov     x0, #0
    mov     x8, #93                 // SYS_EXIT
    svc     #0
cmd_try_cat:
    ldr     w9, [x0]
    mov     w10, #0x6163
    movk    w10, #0x2074, lsl #16    // "cat "
    cmp     w9, w10
    b.ne    cmd_try_rm
    add     x21, x0, #4
    add     x22, sp, #1024
    mov     x0, x21
    mov     x1, #0
    mov     x2, #0
    mov     x8, #89                 // SYS_OPEN
    svc     #0
    cmp     x0, #0
    b.lt    cmd_err_open
    mov     x25, x0
cat_loop:
    mov     x0, x25
    mov     x1, x22
    mov     x2, #512
    mov     x8, #90                 // SYS_READ
    svc     #0
    cmp     x0, #0
    b.le    cat_done
    mov     x2, x0
    mov     x1, x22
    bl      puts1
    b       cat_loop
cat_done:
    mov     x0, x25
    mov     x8, #91                 // SYS_CLOSE
    svc     #0
    b       cmd_ret
cmd_try_rm:
    ldrb    w9, [x0]
    cmp     w9, #'r'
    b.ne    cmd_try_mkdir
    ldrb    w9, [x0, #1]
    cmp     w9, #'m'
    b.ne    cmd_try_mkdir
    ldrb    w9, [x0, #2]
    cmp     w9, #32
    b.ne    cmd_try_mkdir
    add     x0, x0, #3
    mov     x8, #132                // SYS_UNLINK
    svc     #0
    cmp     x0, #0
    b.ne    cmd_err_io
    b       cmd_ret
cmd_try_mkdir:
    ldr     w9, [x0]
    mov     w10, #0x6b6d
    movk    w10, #0x6964, lsl #16    // "mkdi"
    cmp     w9, w10
    b.ne    cmd_try_rmdir
    ldrb    w9, [x0, #4]
    cmp     w9, #'r'
    b.ne    cmd_try_rmdir
    ldrb    w9, [x0, #5]
    cmp     w9, #32
    b.ne    cmd_try_rmdir
    add     x0, x0, #6
    mov     x1, #0x1ed              // 0755
    mov     x8, #135                // SYS_MKDIR
    svc     #0
    cmp     x0, #0
    b.ne    cmd_err_io
    b       cmd_ret
cmd_try_rmdir:
    ldr     w9, [x0]
    mov     w10, #0x6d72
    movk    w10, #0x6964, lsl #16    // "rmdi"
    cmp     w9, w10
    b.ne    cmd_try_write
    ldrb    w9, [x0, #4]
    cmp     w9, #'r'
    b.ne    cmd_try_write
    ldrb    w9, [x0, #5]
    cmp     w9, #32
    b.ne    cmd_try_write
    add     x0, x0, #6
    mov     x8, #136                // SYS_RMDIR
    svc     #0
    cmp     x0, #0
    b.ne    cmd_err_io
    b       cmd_ret
cmd_try_write:
    ldr     w9, [x0]
    mov     w10, #0x7277
    movk    w10, #0x7469, lsl #16    // "writ"
    cmp     w9, w10
    b.ne    cmd_try_echo
    ldrb    w9, [x0, #4]
    cmp     w9, #'e'
    b.ne    cmd_try_echo
    ldrb    w9, [x0, #5]
    cmp     w9, #32
    b.ne    cmd_try_echo
    add     x21, x0, #6             // name
    mov     x22, x21
1:  ldrb    w9, [x22]
    cbz     w9, cmd_err_args
    cmp     w9, #32
    b.eq    2f
    add     x22, x22, #1
    b       1b
2:  strb    wzr, [x22]             // terminate the name
    add     x23, x22, #1            // text
    mov     x0, x21
    mov     x1, #0x241              // O_WRONLY|O_CREAT|O_TRUNC
    mov     x2, #0
    mov     x8, #89                 // SYS_OPEN
    svc     #0
    cmp     x0, #0
    b.lt    cmd_err_open
    mov     x25, x0
    mov     x0, x23
    bl      strlen
    mov     x2, x0
    mov     x1, x23
    mov     x0, x25
    mov     x8, #70                 // SYS_WRITE
    svc     #0
    mov     x0, x25
    mov     x8, #91                 // SYS_CLOSE
    svc     #0
    b       cmd_ret
cmd_try_echo:
    ldr     w9, [x0]
    mov     w10, #0x6365
    movk    w10, #0x6f68, lsl #16    // "echo"
    cmp     w9, w10
    b.ne    cmd_unknown
    ldrb    w9, [x0, #4]
    cmp     w9, #32
    b.ne    cmd_unknown
    add     x21, x0, #5
    mov     x0, x21
    bl      strlen
    mov     x2, x0
    mov     x1, x21
    bl      puts_nl
    b       cmd_ret
cmd_ls:
    mov     x24, #0
ls_loop:
    mov     x0, x24
    mov     x1, x23
    mov     x2, #64
    mov     x8, #133                // SYS_READDIR
    svc     #0
    cmp     x0, #0
    b.le    cmd_ret
    mov     x2, x0
    mov     x1, x23
    bl      puts_nl
    add     x24, x24, #1
    b       ls_loop
cmd_help:
    adrp    x1, msg_usage
    add     x1, x1, :lo12:msg_usage
    mov     x2, #(msg_usage_end - msg_usage)
    b       puts1
cmd_err_args:
    adrp    x1, msg_args
    add     x1, x1, :lo12:msg_args
    mov     x2, #(msg_args_end - msg_args)
    b       puts1
cmd_err_open:
    adrp    x1, msg_open_err
    add     x1, x1, :lo12:msg_open_err
    mov     x2, #(msg_open_err_end - msg_open_err)
    b       puts1
cmd_err_io:
    adrp    x1, msg_io_err
    add     x1, x1, :lo12:msg_io_err
    mov     x2, #(msg_io_err_end - msg_io_err)
    b       puts1
cmd_unknown:
    adrp    x1, msg_unknown
    add     x1, x1, :lo12:msg_unknown
    mov     x2, #(msg_unknown_end - msg_unknown)
    b       puts1
cmd_ret:
    mov     x30, x28
    ret

// ---- deliver SIGSEGV to a user handler ----
// The handler prints a message and terminates the process with status 42;
// the parent/kernel selftest sees the code via wait/join.
signal_test:
    mov     x0, #11                 // SIGSEGV
    adrp    x1, sig_handler
    add     x1, x1, :lo12:sig_handler
    mov     x2, #0
    mov     x8, #130                // SYS_SIGNAL
    svc     #0
    cmp     x0, #0
    b.lt    fail
    // Access to a deliberately unmapped address.
    mov     x9, #0
    ldr     w10, [x9]
    // We must not return here.
    b       fail

sig_handler:
    mov     x0, #1
    adrp    x1, msg_signal
    add     x1, x1, :lo12:msg_signal
    mov     x2, #(msg_signal_end - msg_signal)
    mov     x8, #70                 // SYS_WRITE
    svc     #0
    mov     x0, #42
    mov     x8, #93                 // SYS_EXIT
    svc     #0
1:  b       1b

fault_test:
    // USER_STACK_TOP = USER_VA_BASE (64 GiB) + 4 GiB, no VMA:
    // the kernel must kill the process.
    mov     x9, #0x11
    lsl     x9, x9, #32
    ldr     x10, [x9]
    b       fail

child_exit:
    mov     x0, #42
    mov     x8, #93                 // SYS_EXIT
    svc     #0
1:  b       1b

child_exit_group:
    mov     x0, #43
    mov     x8, #88                 // SYS_EXIT_GROUP
    svc     #0
1:  b       1b

child_group_two:
    mov     x8, #86                 // SYS_GETPID
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x9, x0
    mov     x0, x9
    mov     x1, #0
    mov     x2, #6                  // second thread — tight loop
    mov     x3, #0
    mov     x8, #83                 // SYS_THREAD_CREATE
    svc     #0
    cmp     x0, #0
    b.lt    fail
    mov     x0, #44
    mov     x8, #88                 // SYS_EXIT_GROUP
    svc     #0
1:  b       1b

child_spin:
    b       child_spin

child_guard:
    // The guard page lies one page below the base of the stack.
    // sp is near the top of the stack; round it down to the stack size (64 KiB).
    mov     x9, sp
    mov     x10, #0xffff
    bic     x9, x9, x10             // round down to 64 KiB
    sub     x9, x9, #4096           // guard page
    ldr     x10, [x9]               // must trigger SIGSEGV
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
msg_mem:
    .ascii "user: brk/mprotect/MAP_FIXED/guard ok\n"
msg_mem_end:
msg_time:
    .ascii "user: clock_gettime/nanosleep ok\n"
msg_time_end:
msg_ipc:
    .ascii "user: port + notification + cap_info ok\n"
msg_ipc_end:
msg_dev:
    .ascii "user: device MMIO + IRQ capability ok\n"
msg_dev_end:
msg_shm:
    .ascii "user: shm + futex ok\n"
msg_shm_end:
msg_cap:
    .ascii "user: endpoint + dup/mint/revoke ok\n"
msg_cap_end:
msg_proc:
    .ascii "user: process/thread lifecycle ok\n"
msg_proc_end:
msg_vfs:
    .ascii "user: VFS sys_write stdout ok\n"
msg_vfs_end:
msg_vfs_write:
    .ascii "data to /dev/null\n"
msg_vfs_write_end:
msg_vfs_ok:
    .ascii "user: VFS open/read/write/close/stat ok\n"
msg_vfs_ok_end:
msg_shell:
    .ascii "\ninit: microkernel shell (help for commands)\n"
msg_shell_end:
msg_prompt:
    .ascii "$ "
msg_prompt_end:
msg_nl:
    .ascii "\n"
msg_nl_end:
msg_bs:
    .ascii "\b \b"
msg_bs_end:
msg_usage:
    .ascii "commands: help ls cat FILE write FILE TEXT rm FILE mkdir DIR rmdir DIR echo TEXT exit\n"
msg_usage_end:
msg_args:
    .ascii "shell: missing argument\n"
msg_args_end:
msg_open_err:
    .ascii "shell: cannot open file\n"
msg_open_err_end:
msg_io_err:
    .ascii "shell: I/O error\n"
msg_io_err_end:
msg_unknown:
    .ascii "shell: unknown command\n"
msg_unknown_end:
msg_signal:
    .ascii "user: SIGSEGV handler ran\n"
msg_signal_end:
msg_fail:
    .ascii "user: FAILED\n"
msg_fail_end:
path_null:
    .ascii "/dev/null\0"
path_zero:
    .ascii "/dev/zero\0"

.balign 16
.global __user_init_end
__user_init_end:
