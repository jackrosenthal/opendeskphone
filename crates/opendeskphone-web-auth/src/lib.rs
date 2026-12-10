//! The web login rules: the admin user and default password, password
//! rules, PBKDF2 password hashing, sessions, login throttling, and the
//! names of the session cookie and the CSRF header.
//!
//! A session is a random token in an `HttpOnly`, `SameSite=Strict` cookie,
//! plus a second random token the page sends back in `X-Csrf-Token` on
//! every authenticated request.  Times are milliseconds on any monotonic
//! clock the caller keeps.

#![no_std]

extern crate alloc;

pub mod password;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

pub const COOKIE: &str = "opendeskphone_session";
pub const CSRF_HEADER: &str = "x-csrf-token";
/// The one web user.
pub const USER: &str = "admin";
/// The factory default password, as on stock firmware.
pub const DEFAULT_PASSWORD: &str = "789";

/// Most sessions kept; the least recently used is dropped beyond this.
const MAX_SESSIONS: usize = 16;
/// Client addresses tracked for throttling.
const MAX_CLIENTS: usize = 64;
/// Failures allowed before delays start.
const FREE_FAILURES: u32 = 3;
/// Longest lockout, in seconds.
const MAX_LOCKOUT: u64 = 300;
/// A client's failure count is forgotten after this long without one.
const FORGET_AFTER_MS: u64 = 900_000;

/// The admin password when the user has set none: the provisioning
/// server's `login_password`, or [`DEFAULT_PASSWORD`] when that is empty.
pub fn fallback_password(login_password: &str) -> &str {
    if login_password.is_empty() {
        DEFAULT_PASSWORD
    } else {
        login_password
    }
}

/// Checks a new password against the rules.
pub fn check_new_password(password: &str) -> Result<(), &'static str> {
    if !(4..=128).contains(&password.len()) {
        return Err("The new password must be 4 to 128 characters.");
    }
    if password.chars().any(char::is_control) {
        return Err("The new password contains an invalid character.");
    }
    Ok(())
}

/// The message for a failed login, given the lockout that now applies.
pub fn incorrect_password(lockout_secs: Option<u64>) -> String {
    match lockout_secs {
        Some(s) => format!("Incorrect password. Try again in {s} seconds."),
        None => "Incorrect password.".into(),
    }
}

/// The message for a login attempt during a lockout.
pub fn locked_out(secs: u64) -> String {
    format!(
        "Too many failed attempts. Try again in {} seconds.",
        secs.max(1)
    )
}

/// Compares without an early exit on the first differing byte.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Finds the session cookie in a `Cookie` header value.
pub fn cookie_token(header: &str) -> Option<&str> {
    header.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == COOKIE).then_some(value)
    })
}

/// The `Set-Cookie` value for a new session.
pub fn set_cookie(token: &str, secure: bool) -> String {
    format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict{}",
        if secure { "; Secure" } else { "" }
    )
}

/// The `Set-Cookie` value that removes the cookie.
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[derive(Clone, Debug)]
pub struct Session {
    pub token: String,
    pub csrf: String,
    pub user: String,
    last_seen: u64,
}

impl Session {
    /// Whether `header`, the request's CSRF header, matches.
    pub fn csrf_ok(&self, header: &str) -> bool {
        constant_time_eq(self.csrf.as_bytes(), header.as_bytes())
    }
}

struct Client<C> {
    addr: C,
    failures: u32,
    locked_until: Option<u64>,
    last_failure: u64,
}

/// Open sessions and the failed logins of each client address `C`.
pub struct Sessions<C> {
    sessions: Vec<Session>,
    clients: Vec<Client<C>>,
    idle_ms: u64,
}

impl<C: PartialEq + Copy> Sessions<C> {
    /// Sessions end after `idle_ms` without a request.
    pub const fn new(idle_ms: u64) -> Self {
        Sessions {
            sessions: Vec::new(),
            clients: Vec::new(),
            idle_ms,
        }
    }

    fn expire(&mut self, now: u64) {
        let idle = self.idle_ms;
        self.sessions
            .retain(|s| now.saturating_sub(s.last_seen) < idle);
    }

    /// Opens a session for `user`; `random` makes its two tokens.
    pub fn create(&mut self, user: &str, random: [u8; 32], now: u64) -> Session {
        self.expire(now);
        while self.sessions.len() >= MAX_SESSIONS {
            let oldest = (0..self.sessions.len())
                .min_by_key(|&i| self.sessions[i].last_seen)
                .unwrap_or(0);
            self.sessions.swap_remove(oldest);
        }
        let s = Session {
            token: hex(&random[..16]),
            csrf: hex(&random[16..]),
            user: user.into(),
            last_seen: now,
        };
        self.sessions.push(s.clone());
        s
    }

    /// Looks a session up by cookie token and marks it used.
    pub fn touch(&mut self, token: &str, now: u64) -> Option<Session> {
        self.expire(now);
        let s = self
            .sessions
            .iter_mut()
            .find(|s| constant_time_eq(s.token.as_bytes(), token.as_bytes()))?;
        s.last_seen = now;
        Some(s.clone())
    }

    /// Sessions that have not idled out.
    pub fn count(&mut self, now: u64) -> usize {
        self.expire(now);
        self.sessions.len()
    }

    pub fn remove(&mut self, token: &str) {
        self.sessions.retain(|s| s.token != token);
    }

    /// Ends every session.
    pub fn clear(&mut self) {
        self.sessions.clear();
    }

    /// Ends every session except `keep` (after a password change).
    pub fn remove_all_except(&mut self, keep: &str) {
        self.sessions.retain(|s| s.token == keep);
    }

    /// Seconds a client must still wait before it may try to log in.
    pub fn locked_for(&self, client: C, now: u64) -> Option<u64> {
        let until = self
            .clients
            .iter()
            .find(|c| c.addr == client)?
            .locked_until?;
        (until > now).then(|| (until - now).div_ceil(1000))
    }

    /// Records a failed login; returns the lockout in seconds that now
    /// applies.
    pub fn record_failure(&mut self, client: C, now: u64) -> Option<u64> {
        self.clients
            .retain(|c| now.saturating_sub(c.last_failure) < FORGET_AFTER_MS);
        let i = match self.clients.iter().position(|c| c.addr == client) {
            Some(i) => i,
            None => {
                if self.clients.len() >= MAX_CLIENTS {
                    // Full table (many addresses guessing): drop the stalest.
                    let stalest = (0..self.clients.len())
                        .min_by_key(|&i| self.clients[i].last_failure)
                        .unwrap_or(0);
                    self.clients.swap_remove(stalest);
                }
                self.clients.push(Client {
                    addr: client,
                    failures: 0,
                    locked_until: None,
                    last_failure: now,
                });
                self.clients.len() - 1
            }
        };
        let c = &mut self.clients[i];
        c.failures += 1;
        c.last_failure = now;
        if c.failures < FREE_FAILURES {
            return None;
        }
        let exp = (c.failures - FREE_FAILURES).min(16);
        let lock = 2u64.pow(exp).min(MAX_LOCKOUT);
        c.locked_until = Some(now + lock * 1000);
        Some(lock)
    }

    pub fn record_success(&mut self, client: C) {
        self.clients.retain(|c| c.addr != client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_lifecycle() {
        let mut s = Sessions::<u8>::new(60_000);
        let a = s.create("admin", core::array::from_fn(|i| i as u8), 0);
        assert_eq!(a.token.len(), 32);
        assert_ne!(a.token, a.csrf);
        assert!(s.touch(&a.token, 1).is_some());
        assert!(s.touch("nope", 1).is_none());
        let b = s.create("admin", [2; 32], 2);
        s.remove_all_except(&b.token);
        assert!(s.touch(&a.token, 3).is_none());
        assert!(s.touch(&b.token, 3).is_some());
        s.remove(&b.token);
        assert!(s.touch(&b.token, 4).is_none());
    }

    #[test]
    fn idle_expiry() {
        let mut s = Sessions::<u8>::new(10);
        let a = s.create("admin", [1; 32], 0);
        assert!(s.touch(&a.token, 9).is_some());
        assert!(s.touch(&a.token, 19).is_none());
    }

    #[test]
    fn session_cap() {
        let mut s = Sessions::<u8>::new(60_000);
        let first = s.create("admin", [0; 32], 0);
        for i in 0..MAX_SESSIONS {
            s.create("admin", [i as u8 + 1; 32], 1);
        }
        assert!(s.touch(&first.token, 2).is_none());
        assert_eq!(s.count(2), MAX_SESSIONS);
    }

    #[test]
    fn throttle() {
        let mut s = Sessions::<u8>::new(60_000);
        assert!(s.record_failure(1, 0).is_none());
        assert!(s.record_failure(1, 0).is_none());
        assert_eq!(s.record_failure(1, 0), Some(1));
        assert_eq!(s.record_failure(1, 0), Some(2));
        assert_eq!(s.record_failure(1, 0), Some(4));
        assert_eq!(s.locked_for(1, 1500), Some(3));
        assert!(s.locked_for(1, 4000).is_none());
        assert!(s.locked_for(2, 0).is_none());
        s.record_success(1);
        assert!(s.locked_for(1, 0).is_none());
    }

    #[test]
    fn rules() {
        assert_eq!(fallback_password(""), "789");
        assert_eq!(fallback_password("pbx"), "pbx");
        assert!(check_new_password("abc").is_err());
        assert!(check_new_password("abcd").is_ok());
        assert!(check_new_password("ab\ncd").is_err());
        assert_eq!(
            cookie_token("a=b; opendeskphone_session=abc; c=d"),
            Some("abc")
        );
        assert_eq!(cookie_token("a=b"), None);
        assert!(set_cookie("t", true).ends_with("; Secure"));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
