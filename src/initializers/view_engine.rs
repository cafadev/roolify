use async_trait::async_trait;
use axum::{Extension, Router as AxumRouter};
use loco_rs::{
    app::{AppContext, Initializer},
    controller::views::{engines, ViewEngine},
    Result,
};

pub struct ViewEngineInitializer;

#[async_trait]
impl Initializer for ViewEngineInitializer {
    fn name(&self) -> String {
        "view-engine".to_string()
    }

    async fn after_routes(&self, router: AxumRouter, _ctx: &AppContext) -> Result<AxumRouter> {
        let tera = engines::TeraView::build_with_post_process(|t| {
            crate::controllers::session::register_template_functions(t);
            Ok(())
        })?;
        let views = crate::views::Views(std::sync::Arc::new(tera));
        Ok(router.layer(Extension(ViewEngine::from(views))))
    }
}
