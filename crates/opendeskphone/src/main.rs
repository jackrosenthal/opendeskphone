//! Open Desk Phone: the single userspace binary.  See `opendeskphone::cli` for
//! dispatch.

#[cfg(target_vendor = "odp")]
use odp_atomic64 as _;

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    std::process::exit(opendeskphone::cli::run(args));
}
