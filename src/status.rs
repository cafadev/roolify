//! Whether each app is serving, read from the database and one container
//! check per app. Drives the status marks and the accent tiles.

use std::collections::HashMap;

use loco_rs::Result;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::{
    engine::Engine,
    models::{
        _entities::{app_groups, apps, deployments},
        apps::Role,
        deployments::{Status, Step},
        servers,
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
    /// The step the deployment in progress is on, as shown ("Health").
    pub step: Option<String>,
    /// A previous version is switched in, so a running deploy is not an outage.
    pub serving: bool,
    /// Why nothing is serving; set only when down.
    pub why: Option<String>,
    /// The failed deploy behind `why`, to open from the alert.
    pub failed_deploy: Option<i64>,
    /// `why` without the deploy, to group alerts by; set when down and not
    /// waiting on a first deploy in progress (that one shows instead).
    pub cause: Option<Cause>,
    pub latest: Option<Latest>,
}

/// The newest deploy of an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Latest {
    pub id: i64,
    pub status: String,
    pub at: String,
}

/// How much of a deploy error an alert quotes.
const WHY_MAX: usize = 160;

fn step_label(step: Option<&str>) -> Option<&'static str> {
    step.and_then(Step::parse).map(Step::label)
}

/// What took an App down, without the deploy that did: Apps down for the
/// same cause share one alert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cause {
    /// "deploy", "run" (a job's run) or "stopped" (its container).
    pub kind: &'static str,
    /// The step the deploy failed at, as shown ("Start").
    pub step: Option<&'static str>,
    /// The first line of the error.
    pub error: Option<String>,
}

impl Cause {
    const STOPPED: Self = Self {
        kind: "stopped",
        step: None,
        error: None,
    };

    fn of(d: &deployments::Model) -> Self {
        let run = crate::deploy::RUN_SOURCES.contains(&d.source.as_str());
        Self {
            kind: if run { "run" } else { "deploy" },
            step: if run {
                None
            } else {
                step_label(d.step.as_deref())
            },
            error: d
                .error
                .as_deref()
                .and_then(|e| e.lines().map(str::trim).find(|l| !l.is_empty()))
                .map(|l| l.chars().take(WHY_MAX).collect()),
        }
    }

    /// "Deploy #4 failed at Pull: <first line of the error>", or "Run #4
    /// failed: ..." for a run of a job on its own.
    fn why(&self, id: Option<i64>) -> String {
        let Some(id) = id.filter(|_| self.kind != "stopped") else {
            return "Its container stopped.".to_string();
        };
        let what = if self.kind == "run" { "Run" } else { "Deploy" };
        let mut why = format!("{what} #{id} failed");
        if let Some(step) = self.step {
            why.push_str(" at ");
            why.push_str(step);
        }
        match &self.error {
            Some(line) => {
                why.push_str(": ");
                why.push_str(line);
            }
            None => why.push('.'),
        }
        why
    }
}

/// Alert rows (`{"app", "status", ...}`) whose App is down, one group per
/// cause in the order the causes first appear: `{"cause", "apps", "latest"}`,
/// `latest` the newest failed deploy among them.
#[must_use]
pub fn down_by_cause(accents: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut groups: Vec<(&serde_json::Value, Vec<&serde_json::Value>)> = Vec::new();
    for a in accents {
        let cause = &a["status"]["cause"];
        if cause.is_null() {
            continue;
        }
        match groups.iter_mut().find(|(c, _)| *c == cause) {
            Some((_, apps)) => apps.push(a),
            None => groups.push((cause, vec![a])),
        }
    }
    groups
        .into_iter()
        .map(|(cause, apps)| {
            let latest = apps
                .iter()
                .filter_map(|a| a["status"]["failed_deploy"].as_i64())
                .max();
            serde_json::json!({"cause": cause, "apps": apps, "latest": latest})
        })
        .collect()
}

/// # Errors
/// Database failure. Docker failures become `AppState::Unknown`.
pub async fn states(
    db: &DatabaseConnection,
    engine: &dyn Engine,
    list: &[apps::Model],
) -> Result<HashMap<i64, AppStatus>> {
    check(db, Some(engine), list).await
}

/// The server of every App placed on one, by App (group) id.
///
/// # Errors
/// Database failure.
pub async fn placements(db: &DatabaseConnection) -> Result<HashMap<i64, servers::Model>> {
    let all: HashMap<i64, servers::Model> = servers::all(db)
        .await?
        .into_iter()
        .map(|s| (s.id, s))
        .collect();
    Ok(app_groups::Entity::find()
        .filter(app_groups::Column::ServerId.is_not_null())
        .all(db)
        .await?
        .into_iter()
        .filter_map(|g| Some((g.id, all.get(&g.server_id?)?.clone())))
        .collect())
}

/// The server component `a` runs on, `None` for the panel host.
#[must_use]
pub fn server_of<'a>(
    placed: &'a HashMap<i64, servers::Model>,
    a: &apps::Model,
) -> Option<&'a servers::Model> {
    a.group_id.and_then(|g| placed.get(&g))
}

/// [`states`], each component checked on the server it runs on. A server
/// that cannot be reached in time shows its components as unknown.
///
/// # Errors
/// Database failure.
pub async fn states_everywhere(
    deps: &crate::deploy::Deps,
    list: &[apps::Model],
) -> Result<HashMap<i64, AppStatus>> {
    let placed = placements(&deps.db).await?;
    let mut by_server: std::collections::BTreeMap<Option<i64>, Vec<apps::Model>> =
        std::collections::BTreeMap::new();
    for a in list {
        by_server
            .entry(server_of(&placed, a).map(|s| s.id))
            .or_default()
            .push(a.clone());
    }
    let mut out = HashMap::new();
    for (server, members) in by_server {
        let server = server.and_then(|id| placed.values().find(|s| s.id == id).cloned());
        let aimed = match server {
            None => Some(deps.clone()),
            Some(s) => tokio::time::timeout(INSPECT_TIMEOUT, deps.on(Some(s)))
                .await
                .ok()
                .and_then(Result::ok),
        };
        let engine = aimed.as_ref().map(|d| d.engine.as_ref());
        out.extend(check(&deps.db, engine, &members).await?);
    }
    Ok(out)
}

async fn check(
    db: &DatabaseConnection,
    engine: Option<&dyn Engine>,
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
        // A job serves nothing: it is as well as its last finished run, and
        // a run is not a deploy.
        let job = app.role() == Role::Job;
        let last_run = mine.iter().copied().find(|d| {
            matches!(
                Status::parse(&d.status),
                Some(Status::Succeeded | Status::Failed)
            )
        });
        let running = mine.iter().filter(|_| !job).find(|d| {
            matches!(
                Status::parse(&d.status),
                Some(Status::Queued | Status::Running)
            )
        });
        let deploying = running.map(|d| d.id);
        let step = running
            .and_then(|d| step_label(d.step.as_deref()))
            .map(str::to_string);
        let serving = app.current_deployment_id.is_some();
        let current = app
            .current_deployment_id
            .and_then(|id| mine.iter().find(|d| d.id == id))
            .and_then(|d| d.container_name.clone());
        let last_failed = mine
            .iter()
            .copied()
            .find(|d| Status::parse(&d.status) == Some(Status::Failed));
        let latest = mine.first().map(|d| Latest {
            id: d.id,
            status: d.status.clone(),
            at: d.created_at.format("%Y-%m-%d %H:%M").to_string(),
        });
        async move {
            let (state, cause, failed_deploy) = match (job, current) {
                (true, _) => match last_run {
                    Some(d) if d.status == Status::Failed.as_str() => {
                        (AppState::Down, Some(Cause::of(d)), Some(d.id))
                    }
                    Some(_) => (AppState::Up, None, None),
                    None => (AppState::NotDeployed, None, None),
                },
                (false, Some(name)) => match engine.map(|e| e.is_running(&name)) {
                    Some(running) => match tokio::time::timeout(INSPECT_TIMEOUT, running).await {
                        Ok(Ok(true)) => (AppState::Up, None, None),
                        Ok(Ok(false)) => (AppState::Down, Some(Cause::STOPPED), None),
                        Ok(Err(_)) | Err(_) => (AppState::Unknown, None, None),
                    },
                    // Its server could not be reached.
                    None => (AppState::Unknown, None, None),
                },
                // Nothing was ever switched in: down once a deploy has failed.
                (false, None) => match last_failed {
                    Some(d) => (AppState::Down, Some(Cause::of(d)), Some(d.id)),
                    None => (AppState::NotDeployed, None, None),
                },
            };
            let why = cause.as_ref().map(|c| c.why(failed_deploy));
            let status = AppStatus {
                state,
                deploying,
                step,
                serving,
                why,
                failed_deploy,
                cause: cause.filter(|_| serving || deploying.is_none()),
                latest,
            };
            (app.id, status)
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
    pub apps_down: usize,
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
        .filter(deployments::Column::Source.is_not_in(crate::deploy::RUN_SOURCES))
        .count(db)
        .await?;
    Ok(Summary {
        apps_up: states.values().filter(|s| s.state == AppState::Up).count(),
        apps_down: states
            .values()
            .filter(|s| s.state == AppState::Down)
            .count(),
        apps_total: states.len(),
        deploys_today,
    })
}
