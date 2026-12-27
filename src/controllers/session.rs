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
    models::{
        two_factors,
        users::{self, Role},
    },
    secrets::SecretKey,
};

const WRONG: &str = "Wrong email or password.";
const WRONG_CODE: &str = "Wrong code.";
pub const LOCKED: &str = "Too many failed attempts. Try again in 15 minutes.";

/// Session key holding `[pid, unix seconds]` between the password and the
/// code. No user id is set until the code checks out.
const PENDING: &str = "two_factor_pending";
/// How long the code step stays open after the password.
const PENDING_SECS: i64 = 5 * 60;
/// Session flag for a member whose 2FA was reset: they may only reach the
/// setup page until they enroll again.
pub const MUST_ENROLL: &str = "must_enroll";
pub const SETUP_PAGE: &str = "/settings/security";
/// Session key with the sign-in time in Unix milliseconds. A 2FA reset or
/// a new factor ends sessions signed in before it.
pub const SIGNED_IN_AT: &str = "signed_in_at";

/// A fresh session for `pid`, stamped with its sign-in time.
///
/// # Errors
/// When the session no longer fits in its cookie.
pub fn sign_in(session: Session, pid: String, at: i64) -> Result<Session> {
    session.renew().set_user_id(pid).insert(SIGNED_IN_AT, &at)
}

#[derive(Deserialize)]
pub struct LoginForm {
    pub email: String,
    pub password: String,
}

/// The login page, with a button per sign-in provider an Admin set up.
///
/// # Errors
/// Database or template failure.
pub async fn page(
    ctx: &AppContext,
    v: &Views,
    status: StatusCode,
    error: Option<&str>,
    email: &str,
) -> Result<Response> {
    let providers: Vec<_> = crate::sso::configured(&ctx.db)
        .await?
        .into_iter()
        .map(|p| data!({"slug": p.slug(), "label": p.label()}))
        .collect();
    let html = format::render().view(
        v,
        "session/login.html",
        data!({"error": error, "email": email, "providers": providers}),
    )?;
    Ok((status, html).into_response())
}

async fn new(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, StatusCode::OK, None, "").await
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
        return page(
            &ctx,
            &v,
            StatusCode::TOO_MANY_REQUESTS,
            Some(LOCKED),
            &form.email,
        )
        .await;
    }
    let user = users::Model::find_by_email(&ctx.db, &form.email).await.ok();
    let password = form.password.clone();
    // argon2 is CPU-bound: keep it off the threads that serve pages and deploys.
    let verified =
        tokio::task::spawn_blocking(move || user.filter(|u| u.verify_password(&password)))
            .await
            .map_err(Error::wrap)?;
    let Some(u) = verified else {
        // Only a member's own email is named: a guess at an unknown one
        // would name nobody, and a flood of them must not fill the log.
        if let Ok(known) = users::Model::find_by_email(&ctx.db, &form.email).await {
            super::audit::actor(known.email);
            super::audit::action("sign-in failed: wrong password");
        }
        return page(&ctx, &v, StatusCode::UNAUTHORIZED, Some(WRONG), &form.email).await;
    };
    lockout.reset(&form.email);
    after_first_factor(&ctx, session, &u).await
}

/// What follows a first factor that checked out, a password or a sign-in
/// provider: the code step when 2FA is on, the setup hold after a reset,
/// else a fresh session.
///
/// # Errors
/// Database failure, or a session that no longer fits its cookie.
pub async fn after_first_factor(
    ctx: &AppContext,
    session: Session,
    u: &users::Model,
) -> Result<Response> {
    let second = two_factors::for_user(&ctx.db, u.id).await?;
    let pid = u.pid.to_string();
    let now = two_factors::now_ms();
    if !second.as_ref().is_some_and(|t| t.enabled) {
        signed_in_as(u);
    }
    Ok(match second {
        Some(t) if t.enabled => {
            let pending = (pid, chrono::Utc::now().timestamp());
            (
                session.renew().insert(PENDING, &pending)?,
                format::redirect("/login/two-factor")?,
            )
                .into_response()
        }
        Some(t) if t.must_enroll => (
            sign_in(session, pid, now)?.insert(MUST_ENROLL, &true)?,
            format::redirect(SETUP_PAGE)?,
        )
            .into_response(),
        // The panel requires 2FA: set it up first; `require_member` holds
        // every other page until then.
        _ if two_factors::required(&ctx.db, &key(ctx)?).await? => {
            (sign_in(session, pid, now)?, format::redirect(SETUP_PAGE)?).into_response()
        }
        _ => (sign_in(session, pid, now)?, format::redirect("/projects")?).into_response(),
    })
}

/// The audit row for a sign-in that opened a session.
fn signed_in_as(u: &users::Model) {
    super::audit::actor(u.email.clone());
    super::audit::action("sign in");
}

#[derive(Deserialize)]
pub struct CodeForm {
    pub code: String,
}

/// Whether a code step opened at `at` is still open at `now` (seconds).
#[must_use]
pub fn pending_is_fresh(at: i64, now: i64) -> bool {
    (0..PENDING_SECS).contains(&(now - at))
}

/// The member whose password just checked out, while the code step is open.
fn pending(session: &Session) -> Option<String> {
    let (pid, at) = session.get::<(String, i64)>(PENDING)?;
    pending_is_fresh(at, chrono::Utc::now().timestamp()).then_some(pid)
}

fn code_page(v: &Views, status: StatusCode, error: Option<&str>) -> Result<Response> {
    let html = format::render().view(v, "session/two_factor.html", data!({"error": error}))?;
    Ok((status, html).into_response())
}

async fn code_form(ViewEngine(v): ViewEngine<Views>, session: Session) -> Result<Response> {
    if pending(&session).is_none() {
        return format::redirect("/login");
    }
    code_page(&v, StatusCode::OK, None)
}

async fn check_code(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
    Form(form): Form<CodeForm>,
) -> Result<Response> {
    let Some(pid) = pending(&session) else {
        return format::redirect("/login");
    };
    let lockout = ctx.shared_store.get::<Lockout>().unwrap_or_default();
    let guard = format!("two-factor:{pid}");
    if lockout.attempt(&guard).is_err() {
        return code_page(&v, StatusCode::TOO_MANY_REQUESTS, Some(LOCKED));
    }
    // Removed meanwhile, or 2FA reset meanwhile: start over.
    let Ok(user) = users::Model::find_by_pid(&ctx.db, &pid).await else {
        return Ok((session.clear(), format::redirect("/login")?).into_response());
    };
    let Some(row) = two_factors::for_user(&ctx.db, user.id).await? else {
        return Ok((session.clear(), format::redirect("/login")?).into_response());
    };
    let key = key(&ctx)?;
    if !two_factors::verify(&ctx.db, &key, &row, &user.email, &form.code).await? {
        super::audit::actor(user.email);
        super::audit::action("sign-in failed: wrong code");
        return code_page(&v, StatusCode::UNAUTHORIZED, Some(WRONG_CODE));
    }
    lockout.reset(&guard);
    signed_in_as(&user);
    Ok((
        sign_in(session, pid, two_factors::now_ms())?,
        format::redirect("/projects")?,
    )
        .into_response())
}

async fn destroy(session: Session) -> Result<Response> {
    Ok((session.clear(), format::redirect("/login")?).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/login", get(new))
        .add("/login", post(create))
        .add("/login/two-factor", get(code_form))
        .add("/login/two-factor", post(check_code))
        .add("/logout", post(destroy))
}

fn is_public(path: &str) -> bool {
    matches!(path, "/login" | "/login/two-factor" | "/_ping" | "/_health" | "/_readiness")
        || path.starts_with("/static/")
        // Sign in with GitHub, Google or SSO; the callback checks its state.
        || path.starts_with("/login/sso/")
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
    // A terminal is a shell on the server, even when opened with a GET, and
    // runtime logs print whatever the App does, secrets included.
    let mut parts = path.split('/').skip(1);
    if parts.next() == Some("apps") {
        match parts.nth(1) {
            Some("terminal" | "logs") => return Role::Developer,
            // Moving from another platform is an Admin's, like importing.
            Some("migration") => return Role::Admin,
            _ => {}
        }
    }
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        Role::Viewer
    } else {
        Role::Developer
    }
}

const FORBIDDEN_PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Not allowed · Roolify</title>
<link rel="stylesheet" href="/static/vendor/evoheim-2.0.0.css">
<link rel="stylesheet" href="/static/flat.css"></head>
<body class="evh-base"><main class="login"><div class="evh-card">
<h1 class="evh-heading">Not allowed</h1><p class="evh-text">{why}</p>
<a class="evh-btn" href="/projects">Back to Projects</a>
</div></main></body></html>"#;

/// The 403 page a member gets for something their role cannot do. An htmx
/// request swaps its `<main>` over the page's, so a click that changes
/// nothing still says why; a plain request ignores the `HX-` headers.
#[must_use]
pub fn forbidden() -> Response {
    forbidden_because("Your role cannot do this. Ask an admin of this panel.")
}

/// The 403 page, saying `why`.
#[must_use]
pub fn forbidden_because(why: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("hx-retarget", "main"),
            ("hx-reselect", "main"),
            ("hx-reswap", "outerHTML"),
        ],
        FORBIDDEN_PAGE.replace("{why}", why),
    )
        .into_response()
}

tokio::task_local! {
    /// The signed-in member's role while their request runs.
    static ROLE: Role;
    /// The path of the member's request, for `here()` in a template.
    static PATH: String;
    /// The first projects the member can see, by name, for the sidebar.
    static PROJECTS: Vec<SideProject>;
    /// How many alerts are open, for the mark on the rail's Activity icon.
    static ALERTS: u64;
}

/// How many projects the sidebar lists before "All projects".
const SIDEBAR_PROJECTS: u64 = 8;

/// A sidebar project: `(slug, name, Apps as (slug, name))`.
type SideProject = (String, String, Vec<(String, String)>);

/// `here(path="/settings/alerts")` says whether the request is that page
/// or one under it (`exact=true`: only that page), to mark the sidebar.
///
/// `can(role="developer")` in a template: whether the member whose request
/// renders it has at least that role, so a page shows only the controls
/// they can use. False outside a member's request. The server still checks
/// every request; this only hides what would be refused.
pub fn register_template_functions(tera: &mut tera::Tera) {
    tera.register_function(
        "can",
        |kwargs: tera::Kwargs, _: &tera::State<'_>| -> tera::TeraResult<tera::Value> {
            let want: &str = kwargs.must_get("role")?;
            let min = Role::parse(want)
                .ok_or_else(|| tera::Error::message(format!("can(): unknown role {want}")))?;
            Ok(tera::Value::from(
                ROLE.try_with(|r| *r >= min).unwrap_or(false),
            ))
        },
    );
    tera.register_function(
        "sidebar_projects",
        |_: tera::Kwargs, _: &tera::State<'_>| -> tera::TeraResult<tera::Value> {
            let list = PROJECTS.try_with(Clone::clone).unwrap_or_default();
            Ok(tera::Value::from(
                list.into_iter()
                    .map(|(slug, name, apps)| {
                        let apps = apps
                            .into_iter()
                            .map(|(s, n)| {
                                tera::Value::from(vec![tera::Value::from(s), tera::Value::from(n)])
                            })
                            .collect::<Vec<_>>();
                        tera::Value::from(vec![
                            tera::Value::from(slug),
                            tera::Value::from(name),
                            tera::Value::from(apps),
                        ])
                    })
                    .collect::<Vec<_>>(),
            ))
        },
    );
    tera.register_function(
        "open_alerts",
        |_: tera::Kwargs, _: &tera::State<'_>| -> tera::TeraResult<tera::Value> {
            Ok(tera::Value::from(ALERTS.try_with(|n| *n).unwrap_or(0)))
        },
    );
    tera.register_function(
        "here",
        |kwargs: tera::Kwargs, _: &tera::State<'_>| -> tera::TeraResult<tera::Value> {
            let want: &str = kwargs.must_get("path")?;
            let exact: bool = kwargs.get("exact")?.unwrap_or(false);
            Ok(tera::Value::from(
                PATH.try_with(|p| here(p, want, exact)).unwrap_or(false),
            ))
        },
    );
}

/// Whether the request at `path` is the page `want`, or with `exact` unset,
/// one of the pages under it.
fn here(path: &str, want: &str, exact: bool) -> bool {
    path == want || (!exact && path.starts_with(want) && path[want.len()..].starts_with('/'))
}

/// Why a Developer is refused a change to a database with an open port.
pub const PUBLIC_PORT_OPEN: &str =
    "The public port is open; only an Admin can change this database.";

/// The 403 page when `role` may not act on `app`; see
/// [`crate::models::apps::Model::locked_for`].
#[must_use]
pub fn locked(role: Role, app: &crate::models::apps::Model) -> Option<Response> {
    app.locked_for(role)
        .then(|| forbidden_because(PUBLIC_PORT_OPEN))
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
    // Every request runs with its route and path values at hand, so the
    // project scope can be checked here for members and in
    // `api::authorized` for tokens.
    let (mut parts, body) = req.into_parts();
    let route = parts
        .extensions
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str().to_string());
    let params = axum::extract::RawPathParams::from_request_parts(&mut parts, &())
        .await
        .map(|p| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let req = Request::from_parts(parts, body);
    crate::scope::serve(route, params, gate(ctx, req, next)).await
}

async fn gate(ctx: AppContext, req: Request, next: Next) -> Response {
    if is_public(req.uri().path()) {
        return next.run(req).await;
    }
    let (mut parts, body) = req.into_parts();
    let Some(session) = Session::from_parts(&parts, &ctx).await.ok() else {
        return super::navigate(&parts.headers, "/login").into_response();
    };
    let user = match session.user_id() {
        Some(pid) => users::Model::find_by_pid(&ctx.db, &pid).await.ok(),
        None => None,
    };
    let Some(user) = user else {
        return super::navigate(&parts.headers, "/login").into_response();
    };
    if !session_current(&ctx, &session, &user).await {
        return (session.clear(), super::navigate(&parts.headers, "/login")).into_response();
    }
    if let Some(held) = enrollment_hold(&ctx, &session, &parts, &user).await {
        return held;
    }
    if user.role() < required_role(&parts.method, parts.uri.path()) {
        return forbidden();
    }
    let role = user.role();
    // Outside the member's projects: as if it did not exist.
    let access = crate::scope::Access::of_member(role, user.projects.as_deref());
    if !crate::scope::enter(&ctx.db, access).await.unwrap_or(false) {
        return Error::NotFound.into_response();
    }
    // Only now: a redirect away from a stale session changes nothing.
    super::audit::actor(user.email.clone());
    let path = parts.uri.path().to_string();
    let sidebar = sidebar_projects(&ctx).await;
    // Only an Admin reaches Activity, so only an Admin's page counts them.
    let alerts = if role >= Role::Admin {
        open_alerts(&ctx).await
    } else {
        0
    };
    parts.extensions.insert(user);
    ROLE.scope(
        role,
        PATH.scope(
            path,
            PROJECTS.scope(
                sidebar,
                ALERTS.scope(alerts, next.run(Request::from_parts(parts, body))),
            ),
        ),
    )
    .await
}

/// The member's first projects by name, each with its Apps by name, once
/// per name: the copy in the project's first environment (lowest id), with
/// previews left out. Empty when the query fails, so a page still renders.
async fn sidebar_projects(ctx: &AppContext) -> Vec<SideProject> {
    use crate::models::_entities::{app_groups, projects};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
    let Ok(list) = projects::Entity::find()
        .filter(crate::scope::filter(projects::Column::Id))
        .order_by_asc(projects::Column::Name)
        .limit(SIDEBAR_PROJECTS)
        .all(&ctx.db)
        .await
    else {
        return Vec::new();
    };
    let mut groups = app_groups::Entity::find()
        .filter(app_groups::Column::ProjectId.is_in(list.iter().map(|p| p.id)))
        .filter(app_groups::Column::PreviewOf.is_null())
        .order_by_asc(app_groups::Column::Name)
        .all(&ctx.db)
        .await
        .unwrap_or_default();
    // An App with no environment predates them and sits in the default one.
    groups.sort_by_key(|g| {
        (
            g.project_id,
            g.name.clone(),
            g.environment_id.unwrap_or(i64::MIN),
        )
    });
    groups.dedup_by(|b, a| a.project_id == b.project_id && a.name == b.name);
    list.into_iter()
        .map(|p| {
            let apps = groups
                .iter()
                .filter(|g| g.project_id == p.id)
                .map(|g| (g.slug.clone(), g.name.clone()))
                .collect();
            (p.slug, p.name, apps)
        })
        .collect()
}

/// Open alerts, counted. Zero when the query fails, so a page still renders.
async fn open_alerts(ctx: &AppContext) -> u64 {
    use crate::models::_entities::alerts;
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
    alerts::Entity::find()
        .filter(alerts::Column::ResolvedAt.is_null())
        .count(&ctx.db)
        .await
        .unwrap_or(0)
}

/// False for a session signed in before the member's 2FA was reset or
/// turned on, and on a database error (fail closed).
async fn session_current(ctx: &AppContext, session: &Session, user: &users::Model) -> bool {
    let at = session.get::<i64>(SIGNED_IN_AT);
    two_factors::session_valid(&ctx.db, user.id, at)
        .await
        .unwrap_or(false)
}

/// A member whose 2FA was reset, or who has none while the panel requires
/// it, reaches only the setup page and logout until they enroll. A database
/// error holds them too (fail closed).
async fn enrollment_hold(
    ctx: &AppContext,
    session: &Session,
    parts: &Parts,
    user: &users::Model,
) -> Option<Response> {
    let path = parts.uri.path();
    let open = path == SETUP_PAGE || path.starts_with("/settings/security/") || path == "/logout";
    if open {
        return None;
    }
    let held = session.get::<bool>(MUST_ENROLL) == Some(true)
        || match key(ctx) {
            Ok(k) => two_factors::missing(&ctx.db, &k, user.id)
                .await
                .unwrap_or(true),
            Err(_) => true,
        };
    held.then(|| super::navigate(&parts.headers, SETUP_PAGE).into_response())
}

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}
