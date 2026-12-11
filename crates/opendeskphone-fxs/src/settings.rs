//! A line's settings from `opendeskphone-config`'s configuration.

use alloc::vec::Vec;

use dpma_proto::config::Config;
use opendeskphone_config::view::{self, Account};
use opendeskphone_dialplan::DialPlan;
use opendeskphone_sip_core::Codec;

use crate::Line;
use crate::line::Features;

/// The codecs of `account` (else of the device) that the lines run, in
/// order; G.711, G.729, and iLBC when it names none of them.
pub fn codecs(c: &Config, account: &Account) -> Vec<Codec> {
    let list = if account.codecs.is_empty() {
        view::codecs(&c.codecs)
    } else {
        account.codecs.clone()
    };
    let mut out: Vec<Codec> = list
        .iter()
        .filter(|c| c.enabled)
        .filter_map(|c| Codec::from_name(&c.id))
        .filter(|c| crate::runs(*c))
        .collect();
    out.dedup();
    if out.is_empty() {
        out = alloc::vec![Codec::Pcmu, Codec::Pcma, Codec::G729, Codec::Ilbc];
    }
    out
}

/// The features of `line`; each is on unless the line's settings turn it
/// off.
pub fn features(c: &Config, line: Line) -> Features {
    let l = c
        .lines
        .items
        .iter()
        .find(|l| l.port == Some(u32::from(line.0) + 1));
    let on = |f: fn(&dpma_proto::config::Line) -> Option<bool>| l.and_then(f).unwrap_or(true);
    Features {
        call_waiting: on(|l| l.call_waiting),
        call_waiting_caller_id: on(|l| l.call_waiting_caller_id),
        hold: on(|l| l.hold),
        transfer: on(|l| l.transfer),
        three_way: on(|l| l.three_way),
        caller_id: on(|l| l.caller_id),
    }
}

/// The dial plan of `account`, else the device's; `None` when neither
/// names one that compiles.
pub fn dial_plan(c: &Config, account: &Account) -> Option<DialPlan> {
    let plan = account
        .dial_plan
        .as_deref()
        .or(c.sip.default_dial_plan.as_deref())?;
    DialPlan::compile(plan).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dpma_proto::config::{self as cfg, Fields as _};

    #[test]
    fn line_codecs() {
        let mut c = Config::default();
        c.set_path("accounts.1.username", "100").unwrap();
        let codec = |name: &str, enabled| cfg::Codec {
            name: Some(name.into()),
            enabled: Some(enabled),
            ..Default::default()
        };
        c.codecs.get_or_insert_default().items = alloc::vec![
            codec("G722", true),
            codec("PCMU", false),
            codec("alaw", true),
            codec("PCMA", true),
        ];
        let mut a = view::account(&c, 0).unwrap();
        assert_eq!(codecs(&c, &a), [Codec::Pcma]);
        a.codecs = view::codecs(&cfg::Codecs {
            items: alloc::vec![codec("G722", true)],
            ..Default::default()
        });
        assert_eq!(
            codecs(&c, &a),
            [Codec::Pcmu, Codec::Pcma, Codec::G729, Codec::Ilbc]
        );
    }
}
