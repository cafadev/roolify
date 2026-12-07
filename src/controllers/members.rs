//! Settings > Members: invite people by email with a role, and remove them.
//! An invite link (`/invite/<token>`) lets the person set their password.

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use super::session::{sign_in, Member};
use crate::{
    models::{
        _entities::{two_factors, users as users_entity},
        invites, two_factors as two_factors_model,
        users::{self, Role},
    },
    notify::{self, Event, Message},
    secrets::SecretKey,
    settings::Settings,
    tasks::create_admin::MIN_PASSWORD,
    views::Views,
};

const NO_LONGER_VALID: &str = "This invite is no longer valid.";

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
fn invite_page(v: &Views, f: &InviteForm, n: &Notice<'_>, status: StatusCode) -> Result<Response> {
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

async fn new_invite(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    let f = InviteForm {
        email: String::new(),
        role: String::new(),
    };
    invite_page(&v, &f, &Notice::default(), StatusCode::OK)
}

#[derive(Deserialize)]
struct InviteForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: String,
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
    Form(f): Form<InviteForm>,
) -> Result<Response> {
    let email = f.email.trim().to_lowercase();
    let refuse = |msg| {
        let n = Notice {
            error: Some(msg),
            ..Default::default()
        };
        invite_page(&v, &f, &n, StatusCode::UNPROCESSABLE_ENTITY)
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
    let (_, token, replaced) = invites::create(&ctx.db, &email, role).await?;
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
    invite_page(&v, &f, &n, StatusCode::OK)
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
        .add("/invite/{token}", get(open))
        .add("/invite/{token}", post(accept))
}
