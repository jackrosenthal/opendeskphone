//! The installer over HTTP ([`odp_edge_b_migrate::protocol`]).

use std::io::Read;
use std::thread::sleep;
use std::time::{Duration, Instant};

use odp_edge_b_migrate::protocol::{BACKUP, STATUS, Status};
use ureq::{Agent, SendBody};

use crate::system::Installer;

/// How long a status report keeps trying.  The installer answers the
/// report that the flip is armed only once the phone may restart, after
/// the installer has put the phone's settings back.
const REPORT_FOR: Duration = Duration::from_secs(10 * 60);
const RETRY: Duration = Duration::from_secs(5);

pub struct Http {
    agent: Agent,
    /// The visit's directory, ending in `/`.
    base: String,
}

impl Http {
    pub fn new(base: String) -> Http {
        let agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        Http { agent, base }
    }
}

fn status(response: &ureq::http::Response<ureq::Body>, what: &str) -> Result<(), String> {
    match response.status().as_u16() {
        200 => Ok(()),
        code => Err(format!("the installer answered {what} with {code}")),
    }
}

impl Installer for Http {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String> {
        let url = format!("{}{name}", self.base);
        let mut response = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| format!("{url}: {e}"))?;
        status(&response, &url)?;
        let mut data = Vec::new();
        response
            .body_mut()
            .as_reader()
            .read_to_end(&mut data)
            .map_err(|e| format!("{url}: {e}"))?;
        Ok(data)
    }

    fn backup(&mut self, name: &str, len: u64, data: &mut dyn Read) -> Result<[u8; 32], String> {
        let url = format!("{}{BACKUP}{name}", self.base);
        let mut response = self
            .agent
            .put(&url)
            .header("content-length", len)
            .send(SendBody::from_reader(data))
            .map_err(|e| format!("{url}: {e}"))?;
        status(&response, &url)?;
        let answer = response
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("{url}: {e}"))?;
        let mut sha = [0; 32];
        hex::decode_to_slice(answer.trim(), &mut sha)
            .map_err(|_| format!("the installer answered {url} with {answer:?}"))?;
        Ok(sha)
    }

    fn report(&mut self, report: &Status) -> Result<bool, String> {
        let url = format!("{}{STATUS}", self.base);
        let line = report.to_string();
        let start = Instant::now();
        loop {
            match self.agent.post(&url).send(&line) {
                Ok(response) => return Ok(response.status().as_u16() == 200),
                Err(e) if start.elapsed() >= REPORT_FOR => return Err(format!("{url}: {e}")),
                Err(e) => {
                    eprintln!("{url}: {e}; trying again");
                    sleep(RETRY);
                }
            }
        }
    }
}
