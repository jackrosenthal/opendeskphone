//! Writes the announcement of an IPv4 address to stdout as raw 8 kHz µ-law.
//! To listen, from the repository root:
//!
//!     cargo run -q -p opendeskphone-prompts --example announce 192.168.0.255 |
//!         nix shell --inputs-from . nixpkgs#sox -c play -t ul -r 8000 -c 1 -
//!
//! Replace `play ... -` with `sox -t ul -r 8000 -c 1 - out.wav` for a WAV file.

use std::io::Write;

fn main() -> std::io::Result<()> {
    let addr = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or_else(|| {
            eprintln!("usage: announce <IPv4 address>");
            std::process::exit(2);
        });
    let mut out = std::io::stdout().lock();
    for clip in opendeskphone_prompts::announce_ipv4(addr) {
        out.write_all(clip)?;
    }
    Ok(())
}
