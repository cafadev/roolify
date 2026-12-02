//! Projects: folders of apps. The home of the panel.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;
use sea_orm::{PaginatorTrait, QueryOrder};

use crate::models::{
    _entities::{apps, projects},
    apps::FormErrors,
    projects::{Model as Project, ProjectForm, DEFAULT_ID},
};

async fn project_or_404(ctx: &AppContext, slug: &str) -> Result<Project> {
    Project::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

/// Every project with its apps, by name.
pub async fn with_apps(ctx: &AppContext) -> Result<Vec<(projects::Model, Vec<apps::Model>)>> {
    let list = projects::Entity::find()
        .order_by_asc(projects::Column::Name)
        .all(&ctx.db)
        .await?;
    let all = apps::Entity::find()
        .order_by_asc(apps::Column::Slug)
        .all(&ctx.db)
        .await?;
    Ok(list
        .into_iter()
        .map(|p| {
            let mine = all
                .iter()
                .filter(|a| a.project_id == p.id)
                .cloned()
                .collect();
            (p, mine)
        })
        .collect())
}

/// Project choices for a select, with `selected` marking one.
pub async fn options(ctx: &AppContext, selected: i64) -> Result<Vec<serde_json::Value>> {
    let list = projects::Entity::find()
        .order_by_asc(projects::Column::Name)
        .all(&ctx.db)
        .await?;
    Ok(list
        .into_iter()
        .map(|p| serde_json::json!({"id": p.id, "name": p.name, "selected": p.id == selected}))
        .collect())
}

fn form_view(
    v: &TeraView,
    form: &ProjectForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let html = format::render().view(
        v,
        "projects/new.html",
        data!({"form": form, "errors": errors}),
    )?;
    Ok((status, html).into_response())
}

async fn index(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
) -> Result<Response> {
    let list: Vec<_> = with_apps(&ctx)
        .await?
        .into_iter()
        .map(|(p, a)| serde_json::json!({"project": p, "apps": a}))
        .collect();
    format::render().view(&v, "projects/index.html", data!({"projects": list}))
}

async fn new(ViewEngine(v): ViewEngine<TeraView>) -> Result<Response> {
    form_view(
        &v,
        &ProjectForm::default(),
        &FormErrors::new(),
        StatusCode::OK,
    )
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    headers: HeaderMap,
    Form(form): Form<ProjectForm>,
) -> Result<Response> {
    match form.validate(&ctx.db, None).await {
        Ok(row) => {
            let p = row.insert(&ctx.db).await?;
            super::navigate(&headers, &format!("/projects/{}", p.slug))
        }
        Err(Ok(errors)) => form_view(&v, &form, &errors, StatusCode::UNPROCESSABLE_ENTITY),
        Err(Err(db)) => Err(db.into()),
    }
}

fn show_view(
    v: &TeraView,
    project: &Project,
    apps: &[apps::Model],
    form: &ProjectForm,
    errors: &FormErrors,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let html = format::render().view(
        v,
        "projects/show.html",
        data!({"project": project, "apps": apps, "form": form, "errors": errors, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn project_apps(ctx: &AppContext, id: i64) -> Result<Vec<apps::Model>> {
    use sea_orm::{ColumnTrait, QueryFilter};
    Ok(apps::Entity::find()
        .filter(apps::Column::ProjectId.eq(id))
        .order_by_asc(apps::Column::Slug)
        .all(&ctx.db)
        .await?)
}

fn form_of(p: &Project) -> ProjectForm {
    ProjectForm {
        name: p.name.clone(),
        slug: p.slug.clone(),
        description: p.description.clone().unwrap_or_default(),
    }
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let list = project_apps(&ctx, p.id).await?;
    show_view(
        &v,
        &p,
        &list,
        &form_of(&p),
        &FormErrors::new(),
        None,
        StatusCode::OK,
    )
}

async fn update(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ProjectForm>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    match form.validate(&ctx.db, Some(p.id)).await {
        Ok(mut row) => {
            row.id = sea_orm::ActiveValue::Unchanged(p.id);
            let saved = row.update(&ctx.db).await?;
            super::navigate(&headers, &format!("/projects/{}", saved.slug))
        }
        Err(Ok(errors)) => {
            let list = project_apps(&ctx, p.id).await?;
            show_view(
                &v,
                &p,
                &list,
                &form,
                &errors,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        Err(Err(db)) => Err(db.into()),
    }
}

async fn delete(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    use sea_orm::{ColumnTrait, QueryFilter};
    let p = project_or_404(&ctx, &slug).await?;
    let count = apps::Entity::find()
        .filter(apps::Column::ProjectId.eq(p.id))
        .count(&ctx.db)
        .await?;
    let refusal = if p.id == DEFAULT_ID {
        Some("New apps land in the default project, so it cannot be deleted.")
    } else if count > 0 {
        Some("Move or delete its apps first.")
    } else {
        None
    };
    if let Some(why) = refusal {
        let list = project_apps(&ctx, p.id).await?;
        return show_view(
            &v,
            &p,
            &list,
            &form_of(&p),
            &FormErrors::new(),
            Some(why),
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    }
    projects::Entity::delete_by_id(p.id).exec(&ctx.db).await?;
    super::navigate(&headers, "/projects")
}

async fn root() -> Result<Response> {
    format::redirect("/projects")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/", get(root))
        .add("/projects", get(index))
        .add("/projects", post(create))
        .add("/projects/new", get(new))
        .add("/projects/{slug}", get(show))
        .add("/projects/{slug}", post(update))
        .add("/projects/{slug}/delete", post(delete))
}
