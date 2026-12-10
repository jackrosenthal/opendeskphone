//! The default contacts document returned for `file://default`, and contact
//! lists as Open Desk Phone devices get them.

use super::*;
use crate::util::truncate;
use dpma_ast::dpma_bytes::ByteVec;
use dpma_ast::{bwrite, bwriteln};
use dpma_proto::config::{Contact, ContactEmail, ContactGroup, ContactList, ContactNumber};
use std::sync::Mutex;

/// The document, built on first use after each load or reload of
/// res_digium_phone.conf (the official DPMA keeps it in a global `ast_str`
/// guarded by `users_cfg_lock` and empties it in `phone_user_load_config`).
static CACHE: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Forget the cached document (end of `phone_user_load_config`).
pub fn reset_cache() {
    CACHE.lock().unwrap().clear();
}

/// Build the document: one contact per phone with a primary line, in
/// container order.  Values are not XML-escaped, as in the official DPMA.
fn build(reg: Option<&Registry>, s: &mut Vec<u8>) {
    s.push_str("<contacts group_name=\"Internal Extensions\" editable=\"0\" >\n");
    let phones = reg
        .into_iter()
        .flat_map(|r| r.phones.values().map(move |p| (r, p)));
    for (reg, p) in phones {
        let Some(line) = build_config::primary_line(reg, p) else {
            continue;
        };
        let first_name = if line.first_name.is_empty() {
            truncate(
                if p.full_name.is_empty() {
                    &p.name
                } else {
                    &p.full_name
                },
                0x100,
            )
        } else {
            line.first_name.clone()
        };
        bwrite!(*s, "<contact first_name=\"{}\" ", first_name);
        let last_name = if line.last_name.is_empty() {
            &b" "[..]
        } else {
            &line.last_name
        };
        bwrite!(*s, "last_name=\"{}\" ", last_name);
        s.push_str("contact_type=\"sip\" ");
        bwrite!(*s, "account_id=\"{}\" ", line.name);
        if !line.location.is_empty() {
            bwrite!(*s, "location=\"{}\" ", line.location);
        }
        bwrite!(*s, "subscribe_to=\"auto_hint_{}\"", line.name);
        s.push_str(">\n");
        s.push_str("<numbers>\n");
        bwriteln!(
            *s,
            "<number dial=\"{}\" label=\"Extension\" primary=\"1\" />",
            line.dialable_exten()
        );
        s.push_str("</numbers>\n");
        s.push_str("</contact>\n");
    }
    s.push_str("</contacts>\n");
}

/// `phone_user_get_default_contacts_xml`: append the default contacts
/// document to `out`.
pub fn default_contacts_xml(out: &mut Vec<u8>) {
    let mut cache = CACHE.lock().unwrap();
    if cache.is_empty() {
        build(read().as_ref(), &mut cache);
    }
    out.extend_from_slice(&cache);
}

/// The default contacts as a [`ContactList`] for an Open Desk Phone
/// device: the contacts of the XML document, in its order.
pub fn default_contacts_proto() -> ContactList {
    let g = read();
    let contacts = g
        .as_ref()
        .into_iter()
        .flat_map(|reg| reg.phones.values().map(move |p| (reg, p)))
        .filter_map(|(reg, p)| {
            let line = build_config::primary_line(reg, p)?;
            let first_name = if line.first_name.is_empty() {
                truncate(
                    if p.full_name.is_empty() {
                        &p.name
                    } else {
                        &p.full_name
                    },
                    0x100,
                )
            } else {
                line.first_name.clone()
            };
            Some(Contact {
                first_name: text(&first_name),
                last_name: text(&line.last_name),
                contact_type: "sip".into(),
                account_id: text(&line.name),
                location: text(&line.location),
                subscribe_to: format!("auto_hint_{}", text(&line.name)),
                numbers: vec![ContactNumber {
                    dial: text(line.dialable_exten()),
                    label: "Extension".into(),
                    primary: true,
                    ..Default::default()
                }],
                ..Default::default()
            })
        })
        .collect();
    ContactList {
        groups: vec![ContactGroup {
            name: "Internal Extensions".into(),
            contacts,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn text(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}

/// A contact list file as a [`ContactList`]: a `<contacts>` group, or
/// `<phonebooks>` of them.  `None` when the file is not such a document.
pub fn contact_list_from_xml(bytes: &[u8]) -> Option<ContactList> {
    let text = String::from_utf8_lossy(bytes);
    let doc = roxmltree::Document::parse(&text).ok()?;
    let root = doc.root_element();
    let groups: Vec<roxmltree::Node> = match root.tag_name().name() {
        "contacts" => vec![root],
        "phonebooks" => root
            .children()
            .filter(|n| n.has_tag_name("contacts"))
            .collect(),
        _ => return None,
    };
    let attr = |n: roxmltree::Node, name: &str| n.attribute(name).unwrap_or("").to_string();
    let truthy = |n: roxmltree::Node, name: &str| {
        matches!(n.attribute(name).map(str::trim), Some("1" | "true" | "yes"))
    };
    let contact = |c: roxmltree::Node| Contact {
        id: attr(c, "id"),
        prefix: attr(c, "prefix"),
        first_name: attr(c, "first_name"),
        second_name: attr(c, "second_name"),
        last_name: attr(c, "last_name"),
        suffix: attr(c, "suffix"),
        organization: attr(c, "organization"),
        job_title: attr(c, "job_title"),
        location: attr(c, "location"),
        notes: attr(c, "notes"),
        account_id: attr(c, "account_id"),
        contact_type: attr(c, "contact_type"),
        subscribe_to: attr(c, "subscribe_to"),
        can_pickup_ringing: truthy(c, "can_pickup_ringing"),
        numbers: items(c, "numbers", "number")
            .map(|n| ContactNumber {
                dial: attr(n, "dial"),
                label: attr(n, "label"),
                primary: truthy(n, "primary"),
                ..Default::default()
            })
            .collect(),
        emails: items(c, "emails", "email")
            .map(|e| ContactEmail {
                address: attr(e, "address"),
                label: attr(e, "label"),
                primary: truthy(e, "primary"),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    Some(ContactList {
        groups: groups
            .into_iter()
            .map(|g| ContactGroup {
                id: attr(g, "id"),
                name: attr(g, "group_name"),
                editable: truthy(g, "editable"),
                contacts: g
                    .children()
                    .filter(|c| c.has_tag_name("contact"))
                    .map(contact)
                    .collect(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    })
}

/// The `item` elements of `n`'s `list` elements.
fn items<'a, 'i>(
    n: roxmltree::Node<'a, 'i>,
    list: &'static str,
    item: &'static str,
) -> impl Iterator<Item = roxmltree::Node<'a, 'i>> {
    n.children()
        .filter(move |c| c.has_tag_name(list))
        .flat_map(move |c| c.children().filter(move |e| e.has_tag_name(item)))
}
