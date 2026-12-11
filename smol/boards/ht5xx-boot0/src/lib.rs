//! ADM5120 and HT5xx board support for boot0.

#![no_std]
#![feature(asm_experimental_arch)]

#[cfg(not(any(
    feature = "ht502",
    feature = "ht503",
    feature = "gxw4004",
    feature = "gxw4008"
)))]
compile_error!("enable one of the features ht502, ht503, gxw4004, and gxw4008");

pub mod flash;
pub mod soc;
