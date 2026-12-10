//! `AuthService`.

use crate::auth as sess;
use crate::http::Ctx;
use crate::pb;
use crate::rpc::{Code, ConnectError};
use http::{HeaderValue, header};
use opendeskphone_config::AdminPassword;
use opendeskphone_config::nvdata::{WEB_REALM, htdigest_ha1};
use opendeskphone_web_auth::{DEFAULT_PASSWORD, USER as WEB_USER, password};
use std::time::Duration;

fn session_message(
    ctx: &Ctx,
    session: Option<&sess::Session>,
    default_password: bool,
) -> pb::Session {
    let sys = ctx.app.store.get::<opendeskphone_state::System>();
    pb::Session {
        authenticated: session.is_some(),
        csrf_token: session.map(|s| s.csrf.clone()).unwrap_or_default(),
        user: session.map(|s| s.user.clone()).unwrap_or_default(),
        model: crate::convert::model(sys.model).into(),
        version: sys.version.dotted(),
        hostname: sys.hostname.clone(),
        default_password,
        ..Default::default()
    }
}

/// Checks a login.  A password migrated from the stock firmware's digest
/// is replaced by a PBKDF2 hash of the password at its first good login.
async fn check_password(ctx: &Ctx, user: String, password: String) -> Result<bool, ConnectError> {
    if user != WEB_USER {
        return Ok(false);
    }
    let stored = super::with_config(&ctx.app, false, |c| Ok(c.admin_password())).await?;
    match stored {
        AdminPassword::Pbkdf2(hash) => Ok(password::verify(&password, &hash).await),
        AdminPassword::Plain(p) => Ok(opendeskphone_web_auth::constant_time_eq(
            p.as_bytes(),
            password.as_bytes(),
        )),
        AdminPassword::HtdigestHa1(ha1) => {
            let ours = htdigest_ha1(&user, WEB_REALM, &password);
            if !opendeskphone_web_auth::constant_time_eq(
                ours.as_bytes(),
                ha1.to_ascii_lowercase().as_bytes(),
            ) {
                return Ok(false);
            }
            set_password(ctx, &password).await?;
            log::info!("web password upgraded from the stock digest");
            Ok(true)
        }
    }
}

/// Keeps a PBKDF2 hash of `new` as the admin password.
async fn set_password(ctx: &Ctx, new: &str) -> Result<(), ConnectError> {
    let mut salt = [0u8; password::SALT_LEN];
    getrandom::fill(&mut salt).map_err(|e| ConnectError::internal(e.to_string()))?;
    let hash = password::hash(new, salt).await;
    super::with_config(&ctx.app, false, move |c| {
        c.set_admin_password_hash(Some(hash));
        Ok(())
    })
    .await
}

pub async fn login(ctx: Ctx, req: pb::LoginRequest) -> Result<pb::LoginResponse, ConnectError> {
    if let Some(wait) = ctx.app.sessions.locked_for(ctx.peer) {
        return Err(ConnectError::new(
            Code::ResourceExhausted,
            opendeskphone_web_auth::locked_out(wait.as_secs()),
        ));
    }
    let user = if req.user.is_empty() {
        WEB_USER.to_owned()
    } else {
        req.user.clone()
    };
    let ok = check_password(&ctx, user.clone(), req.password.clone()).await?;
    if !ok {
        let lock = ctx.app.sessions.record_failure(ctx.peer);
        log::warn!("failed web login for {user:?} from {}", ctx.peer);
        // Slow every failure a little, whatever the lockout state.
        tokio::time::sleep(Duration::from_millis(400)).await;
        return Err(ConnectError::new(
            Code::Unauthenticated,
            opendeskphone_web_auth::incorrect_password(lock.map(|l| l.as_secs())),
        ));
    }
    ctx.app.sessions.record_success(ctx.peer);
    let session = ctx.app.sessions.create(&user);
    if let Ok(v) = HeaderValue::from_str(&sess::set_cookie(&session.token, ctx.secure)) {
        ctx.headers.add(header::SET_COOKIE, v);
    }
    log::info!("web login by {user:?} from {}", ctx.peer);
    Ok(pb::LoginResponse {
        session: Some(session_message(
            &ctx,
            Some(&session),
            req.password == DEFAULT_PASSWORD,
        ))
        .into(),
    })
}

pub async fn logout(ctx: Ctx, _req: pb::LogoutRequest) -> Result<pb::LogoutResponse, ConnectError> {
    if let Some(s) = &ctx.session {
        ctx.app.sessions.remove(&s.token);
    }
    ctx.headers.add(
        header::SET_COOKIE,
        HeaderValue::from_str(&sess::clear_cookie()).expect("ASCII"),
    );
    Ok(pb::LogoutResponse {})
}

pub async fn get_session(
    ctx: Ctx,
    _req: pb::GetSessionRequest,
) -> Result<pb::GetSessionResponse, ConnectError> {
    // Disabled: the state and nothing else, whatever cookie came along.
    if !ctx.app.switch.enabled() {
        let session = pb::Session {
            web_disabled: true,
            ..Default::default()
        };
        return Ok(pb::GetSessionResponse {
            session: Some(session).into(),
        });
    }
    // A hash set on the phone is never the default: the rules refuse a
    // password that short.
    let default_password = ctx.session.is_some()
        && super::with_config(&ctx.app, false, |c| {
            Ok(match c.admin_password() {
                AdminPassword::Plain(p) => p == DEFAULT_PASSWORD,
                AdminPassword::HtdigestHa1(h) => {
                    h.eq_ignore_ascii_case(&htdigest_ha1(WEB_USER, WEB_REALM, DEFAULT_PASSWORD))
                }
                AdminPassword::Pbkdf2(_) => false,
            })
        })
        .await
        .unwrap_or(false);
    Ok(pb::GetSessionResponse {
        session: Some(session_message(
            &ctx,
            ctx.session.as_ref(),
            default_password,
        ))
        .into(),
    })
}

pub async fn change_password(
    ctx: Ctx,
    req: pb::ChangePasswordRequest,
) -> Result<pb::ChangePasswordResponse, ConnectError> {
    let session = ctx
        .session
        .clone()
        .ok_or_else(|| ConnectError::new(Code::Unauthenticated, "log in first"))?;
    opendeskphone_web_auth::check_new_password(&req.new_password)
        .map_err(ConnectError::invalid_argument)?;
    if !check_password(&ctx, session.user.clone(), req.current_password.clone()).await? {
        tokio::time::sleep(Duration::from_millis(400)).await;
        return Err(ConnectError::new(
            Code::PermissionDenied,
            "Incorrect current password.",
        ));
    }
    set_password(&ctx, &req.new_password).await?;
    ctx.app.sessions.remove_all_except(&session.token);
    log::info!("web password changed from {}", ctx.peer);
    Ok(pb::ChangePasswordResponse {})
}
