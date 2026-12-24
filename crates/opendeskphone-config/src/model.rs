//! The board defaults of each model.

use buffa::Message as _;
use dpma_proto::config::{CallerIdStandard, Config, Fields as _, Line};

pub use opendeskphone_state::Model;

/// The defaults every model starts from: `defaults/common.txtpb`.
pub fn common() -> Config {
    decode(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/defaults-common.pb"
    )))
}

/// The board defaults: [`common`] overlaid with `defaults/base.txtpb` and
/// the model's (on the VVX 300 series, `Vvx.txtpb`, then `Vvx300.txtpb`,
/// on the VVX 101, 150, and 201, `Vvx.txtpb`, then `VvxEntry.txtpb`, and on
/// the T53 and T53W, `T5x.txtpb`, then `T53.txtpb`).
/// An ATA has only [`common`] here: the rest of its defaults
/// follow its line count and line country, which its board supplies to
/// [`fxs`].
pub fn defaults(model: Model) -> Config {
    let series: Option<&[u8]> = if model.vvx300_series() {
        Some(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/defaults-Vvx300.pb"
        )))
    } else if model.vvx_entry() {
        Some(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/defaults-VvxEntry.pb"
        )))
    } else if model.t53_gray() {
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/defaults-T53.pb")))
    } else {
        None
    };
    let model: &[u8] = match model {
        Model::D40 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D40.pb")),
        Model::D45 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D45.pb")),
        Model::D50 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D50.pb")),
        Model::D60 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D60.pb")),
        Model::D62 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D62.pb")),
        Model::D65 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D65.pb")),
        Model::D70 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D70.pb")),
        Model::D80 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-D80.pb")),
        Model::B10 | Model::B20 | Model::B30 => {
            include_bytes!(concat!(env!("OUT_DIR"), "/defaults-EdgeB.pb"))
        }
        Model::Vvx101
        | Model::Vvx150
        | Model::Vvx201
        | Model::Vvx300
        | Model::Vvx301
        | Model::Vvx310
        | Model::Vvx311
        | Model::Vvx400
        | Model::Vvx401
        | Model::Vvx410
        | Model::Vvx411 => include_bytes!(concat!(env!("OUT_DIR"), "/defaults-Vvx.pb")),
        Model::Vvx250 | Model::Vvx350 | Model::Vvx450 | Model::Vvx500 | Model::Vvx600 => {
            include_bytes!(concat!(env!("OUT_DIR"), "/defaults-Vvx.pb"))
        }
        Model::T53
        | Model::T53C
        | Model::T53W
        | Model::T54
        | Model::T54W
        | Model::T57
        | Model::T57W => {
            include_bytes!(concat!(env!("OUT_DIR"), "/defaults-T5x.pb"))
        }
        Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => return common(),
    };
    let mut config = common();
    config.overlay(&decode(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/defaults-base.pb"
    ))));
    config.overlay(&decode(model));
    if let Some(series) = series {
        config.overlay(&decode(series));
    }
    config
}

/// The defaults of a device with `lines` FXS lines: [`common`], each line
/// with its features on, and `country`'s line coefficients with its caller
/// ID standard.
pub fn fxs(lines: u8, country: &str) -> Config {
    let mut c = common();
    c.lines.get_or_insert_default().items = (1..=u32::from(lines))
        .map(|port| Line {
            port: Some(port),
            call_waiting: Some(true),
            call_waiting_caller_id: Some(true),
            hold: Some(true),
            transfer: Some(true),
            three_way: Some(true),
            caller_id: Some(true),
            ..Default::default()
        })
        .collect();
    let region = c.region.get_or_insert_default();
    region.line_country = Some(country.into());
    region.caller_id_standard = Some(CallerIdStandard::CALLER_ID_STANDARD_UNSPECIFIED.into());
    c
}

fn decode(pb: &[u8]) -> Config {
    Config::decode_from_slice(pb).expect("the built-in defaults decode")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_overlays_its_family() {
        let contrast = |m| defaults(m).display.as_option().and_then(|d| d.contrast);
        assert_eq!(contrast(Model::Vvx310), Some(12));
        assert_eq!(contrast(Model::Vvx201), Some(5));
        assert_eq!(contrast(Model::Vvx400), Some(0));
        assert_eq!(contrast(Model::T53W), Some(6));
        assert_eq!(contrast(Model::T54W), Some(0));
    }
}
