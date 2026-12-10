//! The config-proto suite: the settings that a phone naming a format in
//! `X-Digium-AppServer-Config-Format` gets, and the XML that a phone naming
//! none still gets.
//!
//! ```text
//! cargo xtask test config-proto
//! ```
//!
//! runs it in the test container after building the devtest module, as
//!
//! ```text
//! cargo test -p dpma-tests --test config-proto -- --ignored [--no-prepare] [-v] [PART...]
//! ```
//!
//! The suite prepares the instance with the setup of
//! [`dpma_tests::harness::setup::config_xml`] and the simulator's
//! configuration (`--no-prepare` skips this).

mod checks;

use std::process::ExitCode;

use dpma_tests::harness::{fixtures, setup, Suite};

fn main() -> ExitCode {
    Suite::new("config-proto")
        .prepare(|inst| {
            fixtures::prepare(inst, |inst| {
                setup::config_xml(inst)?;
                fixtures::install_sim_conf(inst)
            })
        })
        .part("config", checks::config)
        .part("verify", checks::verify)
        .part("files", checks::files)
        .part("ata", checks::ata)
        .main()
}
