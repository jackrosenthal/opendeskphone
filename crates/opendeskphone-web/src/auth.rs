//! Web sessions and login throttling, on the rules in
//! `opendeskphone-web-auth`.  Sessions live in memory only: a restart of
//! the main role logs everyone out.

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use opendeskphone_web_auth::{
    CSRF_HEADER, Session, clear_cookie, constant_time_eq, cookie_token, set_cookie,
};

pub struct Sessions {
    inner: Mutex<opendeskphone_web_auth::Sessions<IpAddr>>,
    epoch: Instant,
}

/// 128 random bits as hex.
pub fn random_token() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the kernel random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Sessions {
    pub fn new(idle: Duration) -> Self {
        Sessions {
            inner: Mutex::new(opendeskphone_web_auth::Sessions::new(
                idle.as_millis() as u64
            )),
            epoch: Instant::now(),
        }
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Opens a session for `user`.
    pub fn create(&self, user: &str) -> Session {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).expect("the kernel random source");
        let now = self.now();
        self.inner.lock().unwrap().create(user, random, now)
    }

    /// Looks a session up by cookie token and marks it used.
    pub fn touch(&self, token: &str) -> Option<Session> {
        let now = self.now();
        self.inner.lock().unwrap().touch(token, now)
    }

    /// Sessions that have not idled out.
    pub fn count(&self) -> usize {
        let now = self.now();
        self.inner.lock().unwrap().count(now)
    }

    pub fn remove(&self, token: &str) {
        self.inner.lock().unwrap().remove(token);
    }

    /// Ends every session.
    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }

    /// Ends every session except `keep` (after a password change).
    pub fn remove_all_except(&self, keep: &str) {
        self.inner.lock().unwrap().remove_all_except(keep);
    }

    /// How long a client must still wait before it may try to log in.
    pub fn locked_for(&self, client: IpAddr) -> Option<Duration> {
        let now = self.now();
        self.inner
            .lock()
            .unwrap()
            .locked_for(client, now)
            .map(Duration::from_secs)
    }

    /// Records a failed login; returns the lockout that now applies.
    pub fn record_failure(&self, client: IpAddr) -> Option<Duration> {
        let now = self.now();
        self.inner
            .lock()
            .unwrap()
            .record_failure(client, now)
            .map(Duration::from_secs)
    }

    pub fn record_success(&self, client: IpAddr) {
        self.inner.lock().unwrap().record_success(client);
    }
}
