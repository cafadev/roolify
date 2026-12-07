//! Settings > Import: read a Coolify, preview what it becomes, make what
//! the Admin picks. Admin-only through `/settings`. The token is used for
//! the one read and dropped; variable values never reach the browser.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::session::Member;
use crate::{
    coolify::{self, Item, Make},
    models::{
        apps::{self, BuildForm},
        databases, env_vars, environments, groups,
        projects::{self, ProjectForm},
    },
    secrets::SecretKey,
    settings::Settings,
    views::Views,
};

async fn page(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    format::render().view(&v, "settings/import.html", data!({"section": "import"}))
}

fn form_view(v: &Views, url: &str, notice: Option<&str>, status: StatusCode) -> Result<Response> {
    super::settings::form_page(
        v,
        "settings/coolify.html",
        "import",
        serde_json::json!({"url": url}),
        notice,
        status,
    )
}

async fn form(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    form_view(&v, "", None, StatusCode::OK)
}

#[derive(Deserialize)]
struct ReadForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    token: String,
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
    let refused = |why: String| form_view(&v, &f.url, Some(&why), StatusCode::UNPROCESSABLE_ENTITY);
    let base = match coolify::base_url(&f.url) {
        Ok(b) => b,
        Err(why) => return refused(why),
    };
    let inventory = match coolify::read(base, &f.token).await {
        Ok(i) => i,
        Err(why) => return refused(why),
    };
    let plan = coolify::plan(&ctx.db, inventory).await?;
    let id = coolify::keep(me.id, plan);
    super::navigate(&headers, &format!("/settings/import/coolify/{id}"))
}

async fn preview(
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path(id): Path<String>,
) -> Result<Response> {
    let plan = coolify::peek(me.id, &id).ok_or(Error::NotFound)?;
    format::render().view(
        &v,
        "settings/coolify_preview.html",
        data!({"section": "import", "id": id, "host": plan.host, "items": plan.items, "skipped": plan.skipped}),
    )
}

#[derive(Deserialize)]
struct Picks {
    #[serde(default)]
    pick: Vec<String>,
}

/// What became of one picked item.
#[derive(serde::Serialize)]
struct Outcome {
    name: String,
    slug: Option<String>,
    problem: Option<String>,
}

async fn run(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path(id): Path<String>,
    axum_extra::extract::Form(picks): axum_extra::extract::Form<Picks>,
) -> Result<Response> {
    let plan = coolify::take(me.id, &id).ok_or(Error::NotFound)?;
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let settings = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    let reserved = crate::routing::Reserved::load(&ctx.db, &settings).await?;
    let mut outcomes = Vec::new();
    for item in plan.items.iter().filter(|i| picks.pick.contains(&i.key)) {
        let made = make(&ctx, &key, &reserved, item).await?;
        outcomes.push(match made {
            Ok(problem) => Outcome {
                name: item.name.clone(),
                slug: Some(item.slug.clone()),
                problem,
            },
            Err(why) => Outcome {
                name: item.name.clone(),
                slug: None,
                problem: Some(why),
            },
        });
    }
    tracing::info!(made = outcomes.iter().filter(|o| o.slug.is_some()).count(), from = %plan.host, "imported from Coolify");
    format::render().view(
        &v,
        "settings/coolify_done.html",
        data!({"section": "import", "outcomes": outcomes}),
    )
}

/// Make one item. `Err` says why nothing was made; `Ok(Some)` says what
/// of a made item did not take.
async fn make(
    ctx: &AppContext,
    key: &SecretKey,
    reserved: &crate::routing::Reserved,
    item: &Item,
) -> Result<std::result::Result<Option<String>, String>> {
    let project = match project(ctx, item).await? {
        Ok(p) => p,
        Err(why) => return Ok(Err(why)),
    };
    let env = match environments::find(&ctx.db, project.id, &item.environment).await? {
        Some(e) => e,
        None => match environments::create(&ctx.db, project.id, &item.environment).await {
            Ok(e) => e,
            Err(Ok(why)) => return Ok(Err(why)),
            Err(Err(db)) => return Err(db.into()),
        },
    };
    match &item.make {
        Make::App {
            form,
            build,
            env: vars,
        } => {
            let form = apps::AppForm {
                project_id: project.id.to_string(),
                environment: env.name.clone(),
                ..(**form).clone()
            };
            let row = match form.validate(&ctx.db, reserved, false).await {
                Ok(row) => row,
                Err(Ok(errors)) => {
                    return Ok(Err(errors.into_values().collect::<Vec<_>>().join(" ")));
                }
                Err(Err(db)) => return Err(db.into()),
            };
            let app = row.insert(&ctx.db).await?;
            groups::place(&ctx.db, &app, &env.name).await?;
            if app.is_git() {
                super::apps::git_credentials(ctx, &app, true).await?;
            }
            for (k, value) in vars {
                env_vars::upsert(&ctx.db, app.id, k, key.seal(value)).await?;
            }
            if build.0.is_empty() && build.1.is_empty() {
                return Ok(Ok(None));
            }
            let build = BuildForm {
                build_dir: build.0.clone(),
                dockerfile: build.1.clone(),
                ..BuildForm::default()
            };
            match app.set_build(&ctx.db, key, &build).await {
                Ok(_) => Ok(Ok(None)),
                Err(Ok(errors)) => Ok(Ok(Some(format!(
                    "Build settings stayed empty: {}",
                    errors.into_values().collect::<Vec<_>>().join(" ")
                )))),
                Err(Err(db)) => Err(db.into()),
            }
        }
        Make::Database { kind, image } => {
            if apps::Model::slug_taken(&ctx.db, &item.slug, None).await?
                || groups::find_by_slug(&ctx.db, &item.slug).await?.is_some()
            {
                return Ok(Err(format!("{} is already taken.", item.slug)));
            }
            let kind = databases::find(kind).ok_or_else(|| Error::string("unknown kind"))?;
            let app = databases::insert(
                &ctx.db,
                key,
                databases::New {
                    slug: &item.slug,
                    name: &item.slug,
                    group_id: None,
                    kind,
                    image,
                    project_id: project.id,
                },
            )
            .await?;
            groups::place(&ctx.db, &app, &env.name).await?;
            Ok(Ok(None))
        }
    }
}

/// The project named like Coolify's, made when missing.
async fn project(
    ctx: &AppContext,
    item: &Item,
) -> Result<std::result::Result<projects::Model, String>> {
    if let Some(p) = projects::Model::find_by_slug(&ctx.db, &item.project).await? {
        return Ok(Ok(p));
    }
    let form = ProjectForm {
        name: item.project_name.clone(),
        slug: item.project.clone(),
        description: String::new(),
    };
    match form.validate(&ctx.db, None).await {
        Ok(row) => Ok(Ok(row.insert(&ctx.db).await?)),
        Err(Ok(errors)) => Ok(Err(format!(
            "Project {}: {}",
            item.project,
            errors.into_values().collect::<Vec<_>>().join(" ")
        ))),
        Err(Err(db)) => Err(db.into()),
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/import", get(page))
        .add("/settings/import/coolify", get(form))
        .add("/settings/import/coolify", post(read))
        .add("/settings/import/coolify/{id}", get(preview))
        .add("/settings/import/coolify/{id}", post(run))
}
