//! The download client against a local HTTP server: streaming, redirects,
//! statuses, and bodies that end early; and against an HTTPS server: the
//! certificate check.

#[cfg(feature = "https")]
#[path = "common/https.rs"]
mod https;

use embedded_io_async::Read;
use opendeskphone_dpma::fetch::{self, FetchError, ReadAll, Receiver, TokioNet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// Serves a few fixed paths; records each request's path and User-Agent.
type Log = Arc<Mutex<Vec<(String, String)>>>;

fn server(body: Vec<u8>) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut ua = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("User-Agent: ") {
                    ua = v.trim().to_string();
                }
            }
            seen.lock().unwrap().push((path.clone(), ua));
            let head = |status: &str, extra: &str, len: usize| {
                format!(
                    "HTTP/1.1 {status}\r\n{extra}Content-Length: {len}\r\nConnection: close\r\n\r\n"
                )
            };
            // The client may hang up early (the header peek): ignore write errors.
            let _ = match path.as_str() {
                "/fw.eff" => stream
                    .write_all(head("200 OK", "", body.len()).as_bytes())
                    .and_then(|_| stream.write_all(&body)),
                "/moved" => {
                    stream.write_all(head("302 Found", "Location: /fw.eff\r\n", 0).as_bytes())
                }
                "/busy" => stream.write_all(head("503 Service Unavailable", "", 0).as_bytes()),
                "/short" => stream
                    .write_all(head("200 OK", "", body.len()).as_bytes())
                    .and_then(|_| stream.write_all(&body[..body.len() / 2])),
                "/chunked" => {
                    let mut out = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
                    for chunk in body.chunks(1000) {
                        out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                        out.extend_from_slice(chunk);
                        out.extend_from_slice(b"\r\n");
                    }
                    out.extend_from_slice(b"0\r\n\r\n");
                    stream.write_all(&out)
                }
                _ => stream.write_all(head("404 Not Found", "", 0).as_bytes()),
            };
        }
    });
    (port, log)
}

/// Reads the first so many bytes and stops.
struct Head(usize);

impl Receiver for Head {
    type Output = Vec<u8>;
    async fn receive<R: Read>(self, body: &mut R) -> Vec<u8> {
        let mut out = vec![0; self.0];
        body.read_exact(&mut out).await.unwrap();
        out
    }
}

const ALL: usize = 1 << 20;

async fn get(net: &TokioNet, url: &str) -> Result<Vec<u8>, String> {
    fetch::get(net, url, "x", ReadAll(ALL))
        .await
        .map_err(|e| e.message)?
}

#[tokio::test(flavor = "current_thread")]
async fn streams_redirects_and_reports_failures() {
    let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    let (port, log) = server(body.clone());
    let net = TokioNet::new();
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    let status = async |path: &str| -> Option<u16> {
        let e: FetchError = fetch::get(&net, &url(path), "x", ReadAll(ALL))
            .await
            .err()
            .unwrap();
        e.status
    };

    let got = fetch::get(&net, &url("/fw.eff"), "Digium-D60/3_0_0", ReadAll(ALL)).await;
    assert_eq!(got.unwrap().unwrap(), body);
    assert_eq!(
        log.lock().unwrap()[0],
        ("/fw.eff".to_string(), "Digium-D60/3_0_0".to_string())
    );
    // curl -L: redirects are followed.
    assert_eq!(get(&net, &url("/moved")).await.unwrap(), body);
    assert_eq!(get(&net, &url("/chunked")).await.unwrap(), body);
    // Statuses come back as errors, with the code for the 503 retry.
    assert_eq!(status("/busy").await, Some(503));
    assert_eq!(status("/nothing").await, Some(404));
    // A body shorter than announced is an error, never a short image.
    assert!(
        get(&net, &url("/short")).await.is_err(),
        "a truncated download must not look complete"
    );
    // Reading only the start is clean, and the server keeps serving
    // afterwards.
    let head = fetch::get(&net, &url("/fw.eff"), "x", Head(700)).await;
    assert_eq!(head.unwrap(), &body[..700]);
    assert_eq!(get(&net, &url("/fw.eff")).await.unwrap(), body);
    // Unsupported schemes and dead servers are plain errors.
    assert!(get(&net, "ftp://127.0.0.1/fw.eff").await.is_err());
    assert!(get(&net, "http://127.0.0.1:1/fw.eff").await.is_err());
}

#[cfg(feature = "https")]
#[tokio::test(flavor = "current_thread")]
async fn https_servers_are_checked_as_the_trust_policy_says() {
    use opendeskphone_dpma::fetch::Trust;
    const CA: &[u8] = include_bytes!("../../opendeskphone-sip/tests/data/test-ca.pem");
    const OTHER_CA: &[u8] = include_bytes!("../../opendeskphone-sip/tests/data/wild-ca.pem");
    let port = https::https_server(b"ok".to_vec());
    let list = async |net: &TokioNet, host: &str| {
        get(net, &format!("https://{host}:{port}/list.xml")).await
    };
    // Every name resolves to the server.
    let with = |trust: Trust| {
        TokioNet::with_lookup(Box::new(|_, port| Ok(([127, 0, 0, 1], port).into())))
            .with_trust(Box::new(move || trust.clone()))
    };
    // No policy, and a policy that says so: any certificate.
    assert_eq!(list(&TokioNet::new(), "127.0.0.1").await.unwrap(), b"ok");
    assert_eq!(list(&with(Trust::Any), "127.0.0.1").await.unwrap(), b"ok");

    // Checked: the issuer must be among the roots.  The roots are a bundle
    // as the phone builds it: other authorities, text between the blocks,
    // and the issuer twice.
    let mut bundle = b"# base bundle\n\nSome other CA\n".to_vec();
    bundle.extend_from_slice(OTHER_CA);
    bundle.extend_from_slice(b"\nOpen Desk Phone test CA\n");
    bundle.extend_from_slice(CA);
    bundle.extend_from_slice(b"\n");
    bundle.extend_from_slice(CA);
    assert_eq!(
        list(&with(Trust::Roots(bundle.clone())), "127.0.0.1")
            .await
            .unwrap(),
        b"ok"
    );
    let e = list(&with(Trust::Roots(OTHER_CA.to_vec())), "127.0.0.1")
        .await
        .unwrap_err();
    assert!(
        e.contains("TLS handshake with 127.0.0.1 failed") && e.contains("UnknownIssuer"),
        "{e}"
    );
    // The name must match as well.
    assert_eq!(
        list(&with(Trust::Roots(bundle.clone())), "pbx.test")
            .await
            .unwrap(),
        b"ok"
    );
    let e = list(&with(Trust::Roots(bundle)), "other.test")
        .await
        .unwrap_err();
    assert!(e.contains("not valid for name"), "{e}");
    // Checking without roots refuses every server.
    let e = list(&with(Trust::Roots(Vec::new())), "127.0.0.1")
        .await
        .unwrap_err();
    assert!(e.contains("no trusted roots"), "{e}");
}
