use critical_section::RawRestoreState;

use crate::cpu;

struct BcmringCriticalSection;
critical_section::set_impl!(BcmringCriticalSection);

unsafe impl critical_section::Impl for BcmringCriticalSection {
    unsafe fn acquire() -> RawRestoreState {
        let cpsr = cpu::cpsr();
        unsafe { cpu::set_cpsr_control(cpsr | cpu::IRQ_FIQ) };
        cpsr & cpu::IRQ_FIQ
    }

    unsafe fn release(restore: RawRestoreState) {
        unsafe { cpu::set_cpsr_control(cpu::cpsr() & !cpu::IRQ_FIQ | restore) };
    }
}
