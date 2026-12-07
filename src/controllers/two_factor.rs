//! Settings > Security: any member turns on TOTP two-factor login, and an
//! admin clears a member's second factor when they lose their phone.

use axum::http::{header, HeaderValue, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::session::{MUST_ENROLL, SIGNED_IN_AT};
use crate::{
    models::{two_factors, users},
    secrets::SecretKey,
    views::Views,
};

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

async fn current(ctx: &AppContext, session: &Session) -> Result<users::Model> {
    let pid = session
        .user_id()
        .ok_or(Error::Unauthorized(String::new()))?;
    Ok(users::Model::find_by_pid(&ctx.db, &pid).await?)
}

/// The page: on, or the QR code and secret of a pending enrollment.
async fn page(
    ctx: &AppContext,
    v: &Views,
    user: &users::Model,
    session: &Session,
    status: StatusCode,
    error: Option<&str>,
) -> Result<Response> {
    let row = two_factors::for_user(&ctx.db, user.id).await?;
    let enabled = row.is_some_and(|r| r.enabled);
    let (secret, qr) = if enabled {
        (None, None)
    } else {
        let secret = two_factors::pending_secret(&ctx.db, &key(ctx)?, user.id).await?;
        let url = two_factors::totp(&secret, &user.email)
            .and_then(|t| t.to_url().map_err(|e| e.to_string()))
            .map_err(Error::Message)?;
        let qr = two_factors::qr_svg(&url).map_err(Error::Message)?;
        (Some(secret), Some(qr))
    };
    let html = format::render().view(
        v,
        "settings/security.html",
        data!({
            "section": "security",
            "enabled": enabled,
            "secret": secret,
            "qr": qr,
            "error": error,
            "must_enroll": session.get::<bool>(MUST_ENROLL) == Some(true),
        }),
    )?;
    Ok(no_store((status, html).into_response()))
}

/// The secret, the QR code and the recovery codes stay out of every cache.
fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
) -> Result<Response> {
    let user = current(&ctx, &session).await?;
    page(&ctx, &v, &user, &session, StatusCode::OK, None).await
}

#[derive(Deserialize)]
struct CodeForm {
    #[serde(default)]
    code: String,
}

async fn enable(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
    Form(form): Form<CodeForm>,
) -> Result<Response> {
    let user = current(&ctx, &session).await?;
    let now = two_factors::now_ms();
    let codes =
        two_factors::confirm(&ctx.db, &key(&ctx)?, user.id, &user.email, &form.code, now).await?;
    let Some(codes) = codes else {
        let msg = "That code did not match. Check the time on your phone and try the next one.";
        return page(
            &ctx,
            &v,
            &user,
            &session,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(msg),
        )
        .await;
    };
    let html = format::render().view(
        &v,
        "settings/security.html",
        data!({"section": "security", "enabled": true, "recovery_codes": codes}),
    )?;
    // Other sessions end; this one is stamped as signed in now and stays.
    let session = session.remove(MUST_ENROLL).insert(SIGNED_IN_AT, &now)?;
    Ok(no_store((session, html).into_response()))
}

/// Admin only: `session::required_role` keeps `/settings/members*` for
/// Admins.
async fn reset(State(ctx): State<AppContext>, Path(pid): Path<String>) -> Result<Response> {
    let user = users::Model::find_by_pid(&ctx.db, &pid)
        .await
        .map_err(|_| Error::NotFound)?;
    two_factors::reset(&ctx.db, user.id).await?;
    super::audit::target(user.email);
    format::redirect("/settings/members")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/security", get(show))
        .add("/settings/security", post(enable))
        .add("/settings/members/{pid}/two-factor/reset", post(reset))
}
