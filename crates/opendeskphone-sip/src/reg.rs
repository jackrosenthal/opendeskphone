//! Accounts: registration (the stack's `Registration`, with our failover
//! between the primary and alternate host around it), keepalives,
//! unsolicited NOTIFY, and out-of-dialog MESSAGE.

use crate::config::{AccountConfig, UaConfig};
use crate::core::{Acct, Core, Ev, RegOutcome, Reply, Timer, sip_transport, transport_param};
use crate::util::{self, NameAddr, SipUri};
use crate::{AccountId, IncomingMessage, OutMessage, Transport, UaEvent};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;
use rsipstack::dialog::registration::Registration;
use rsipstack::sip::{Header, Method, Request};
use rsipstack::transaction::transaction::Transaction;
use rsipstack::transport::{PlatformTlsConnection, SipAddr, SipConnection};

const ALLOW: &str = "INVITE, ACK, CANCEL, BYE, OPTIONS, NOTIFY, REFER, MESSAGE, INFO, UPDATE";

impl Core {
    pub fn allow() -> Header {
        Header::Allow(ALLOW.to_string().into())
    }

    fn new_registration(&self, cfg: &AccountConfig, alt: bool) -> Registration {
        let (auth_user, password) = cfg.credentials(alt);
        let cred = rsipstack::dialog::authenticate::Credential {
            username: cfg.user.clone(),
            password,
            realm: None,
            auth_username: Some(auth_user),
        };
        let mut reg = Registration::new(self.inner.clone(), Some(cred));
        reg.allow = Some(ALLOW.to_string().into());
        // Over UDP the stack writes the Contact itself, from the address
        // the registrar sees.  Over a stream it leaves out the transport
        // parameter, so the Contact is given (the stack still rewrites
        // its host once it learns the public address).
        let transport = cfg.host(alt).transport;
        if transport != Transport::Udp {
            reg.contact = Some(rsipstack::sip::typed::Contact {
                display_name: None,
                uri: self.contact_uri(&cfg.user, None, transport),
                params: vec![],
            });
        }
        reg
    }

    fn new_acct(&self, cfg: AccountConfig) -> Acct {
        let reg = Arc::new(embassy_sync::mutex::Mutex::new(
            self.new_registration(&cfg, false),
        ));
        Acct {
            cfg,
            alt: false,
            generation: 0,
            fails: 0,
            registered: false,
            reg,
            public: None,
            flow: None,
            served_by_alt: None,
        }
    }

    /// Applies a configuration: accounts that changed are unregistered and
    /// set up again; subscriptions are rebuilt.
    pub fn configure(&mut self, cfg: UaConfig) {
        let old = core::mem::replace(&mut self.cfg, cfg);
        // A new address changes every Contact: register again.
        let moved = (old.local_ip, old.lent_ports) != (self.cfg.local_ip, self.cfg.lent_ports);
        let switched = old.udp != self.cfg.udp;
        if self.keepalive == 0 || old.stream_keepalive_secs != self.cfg.stream_keepalive_secs {
            self.keepalive += 1;
            self.arm_stream_keepalive();
        }
        let wanted = self.cfg.accounts.clone();
        let mut keep = Vec::new();
        for a in core::mem::take(&mut self.accts) {
            if wanted.contains(&a.cfg) && moved {
                // What the old network's registrar saw is gone with it.
                keep.push(Acct {
                    generation: a.generation,
                    served_by_alt: a.served_by_alt,
                    ..self.new_acct(a.cfg)
                });
            } else if wanted.contains(&a.cfg) {
                keep.push(a);
            } else {
                if a.registered {
                    self.send_register(&a, true);
                }
                self.drop_subs(a.cfg.id);
            }
        }
        self.accts = keep;
        let mut fresh = Vec::new();
        for w in wanted {
            if self.acct(w.id).is_none() {
                fresh.push(w.id);
                let a = self.new_acct(w);
                self.accts.push(a);
            }
        }
        self.accts.sort_by_key(|a| a.cfg.id);
        // Subscriptions restart with the configuration.
        let ids: Vec<AccountId> = self.accts.iter().map(|a| a.cfg.id).collect();
        for id in &ids {
            self.drop_subs(*id);
        }
        for id in ids {
            if fresh.contains(&id) || moved || switched {
                self.start_registration(id);
            } else if self
                .acct(id)
                .is_some_and(|a| a.registered || !a.cfg.register)
            {
                self.start_subs(id);
            }
        }
        self.ensure_listeners();
        self.resolve_servers();
        if moved {
            self.follow_calls();
        }
    }

    /// Starts accepting connections over TCP and TLS once an account uses
    /// that transport (stock listens on both by default).  The PBX normally
    /// reuses the connection we opened to register; the listeners take
    /// over when that connection has gone away.
    fn ensure_listeners(&mut self) {
        let uses = |t: Transport| {
            self.accts.iter().any(|a| {
                a.cfg.primary.transport == t
                    || a.cfg.alternate.as_ref().is_some_and(|h| h.transport == t)
            })
        };
        let any: core::net::IpAddr = match self.cfg.local_ip {
            ip if ip.is_loopback() => ip,
            core::net::IpAddr::V4(_) => core::net::Ipv4Addr::UNSPECIFIED.into(),
            core::net::IpAddr::V6(_) => core::net::Ipv6Addr::UNSPECIFIED.into(),
        };
        for (t, listening, port) in [
            (Transport::Tcp, self.tcp_listening, self.cfg.tcp_port),
            (Transport::Tls, self.tls_listening, self.cfg.tls_port),
        ] {
            let (None, Some(port), true) = (listening, port, uses(t)) else {
                continue;
            };
            let (bind, external) = (
                core::net::SocketAddr::new(any, port),
                core::net::SocketAddr::new(self.cfg.local_ip, port),
            );
            let job = self
                .transports
                .listen(&self.inner, t, bind, external, &self.cfg.tls);
            if let Some(job) = job {
                self.mail.spawn(job);
                match t {
                    Transport::Tcp => self.tcp_listening = Some(port),
                    _ => self.tls_listening = Some(port),
                }
            }
        }
    }

    /// Starts (or restarts) the registration cycle of an account.
    pub fn start_registration(&mut self, id: AccountId) {
        let Some(a) = self.acct_mut(id) else { return };
        a.generation += 1;
        if !a.cfg.register || a.cfg.host(a.alt).server.is_empty() {
            // Nothing to register; subscriptions can still run.
            self.start_subs(id);
            return;
        }
        self.register_now(id);
    }

    fn register_now(&mut self, id: AccountId) {
        // The Contact needs an address; moving to one registers again.
        if self.cfg.local_ip.is_unspecified() {
            return;
        }
        let Some(a) = self.acct(id) else { return };
        if !a.registered {
            self.emit(UaEvent::Registering { account: id });
        }
        if let Some(a) = self.acct(id) {
            self.send_register(a, false);
        }
    }

    /// One REGISTER (or un-REGISTER) through the stack's `Registration`;
    /// the outcome comes back as [`Ev::Registered`].
    fn send_register(&self, a: &Acct, unregister: bool) {
        let h = a.cfg.host(a.alt);
        let expires = if unregister { 0 } else { h.expires_secs };
        let server = match crate::core::uri(&Core::host_uri(a, None)) {
            Ok(u) => u,
            Err(e) => return log::warn!("sip: account {}: {e}", a.cfg.user),
        };
        let (reg, post, resolver) = (a.reg.clone(), self.mail.clone(), self.resolver.clone());
        let (acct, generation) = (a.cfg.id, a.generation);
        let (proxy, transport) = (a.cfg.outbound_proxy.clone(), h.transport);
        let (inner, streams, transports, host, port) = (
            self.inner.clone(),
            self.streams.clone(),
            self.transports.clone(),
            h.server.clone(),
            h.effective_port(),
        );
        self.mail.spawn(async move {
            let mut reg = reg.lock().await;
            // The next hop with its port: the stack dials a TCP or TLS
            // target that has none on 5060.
            let default = if transport == Transport::Tls {
                5061
            } else {
                5060
            };
            let (host, port) = match SipUri::parse(&format!("sip:{proxy}")) {
                Some(u) if !proxy.is_empty() => (u.host, u.port.unwrap_or(default)),
                _ => (host, port),
            };
            reg.outbound_proxy = resolver.resolve(&host, port, transport).await.ok();
            let flow = reg
                .outbound_proxy
                .filter(|_| transport != Transport::Udp)
                .map(|addr| SipAddr {
                    r#type: Some(sip_transport(transport)),
                    addr: addr.into(),
                });
            // The connection is opened here: over TCP, so the transport can
            // mark it; over TLS, to check the name of the next hop rather
            // than its address.
            if let (Some(addr), Some(flow)) = (reg.outbound_proxy, &flow) {
                let key = flow.to_string();
                if !streams.lock(|s| s.borrow().ours.contains(&key)) {
                    let conn = match transport {
                        // The stack cancels the token when the connection
                        // closes, so dialogs stop sending on it.
                        Transport::Tls => {
                            let token = rsipstack::platform::CancellationToken::new();
                            PlatformTlsConnection::connect(flow, Some(&host), Some(token))
                                .await
                                .map_err(|e| log::warn!("sip: {host}: {e}"))
                                .ok()
                                .map(SipConnection::TlsPlatform)
                        }
                        _ => transports.dial(addr).await,
                    };
                    if let Some(conn) = conn {
                        inner.transport_layer.add_connection(conn);
                        streams.lock(|s| s.borrow_mut().ours.insert(key));
                    }
                }
            }
            let outcome = match reg.register(server, Some(expires)).await {
                Ok(resp) => RegOutcome {
                    code: resp.status_code.code(),
                    reason: resp
                        .reason_phrase()
                        .map(str::to_string)
                        .unwrap_or_else(|| resp.status_code.to_string()),
                    granted: reg.expires(),
                    min_expires: util::header(&resp.headers, "Min-Expires")
                        .and_then(|m| m.trim().parse().ok()),
                    public: reg.discovered_public_address(),
                    flow,
                },
                Err(e) => RegOutcome {
                    code: 0,
                    reason: e.to_string(),
                    granted: 0,
                    min_expires: None,
                    public: None,
                    flow: None,
                },
            };
            if !unregister {
                post.post(Ev::Registered {
                    acct,
                    generation,
                    outcome,
                });
            }
        });
    }

    pub fn on_registered(&mut self, id: AccountId, generation: u64, o: RegOutcome) {
        let Some(a) = self.acct_mut(id) else { return };
        if a.generation != generation {
            return;
        }
        let h = a.cfg.host(a.alt).clone();
        if (200..300).contains(&o.code) {
            let was = a.registered;
            a.registered = true;
            a.fails = 0;
            a.public = o.public;
            a.flow = o.flow;
            let (alt, user, flow) = (a.alt, a.cfg.user.clone(), a.flow.clone());
            // Registered with the other host than last time: the server
            // changed under the apps (stock `digium.phone.server_change`).
            if a.served_by_alt
                .replace(alt)
                .is_some_and(|before| before != alt)
            {
                self.emit(UaEvent::ServerChanged {
                    account: id,
                    alternate: alt,
                });
            }
            let granted = o.granted.max(10);
            // Stock refreshes at half the lifetime.
            self.after(
                Duration::from_secs((granted / 2).max(5) as u64),
                Timer::Register {
                    acct: id,
                    generation,
                },
            );
            self.emit(UaEvent::Registered {
                account: id,
                alternate: alt,
                expires: granted,
            });
            if !was {
                log::info!("sip: account {user} registered with {}", h.server);
                self.start_subs(id);
                if self.cfg.udp_keepalive_secs > 0 && h.transport == Transport::Udp {
                    self.after(
                        Duration::from_secs(self.cfg.udp_keepalive_secs as u64),
                        Timer::Keepalive {
                            acct: id,
                            generation,
                        },
                    );
                }
            }
            // The connection may have closed already.
            if let Some(flow) = flow.filter(|f| self.flow_conn(f).is_none()) {
                self.on_flow_closed(&flow);
            }
            return;
        }
        // 423 Interval Too Brief: ask for what the registrar accepts.
        if let (423, Some(min)) = (o.code, o.min_expires) {
            if a.alt {
                if let Some(h) = a.cfg.alternate.as_mut() {
                    h.expires_secs = min;
                }
            } else {
                a.cfg.primary.expires_secs = min;
            }
            return self.register_now(id);
        }
        let was = a.registered;
        a.registered = false;
        a.fails += 1;
        let mut delay = h.retry_secs.max(1) as u64;
        let switch = a.cfg.alternate.is_some() && a.fails >= h.num_retries.max(1);
        let alternate = a.alt ^ switch;
        if switch {
            a.alt = !a.alt;
            a.fails = 0;
            delay = 1;
            log::warn!(
                "sip: account {}: {} failed ({} {}); switching to {}",
                a.cfg.user,
                h.server,
                o.code,
                o.reason,
                a.cfg.host(a.alt).server
            );
            let (cfg, alt) = (a.cfg.clone(), a.alt);
            // A different registrar is a different binding: new Call-ID.
            let fresh = Arc::new(embassy_sync::mutex::Mutex::new(
                self.new_registration(&cfg, alt),
            ));
            if let Some(a) = self.acct_mut(id) {
                a.reg = fresh;
            }
        } else {
            log::warn!(
                "sip: account {}: registration failed: {} {}",
                a.cfg.user,
                o.code,
                o.reason
            );
        }
        if was {
            self.drop_subs(id);
        }
        self.emit(UaEvent::RegistrationFailed {
            account: id,
            status: o.code,
            reason: o.reason,
            retry_secs: delay as u32,
            alternate,
        });
        self.after(
            Duration::from_secs(delay),
            Timer::Register {
                acct: id,
                generation,
            },
        );
    }

    pub fn on_register_timer(&mut self, id: AccountId, generation: u64) {
        let Some(a) = self.acct_mut(id) else { return };
        if a.generation != generation {
            return;
        }
        // On the alternate host, a refresh first offers the primary one
        // more chance: one failure there falls straight back.
        if a.registered && a.alt {
            a.alt = false;
            a.fails = a.cfg.primary.num_retries.max(1) - 1;
            let cfg = a.cfg.clone();
            let fresh = Arc::new(embassy_sync::mutex::Mutex::new(
                self.new_registration(&cfg, false),
            ));
            if let Some(a) = self.acct_mut(id) {
                a.reg = fresh;
            }
        }
        self.register_now(id);
    }

    /// Runs a request that belongs to no dialog and discards the answer.
    pub(crate) fn fire(
        &self,
        req: Result<Request, String>,
        dest: rsipstack::transport::SipAddr,
        a: &Acct,
        what: &'static str,
    ) {
        let (inner, cred) = (self.inner.clone(), Some(Core::credential(a)));
        match req {
            Ok(req) => {
                self.mail.spawn(async move {
                    if let Err(e) = Core::transact(inner, req, dest, cred).await {
                        log::debug!("sip: {what}: {e}");
                    }
                });
            }
            Err(e) => log::warn!("sip: {what}: {e}"),
        }
    }

    /// OPTIONS toward the registrar keeps a UDP NAT binding open.
    pub fn on_keepalive_timer(&mut self, id: AccountId, generation: u64) {
        let Some(a) = self.acct(id) else { return };
        if a.generation != generation || !a.registered || self.cfg.udp_keepalive_secs == 0 {
            return;
        }
        let target = Core::host_uri(a, None);
        let aor = Core::host_uri(a, Some(&a.cfg.user));
        if let Ok((dest, t)) = self.request_dest(a, &target) {
            let req = self.make_request(
                Method::Options,
                &target,
                &aor,
                &util::token(10),
                &aor,
                None,
                &format!("{}@opendeskphone", util::token(20)),
                1,
                t,
                None,
                vec![Header::Accept("application/sdp".to_string().into())],
                Vec::new(),
            );
            self.fire(req, dest, a, "keepalive");
        }
        self.after(
            Duration::from_secs(self.cfg.udp_keepalive_secs as u64),
            Timer::Keepalive {
                acct: id,
                generation,
            },
        );
    }

    fn arm_stream_keepalive(&self) {
        if self.cfg.stream_keepalive_secs > 0 {
            self.after(
                Duration::from_secs(self.cfg.stream_keepalive_secs as u64),
                Timer::StreamKeepalive {
                    generation: self.keepalive,
                },
            );
        }
    }

    /// A double CRLF on every open connection keeps it open (RFC 5626
    /// section 4.4.1): the registrations' for the servers to reach us, and
    /// those the servers opened for the calls on them.
    pub fn on_stream_keepalive(&mut self, generation: u64) {
        if generation != self.keepalive {
            return;
        }
        let open = self.streams.lock(|s| s.borrow().open.clone());
        for conn in open {
            self.mail
                .spawn(async move { crate::transport::ping(&conn).await });
        }
        self.arm_stream_keepalive();
    }

    fn flow_conn(&self, flow: &SipAddr) -> Option<SipConnection> {
        self.streams.lock(|s| {
            s.borrow()
                .open
                .iter()
                .find(|c| c.get_remote_addr() == Some(flow))
                .cloned()
        })
    }

    /// The server can no longer reach an account whose registration's
    /// connection closed: it registers again at once.
    pub fn on_flow_closed(&mut self, addr: &SipAddr) {
        let ids: Vec<AccountId> = self
            .accts
            .iter()
            .filter(|a| a.registered && a.flow.as_ref() == Some(addr))
            .map(|a| a.cfg.id)
            .collect();
        for id in ids {
            if let Some(a) = self.acct_mut(id) {
                log::info!(
                    "sip: account {}: the connection to {addr} closed",
                    a.cfg.user
                );
                a.registered = false;
                a.flow = None;
            }
            self.drop_subs(id);
            self.start_registration(id);
        }
    }

    /// Un-registers every account (shutdown).
    pub fn unregister_all(&mut self) {
        for a in self.accts.iter().filter(|a| a.registered) {
            self.send_register(a, true);
        }
        for a in self.accts.iter_mut() {
            a.registered = false;
            a.generation += 1;
        }
    }

    /// A NOTIFY that matched none of the layer's dialogs: the first NOTIFY
    /// of a subscription whose tag we did not know yet, or unsolicited MWI.
    pub fn on_stray_notify(&mut self, tx: Transaction) {
        #[cfg(feature = "subscriptions")]
        let Some(tx) = self.notify_pending_sub(tx) else {
            return;
        };
        let req = &tx.original;
        let event = util::header(&req.headers, "Event")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if event == "check-sync" {
            // Polycom-style "fetch your configuration again".
            self.emit(UaEvent::CheckSync);
            return self.reply(tx, 200, Vec::new());
        }
        if event == "message-summary" {
            #[cfg(feature = "subscriptions")]
            if let Some(acct) = self.account_for(req) {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                self.apply_mwi(acct, &body);
            }
            return self.reply(tx, 200, Vec::new());
        }
        self.reply(tx, 481, Vec::new());
    }

    // ----------------------------------------------------------- MESSAGE

    /// Sends an out-of-dialog MESSAGE; `reply` gets the final status.
    pub fn send_message(&mut self, msg: OutMessage, reply: Reply<Result<u16, String>>) {
        let acct = msg.account.and_then(|id| self.acct(id));
        let Some(to) = SipUri::parse(&msg.to) else {
            reply(Err(format!("bad destination {}", msg.to)));
            return;
        };
        let fallback = acct
            .map(|a| a.cfg.host(a.alt).transport)
            .unwrap_or(Transport::Udp);
        let transport = match to
            .param("transport")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("tcp") => Transport::Tcp,
            Some("tls") => Transport::Tls,
            Some("udp") => Transport::Udp,
            _ if to.secure => Transport::Tls,
            _ => fallback,
        };
        let port = to.port.unwrap_or(if transport == Transport::Tls {
            5061
        } else {
            5060
        });
        let from_user = msg
            .from_user
            .clone()
            .or_else(|| acct.map(|a| a.cfg.user.clone()))
            .unwrap_or_else(|| "phone".into());
        // Like stock, a MESSAGE that is not tied to an account is from the
        // phone's own address, which is also where replies go.
        let from_uri = match (acct, &msg.from_user) {
            (Some(a), None) => Core::host_uri(a, Some(&a.cfg.user)),
            _ => format!(
                "sip:{from_user}@{}{}",
                self.local_hostport(),
                transport_param(transport)
            ),
        };
        let contact = self.contact_uri(&from_user, acct.and_then(|a| a.public.clone()), transport);
        let mut headers: Vec<Header> = msg
            .headers
            .iter()
            .map(|(k, v)| Header::Other(k.clone(), v.clone()))
            .collect();
        let content_type = if msg.content_type.is_empty() {
            "text/plain".to_string()
        } else {
            msg.content_type.clone()
        };
        headers.push(Header::ContentType(content_type.into()));
        let built = Core::addr(&to.host, port, transport).and_then(|dest| {
            let req = self.make_request(
                Method::Message,
                &msg.to,
                &from_uri,
                &util::token(10),
                &msg.to,
                None,
                &format!("{}@opendeskphone", util::token(20)),
                1,
                transport,
                Some(contact),
                headers,
                msg.body,
            )?;
            Ok((req, dest))
        });
        let (req, dest) = match built {
            Ok(x) => x,
            Err(e) => {
                reply(Err(e));
                return;
            }
        };
        let (inner, cred) = (self.inner.clone(), acct.map(Core::credential));
        self.mail.spawn(async move {
            let result = Core::transact(inner, req, dest, cred)
                .await
                .map(|r| r.status_code.code());
            reply(result);
        });
    }

    /// An incoming MESSAGE, for the application.
    pub fn deliver_message(&mut self, req: &Request) {
        self.messages.push(IncomingMessage {
            account: self.account_for(req),
            from_uri: NameAddr::parse(util::header(&req.headers, "From").unwrap_or("")).uri,
            contact_uri: util::header(&req.headers, "Contact")
                .map(|c| NameAddr::parse(c).uri)
                .unwrap_or_default(),
            headers: util::header_pairs(&req.headers),
            content_type: util::header(&req.headers, "Content-Type")
                .unwrap_or("text/plain")
                .to_string(),
            body: req.body.clone(),
        });
    }
}

/// Without subscriptions, accounts have none to start or stop.
#[cfg(not(feature = "subscriptions"))]
impl Core {
    pub(crate) fn start_subs(&mut self, _: AccountId) {}
    pub(crate) fn drop_subs(&mut self, _: AccountId) {}
}
