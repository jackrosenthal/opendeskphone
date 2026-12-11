//! End to end over real SIP on loopback: the DPMA client on one
//! `opendeskphone-sip` endpoint, the in-process DPMA server behind another.
#![cfg(feature = "sip")]

mod common;

use common::{FakeNet, FakeServer, MemSink, wait};
use opendeskphone_dpma::{DpmaConfig, Message};
use opendeskphone_sip::{NullMedia, OutMessage, SipConfig};
use opendeskphone_state::{Model, ProvisionPhase, Provisioning, Store};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};

async fn endpoint() -> (Store, opendeskphone_sip::SipHandle) {
    let store = Store::new(Model::D60);
    let mut cfg = SipConfig::new(Model::D60, IpAddr::V4(Ipv4Addr::LOCALHOST));
    cfg.local_port = 0;
    let handle = opendeskphone_sip::start(store.clone(), cfg, Arc::new(NullMedia::default()), None)
        .await
        .unwrap();
    (store, handle)
}

#[tokio::test(flavor = "current_thread")]
async fn provision_over_sip_messages() {
    // The server: every DPMA MESSAGE goes through the fake server, and its
    // replies go back to the Contact of the request.
    let mut fake = FakeServer::new();
    fake.token_reqs = "mac".into();
    fake.userlist_reqs = "disabled".into();
    // Big enough that the ConfigResponse needs several MESSAGEs.
    let mut config = dpma_proto::config::PhoneConfig::default();
    config
        .config
        .get_or_insert_default()
        .access
        .get_or_insert_default()
        .ssh_keys = dpma_proto::config::SshKeys {
        items: (0..120)
            .map(|i| dpma_proto::config::SshKey {
                key: Some(format!("ssh-ed25519 {} filler{i}", "x".repeat(40))),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
    .into();
    fake.config = config.clone();
    let fake = Arc::new(Mutex::new(fake));
    let (_server_store, server_sip) = endpoint().await;
    let mut inbox = server_sip.messages();
    {
        let (fake, sip) = (fake.clone(), server_sip.clone());
        tokio::spawn(async move {
            while let Some(m) = inbox.recv().await {
                let message = Message {
                    headers: m
                        .headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone().into_bytes()))
                        .collect(),
                    body: m.body.clone(),
                };
                let out = fake.lock().unwrap().handle(message);
                for o in out {
                    let reply = OutMessage {
                        account: None,
                        to: m.contact_uri.clone(),
                        from_user: Some("proxy".into()),
                        headers: o
                            .headers
                            .iter()
                            .map(|(k, v)| (k.clone(), String::from_utf8_lossy(v).into_owned()))
                            .collect(),
                        content_type: "text/plain".into(),
                        body: o.body.clone(),
                    };
                    sip.send_message(reply).await.expect("reply delivered");
                }
            }
        });
    }

    // The phone.
    let (store, phone_sip) = endpoint().await;
    let mac = "000fd3aabbcc";
    let transport = opendeskphone_dpma::sip::transport(phone_sip.message_link(), mac);
    let sink = Arc::new(MemSink::default());
    let dpma = opendeskphone_dpma::start(
        store.clone(),
        DpmaConfig::new(mac, "Digium D60 3_0_0"),
        transport,
        sink.clone(),
        FakeNet::default(),
        None::<opendeskphone_dpma::firmware::NoInstaller>,
    );
    // DHCP option 66 names the server, and the user picks it.
    let server_uri = format!("sip:proxy@127.0.0.1:{}", server_sip.local_port());
    dpma.network(true, Some(server_uri.clone()), Vec::new());
    store
        .send(opendeskphone_state::Command::StartProvisioning {
            server: Some(server_uri),
        })
        .await
        .unwrap();
    wait("provisioned over SIP", || {
        (store.get::<Provisioning>().phase == ProvisionPhase::Provisioned).then_some(())
    })
    .await;
    assert_eq!(sink.applied.lock().unwrap()[0], config);
    assert_eq!(
        fake.lock().unwrap().log,
        ["Handshake", "TokenRequest", "ConfigRequest"]
    );
    assert_eq!(dpma.file("ringtone1").await.unwrap(), b"RIFFdata");
}
