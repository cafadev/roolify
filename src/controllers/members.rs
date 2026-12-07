//! Settings > Members: invite people by email with a role, and remove them.
//! An invite link (`/invite/<token>`) lets the person set their password.

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use super::session::{sign_in, Member};
use crate::{
    models::{
        _entities::{projects, two_factors, users as users_entity},
        invites, two_factors as two_factors_model,
        users::{self, Role},
    },
    notify::{self, Event, Message},
    scope::Access,
    secrets::SecretKey,
    settings::Settings,
    tasks::create_admin::MIN_PASSWORD,
    views::Views,
};

const NO_LONGER_VALID: &str = "This invite is no longer valid.";
const PICK_A_PROJECT: &str = "Pick at least one project, or All projects.";

/// Every project, `checked` when `access` names it, for `_scope.html`.
pub(crate) async fn project_choices(
    ctx: &AppContext,
    access: &Access,
) -> Result<Vec<serde_json::Value>> {
    let only = matches!(access, Access::Only(_));
    Ok(projects::Entity::find()
        .order_by_asc(projects::Column::Name)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|p| json!({"id": p.id, "name": p.name, "checked": only && access.allows(p.id)}))
        .collect())
}

/// The access a `_scope.html` form chose: every project, or the existing
/// ones it ticked. `Err` says why it cannot be saved.
pub(crate) async fn chosen(
    ctx: &AppContext,
    scope: &str,
    ticked: &[i64],
) -> Result<std::result::Result<Access, &'static str>> {
    if scope != "only" {
        return Ok(Ok(Access::All));
    }
    let ids: Vec<i64> = projects::Entity::find()
        .filter(projects::Column::Id.is_in(ticked.to_vec()))
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|p| p.id)
        .collect();
    Ok(if ids.is_empty() {
        Err(PICK_A_PROJECT)
    } else {
        Ok(Access::Only(ids))
    })
}

/// What the members page says above the list.
#[derive(Default)]
struct Notice<'a> {
    error: Option<&'a str>,
    sent: Option<&'a str>,
    /// The email whose earlier pending invite this one replaced.
    replaced: Option<&'a str>,
    /// The link to copy when it could not be emailed, and why.
    link: Option<(&'a str, &'a str)>,
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    me: &users::Model,
    n: Notice<'_>,
    status: StatusCode,
) -> Result<Response> {
    let with_2fa: Vec<i64> = two_factors::Entity::find()
        .filter(two_factors::Column::Enabled.eq(true))
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|t| t.user_id)
        .collect();
    let names: std::collections::HashMap<i64, String> = projects::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect();
    let reach = |role: Role, raw: Option<&str>| match Access::of_member(role, raw) {
        Access::All => "All projects".to_string(),
        Access::Only(ids) => {
            let mut n: Vec<&str> = ids
                .iter()
                .filter_map(|i| names.get(i).map(String::as_str))
                .collect();
            n.sort_unstable();
            if n.is_empty() {
                "No project".into()
            } else {
                n.join(", ")
            }
        }
    };
    let members: Vec<_> = users_entity::Entity::find()
        .order_by_asc(users_entity::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|m| {
            json!({
                "pid": m.pid.to_string(), "email": m.email, "name": m.name,
                "role": m.role().as_str(), "you": m.id == me.id,
                "two_factor": with_2fa.contains(&m.id),
                "projects": reach(m.role(), m.projects.as_deref()),
            })
        })
        .collect();
    let invites: Vec<_> = invites::pending(&ctx.db)
        .await?
        .into_iter()
        .map(|i| {
            json!({
                "id": i.id, "email": i.email, "role": i.role,
                "expires": i.expires_at.format("%Y-%m-%d").to_string(),
            })
        })
        .collect();
    let roles: Vec<_> = Role::ALL.iter().map(|r| r.as_str()).collect();
    let required = two_factors_model::required(&ctx.db, &key(ctx)?).await?;
    let without_2fa = members.iter().filter(|m| m["two_factor"] != true).count();
    let mut res = format::render().view(
        v,
        "settings/members.html",
        data!({
            "section": "members", "members": members, "invites": invites, "roles": roles,
            "require_2fa": required,
            "without_2fa": without_2fa,
            "error": n.error, "sent": n.sent, "replaced": n.replaced,
            "link": n.link.map(|l| l.0), "link_reason": n.link.map(|l| l.1),
        }),
    )?;
    if n.link.is_some() {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    *res.status_mut() = status;
    Ok(res)
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
) -> Result<Response> {
    page(&ctx, &v, &me, Notice::default(), StatusCode::OK).await
}

/// The invite form, opened in the drawer from the Members page. After an
/// invite it says what happened: emailed, or the link to copy.
fn invite_page(
    v: &Views,
    f: &InviteForm,
    choices: &[serde_json::Value],
    n: &Notice<'_>,
    status: StatusCode,
) -> Result<Response> {
    let roles: Vec<_> = Role::ALL.iter().map(|r| r.as_str()).collect();
    let done = n.error.is_none() && (n.sent.is_some() || n.link.is_some());
    let mut res = super::settings::form_page(
        v,
        "settings/invite_new.html",
        "members",
        json!({
            "roles": roles, "email": f.email, "role": if f.role.is_empty() { "developer" } else { f.role.as_str() },
            "done": done, "sent": n.sent, "replaced": n.replaced,
            "link": n.link.map(|l| l.0), "link_reason": n.link.map(|l| l.1),
            "project_choices": choices, "scope_only": f.scope == "only",
        }),
        n.error,
        status,
    )?;
    if n.link.is_some() {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(res)
}

async fn new_invite(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let f = InviteForm::default();
    let choices = project_choices(&ctx, &Access::All).await?;
    invite_page(&v, &f, &choices, &Notice::default(), StatusCode::OK)
}

#[derive(Deserialize, Default)]
struct InviteForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: String,
    /// `all` or `only`; see `_scope.html`.
    #[serde(default)]
    scope: String,
    #[serde(default)]
    projects: Vec<i64>,
}

/// The panel's address for links: the configured one, else the host and
/// scheme this request came in on, as the proxy in front reports them.
fn base_url(ctx: &AppContext, headers: &HeaderMap) -> String {
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok());
    let scheme = match get("x-forwarded-proto") {
        Some("https") => "https",
        _ => "http",
    };
    ctx.shared_store
        .get::<Settings>()
        .and_then(|s| notify::panel_url(&s))
        .or_else(|| get(header::HOST.as_str()).map(|h| format!("{scheme}://{h}")))
        .unwrap_or_default()
}

async fn invite(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    axum_extra::extract::Form(f): axum_extra::extract::Form<InviteForm>,
) -> Result<Response> {
    let email = f.email.trim().to_lowercase();
    let choices = project_choices(&ctx, &Access::All).await?;
    let refuse = |msg| {
        let n = Notice {
            error: Some(msg),
            ..Default::default()
        };
        invite_page(&v, &f, &choices, &n, StatusCode::UNPROCESSABLE_ENTITY)
    };
    if email.parse::<lettre::Address>().is_err() {
        return refuse("Enter a valid email address.");
    }
    let Some(role) = Role::parse(&f.role) else {
        return refuse("Choose Admin, Developer or Viewer.");
    };
    if users::Model::find_by_email(&ctx.db, &email).await.is_ok() {
        return refuse("That person is already a member.");
    }
    // An Admin reaches every project whatever the form says.
    let access = match (role, chosen(&ctx, &f.scope, &f.projects).await?) {
        (Role::Admin, _) => Access::All,
        (_, Ok(a)) => a,
        (_, Err(why)) => return refuse(why),
    };
    let (_, token, replaced) =
        invites::create_scoped(&ctx.db, &email, role, access.to_column()).await?;
    super::audit::target(format!("{email} as {}", role.as_str()));
    let link = format!("{}/invite/{token}", base_url(&ctx, &headers));
    let m = Message {
        event: Event::MemberInvited,
        title: "You are invited to Roolify".into(),
        text: format!(
            "{} invited you as {}. Open the link within {} days to set your password.",
            me.email,
            role.as_str(),
            invites::VALID_DAYS
        ),
        url: Some(link.clone()),
    };
    let mut n = match notify::email_to(&ctx, &email, &m).await {
        Ok(true) => Notice {
            sent: Some(&email),
            ..Default::default()
        },
        Ok(false) => Notice {
            link: Some((&link, "No email channel is set up in Alerts")),
            ..Default::default()
        },
        Err(e) => {
            tracing::warn!(error = %e, "could not email an invite");
            Notice {
                link: Some((&link, "The email could not be sent")),
                ..Default::default()
            }
        }
    };
    n.replaced = replaced.then_some(email.as_str());
    invite_page(&v, &f, &choices, &n, StatusCode::OK)
}

#[derive(Deserialize, Default)]
struct AccessForm {
    #[serde(default)]
    role: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    projects: Vec<i64>,
}

/// The access drawer: a member's role and the projects they reach.
fn access_page(
    v: &Views,
    user: &users::Model,
    f: &AccessForm,
    choices: &[serde_json::Value],
    error: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let roles: Vec<_> = Role::ALL.iter().map(|r| r.as_str()).collect();
    super::settings::form_page(
        v,
        "settings/member_access.html",
        "members",
        json!({
            "pid": user.pid.to_string(), "email": user.email, "roles": roles, "role": f.role,
            "project_choices": choices, "scope_only": f.scope == "only",
        }),
        error,
        status,
    )
}

async fn edit_access(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(pid): Path<String>,
) -> Result<Response> {
    let user = users::Model::find_by_pid(&ctx.db, &pid)
        .await
        .map_err(|_| Error::NotFound)?;
    let access = Access::parse(user.projects.as_deref());
    let f = AccessForm {
        role: user.role().as_str().into(),
        scope: if access == Access::All { "all" } else { "only" }.into(),
        projects: Vec::new(),
    };
    let choices = project_choices(&ctx, &access).await?;
    access_page(&v, &user, &f, &choices, None, StatusCode::OK)
}

async fn save_access(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(pid): Path<String>,
    axum_extra::extract::Form(f): axum_extra::extract::Form<AccessForm>,
) -> Result<Response> {
    let user = users::Model::find_by_pid(&ctx.db, &pid)
        .await
        .map_err(|_| Error::NotFound)?;
    super::audit::target(user.email.clone());
    let picked = chosen(&ctx, &f.scope, &f.projects).await?;
    let shown = picked.clone().unwrap_or(Access::Only(f.projects.clone()));
    let choices = project_choices(&ctx, &shown).await?;
    let refuse = |why| {
        access_page(
            &v,
            &user,
            &f,
            &choices,
            Some(why),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
    };
    let Some(role) = Role::parse(&f.role) else {
        return refuse("Choose Admin, Developer or Viewer.");
    };
    let access = match (role, picked) {
        (Role::Admin, _) => Access::All,
        (_, Ok(a)) => a,
        (_, Err(why)) => return refuse(why),
    };
    if !users::Model::set_access(&ctx.db, user.id, role, access.to_column()).await? {
        return refuse("This is the last admin: make someone else an admin first.");
    }
    format::redirect("/settings/members")
}

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

#[derive(Deserialize)]
struct RequireForm {
    #[serde(default)]
    on: String,
}

/// "Require 2FA for everyone". Only an Admin who has 2FA on may turn it on,
/// so the switch never holds the person who flips it.
async fn require_two_factor(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Form(f): Form<RequireForm>,
) -> Result<Response> {
    let on = f.on == "true";
    let mine = two_factors_model::for_user(&ctx.db, me.id)
        .await?
        .is_some_and(|t| t.enabled);
    if on && !mine {
        let n = Notice {
            error: Some("Turn on 2FA for yourself first, in Settings > Security."),
            ..Default::default()
        };
        return page(&ctx, &v, &me, n, StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    two_factors_model::set_required(&ctx.db, &key(&ctx)?, on).await?;
    format::redirect("/settings/members")
}

async fn revoke_invite(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    if let Some(i) = invites::Entity::find_by_id(id).one(&ctx.db).await? {
        super::audit::target(i.email);
    }
    invites::Entity::delete_by_id(id).exec(&ctx.db).await?;
    format::redirect("/settings/members")
}

async fn remove(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path(pid): Path<String>,
) -> Result<Response> {
    let Ok(user) = users::Model::find_by_pid(&ctx.db, &pid).await else {
        return format::redirect("/settings/members");
    };
    super::audit::target(user.email.clone());
    if !users::Model::remove(&ctx.db, user.id).await? {
        let n = Notice {
            error: Some("You cannot remove the last admin."),
            ..Default::default()
        };
        return page(&ctx, &v, &me, n, StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    format::redirect(if user.id == me.id {
        "/login"
    } else {
        "/settings/members"
    })
}

fn accept_page(
    v: &Views,
    status: StatusCode,
    token: &str,
    email: Option<&str>,
    error: Option<&str>,
) -> Result<Response> {
    let html = format::render().view(
        v,
        "session/invite.html",
        data!({"token": token, "email": email, "error": error}),
    )?;
    Ok((status, html).into_response())
}

async fn open(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(token): Path<String>,
) -> Result<Response> {
    match invites::find_valid(&ctx.db, &token).await? {
        Some(i) => accept_page(&v, StatusCode::OK, &token, Some(&i.email), None),
        None => accept_page(&v, StatusCode::GONE, "", None, Some(NO_LONGER_VALID)),
    }
}

#[derive(Deserialize)]
struct AcceptForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    password: String,
}

async fn accept(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
    Path(token): Path<String>,
    Form(f): Form<AcceptForm>,
) -> Result<Response> {
    let Some(invite) = invites::find_valid(&ctx.db, &token).await? else {
        return accept_page(&v, StatusCode::GONE, "", None, Some(NO_LONGER_VALID));
    };
    let again = |msg| {
        accept_page(
            &v,
            StatusCode::UNPROCESSABLE_ENTITY,
            &token,
            Some(&invite.email),
            Some(msg),
        )
    };
    let name = f.name.trim();
    if name.chars().count() < 2 {
        return again("Enter your name.");
    }
    if f.password.chars().count() < MIN_PASSWORD {
        return again("The password must be at least 12 characters.");
    }
    let user = match invites::accept(&ctx.db, &token, name, &f.password).await {
        Ok(Some(u)) => u,
        Ok(None) => return accept_page(&v, StatusCode::GONE, "", None, Some(NO_LONGER_VALID)),
        Err(e) => return Err(e.into()),
    };
    // The path holds the invite's token: name the member instead.
    super::audit::actor(user.email.clone());
    super::audit::action(format!("joined as {}", user.role().as_str()));
    super::audit::target(user.email.clone());
    Ok((
        sign_in(session, user.pid.to_string(), two_factors_model::now_ms())?,
        format::redirect("/projects")?,
    )
        .into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/members", get(show))
        .add("/settings/members/invites", post(invite))
        .add("/settings/members/invites/new", get(new_invite))
        .add(
            "/settings/members/require-two-factor",
            post(require_two_factor),
        )
        .add("/settings/members/invites/{id}/delete", post(revoke_invite))
        .add("/settings/members/{pid}/delete", post(remove))
        .add("/settings/members/{pid}/access", get(edit_access))
        .add("/settings/members/{pid}/access", post(save_access))
        .add("/invite/{token}", get(open))
        .add("/invite/{token}", post(accept))
}
