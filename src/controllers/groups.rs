//! The App page: an App's components, its env vars and "Deploy all".

use loco_rs::prelude::*;

use crate::{deploy, models::groups};

async fn group_or_404(ctx: &AppContext, slug: &str) -> Result<groups::Model> {
    groups::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

async fn deploy_all(State(ctx): State<AppContext>, Path(slug): Path<String>) -> Result<Response> {
    let g = group_or_404(&ctx, &slug).await?;
    deploy::enqueue_group(&ctx, g.id).await?;
    format::redirect(&format!("/groups/{}", g.slug))
}

pub fn routes() -> Routes {
    Routes::new().add("/groups/{slug}/deploy", post(deploy_all))
}
