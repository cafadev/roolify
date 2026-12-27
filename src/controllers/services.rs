//! One-click services: browse Coolify's templates, then install one into an
//! App, a component per service, with its generated secrets.

use axum::http::{header, HeaderMap, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::session::Member;
use crate::{
    catalog::{self, Entry, Template},
    convert::{self, Plan},
    deploy,
    models::{
        _entities::{app_volumes, apps as app_rows, component_files, group_env_vars},
        apps::{self, validate_slug, FormErrors},
        env_vars, groups, projects,
        projects::DEFAULT_ID,
        users::Role,
    },
    secrets::SecretKey,
    settings::Settings,
    views::Views,
};

#[derive(Debug, Default, Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
    /// A category slug; empty shows them all.
    #[serde(default)]
    category: String,
    /// "list" for a table; cards otherwise.
    #[serde(default)]
    view: String,
    /// The App what is picked joins, by slug.
    #[serde(default)]
    app: String,
}

/// A catalog link that keeps the search: `?view=list&category=ai&q=...`,
/// and the App.
fn catalog_href(list: bool, category: &str, q: &str, app: &str) -> String {
    let enc: String = q
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let parts: Vec<String> = [
        list.then(|| "view=list".to_string()),
        (!category.is_empty()).then(|| format!("category={category}")),
        (!q.is_empty()).then(|| format!("q={enc}")),
        (!app.is_empty()).then(|| format!("app={app}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    format!("?{}", parts.join("&"))
}

fn card(t: &Template) -> serde_json::Value {
    serde_json::json!({"name": t.name, "slogan": t.slogan, "category": t.category, "tested": t.tested, "logo": t.logo})
}

/// A template's vendored logo. They change only with a re-vendor, so the
/// browser keeps them; the CSP stops an SVG opened on its own from running.
async fn logo(Path(file): Path<String>) -> Result<Response> {
    let bytes = catalog::logo(&file).ok_or(Error::NotFound)?;
    let kind = match file.rsplit_once('.').map(|(_, ext)| ext) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        _ => return Err(Error::NotFound),
    };
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

async fn project(ctx: &AppContext, slug: &str) -> Result<projects::Model> {
    projects::Model::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

/// The App `slug` of project `project_id`; none when it names no such App.
async fn app_of(ctx: &AppContext, project_id: i64, slug: &str) -> Result<Option<groups::Model>> {
    Ok(groups::find_by_slug(&ctx.db, slug.trim())
        .await?
        .filter(|g| g.project_id == project_id && g.preview_of.is_none()))
}

async fn index(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(s): Query<Search>,
) -> Result<Response> {
    let p = project(&ctx, &slug).await?;
    let all = catalog::list()?;
    let group = app_of(&ctx, p.id, &s.app).await?;
    let app = group.as_ref().map_or("", |g| g.slug.as_str());
    // Appended to the links into a template or a database.
    let with_app = |href: String| match app {
        "" => href,
        a if href.contains('?') => format!("{href}&app={a}"),
        a => format!("{href}?app={a}"),
    };
    let q = s.q.trim().to_lowercase();
    let hit =
        |fields: &[&str]| q.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(&q));
    // Roolify's own databases lead the Databases section: one click, a
    // volume, a generated password and backups.
    let builtin: Vec<serde_json::Value> = crate::models::databases::KINDS
        .iter()
        .filter(|k| hit(&[k.label, k.kind, "database"]))
        .map(|k| {
            serde_json::json!({
                "name": k.label, "builtin": true, "tested": true,
                "slogan": "Built in: a data volume, a generated password and backups.",
                "href": with_app(format!("/projects/{}/databases/new?kind={}", p.slug, k.kind)),
                "logo": (k.kind == "postgres").then_some("postgresql.svg"),
            })
        })
        .collect();
    let mut sections: Vec<(&str, &str, Vec<serde_json::Value>)> = Vec::new();
    if !builtin.is_empty() {
        sections.push(("databases", "Databases", builtin));
    }
    let mut entries: Vec<&Entry> = all
        .iter()
        .filter(|t| hit(&[&t.name, &t.slogan, &t.category]))
        .collect();
    // Tested first, blocked last, then by name, inside each section.
    entries.sort_by(|a, b| {
        b.tested
            .cmp(&a.tested)
            .then_with(|| a.blocked.is_some().cmp(&b.blocked.is_some()))
            .then_with(|| a.name.cmp(&b.name))
    });
    for t in entries {
        let (slug, label) = catalog::category(&t.category);
        let item = serde_json::json!({
            "name": t.name, "slogan": t.slogan, "tested": t.tested, "logo": t.logo,
            "blocked": t.blocked,
            "href": with_app(format!("/projects/{}/services/new/{}", p.slug, t.name)),
        });
        match sections.iter_mut().find(|s| s.0 == slug) {
            Some(sec) => sec.2.push(item),
            None => sections.push((slug, label, vec![item])),
        }
    }
    // Databases first, Other last, the rest by name.
    sections.sort_by_key(|s| (s.0 != "databases", s.0 == "other", s.1));
    let picked = s.category.trim();
    let chips: Vec<_> = sections
        .iter()
        .map(|sec| {
            serde_json::json!({
                "slug": sec.0, "label": sec.1, "count": sec.2.len(), "on": sec.0 == picked,
                "href": catalog_href(s.view == "list", sec.0, s.q.trim(), app),
            })
        })
        .collect();
    let shown: Vec<_> = sections
        .iter()
        .filter(|sec| picked.is_empty() || sec.0 == picked)
        .map(|sec| serde_json::json!({"slug": sec.0, "label": sec.1, "items": sec.2}))
        .collect();
    format::render().view(
        &v,
        "services/index.html",
        data!({
            "project": p, "section": "apps", "q": s.q.trim(), "category": picked, "app": group,
            "list": s.view == "list", "chips": chips, "sections": shown, "total": all.len(),
            "grid_href": catalog_href(false, picked, s.q.trim(), app),
            "list_href": catalog_href(true, picked, s.q.trim(), app),
            "all_href": catalog_href(s.view == "list", "", s.q.trim(), app),
        }),
    )
}

#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub struct ServiceForm {
    #[serde(default)]
    pub template: String,
    #[serde(default)]
    pub project_id: String,
    /// The App of the project its components join, by slug.
    #[serde(default)]
    pub group: String,
    /// Where they run; see [`crate::models::servers::pick`].
    #[serde(default)]
    pub server: Option<String>,
    /// `image:<service>` fields: the image each component runs.
    #[serde(flatten)]
    pub images: std::collections::HashMap<String, String>,
}

impl ServiceForm {
    /// The image typed for `service`, else the template's.
    fn image<'a>(&'a self, service: &str, default: &'a str) -> &'a str {
        self.images
            .get(&format!("image:{service}"))
            .map_or(default, |s| s.trim())
    }
}

async fn form_view(
    ctx: &AppContext,
    v: &Views,
    t: &Template,
    form: &ServiceForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let p = projects::Entity::find_by_id(form.project_id.parse().unwrap_or(DEFAULT_ID))
        .one(&ctx.db)
        .await?;
    let project_id = p.as_ref().map_or(DEFAULT_ID, |p| p.id);
    let app_groups = groups::choices(&ctx.db, project_id, form.group.trim()).await?;
    let group = app_of(ctx, project_id, &form.group).await?;
    let servers =
        crate::models::servers::choices(&ctx.db, form.server.as_deref(), group.map(|g| g.id))
            .await?;
    let (components, ignored, blocked) = match convert::convert(t, None) {
        Ok(plan) => (
            plan.components
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "name": c.name, "role": c.role.as_str(), "port": c.port,
                        "image": form.image(&c.name, &c.image),
                    })
                })
                .collect::<Vec<_>>(),
            plan.ignored,
            None,
        ),
        Err(why) => (Vec::new(), Vec::new(), Some(why)),
    };
    let html = format::render().view(
        v,
        "services/new.html",
        data!({
            "project": p, "section": "apps", "template": card(t), "components": components,
            "ignored": ignored, "blocked": blocked, "form": form, "errors": errors,
            "app_groups": app_groups, "servers": servers, "server_error": errors.get("server"),
        }),
    )?;
    Ok((status, html).into_response())
}

async fn new(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, name)): Path<(String, String)>,
    Query(s): Query<Search>,
) -> Result<Response> {
    let p = project(&ctx, &slug).await?;
    let t = catalog::find(&name)?.ok_or(Error::NotFound)?;
    let form = ServiceForm {
        template: t.name.clone(),
        project_id: p.id.to_string(),
        group: s.app.trim().into(),
        ..ServiceForm::default()
    };
    form_view(&ctx, &v, &t, &form, &FormErrors::new(), StatusCode::OK).await
}

/// Check that the template fits in App `g`: every component's name and image
/// and every variable; return the plan with the typed images in place.
async fn check(
    ctx: &AppContext,
    t: &Template,
    form: &ServiceForm,
    g: &groups::Model,
    settings: &Settings,
    server: Option<&crate::models::servers::Model>,
    errors: &mut FormErrors,
) -> Result<Option<Plan>> {
    let slug = g.slug.as_str();
    let members = groups::components(&ctx.db, g.id).await?;
    let public = catalog::public(t).map(|(s, _)| format!("{slug}-{}", s.replace('_', "-")));
    let url = public.and_then(|p| {
        crate::proxy::public_ip(settings, server)
            .map(|ip| format!("http://{}", crate::proxy::sslip_host(Some(&p), ip)))
    });
    let mut plan = match convert::convert(t, url.as_deref()) {
        Ok(plan) => plan,
        Err(why) => {
            errors.insert("template", why);
            return Ok(None);
        }
    };
    if server.is_some() && plan.components.iter().any(|c| !c.files.is_empty()) {
        errors.insert("server", deploy::REMOTE_FILES.into());
    }
    // The App's variables reach every component, so a second value for one
    // would change what already runs.
    let set = group_env_vars::Entity::find()
        .filter(group_env_vars::Column::GroupId.eq(g.id))
        .all(&ctx.db)
        .await?;
    if let Some((k, _)) = plan
        .app_vars
        .iter()
        .find(|(k, _)| set.iter().any(|v| v.key == *k))
    {
        errors.insert(
            "group",
            format!("{slug} already sets {k}, which this template needs. Pick another App."),
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    for c in &mut plan.components {
        let image = form.image(&c.name, &c.image).to_string();
        if let Err(e) = apps::validate_image(&image) {
            errors.insert("images", format!("{}: {e}", c.name));
        }
        c.image = image;
        let full = format!("{slug}-{}", c.name.replace('_', "-"));
        if !apps::valid_name(&c.name) {
            errors.insert(
                "group",
                format!("The service {} has a name Roolify cannot use.", c.name),
            );
        } else if members
            .iter()
            .any(|m| m.name.as_deref() == Some(c.name.as_str()))
        {
            errors.insert(
                "group",
                format!(
                    "{slug} already has a service called {}. Pick another App.",
                    c.name
                ),
            );
        } else if validate_slug(&full).is_err() {
            errors.insert(
                "group",
                format!("{full} is too long; pick an App with a shorter name."),
            );
        } else if !seen.insert(full.clone())
            || apps::Model::slug_taken(&ctx.db, &full, None).await?
        {
            errors.insert("group", format!("{full} is already taken."));
        }
    }
    Ok(errors.is_empty().then_some(plan))
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(form): Form<ServiceForm>,
) -> Result<Response> {
    let t = catalog::find(form.template.trim())?.ok_or(Error::NotFound)?;
    let settings = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    let mut errors = FormErrors::new();
    let project = projects::Entity::find_by_id(form.project_id.parse().unwrap_or(DEFAULT_ID))
        .one(&ctx.db)
        .await?;
    if project.is_none() {
        errors.insert("group", "Pick a project.".into());
    }
    let group = match &project {
        Some(p) => app_of(&ctx, p.id, &form.group).await?,
        None => None,
    };
    let server = match &group {
        Some(g) => crate::models::servers::pick(&ctx.db, form.server.as_deref(), g.id).await?,
        None => Ok(None),
    };
    let server = match server {
        Ok(Some(id)) => {
            crate::models::servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
        }
        Ok(None) => None,
        Err(why) => {
            errors.insert("server", why);
            None
        }
    };
    let plan = match &group {
        Some(g) => check(&ctx, &t, &form, g, &settings, server.as_ref(), &mut errors).await?,
        None => {
            errors
                .entry("group")
                .or_insert_with(|| groups::PICK_ONE.into());
            None
        }
    };
    let ports = plan.as_ref().and_then(|p| {
        p.components.iter().find(|c| {
            c.advanced
                .as_deref()
                .is_some_and(crate::advanced::publishes_ports)
        })
    });
    if let (Some(c), true) = (ports, me.role() < Role::Admin) {
        errors.insert(
            "template",
            format!("{}: {}", c.name, crate::advanced::PORTS_ADMIN_ONLY),
        );
    }
    let (Some(project), Some(g), Some(plan), true) = (project, group, plan, errors.is_empty())
    else {
        return form_view(
            &ctx,
            &v,
            &t,
            &form,
            &errors,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let slug = g.slug.as_str();
    let first = groups::components(&ctx.db, g.id).await?.is_empty();
    let mut added = Vec::new();
    let txn = ctx.db.begin().await?;
    for (k, value) in &plan.app_vars {
        group_env_vars::ActiveModel {
            group_id: Set(g.id),
            key: Set(k.clone()),
            value_sealed: Set(key.seal(value)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    for c in plan.components {
        let row = app_rows::ActiveModel {
            slug: Set(format!("{slug}-{}", c.name.replace('_', "-"))),
            name: Set(Some(c.name.clone())),
            group_id: Set(Some(g.id)),
            server_id: Set(server.as_ref().map(|s| s.id)),
            role: Set(c.role.as_str().into()),
            image: Set(c.image),
            port: Set(i64::from(c.port)),
            command: Set(c.command),
            advanced: Set(c.advanced),
            project_id: Set(project.id),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
        for (k, value) in c.env {
            env_vars::ActiveModel {
                app_id: Set(row.id),
                key: Set(k),
                value_sealed: Set(key.seal(&value)),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        for (name, mount_path) in c.volumes {
            app_volumes::ActiveModel {
                app_id: Set(row.id),
                name: Set(name),
                mount_path: Set(mount_path),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        for (path, content) in c.files {
            component_files::ActiveModel {
                app_id: Set(row.id),
                path: Set(path),
                content: Set(content),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        added.push(row);
    }
    txn.commit().await?;
    // The services already in the App are not part of this: they stay up.
    if first {
        deploy::enqueue_group(&ctx, g.id).await?;
    } else {
        deploy::enqueue_added(&ctx, added).await?;
    }
    super::navigate(&headers, &format!("/groups/{slug}"))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/projects/{slug}/services/new", get(index))
        .add("/projects/{slug}/services/new/{template}", get(new))
        .add("/services", post(create))
        .add("/catalog/logos/{file}", get(logo))
}
