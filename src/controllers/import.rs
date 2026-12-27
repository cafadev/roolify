//! Settings > Import: read another platform, preview what it becomes,
//! make what the Admin picks, on this server or one it manages. Admin-only
//! through `/settings`. A credential is used for the one read and dropped;
//! variable values never reach the browser.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::session::Member;
use crate::{
    import::{self, caprover, dokku, dokploy, Plan, Source},
    models::servers,
    views::Views,
};

async fn page(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    let sources: Vec<_> = import::Source::ALL
        .into_iter()
        .filter(|s| s.available())
        .map(|s| serde_json::json!({"key": s.as_str(), "title": s.title(), "summary": s.summary(), "blurb": s.blurb()}))
        .collect();
    format::render().view(
        &v,
        "settings/import.html",
        data!({"section": "import", "sources": sources}),
    )
}

async fn form_view(
    ctx: &AppContext,
    v: &Views,
    url: &str,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let servers: Vec<_> = servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
        .collect();
    super::settings::form_page(
        v,
        "settings/coolify.html",
        "import",
        serde_json::json!({"url": url, "servers": servers}),
        notice,
        status,
    )
}

async fn form(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    form_view(&ctx, &v, "", None, StatusCode::OK).await
}

#[derive(Deserialize)]
struct ReadForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    token: String,
    /// The server Coolify's Apps run on, for the Coolify read: its sslip.io
    /// names stay.
    #[serde(default)]
    server: String,
}

async fn read(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<ReadForm>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let server: Option<i64> = f.server.trim().parse().ok();
    let fields = import::Fields {
        url: f.url,
        token: f.token,
        server,
        ..import::Fields::default()
    };
    let plan = match import::read(&ctx, Source::Coolify, &fields).await? {
        Ok(p) => p,
        Err(why) => {
            return form_view(
                &ctx,
                &v,
                &fields.url,
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    };
    let id = import::keep(me.id, plan);
    let q = server.map(|s| format!("?server={s}")).unwrap_or_default();
    super::navigate(&headers, &format!("/settings/import/coolify/{id}{q}"))
}

fn dokploy_view(
    v: &Views,
    url: &str,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    super::settings::form_page(
        v,
        "settings/dokploy.html",
        "import",
        serde_json::json!({"url": url}),
        notice,
        status,
    )
}

async fn dokploy_form(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    dokploy_view(&v, "", None, StatusCode::OK)
}

/// The API key in `token` is used for this read and dropped.
async fn dokploy_read(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<ReadForm>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let refused =
        |why: String| dokploy_view(&v, &f.url, Some(&why), StatusCode::UNPROCESSABLE_ENTITY);
    let base = match dokploy::base_url(&f.url) {
        Ok(b) => b,
        Err(why) => return refused(why),
    };
    let inventory = match dokploy::read(base, &f.token).await {
        Ok(i) => i,
        Err(why) => return refused(why),
    };
    let mut plan = dokploy::plan(inventory);
    import::settle(&ctx.db, &mut plan).await?;
    let id = import::keep(me.id, plan);
    super::navigate(&headers, &format!("/settings/import/dokploy/{id}"))
}

fn repo_view(
    v: &Views,
    f: &RepoForm,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    super::settings::form_page(
        v,
        "settings/repo_import.html",
        "import",
        serde_json::json!({"url": f.url, "branch": f.branch}),
        notice,
        status,
    )
}

#[derive(Deserialize, Default)]
struct RepoForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    branch: String,
}

async fn repo_form(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    repo_view(&v, &RepoForm::default(), None, StatusCode::OK)
}

/// Clone the repository shallow and read its platform files.
async fn repo_read(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<RepoForm>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let mut plan = match import::repo::load(&ctx, &f.url, &f.branch).await? {
        Ok(p) => p,
        Err(why) => return repo_view(&v, &f, Some(&why), StatusCode::UNPROCESSABLE_ENTITY),
    };
    import::settle(&ctx.db, &mut plan).await?;
    let id = import::keep(me.id, plan);
    super::navigate(&headers, &format!("/settings/import/repo/{id}"))
}

async fn dokku_view(
    ctx: &AppContext,
    v: &Views,
    server: &str,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let servers: Vec<serde_json::Value> = servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
        .collect();
    super::settings::form_page(
        v,
        "settings/dokku.html",
        "import",
        serde_json::json!({"servers": servers, "server": server}),
        notice,
        status,
    )
}

async fn dokku_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    dokku_view(&ctx, &v, "", None, StatusCode::OK).await
}

#[derive(Deserialize)]
struct DokkuForm {
    /// A server's id; empty for the panel host.
    #[serde(default)]
    server: String,
}

async fn dokku_read(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<DokkuForm>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let server = match f.server.trim() {
        "" => None,
        s => match s.parse::<i64>() {
            Ok(id) => Some(id),
            Err(_) => {
                return dokku_view(
                    &ctx,
                    &v,
                    "",
                    Some("Pick a server."),
                    StatusCode::UNPROCESSABLE_ENTITY,
                )
                .await
            }
        },
    };
    let mut plan = match dokku::plan_from(&ctx, server).await {
        Ok(p) => p,
        Err(why) => {
            return dokku_view(
                &ctx,
                &v,
                &f.server,
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    };
    import::settle(&ctx.db, &mut plan).await?;
    let id = import::keep(me.id, plan);
    super::navigate(&headers, &format!("/settings/import/dokku/{id}"))
}

fn caprover_view(
    v: &Views,
    url: &str,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    super::settings::form_page(
        v,
        "settings/caprover.html",
        "import",
        serde_json::json!({"url": url}),
        notice,
        status,
    )
}

async fn caprover_form(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    caprover_view(&v, "", None, StatusCode::OK)
}

#[derive(Deserialize)]
struct CapRoverForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    otp: String,
}

/// Log in to CapRover once; the password goes to its login call and is
/// dropped there.
async fn caprover_read(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<CapRoverForm>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let CapRoverForm { url, password, otp } = f;
    let refused =
        |why: String| caprover_view(&v, &url, Some(&why), StatusCode::UNPROCESSABLE_ENTITY);
    let base = match caprover::base_url(&url) {
        Ok(b) => b,
        Err(why) => return refused(why),
    };
    let inventory = match caprover::read(base, password, &otp).await {
        Ok(i) => i,
        Err(why) => return refused(why),
    };
    let mut plan = caprover::plan(inventory);
    import::settle(&ctx.db, &mut plan).await?;
    let id = import::keep(me.id, plan);
    super::navigate(&headers, &format!("/settings/import/caprover/{id}"))
}

/// The plan in the URL, if it is this Admin's and read from `source`;
/// `take` takes it out of the store, once it is known to match.
fn plan_of(me: i64, source: &str, id: &str, take: bool) -> Result<Plan> {
    match import::peek(me, id) {
        Some(p) if p.source.as_str() == source => {
            if take {
                import::take(me, id).ok_or(Error::NotFound)
            } else {
                Ok(p)
            }
        }
        _ => Err(Error::NotFound),
    }
}

async fn preview(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path((source, id)): Path<(String, String)>,
    Query(at): Query<std::collections::HashMap<String, String>>,
) -> Result<Response> {
    let plan = plan_of(me.id, &source, &id, false)?;
    // The server picked when reading, picked again here.
    let picked: Option<i64> = at.get("server").and_then(|s| s.parse().ok());
    let copyable = crate::migrate::copyable(&ctx, &plan).await;
    // Checked by default when the container runs on a server Roolify manages.
    let adoptable: serde_json::Map<String, serde_json::Value> =
        crate::adopt::adoptable(&ctx, &plan)
            .await
            .into_iter()
            .map(|(k, s)| (k, serde_json::json!({"remote": s.is_some()})))
            .collect();
    let servers: Vec<_> = crate::models::servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
        .collect();
    let app_groups: Vec<String> = crate::models::groups::Entity::find()
        .filter(crate::models::groups::Column::PreviewOf.is_null())
        .order_by_asc(crate::models::groups::Column::Slug)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|g| g.slug)
        .collect();
    format::render().view(
        &v,
        "settings/import_preview.html",
        data!({"app_groups": app_groups,
            "section": "import", "id": id, "source": source, "label": plan.source.label(),
            "host": plan.host, "items": plan.items, "skipped": plan.skipped, "servers": servers,
            "copyable": copyable, "adoptable": adoptable, "picked": picked,
        }),
    )
}

#[derive(Deserialize)]
struct Picks {
    #[serde(default)]
    pick: Vec<String>,
    /// Every item that picks its App, by key, and beside it that App.
    #[serde(default)]
    item: Vec<String>,
    #[serde(default)]
    app: Vec<String>,
    /// Where to make them, by id; empty: this server.
    #[serde(default)]
    server: String,
    /// Databases whose data to copy from Coolify's container, by key.
    #[serde(default)]
    copy: Vec<String>,
    /// Databases to adopt in place instead of making, by key.
    #[serde(default)]
    adopt: Vec<String>,
}

/// Adopt the databases of `plan` named in `adopt`, then make the other
/// items named in `pick` on `server`: the outcomes, and the keys adopted.
/// An adopted database is not made: its container becomes the component.
///
/// # Errors
/// Database failure.
pub(crate) async fn make(
    ctx: &AppContext,
    plan: &Plan,
    pick: &[String],
    adopt: &[String],
    server: Option<i64>,
) -> Result<(Vec<import::Outcome>, Vec<String>)> {
    let adopted = crate::adopt::import_items(ctx, plan, adopt).await?;
    let adopted_keys: Vec<String> = adopted.iter().map(|o| o.key.clone()).collect();
    let pick: Vec<String> = pick
        .iter()
        .filter(|k| !adopted_keys.contains(k))
        .cloned()
        .collect();
    let mut outcomes = import::apply(ctx, plan, &pick, server).await?;
    outcomes.extend(adopted);
    Ok((outcomes, adopted_keys))
}

async fn run(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path((source, id)): Path<(String, String)>,
    axum_extra::extract::Form(picks): axum_extra::extract::Form<Picks>,
) -> Result<Response> {
    let server = match picks.server.trim() {
        "" => None,
        id => Some(
            id.parse::<i64>()
                .map_err(|_| Error::BadRequest("server".into()))?,
        ),
    };
    let mut plan = plan_of(me.id, &source, &id, true)?;
    plan.assign(&picks.item.into_iter().zip(picks.app).collect());
    let (mut outcomes, adopted_keys) = make(&ctx, &plan, &picks.pick, &picks.adopt, server).await?;
    // A picked database that was made, not adopted: it starts empty.
    let new_db = plan.items.iter().any(|i| {
        matches!(i.make, import::Make::Database { .. })
            && picks.pick.contains(&i.key)
            && !adopted_keys.contains(&i.key)
    });
    let copy: Vec<String> = picks
        .copy
        .iter()
        .filter(|k| !adopted_keys.contains(k))
        .cloned()
        .collect();
    crate::migrate::request(&ctx, &plan, &mut outcomes, &copy, server).await?;
    crate::migrate::list_domains(&ctx, &plan, &outcomes, server).await;
    format::render().view(
        &v,
        "settings/import_done.html",
        data!({
            "section": "import", "label": plan.source.label(), "outcomes": outcomes,
            "copied": !picks.copy.is_empty() && server.is_none(),
            "new_db": new_db, "adopted": !adopted_keys.is_empty(),
        }),
    )
}

/// The App's Migration checklist, with `notice` when an action refused.
pub(super) async fn migration_view(
    ctx: &AppContext,
    v: &Views,
    slug: &str,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let (app, mut data) = super::apps::page(ctx, slug, "migration").await?;
    if let serde_json::Value::Object(extra) = crate::migrate::checklist(ctx, &app).await? {
        for (k, val) in extra {
            data[k] = val;
        }
    }
    data["notice"] = serde_json::json!(notice);
    let html = format::render().view(v, "apps/migration.html", data)?;
    Ok((status, html).into_response())
}

async fn migration(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    migration_view(&ctx, &v, &slug, None, StatusCode::OK).await
}

/// Copy the data now: a copy that waited or failed, once the database is
/// deployed.
async fn migration_copy(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    let (app, _) = super::apps::page(&ctx, &slug, "migration").await?;
    match crate::migrate::start(&ctx, &app).await? {
        Ok(()) => super::navigate(&headers, &format!("/apps/{slug}/migration")),
        Err(why) => {
            migration_view(
                &ctx,
                &v,
                &slug,
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/import", get(page))
        .add("/settings/import/coolify", get(form))
        .add("/settings/import/coolify", post(read))
        .add("/settings/import/dokploy", get(dokploy_form))
        .add("/settings/import/dokploy", post(dokploy_read))
        .add("/settings/import/repo", get(repo_form))
        .add("/settings/import/repo", post(repo_read))
        .add("/settings/import/dokku", get(dokku_form))
        .add("/settings/import/dokku", post(dokku_read))
        .add("/settings/import/caprover", get(caprover_form))
        .add("/settings/import/caprover", post(caprover_read))
        .add("/settings/import/{source}/{id}", get(preview))
        .add("/settings/import/{source}/{id}", post(run))
        .add("/apps/{slug}/migration", get(migration))
        .add("/apps/{slug}/migration/copy", post(migration_copy))
}
