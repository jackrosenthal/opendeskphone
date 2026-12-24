use std::os::fd::RawFd;
use std::time::Duration;

const WATCHDOG: &str = "/proc/keypad/watchdog";

/// Closes the descriptors that stock leaves open in this process.  One is the
/// FIFO's end for writing, with which the FIFO would never end when stock
/// dies.
pub fn close_inherited() {
    let Ok(dir) = std::fs::read_dir("/proc/self/fd") else {
        return;
    };
    let fds: Vec<RawFd> = dir
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in fds {
        // SAFETY: called at the start of `main`, where this program holds no
        // descriptor above 2: the one of `dir` is closed already.
        unsafe { libc::close(fd) };
    }
}

/// Restarts the phone as stock's program does, through the keypad's watchdog.
pub fn restart() {
    log::info!("restarting the phone");
    rustix::fs::sync();
    for value in ["201", "1"] {
        if let Err(e) = std::fs::write(WATCHDOG, value) {
            log::warn!("{WATCHDOG}: {e}");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(10));
    let _ = rustix::system::reboot(rustix::system::RebootCommand::Restart);
}
