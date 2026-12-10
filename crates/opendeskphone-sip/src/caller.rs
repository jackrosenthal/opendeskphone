use alloc::string::{String, ToString};
use alloc::vec::Vec;
use opendeskphone_sip_core::uri::{NameAddr, SipUri, percent_decode};

use crate::CallerInfo;

/// The values of a header that may list several `name-addr`s.
fn split_list(value: &str) -> Vec<&str> {
    let (mut out, mut start, mut quoted, mut angle) = (Vec::new(), 0, false, false);
    for (i, c) in value.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                out.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&value[start..]);
    out.into_iter()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect()
}

fn number_of(uri: &str) -> Option<String> {
    if let Some(tel) = uri.strip_prefix("tel:") {
        return Some(percent_decode(tel.split(';').next().unwrap_or(tel)));
    }
    let user = SipUri::parse(uri)?.user;
    let user = user.split(';').next().unwrap_or("");
    (!user.is_empty()).then(|| percent_decode(user))
}

/// Caller ID from an INVITE's headers (`(name, value)` pairs): the number
/// from P-Asserted-Identity, else Remote-Party-ID, else From; the name
/// from the first of those that has one.
pub(crate) fn caller_info<'a>(
    headers: impl Iterator<Item = (&'a str, &'a str)> + Clone,
) -> CallerInfo {
    let all = |name: &str| {
        headers
            .clone()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .flat_map(|(_, v)| split_list(v))
            .map(NameAddr::parse)
            .collect::<Vec<_>>()
    };
    let mut ids = all("P-Asserted-Identity");
    // A SIP identity before a tel one: it usually carries the name.
    ids.sort_by_key(|n| n.uri.starts_with("tel:"));
    ids.extend(all("Remote-Party-ID"));
    ids.extend(all("From"));
    let mut info = CallerInfo::default();
    for id in &ids {
        if info.number.is_empty() {
            if let Some(n) = number_of(&id.uri) {
                info.number = n;
                info.uri = id.uri.to_string();
            }
        }
        if info.name.is_empty() {
            info.name = id.display.clone();
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(headers: &[(&str, &str)]) -> CallerInfo {
        caller_info(headers.iter().map(|(k, v)| (*k, *v)))
    }

    #[test]
    fn identity_order() {
        let from = ("From", "\"Front Desk\" <sip:100@pbx>;tag=1");
        assert_eq!(
            info(&[from]),
            CallerInfo {
                name: "Front Desk".into(),
                number: "100".into(),
                uri: "sip:100@pbx".into()
            }
        );
        let c = info(&[
            from,
            (
                "P-Asserted-Identity",
                "<tel:+15551234;cpc=x>, \"Alice\" <sip:+15551234@pbx>",
            ),
        ]);
        assert_eq!((c.name.as_str(), c.number.as_str()), ("Alice", "+15551234"));
        assert_eq!(c.uri, "sip:+15551234@pbx");
        let c = info(&[
            ("From", "<sip:anonymous@anonymous.invalid>;tag=2"),
            (
                "Remote-Party-ID",
                "\"Bob, Jr\" <sip:200@pbx>;party=calling;privacy=off",
            ),
        ]);
        assert_eq!((c.name.as_str(), c.number.as_str()), ("Bob, Jr", "200"));
    }
}
