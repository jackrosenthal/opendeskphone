//! The Rust firmware of the VINETIC-2ATA EDSP.  `fwbuild` builds the
//! download from the exported functions, `ports.toml`, and `layout.toml`.

#![cfg_attr(target_arch = "msp430", no_std, feature(ffi_const))]
#![allow(clippy::missing_safety_doc, clippy::len_without_is_empty)]

pub mod agc;
pub mod alm;
pub mod boot;
pub mod cmd;
pub mod cod;
pub mod coin;
pub mod data;
pub mod dcctl;
pub mod dispatch;
pub mod enc;
pub mod epou;
pub mod fax;
pub mod fax_dp;
pub mod frame_coders;
pub mod glue;
pub mod jb;
pub mod jb_adjust;
pub mod jb_play;
pub mod jb_put;
pub mod jb_size;
pub mod jb_store;
pub mod lec;
pub mod lec_kernel;
pub mod mem;
pub mod mftd;
pub mod rom;
pub mod rtp;
pub mod rtp_rx;
pub mod sample_coders;
pub mod sig;
pub mod sys;
pub mod task;
pub mod tick;
pub mod trace;
