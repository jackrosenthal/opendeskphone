//! Contact list documents (`/nvdata/contact_lists/*`), the `<phonebooks>` /
//! `<contacts>` / `<contact>` shape the stock phone and DPMA servers use.

use crate::xml::Element;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Number {
    pub dial: String,
    pub label: String,
    pub primary: bool,
    pub raw: Element,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub id: String,
    pub first_name: String,
    pub last_name: String,
    pub organization: String,
    /// For example, `sip`.
    pub contact_type: String,
    /// Extension to subscribe to for presence, if any.
    pub subscribe_to: Option<String>,
    /// `can_pickup_ringing="1"`: a press on the contact's key while the
    /// contact rings picks the call up.
    pub can_pickup_ringing: bool,
    pub numbers: Vec<Number>,
    /// The contact element, for attributes not modeled here.
    pub raw: Element,
}

impl Contact {
    /// The number marked primary, else the first.
    pub fn primary_number(&self) -> Option<&Number> {
        self.numbers
            .iter()
            .find(|n| n.primary)
            .or(self.numbers.first())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContactGroup {
    pub id: String,
    pub group_name: String,
    pub contacts: Vec<Contact>,
}

fn attr(e: &Element, name: &str) -> String {
    e.attr(name).unwrap_or("").to_owned()
}

fn group(e: &Element) -> ContactGroup {
    ContactGroup {
        id: attr(e, "id"),
        group_name: attr(e, "group_name"),
        contacts: e
            .children_named("contact")
            .map(|c| Contact {
                id: attr(c, "id"),
                first_name: attr(c, "first_name"),
                last_name: attr(c, "last_name"),
                organization: attr(c, "organization"),
                contact_type: attr(c, "contact_type"),
                subscribe_to: c
                    .attr("subscribe_to")
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned),
                can_pickup_ringing: c
                    .attr("can_pickup_ringing")
                    .is_some_and(|v| v.trim() == "1"),
                numbers: c
                    .child("numbers")
                    .map(|n| {
                        n.children_named("number")
                            .map(|n| Number {
                                dial: attr(n, "dial"),
                                label: attr(n, "label"),
                                primary: n.attr("primary") == Some("1"),
                                raw: n.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                raw: c.clone(),
            })
            .collect(),
    }
}

/// Parse a contact document.  The root may be `<phonebooks>` holding
/// `<contacts>` groups, or a single `<contacts>` group.
pub fn parse_contacts(text: &str) -> Result<Vec<ContactGroup>, crate::xml::ParseError> {
    let root = Element::parse(text)?;
    Ok(if root.name == "contacts" {
        vec![group(&root)]
    } else {
        root.children_named("contacts").map(group).collect()
    })
}

/// Render a contact list as a `<phonebooks>` document, the shape the phone's
/// contact readers, local lists, and the app API share.  Empty attributes
/// are left out.
pub fn contact_list_document(list: &dpma_proto::config::ContactList) -> String {
    fn set(e: Element, name: &str, value: &str) -> Element {
        if value.is_empty() {
            e
        } else {
            e.with_attr(name, value)
        }
    }
    fn flag(e: Element, name: &str, value: bool) -> Element {
        if value { e.with_attr(name, "1") } else { e }
    }
    let mut root = Element::new("phonebooks");
    for g in &list.groups {
        let mut group = set(Element::new("contacts"), "id", &g.id);
        group = set(group, "group_name", &g.name);
        group = group.with_attr("editable", if g.editable { "1" } else { "0" });
        for c in &g.contacts {
            let mut e = Element::new("contact");
            for (name, value) in [
                ("id", &c.id),
                ("prefix", &c.prefix),
                ("first_name", &c.first_name),
                ("second_name", &c.second_name),
                ("last_name", &c.last_name),
                ("suffix", &c.suffix),
                ("organization", &c.organization),
                ("job_title", &c.job_title),
                ("location", &c.location),
                ("notes", &c.notes),
                ("account_id", &c.account_id),
                ("contact_type", &c.contact_type),
                ("subscribe_to", &c.subscribe_to),
            ] {
                e = set(e, name, value);
            }
            e = flag(e, "can_pickup_ringing", c.can_pickup_ringing);
            if !c.numbers.is_empty() {
                let mut numbers = Element::new("numbers");
                for n in &c.numbers {
                    let number = set(Element::new("number"), "dial", &n.dial);
                    numbers = numbers.with_child(flag(
                        set(number, "label", &n.label),
                        "primary",
                        n.primary,
                    ));
                }
                e = e.with_child(numbers);
            }
            if !c.emails.is_empty() {
                let mut emails = Element::new("emails");
                for m in &c.emails {
                    let email = set(Element::new("email"), "address", &m.address);
                    emails = emails.with_child(flag(
                        set(email, "label", &m.label),
                        "primary",
                        m.primary,
                    ));
                }
                e = e.with_child(emails);
            }
            group = group.with_child(e);
        }
        root = root.with_child(group);
    }
    root.to_document()
}
