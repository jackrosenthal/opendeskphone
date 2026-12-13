//! The migration of a D80 from the stock firmware to Open Desk Phone.
//!
//! The stock firmware only installs packages signed by Digium, and so does its recovery.  Open
//! Desk Phone's recovery does not check signatures, so the migration replaces the recovery, and
//! has it install the package:
//!
//! 1. [`Kit::upload`] uploads the kit to the phone's `upload_file.cgi`.  The kit is a shell script
//!    followed by the recovery image and the package, both taken from an Open Desk Phone image
//!    ([`Kit::build`]).
//! 2. The phone's `lan_port_mode` setting is set to [`LAN_PORT_MODE`], which runs the script.
//! 3. The script leaves the package in /cache, flashes the recovery image, and restarts the phone
//!    into the recovery, which installs the package.
//!
//! Nothing on the phone's /system is changed, so a phone whose installation fails starts the stock
//! firmware again, which restores the stock recovery.

use crate::{UPDATE_BINARY, sig, zip};
use eff::EffReader;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

/// The only model this migration handles: its stock firmware has the
/// command injection, and it has the recovery partition that the
/// migration overwrites.
pub const MODEL: &str = "D80";

/// The `lan_port_mode` value that runs an uploaded kit: `auto` for the
/// switch configuration, followed by the kit's script, which the stock
/// config daemon executes as root.
pub const LAN_PORT_MODE: &str = "auto;sh /data/digium/tmp/odp-migrate.sh";

/// The size of the recovery partition, which the recovery image must fit.
const RECOVERY_PARTITION_SIZE: usize = 8 << 20;

/// The block size of the kit's layout: the script is padded to one block
/// and the recovery image to whole blocks, so that the phone's `dd` can
/// take the file apart.
const BLOCK: usize = 4096;

/// The phone's web server upload endpoint.  `upload_file.cgi` saves each
/// upload under its client-supplied file name in `/data/digium/tmp/` (the
/// stock `TMPDIR`) with mode 0600; `dphonecored` can read the files there
/// because it runs as root.
const UPLOAD_PATH: &str = "/cgi-bin/upload_file.cgi";
const FILE_NAME: &str = "odp-migrate.sh";
const BOUNDARY: &str = "ODP-MIGRATE-BOUNDARY";

const HTTP_PORT: u16 = 80;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// The timeout for each read and write of an upload.  The phone answers
/// only after it has copied the whole file into place.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// How much of an upload is sent between progress reports.
const CHUNK: usize = 64 << 10;

/// Everything a migration needs, built from an Open Desk Phone image for
/// the D80.
#[derive(Debug)]
pub struct Kit {
    /// The file that [`LAN_PORT_MODE`] runs: the script, followed by the
    /// recovery image and the package.
    pub payload: Vec<u8>,
    /// The version the image installs (from its encrypted header).
    pub version: String,
}

impl Kit {
    /// Builds a kit from the bytes of an Open Desk Phone image for the
    /// D80, such as a firmware package's `.eff`.
    pub fn build(image: &[u8]) -> Result<Kit, String> {
        let mut eff = EffReader::new(image).map_err(|e| e.to_string())?;
        let header = eff.header().clone();
        if !header.model.trim().eq_ignore_ascii_case(MODEL) {
            return Err(format!(
                "the image is for a {}, not for a {MODEL}",
                header.model.trim()
            ));
        }
        // Only an Open Desk Phone image (version 3 and up) is installed
        // this way; the stock updater installs a stock image.
        if !major(header.version.trim()).is_some_and(|major| major >= 3) {
            return Err(format!(
                "{} is not an Open Desk Phone version",
                header.version
            ));
        }
        let mut signed = Vec::new();
        eff.read_to_end(&mut signed).map_err(|e| e.to_string())?;
        // The image consists of the package followed by its signature,
        // which only the stock updater would check.
        let (package, _) =
            sig::split_image(&signed).map_err(|e| format!("not a D80 image: {e}"))?;

        let len = package.len() as u64;
        let mut archive = zip::Archive::open(std::io::Cursor::new(package), len)?;
        if archive.entry(UPDATE_BINARY).is_none() {
            return Err(format!("the package has no {UPDATE_BINARY}"));
        }
        let mut recovery = archive.read(crate::RECOVERY_ENTRY, RECOVERY_PARTITION_SIZE)?;
        if recovery.get(..8) != Some(b"ANDROID!") {
            return Err("the package's recovery image is not a boot image".into());
        }
        // The file is the script in one block, the recovery image in whole
        // blocks, then the package up to the end of the file.
        recovery.resize(recovery.len().next_multiple_of(BLOCK), 0);
        let mut payload = script(recovery.len() / BLOCK);
        if payload.len() > BLOCK {
            return Err("the migration script does not fit its block".into());
        }
        payload.resize(BLOCK, b'\n');
        payload.extend_from_slice(&recovery);
        payload.extend_from_slice(package);

        Ok(Kit {
            payload,
            version: header.version,
        })
    }

    /// Uploads the kit to the web server of the phone at `ip`, where
    /// [`LAN_PORT_MODE`] runs it.  `progress` receives the bytes of the
    /// request sent so far and their total as the upload goes.  The phone
    /// answers after it has copied the whole kit into place, which can be
    /// a while after the last report.
    pub fn upload(&self, ip: IpAddr, progress: impl FnMut(usize, usize)) -> Result<(), String> {
        self.upload_to(SocketAddr::new(ip, HTTP_PORT), progress)
    }

    /// [`upload`](Kit::upload) to a web server on another port.
    pub fn upload_to(
        &self,
        addr: SocketAddr,
        progress: impl FnMut(usize, usize),
    ) -> Result<(), String> {
        upload(addr, &self.payload, progress)
    }
}

/// Whether a D80 firmware version, such as `1_12_13`, names a stock
/// release: stock releases are 1.x and 2.x, and Open Desk Phone starts at
/// 3.  Anything that does not parse as a version is not treated as stock,
/// so a phone is never migrated on a guess.
pub fn is_stock_version(version: &str) -> bool {
    major(version).is_some_and(|major| major < 3)
}

fn major(version: &str) -> Option<u32> {
    version.split(['_', '.']).next()?.parse().ok()
}

/// Uploads `data` as the kit's file, the way the phone's upload form sends
/// a file.
fn upload(
    addr: SocketAddr,
    data: &[u8],
    mut progress: impl FnMut(usize, usize),
) -> Result<(), String> {
    let peer = format!("{}:{}", addr.ip(), addr.port());
    let mut stream =
        TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| format!("{peer}: {e}"))?;
    stream
        .set_read_timeout(Some(UPLOAD_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(UPLOAD_TIMEOUT)))
        .map_err(|e| e.to_string())?;
    let prefix = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{FILE_NAME}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let suffix = format!("\r\n--{BOUNDARY}--\r\n");
    let total = prefix.len() + data.len() + suffix.len();
    let head = format!(
        "POST {UPLOAD_PATH} HTTP/1.1\r\nHost: {}\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n",
        addr.ip()
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|e| format!("{peer}: {e}"))?;
    let mut sent = 0;
    let body = [prefix.as_bytes(), data, suffix.as_bytes()];
    for chunk in body.into_iter().flat_map(|part| part.chunks(CHUNK)) {
        stream
            .write_all(chunk)
            .map_err(|e| format!("{peer}: {e}"))?;
        sent += chunk.len();
        progress(sent, total);
    }
    let reply = reply(stream, &peer)?;
    // `<status>1</status>` is the uploader's success.
    let success = b"<status>1</status>";
    if !reply.windows(success.len()).any(|w| w == success) {
        return Err(format!(
            "the phone did not take the upload ({:?})",
            String::from_utf8_lossy(&reply)
        ));
    }
    Ok(())
}

/// Reads an HTTP reply and returns its body, or an error unless the reply
/// is 200 OK.
fn reply(mut stream: TcpStream, peer: &str) -> Result<Vec<u8>, String> {
    // Read the reply headers, then the body: exactly `Content-Length`
    // bytes if given, otherwise everything until the connection closes.
    let mut head = Vec::with_capacity(0x400);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => head.push(byte[0]),
            Err(e) => return Err(format!("{peer}: {e}")),
        }
        if head.len() > 0x4000 {
            return Err(format!("{peer}: the reply headers never end"));
        }
    }
    let text = String::from_utf8_lossy(&head);
    let code = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| format!("{peer}: the reply is not HTTP: {text:#?}"))?;
    if code != 200 {
        return Err(format!("{peer}: HTTP {code}"));
    }
    let length = text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok());
    let mut body = Vec::new();
    match length {
        Some(length) => stream.take(length as u64).read_to_end(&mut body),
        None => stream.read_to_end(&mut body),
    }
    .map_err(|e| e.to_string())?;
    Ok(body)
}

/// Builds the script at the start of the kit, for a recovery image of
/// `recovery_blocks` blocks.  It ends with `exit`, so the shell never
/// reads the images that follow it.
///
/// The package goes to `/cache`, the only partition the Open Desk Phone
/// recovery mounts, before anything is changed.  The recovery image is
/// then written over the stock one (partition 2) and read back, and only
/// a recovery that reads back as written is started.  The file removes
/// itself, because the phone keeps the `lan_port_mode` setting: should the
/// installation fail, the stock firmware must not run the file again
/// without the server.
fn script(recovery_blocks: usize) -> Vec<u8> {
    format!(
        r#"#!/system/bin/sh
PATH=/system/bin:/sbin
TMP=/data/digium/tmp

mkdir -p /cache/recovery
dd if=$0 of=/cache/recovery/update.zip bs={BLOCK} skip={package_skip} || exit 1
dd if=$0 of=$TMP/odp-recovery.img bs={BLOCK} skip=1 count={recovery_blocks} || exit 1
dd if=$TMP/odp-recovery.img of=/dev/block/mmcblk0p2 bs={BLOCK} || exit 1
sync
dd if=/dev/block/mmcblk0p2 of=$TMP/odp-recovery.readback bs={BLOCK} count={recovery_blocks} || exit 1
cmp $TMP/odp-recovery.img $TMP/odp-recovery.readback || exit 1

echo "--update_package=/cache/recovery/update.zip" > /cache/recovery/command
rm $0 $TMP/odp-recovery.img $TMP/odp-recovery.readback
uboot_env -m bootcmd='booti mmc3 recovery'
service call power 12 i32 0 s16 "firmware_update" i32 0 || reboot recovery
exit
"#,
        package_skip = 1 + recovery_blocks,
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::{Ipv4Addr, TcpListener};

    const KEY: &str = include_str!("../../opendeskphone-image/keys/d80-ota.key.pem");

    /// The script's `dd` commands find the recovery image and the package
    /// where the kit puts them.
    #[test]
    fn the_script_takes_the_kit_apart() {
        let mut recovery = b"ANDROID!".to_vec();
        recovery.resize(BLOCK + 100, 0x5a);
        let package = sig::sign(
            &zip::write(&[
                zip::FileEntry {
                    name: UPDATE_BINARY,
                    data: b"#!/sbin/sh\n",
                    executable: true,
                },
                zip::FileEntry {
                    name: crate::RECOVERY_ENTRY,
                    data: &recovery,
                    executable: false,
                },
            ])
            .unwrap(),
            KEY,
            sig::CERTIFICATE,
        )
        .unwrap();
        let header = eff::EffHeader::new(MODEL, "3_3_0").unwrap();
        let kit = Kit::build(&sig::sign_eff(&header, &package, KEY, [7; 8]).unwrap()).unwrap();
        assert_eq!(kit.version, "3_3_0");

        let script = std::str::from_utf8(&kit.payload[..BLOCK]).unwrap();
        assert!(script.trim_end_matches('\n').ends_with("\nexit"));
        let number = |key: &str| -> usize {
            let at = script.find(key).unwrap() + key.len();
            script[at..].split(' ').next().unwrap().parse().unwrap()
        };
        let recovery_at = number(&format!("odp-recovery.img bs={BLOCK} skip="));
        let blocks = number(" count=");
        let package_at = number(&format!("update.zip bs={BLOCK} skip="));
        let copied = &kit.payload[recovery_at * BLOCK..(recovery_at + blocks) * BLOCK];
        assert_eq!(copied[..recovery.len()], recovery);
        assert!(copied[recovery.len()..].iter().all(|&b| b == 0));
        assert_eq!(kit.payload[package_at * BLOCK..], package);
    }

    /// Answers one request with `answer`, and returns the request's body.
    fn serve(listener: TcpListener, answer: &'static str) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut head).unwrap(), 0);
            }
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap();
            let mut body = vec![0; length.parse().unwrap()];
            reader.read_exact(&mut body).unwrap();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
            (&stream).write_all(reply.as_bytes()).unwrap();
            body
        })
    }

    /// An upload delivers the whole file under the name that
    /// [`LAN_PORT_MODE`] runs, reports its progress up to the end of the
    /// request, and succeeds only when the phone takes the file.
    #[test]
    fn an_upload_delivers_the_file_that_lan_port_mode_runs() {
        let data: Vec<u8> = (0..3 * CHUNK + 5).map(|i| i as u8).collect();
        for (answer, taken) in [("<status>1</status>", true), ("<status>0</status>", false)] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = serve(listener, answer);
            let mut reports = Vec::new();
            let result = upload(addr, &data, |sent, total| reports.push((sent, total)));
            let body = server.join().unwrap();
            assert_eq!(result.is_ok(), taken, "{result:?}");

            let start = body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let part = String::from_utf8_lossy(&body[..start]);
            let name = part.split("filename=\"").nth(1).unwrap();
            let name = name.split('"').next().unwrap();
            assert!(LAN_PORT_MODE.ends_with(&format!("/{name}")));
            assert_eq!(body[start..start + data.len()], data);
            assert!(body[start + data.len()..].starts_with(b"\r\n--"));

            assert_eq!(reports.last(), Some(&(body.len(), body.len())));
            assert!(reports.windows(2).all(|w| w[0].0 < w[1].0));
        }
    }
}
