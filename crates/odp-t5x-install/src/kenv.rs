//! Stock's copy of `userenv` in RAM, in the kernel module `kbase`.  The
//! module writes the whole copy to flash whenever stock sets a variable, so
//! the copy has to agree with what an install writes.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;

use odp_t5x_boot::{ENV_LEN, UserEnv};

const DEVICE: &str = "/dev/kenv";
/// `_IOWR('E', 2, struct kenv)`, with the 20 bytes of [`Request`] on ARM.
const SET: u32 = 0xc014_4502;
/// `_IOWR('E', 4, struct kenv)`, which writes all variables to `value`.
const DUMP: u32 = 0xc014_4504;
/// The variables that an install changes.
const NAMES: [&str; 4] = ["fwup_sys_mode", "odp_trial", "BOOTMODE", "NeedSync"];

#[repr(C)]
struct Request {
    /// 0 for `userenv`.
    environment: u32,
    name: *const u8,
    name_len: u32,
    /// Null to delete the variable.
    value: *const u8,
    value_len: u32,
}

/// The variables; `None` without the module, or when there are none.
pub fn get() -> Option<UserEnv> {
    let device = OpenOptions::new().read(true).write(true).open(DEVICE);
    let device = device.inspect_err(|e| log::info!("{DEVICE}: {e}")).ok()?;
    let mut vars = vec![0u8; ENV_LEN];
    let mut request = Request {
        environment: 0,
        name: std::ptr::null(),
        name_len: 0,
        value: vars.as_mut_ptr(),
        value_len: vars.len() as u32,
    };
    // SAFETY: `request` describes `vars`, which the module writes to, and
    // which outlives the call.
    let status = unsafe { libc::ioctl(device.as_raw_fd(), DUMP as _, &mut request) };
    if status < 0 {
        log::warn!("{DEVICE}: {}", io::Error::last_os_error());
        return None;
    }
    Some(UserEnv::from_vars(&vars)).filter(|env| !env.is_empty())
}

/// Copies the variables that an install changes from `env`.  A failure is
/// only logged: without the module, the copy does not exist.
pub fn set(env: &UserEnv) {
    let device = match OpenOptions::new().read(true).write(true).open(DEVICE) {
        Ok(device) => device,
        Err(e) => return log::info!("{DEVICE}: {e}"),
    };
    for name in NAMES {
        let value = env.get(name);
        let mut request = Request {
            environment: 0,
            name: name.as_ptr(),
            name_len: name.len() as u32,
            value: value.map_or(std::ptr::null(), str::as_ptr),
            value_len: value.map_or(0, str::len) as u32,
        };
        // SAFETY: the pointers and lengths of `request` describe strings that
        // outlive the call, and the module only reads them.
        let status = unsafe { libc::ioctl(device.as_raw_fd(), SET as _, &mut request) };
        if status < 0 {
            log::warn!("{DEVICE}: {name}: {}", io::Error::last_os_error());
        }
    }
}
