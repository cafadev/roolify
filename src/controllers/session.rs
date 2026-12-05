//! Members sign in with a cookie session. Every page except the login form,
//! invite links, health probes and static files requires it, and each
//! member's role decides what they may change: see [`required_role`].

use axum::{
    extract::{FromRequestParts, Request},
    http::{request::Parts, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use loco_rs::prelude::*;

use crate::views::Views;
use serde::Deserialize;

use crate::{
    lockout::Lockout,
    models::users::{self, Role},
};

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
        // The link's token is the credential; the page checks it.
        || path.starts_with("/invite/")
        // Git hosts sign each push; the hook checks the signature itself.
        || path.starts_with("/hooks/")
        // The API checks its own Bearer token, never the session.
        || path.starts_with("/api/")
}

/// The least role that may make this request. Reading is for everyone,
/// any change needs a Developer, and Settings (members, API tokens, update)
/// needs an Admin. A page that needs more than its method says lists its
/// path here, or guards its handler with [`Member::require`].
#[must_use]
pub fn required_role(method: &Method, path: &str) -> Role {
    let under = |p: &str| path == p || path.starts_with(&format!("{p}/"));
    // Every member enrolls their own second factor.
    if under("/settings/security") || path == "/logout" {
        return Role::Viewer;
    }
    if under("/settings") {
        return Role::Admin;
    }
    // A terminal is a shell on the server, even when opened with a GET.
    let mut parts = path.split('/').skip(1);
    if parts.next() == Some("apps") && parts.nth(1) == Some("terminal") {
        return Role::Developer;
    }
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        Role::Viewer
    } else {
        Role::Developer
    }
}

const FORBIDDEN_PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Not allowed · Roolify</title>
<link rel="stylesheet" href="/static/vendor/evoheim-1.1.0.css">
<link rel="stylesheet" href="/static/flat.css"></head>
<body class="evh-base"><main class="login"><div class="panel">
<h1>Not allowed</h1><p>Your role cannot do this. Ask an admin of this panel.</p>
<a class="btn" href="/projects">Back to Projects</a>
</div></main></body></html>"#;

/// The 403 page a member gets for something their role cannot do. An htmx
/// request swaps its `<main>` over the page's, so a click that changes
/// nothing still says why; a plain request ignores the `HX-` headers.
#[must_use]
pub fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("hx-retarget", "main"),
            ("hx-reselect", "main"),
            ("hx-reswap", "outerHTML"),
        ],
        FORBIDDEN_PAGE,
    )
        .into_response()
}

/// The signed-in member, for handlers behind [`require_member`].
#[derive(Debug, Clone)]
pub struct Member(pub users::Model);

impl Member {
    /// `Err` holds the 403 page when the member's role is below `min`.
    ///
    /// # Errors
    /// The member's role is below `min`.
    pub fn require(&self, min: Role) -> std::result::Result<(), Response> {
        if self.0.role() >= min {
            Ok(())
        } else {
            Err(forbidden())
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Member {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> std::result::Result<Self, Response> {
        parts
            .extensions
            .get::<users::Model>()
            .cloned()
            .map(Self)
            .ok_or_else(|| super::navigate(&parts.headers, "/login").into_response())
    }
}

/// Sends anyone without a session to the login page, and refuses with a 403
/// page what their role may not do. HTMX requests get `HX-Redirect`, so the
/// whole page navigates instead of swapping the login form into a fragment.
pub async fn require_member(ctx: AppContext, req: Request, next: Next) -> Response {
    if is_public(req.uri().path()) {
        return next.run(req).await;
    }
    let (mut parts, body) = req.into_parts();
    let user = match Session::from_parts(&parts, &ctx)
        .await
        .ok()
        .and_then(|s| s.user_id())
    {
        Some(pid) => users::Model::find_by_pid(&ctx.db, &pid).await.ok(),
        None => None,
    };
    let Some(user) = user else {
        return super::navigate(&parts.headers, "/login").into_response();
    };
    if user.role() < required_role(&parts.method, parts.uri.path()) {
        return forbidden();
    }
    parts.extensions.insert(user);
    next.run(Request::from_parts(parts, body)).await
}
