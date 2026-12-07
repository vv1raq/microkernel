//! Includes boot.S. The stack size is passed in from config as a const operand.
use crate::config;
use core::arch::global_asm;

global_asm!(
    include_str!("boot.S"),
    BOOT_STACK_SIZE = const config::BOOT_STACK_SIZE,
);
