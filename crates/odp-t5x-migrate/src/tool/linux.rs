//! The stock firmware of the phone.

use std::io::Read;
use std::path::Path;

use odp_t5x_install::{self, Install, WORK_DIR, phone};
use opendeskphone_hal::phone::PhoneMtd;
use opendeskphone_hal::{Mtd, MtdPartition};
use opendeskphone_state::UpdatePhase;

use crate::system::System;
use crate::uboot::Flash;

pub struct Linux {
    mtd: PhoneMtd,
    /// The partition `uboot`, as `mtdN`: the out-of-band bytes are read
    /// through its node.
    uboot: u32,
}

impl Linux {
    /// The phone's flash, through device nodes of its own: stock's `/dev`
    /// may lack the nodes, or point them elsewhere.
    pub fn new() -> Result<Linux, String> {
        let dir = Path::new(WORK_DIR).join("dev");
        let mtd = PhoneMtd::with_nodes(&dir).map_err(|e| e.to_string())?;
        let uboot = mtd
            .partitions()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|p| p.name == "uboot")
            .ok_or("this phone has no partition uboot")?
            .index;
        Ok(Linux { mtd, uboot })
    }
}

/// The partition `uboot` of a phone.
struct Partition<'a> {
    mtd: &'a PhoneMtd,
    index: u32,
    part: Box<dyn MtdPartition>,
}

impl Flash for Partition<'_> {
    fn part(&mut self) -> &mut dyn MtdPartition {
        self.part.as_mut()
    }

    fn oob(&mut self, offset: u64, spare: &mut [u8]) -> Result<(), String> {
        self.mtd
            .read_oob(self.index, offset, spare)
            .map_err(|e| e.to_string())
    }
}

impl System for Linux {
    fn cmdline(&mut self) -> Result<String, String> {
        std::fs::read_to_string("/proc/cmdline").map_err(|e| format!("/proc/cmdline: {e}"))
    }

    fn uboot(&mut self) -> Result<Box<dyn Flash + '_>, String> {
        let part = self.mtd.open("uboot").map_err(|e| e.to_string())?;
        Ok(Box::new(Partition {
            mtd: &self.mtd,
            index: self.uboot,
            part,
        }))
    }

    fn install(
        &mut self,
        rom: &mut dyn Read,
        phase: &mut dyn FnMut(UpdatePhase),
    ) -> Result<String, String> {
        odp_t5x_install::install(Install {
            rom,
            dry_run: false,
            fifo: false,
            phase,
        })
        .map(|installed| installed.version)
        .map_err(|e| e.to_string())
    }

    fn restart(&mut self) {
        phone::restart()
    }
}
