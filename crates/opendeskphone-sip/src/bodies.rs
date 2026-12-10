//! NOTIFY bodies: an XML walker for presence documents,
//! `simple-message-summary` (RFC 3842), and `message/sipfrag`.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// A small tolerant XML walker: enough for the documents PBXes send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Element {
    /// Local name (namespace prefix removed).
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> {
        self.children.iter().filter(move |c| c.name == name)
    }
    /// First descendant called `name`, depth first.
    pub fn find(&self, name: &str) -> Option<&Element> {
        for c in &self.children {
            if c.name == name {
                return Some(c);
            }
            if let Some(f) = c.find(name) {
                return Some(f);
            }
        }
        None
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn local_name(s: &str) -> String {
    s.rsplit(':').next().unwrap_or(s).to_string()
}

/// Parses a document; returns its root element.
pub fn parse_xml(text: &str) -> Option<Element> {
    let mut stack: Vec<Element> = vec![Element::default()];
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        let txt = &rest[..lt];
        if !txt.trim().is_empty() {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&unescape(txt.trim()));
            }
        }
        rest = &rest[lt..];
        if rest.starts_with("<?") {
            rest = &rest[rest.find("?>")? + 2..];
        } else if rest.starts_with("<!--") {
            rest = &rest[rest.find("-->")? + 3..];
        } else if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>")?;
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&rest[9..end]);
            }
            rest = &rest[end + 3..];
        } else if rest.starts_with("<!") {
            rest = &rest[rest.find('>')? + 1..];
        } else if rest.starts_with("</") {
            let end = rest.find('>')?;
            rest = &rest[end + 1..];
            if stack.len() > 1 {
                let done = stack.pop()?;
                stack.last_mut()?.children.push(done);
            }
        } else {
            // Start tag: find its end outside quotes.
            let mut quote: Option<char> = None;
            let mut end = None;
            for (i, c) in rest.char_indices() {
                match (quote, c) {
                    (Some(q), c) if c == q => quote = None,
                    (None, '"') | (None, '\'') => quote = Some(c),
                    (None, '>') => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end?;
            let mut body = &rest[1..end];
            let empty = body.ends_with('/');
            if empty {
                body = &body[..body.len() - 1];
            }
            let body = body.trim();
            let (name, mut attrs_text) = match body.find(char::is_whitespace) {
                Some(i) => (&body[..i], body[i..].trim_start()),
                None => (body, ""),
            };
            let mut el = Element {
                name: local_name(name),
                ..Default::default()
            };
            while let Some(eq) = attrs_text.find('=') {
                let key = attrs_text[..eq].trim();
                let after = attrs_text[eq + 1..].trim_start();
                let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                    break;
                };
                let Some(close) = after[1..].find(q) else {
                    break;
                };
                el.attrs
                    .push((local_name(key), unescape(&after[1..1 + close])));
                attrs_text = after[close + 2..].trim_start();
            }
            rest = &rest[end + 1..];
            if empty {
                stack.last_mut()?.children.push(el);
            } else {
                stack.push(el);
            }
        }
    }
    // Close anything left open (truncated documents).
    while stack.len() > 1 {
        let done = stack.pop()?;
        stack.last_mut()?.children.push(done);
    }
    stack.pop()?.children.into_iter().next()
}

pub use opendeskphone_sip_core::event::MessageSummary;

/// Parses `application/simple-message-summary`.
pub fn parse_message_summary(text: &str) -> MessageSummary {
    let mut m = MessageSummary::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "messages-waiting" => m.waiting = v.eq_ignore_ascii_case("yes"),
            "message-account" => m.account = v.to_string(),
            "voice-message" => {
                // new/old (urgent-new/urgent-old)
                let (counts, urgent) = match v.split_once('(') {
                    Some((c, u)) => (c.trim(), u.trim_end_matches(')').trim()),
                    None => (v, ""),
                };
                let pair = |s: &str| {
                    let (a, b) = s.split_once('/').unwrap_or((s, "0"));
                    (a.trim().parse().unwrap_or(0), b.trim().parse().unwrap_or(0))
                };
                (m.new, m.old) = pair(counts);
                if !urgent.is_empty() {
                    (m.urgent_new, m.urgent_old) = pair(urgent);
                }
            }
            _ => {}
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_summary() {
        let m = parse_message_summary(
            "Messages-Waiting: yes\r\nMessage-Account: sip:100@pbx\r\nVoice-Message: 2/8 (1/0)\r\n",
        );
        assert_eq!(
            m,
            MessageSummary {
                waiting: true,
                account: "sip:100@pbx".into(),
                new: 2,
                old: 8,
                urgent_new: 1,
                urgent_old: 0
            }
        );
        let m = parse_message_summary("Messages-Waiting: no\r\nVoice-Message: 0/3\r\n");
        assert!(!m.waiting);
        assert_eq!((m.new, m.old), (0, 3));
    }
}
