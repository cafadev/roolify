//! Import from another platform. A reader per platform (see [`coolify`])
//! turns what it reads into a [`Plan`]: items Roolify can make, and what
//! stays behind with the reason. The plan waits in memory, bound to the
//! Admin who read it, until they pick what to make; [`apply`] makes it.
//! Data is not copied.
//!
//! Every made item is recorded in `import_origins` (source, host, kind,
//! key), so a second read of the same platform marks it "already
//! imported" under the name it got, and [`apply`] skips it.

pub mod caprover;
pub mod coolify;
pub mod copy;
pub mod dokku;
pub mod dokploy;
pub mod repo;

use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use loco_rs::prelude::*;
use sea_orm::{ActiveValue::Set, DatabaseConnection, QueryFilter};
use serde::Serialize;

use crate::{
    controllers::{audit, groups::NewApp},
    models::{
        _entities::{app_groups, import_origins},
        apps::{self, AppForm, BuildForm},
        databases, env_vars, environments, groups,
        projects::{self, ProjectForm},
    },
    secrets::SecretKey,
};

/// How long a preview waits for the Admin to pick.
const PLAN_TTL: Duration = Duration::from_secs(30 * 60);

/// Where a plan was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Coolify,
    Dokploy,
    CapRover,
    Dokku,
    /// A repository's PaaS files (app.json, render.yaml, fly.toml…).
    Repo,
}

impl Source {
    pub const ALL: [Self; 5] = [
        Self::Coolify,
        Self::Dokploy,
        Self::CapRover,
        Self::Dokku,
        Self::Repo,
    ];

    /// In URLs and the origin table.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coolify => "coolify",
            Self::Dokploy => "dokploy",
            Self::CapRover => "caprover",
            Self::Dokku => "dokku",
            Self::Repo => "repo",
        }
    }

    /// For people: "In Coolify", "Stays in Dokku".
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Coolify => "Coolify",
            Self::Dokploy => "Dokploy",
            Self::CapRover => "CapRover",
            Self::Dokku => "Dokku",
            Self::Repo => "repository files",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.as_str() == s)
    }

    /// Whether its reader is in: the hub shows it and [`read`] takes it.
    #[must_use]
    pub const fn available(self) -> bool {
        matches!(
            self,
            Self::Coolify | Self::Dokploy | Self::CapRover | Self::Dokku | Self::Repo
        )
    }

    /// The hub's tile heading: the names people look for.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Repo => "Heroku, Render, Fly.io, Railway",
            other => other.label(),
        }
    }

    /// One line on what comes over, for the hub.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Coolify | Self::Dokku => "Apps, variables, domains, databases",
            Self::Dokploy => "Apps, Compose files, variables, domains, databases",
            Self::CapRover => "Apps, variables, domains, one-click databases",
            Self::Repo => "Apps, workers, jobs, variables, databases",
        }
    }

    /// What comes over, for the hub.
    #[must_use]
    pub const fn blurb(self) -> &'static str {
        match self {
            Self::Coolify => "Reads Coolify's API v4 once with a token you paste. The token is not stored. Applications from an image or a Git repository and standalone databases come over; data does not: load it with a dump import after the database deploys.",
            Self::Dokploy => "Reads Dokploy's API once with an API key you paste. The key is not stored. Applications from Git or an image, Compose files typed into Dokploy and its databases come over; data does not: load it with a dump import after the database deploys.",
            Self::CapRover => "Logs in to CapRover once with the panel password you type. The password is not stored. Apps with their image or captain-definition, variables, domains and port, and one-click databases come over; data does not.",
            Self::Dokku => "Runs Dokku's read-only report commands on a server you added, or on this one, over its SSH connection. Nothing changes there. Apps, their variables and domains, and postgres, mysql, mariadb, mongo and redis services come over; data does not.",
            Self::Repo => "Heroku, Render, Fly.io and Railway: reads app.json and Procfile, render.yaml, fly.toml, railway.json or railway.toml from a Git repository you name. Nothing is stored; generated secrets get new values and the variables the platform asked for are listed to set.",
        }
    }
}

/// What a source's form or API call gives its reader; each reader takes
/// the fields it needs. A credential here is used for the one read.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct Fields {
    /// The platform's address, or a repository's Git URL.
    pub url: String,
    /// An API token or key.
    pub token: String,
    /// A panel password.
    pub password: String,
    /// A one-time code, for a panel whose login asks for one.
    pub otp: String,
    /// A server Roolify manages, by id; `None`: this server.
    pub server: Option<i64>,
    /// A repository's branch.
    pub branch: String,
}

/// Read `source` with `fields` into a plan whose slugs are settled. The
/// inner `Err` says why not, in words for the form or the API.
///
/// # Errors
/// Database failure.
pub async fn read(
    ctx: &AppContext,
    source: Source,
    fields: &Fields,
) -> Result<std::result::Result<Plan, String>> {
    // One arm per reader.
    let read = match source {
        Source::Coolify => match coolify::base_url(&fields.url) {
            Ok(base) => {
                // The address of the server the import lands on: Coolify's
                // sslip.io names for it are really served there.
                let here = match fields.server {
                    None => crate::settings::Settings::from_ctx(ctx)
                        .ok()
                        .and_then(|s| s.public_ip),
                    Some(id) => crate::models::servers::Entity::find_by_id(id)
                        .one(&ctx.db)
                        .await?
                        .and_then(|s| s.ipv4()),
                };
                coolify::read(base, &fields.token)
                    .await
                    .map(|inv| coolify::plan_on(inv, here))
            }
            Err(why) => Err(why),
        },
        Source::Dokploy => match dokploy::base_url(&fields.url) {
            Ok(base) => dokploy::read(base, &fields.token).await.map(dokploy::plan),
            Err(why) => Err(why),
        },
        Source::Dokku => dokku::plan_from(ctx, fields.server).await,
        Source::Repo => repo::load(ctx, &fields.url, &fields.branch).await?,
        Source::CapRover => match caprover::base_url(&fields.url) {
            Ok(base) => caprover::read(base, fields.password.clone(), &fields.otp)
                .await
                .map(caprover::plan),
            Err(why) => Err(why),
        },
    };
    let mut plan = match read {
        Ok(p) => p,
        Err(why) => return Ok(Err(why)),
    };
    settle(&ctx.db, &mut plan).await?;
    Ok(Ok(plan))
}

/// One thing the Admin may pick. Only `make` holds variable values, and
/// it is never serialized: the page shows names and counts.
#[derive(Clone, Serialize)]
pub struct Item {
    /// The platform's id, unique in the plan: what the form posts back.
    pub key: String,
    /// The platform's name.
    pub name: String,
    /// Where it lands: project and environment slugs, and its own slug.
    /// A reader sets the slug it wants ([`slugify`]); [`settle`] makes it
    /// free, or the one an earlier import gave it.
    pub project: String,
    pub environment: String,
    pub slug: String,
    /// The App it goes in, by slug: one of its own, named like it, until
    /// the Admin names another ([`Plan::assign`]). [`settle`] sets it;
    /// readers leave it empty.
    pub app: String,
    /// "Image ...", "Git ...", "PostgreSQL ...".
    pub what: String,
    pub domains: Vec<String>,
    pub vars: usize,
    pub notes: Vec<String>,
    #[serde(skip)]
    pub make: Make,
    /// The platform's project name, for the new project's title.
    #[serde(skip)]
    pub project_name: String,
    /// The key of an earlier item whose App this one joins as a component
    /// running that item's image (a worker, a release job).
    pub joins: Option<String>,
    /// Made by an earlier import, as this slug: shown, never made again.
    /// Set by [`settle`]; readers leave it `None`.
    pub imported: Option<String>,
}

#[derive(Clone)]
pub enum Make {
    App {
        form: Box<AppForm>,
        /// Base directory and Dockerfile, as the Build drawer takes them.
        build: (String, String),
        env: Vec<(String, String)>,
        /// (variable, key of a Database item of the plan): the variable
        /// gets that database's connection URL once both are made.
        links: Vec<(String, String)>,
    },
    Database {
        /// A kind of [`databases::find`].
        kind: &'static str,
        image: String,
    },
    /// A Compose file, made as a Compose component.
    Compose {
        yaml: String,
        env: Vec<(String, String)>,
    },
}

impl Item {
    /// The slug its component gets in its App.
    fn lands_as(&self) -> String {
        match self.joins {
            // Named inside its parent's App already.
            Some(_) => self.slug.clone(),
            None => groups::component_slug(&self.app, &self.slug),
        }
    }
}

impl Make {
    /// In the origin table and the audit log.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::App { .. } => "app",
            Self::Database { .. } => "database",
            Self::Compose { .. } => "compose",
        }
    }
}

/// What stays behind, and why.
#[derive(Clone, Serialize)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

#[derive(Clone)]
pub struct Plan {
    pub source: Source,
    /// The platform's host (or repository), for the page and the origins.
    pub host: String,
    pub items: Vec<Item>,
    pub skipped: Vec<Skipped>,
    /// The hosts among the items' domains the platform serves on plain
    /// HTTP only: something in front of it ends TLS.
    pub plain_http: Vec<String>,
}

/// A Roolify name from another platform's: lowercase letters, digits and
/// dashes, starting with a letter, at most `max` long.
#[must_use]
pub fn slugify(name: &str, max: usize) -> String {
    let mut s = String::new();
    for c in name.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    if !s.starts_with(|c: char| c.is_ascii_lowercase()) {
        s.insert_str(0, "app-");
    }
    s.truncate(max);
    let s = s.trim_end_matches('-').to_string();
    if s.len() < 2 {
        "app".into()
    } else {
        s
    }
}

/// One variable as a platform holds it. `value` is `None` when the
/// platform gave none; `runtime` is false for build-only ones.
pub struct Var {
    pub key: String,
    pub value: Option<String>,
    pub runtime: bool,
}

/// The variables Roolify takes, and notes on the ones it leaves.
#[must_use]
pub fn variables(vars: Vec<Var>) -> (Vec<(String, String)>, Vec<String>) {
    let mut out: Vec<(String, String)> = Vec::new();
    let (mut empty, mut bad, mut build_only) = (Vec::new(), Vec::new(), Vec::new());
    for v in vars {
        let Some(value) = v.value else {
            empty.push(v.key);
            continue;
        };
        if env_vars::validate_key(&v.key).is_err() {
            bad.push(v.key);
        } else if !v.runtime {
            build_only.push(v.key);
        } else if !out.iter().any(|(k, _)| *k == v.key) {
            out.push((v.key, value));
        }
    }
    let mut notes = Vec::new();
    if !empty.is_empty() {
        notes.push(format!("Set {} before deploying.", empty.join(", ")));
    }
    if !bad.is_empty() {
        notes.push(format!(
            "{} stay behind: Roolify names are upper-case.",
            bad.join(", ")
        ));
    }
    if !build_only.is_empty() {
        notes.push(format!(
            "{} only reached the build: add them as build args or secrets.",
            build_only.join(", ")
        ));
    }
    (out, notes)
}

/// `base`, or `base-2`, `base-3`…: the first no component, App or other
/// item of this plan has.
///
/// # Errors
/// Database failure.
pub async fn free_slug(
    db: &DatabaseConnection,
    base: &str,
    taken: &mut HashSet<String>,
) -> Result<String, sea_orm::DbErr> {
    for n in 1.. {
        let slug = if n == 1 {
            base.to_string()
        } else {
            format!("{base}-{n}")
        };
        if !taken.contains(&slug)
            && !apps::Model::slug_taken(db, &slug, None).await?
            && groups::find_by_slug(db, &slug).await?.is_none()
        {
            taken.insert(slug.clone());
            return Ok(slug);
        }
    }
    unreachable!()
}

/// The component an earlier import of this item made, if it still exists.
pub(crate) async fn origin(
    db: &DatabaseConnection,
    plan: &Plan,
    item: &Item,
) -> Result<Option<apps::Model>, sea_orm::DbErr> {
    let Some(row) = import_origins::Entity::find()
        .filter(import_origins::Column::Source.eq(plan.source.as_str()))
        .filter(import_origins::Column::Host.eq(&plan.host))
        .filter(import_origins::Column::Kind.eq(item.make.kind()))
        .filter(import_origins::Column::Key.eq(&item.key))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    apps::Entity::find_by_id(row.target_id).one(db).await
}

/// Record that `item` became component `target_id`.
pub(crate) async fn remember(
    db: &DatabaseConnection,
    plan: &Plan,
    item: &Item,
    target_id: i64,
) -> Result<(), sea_orm::DbErr> {
    // A row left by a deleted component is replaced.
    import_origins::Entity::delete_many()
        .filter(import_origins::Column::Source.eq(plan.source.as_str()))
        .filter(import_origins::Column::Host.eq(&plan.host))
        .filter(import_origins::Column::Kind.eq(item.make.kind()))
        .filter(import_origins::Column::Key.eq(&item.key))
        .exec(db)
        .await?;
    import_origins::ActiveModel {
        source: Set(plan.source.as_str().to_string()),
        host: Set(plan.host.clone()),
        kind: Set(item.make.kind().to_string()),
        key: Set(item.key.clone()),
        target_id: Set(target_id),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(())
}

/// Give each item its slug: the one an earlier import made it as (and
/// mark it imported), else the first free one from what the reader asked.
///
/// # Errors
/// Database failure.
pub async fn settle(db: &DatabaseConnection, plan: &mut Plan) -> Result<(), sea_orm::DbErr> {
    let mut taken = HashSet::new();
    let mut fresh = Vec::new();
    for i in 0..plan.items.len() {
        match origin(db, plan, &plan.items[i]).await? {
            Some(made) => {
                taken.insert(made.slug.clone());
                let app = app_groups::Entity::find_by_id(made.group_id.unwrap_or_default())
                    .one(db)
                    .await?;
                plan.items[i].app = app.map(|g| g.slug).unwrap_or_default();
                plan.items[i].slug.clone_from(&made.slug);
                plan.items[i].imported = Some(made.slug);
            }
            None => fresh.push(i),
        }
    }
    // Joined items last: they are named after their parent's settled slug.
    fresh.sort_by_key(|&i| plan.items[i].joins.is_some());
    for i in fresh {
        plan.items[i].imported = None;
        if plan.items[i].joins.is_none() {
            let slug = free_slug(db, &plan.items[i].slug, &mut taken).await?;
            plan.items[i].app.clone_from(&slug);
            plan.items[i].slug = slug;
        }
    }
    plan.follow();
    Ok(())
}

impl Plan {
    /// Put each item named in `apps` (key to App slug) in that App. One
    /// that exists takes the component; another is made for it.
    pub fn assign(&mut self, apps: &HashMap<String, String>) {
        for item in &mut self.items {
            if let (Some(app), None, None) = (apps.get(&item.key), &item.joins, &item.imported) {
                item.app = app.trim().to_string();
            }
        }
        self.follow();
    }

    /// A joined item goes where its parent goes, named inside that App as
    /// the panel does.
    fn follow(&mut self) {
        let homes: HashMap<String, String> = self
            .items
            .iter()
            .map(|i| (i.key.clone(), i.app.clone()))
            .collect();
        for item in self.items.iter_mut().filter(|i| i.imported.is_none()) {
            let (Some(parent), Make::App { form, .. }) = (&item.joins, &item.make) else {
                continue;
            };
            if let Some(app) = homes.get(parent) {
                item.slug = groups::component_slug(app, form.name.trim());
                item.app.clone_from(app);
            }
        }
    }
}

/// What became of one picked item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Made,
    /// An earlier import made it; nothing was done.
    Already,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub key: String,
    pub name: String,
    pub status: Status,
    /// Its slug in Roolify, when it exists.
    pub slug: Option<String>,
    /// Why it was not made, or what of a made item did not take.
    pub problem: Option<String>,
}

/// Make the items of `plan` whose keys are `picked`, in plan order, on
/// `server` (`None`: this server). Items an earlier import made are
/// skipped, and count as made for `joins` and `links`. An item is
/// remembered as soon as its component exists, so a step failing after
/// that (variables, build settings, placement, links) is a problem on its
/// outcome and the next import still finds it. Each create is in the audit
/// log under the request's actor.
///
/// # Errors
/// The secret key is missing, or the origin table cannot be read.
pub async fn apply(
    ctx: &AppContext,
    plan: &Plan,
    picked: &[String],
    server: Option<i64>,
) -> Result<Vec<Outcome>> {
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    // Key to component: what earlier imports made, then what this one does.
    let mut made: HashMap<&str, apps::Model> = HashMap::new();
    let mut earlier = HashSet::new();
    for item in &plan.items {
        if let Some(c) = origin(&ctx.db, plan, item).await? {
            earlier.insert(item.key.as_str());
            made.insert(&item.key, c);
        }
    }
    let mut outcomes = Vec::new();
    for item in plan.items.iter().filter(|i| picked.contains(&i.key)) {
        let mut outcome = Outcome {
            key: item.key.clone(),
            name: item.name.clone(),
            status: Status::Failed,
            slug: None,
            problem: None,
        };
        if earlier.contains(item.key.as_str()) {
            outcome.status = Status::Already;
            outcome.slug = made.get(item.key.as_str()).map(|c| c.slug.clone());
            outcomes.push(outcome);
            continue;
        }
        // Only a component that appears under this slug during the create
        // is this item's.
        let slug = item.lands_as();
        let free_before = apps::Model::find_by_slug(&ctx.db, &slug).await?.is_none();
        let created = create(ctx, &key, plan, item, &made, server).await;
        let app = match created {
            Ok(Ok(app)) => app,
            Ok(Err(why)) => {
                outcome.problem = Some(why);
                outcomes.push(outcome);
                continue;
            }
            // It broke inside the create, maybe after its insert: a
            // component that now holds the slug it found free is this
            // item's, so keep it.
            Err(e) => {
                tracing::error!(error = %e, item = item.key, "import create failed");
                let now = apps::Model::find_by_slug(&ctx.db, &slug).await;
                match now {
                    Ok(Some(app)) if free_before => {
                        outcome.problem = Some(SETUP_FAILED.into());
                        app
                    }
                    _ => {
                        outcome.problem = Some(crate::controllers::api::INTERNAL.into());
                        outcomes.push(outcome);
                        continue;
                    }
                }
            }
        };
        if let Err(e) = remember(&ctx.db, plan, item, app.id).await {
            tracing::error!(error = %e, item = item.key, "could not record an import");
        }
        audit::also(
            &ctx.db,
            &format!("import {} from {}", item.make.kind(), plan.source.as_str()),
            &app.slug,
        )
        .await;
        if outcome.problem.is_none() {
            match finish(ctx, &key, item, &app).await {
                Ok(problem) => outcome.problem = problem,
                Err(e) => {
                    tracing::error!(error = %e, item = item.key, "import setup failed");
                    outcome.problem = Some(SETUP_FAILED.into());
                }
            }
        }
        outcome.status = Status::Made;
        outcome.slug = Some(app.slug.clone());
        made.insert(&item.key, app);
        outcomes.push(outcome);
    }
    for o in outcomes.iter_mut().filter(|o| o.status == Status::Made) {
        let Some(item) = plan.items.iter().find(|i| i.key == o.key) else {
            continue;
        };
        let Make::App { links, .. } = &item.make else {
            continue;
        };
        let app = &made[item.key.as_str()];
        // Why a variable stayed empty, with the variables it holds for.
        let mut missing: std::collections::BTreeMap<String, Vec<&str>> =
            std::collections::BTreeMap::new();
        for (var, db_key) in links {
            let linked = match made.get(db_key.as_str()) {
                Some(db) => link(ctx, &key, app, db, var).await,
                None => Ok(Err("its database was not made".into())),
            };
            let why = match linked {
                Ok(Ok(())) => continue,
                Ok(Err(why)) => why,
                Err(e) => {
                    tracing::error!(error = %e, item = item.key, "import link failed");
                    crate::controllers::api::INTERNAL.into()
                }
            };
            missing.entry(why).or_default().push(var.as_str());
        }
        for (why, vars) in missing {
            let line = format!("{} stayed empty: {why}.", vars.join(", "));
            o.problem = Some(
                o.problem
                    .take()
                    .map_or(line.clone(), |p| format!("{p} {line}")),
            );
        }
    }
    tracing::info!(
        made = outcomes.iter().filter(|o| o.status == Status::Made).count(),
        source = plan.source.as_str(),
        from = %plan.host,
        "imported"
    );
    Ok(outcomes)
}

/// What a made item hears when a step after its create broke; the panel
/// log has the error.
const SETUP_FAILED: &str =
    "It was made, but its setup did not finish: check its variables, build settings and server.";

/// Seal `db`'s connection URL into `app`'s variable `var`; the inner `Err`
/// says why it has none.
async fn link(
    ctx: &AppContext,
    key: &SecretKey,
    app: &apps::Model,
    db: &apps::Model,
    var: &str,
) -> Result<std::result::Result<(), String>> {
    let url = match crate::controllers::apps::connection_for(ctx, db, &[app.server_id]).await? {
        Ok(url) => url,
        Err(why) => return Ok(Err(why)),
    };
    env_vars::upsert(&ctx.db, app.id, var, key.seal(&url)).await?;
    Ok(Ok(()))
}

/// The App `item` goes in, and whether this made it: the one that exists,
/// else a new one in the item's project and environment. The inner
/// `Err` says why there is none.
pub(crate) async fn home(
    ctx: &AppContext,
    item: &Item,
) -> Result<std::result::Result<(app_groups::Model, bool), String>> {
    if item.app.is_empty() {
        return Ok(Err("Name the App it goes in.".into()));
    }
    if let Some(app) = groups::find_by_slug(&ctx.db, &item.app).await? {
        return Ok(if app.preview_of.is_some() {
            Err(format!("{} is a preview, which comes and goes.", app.slug))
        } else {
            Ok((app, false))
        });
    }
    let project = match project(ctx, item).await? {
        Ok(p) => p,
        Err(why) => return Ok(Err(why)),
    };
    let env = match environments::find(&ctx.db, project.id, &item.environment).await? {
        Some(e) => e,
        None => match environments::create(&ctx.db, project.id, &item.environment).await {
            Ok(e) => e,
            Err(Ok(why)) => return Ok(Err(why)),
            Err(Err(db)) => return Err(db.into()),
        },
    };
    let form = NewApp {
        name: item.app.clone(),
        project_id: project.id.to_string(),
        environment: env.name,
    };
    Ok(
        match crate::controllers::groups::create_app(ctx, &form).await? {
            Ok(app) => Ok((app, true)),
            Err(errors) => Err(format!("App {}: {}", item.app, words(errors))),
        },
    )
}

fn words(errors: apps::FormErrors) -> String {
    errors.into_values().collect::<Vec<_>>().join(" ")
}

/// Make the component of one item in its App, and nothing after. The inner
/// `Err` says why nothing was made.
async fn create(
    ctx: &AppContext,
    key: &SecretKey,
    plan: &Plan,
    item: &Item,
    made: &HashMap<&str, apps::Model>,
    server: Option<i64>,
) -> Result<std::result::Result<apps::Model, String>> {
    if let Some(parent) = &item.joins {
        let found = made.get(parent.as_str());
        let group = match found.and_then(|p| p.group_id) {
            Some(g) => app_groups::Entity::find_by_id(g).one(&ctx.db).await?,
            None => None,
        };
        let (Some(group), Some(parent_row)) = (group, found) else {
            let name = plan
                .items
                .iter()
                .find(|i| i.key == *parent)
                .map_or(parent.as_str(), |i| i.name.as_str());
            return Ok(Err(format!("{name} was not made.")));
        };
        return create_in(ctx, key, item, &group, Some(parent_row.id), server).await;
    }
    let (group, fresh) = match home(ctx, item).await? {
        Ok(found) => found,
        Err(why) => return Ok(Err(why)),
    };
    let made = create_in(ctx, key, item, &group, None, server).await;
    // An App made for a component that was not made goes with it.
    if fresh && !matches!(made, Ok(Ok(_))) {
        groups::delete_if_empty(&ctx.db, group.id).await?;
    }
    made
}

/// The component of `item` in App `group`, on `server`; `from` is the
/// component whose image a joined one runs, beside it.
async fn create_in(
    ctx: &AppContext,
    key: &SecretKey,
    item: &Item,
    group: &app_groups::Model,
    from: Option<i64>,
    server: Option<i64>,
) -> Result<std::result::Result<apps::Model, String>> {
    let form = match &item.make {
        Make::App { form, .. } => (**form).clone(),
        Make::Compose { yaml, .. } => AppForm {
            source: "compose".into(),
            compose: yaml.clone(),
            ..AppForm::default()
        },
        Make::Database { kind, image } => {
            let slug = groups::component_slug(&group.slug, &item.slug);
            if let Err(e) = apps::validate_slug(&slug) {
                return Ok(Err(format!("{slug}: {e}")));
            }
            if apps::Model::slug_taken(&ctx.db, &slug, None).await? {
                return Ok(Err(format!("{slug} is already taken.")));
            }
            let kind = databases::find(kind).ok_or_else(|| Error::string("unknown kind"))?;
            let new = databases::New {
                slug: &slug,
                name: &item.slug,
                group_id: group.id,
                server_id: server,
                kind,
                image,
                project_id: group.project_id,
            };
            return Ok(Ok(databases::insert(&ctx.db, key, new).await?));
        }
    };
    let mut form = AppForm {
        group: group.slug.clone(),
        server: Some(server.map(|s| s.to_string()).unwrap_or_default()),
        ..form
    };
    if let Some(from) = from {
        form.source = "reuse".into();
        form.image_from = from.to_string();
    } else {
        form.name.clone_from(&item.slug);
    }
    let made = crate::controllers::apps::create_component(ctx, &form, false).await?;
    Ok(made.map_err(words))
}

/// What follows a create: an App's or Compose file's variables and build
/// settings. `Some` says what did not
/// take.
async fn finish(
    ctx: &AppContext,
    key: &SecretKey,
    item: &Item,
    app: &apps::Model,
) -> Result<Option<String>> {
    let (vars, build) = match &item.make {
        Make::Database { .. } => return Ok(None),
        Make::App { env, build, .. } => (env, Some(build)),
        Make::Compose { env, .. } => (env, None),
    };
    for (k, value) in vars {
        env_vars::upsert(&ctx.db, app.id, k, key.seal(value)).await?;
    }
    let Some((dir, dockerfile)) = build.filter(|b| !b.0.is_empty() || !b.1.is_empty()) else {
        return Ok(None);
    };
    let build = BuildForm {
        build_dir: dir.clone(),
        dockerfile: dockerfile.clone(),
        ..BuildForm::default()
    };
    match app.set_build(&ctx.db, key, &build).await {
        Ok(_) => Ok(None),
        Err(Ok(errors)) => Ok(Some(format!(
            "Build settings stayed empty: {}",
            words(errors)
        ))),
        Err(Err(db)) => Err(db.into()),
    }
}

/// The project named like the platform's, made when missing.
pub(crate) async fn project(
    ctx: &AppContext,
    item: &Item,
) -> Result<std::result::Result<projects::Model, String>> {
    if let Some(p) = projects::Model::find_by_slug(&ctx.db, &item.project).await? {
        return Ok(Ok(p));
    }
    let form = ProjectForm {
        name: item.project_name.clone(),
        slug: item.project.clone(),
        description: String::new(),
    };
    match form.validate(&ctx.db, None).await {
        Ok(row) => Ok(Ok(row.insert(&ctx.db).await?)),
        Err(Ok(errors)) => Ok(Err(format!("Project {}: {}", item.project, words(errors)))),
        Err(Err(db)) => Err(db.into()),
    }
}

struct Stored {
    owner: i64,
    at: Instant,
    plan: Plan,
}

// ponytail: in-process store; a restart drops open previews, which the
// Admin reads again in a few seconds.
static PLANS: LazyLock<Mutex<HashMap<String, Stored>>> = LazyLock::new(Default::default);

fn plans() -> std::sync::MutexGuard<'static, HashMap<String, Stored>> {
    PLANS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep `plan` for user `owner`; returns its id.
#[must_use]
pub fn keep(owner: i64, plan: Plan) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut all = plans();
    all.retain(|_, s| s.at.elapsed() < PLAN_TTL);
    all.insert(
        id.clone(),
        Stored {
            owner,
            at: Instant::now(),
            plan,
        },
    );
    id
}

/// The plan `id` of `owner`, still fresh.
#[must_use]
pub fn peek(owner: i64, id: &str) -> Option<Plan> {
    plans()
        .get(id)
        .filter(|s| s.owner == owner && s.at.elapsed() < PLAN_TTL)
        .map(|s| s.plan.clone())
}

/// Take the plan `id` of `owner` out: it runs once.
#[must_use]
pub fn take(owner: i64, id: &str) -> Option<Plan> {
    let mut all = plans();
    match all.get(id) {
        Some(s) if s.owner == owner && s.at.elapsed() < PLAN_TTL => all.remove(id).map(|s| s.plan),
        _ => None,
    }
}
