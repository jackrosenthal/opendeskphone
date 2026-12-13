//! `AuthService`.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use opendeskphone_config::nvstore::AdminPassword;
use opendeskphone_config::store_records::local;
use opendeskphone_state as st;
use opendeskphone_web_auth::{self as web_auth, DEFAULT_PASSWORD, Session, USER, password};

use crate::{Code, Error, Host, convert, pb};

/// The RPCs that work without a session.
pub fn is_public(method: &str) -> bool {
    matches!(
        method,
        "AuthService/Login" | "AuthService/Logout" | "AuthService/GetSession"
    )
}

/// How long a failed password check delays its answer, whatever the
/// lockout state.
const FAILURE_DELAY_MS: u64 = 400;

fn session_message<H: Host>(
    h: &H,
    session: Option<&Session>,
    default_password: bool,
) -> pb::Session {
    let sys = h.store().get::<st::System>();
    pb::Session {
        authenticated: session.is_some(),
        csrf_token: session.map(|s| s.csrf.clone()).unwrap_or_default(),
        user: session.map(|s| s.user.clone()).unwrap_or_default(),
        model: convert::model(sys.model).into(),
        version: sys.version.dotted(),
        hostname: sys.hostname.clone(),
        default_password,
        recovery_image: H::RECOVERY,
        ..Default::default()
    }
}

/// The admin password, taken out of the store.
enum Stored {
    Pbkdf2(Vec<u8>),
    HtdigestHa1(String),
    Plain(String),
}

fn stored<H: Host>(h: &H) -> Stored {
    h.read_settings(|s, _| match s.admin_password() {
        AdminPassword::Pbkdf2(hash) => Stored::Pbkdf2(hash.to_vec()),
        AdminPassword::HtdigestHa1(ha1) => Stored::HtdigestHa1(ha1.to_owned()),
        AdminPassword::Plain(p) => Stored::Plain(p.to_owned()),
    })
}

/// Checks a login.  A password migrated from a stock firmware's digest is
/// replaced by a PBKDF2 hash of the password at its first good login.
async fn check_password<H: Host>(h: &H, user: &str, password: &str) -> Result<bool, Error> {
    if user != USER {
        return Ok(false);
    }
    match stored(h) {
        Stored::Pbkdf2(hash) => Ok(password::verify(password, &hash).await),
        Stored::Plain(p) => Ok(web_auth::constant_time_eq(
            p.as_bytes(),
            password.as_bytes(),
        )),
        Stored::HtdigestHa1(ha1) => {
            let Some(ours) = h.stock_digest(user, password) else {
                return Ok(false);
            };
            if !web_auth::constant_time_eq(ours.as_bytes(), ha1.to_ascii_lowercase().as_bytes()) {
                return Ok(false);
            }
            set_password(h, password).await?;
            log::info!("web password upgraded from the stock digest");
            Ok(true)
        }
    }
}

/// Keeps a PBKDF2 hash of `new` as the admin password.
async fn set_password<H: Host>(h: &H, new: &str) -> Result<(), Error> {
    let mut salt = [0u8; password::SALT_LEN];
    h.fill_random(&mut salt);
    let hash = password::hash(new, salt).await;
    h.change(false, move |c| {
        c.set_admin_password(Some(local::AdminPassword::Pbkdf2(hash)));
        Ok(())
    })
    .await
    .map(drop)
}

pub async fn login<H: Host>(h: &H, req: pb::LoginRequest) -> Result<pb::LoginResponse, Error> {
    let peer = h.peer();
    if let Some(wait) = h.sessions(|s, now| s.locked_for(peer, now)) {
        return Err(Error::new(
            Code::ResourceExhausted,
            web_auth::locked_out(wait),
        ));
    }
    let user = if req.user.is_empty() {
        USER.to_owned()
    } else {
        req.user.clone()
    };
    if !check_password(h, &user, &req.password).await? {
        let lock = h.sessions(|s, now| s.record_failure(peer, now));
        log::warn!("failed web login for {user:?} from {peer}");
        h.sleep_ms(FAILURE_DELAY_MS).await;
        return Err(Error::new(
            Code::Unauthenticated,
            web_auth::incorrect_password(lock),
        ));
    }
    let mut random = [0u8; 32];
    h.fill_random(&mut random);
    let session = h.sessions(|s, now| {
        s.record_success(peer);
        s.create(&user, random, now)
    });
    h.set_cookie(web_auth::set_cookie(&session.token, h.secure()));
    log::info!("web login by {user:?} from {peer}");
    Ok(pb::LoginResponse {
        session: Some(session_message(
            h,
            Some(&session),
            req.password == DEFAULT_PASSWORD,
        ))
        .into(),
        ..Default::default()
    })
}

pub async fn logout<H: Host>(h: &H, _req: pb::LogoutRequest) -> Result<pb::LogoutResponse, Error> {
    if let Some(s) = h.session() {
        h.sessions(|sessions, _| sessions.remove(&s.token));
    }
    h.set_cookie(web_auth::clear_cookie());
    Ok(pb::LogoutResponse::default())
}

pub async fn get_session<H: Host>(
    h: &H,
    _req: pb::GetSessionRequest,
) -> Result<pb::GetSessionResponse, Error> {
    // Disabled: the state and nothing else, whatever cookie came along.
    if !h.web_enabled() {
        let session = pb::Session {
            web_disabled: true,
            ..Default::default()
        };
        return Ok(pb::GetSessionResponse {
            session: Some(session).into(),
            ..Default::default()
        });
    }
    // A hash set on the device is never the default: the rules refuse a
    // password that short.
    let default_password = h.session().is_some()
        && match stored(h) {
            Stored::Plain(p) => p == DEFAULT_PASSWORD,
            Stored::HtdigestHa1(ha1) => h
                .stock_digest(USER, DEFAULT_PASSWORD)
                .is_some_and(|d| ha1.eq_ignore_ascii_case(&d)),
            Stored::Pbkdf2(_) => false,
        };
    Ok(pb::GetSessionResponse {
        session: Some(session_message(h, h.session(), default_password)).into(),
        ..Default::default()
    })
}

pub async fn change_password<H: Host>(
    h: &H,
    req: pb::ChangePasswordRequest,
) -> Result<pb::ChangePasswordResponse, Error> {
    let session = h
        .session()
        .cloned()
        .ok_or_else(|| Error::new(Code::Unauthenticated, "log in first"))?;
    web_auth::check_new_password(&req.new_password).map_err(Error::invalid)?;
    if !check_password(h, &session.user, &req.current_password).await? {
        h.sleep_ms(FAILURE_DELAY_MS).await;
        return Err(Error::new(
            Code::PermissionDenied,
            "Incorrect current password.",
        ));
    }
    set_password(h, &req.new_password).await?;
    h.sessions(|s, _| s.remove_all_except(&session.token));
    log::info!("web password changed from {}", h.peer());
    Ok(pb::ChangePasswordResponse::default())
}
