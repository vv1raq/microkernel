//! Подключает boot.S. Размер стека передаётся из config как const-операнд.
use crate::config;
use core::arch::global_asm;

global_asm!(
    include_str!("boot.S"),
    BOOT_STACK_SIZE = const config::BOOT_STACK_SIZE,
);
