//! `ContactsService`.

use super::with_config;
use crate::http::Ctx;
use crate::pb;
use crate::rpc::ConnectError;
use opendeskphone_config::contacts::parse_contacts;
use opendeskphone_config::{ConfigStore, Element, Node};
use opendeskphone_state::Command;

fn clean(what: &str, s: &str, max: usize) -> Result<(), ConnectError> {
    opendeskphone_web_services::services::config::clean(what, s, max).map_err(super::connect_error)
}

// -------------------------------------------------------------- contacts

fn set_or_remove(e: &mut Element, name: &str, value: &str) {
    if value.is_empty() {
        e.remove_attr(name)
    } else {
        e.set_attr(name, value)
    }
}

fn list_name(name: &str) -> Result<(), ConnectError> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with(".tmp")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok {
        Ok(())
    } else {
        Err(ConnectError::invalid_argument(
            "List names may contain only letters, digits, '-', '_', and '.'.",
        ))
    }
}

fn read_list(c: &ConfigStore, name: &str) -> Result<String, ConnectError> {
    let data = c
        .nvdata()
        .contact_list(name)
        .map_err(|e| ConnectError::internal(e.to_string()))?
        .ok_or_else(|| ConnectError::not_found(format!("no contact list named {name}")))?;
    String::from_utf8(data)
        .map_err(|_| ConnectError::new(crate::rpc::Code::DataLoss, "the list is not text"))
}

pub async fn list_contact_lists(
    ctx: Ctx,
    _req: pb::ListContactListsRequest,
) -> Result<pb::ListContactListsResponse, ConnectError> {
    with_config(&ctx.app, false, |c| {
        let mut names = c.nvdata().contact_list_names().unwrap_or_default();
        names.retain(|n| list_name(n).is_ok());
        names.sort();
        // A list the server supplies is stored under its ID, spelled as
        // stock spells an ID in a file name.
        let served: Vec<String> = c
            .config()
            .contact_sources()
            .iter()
            .map(|s| {
                s.id.replace('%', "%25")
                    .replace('.', "%2E")
                    .replace('/', "%2F")
            })
            .collect();
        let lists = names
            .into_iter()
            .map(|name| {
                match read_list(c, &name).and_then(|t| {
                    parse_contacts(&t).map_err(|e| ConnectError::invalid_argument(e.to_string()))
                }) {
                    Ok(groups) => pb::ContactListInfo {
                        provisioned: served.contains(&name),
                        name,
                        groups: groups.len() as u32,
                        contacts: groups.iter().map(|g| g.contacts.len() as u32).sum(),
                        error: String::new(),
                    },
                    Err(e) => pb::ContactListInfo {
                        provisioned: served.contains(&name),
                        name,
                        groups: 0,
                        contacts: 0,
                        error: e.message.unwrap_or_default(),
                    },
                }
            })
            .collect();
        Ok(pb::ListContactListsResponse { lists })
    })
    .await
}

pub async fn get_contact_list(
    ctx: Ctx,
    req: pb::GetContactListRequest,
) -> Result<pb::GetContactListResponse, ConnectError> {
    list_name(&req.name)?;
    with_config(&ctx.app, false, move |c| {
        let text = read_list(c, &req.name)?;
        let groups = parse_contacts(&text)
            .map_err(|e| ConnectError::new(crate::rpc::Code::DataLoss, e.to_string()))?;
        Ok(pb::GetContactListResponse {
            groups: groups
                .into_iter()
                .map(|g| pb::ContactGroup {
                    id: g.id,
                    name: g.group_name,
                    contacts: g
                        .contacts
                        .into_iter()
                        .map(|k| pb::Contact {
                            id: k.id,
                            first_name: k.first_name,
                            last_name: k.last_name,
                            organization: k.organization,
                            contact_type: k.contact_type,
                            subscribe_to: k.subscribe_to.unwrap_or_default(),
                            numbers: k
                                .numbers
                                .into_iter()
                                .map(|n| pb::ContactNumber {
                                    dial: n.dial,
                                    label: n.label,
                                    primary: n.primary,
                                })
                                .collect(),
                        })
                        .collect(),
                })
                .collect(),
        })
    })
    .await
}

/// Serializes groups in the stock shape, reusing stored elements so that
/// attributes this form does not model survive an edit.
fn contacts_document(
    groups: &[pb::ContactGroup],
    old: &[opendeskphone_config::contacts::ContactGroup],
) -> Result<Element, ConnectError> {
    let mut root = Element::new("phonebooks");
    let mut used_ids = std::collections::HashSet::new();
    for (gi, g) in groups.iter().enumerate() {
        clean("A group name", &g.name, 255)?;
        clean("A group ID", &g.id, 255)?;
        let mut ge = Element::new("contacts");
        ge.set_attr("group_name", &g.name);
        ge.set_attr("editable", "1");
        ge.set_attr("id", if g.id.is_empty() { "local" } else { &g.id });
        let old_group = old.iter().find(|o| o.id == g.id).or(old.get(gi));
        for k in &g.contacts {
            for (what, v) in [
                ("A first name", &k.first_name),
                ("A last name", &k.last_name),
                ("An organization", &k.organization),
                ("A contact ID", &k.id),
                ("A contact type", &k.contact_type),
                ("A presence extension", &k.subscribe_to),
            ] {
                clean(what, v, 255)?;
            }
            if k.first_name.is_empty() && k.last_name.is_empty() && k.organization.is_empty() {
                return Err(ConnectError::invalid_argument(
                    "Enter a name or organization.",
                ));
            }
            let old_contact = old_group.and_then(|og| {
                og.contacts
                    .iter()
                    .find(|oc| !k.id.is_empty() && oc.id == k.id)
            });
            let mut ce = old_contact
                .map(|oc| oc.raw.clone())
                .unwrap_or_else(|| Element::new("contact"));
            let mut id = k.id.clone();
            if id.is_empty() || !used_ids.insert(id.clone()) {
                // New contact (or a duplicated ID): give it a fresh one.
                id = format!("web-{}", &crate::auth::random_token()[..12]);
                used_ids.insert(id.clone());
            }
            ce.set_attr("id", &id);
            ce.set_attr("first_name", &k.first_name);
            ce.set_attr("last_name", &k.last_name);
            ce.set_attr("organization", &k.organization);
            ce.set_attr(
                "contact_type",
                if k.contact_type.is_empty() {
                    "sip"
                } else {
                    &k.contact_type
                },
            );
            set_or_remove(&mut ce, "subscribe_to", &k.subscribe_to);
            ce.remove_children(|c| c.name == "numbers");
            let mut numbers = Element::new("numbers");
            let primary_index = k.numbers.iter().position(|n| n.primary).unwrap_or(0);
            for (ni, n) in k.numbers.iter().enumerate() {
                clean("A number", &n.dial, 255)?;
                clean("A number label", &n.label, 255)?;
                if n.dial.is_empty() {
                    continue;
                }
                let mut ne = old_contact
                    .and_then(|oc| oc.numbers.iter().find(|on| on.dial == n.dial))
                    .map(|on| on.raw.clone())
                    .unwrap_or_else(|| Element::new("number"));
                ne.set_attr("dial", &n.dial);
                ne.set_attr("label", &n.label);
                if ni == primary_index {
                    ne.set_attr("primary", "1")
                } else {
                    ne.remove_attr("primary")
                }
                numbers.children.push(Node::Element(ne));
            }
            ce.children.push(Node::Element(numbers));
            ge.children.push(Node::Element(ce));
        }
        root.children.push(Node::Element(ge));
    }
    Ok(root)
}

pub async fn put_contact_list(
    ctx: Ctx,
    req: pb::PutContactListRequest,
) -> Result<pb::PutContactListResponse, ConnectError> {
    list_name(&req.name)?;
    let app = ctx.app.clone();
    with_config(&ctx.app, false, move |c| {
        let old = read_list(c, &req.name)
            .ok()
            .and_then(|t| parse_contacts(&t).ok())
            .unwrap_or_default();
        let doc = contacts_document(&req.groups, &old)?;
        c.nvdata()
            .write_contact_list(&req.name, doc.to_document().as_bytes())
            .map_err(|e| ConnectError::internal(e.to_string()))?;
        Ok(())
    })
    .await?;
    app.store.post(Command::ReloadContacts);
    Ok(pb::PutContactListResponse {})
}

pub async fn delete_contact_list(
    ctx: Ctx,
    req: pb::DeleteContactListRequest,
) -> Result<pb::DeleteContactListResponse, ConnectError> {
    list_name(&req.name)?;
    let app = ctx.app.clone();
    with_config(&ctx.app, false, move |c| {
        read_list(c, &req.name)?;
        c.nvdata()
            .remove(&format!("contact_lists/{}", req.name))
            .map_err(|e| ConnectError::internal(e.to_string()))
    })
    .await?;
    app.store.post(Command::ReloadContacts);
    Ok(pb::DeleteContactListResponse {})
}

pub async fn export_contact_list(
    ctx: Ctx,
    req: pb::ExportContactListRequest,
) -> Result<pb::ExportContactListResponse, ConnectError> {
    list_name(&req.name)?;
    with_config(&ctx.app, false, move |c| {
        Ok(pb::ExportContactListResponse {
            xml: read_list(c, &req.name)?,
        })
    })
    .await
}

pub async fn import_contact_list(
    ctx: Ctx,
    req: pb::ImportContactListRequest,
) -> Result<pb::ImportContactListResponse, ConnectError> {
    list_name(&req.name)?;
    let groups = parse_contacts(&req.xml)
        .map_err(|e| ConnectError::invalid_argument(format!("Invalid contact list: {e}")))?;
    if groups.is_empty() {
        return Err(ConnectError::invalid_argument(
            "No contacts found in the file.",
        ));
    }
    let contacts = groups.iter().map(|g| g.contacts.len() as u32).sum();
    let app = ctx.app.clone();
    with_config(&ctx.app, false, move |c| {
        c.nvdata()
            .write_contact_list(&req.name, req.xml.as_bytes())
            .map_err(|e| ConnectError::internal(e.to_string()))
    })
    .await?;
    app.store.post(Command::ReloadContacts);
    Ok(pb::ImportContactListResponse { contacts })
}
