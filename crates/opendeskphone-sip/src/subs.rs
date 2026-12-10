//! Event subscriptions on the stack's client subscription dialogs
//! (presence for watched contacts, message waiting), their NOTIFY bodies,
//! and PUBLISH of our own presence.

use crate::bodies;
use crate::core::{Core, Ev, Sub, SubKind, Timer};
use crate::util::{self, NameAddr};
use crate::{AccountId, UaEvent};
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;
use rsipstack::dialog::DialogId;
use rsipstack::dialog::dialog::{Dialog, DialogState, TransactionHandle};
use rsipstack::sip::prelude::HeadersExt;
use rsipstack::sip::{Header, Method, Request, Response};
use rsipstack::transaction::transaction::Transaction;

/// What a presence SUBSCRIBE accepts and the expiry it asks for, both as
/// stock's `core` sends them.  Asterisk answers this `Accept` with PIDF.
const PRESENCE_ACCEPT: &str = "application/pidf+xml, application/xpidf+xml";
const PRESENCE_EXPIRES_SECS: u32 = 600;

impl Core {
    pub fn watch_uri(&self, acct: AccountId, subscribe: &str) -> Option<String> {
        if subscribe.is_empty() {
            return None;
        }
        if subscribe.starts_with("sip:") || subscribe.starts_with("sips:") {
            return Some(subscribe.to_string());
        }
        Some(Core::host_uri(self.acct(acct)?, Some(subscribe)))
    }

    /// PUBLISH of our own presence on every registered account.
    pub fn publish_presence(&mut self, body: &dyn Fn(&str) -> String) {
        for a in self.accts.iter().filter(|a| a.registered) {
            let aor = Core::host_uri(a, Some(&a.cfg.user));
            let Ok((dest, t)) = self.request_dest(a, &aor) else {
                continue;
            };
            let entity = format!("sip:{}@{}", a.cfg.user, a.cfg.host(a.alt).server);
            let req = self.make_request(
                Method::Publish,
                &aor,
                &aor,
                &util::token(10),
                &aor,
                None,
                &format!("{}@opendeskphone", util::token(20)),
                1,
                t,
                None,
                vec![
                    Header::Event("presence".to_string().into()),
                    Header::Expires(3600.into()),
                    Header::ContentType("application/pidf+xml".to_string().into()),
                ],
                body(&entity).into_bytes(),
            );
            self.fire(req, dest, a, "PUBLISH");
        }
    }

    // ----------------------------------------------------- subscriptions

    fn drop_sub_dialog(&self, s: &Sub) {
        self.layer.remove_dialog(&DialogId {
            call_id: s.call_id.clone(),
            local_tag: s.local_tag.clone(),
            remote_tag: s.remote_tag.clone(),
        });
    }

    pub(crate) fn drop_subs(&mut self, acct: AccountId) {
        // Subscriptions simply stop being refreshed; the server expires
        // them.
        for s in self.subs.iter().filter(|s| s.acct == acct) {
            self.drop_sub_dialog(s);
        }
        self.subs.retain(|s| s.acct != acct);
        self.emit(UaEvent::WatchesDropped { account: acct });
    }

    /// Creates and starts the subscriptions of an account.
    pub fn start_subs(&mut self, acct: AccountId) {
        if self.subs.iter().any(|s| s.acct == acct) {
            return;
        }
        let Some(a) = self.acct(acct) else { return };
        let mut wanted: Vec<(SubKind, String)> = Vec::new();
        if a.cfg.mwi_subscribe && a.cfg.register {
            let uri = if a.cfg.mwi_uri.is_empty() {
                Core::host_uri(a, Some(&a.cfg.user))
            } else {
                a.cfg.mwi_uri.clone()
            };
            wanted.push((SubKind::Mwi, uri));
        }
        let mut seen = BTreeSet::new();
        for b in self
            .cfg
            .watch
            .iter()
            .filter(|b| b.account == acct && seen.insert(b.id.clone()))
        {
            if let Some(uri) = self.watch_uri(acct, &b.target) {
                wanted.push((SubKind::Blf(b.id.clone()), uri));
            }
        }
        for (kind, uri) in wanted {
            self.next_sub += 1;
            let id = self.next_sub;
            self.subs.push(Sub {
                id,
                kind,
                acct,
                uri,
                call_id: String::new(),
                local_tag: String::new(),
                remote_tag: String::new(),
                dialog: None,
                generation: 0,
            });
            self.subscribe(id);
        }
    }

    /// Puts a client subscription dialog for `sub` into the layer.  The
    /// layer's subscription dialog models an established dialog only: it
    /// never learns the notifier's tag from the 200 or the first NOTIFY.
    /// So the dialog is seeded without a tag for the initial SUBSCRIBE and
    /// seeded again, with the tag, as soon as it is known.
    fn seed_sub(
        &mut self,
        id: u32,
        remote_tag: &str,
        target: Option<String>,
        cseq: u32,
    ) -> Result<(), String> {
        let Some(s) = self.subs.iter().find(|s| s.id == id) else {
            return Err("no such subscription".into());
        };
        let a = self.acct(s.acct).ok_or("no such account")?;
        let aor = Core::host_uri(a, Some(&a.cfg.user));
        let target = target.unwrap_or_else(|| s.uri.clone());
        let transport = self
            .request_dest(a, &target)
            .map(|d| d.1)
            .unwrap_or(a.cfg.host(a.alt).transport);
        let contact = self.account_contact(a);
        let seed = self.make_request(
            Method::Subscribe,
            &target,
            &aor,
            &s.local_tag,
            &s.uri,
            (!remote_tag.is_empty()).then_some(remote_tag),
            &s.call_id,
            cseq,
            transport,
            None,
            Vec::new(),
            Vec::new(),
        )?;
        self.drop_sub_dialog(s);
        let dialog = self
            .layer
            .get_or_create_client_subscription(
                s.call_id.clone(),
                s.local_tag.clone(),
                remote_tag.to_string(),
                seed,
                self.dialog_tx.clone(),
                Some(Core::credential(a)),
                Some(contact),
            )
            .map_err(|e| e.to_string())?;
        let s = self
            .subs
            .iter_mut()
            .find(|s| s.id == id)
            .expect("found above");
        s.remote_tag = remote_tag.to_string();
        s.dialog = Some(dialog);
        Ok(())
    }

    /// Sends the initial SUBSCRIBE or a refresh.
    pub fn subscribe(&mut self, id: u32) {
        let mwi_expires = self.cfg.subscribe_expires_secs;
        let Some(s) = self.subs.iter_mut().find(|s| s.id == id) else {
            return;
        };
        s.generation += 1;
        let generation = s.generation;
        if s.dialog.is_none() {
            s.call_id = format!("{}@opendeskphone", util::token(20));
            s.local_tag = util::token(10);
            s.remote_tag.clear();
            if let Err(e) = self.seed_sub(id, "", None, 0) {
                log::warn!("sip: SUBSCRIBE: {e}");
                return self.after(
                    Duration::from_secs(60),
                    Timer::Subscribe {
                        sub: id,
                        generation,
                    },
                );
            }
        }
        let Some(s) = self.subs.iter().find(|s| s.id == id) else {
            return;
        };
        let (event, accept, expires) = match s.kind {
            SubKind::Blf(_) => ("presence", PRESENCE_ACCEPT, PRESENCE_EXPIRES_SECS),
            SubKind::Mwi => (
                "message-summary",
                "application/simple-message-summary",
                mwi_expires,
            ),
        };
        let headers = vec![
            Header::Event(event.to_string().into()),
            Header::Accept(accept.to_string().into()),
            Header::Expires(expires.into()),
        ];
        let (dialog, post) = (s.dialog.clone().expect("seeded above"), self.mail.clone());
        self.mail.spawn(async move {
            let result = dialog
                .subscribe(Some(headers), None)
                .await
                .map_err(|e| e.to_string());
            post.post(Ev::Subscribed {
                sub: id,
                generation,
                result,
            });
        });
    }

    fn mark_subscribed(&self, kind: &SubKind, on: bool) {
        if let SubKind::Blf(entry) = kind {
            self.emit(UaEvent::Watching {
                id: entry.clone(),
                subscribed: on,
            });
        }
    }

    pub fn on_subscribed(
        &mut self,
        id: u32,
        generation: u64,
        result: Result<Option<Response>, String>,
    ) {
        let Some(s) = self.subs.iter().find(|s| s.id == id) else {
            return;
        };
        if s.generation != generation {
            return;
        }
        let expires_default = match s.kind {
            SubKind::Blf(_) => PRESENCE_EXPIRES_SECS,
            SubKind::Mwi => self.cfg.subscribe_expires_secs,
        };
        let resp = match result {
            Ok(Some(r)) => Some(r),
            Ok(None) => None,
            Err(e) => {
                log::debug!("sip: SUBSCRIBE failed: {e}");
                None
            }
        };
        let code = resp.as_ref().map(|r| r.status_code.code()).unwrap_or(408);
        if (200..300).contains(&code) {
            let resp = resp.expect("a 2xx is a response");
            // The first 2xx (unless a NOTIFY got here first) tells us the
            // notifier's tag and Contact: make the dialog a real one.
            if s.remote_tag.is_empty() {
                let tag = util::header(&resp.headers, "To")
                    .and_then(|t| NameAddr::parse(t).tag().map(str::to_string));
                let contact =
                    util::header(&resp.headers, "Contact").map(|c| NameAddr::parse(c).uri);
                let cseq = resp
                    .cseq_header()
                    .ok()
                    .and_then(|c| c.seq().ok())
                    .unwrap_or(2);
                if let Some(tag) = tag {
                    if let Err(e) = self.seed_sub(id, &tag, contact, cseq) {
                        log::warn!("sip: subscription: {e}");
                    }
                }
            }
            let granted = util::header(&resp.headers, "Expires")
                .and_then(|e| e.trim().parse::<u32>().ok())
                .unwrap_or(expires_default)
                .max(30);
            if let Some(s) = self.subs.iter().find(|s| s.id == id) {
                self.mark_subscribed(&s.kind, true);
            }
            self.after(
                Duration::from_secs(granted as u64 * 4 / 5),
                Timer::Subscribe {
                    sub: id,
                    generation,
                },
            );
        } else {
            // 481: the server lost the dialog; anything else: try again
            // later.  Either way with a new dialog.
            self.drop_sub_dialog(s);
            self.mark_subscribed(&s.kind, false);
            if let Some(s) = self.subs.iter_mut().find(|s| s.id == id) {
                s.dialog = None;
            }
            let delay = if code == 481 { 1 } else { 60 };
            self.after(
                Duration::from_secs(delay),
                Timer::Subscribe {
                    sub: id,
                    generation,
                },
            );
        }
    }

    pub fn on_subscribe_timer(&mut self, id: u32, generation: u64) {
        if self
            .subs
            .iter()
            .any(|s| s.id == id && s.generation == generation)
        {
            self.subscribe(id);
        }
    }

    /// A NOTIFY on one of our subscription dialogs.
    pub fn on_sub_notify(&mut self, idx: usize, req: Request, handle: TransactionHandle) {
        self.respond(handle, 200, Vec::new(), None);
        let body = String::from_utf8_lossy(&req.body).into_owned();
        let state = util::header(&req.headers, "Subscription-State")
            .unwrap_or("")
            .to_ascii_lowercase();
        let terminated = state.starts_with("terminated");
        let (id, acct) = (self.subs[idx].id, self.subs[idx].acct);
        match &self.subs[idx].kind {
            SubKind::Blf(entry) => self.emit(UaEvent::Presence {
                id: entry.clone(),
                body,
                terminated,
            }),
            SubKind::Mwi => self.apply_mwi(acct, &body),
        }
        if terminated {
            self.drop_sub_dialog(&self.subs[idx]);
            let s = &mut self.subs[idx];
            s.dialog = None;
            s.generation += 1;
            let generation = s.generation;
            let delay = if state.contains("reason=rejected") || state.contains("reason=noresource")
            {
                300
            } else {
                5
            };
            self.after(
                Duration::from_secs(delay),
                Timer::Subscribe {
                    sub: id,
                    generation,
                },
            );
        }
    }

    pub(crate) fn apply_mwi(&mut self, acct: AccountId, body: &str) {
        self.emit(UaEvent::Mwi {
            account: acct,
            summary: bodies::parse_message_summary(body),
        });
    }

    /// Takes a stray NOTIFY that is the first of a subscription whose tag
    /// we did not know yet; returns the others.
    pub(crate) fn notify_pending_sub(&mut self, tx: Transaction) -> Option<Transaction> {
        let req = &tx.original;
        let call_id = util::header(&req.headers, "Call-ID").unwrap_or("");
        let from = NameAddr::parse(util::header(&req.headers, "From").unwrap_or(""));
        let pending = self
            .subs
            .iter()
            .find(|s| s.call_id == call_id && s.remote_tag.is_empty())
            .map(|s| s.id);
        if let (Some(id), Some(tag)) = (pending, from.tag()) {
            let contact = util::header(&req.headers, "Contact").map(|c| NameAddr::parse(c).uri);
            // Our SUBSCRIBE may have been re-sent with credentials, so the
            // next CSeq must clear both attempts.
            if self.seed_sub(id, tag, contact, 8).is_ok() {
                if let Some(d) = self
                    .subs
                    .iter()
                    .find(|s| s.id == id)
                    .and_then(|s| s.dialog.clone())
                {
                    self.dispatch(Dialog::ClientSubscription(d), tx);
                    return None;
                }
            }
        }
        Some(tx)
    }

    /// Dialog events that are not about a call: our subscriptions.  Returns
    /// the ones that belong to none.
    pub(crate) fn on_sub_dialog(&mut self, state: DialogState) -> Option<DialogState> {
        let did = state.id().clone();
        let Some(idx) = self.subs.iter().position(|s| s.call_id == did.call_id) else {
            return Some(state);
        };
        match state {
            DialogState::Notify(_, req, handle) => self.on_sub_notify(idx, req, handle),
            DialogState::Message(_, _, handle) | DialogState::Refer(_, _, handle) => {
                self.respond(handle, 405, Vec::new(), None)
            }
            _ => {}
        }
        None
    }
}
