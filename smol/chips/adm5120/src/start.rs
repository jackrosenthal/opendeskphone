use crate::{intc, switch};

core::arch::global_asm!(include_str!("start.S"), options(raw));

unsafe extern "Rust" {
    fn __adm5120_main(a0: u32, a1: u32) -> !;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn __adm5120_start_rust(a0: u32, a1: u32) -> ! {
    // The boot loader or a halted OS may have left the switch DMA writing
    // into memory this image now owns.
    switch::quiesce();
    intc::disable_all();
    unsafe { __adm5120_main(a0, a1) }
}
