//! The App page: an App's components, its env vars and "Deploy all".

use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;
use sea_orm::QueryOrder;

use crate::{
    deploy,
    engine::Engine,
    models::{
        _entities::{deployments, group_deployments, projects},
        apps::AppForm,
        env_vars, groups,
    },
    preview,
    secrets::SecretKey,
    settings::Settings,
    views::Views,
};

use super::apps::{env_row, EnvForm};

async fn group_or_404(ctx: &AppContext, slug: &str) -> Result<groups::Model> {
    groups::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

fn shared<T: Clone + Send + Sync + 'static>(ctx: &AppContext, what: &str) -> Result<T> {
    ctx.shared_store
        .get::<T>()
        .ok_or_else(|| Error::string(&format!("{what} missing")))
}

async fn env_view(ctx: &AppContext, g: &groups::Model) -> Result<serde_json::Value> {
    let env: Vec<_> = groups::env(&ctx.db, g.id)
        .await?
        .iter()
        .map(|e| env_row(&e.key, &e.updated_at))
        .collect();
    Ok(serde_json::json!({
        "env": env, "env_base": format!("/groups/{}", g.slug),
        "env_title": "App environment variables",
    }))
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let project = projects::Entity::find_by_id(g.project_id)
        .one(&ctx.db)
        .await?;
    let members = groups::components(&ctx.db, g.id).await?;
    let engine: Arc<dyn Engine> = shared(&ctx, "engine")?;
    let settings: Settings = shared(&ctx, "settings")?;
    let states = crate::status::states(&ctx.db, engine.as_ref(), &members).await?;
    let usage = crate::metrics::latest_by_app(&ctx.db, chrono::Utc::now().timestamp()).await?;
    let components: Vec<_> = members
        .iter()
        .map(|c| {
            let s = states.get(&c.id);
            let source = c
                .image_from
                .and_then(|id| members.iter().find(|m| m.id == id))
                .map(|m| m.name.clone().unwrap_or_else(|| m.slug.clone()));
            serde_json::json!({
                "app": c, "name": c.name.clone().unwrap_or_else(|| c.slug.clone()),
                "source": source, "state": s.map(|s| s.state), "deploying": s.and_then(|s| s.deploying),
                "latest": s.and_then(|s| s.latest.clone()),
                "address": super::projects::address(c, &settings),
                "mem": usage.get(&c.id).map(|r| crate::metrics::memory(r.mem)),
                "mem_pct": usage.get(&c.id).map(|r| r.mem_pct),
            })
        })
        .collect();
    let history = history(&ctx, g.id, &members).await?;
    let previews = previews(&ctx, &g, &settings).await?;
    let preview_parent = match g.preview_of {
        Some(id) => groups::Entity::find_by_id(id).one(&ctx.db).await?,
        None => None,
    };
    let mem: i64 = members
        .iter()
        .filter_map(|c| usage.get(&c.id))
        .map(|r| r.mem)
        .sum();
    let up = components.iter().filter(|c| c["state"] == "up").count();
    let summary = serde_json::json!({
        "count": members.len(), "up": up,
        "memory": crate::metrics::memory(mem),
        "last": history.first(),
    });
    let mut data = serde_json::json!({
        "group": g, "project": project, "components": components, "history": history,
        "summary": summary,
        "previews": previews, "preview_parent": preview_parent,
        "preview_max": preview::MAX_RUNNING,
        "env_error": null, "env_key": "",
    });
    if let (serde_json::Value::Object(d), serde_json::Value::Object(e)) =
        (&mut data, env_view(&ctx, &g).await?)
    {
        d.extend(e);
    }
    format::render().view(&v, "groups/show.html", data)
}

/// An App's open previews: pull request, branch, status and address.
async fn previews(
    ctx: &AppContext,
    g: &groups::Model,
    settings: &Settings,
) -> Result<Vec<serde_json::Value>> {
    let mut out = Vec::new();
    for p in preview::of(&ctx.db, g.id).await? {
        let status = if p.preview_closing {
            "closing".to_string()
        } else {
            preview::last_run(&ctx.db, p.id)
                .await?
                .map_or_else(|| "waiting".to_string(), |r| r.status)
        };
        let members = groups::components(&ctx.db, p.id).await?;
        out.push(serde_json::json!({
            "slug": p.slug, "number": p.preview_number, "status": status,
            "branch": members.iter().find(|c| c.git_url.is_some()).and_then(|c| c.git_branch.clone()),
            "link": members.iter().find_map(|c| super::projects::address(c, settings)),
        }));
    }
    Ok(out)
}

/// The last ten App deploys with the component deploys each made.
async fn history(
    ctx: &AppContext,
    group_id: i64,
    members: &[crate::models::_entities::apps::Model],
) -> Result<Vec<serde_json::Value>> {
    let runs = group_deployments::Entity::find()
        .filter(group_deployments::Column::GroupId.eq(group_id))
        .order_by_desc(group_deployments::Column::Id)
        .limit(10)
        .all(&ctx.db)
        .await?;
    let mut out = Vec::new();
    for r in runs {
        let rows = deployments::Entity::find()
            .filter(deployments::Column::GroupDeploymentId.eq(r.id))
            .order_by_asc(deployments::Column::Id)
            .all(&ctx.db)
            .await?;
        let rows: Vec<_> = rows
            .iter()
            .map(|d| {
                let name = members
                    .iter()
                    .find(|m| m.id == d.app_id)
                    .map(|m| m.name.clone().unwrap_or_else(|| m.slug.clone()));
                serde_json::json!({"id": d.id, "name": name, "status": d.status})
            })
            .collect();
        out.push(serde_json::json!({
            "status": r.status, "error": r.error, "deployments": rows,
            "created_at": r.created_at.format("%Y-%m-%d %H:%M").to_string(),
        }));
    }
    Ok(out)
}

async fn env_list(
    ctx: &AppContext,
    v: &Views,
    g: &groups::Model,
    status: StatusCode,
    error: Option<String>,
    typed_key: &str,
) -> Result<Response> {
    let mut data = env_view(ctx, g).await?;
    data["env_error"] = serde_json::json!(error);
    data["env_key"] = serde_json::json!(typed_key);
    let html = format::render().view(v, "apps/_env_list.html", data)?;
    Ok((status, html).into_response())
}

async fn env_upsert(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Form(form): Form<EnvForm>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let key = form.key.trim();
    if let Err(e) = env_vars::validate_key(key) {
        return env_list(
            &ctx,
            &v,
            &g,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(e.to_string()),
            key,
        )
        .await;
    }
    let sealed = shared::<SecretKey>(&ctx, "secret key")?.seal(&form.value.replace("\r\n", "\n"));
    groups::env_upsert(&ctx.db, g.id, key, sealed).await?;
    env_list(&ctx, &v, &g, StatusCode::OK, None, "").await
}

async fn env_delete(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, key)): Path<(String, String)>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    groups::env_remove(&ctx.db, g.id, &key).await?;
    env_list(&ctx, &v, &g, StatusCode::OK, None, "").await
}

async fn new_component(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let form = AppForm {
        group: g.slug,
        role: "internal".into(),
        ..AppForm::default()
    };
    super::apps::new_view(&ctx, &v, &form, &Default::default(), StatusCode::OK, None).await
}

async fn deploy_all(State(ctx): State<AppContext>, Path(slug): Path<String>) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    deploy::enqueue_group(&ctx, g.id).await?;
    format::redirect(&format!("/groups/{}", g.slug))
}

#[derive(serde::Deserialize)]
struct PreviewsForm {
    /// "on", "true" or "1" means on; anything else, or none, off.
    #[serde(default)]
    previews: Option<String>,
}

/// Turn pull request previews on or off. Off removes the open ones.
async fn set_previews(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<PreviewsForm>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    if g.preview_of.is_some() {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            "A preview has no previews.",
        )
            .into_response());
    }
    let on = matches!(form.previews.as_deref(), Some("on" | "true" | "1"));
    // Saved first: a pull request event meanwhile finds previews off.
    let mut row: groups::ActiveModel = g.clone().into();
    row.previews = Set(on);
    row.update(&ctx.db).await?;
    if !on {
        for p in preview::of(&ctx.db, g.id).await? {
            preview::retire(&ctx, &p).await?;
        }
    }
    super::navigate(&headers, &format!("/groups/{}", g.slug))
}

/// Remove a preview by hand, then let a waiting one start.
async fn delete_preview(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let Some(parent) = g.preview_of else {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Only a preview is removed here: delete an App's components from their Settings.",
        )
            .into_response());
    };
    preview::retire(&ctx, &g).await?;
    let to = groups::Entity::find_by_id(parent)
        .one(&ctx.db)
        .await?
        .map_or_else(
            || "/projects".to_string(),
            |p| format!("/groups/{}", p.slug),
        );
    super::navigate(&headers, &to)
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/groups/{slug}", get(show))
        .add("/groups/{slug}/deploy", post(deploy_all))
        .add("/groups/{slug}/previews", post(set_previews))
        .add("/groups/{slug}/delete", post(delete_preview))
        .add("/groups/{slug}/env", post(env_upsert))
        .add("/groups/{slug}/env/{key}", delete(env_delete))
        .add("/groups/{slug}/components/new", get(new_component))
}
