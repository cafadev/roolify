//! Sign in with GitHub, Google or SSO, and Settings > Sign-in where an Admin
//! sets them up. A provider vouches for an email; it signs in the member with
//! that email, or redeems a pending invite to it. Nobody else gets in, so a
//! provider can never create a member, let alone an Admin.

use std::sync::Arc;

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use super::session::{after_first_factor, page, LOCKED};
use crate::{
    lockout::Lockout,
    models::{invites, users},
    secrets::SecretKey,
    settings::Settings,
    sso::{self, Config, Flow, IdentityProvider, Provider},
    views::Views,
};

/// Session key holding the flow between the start and the callback.
const FLOW: &str = "sso_flow";
const EXPIRED: &str = "This sign-in expired. Start again.";
const NOT_A_MEMBER: &str =
    "No member of this panel has that email. Ask an admin of this panel for an invite.";
const NO_PANEL_URL: &str = "Set a panel domain or public IP first: the provider sends members back to the panel's address.";

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

/// The callback to register with `p`, from the panel's configured address
/// only: a request's Host header is the sender's to choose.
fn callback_url(ctx: &AppContext, p: Provider) -> Option<String> {
    let s = ctx.shared_store.get::<Settings>()?;
    crate::notify::panel_url(&s).map(|u| format!("{u}/login/sso/{}/callback", p.slug()))
}

async fn start(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    session: Session,
) -> Result<Response> {
    let Some(p) = Provider::parse(&slug) else {
        return not_found();
    };
    let Some(c) = sso::load(&ctx.db, &key(&ctx)?, p).await? else {
        return not_found();
    };
    let Some(redirect_uri) = callback_url(&ctx, p) else {
        return page(&ctx, &v, StatusCode::CONFLICT, Some(NO_PANEL_URL), "").await;
    };
    let flow = Flow {
        provider: slug,
        state: sso::random_token()?,
        verifier: sso::random_token()?,
        at: chrono::Utc::now().timestamp(),
    };
    let url = sso::authorize_url(p, &c, &redirect_uri, &flow.state, &flow.verifier)?;
    Ok((session.insert(FLOW, &flow)?, format::redirect(&url)?).into_response())
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    session: Session,
    Query(q): Query<CallbackQuery>,
) -> Result<Response> {
    // One use: the flow leaves the session whatever happens next.
    let flow = session.get::<Flow>(FLOW);
    let session = session.remove(FLOW);
    let refuse = |status: StatusCode, msg: String| {
        let (ctx, v) = (ctx.clone(), v.clone());
        async move { page(&ctx, &v, status, Some(&msg), "").await }
    };
    let Some(p) = Provider::parse(&slug) else {
        return not_found();
    };
    let now = chrono::Utc::now().timestamp();
    let Some(flow) = flow.filter(|f| f.matches(&slug, q.state.as_deref(), now)) else {
        let res = refuse(StatusCode::BAD_REQUEST, EXPIRED.into()).await?;
        return Ok((session, res).into_response());
    };
    let failed = format!("Could not sign in with {}.", p.label());
    let (Some(code), None) = (q.code.as_deref(), q.error.as_deref()) else {
        return Ok((session, refuse(StatusCode::UNAUTHORIZED, failed).await?).into_response());
    };
    let (Some(c), Some(redirect_uri)) = (
        sso::load(&ctx.db, &key(&ctx)?, p).await?,
        callback_url(&ctx, p),
    ) else {
        return Ok((session, refuse(StatusCode::UNAUTHORIZED, failed).await?).into_response());
    };
    let idp = ctx
        .shared_store
        .get::<Arc<dyn IdentityProvider>>()
        .ok_or_else(|| Error::string("identity provider missing from the shared store"))?;
    let who = match idp
        .identity(p, &c, code, &redirect_uri, &flow.verifier)
        .await
    {
        Ok(Some(who)) => who,
        Ok(None) => {
            let msg = format!("Your {} account has no verified email.", p.label());
            return Ok((session, refuse(StatusCode::FORBIDDEN, msg).await?).into_response());
        }
        Err(e) => {
            // The seam's errors name the step and status only.
            tracing::warn!(provider = p.slug(), error = %e, "sign-in provider failed");
            return Ok((session, refuse(StatusCode::BAD_GATEWAY, failed).await?).into_response());
        }
    };
    if !c.allows(&who.email) {
        let msg = format!(
            "Your email's domain is not allowed to sign in with {}.",
            p.label()
        );
        return Ok((session, refuse(StatusCode::FORBIDDEN, msg).await?).into_response());
    }
    let lockout = ctx.shared_store.get::<Lockout>().unwrap_or_default();
    if lockout.attempt(&who.email).is_err() {
        let res = refuse(StatusCode::TOO_MANY_REQUESTS, LOCKED.into()).await?;
        return Ok((session, res).into_response());
    }
    let user = match users::Model::find_by_email(&ctx.db, &who.email).await {
        Ok(u) => Some(u),
        Err(_) => {
            // Signs in only through the provider: nobody knows this password.
            let password = sso::random_token()?;
            invites::accept_for_email(&ctx.db, &who.email, &display_name(&who), &password).await?
        }
    };
    let Some(user) = user else {
        let res = refuse(StatusCode::FORBIDDEN, NOT_A_MEMBER.into()).await?;
        return Ok((session, res).into_response());
    };
    lockout.reset(&who.email);
    after_first_factor(&ctx, session, &user).await
}

/// Longest member name taken from a provider.
const NAME_CHARS: usize = 64;

/// The provider's name for the person, else their email's local part, cut
/// to [`NAME_CHARS`].
fn display_name(who: &sso::Identity) -> String {
    let long_enough = |n: &str| n.chars().count() >= 2;
    who.name
        .as_deref()
        .map(str::trim)
        .filter(|n| long_enough(n))
        .or_else(|| who.email.split('@').next().filter(|n| long_enough(n)))
        .unwrap_or(&who.email)
        .chars()
        .take(NAME_CHARS)
        .collect()
}

/// One provider as the Sign-in page and its form show it.
async fn provider_view(
    ctx: &AppContext,
    key: &SecretKey,
    p: Provider,
) -> Result<serde_json::Value> {
    let c = sso::load(&ctx.db, key, p).await?;
    Ok(data!({
        "slug": p.slug(),
        "label": p.label(),
        "oidc": p == Provider::Oidc,
        "saved": c.is_some(),
        "client_id": c.as_ref().map(|c| c.client_id.clone()),
        "authorize_url": c.as_ref().map(|c| c.authorize_url.clone()),
        "token_url": c.as_ref().map(|c| c.token_url.clone()),
        "userinfo_url": c.as_ref().map(|c| c.userinfo_url.clone()),
        "allowed_domains": c.as_ref().map(|c| c.allowed_domains.join(", ")),
        "callback": callback_url(ctx, p),
    }))
}

async fn settings_page(ctx: &AppContext, v: &Views) -> Result<Response> {
    let key = key(ctx)?;
    let mut providers = Vec::new();
    for p in Provider::ALL {
        providers.push(provider_view(ctx, &key, p).await?);
    }
    format::render().view(
        v,
        "settings/sign_in.html",
        data!({"section": "sign-in", "providers": providers, "no_panel_url": NO_PANEL_URL}),
    )
}

/// A provider's form: a page of its own, which the Sign-in page opens in
/// the drawer.
async fn form_page(
    ctx: &AppContext,
    v: &Views,
    p: Provider,
    status: StatusCode,
    notice: Option<&str>,
) -> Result<Response> {
    let provider = provider_view(ctx, &key(ctx)?, p).await?;
    let html = format::render().view(
        v,
        "settings/sign_in_form.html",
        data!({"section": "sign-in", "p": provider, "notice": notice, "no_panel_url": NO_PANEL_URL}),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    settings_page(&ctx, &v).await
}

async fn edit(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let Some(p) = Provider::parse(&slug) else {
        return not_found();
    };
    form_page(&ctx, &v, p, StatusCode::OK, None).await
}

/// No `Debug`: it carries the client secret.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ProviderForm {
    client_id: String,
    client_secret: String,
    authorize_url: String,
    token_url: String,
    userinfo_url: String,
    allowed_domains: String,
}

/// The client to save, or why not. A blank secret keeps the saved one.
fn validate(p: Provider, f: ProviderForm, saved: Option<Config>) -> Result<Config, &'static str> {
    let client_id = f.client_id.trim().to_string();
    if client_id.is_empty() {
        return Err("Enter the client ID.");
    }
    let client_secret = match (f.client_secret.trim(), saved) {
        ("", Some(s)) => s.client_secret,
        ("", None) => return Err("Enter the client secret."),
        (s, _) => s.to_string(),
    };
    let mut c = Config {
        client_id,
        client_secret,
        allowed_domains: sso::parse_domains(&f.allowed_domains)?,
        ..Config::default()
    };
    if p == Provider::Oidc {
        let urls = [&f.authorize_url, &f.token_url, &f.userinfo_url];
        if !urls.iter().all(|u| sso::is_https(u)) {
            return Err("The authorize, token and userinfo URLs must be full https:// URLs.");
        }
        c.authorize_url = f.authorize_url.trim().to_string();
        c.token_url = f.token_url.trim().to_string();
        c.userinfo_url = f.userinfo_url.trim().to_string();
    }
    Ok(c)
}

async fn save(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Form(f): Form<ProviderForm>,
) -> Result<Response> {
    let Some(p) = Provider::parse(&slug) else {
        return not_found();
    };
    let key = key(&ctx)?;
    let saved = sso::load(&ctx.db, &key, p).await?;
    match validate(p, f, saved) {
        Ok(c) => {
            sso::save(&ctx.db, &key, p, &c).await?;
            format::redirect("/settings/sign-in")
        }
        Err(msg) => form_page(&ctx, &v, p, StatusCode::UNPROCESSABLE_ENTITY, Some(msg)).await,
    }
}

async fn remove(State(ctx): State<AppContext>, Path(slug): Path<String>) -> Result<Response> {
    let Some(p) = Provider::parse(&slug) else {
        return not_found();
    };
    sso::delete(&ctx.db, p).await?;
    format::redirect("/settings/sign-in")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/login/sso/{provider}", get(start))
        .add("/login/sso/{provider}/callback", get(callback))
        .add("/settings/sign-in", get(show))
        .add("/settings/sign-in/{provider}", get(edit))
        .add("/settings/sign-in/{provider}", post(save))
        .add("/settings/sign-in/{provider}/delete", post(remove))
}
