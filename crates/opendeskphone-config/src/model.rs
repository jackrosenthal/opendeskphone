//! This module describes the phone models to the configuration.

use std::fmt;
use std::str::FromStr;

use buffa::Message as _;
use dpma_proto::config::{Config, Fields as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    D40,
    D45,
    D50,
    D60,
    D62,
    D65,
    D70,
    D80,
}

impl Model {
    pub const ALL: [Model; 8] = [
        Model::D40,
        Model::D45,
        Model::D50,
        Model::D60,
        Model::D62,
        Model::D65,
        Model::D70,
        Model::D80,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Model::D40 => "D40",
            Model::D45 => "D45",
            Model::D50 => "D50",
            Model::D60 => "D60",
            Model::D62 => "D62",
            Model::D65 => "D65",
            Model::D70 => "D70",
            Model::D80 => "D80",
        }
    }

    /// The most SIP accounts the model has line keys for.
    pub fn max_accounts(self) -> usize {
        match self {
            Model::D40 | Model::D45 | Model::D60 | Model::D62 => 2,
            Model::D50 => 4,
            Model::D65 | Model::D70 | Model::D80 => 6,
        }
    }

    /// The color models' screens show themes and wallpapers.
    pub fn has_themes(self) -> bool {
        matches!(self, Model::D60 | Model::D62 | Model::D65 | Model::D80)
    }

    /// The board defaults: `defaults/base.txtpb` overlaid with the
    /// model's.
    pub fn defaults(self) -> Config {
        let model: &[u8] = match self {
            Model::D40 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D40.pb")),
            Model::D45 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D45.pb")),
            Model::D50 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D50.pb")),
            Model::D60 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D60.pb")),
            Model::D62 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D62.pb")),
            Model::D65 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D65.pb")),
            Model::D70 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D70.pb")),
            Model::D80 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D80.pb")),
        };
        let base = include_bytes!(concat!(env!("OUT_DIR"), "/defaults-base.pb"));
        let mut config = Config::decode_from_slice(base).expect("the built-in defaults decode");
        config.overlay(&Config::decode_from_slice(model).expect("the built-in defaults decode"));
        config
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Model {
    type Err = ();
    /// Accepts the `digium_board=` spelling, in any case.
    fn from_str(s: &str) -> Result<Self, ()> {
        Model::ALL
            .into_iter()
            .find(|m| m.name().eq_ignore_ascii_case(s.trim()))
            .ok_or(())
    }
}
