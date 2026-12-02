use async_trait::async_trait;
use loco_rs::{
    app::{AppContext, Hooks, Initializer},
    bgworker::{BackgroundWorker, Queue},
    boot::ServeParams,
    boot::{create_app, BootResult, StartMode},
    config::Config,
    controller::AppRoutes,
    db::{self, truncate_table},
    environment::Environment,
    task::Tasks,
    Result,
};
use migration::Migrator;
use std::path::Path;

#[allow(unused_imports)]
use crate::{
    controllers, initializers, models::_entities::users, tasks, workers::downloader::DownloadWorker,
};

pub struct App;
#[async_trait]
impl Hooks for App {
    fn app_name() -> &'static str {
        env!("CARGO_CRATE_NAME")
    }

    fn app_version() -> String {
        format!(
            "{} ({})",
            env!("CARGO_PKG_VERSION"),
            option_env!("BUILD_SHA")
                .or(option_env!("GITHUB_SHA"))
                .unwrap_or("dev")
        )
    }

    async fn boot(
        mode: StartMode,
        environment: &Environment,
        config: Config,
    ) -> Result<BootResult> {
        create_app::<Self, Migrator>(mode, environment, config).await
    }

    /// Serve on the listener from `settings.listen` (a Unix socket in
    /// production) instead of Loco's TCP-only default.
    async fn serve(app: axum::Router, ctx: &AppContext, _params: &ServeParams) -> Result<()> {
        let settings = crate::settings::Settings::from_ctx(ctx)?;
        tracing::info!(listen = ?settings.listen, "listening");
        let ctx = ctx.clone();
        let shutdown = async move {
            loco_rs::boot::shutdown_signal().await;
            tracing::info!("shutting down...");
            Self::on_shutdown(&ctx).await;
        };
        crate::listen::serve(app, &settings.listen, shutdown).await?;
        Ok(())
    }

    /// Load the secret key before anything can read or write env values, so a
    /// bad key file stops the boot instead of failing the first deploy.
    async fn after_context(ctx: AppContext) -> Result<AppContext> {
        let settings = crate::settings::Settings::from_ctx(&ctx)?;
        let key = crate::secrets::SecretKey::load_or_create(&settings.data_dir.join("secret.key"))
            .map_err(|e| loco_rs::Error::string(&e.to_string()))?;
        ctx.shared_store.insert(key);
        ctx.shared_store.insert(settings);
        Ok(ctx)
    }

    async fn initializers(_ctx: &AppContext) -> Result<Vec<Box<dyn Initializer>>> {
        Ok(vec![Box::new(
            initializers::view_engine::ViewEngineInitializer,
        )])
    }

    fn routes(_ctx: &AppContext) -> AppRoutes {
        AppRoutes::with_default_routes() // controller routes below
    }
    async fn connect_workers(ctx: &AppContext, queue: &Queue) -> Result<()> {
        queue.register(DownloadWorker::build(ctx)).await?;
        Ok(())
    }

    #[allow(unused_variables)]
    fn register_tasks(tasks: &mut Tasks) {
        // tasks-inject (do not remove)
    }
    async fn truncate(ctx: &AppContext) -> Result<()> {
        truncate_table(&ctx.db, users::Entity).await?;
        Ok(())
    }
    async fn seed(ctx: &AppContext, base: &Path) -> Result<()> {
        db::seed::<users::ActiveModel>(&ctx.db, &base.join("users.yaml").display().to_string())
            .await?;
        Ok(())
    }
}
