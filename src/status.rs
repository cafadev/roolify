//! Whether each app is serving, read from the database and one container
//! check per app. Drives the status marks and the accent tiles.

use std::collections::HashMap;

use loco_rs::Result;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::{
    engine::Engine,
    models::{
        _entities::{apps, deployments},
        deployments::Status,
    },
};

/// How long one container check may take before the app shows as unknown.
pub const INSPECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What an app serves right now. A failed redeploy leaves the previous
/// version up, so only "nothing serving" counts as down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppState {
    NotDeployed,
    Up,
    Down,
    /// Docker did not answer.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppStatus {
    pub state: AppState,
    /// The deployment in progress, if any.
    pub deploying: Option<i64>,
}

/// # Errors
/// Database failure. Docker failures become `AppState::Unknown`.
pub async fn states(
    db: &DatabaseConnection,
    engine: &dyn Engine,
    list: &[apps::Model],
) -> Result<HashMap<i64, AppStatus>> {
    let ids: Vec<i64> = list.iter().map(|a| a.id).collect();
    let deps = deployments::Entity::find()
        .filter(deployments::Column::AppId.is_in(ids))
        .order_by_desc(deployments::Column::Id)
        .all(db)
        .await?;
    // One container check per app, all at once, each cut short: a wedged
    // Docker daemon must not hold the page for bollard's 120 s default.
    let checks = list.iter().map(|app| {
        let mine: Vec<&deployments::Model> = deps.iter().filter(|d| d.app_id == app.id).collect();
        let deploying = mine
            .iter()
            .find(|d| {
                matches!(
                    Status::parse(&d.status),
                    Some(Status::Queued | Status::Running)
                )
            })
            .map(|d| d.id);
        let current = app
            .current_deployment_id
            .and_then(|id| mine.iter().find(|d| d.id == id))
            .and_then(|d| d.container_name.clone());
        let failed = mine
            .iter()
            .any(|d| Status::parse(&d.status) == Some(Status::Failed));
        async move {
            let state = match current {
                Some(name) => {
                    match tokio::time::timeout(INSPECT_TIMEOUT, engine.is_running(&name)).await {
                        Ok(Ok(true)) => AppState::Up,
                        Ok(Ok(false)) => AppState::Down,
                        Ok(Err(_)) | Err(_) => AppState::Unknown,
                    }
                }
                // Nothing was ever switched in: down once a deploy has failed.
                None if failed => AppState::Down,
                None => AppState::NotDeployed,
            };
            (app.id, AppStatus { state, deploying })
        }
    });
    let out: HashMap<i64, AppStatus> = futures_util::future::join_all(checks)
        .await
        .into_iter()
        .collect();
    Ok(out)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub apps_up: usize,
    pub apps_total: usize,
    pub deploys_today: u64,
}

/// # Errors
/// Database failure.
pub async fn summary(db: &DatabaseConnection, states: &HashMap<i64, AppStatus>) -> Result<Summary> {
    use sea_orm::PaginatorTrait;
    // SQLite stores created_at as "YYYY-MM-DD HH:MM:SS" in UTC; compare
    // dates in SQL rather than against a bound timestamp in another format.
    // ponytail: SQLite-specific; revisit with the Postgres move.
    let deploys_today = deployments::Entity::find()
        .filter(sea_orm::sea_query::Expr::cust(
            "date(created_at) = date('now')",
        ))
        .count(db)
        .await?;
    Ok(Summary {
        apps_up: states.values().filter(|s| s.state == AppState::Up).count(),
        apps_total: states.len(),
        deploys_today,
    })
}
