//! The single admin signs in with a cookie session. Every page except the
//! login form, health probes and static files requires it.

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use loco_rs::prelude::*;

use crate::views::Views;
use serde::Deserialize;

use crate::{lockout::Lockout, models::users};

const WRONG: &str = "Wrong email or password.";
const LOCKED: &str = "Too many failed attempts. Try again in 15 minutes.";

#[derive(Deserialize)]
pub struct LoginForm {
    pub email: String,
    pub password: String,
}

fn page(v: &Views, status: StatusCode, error: Option<&str>, email: &str) -> Result<Response> {
    let html = format::render().view(
        v,
        "session/login.html",
        data!({"error": error, "email": email}),
    )?;
    Ok((status, html).into_response())
}

async fn new(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&v, StatusCode::OK, None, "")
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
    Form(form): Form<LoginForm>,
) -> Result<Response> {
    let lockout = ctx.shared_store.get::<Lockout>().unwrap_or_default();
    // Counted before the password is checked, so a concurrent burst cannot
    // slip extra guesses past the limit.
    if lockout.attempt(&form.email).is_err() {
        return page(&v, StatusCode::TOO_MANY_REQUESTS, Some(LOCKED), &form.email);
    }
    let user = users::Model::find_by_email(&ctx.db, &form.email).await.ok();
    let password = form.password.clone();
    // argon2 is CPU-bound: keep it off the threads that serve pages and deploys.
    let verified =
        tokio::task::spawn_blocking(move || user.filter(|u| u.verify_password(&password)))
            .await
            .map_err(Error::wrap)?;
    match verified {
        Some(u) => {
            lockout.reset(&form.email);
            Ok((
                session.renew().set_user_id(u.pid.to_string()),
                format::redirect("/projects")?,
            )
                .into_response())
        }
        None => page(&v, StatusCode::UNAUTHORIZED, Some(WRONG), &form.email),
    }
}

async fn destroy(session: Session) -> Result<Response> {
    Ok((session.clear(), format::redirect("/login")?).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/login", get(new))
        .add("/login", post(create))
        .add("/logout", post(destroy))
}

fn is_public(path: &str) -> bool {
    matches!(path, "/login" | "/_ping" | "/_health" | "/_readiness")
        || path.starts_with("/static/")
        // Git hosts sign each push; the hook checks the signature itself.
        || path.starts_with("/hooks/")
        // The API checks its own Bearer token, never the session.
        || path.starts_with("/api/")
}

/// Sends anyone without an admin session to the login page. HTMX requests
/// get `HX-Redirect`, so the whole page navigates instead of swapping the
/// login form into a fragment.
pub async fn require_admin(ctx: AppContext, req: Request, next: Next) -> Response {
    if is_public(req.uri().path()) {
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    let signed_in = match Session::from_parts(&parts, &ctx)
        .await
        .ok()
        .and_then(|s| s.user_id())
    {
        Some(pid) => users::Model::find_by_pid(&ctx.db, &pid).await.is_ok(),
        None => false,
    };
    if signed_in {
        return next.run(Request::from_parts(parts, body)).await;
    }
    super::navigate(&parts.headers, "/login").into_response()
}
