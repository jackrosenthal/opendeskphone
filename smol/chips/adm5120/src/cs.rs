use critical_section::RawRestoreState;

use crate::cp0;

struct Adm5120CriticalSection;
critical_section::set_impl!(Adm5120CriticalSection);

unsafe impl critical_section::Impl for Adm5120CriticalSection {
    unsafe fn acquire() -> RawRestoreState {
        // Interrupt handlers leave Status as they found it, so the value
        // read here is still current when written back.
        let status = cp0::status();
        unsafe { cp0::set_status(status & !cp0::STATUS_IE) };
        status & cp0::STATUS_IE
    }

    unsafe fn release(restore: RawRestoreState) {
        if restore != 0 {
            unsafe { cp0::set_status(cp0::status() | cp0::STATUS_IE) };
        }
    }
}
