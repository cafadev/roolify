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
    controllers,
    engine::{DockerEngine, Engine},
    initializers,
    loghub::LogHub,
    models::_entities::users,
    proxy::{CaddyProxy, Proxy, ADMIN_SOCKET},
    tasks,
    workers::deploy::DeployWorker,
};
use std::sync::Arc;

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
        // Logins a push cut short left behind.
        let _ = std::fs::remove_dir_all(settings.data_dir.join(crate::builder::PUSH_DIR));
        let builder: Arc<dyn crate::builder::Builder> = Arc::new(
            crate::builder::CliBuilder::local(settings.data_dir.join("known_hosts")),
        );
        ctx.shared_store.insert(builder);
        let compose: Arc<dyn crate::compose::Compose> = Arc::new(crate::compose::CliCompose);
        ctx.shared_store.insert(compose);
        let dumper: Arc<dyn crate::backup::Dumper> = Arc::new(crate::backup::CliDumper::default());
        ctx.shared_store.insert(dumper);
        let settings_dir = settings.data_dir.clone();
        ctx.shared_store.insert(settings);
        ctx.shared_store.insert(LogHub::default());
        ctx.shared_store.insert(crate::lockout::Lockout::default());
        ctx.shared_store
            .insert(crate::terminal::Sessions::default());
        let engine: Arc<dyn Engine> = Arc::new(DockerEngine::connect()?);
        ctx.shared_store.insert(engine);
        let proxy: Arc<dyn Proxy> = Arc::new(CaddyProxy {
            admin_socket: ADMIN_SOCKET.into(),
        });
        ctx.shared_store.insert(proxy);
        let notifier: Arc<dyn crate::notify::Notifier> = Arc::new(crate::notify::LiveNotifier);
        ctx.shared_store.insert(notifier);
        let shipper: Arc<dyn crate::drains::Shipper> = Arc::new(crate::drains::LiveShipper);
        ctx.shared_store.insert(shipper);
        let idp: Arc<dyn crate::sso::IdentityProvider> = Arc::new(crate::sso::LiveIdentityProvider);
        ctx.shared_store.insert(idp);
        let connector: Arc<dyn crate::servers::Connector> =
            Arc::new(crate::servers::SshConnector::new(
                settings_dir.join("servers"),
                settings_dir.join("known_hosts"),
            ));
        ctx.shared_store.insert(connector);
        let shell: Arc<dyn crate::servers::Shell> = Arc::new(crate::servers::LocalShell);
        ctx.shared_store.insert(shell);
        Ok(ctx)
    }

    async fn initializers(_ctx: &AppContext) -> Result<Vec<Box<dyn Initializer>>> {
        Ok(vec![Box::new(
            initializers::view_engine::ViewEngineInitializer,
        )])
    }

    /// Make sure Caddy runs and serves the current routes, then start over
    /// any deploy a restart cut short; each step is idempotent.
    async fn after_routes(router: axum::Router, ctx: &AppContext) -> Result<axum::Router> {
        let mut settings = crate::settings::Settings::from_ctx(ctx)?;
        // What an admin saved in Settings wins over the environment. Read
        // here, once the migrations have run.
        if let Some(key) = ctx.shared_store.get::<crate::secrets::SecretKey>() {
            match crate::settings::Overrides::load(&ctx.db, &key).await {
                Ok(saved) => {
                    settings = settings.with(&saved);
                    ctx.shared_store.insert(settings.clone());
                }
                Err(e) => tracing::warn!(error = %e, "using the environment's settings"),
            }
        }
        // SFTP backup keys a crash left on disk. Only here, where the server
        // starts: `roolify task` runs after_context too, and must not take
        // the key of a backup the running server is using.
        let _ = std::fs::remove_dir_all(settings.data_dir.join(crate::backup::KEY_DIR));
        // Imports a stop cut short: failed, and their files gone.
        crate::dump_import::sweep(ctx).await;
        // Data copies a stop cut short: failed, to run again.
        crate::migrate::recover(ctx).await;
        if settings.manage_runtime {
            let deps = crate::deploy::Deps::from_ctx(ctx)?;
            crate::boot::ensure_runtime(deps.engine.as_ref(), &settings).await?;
            deps.sync_proxy(&ctx.db).await?;
        }
        if settings.manage_runtime {
            // An update stands once this version has stayed up a while.
            let data_dir = settings.data_dir.clone();
            tokio::spawn(async move {
                tokio::time::sleep(crate::update::SETTLE).await;
                if let Err(e) = crate::update::confirm(&data_dir) {
                    tracing::warn!(error = %e, "could not confirm the update");
                }
            });
            crate::update::spawn_auto(ctx.clone(), env!("CARGO_PKG_VERSION"));
            crate::backup::spawn_scheduler(ctx.clone());
            crate::schedule::spawn_scheduler(ctx.clone());
            crate::metrics::spawn_sampler(ctx.clone());
            crate::health::spawn(ctx.clone());
            crate::drains::spawn(ctx.clone());
        }
        // The environment is not checked when typed, so say it here.
        if let Some(why) = crate::routing::panel_base_refused(&ctx.db, &settings).await? {
            tracing::warn!(%why, "the base domain clashes with a name in use");
        }
        let ids = crate::deploy::recover(ctx).await?;
        if !ids.is_empty() {
            tracing::info!(?ids, "requeued interrupted deployments");
        }
        let (member, audit) = (ctx.clone(), ctx.clone());
        // The audit layer wraps the session check, so it sees who signed in.
        Ok(router
            .layer(axum::middleware::from_fn(move |req, next| {
                controllers::session::require_member(member.clone(), req, next)
            }))
            .layer(axum::middleware::from_fn(move |req, next| {
                controllers::audit::layer(audit.clone(), req, next)
            })))
    }

    fn routes(_ctx: &AppContext) -> AppRoutes {
        AppRoutes::with_default_routes() // controller routes below
            .add_route(controllers::session::routes())
            .add_route(controllers::sso::routes())
            .add_route(controllers::projects::routes())
            .add_route(controllers::apps::routes())
            .add_route(controllers::databases::routes())
            .add_route(controllers::services::routes())
            .add_route(controllers::backups::routes())
            .add_route(controllers::dump_import::routes())
            .add_route(controllers::deployments::routes())
            .add_route(controllers::hooks::routes())
            .add_route(controllers::settings::routes())
            .add_route(controllers::import::routes())
            .add_route(controllers::alerts::routes())
            .add_route(controllers::disk::routes())
            .add_route(controllers::log_drains::routes())
            .add_route(controllers::update::routes())
            .add_route(controllers::api::routes())
            .add_route(controllers::registries::routes())
            .add_route(controllers::servers::routes())
            .add_route(controllers::groups::routes())
            .add_route(controllers::terminal::routes())
            .add_route(controllers::audit::routes())
            .add_route(controllers::runtime::routes())
            .add_route(controllers::two_factor::routes())
            .add_route(controllers::members::routes())
            .add_route(controllers::swarm::routes())
            .add_route(controllers::leftovers::routes())
            .add_route(controllers::proxy::routes())
    }
    async fn connect_workers(ctx: &AppContext, queue: &Queue) -> Result<()> {
        queue.register(DeployWorker::build(ctx)).await?;
        queue
            .register(crate::workers::copy::CopyWorker::build(ctx))
            .await?;
        Ok(())
    }

    #[allow(unused_variables)]
    fn register_tasks(tasks: &mut Tasks) {
        // tasks-inject (do not remove)
        tasks.register(tasks::create_admin::CreateAdmin);
        tasks.register(tasks::restore_panel::RestorePanel);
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
