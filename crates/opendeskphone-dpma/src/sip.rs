//! DPMA over `opendeskphone-sip`: out-of-dialog MESSAGE in both directions.

use crate::{Message, Transport};
use alloc::format;
use alloc::string::{String, ToString};
use opendeskphone_sip::{MessageLink, OutMessage};

/// The transport to pass to [`crate::start`] or [`crate::Client::run`].
pub struct SipTransport<L> {
    link: L,
    mac: String,
}

impl<L: MessageLink> Transport for SipTransport<L> {
    async fn send(&self, server_uri: &str, message: &Message) -> Result<(), String> {
        let code = self
            .link
            .send(OutMessage {
                account: None,
                to: server_uri.to_string(),
                // Like stock, the session's Contact and From are the MAC
                // at the phone's address, the same for every message.
                from_user: Some(self.mac.clone()),
                headers: message
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), String::from_utf8_lossy(v).into_owned()))
                    .collect(),
                content_type: "text/plain".into(),
                body: message.body.clone(),
            })
            .await
            .map_err(|e| format!("the MESSAGE was not answered: {e}"))?;
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(format!("the MESSAGE was refused: {code}"))
        }
    }

    async fn recv(&self) -> Option<Message> {
        loop {
            let m = self.link.recv().await?;
            if !m.is_app() {
                log::debug!("dpma: ignored a MESSAGE from {}", m.from_uri);
                continue;
            }
            return Some(Message {
                headers: m
                    .headers
                    .into_iter()
                    .map(|(k, v)| (k, v.into_bytes()))
                    .collect(),
                body: m.body,
            });
        }
    }
}

/// The DPMA MESSAGEs of `link`, sent from the user `mac`.
pub fn transport<L: MessageLink>(link: L, mac: &str) -> SipTransport<L> {
    SipTransport {
        link,
        mac: mac.to_ascii_lowercase().replace([':', '-'], ""),
    }
}
