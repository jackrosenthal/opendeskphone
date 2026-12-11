//! The recovery image: the web UI with firmware installs and settings,
//! without lines, SIP, or DPMA.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use opendeskphone_ht5xx_image::Model;
use opendeskphone_state as state;
use opendeskphone_web_services::{pb, server};

use crate::base::{Base, Core, Role, housekeeping};
use crate::web::Backend;
use crate::{RecoveryParts, spawn};

pub struct Recovery<K: Base> {
    core: &'static Core<K>,
}

type PartsOf<K> =
    RecoveryParts<<K as Base>::N, <K as Base>::B, <K as Base>::NF, <K as Base>::SF, <K as Base>::C>;

pub fn start<K: Base>(spawner: embassy_executor::Spawner, parts: PartsOf<K>) {
    let core: &'static Core<K> = Box::leak(Box::new(Core::new(
        parts.net,
        parts.board,
        parts.fill_random,
        parts.store,
        parts.nvram,
        parts.slots,
        parts.golden,
        parts.stock,
        parts.running_slot,
        parts.board_id,
        parts.version,
        parts.model,
        parts.last_reboot_reason,
        state::Phase::Recovery,
    )));
    core.state.update::<state::Provisioning, _>(|p| {
        p.phase = state::ProvisionPhase::Standalone;
    });
    log::info!("{} recovery {} starting", core.model, core.version);
    let r: &'static Recovery<K> = Box::leak(Box::new(Recovery { core }));
    spawn::spawn(spawner, async move { core.writer.run().await });
    spawn::spawn(spawner, housekeeping(r));
    spawn::spawn(spawner, crate::syslog::run(core));
    spawn::spawn(spawner, crate::web::serve(r));
    if let Some(io) = parts.console {
        spawn::spawn(spawner, crate::console::run(Backend(r), io));
    }
}

impl<K: Base> Role for Recovery<K> {
    type K = K;
    type Services = server::Recovery;

    fn core(&self) -> &'static Core<K> {
        self.core
    }

    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        Vec::new()
    }

    fn banner(&self) -> Option<String> {
        Some(match Model::from_name(self.core.model) {
            Some(m) => format!(
                "Recovery image: install {} on the System page to run the device.",
                m.file_name()
            ),
            None => "Recovery image: odp-smol does not support this model.  Install the \
                     model's stock firmware on the System page."
                .into(),
        })
    }

    async fn provision(&self) -> Result<(), String> {
        Err("The recovery image does not provision.".into())
    }

    fn user_agent(&self) -> String {
        String::new()
    }

    const SUBSYSTEMS: &'static [state::Subsystem] = &[
        state::Subsystem::Core,
        state::Subsystem::Config,
        state::Subsystem::Net,
        state::Subsystem::Web,
        state::Subsystem::Update,
    ];

    fn tick(&self, _: bool) {}

    fn idle(&self) -> bool {
        true
    }
}
