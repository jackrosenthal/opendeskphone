//! The developer console on the simulator's pseudo-terminal: line editing,
//! settings that outlast a reboot, and status.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Terminal {
    tx: File,
    rx: mpsc::Receiver<u8>,
    seen: String,
}

impl Terminal {
    fn open(link: &Path) -> Self {
        let start = Instant::now();
        while !link.exists() {
            assert!(start.elapsed() < Duration::from_secs(20), "no console");
            std::thread::sleep(Duration::from_millis(50));
        }
        let tx = File::options().read(true).write(true).open(link).unwrap();
        let mut reader = tx.try_clone().unwrap();
        let (send, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut b = [0u8; 1];
            while let Ok(1) = reader.read(&mut b) {
                if send.send(b[0]).is_err() {
                    break;
                }
            }
        });
        Terminal {
            tx,
            rx,
            seen: String::new(),
        }
    }

    fn send(&mut self, keys: &str) {
        self.tx.write_all(keys.as_bytes()).unwrap();
    }

    /// Reads until `text` arrives and returns what came before it.
    fn expect(&mut self, text: &str) -> String {
        let start = Instant::now();
        loop {
            if let Some(i) = self.seen.find(text) {
                let before = self.seen[..i].to_string();
                self.seen.drain(..i + text.len());
                return before;
            }
            let left = Duration::from_secs(20).saturating_sub(start.elapsed());
            match self.rx.recv_timeout(left) {
                Ok(b) => self.seen.push(b as char),
                Err(_) => panic!("waiting for {text:?}; got {:?}", self.seen),
            }
        }
    }
}

fn sim(state: &Path, link: &Path) -> KillOnDrop {
    KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_odp-smol-sim"))
            .args(["--state", &state.display().to_string()])
            .args(["--ip", "127.0.0.6", "--web-port", "0", "--https-port", "0"])
            .args(["--console", &link.display().to_string()])
            .env("RUST_LOG", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn console() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let link = dir.path().join("tty");
    let mut sim1 = sim(&state, &link);
    let mut t = Terminal::open(&link);

    t.send("set provisioning.enabled false\r");
    t.expect("\r\n> ");
    t.send("set accounts.1.username 100\r");
    t.expect("\r\n> ");
    t.send("set accounts.1.primary.server pbx.example\n");
    t.expect("\r\n> ");
    t.send("get accounts.1.usernamx\x7fe\r");
    t.expect("usernamx\x08 \x08e\r\n");
    assert_eq!(t.expect("\r\n> "), "100");
    // An arrow key leaves no trace in the line.
    t.send("sta\x1b[Atus\r");
    let status = t.expect("\r\n> ");
    assert!(status.contains("line 1: 100@pbx.example"), "{status:?}");
    t.send("set accounts.1.nonsense 300\r");
    t.expect("300\r\n");
    assert_eq!(t.expect("\r\n> "), "accounts.1.nonsense: no such setting");

    t.send("reboot\r");
    t.expect("rebooting\r\n");
    let start = Instant::now();
    while sim1.0.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(10), "no reboot");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(t);
    std::fs::remove_file(&link).unwrap();

    let _sim2 = sim(&state, &link);
    let mut t = Terminal::open(&link);
    t.send("get accounts.1.primary.server\r");
    t.expect("server\r\n");
    assert_eq!(t.expect("\r\n> "), "pbx.example");
}
