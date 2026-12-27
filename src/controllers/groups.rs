//! The App page: an App's components, its env vars and "Deploy all".

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;
use sea_orm::QueryOrder;
use serde::Deserialize;

use crate::{
    deploy,
    models::{
        _entities::{
            app_volumes, apps as app_rows, component_files, deployments, group_deployments,
            group_env_vars, projects,
        },
        apps::{validate_slug, AppForm, FormErrors},
        databases, env_vars, environments, groups,
        projects::DEFAULT_ID,
    },
    preview,
    secrets::SecretKey,
    settings::Settings,
    views::Views,
};

use super::apps::{env_row, EnvForm};
use super::session::Member;

/// The 403 page when a component of the App runs an admin's Compose file
/// as written and `member` is not an admin: App variables reach it too.
async fn guard_vars(
    ctx: &AppContext,
    g: &groups::Model,
    member: &Member,
) -> Result<Option<Response>> {
    if member.require(crate::models::users::Role::Admin).is_ok() {
        return Ok(None);
    }
    if groups::public_port_open(&ctx.db, g.id).await? {
        return Ok(Some(super::session::forbidden_because(
            super::session::PUBLIC_PORT_OPEN,
        )));
    }
    Ok(groups::admin_only(&ctx.db, g.id)
        .await?
        .then(super::session::forbidden))
}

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
        // The same check guard_vars and the previews toggle make.
        "env_role": super::apps::role_for(groups::admin_only(&ctx.db, g.id).await?),
    }))
}

/// The clone form: the environment to copy into and the copy's name.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct CloneForm {
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub slug: String,
}

/// What a clone reports on the copy's page until dismissed: variables it
/// did not copy and ones it copied as they were, by name.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct CloneReport {
    #[serde(default)]
    pub unset: Vec<String>,
    #[serde(default)]
    pub same: Vec<String>,
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    show_view(&ctx, &v, &g, StatusCode::OK).await
}

async fn dismiss_clone_report(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    groups::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(g.id),
        clone_report: Set(None),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    format::redirect(&format!("/groups/{}", g.slug))
}

/// The clone form on a page of its own, which the App page opens in the
/// drawer; `refused` is the form sent back with its error.
async fn clone_view(
    ctx: &AppContext,
    v: &Views,
    g: &groups::Model,
    refused: Option<(&CloneForm, String)>,
    status: StatusCode,
) -> Result<Response> {
    let project = projects::Entity::find_by_id(g.project_id)
        .one(&ctx.db)
        .await?;
    let envs = environments::for_project(&ctx.db, g.project_id).await?;
    let targets: Vec<_> = envs
        .iter()
        .filter(|e| Some(e.id) != g.environment_id)
        .map(|e| e.name.clone())
        .collect();
    let (clone_form, clone_error) = match refused {
        Some((f, why)) => (
            serde_json::json!({"environment": f.environment, "slug": f.slug}),
            Some(why),
        ),
        None => (
            serde_json::json!({
                "environment": targets.first(),
                "slug": targets.first().map(|t| format!("{}-{t}", g.slug)),
            }),
            None,
        ),
    };
    let html = format::render().view(
        v,
        "groups/clone.html",
        serde_json::json!({
            "group": g, "project": project, "clone_targets": targets,
            "clone": clone_form, "clone_error": clone_error,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn clone_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    clone_view(&ctx, &v, &g, None, StatusCode::OK).await
}

/// The App page.
async fn show_view(
    ctx: &AppContext,
    v: &Views,
    g: &groups::Model,
    status: StatusCode,
) -> Result<Response> {
    show_view_with(ctx, v, g, status, serde_json::json!({})).await
}

/// The App page with `extra` merged into its data.
async fn show_view_with(
    ctx: &AppContext,
    v: &Views,
    g: &groups::Model,
    status: StatusCode,
    extra: serde_json::Value,
) -> Result<Response> {
    let report: CloneReport = g
        .clone_report
        .as_deref()
        .and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or_default();
    let project = projects::Entity::find_by_id(g.project_id)
        .one(&ctx.db)
        .await?;
    let members = groups::components(&ctx.db, g.id).await?;
    let settings: Settings = shared(ctx, "settings")?;
    let deps = deploy::Deps::from_ctx(ctx)?;
    let states = crate::status::states_everywhere(&deps, &members).await?;
    let server = match g.server_id {
        Some(id) => {
            crate::models::servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
        }
        None => None,
    };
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
                "address": super::projects::address(c, &settings, server.as_ref()),
                "mem": usage.get(&c.id).map(|r| crate::metrics::memory(r.mem)),
                "mem_pct": usage.get(&c.id).map(|r| r.mem_pct),
            })
        })
        .collect();
    let history = history(ctx, g.id, &members).await?;
    let previews = previews(ctx, g, &settings, server.as_ref()).await?;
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
    // With one environment the page reads as before: no names, no clone.
    let envs = environments::for_project(&ctx.db, g.project_id).await?;
    let here = envs.iter().find(|e| Some(e.id) == g.environment_id);
    let redeploy = match here {
        Some(e) => environments::needs_redeploy(&ctx.db, e)
            .await?
            .contains(&g.id),
        None => false,
    };
    let targets: Vec<_> = envs
        .iter()
        .filter(|e| Some(e.id) != g.environment_id)
        .map(|e| e.name.clone())
        .collect();
    let mut data = serde_json::json!({
        "group": g, "project": project, "components": components, "history": history,
        "summary": summary,
        "previews": previews, "preview_parent": preview_parent,
        "preview_max": preview::MAX_RUNNING,
        "env_error": null, "env_key": "",
        "environment": (envs.len() > 1).then_some(here).flatten(),
        "redeploy": redeploy,
        "clone_targets": targets,
        "clone_unset": report.unset, "clone_same": report.same,
    });
    if let (serde_json::Value::Object(d), serde_json::Value::Object(e)) =
        (&mut data, env_view(ctx, g).await?)
    {
        d.extend(e);
    }
    let servers = crate::models::servers::all(&ctx.db).await?;
    let server = servers.iter().find(|s| Some(s.id) == g.server_id);
    let movable = members.iter().all(|c| c.current_deployment_id.is_none());
    if let serde_json::Value::Object(d) = &mut data {
        d.insert(
            "servers".into(),
            serde_json::json!(servers
                .iter()
                .map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
                .collect::<Vec<_>>()),
        );
        d.insert(
            "server".into(),
            serde_json::json!(
                server.map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
            ),
        );
        d.insert("server_movable".into(), serde_json::json!(movable));
        if let serde_json::Value::Object(e) = extra {
            d.extend(e);
        }
    }
    let html = format::render().view(v, "groups/show.html", data)?;
    Ok((status, html).into_response())
}

/// Copy an App into another environment of its project: its components,
/// settings and variables, never its data. The copy gets new volumes (they
/// are named after its slugs), new values for generated secrets, no domain
/// and so only its sslip address. Nothing is deployed.
async fn clone_app(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Member(me): Member,
    headers: axum::http::HeaderMap,
    Form(form): Form<CloneForm>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let new_slug = form.slug.trim();
    let env = environments::find(&ctx.db, g.project_id, form.environment.trim()).await?;
    let members = groups::components(&ctx.db, g.id).await?;
    if let Some(r) = members
        .iter()
        .find_map(|c| super::session::locked(me.role(), c))
    {
        return Ok(r);
    }
    let slugs: Vec<String> = members
        .iter()
        .map(|c| match c.slug.strip_prefix(&g.slug) {
            Some(rest) if rest.is_empty() || rest.starts_with('-') => format!("{new_slug}{rest}"),
            _ => format!(
                "{new_slug}-{}",
                c.name.as_deref().unwrap_or(&c.slug).replace('_', "-")
            ),
        })
        .collect();
    let mut why = match &env {
        None => Some("Pick an environment of this project.".to_string()),
        Some(e) if Some(e.id) == g.environment_id => {
            Some(format!("{} is already in {}.", g.name, e.name))
        }
        Some(_) => validate_slug(new_slug).err().map(|e| e.to_string()),
    };
    if why.is_none() && groups::find_by_slug(&ctx.db, new_slug).await?.is_some() {
        why = Some(format!("{new_slug} is already taken."));
    }
    for s in &slugs {
        if why.is_some() {
            break;
        }
        if validate_slug(s).is_err() {
            why = Some(format!("{s} is too long for a component."));
        } else if app_rows::Entity::find()
            .filter(app_rows::Column::Slug.eq(s.as_str()))
            .one(&ctx.db)
            .await?
            .is_some()
        {
            why = Some(format!("{s} is already taken."));
        }
    }
    let (Some(env), None) = (env, why.clone()) else {
        let why = why.unwrap_or_default();
        return clone_view(
            &ctx,
            &v,
            &g,
            Some((&form, why)),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    };

    let key = shared::<SecretKey>(&ctx, "secret key")?;
    // The copy runs on the original's server: that is the network and the
    // sslip addresses it could reach.
    let deps = deploy::Deps::from_ctx(&ctx)?;
    let server = match g.server_id {
        Some(id) => {
            crate::models::servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
        }
        None => None,
    };
    let ip = crate::proxy::public_ip(&deps.settings, server.as_ref());
    let open = |sealed: &[u8]| {
        key.open(sealed)
            .map_err(|_| Error::string("an env var could not be decrypted"))
    };
    // How the copy's variables differ: regenerated secrets and the
    // original's hosts follow the copy; anything reaching outside it is
    // dropped.
    let mut rw = crate::clone::Rewrite::default();
    for (c, s) in members.iter().zip(&slugs) {
        rw.sibling(&c.slug, s);
        let host = ip.map(|ip| crate::proxy::sslip_host(Some(s), ip));
        if let Some(d) = &c.domain {
            rw.address(d, host.as_deref());
        }
        if let Some(ip) = ip {
            rw.address(
                &crate::proxy::sslip_host(Some(&c.slug), ip),
                host.as_deref(),
            );
        }
        // Its Compose services answer as `<slug>-<service>`.
        for svc in compose_services(c) {
            rw.sibling(&format!("{}-{svc}", c.slug), &format!("{s}-{svc}"));
        }
    }
    let names = match async {
        deps.on(server)
            .await?
            .engine
            .network_names(deploy::NETWORK)
            .await
    }
    .await
    {
        Ok(n) => n,
        Err(e) => {
            let why = format!(
                "Roolify could not list the names on its network, so it cannot tell what the copy would reach: {e}"
            );
            return clone_view(
                &ctx,
                &v,
                &g,
                Some((&form, why)),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        }
    };
    let mine: Vec<(&str, &str)> = members
        .iter()
        .zip(&slugs)
        .map(|(c, s)| (c.slug.as_str(), s.as_str()))
        .collect();
    // Other Apps answer at the panel's sslip hosts or their server's.
    let ips: Vec<_> = ip.into_iter().chain(deps.settings.public_ip).collect();
    outside(&ctx, &mut rw, g.id, &mine, names, &ips).await?;
    let fresh = |rw: &mut crate::clone::Rewrite, k: &str, kind: Option<&str>, old: &str| {
        let db_password = kind
            .and_then(databases::find)
            .is_some_and(|d| d.password_var == k);
        let new = if db_password {
            Some(databases::new_password())
        } else {
            generated(k)
        }?;
        // A database password is a whole value just replaced; a catalog
        // secret too short is likely to appear by chance elsewhere.
        if db_password || old.len() >= 8 {
            rw.secret(old, &new);
        }
        Some(new)
    };
    // Open every value first, so each regenerated secret applies everywhere.
    let mut shared_vars = Vec::new();
    for r in groups::env(&ctx.db, g.id).await? {
        let old = open(&r.value_sealed)?;
        let new = fresh(&mut rw, &r.key, None, &old);
        shared_vars.push((r.key.clone(), r.key, old, new));
    }
    let mut own_vars = Vec::new();
    for c in &members {
        // `fresh` only treats a database kind's password var as one.
        let kind = Some(c.kind.as_str());
        let name = c.name.as_deref().unwrap_or(&c.slug);
        let mut vars = Vec::new();
        for r in env_vars::for_app(&ctx.db, c.id).await? {
            let old = open(&r.value_sealed)?;
            let new = fresh(&mut rw, &r.key, kind, &old);
            vars.push((format!("{name}.{}", r.key), r.key, old, new));
        }
        own_vars.push(vars);
    }
    // A Compose App deployed before its services left the shared
    // network under their bare names still answers by them until its next
    // deploy: outside its own Compose file, that name could reach either.
    let mut plain = rw.clone();
    for c in members.iter().filter(|c| c.kind == "compose") {
        if let Some(svc) = &c.compose_service {
            plain.outside_host(svc);
        }
    }
    let rw_for = |c: &app_rows::Model| if c.kind == "compose" { &rw } else { &plain };
    // Commands, Advanced blocks, Compose files and config files follow the
    // copy too. A text is never cut: one still reaching outside the copy
    // stops the clone, naming where.
    let mut texts = Vec::new();
    for c in &members {
        let name = c.name.as_deref().unwrap_or(&c.slug);
        let rw = rw_for(c);
        let files = component_files::Entity::find()
            .filter(component_files::Column::AppId.eq(c.id))
            .all(&ctx.db)
            .await?;
        let check = |text: &str, place: String| match rw.apply_text(text) {
            Ok(new) => Ok(new.unwrap_or_else(|| text.to_string())),
            Err(reach) => Err(format!("{reach} in {place}: edit it or clone by hand.")),
        };
        let field = |text: &Option<String>, what: &str| {
            text.as_deref()
                .map(|t| check(t, format!("{what} of {name}")))
                .transpose()
        };
        let checked = (|| {
            let command = field(&c.command, "the command")?;
            let advanced = field(&c.advanced, "the Advanced settings")?;
            let compose = c
                .compose
                .as_deref()
                .map(|t| match rw.apply_compose(t) {
                    Ok(new) => Ok(new.unwrap_or_else(|| t.to_string())),
                    Err(reach) => Err(format!(
                        "{reach} in the Compose file of {name}: edit it or clone by hand."
                    )),
                })
                .transpose()?;
            // The copy is a new Compose file saved by this member: screened
            // like one they typed, unless they are an admin.
            if let (Some(text), true) = (&compose, me.role() < crate::models::users::Role::Admin) {
                crate::advanced::screen_compose(text).map_err(|e| {
                    format!("The Compose file of {name}: {e} Ask an admin to clone it.")
                })?;
            }
            let mut out = Vec::new();
            for f in files {
                let content = check(&f.content, format!("{} of {name}", f.path))?;
                out.push((f.path, content));
            }
            Ok::<_, String>((command, advanced, compose, out))
        })();
        match checked {
            Ok(t) => texts.push(t),
            Err(why) => {
                return clone_view(
                    &ctx,
                    &v,
                    &g,
                    Some((&form, why)),
                    StatusCode::UNPROCESSABLE_ENTITY,
                )
                .await;
            }
        }
    }
    // What the copy stores, if anything; the person sets the dropped ones
    // and may rotate the ones copied as they were.
    let (mut unset, mut same) = (Vec::new(), Vec::new());
    let mut value =
        |r: &crate::clone::Rewrite, label: String, k: &str, old: String, new: Option<String>| {
            match new {
                Some(n) => Some(n),
                None => match r.apply_var(k, &old) {
                    crate::clone::Value::Same => {
                        same.push(label);
                        Some(old)
                    }
                    crate::clone::Value::Changed(v) => Some(v),
                    crate::clone::Value::Dropped => {
                        unset.push(label);
                        None
                    }
                },
            }
        };

    let txn = ctx.db.begin().await?;
    let copy = groups::ActiveModel {
        project_id: Set(g.project_id),
        environment_id: Set(Some(env.id)),
        server_id: Set(g.server_id),
        // "shop (staging)": told apart from the original in lists. A copy
        // of a copy drops the old suffix.
        name: Set(format!(
            "{} ({})",
            g.name
                .strip_suffix(')')
                .and_then(|n| n.rsplit_once(" ("))
                .map_or(g.name.as_str(), |(n, _)| n),
            env.name
        )),
        slug: Set(new_slug.to_string()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for (label, k, old, new) in shared_vars {
        // App variables reach every component.
        let Some(v) = value(&plain, label, &k, old, new) else {
            continue;
        };
        group_env_vars::ActiveModel {
            group_id: Set(copy.id),
            key: Set(k),
            value_sealed: Set(key.seal(&v)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    let mut ids = std::collections::HashMap::new();
    for (((c, s), vars), (command, advanced, compose, files)) in
        members.iter().zip(&slugs).zip(own_vars).zip(texts)
    {
        let mut row: app_rows::ActiveModel = c.clone().into();
        row.command = Set(command);
        row.advanced = Set(advanced);
        row.compose = Set(compose);
        row.id = sea_orm::ActiveValue::NotSet;
        row.created_at = sea_orm::ActiveValue::NotSet;
        row.updated_at = sea_orm::ActiveValue::NotSet;
        row.slug = Set(s.clone());
        row.group_id = Set(Some(copy.id));
        row.domain = Set(None);
        row.domains = Set(None);
        // A copied job runs with its deploys only, like a preview's: a
        // nightly run in staging is the person's choice to make again.
        row.schedule = Set(None);
        // A copy never faces the internet until an Admin opens it.
        row.public_port = Set(None);
        // No domain: no redirect, and no certificate for one.
        row.domain_redirect = Set(None);
        row.tls_cert = Set(None);
        row.tls_key = Set(None);
        row.tls_not_after = Set(None);
        // Two `cloudflared` with one token would split the traffic.
        row.tunnel_token = Set(None);
        row.current_deployment_id = Set(None);
        row.image_from = Set(None);
        row.webhook_secret = Set(c
            .webhook_secret
            .as_ref()
            .map(|_| key.seal(&super::apps::new_secret())));
        let new = row.insert(&txn).await?;
        ids.insert(c.id, new.id);
        for (label, k, old, fresh) in vars {
            let Some(v) = value(rw_for(c), label, &k, old, fresh) else {
                continue;
            };
            env_vars::ActiveModel {
                app_id: Set(new.id),
                key: Set(k),
                value_sealed: Set(key.seal(&v)),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        // Read through `txn`: SQLite gives the panel one connection.
        for vol in app_volumes::Entity::find()
            .filter(app_volumes::Column::AppId.eq(c.id))
            .all(&txn)
            .await?
        {
            app_volumes::ActiveModel {
                app_id: Set(new.id),
                name: Set(vol.name),
                mount_path: Set(vol.mount_path),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        for (path, content) in files {
            component_files::ActiveModel {
                app_id: Set(new.id),
                path: Set(path),
                content: Set(content),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
    }
    // A component that runs a sibling's image runs the copy's sibling.
    for c in &members {
        if let (Some(from), Some(id)) = (c.image_from.and_then(|f| ids.get(&f)), ids.get(&c.id)) {
            app_rows::ActiveModel {
                id: sea_orm::ActiveValue::Unchanged(*id),
                image_from: Set(Some(*from)),
                ..Default::default()
            }
            .update(&txn)
            .await?;
        }
    }
    if !unset.is_empty() || !same.is_empty() {
        let report = serde_json::to_string(&CloneReport { unset, same })
            .map_err(|e| Error::string(&e.to_string()))?;
        groups::ActiveModel {
            id: sea_orm::ActiveValue::Unchanged(copy.id),
            clone_report: Set(Some(report)),
            ..Default::default()
        }
        .update(&txn)
        .await?;
    }
    txn.commit().await?;
    super::navigate(&headers, &format!("/groups/{}", copy.slug))
}

/// The value of a catalog-generated variable named `k`, fresh, or `None`
/// when `k` is not one.
fn generated(k: &str) -> Option<String> {
    crate::catalog::secrets(k)
        .into_iter()
        .find(|(name, _)| name == k)
        .map(|(_, v)| v)
}

/// A Compose component's services, by name.
fn compose_services(c: &app_rows::Model) -> Vec<String> {
    match (&c.kind[..], &c.compose) {
        ("compose", Some(text)) => crate::compose::services(text).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Teach `rw` every other name the copy of App `group_id` could reach, so
/// a value naming one is dropped. From Docker: every name and alias on the
/// shared network; those of a component of the App (`mine`, old slug to
/// new) map to the copy's when they follow its slug, other Apps' are
/// outside.
/// From the panel: every other App's slug, Compose service hosts, domain,
/// sslip host, database password and generated secrets. Values the panel
/// key cannot open are skipped.
async fn outside(
    ctx: &AppContext,
    rw: &mut crate::clone::Rewrite,
    group_id: i64,
    mine: &[(&str, &str)],
    names: Vec<(String, Option<String>)>,
    ips: &[std::net::Ipv4Addr],
) -> Result<()> {
    for (name, owner) in names {
        let ours = owner
            .as_deref()
            .and_then(|o| mine.iter().find(|(old, _)| *old == o));
        let Some((old, new)) = ours else {
            rw.outside_host(&name);
            continue;
        };
        // A name of the App after its slug maps to the copy's. Its other
        // names (a container name, Compose's bare service alias) come back
        // the same for the copy and are left alone.
        let follows = |prefix: &str| {
            name.strip_prefix(prefix)
                .filter(|r| r.is_empty() || r.starts_with('-'))
                .map(str::to_string)
        };
        if let Some(rest) = follows(old) {
            rw.sibling(&name, &format!("{new}{rest}"));
        } else if let Some(rest) = follows(&format!("roolify-{old}")) {
            rw.sibling(&name, &format!("roolify-{new}{rest}"));
        }
    }
    let key = shared::<SecretKey>(ctx, "secret key")?;
    let others = app_rows::Entity::find()
        .filter(
            sea_orm::Condition::any()
                .add(app_rows::Column::GroupId.ne(group_id))
                .add(app_rows::Column::GroupId.is_null()),
        )
        .all(&ctx.db)
        .await?;
    for a in &others {
        rw.outside_host(&a.slug);
        for svc in compose_services(a) {
            rw.outside_host(&format!("{}-{svc}", a.slug));
        }
        if let Some(d) = &a.domain {
            rw.outside_address(d);
        }
        for r in crate::routing::extra_routes(a) {
            rw.outside_address(&r.host);
        }
        for ip in ips {
            rw.outside_address(&crate::proxy::sslip_host(Some(&a.slug), *ip));
        }
        if let Some(db) = databases::find(&a.kind) {
            for r in env_vars::for_app(&ctx.db, a.id).await? {
                if r.key == db.password_var {
                    if let Ok(v) = key.open(&r.value_sealed) {
                        rw.outside_secret(&v);
                    }
                }
            }
        }
    }
    let groups: std::collections::BTreeSet<i64> =
        others.iter().filter_map(|a| a.group_id).collect();
    for r in group_env_vars::Entity::find()
        .filter(group_env_vars::Column::GroupId.is_in(groups))
        .all(&ctx.db)
        .await?
    {
        if generated(&r.key).is_some() {
            if let Ok(v) = key.open(&r.value_sealed) {
                rw.outside_secret(&v);
            }
        }
    }
    Ok(())
}

/// An App's open previews: pull request, branch, status and address.
async fn previews(
    ctx: &AppContext,
    g: &groups::Model,
    settings: &crate::settings::Settings,
    server: Option<&crate::models::servers::Model>,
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
            "link": members.iter().find_map(|c| super::projects::address(c, settings, server)),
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
    member: Member,
    Form(form): Form<EnvForm>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    if let Some(r) = guard_vars(&ctx, &g, &member).await? {
        return Ok(r);
    }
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
    member: Member,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    if let Some(r) = guard_vars(&ctx, &g, &member).await? {
        return Ok(r);
    }
    groups::env_remove(&ctx.db, g.id, &key).await?;
    env_list(&ctx, &v, &g, StatusCode::OK, None, "").await
}

/// The form that makes an App: a name, and where it runs.
#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub(crate) struct NewApp {
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) project_id: String,
    /// The environment it lands in, by name; empty for the first.
    #[serde(default)]
    pub(crate) environment: String,
    /// A server's id; empty for the panel's own.
    #[serde(default)]
    pub(crate) server: String,
}

async fn new_app_view(
    ctx: &AppContext,
    v: &Views,
    form: &NewApp,
    errors: &FormErrors,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let selected = form.project_id.trim().parse().unwrap_or(DEFAULT_ID);
    let servers: Vec<_> = crate::models::servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
        .collect();
    let project = projects::Entity::find_by_id(selected).one(&ctx.db).await?;
    let html = format::render().view(
        v,
        "groups/new.html",
        data!({
            "form": form, "errors": errors, "notice": notice, "servers": servers,
            "project": project, "projects": super::projects::options(ctx, selected).await?,
        }),
    )?;
    Ok((status, html).into_response())
}

/// The New app form in answer to a service sent without an App.
///
/// # Errors
/// Database or template failure.
pub async fn app_first(ctx: &AppContext, v: &Views, project_id: &str) -> Result<Response> {
    let form = NewApp {
        project_id: project_id.into(),
        ..NewApp::default()
    };
    new_app_view(
        ctx,
        v,
        &form,
        &FormErrors::new(),
        Some("A service belongs to an App. Create the App first, then add the service to it."),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

async fn new(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    let form = NewApp::default();
    new_app_view(&ctx, &v, &form, &FormErrors::new(), None, StatusCode::OK).await
}

async fn new_in_project(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(q): Query<super::projects::ViewQuery>,
) -> Result<Response> {
    let p = crate::models::projects::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let form = NewApp {
        project_id: p.id.to_string(),
        environment: q.env.unwrap_or_default(),
        ..NewApp::default()
    };
    new_app_view(&ctx, &v, &form, &FormErrors::new(), None, StatusCode::OK).await
}

/// Make the App `form` describes, with no services yet: the App, or why
/// not, by field. For the panel, the API and the imports alike.
///
/// # Errors
/// Database failure.
pub(crate) async fn create_app(
    ctx: &AppContext,
    form: &NewApp,
) -> Result<std::result::Result<groups::Model, FormErrors>> {
    let name = form.name.trim();
    let mut errors = FormErrors::new();
    // The name is also the slug its services start with, unique on the host.
    if let Err(e) = validate_slug(name) {
        errors.insert("name", e.to_string());
    } else if groups::find_by_slug(&ctx.db, name).await?.is_some()
        || crate::models::apps::Model::slug_taken(&ctx.db, name, None).await?
    {
        errors.insert("name", format!("{name} is already taken."));
    }
    let project = match form.project_id.trim().parse::<i64>() {
        Ok(id) => projects::Entity::find_by_id(id).one(&ctx.db).await?,
        Err(_) => None,
    };
    if project.is_none() {
        errors.insert("project_id", "Pick a project.".into());
    }
    let server = match form.server.trim() {
        "" => None,
        id => {
            let found = match id.parse::<i64>() {
                Ok(id) => {
                    crate::models::servers::Entity::find_by_id(id)
                        .one(&ctx.db)
                        .await?
                }
                Err(_) => None,
            };
            if found.is_none() {
                errors.insert("server", "Pick a server from the list.".into());
            }
            found.map(|s| s.id)
        }
    };
    let env = match (&project, form.environment.trim()) {
        (None, _) | (_, "") => None,
        (Some(p), name) => {
            let found = environments::find(&ctx.db, p.id, name).await?;
            if found.is_none() {
                errors.insert(
                    "environment",
                    format!("{} has no environment {name}.", p.name),
                );
            }
            found
        }
    };
    let (Some(project), true) = (project, errors.is_empty()) else {
        return Ok(Err(errors));
    };
    let app = groups::ActiveModel {
        project_id: Set(project.id),
        environment_id: Set(env.map(|e| e.id)),
        name: Set(name.to_string()),
        slug: Set(name.to_string()),
        server_id: Set(server),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    Ok(Ok(app))
}

/// Make an App from the panel's form, and go to its project's map.
async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    headers: HeaderMap,
    Form(form): Form<NewApp>,
) -> Result<Response> {
    let app = match create_app(&ctx, &form).await? {
        Ok(app) => app,
        Err(errors) => {
            // The form has no field for the environment its link carried.
            let notice = errors.get("environment").map(String::as_str);
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            return new_app_view(&ctx, &v, &form, &errors, notice, status).await;
        }
    };
    let project = projects::Entity::find_by_id(app.project_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let to = match form.environment.trim() {
        "" => format!("/projects/{}", project.slug),
        env => format!("/projects/{}?env={env}", project.slug),
    };
    super::navigate(&headers, &to)
}

/// Which source the service form opens on: `image`, `git` or `compose`.
#[derive(Debug, Default, Deserialize)]
struct SourceQuery {
    #[serde(default)]
    source: String,
}

async fn new_component(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(q): Query<SourceQuery>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    // The first service is the one people open; the next ones support it.
    let first = groups::components(&ctx.db, g.id).await?.is_empty();
    let form = AppForm {
        group: g.slug,
        role: if first { "public" } else { "internal" }.into(),
        source: q.source,
        ..AppForm::default()
    };
    super::apps::new_view(&ctx, &v, &form, &Default::default(), StatusCode::OK).await
}

async fn deploy_all(
    State(ctx): State<AppContext>,
    member: Member,
    Path(slug): Path<String>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    if let Some(r) = groups::components(&ctx.db, g.id)
        .await?
        .iter()
        .find_map(|c| super::session::locked(member.0.role(), c))
    {
        return Ok(r);
    }
    deploy::enqueue_group(&ctx, g.id).await?;
    format::redirect(&format!("/groups/{}", g.slug))
}

#[derive(serde::Deserialize)]
struct PreviewsForm {
    /// "on", "true" or "1" means on; anything else, or none, off.
    #[serde(default)]
    previews: Option<String>,
}

#[derive(serde::Deserialize)]
struct ServerForm {
    /// A server's id, or empty for the panel host.
    #[serde(default)]
    server: String,
}

/// Run the App on another server, before its first deploy.
async fn set_server(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ServerForm>,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let server = match form.server.trim() {
        "" => None,
        id => Some(id.parse().unwrap_or(0)),
    };
    match crate::models::servers::place_app(&ctx.db, &g, server).await? {
        Ok(()) => super::navigate(&headers, &format!("/groups/{}", g.slug)),
        Err(why) => {
            let data = serde_json::json!({"server_error": why});
            show_view_with(&ctx, &v, &g, StatusCode::UNPROCESSABLE_ENTITY, data).await
        }
    }
}

/// Turn pull request previews on or off. Off removes the open ones.
async fn set_previews(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    member: Member,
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
    // A preview runs an admin's Compose file a second time, host binds and
    // all: only an admin turns that on.
    if on && groups::admin_only(&ctx.db, g.id).await? {
        if let Err(r) = member.require(crate::models::users::Role::Admin) {
            return Ok(r);
        }
    }
    // Saved first: a pull request event meanwhile finds previews off.
    let mut row: groups::ActiveModel = g.clone().into();
    row.previews = Set(on);
    row.previews_admin = Set(on && member.0.role() >= crate::models::users::Role::Admin);
    row.update(&ctx.db).await?;
    if !on {
        for p in preview::of(&ctx.db, g.id).await? {
            preview::retire(&ctx, &p).await?;
        }
    }
    super::navigate(&headers, &format!("/groups/{}", g.slug))
}

/// Remove a preview by hand, then let a waiting one start.
/// Remove a preview, or an App with no services left in it.
async fn delete_app(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    let Some(parent) = g.preview_of else {
        if groups::components(&ctx.db, g.id).await?.is_empty() {
            groups::delete_if_empty(&ctx.db, g.id).await?;
            let to = projects::Entity::find_by_id(g.project_id)
                .one(&ctx.db)
                .await?
                .map_or_else(
                    || "/projects".to_string(),
                    |p| format!("/projects/{}", p.slug),
                );
            return super::navigate(&headers, &to);
        }
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Delete the App's services first, each from its Settings.",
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
        .add("/projects/{slug}/apps/new", get(new_in_project))
        .add("/apps/new", get(new))
        .add("/groups", post(create))
        .add("/groups/{slug}", get(show))
        .add("/groups/{slug}/deploy", post(deploy_all))
        .add("/groups/{slug}/clone", get(clone_form))
        .add("/groups/{slug}/clone", post(clone_app))
        .add(
            "/groups/{slug}/clone-report/dismiss",
            post(dismiss_clone_report),
        )
        .add("/groups/{slug}/previews", post(set_previews))
        .add("/groups/{slug}/server", post(set_server))
        .add("/groups/{slug}/delete", post(delete_app))
        .add("/groups/{slug}/env", post(env_upsert))
        .add("/groups/{slug}/env/{key}", delete(env_delete))
        .add("/groups/{slug}/components/new", get(new_component))
}
