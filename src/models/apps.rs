pub use super::_entities::apps::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type Apps = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        crate::scope::check_save(&self.project_id, insert)?;
        if insert {
            return in_a_group(self, db).await;
        }
        if self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

/// What a component is for. Decides its check, its route and its port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Has a port; Caddy routes it.
    Public,
    /// Has a port; only its App reaches it.
    Internal,
    /// No port; passes its check by staying up.
    Worker,
    /// No port; runs to completion before the components it serves switch.
    Job,
}

impl Role {
    pub const ALL: [Self; 4] = [Self::Public, Self::Internal, Self::Worker, Self::Job];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::Worker => "worker",
            Self::Job => "job",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// Whether components of this role listen on a port.
    #[must_use]
    pub const fn has_port(self) -> bool {
        matches!(self, Self::Public | Self::Internal)
    }
}

/// The role a new component gets when none is given.
/// The role `row` will have: the one set on it, else `saved` (an edit),
/// else the default for its kind.
fn row_role(row: &ActiveModel, saved: Option<Role>) -> Role {
    use sea_orm::ActiveValue::Set;
    if let Set(r) = &row.role {
        return Role::parse(r).unwrap_or(Role::Public);
    }
    saved.unwrap_or_else(|| {
        let kind = match &row.kind {
            Set(k) => k.as_str(),
            _ => "app",
        };
        let service = match &row.compose_service {
            Set(s) => s.as_deref(),
            _ => None,
        };
        default_role(kind, service)
    })
}

/// More domains reach only a public component, and only off the tunnel,
/// which carries the main domain alone. A name nothing serves would still
/// keep it from everyone else.
fn refuse_unrouted(row: &ActiveModel, role: Role, tunnel: bool, errors: &mut FormErrors) {
    if !matches!(&row.domains, sea_orm::ActiveValue::Set(Some(_))) {
        return;
    }
    if role != Role::Public {
        errors.insert(
            "domains",
            "Only a public component takes more domains.".into(),
        );
    } else if tunnel {
        errors.insert(
            "domains",
            "The tunnel carries only the main domain. An Admin turns the tunnel off first.".into(),
        );
    }
}

fn default_role(kind: &str, compose_service: Option<&str>) -> Role {
    match kind {
        k if super::databases::find(k).is_some() => Role::Internal,
        "compose" if compose_service.is_none() => Role::Internal,
        _ => Role::Public,
    }
}

/// A component inserted without an App gets an App of one, with its slug,
/// in its project. Every insert site goes through here.
async fn in_a_group<C: ConnectionTrait>(
    mut this: ActiveModel,
    db: &C,
) -> std::result::Result<ActiveModel, DbErr> {
    use sea_orm::ActiveValue::{NotSet, Set};
    let slug = match &this.slug {
        Set(s) | sea_orm::ActiveValue::Unchanged(s) => s.clone(),
        NotSet => return Ok(this),
    };
    if matches!(this.name, NotSet | Set(None)) {
        this.name = Set(Some(slug.clone()));
    }
    if matches!(this.role, NotSet) {
        this.role = Set(row_role(&this, None).as_str().into());
    }
    if matches!(this.group_id, NotSet | Set(None)) {
        let project_id = match &this.project_id {
            Set(p) => *p,
            _ => super::projects::DEFAULT_ID,
        };
        let g = super::_entities::app_groups::ActiveModel {
            project_id: Set(project_id),
            name: Set(slug.clone()),
            slug: Set(slug),
            ..Default::default()
        }
        .insert(db)
        .await?;
        this.group_id = Set(Some(g.id));
    }
    Ok(this)
}

impl Model {
    /// Only an admin may change this component's variables (its own, its
    /// App's, its environment's): a Compose file an admin saved as written,
    /// whose variables reach the file through `${VAR}`, or a database whose
    /// public port is open, where a variable can turn its password off.
    #[must_use]
    pub fn admin_only(&self) -> bool {
        self.public_port.is_some()
            || self.kind == "compose"
                && self
                    .compose
                    .as_deref()
                    .is_some_and(|c| crate::advanced::screen_compose(c).is_err())
    }

    /// While a database's public port is open, only an Admin acts on it
    /// at all: settings, variables, volumes, deploys, rollbacks, the
    /// terminal, the password reveal. Every handler that acts on a
    /// component asks this.
    #[must_use]
    pub fn locked_for(&self, role: super::users::Role) -> bool {
        self.public_port.is_some() && role < super::users::Role::Admin
    }

    #[must_use]
    pub fn role(&self) -> Role {
        Role::parse(&self.role).unwrap_or(Role::Public)
    }

    /// Whether a deploy stops the old container before starting the new one.
    #[must_use]
    pub fn stops_first(&self, has_volumes: bool) -> bool {
        self.one_at_a_time || has_volumes || super::databases::find(&self.kind).is_some()
    }

    /// # Errors
    /// Database failure.
    pub async fn find_by_slug(db: &DatabaseConnection, slug: &str) -> Result<Option<Self>, DbErr> {
        Entity::find().filter(Column::Slug.eq(slug)).one(db).await
    }

    /// Whether `slug` already answers on Roolify's network, other than as
    /// component `except`: a component's slug, or a Compose App's service,
    /// which answers there as `<app>-<service>`.
    ///
    /// # Errors
    /// Database failure.
    pub async fn slug_taken(
        db: &DatabaseConnection,
        slug: &str,
        except: Option<i64>,
    ) -> Result<bool, DbErr> {
        let other = |m: &Self| Some(m.id) != except;
        if Self::find_by_slug(db, slug)
            .await?
            .is_some_and(|m| other(&m))
        {
            return Ok(true);
        }
        Ok(Entity::find()
            .filter(Column::Kind.eq("compose"))
            .all(db)
            .await?
            .iter()
            .filter(|c| other(c))
            .any(|c| {
                compose_names(&c.slug, c.compose.as_deref().unwrap_or_default())
                    .iter()
                    .any(|n| n == slug)
            }))
    }

    /// The start of every image a Git component builds: `roolify/<slug>:`,
    /// or `<repository>:<slug>_` when it builds on a build server. A slug
    /// has no `_`, so two components sharing a repository (`web`,
    /// `web-api`) never prune each other's images.
    #[must_use]
    pub fn image_prefix(&self) -> String {
        match (self.build_server_id, &self.build_image) {
            (Some(_), Some(repo)) => format!("{repo}:{}_", self.slug),
            _ => format!("roolify/{}:", self.slug),
        }
    }

    /// The image the build of deployment `id` makes.
    #[must_use]
    pub fn build_tag(&self, id: i64) -> String {
        format!("{}{id}", self.image_prefix())
    }

    /// Build on `server_id` and push to `repository`, or (`None`) build
    /// where the component runs. Refused, with the reason, without a
    /// repository, with a tag in it, or without a saved login for its
    /// registry: pushing always needs one.
    ///
    /// # Errors
    /// Database failure.
    pub async fn set_build_server(
        &self,
        db: &DatabaseConnection,
        server_id: Option<i64>,
        repository: &str,
    ) -> Result<Result<Self, String>, loco_rs::Error> {
        let repo = repository.trim().to_ascii_lowercase();
        let mut row: ActiveModel = self.clone().into();
        let Some(server_id) = server_id else {
            row.build_server_id = sea_orm::ActiveValue::Set(None);
            row.build_image = sea_orm::ActiveValue::Set((!repo.is_empty()).then_some(repo));
            return Ok(Ok(row.update(db).await?));
        };
        if super::servers::Entity::find_by_id(server_id)
            .one(db)
            .await?
            .is_none()
        {
            return Ok(Err("Pick one of the servers.".into()));
        }
        if repo.is_empty() {
            return Ok(Err(
                "A build server needs an image repository, such as ghcr.io/acme/web.".into(),
            ));
        }
        let valid = !repo.starts_with(['-', '/', ':'])
            && repo
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':'));
        if !valid {
            return Ok(Err(
                "The repository may hold letters, digits, dots, dashes, underscores, slashes and a registry port.".into(),
            ));
        }
        if repo
            .rsplit('/')
            .next()
            .is_some_and(|last| last.contains(':'))
        {
            return Ok(Err(
                "Leave the tag out: each build is tagged with the component and deployment.".into(),
            ));
        }
        let host = crate::registry::host_of(&repo);
        if !crate::registry::list(db)
            .await?
            .iter()
            .any(|r| r.host == host)
        {
            return Ok(Err(format!(
                "No login for {host}: save one in Settings > Registries first. Pushing needs it."
            )));
        }
        row.build_server_id = sea_orm::ActiveValue::Set(Some(server_id));
        row.build_image = sea_orm::ActiveValue::Set(Some(repo));
        Ok(Ok(row.update(db).await?))
    }
}

/// The names the services of Compose file `text` answer to on Roolify's
/// network for App `slug`.
fn compose_names(slug: &str, text: &str) -> Vec<String> {
    crate::compose::services(text)
        .unwrap_or_default()
        .iter()
        .map(|s| format!("{slug}-{s}"))
        .collect()
}

/// Refuse a Compose file of component `slug` (`except` when editing) whose
/// `<slug>-<service>` name something else already answers to.
async fn check_compose_names(
    db: &DatabaseConnection,
    slug: &str,
    text: &str,
    except: Option<i64>,
    errors: &mut FormErrors,
) -> Result<(), DbErr> {
    for name in compose_names(slug, text) {
        if Model::slug_taken(db, &name, except).await? {
            errors.insert("compose", format!("{name} is already taken."));
            break;
        }
    }
    Ok(())
}

/// The app form as typed, for create and edit. Empty optional fields mean
/// "none".
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct AppForm {
    #[serde(default)]
    pub slug: String,
    /// "image" (the default) or "git".
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub git_url: String,
    #[serde(default)]
    pub git_branch: String,
    #[serde(default)]
    pub port: String,
    #[serde(default)]
    pub domain: String,
    /// More routes, one `host` or `host/path` per line.
    #[serde(default)]
    pub domains: String,
    #[serde(default)]
    pub health_path: String,
    #[serde(default)]
    pub compose: String,
    #[serde(default)]
    pub compose_service: String,
    /// Empty means the default project.
    #[serde(default)]
    pub project_id: String,
    /// The App to add this component to; empty makes a new App.
    #[serde(default)]
    pub group: String,
    /// A new App's server, by id; empty for the panel host.
    #[serde(default)]
    pub server: String,
    /// The environment a new App lands in, by name; empty for the
    /// project's first.
    #[serde(default)]
    pub environment: String,
    /// The short name inside the App.
    #[serde(default)]
    pub name: String,
    /// public, internal, worker or job; empty keeps the default.
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub command: String,
    /// Id of the component whose image this one runs (source "reuse").
    #[serde(default)]
    pub image_from: String,
    /// A checkbox: present means on.
    #[serde(default)]
    pub one_at_a_time: Option<String>,
    #[serde(default)]
    pub grace_secs: String,
    /// Compose-syntax settings; see `crate::advanced`.
    #[serde(default)]
    pub advanced: String,
    /// Globs, one per line; see `crate::watch`.
    #[serde(default)]
    pub watch_paths: String,
    #[serde(default)]
    pub cpu_limit: String,
    #[serde(default)]
    pub mem_limit: String,
    /// A job's cron expression, read in UTC; empty runs it only in deploys.
    #[serde(default)]
    pub schedule: String,
    /// Copies as a Swarm service; empty keeps the current count.
    #[serde(default)]
    pub replicas: String,
}

/// Field name to message, shown next to each field.
pub type FormErrors = std::collections::BTreeMap<&'static str, String>;

fn opt(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

impl Model {
    /// Built from a Git repo rather than pulled as an image.
    #[must_use]
    pub const fn is_git(&self) -> bool {
        self.git_url.is_some()
    }

    /// The form prefilled with this app, for its Settings page.
    #[must_use]
    pub fn form(&self) -> AppForm {
        AppForm {
            slug: self.slug.clone(),
            source: match (self.kind.as_str(), self.is_git(), self.image_from) {
                ("compose", _, _) => "compose",
                (_, true, _) => "git",
                (_, _, Some(_)) => "reuse",
                _ => "image",
            }
            .into(),
            image: self.image.clone(),
            git_url: self.git_url.clone().unwrap_or_default(),
            git_branch: self.git_branch.clone().unwrap_or_default(),
            // 0 means none: an internal component that only its App calls.
            port: if self.port == 0 {
                String::new()
            } else {
                self.port.to_string()
            },
            domain: self.domain.clone().unwrap_or_default(),
            domains: self.domains.clone().unwrap_or_default(),
            health_path: self.health_path.clone().unwrap_or_default(),
            compose: self.compose.clone().unwrap_or_default(),
            compose_service: self.compose_service.clone().unwrap_or_default(),
            project_id: self.project_id.to_string(),
            group: String::new(),
            server: String::new(),
            environment: String::new(),
            name: self.name.clone().unwrap_or_default(),
            role: self.role.clone(),
            command: self.command.clone().unwrap_or_default(),
            image_from: self.image_from.map(|i| i.to_string()).unwrap_or_default(),
            one_at_a_time: self.one_at_a_time.then(|| "on".into()),
            grace_secs: self.grace_secs.to_string(),
            advanced: self.advanced.clone().unwrap_or_default(),
            watch_paths: self.watch_paths.clone().unwrap_or_default(),
            cpu_limit: self.cpu_limit.clone().unwrap_or_default(),
            mem_limit: self.mem_limit.clone().unwrap_or_default(),
            schedule: self.schedule.clone().unwrap_or_default(),
            replicas: self.replicas.to_string(),
        }
    }
}

type Checked<T> = Result<T, Result<FormErrors, DbErr>>;

impl AppForm {
    #[must_use]
    pub fn is_git(&self) -> bool {
        self.source.trim() == "git"
    }

    #[must_use]
    pub fn is_compose(&self) -> bool {
        self.source.trim() == "compose"
    }

    /// Runs another component's image instead of one of its own.
    #[must_use]
    pub fn is_reuse(&self) -> bool {
        self.source.trim() == "reuse"
    }

    /// The component fields every form shares: role, command, image_from,
    /// one at a time and grace period. `group_id` is the App it lives in.
    async fn check_component(
        &self,
        db: &DatabaseConnection,
        group_id: Option<i64>,
        editing: Option<i64>,
        row: &mut ActiveModel,
        errors: &mut FormErrors,
    ) {
        use sea_orm::ActiveValue::Set;
        let role = opt(&self.role).map(|r| Role::parse(&r));
        match role {
            Some(Some(r)) => row.role = Set(r.as_str().into()),
            Some(None) => {
                errors.insert("role", "Pick public, internal, worker or job.".into());
            }
            None => {}
        }
        if role == Some(Some(Role::Job)) && !self.is_reuse() {
            errors.insert("role", "A job runs the image of another component.".into());
        }
        // Only a job has a schedule; another role drops it.
        let schedule = opt(&self.schedule).filter(|_| role == Some(Some(Role::Job)));
        if let Some(Err(e)) = schedule.as_deref().map(crate::schedule::parse) {
            errors.insert("schedule", e.to_string());
        }
        row.schedule = Set(schedule);
        // A component others run must keep an image of its own.
        if let Some(id) = editing {
            if role == Some(Some(Role::Job)) || self.is_reuse() {
                let users: Vec<String> = Entity::find()
                    .filter(Column::ImageFrom.eq(id))
                    .all(db)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|u| u.name.unwrap_or(u.slug))
                    .collect();
                if !users.is_empty() {
                    errors.insert(
                        "role",
                        format!("Keep an image of its own: used by {}.", users.join(", ")),
                    );
                }
            }
        }
        let command = opt(&self.command);
        if command
            .as_deref()
            .is_some_and(|c| shlex::split(c).is_none())
        {
            errors.insert("command", "Close every quote in the command.".into());
        }
        row.command = Set(command);
        row.one_at_a_time = Set(self.one_at_a_time.is_some());
        let grace = match self.grace_secs.trim() {
            "" => Some(30),
            g => g.parse::<i64>().ok().filter(|g| (0..=3600).contains(g)),
        };
        match grace {
            Some(g) => row.grace_secs = Set(g),
            None => {
                errors.insert("grace_secs", "Grace period is 0 to 3600 seconds.".into());
            }
        }
        let cpu = opt(&self.cpu_limit);
        if cpu
            .as_deref()
            .is_some_and(|c| crate::advanced::nano_cpus(c).is_none())
        {
            errors.insert(
                "cpu_limit",
                "CPU is a number of cores, such as 0.5 or 2.".into(),
            );
        }
        row.cpu_limit = Set(cpu);
        // Docker refuses less than 6 MB.
        let mem = opt(&self.mem_limit);
        if mem
            .as_deref()
            .is_some_and(|m| crate::advanced::sizes(m).is_none_or(|b| b < 6 << 20))
        {
            errors.insert(
                "mem_limit",
                "Memory is a size of at least 6m, such as 512m or 1g.".into(),
            );
        }
        row.mem_limit = Set(mem);
        match self.replicas.trim() {
            "" => {}
            r => match r
                .parse::<i32>()
                .ok()
                .filter(|r| (1..=crate::swarm::MAX_REPLICAS).contains(r))
            {
                Some(r) => row.replicas = Set(r),
                None => {
                    errors.insert(
                        "replicas",
                        format!("Replicas is 1 to {}.", crate::swarm::MAX_REPLICAS),
                    );
                }
            },
        }
        if !self.is_reuse() {
            row.image_from = Set(None);
            return;
        }
        let source = self.image_from.trim().parse::<i64>().ok();
        match (source, group_id) {
            (Some(src), Some(g)) => match validate_image_from(db, g, editing, src).await {
                Ok(()) => row.image_from = Set(Some(src)),
                Err(e) => {
                    errors.insert("image_from", e.to_string());
                }
            },
            _ => {
                errors.insert("image_from", "Pick a component of this App.".into());
            }
        }
        row.image = Set(String::new());
    }

    /// Check what create and edit share: the source, port, domains and
    /// health path. `me` is the component, which may keep its domains.
    async fn check_runtime(
        &self,
        db: &DatabaseConnection,
        reserved: &Reserved,
        me: Asker,
        screen: bool,
        errors: &mut FormErrors,
    ) -> Result<ActiveModel, DbErr> {
        use sea_orm::ActiveValue::Set;
        let mut row = <ActiveModel as Default>::default();
        let mut port_needed = true;
        if self.is_compose() {
            let services = match crate::compose::services(&self.compose) {
                Ok(s) => s,
                Err(e) => {
                    errors.insert("compose", e);
                    Vec::new()
                }
            };
            if screen && !services.is_empty() {
                if let Err(e) = crate::advanced::screen_compose(&self.compose) {
                    errors.insert("compose", e);
                }
            }
            let service = opt(&self.compose_service);
            if let Some(s) = &service {
                if !services.is_empty() && !services.contains(s) {
                    errors.insert(
                        "compose_service",
                        format!("{s} is not a service in the file."),
                    );
                }
            }
            port_needed = service.is_some();
            row.kind = Set("compose".into());
            row.image = Set(String::new());
            row.compose = Set(Some(self.compose.replace("\r\n", "\n")));
            row.compose_service = Set(service);
            row.git_url = Set(None);
            row.git_branch = Set(None);
        } else if self.is_git() {
            let url = self.git_url.trim();
            if url.is_empty() {
                errors.insert("git_url", "Repository is required.".into());
            } else if let Err(e) = validate_git_url(url) {
                errors.insert("git_url", e.to_string());
            }
            let branch = opt(&self.git_branch).unwrap_or_else(|| "main".into());
            if let Err(e) = validate_branch(&branch) {
                errors.insert("git_branch", e.to_string());
            }
            let watch = opt(&self.watch_paths.replace("\r\n", "\n"))
                .map(|w| crate::watch::lines(&w).collect::<Vec<_>>().join("\n"));
            if let Some(Err(e)) = watch.as_deref().map(crate::watch::parse) {
                errors.insert("watch_paths", e);
            }
            row.watch_paths = Set(watch);
            row.image = Set(String::new());
            row.git_url = Set(Some(url.to_string()));
            row.git_branch = Set(Some(branch));
        } else if self.is_reuse() {
            row.image = Set(String::new());
            row.git_url = Set(None);
            row.git_branch = Set(None);
        } else {
            let image = self.image.trim();
            if let Err(e) = validate_image(image) {
                errors.insert("image", e.into());
            }
            row.image = Set(image.to_string());
            row.git_url = Set(None);
            row.git_branch = Set(None);
        }
        // Only a public component must have a port: an internal one without
        // one passes its check by staying up, or by its healthcheck.
        let role = opt(&self.role).and_then(|r| Role::parse(&r));
        if role.is_some_and(|r| !r.has_port() || r == Role::Internal) {
            port_needed = false;
        }
        let advanced = opt(&self.advanced.replace("\r\n", "\n"));
        if let Some(Err(e)) = advanced.as_deref().map(crate::advanced::parse) {
            errors.insert("advanced", e);
        }
        row.advanced = Set(advanced);
        let port = self.port.trim().parse::<u16>().ok().filter(|p| *p > 0);
        if port.is_none() && (port_needed || !self.port.trim().is_empty()) {
            errors.insert("port", "Port must be between 1 and 65535.".into());
        }
        row.port = Set(i64::from(port.unwrap_or_default()));
        let domain = opt(&self.domain);
        if let Some(d) = &domain {
            if let Some(e) = domain_refused(db, d, reserved, me).await? {
                errors.insert("domain", e);
            }
        }
        let domains = crate::routing::check_routes(
            db,
            &self.domains,
            domain.as_deref(),
            reserved,
            me,
            errors,
        )
        .await?;
        row.domain = Set(domain);
        row.domains = Set(domains);
        let health_path = opt(&self.health_path);
        if let Some(p) = &health_path {
            if let Err(e) = validate_health_path(p) {
                errors.insert("health_path", e.to_string());
            }
        }
        row.health_path = Set(health_path);
        Ok(row)
    }

    /// Check every field for a new app, including uniqueness against other
    /// apps and the panel's own domain, and return the row to insert.
    /// `screen` runs a Compose file through [`crate::advanced::screen_compose`];
    /// only an admin's file skips it.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn validate(
        &self,
        db: &DatabaseConnection,
        reserved: &Reserved,
        screen: bool,
    ) -> Checked<ActiveModel> {
        use sea_orm::ActiveValue::Set;
        let mut errors = FormErrors::new();
        let group = match opt(&self.group) {
            Some(g) => Some(
                super::groups::find_by_slug(db, &g)
                    .await
                    .map_err(Err)?
                    .ok_or(Err(DbErr::RecordNotFound(format!("App {g}"))))?,
            ),
            None => None,
        };
        let slug = match &group {
            Some(g) => self.component_slug(db, g, &mut errors).await.map_err(Err)?,
            None => self.slug.trim().to_string(),
        };
        let slug = slug.as_str();
        if group.is_none() {
            if let Err(e) = validate_slug(slug) {
                errors.insert("slug", e.to_string());
            } else if Model::slug_taken(db, slug, None).await.map_err(Err)?
                || super::groups::find_by_slug(db, slug)
                    .await
                    .map_err(Err)?
                    .is_some()
            {
                errors.insert("slug", format!("{slug} is already taken."));
            }
        }
        let mut row = self
            .check_runtime(
                db,
                reserved,
                Asker {
                    id: None,
                    group: group.as_ref().map(|g| g.id),
                },
                screen,
                &mut errors,
            )
            .await
            .map_err(Err)?;
        if screen {
            refuse_host_ports(&row, &mut errors);
        }
        if self.is_compose() && !slug.is_empty() {
            check_compose_names(db, slug, &self.compose, None, &mut errors)
                .await
                .map_err(Err)?;
        }
        self.check_component(
            db,
            group.as_ref().map(|g| g.id),
            None,
            &mut row,
            &mut errors,
        )
        .await;
        refuse_unrouted(&row, row_role(&row, None), false, &mut errors);
        if let Some(g) = &group {
            row.group_id = Set(Some(g.id));
            row.name = Set(Some(self.name.trim().to_string()));
        }
        let project_id = match group
            .as_ref()
            .map(|g| g.project_id.to_string())
            .as_deref()
            .unwrap_or(self.project_id.trim())
        {
            "" => Some(super::projects::DEFAULT_ID),
            s => s.parse::<i64>().ok(),
        };
        let project_id = match project_id {
            Some(id) => super::projects::Entity::find_by_id(id)
                .one(db)
                .await
                .map_err(Err)?
                .map(|p| p.id),
            None => None,
        };
        if project_id.is_none() {
            errors.insert("project_id", "Pick a project.".into());
        }
        if !errors.is_empty() {
            return Err(Ok(errors));
        }
        row.slug = Set(slug.to_string());
        row.project_id = Set(project_id.unwrap_or_default());
        Ok(row)
    }

    /// The slug of a new component of App `g`: `<app>-<name>`, after
    /// checking the name is free in the App and the slug on the host.
    async fn component_slug(
        &self,
        db: &DatabaseConnection,
        g: &super::groups::Model,
        errors: &mut FormErrors,
    ) -> Result<String, DbErr> {
        let name = self.name.trim();
        if !NAME.is_match(name) {
            errors.insert("name", "Use lowercase letters, digits, - or _.".into());
            return Ok(String::new());
        }
        let taken_here = super::groups::components(db, g.id)
            .await?
            .iter()
            .any(|c| c.name.as_deref() == Some(name));
        if taken_here {
            errors.insert("name", format!("{name} is already used in this App."));
            return Ok(String::new());
        }
        let slug = format!("{}-{}", g.slug, name.replace('_', "-"));
        if validate_slug(&slug).is_err() {
            errors.insert("name", format!("{slug} is too long for a component."));
        } else if Model::slug_taken(db, &slug, None).await? {
            errors.insert("name", format!("{slug} is already taken."));
        }
        Ok(slug)
    }

    /// Check an edit of `app`: its source stays, the rest may change.
    /// `screen` as in [`Self::validate`]; a Compose file left as it was
    /// stays as its author saved it.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn validate_edit(
        &self,
        db: &DatabaseConnection,
        reserved: &Reserved,
        app: &Model,
        screen: bool,
    ) -> Checked<ActiveModel> {
        let mut form = self.clone();
        form.source = app.form().source;
        let unchanged = app.compose.as_deref() == Some(&*form.compose.replace("\r\n", "\n"));
        let mut errors = FormErrors::new();
        let mut row = form
            .check_runtime(
                db,
                reserved,
                Asker {
                    id: Some(app.id),
                    group: app.group_id,
                },
                screen && !unchanged,
                &mut errors,
            )
            .await
            .map_err(Err)?;
        if form.is_compose() && !unchanged {
            check_compose_names(db, &app.slug, &form.compose, Some(app.id), &mut errors)
                .await
                .map_err(Err)?;
        }
        form.check_component(db, app.group_id, Some(app.id), &mut row, &mut errors)
            .await;
        refuse_unrouted(
            &row,
            row_role(&row, Some(app.role())),
            app.tunnel_token.is_some(),
            &mut errors,
        );
        // Ports an Admin set stay when a Developer saves the rest.
        if screen && row.advanced != sea_orm::ActiveValue::Set(app.advanced.clone()) {
            refuse_host_ports(&row, &mut errors);
        }
        let domain = match &row.domain {
            sea_orm::ActiveValue::Set(d) => d.clone(),
            _ => app.domain.clone(),
        };
        follow_domain(db, reserved, app, domain.as_deref(), &mut row, &mut errors)
            .await
            .map_err(Err)?;
        // A database's port opens only through its Public port, which
        // checks the password first.
        if let sea_orm::ActiveValue::Set(Some(text)) = &row.advanced {
            if super::databases::find(&app.kind).is_some() && crate::advanced::publishes_ports(text)
            {
                errors.insert(
                    "advanced",
                    "A database takes no ports here: open one from Public port on its Overview, which checks the password first.".into(),
                );
            }
        }
        if app.tunnel_token.is_some() {
            if let sea_orm::ActiveValue::Set(Some(text)) = &row.advanced {
                if crate::advanced::publishes_ports(text) {
                    errors.insert(
                        "advanced",
                        "Published ports go around the tunnel. An Admin turns the tunnel off first."
                            .into(),
                    );
                }
            }
        }
        if !errors.is_empty() {
            return Err(Ok(errors));
        }
        row.id = sea_orm::ActiveValue::Unchanged(app.id);
        if app.is_git() {
            // The built image stays until the next build replaces it.
            row.image = sea_orm::ActiveValue::NotSet;
        }
        Ok(row)
    }
}

/// A Developer's advanced settings may not publish a host port.
fn refuse_host_ports(row: &ActiveModel, errors: &mut FormErrors) {
    if let sea_orm::ActiveValue::Set(Some(text)) = &row.advanced {
        if crate::advanced::publishes_ports(text) {
            errors.insert("advanced", crate::advanced::PORTS_ADMIN_ONLY.into());
        }
    }
}

/// The routing options follow a domain change. The uploaded certificate
/// stays only if it names the new domain (and its other name). The redirect's other name moves with
/// the domain and must still be free; a mode the new domain does not fit
/// flips to the mirrored one when that name is free, else turns off.
/// Whoever changes a domain (the app form, the API) must call this.
///
/// # Errors
/// Database failure.
pub async fn follow_domain(
    db: &DatabaseConnection,
    reserved: &Reserved,
    app: &Model,
    domain: Option<&str>,
    row: &mut ActiveModel,
    errors: &mut FormErrors,
) -> Result<(), DbErr> {
    use crate::routing::{alias, alias_refused, uncovered, APEX_TO_WWW, WWW_TO_APEX};
    use sea_orm::ActiveValue::Set;
    if domain == app.domain.as_deref() {
        return Ok(());
    }
    let mode = match (domain, app.domain_redirect.as_deref()) {
        (Some(d), Some(mode)) => {
            if let Some(other) = alias(d, Some(mode)) {
                if let Some(why) = alias_refused(db, &other, reserved, Some(app.id)).await? {
                    errors.insert("domain", format!("Its redirect needs {other}, {why}."));
                }
                Some(mode)
            } else {
                let mirrored = if mode == WWW_TO_APEX {
                    APEX_TO_WWW
                } else {
                    WWW_TO_APEX
                };
                let free = match alias(d, Some(mirrored)) {
                    Some(other) => alias_refused(db, &other, reserved, Some(app.id))
                        .await?
                        .is_none(),
                    None => false,
                };
                free.then_some(mirrored)
            }
        }
        _ => None,
    };
    row.domain_redirect = Set(mode.map(String::from));
    // The certificate stays only if it names the new domain and its other name.
    let keep = match (domain, &app.tls_cert) {
        (Some(d), Some(cert)) => {
            let other = alias(d, mode);
            let hosts: Vec<&str> = std::iter::once(d).chain(other.as_deref()).collect();
            uncovered(cert, &hosts).is_none()
        }
        _ => false,
    };
    if !keep {
        row.tls_cert = Set(None);
        row.tls_key = Set(None);
        row.tls_not_after = Set(None);
    }
    Ok(())
}

/// What a saved edit changed on its own, for a notice on the page.
#[must_use]
pub fn routing_notices(before: &Model, after: &Model) -> Vec<String> {
    let mut out = Vec::new();
    if before.domain_redirect.is_some() && after.domain_redirect != before.domain_redirect {
        let d = after.domain.as_deref().unwrap_or_default();
        out.push(
            match crate::routing::alias(d, after.domain_redirect.as_deref()) {
                Some(other) => format!("The redirect now sends {other} to {d}."),
                None if d.is_empty() => "The redirect is off: there is no domain.".into(),
                None => format!("The redirect is off: it no longer fits {d}."),
            },
        );
    }
    if before.tls_cert.is_some() && after.tls_cert.is_none() {
        out.push(
            "The uploaded certificate was removed with the old domain. Upload one for the new \
             domain in Routing, or Let's Encrypt serves it."
                .into(),
        );
    }
    out
}

use std::sync::LazyLock;

use super::FieldError;
use crate::routing::{Asker, Reserved};

static SLUG: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z][a-z0-9-]{0,30}[a-z0-9]$").unwrap());
/// A component's short name: what siblings type in a URL.
static NAME: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z0-9][a-z0-9_-]{0,30}$").unwrap());
/// Whether `name` can be a component's short name.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    NAME.is_match(name)
}

static LABEL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").unwrap());

/// A component may run the image of another component of its App that
/// has a source of its own: not itself, not a job, not a dependent.
///
/// # Errors
/// The reason, shown next to the field. A database failure reads as an
/// unknown component.
/// An image reference as typed: present and free of spaces.
///
/// # Errors
/// The reason, for the form.
pub fn validate_image(image: &str) -> Result<(), &'static str> {
    if image.is_empty() {
        Err("Image is required.")
    } else if image.chars().any(char::is_whitespace) {
        Err("Image must not contain spaces.")
    } else {
        Ok(())
    }
}

pub async fn validate_image_from(
    db: &DatabaseConnection,
    group_id: i64,
    self_id: Option<i64>,
    source_id: i64,
) -> Result<(), FieldError> {
    let source = Entity::find_by_id(source_id).one(db).await.ok().flatten();
    match source {
        None => Err(FieldError("Pick a component of this App.")),
        Some(s) if Some(s.id) == self_id => {
            Err(FieldError("A component cannot run its own image."))
        }
        Some(s) if s.group_id != Some(group_id) => Err(FieldError("Pick a component of this App.")),
        Some(s) if s.image_from.is_some() || s.role() == Role::Job => Err(FieldError(
            "Pick a component that builds or pulls its own image.",
        )),
        Some(_) => Ok(()),
    }
}

/// # Errors
/// When `slug` is not 2 to 32 lowercase letters, digits or dashes, starting
/// with a letter and not ending with a dash.
pub fn validate_slug(slug: &str) -> Result<(), FieldError> {
    if SLUG.is_match(slug) {
        Ok(())
    } else {
        Err(FieldError(
            "Use 2 to 32 lowercase letters, digits or dashes, starting with a letter.",
        ))
    }
}

/// Why component `me` cannot take `domain` as its main domain: not a
/// domain, a reserved name (see [`Reserved`]), another component's, or
/// the name another component's redirect answers on. `None` when it can.
///
/// # Errors
/// Database failure.
pub async fn domain_refused(
    db: &DatabaseConnection,
    domain: &str,
    reserved: &Reserved,
    me: Asker,
) -> Result<Option<String>, DbErr> {
    if let Err(e) = validate_domain(domain) {
        return Ok(Some(e.to_string()));
    }
    if let Some(why) = reserved.why(domain) {
        return Ok(Some(format!("{domain} is {why}.")));
    }
    let route = crate::routing::Route {
        host: domain.into(),
        path: None,
    };
    Ok(crate::routing::route_owner(db, &route, false, me)
        .await?
        .map(|(slug, redirects)| {
            if redirects {
                format!("{domain} redirects to {slug}.")
            } else {
                format!("{domain} is already used by {slug}.")
            }
        }))
}

/// # Errors
/// When `domain` is not a lowercase host name with at least two labels.
pub fn validate_domain(domain: &str) -> Result<(), FieldError> {
    let ok = domain.len() <= 253
        && domain.split('.').count() >= 2
        && domain.split('.').all(|l| LABEL.is_match(l));
    if ok {
        Ok(())
    } else {
        Err(FieldError("Use a lowercase domain like app.example.com."))
    }
}

/// # Errors
/// When `url` is not an SSH (`git@host:org/repo`, `ssh://`) or HTTPS URL.
pub fn validate_git_url(url: &str) -> Result<(), FieldError> {
    // A token in the URL would be stored and logged in clear.
    if let Some(rest) = url.strip_prefix("https://") {
        if rest
            .split('/')
            .next()
            .is_some_and(|host| host.contains('@'))
        {
            return Err(FieldError(
                "Use a deploy key over SSH instead of a token in the URL.",
            ));
        }
    }
    let shaped = (url.starts_with("git@") && url.contains(':'))
        || url.starts_with("ssh://")
        || url.starts_with("https://");
    if shaped && !url.chars().any(char::is_whitespace) {
        Ok(())
    } else {
        Err(FieldError(
            "Use an SSH URL like git@github.com:acme/web.git or an HTTPS URL.",
        ))
    }
}

/// # Errors
/// When `branch` is not a plain branch name git would take as one.
pub fn validate_branch(branch: &str) -> Result<(), FieldError> {
    let bad = branch.starts_with('-')
        || branch.contains("..")
        || branch.ends_with('/')
        || branch.ends_with(".lock")
        || branch
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c));
    if bad {
        Err(FieldError("Use a branch name like main or release/1.2."))
    } else {
        Ok(())
    }
}

/// Whether cloning `url` needs a deploy key.
#[must_use]
pub fn needs_key(url: &str) -> bool {
    !url.starts_with("https://")
}

/// # Errors
/// When `path` does not start with `/` or contains whitespace.
pub fn validate_health_path(path: &str) -> Result<(), FieldError> {
    if path.starts_with('/') && !path.chars().any(char::is_whitespace) {
        Ok(())
    } else {
        Err(FieldError("Use a path that starts with /."))
    }
}

/// The Build drawer as typed. No `Debug`: it holds secret values.
#[derive(Clone, Default, serde::Deserialize)]
pub struct BuildForm {
    #[serde(default)]
    pub build_dir: String,
    #[serde(default)]
    pub dockerfile: String,
    /// `KEY=VALUE` lines.
    #[serde(default)]
    pub build_args: String,
    /// `KEY=VALUE` lines; empty keeps the saved secrets.
    #[serde(default)]
    pub build_secrets: String,
    /// A checkbox: present removes every saved secret.
    #[serde(default)]
    pub clear_secrets: Option<String>,
}

static VAR: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());

/// A folder or file of the repository as typed: `None` for its root.
/// Refused when absolute or climbing out with `..`.
///
/// # Errors
/// The path leaves the repository or holds odd characters.
pub fn repo_path(typed: &str) -> Result<Option<String>, String> {
    let parts: Vec<&str> = typed
        .trim()
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if typed.trim().starts_with('/') {
        return Err("Use a path inside the repository, without a leading /.".into());
    }
    if parts.contains(&"..") {
        return Err("Use a path inside the repository, without ..".into());
    }
    let odd = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | '+'));
    if parts.iter().any(|p| p.chars().any(odd)) {
        return Err("Letters, digits, dots, dashes, underscores, @ and + only.".into());
    }
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

/// `KEY=VALUE` lines, blank lines and `#` comments skipped.
///
/// # Errors
/// A line without `=`, a bad name, or a name twice.
pub fn var_lines(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!("Write {} as KEY=VALUE.", line.trim()));
        };
        let k = k.trim();
        if !VAR.is_match(k) {
            return Err(format!(
                "{k} is not a name: letters, digits and _, not starting with a digit."
            ));
        }
        if out.iter().any(|(o, _)| o == k) {
            return Err(format!("{k} is there twice."));
        }
        out.push((k.to_string(), v.to_string()));
    }
    Ok(out)
}

impl Model {
    /// The names of the saved build secrets; their values never leave
    /// the panel except into a build.
    #[must_use]
    pub fn build_secret_names(&self, key: &crate::secrets::SecretKey) -> Vec<String> {
        self.build_secret_pairs(key)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    }

    fn build_secret_pairs(
        &self,
        key: &crate::secrets::SecretKey,
    ) -> Result<Vec<(String, String)>, String> {
        let Some(sealed) = &self.build_secrets else {
            return Ok(Vec::new());
        };
        let text = key
            .open(sealed)
            .map_err(|_| "the build secrets could not be decrypted".to_string())?;
        var_lines(&text)
    }

    /// How this component builds, secrets opened with `key`.
    ///
    /// # Errors
    /// The secrets cannot be opened, or a saved line no longer parses.
    pub fn build_options(
        &self,
        key: &crate::secrets::SecretKey,
    ) -> Result<crate::builder::BuildOptions, String> {
        Ok(crate::builder::BuildOptions {
            dir: self.build_dir.clone().unwrap_or_default(),
            dockerfile: self.dockerfile.clone().unwrap_or_default(),
            args: var_lines(self.build_args.as_deref().unwrap_or_default())?,
            secrets: self.build_secret_pairs(key)?,
        })
    }

    /// Save the Build settings. Secrets are sealed with `key`; empty
    /// secrets keep the saved ones unless `clear_secrets` is on.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn set_build(
        &self,
        db: &DatabaseConnection,
        key: &crate::secrets::SecretKey,
        form: &BuildForm,
    ) -> Checked<Self> {
        use sea_orm::ActiveValue::Set;
        let mut errors = FormErrors::new();
        let mut row: ActiveModel = self.clone().into();
        match repo_path(&form.build_dir) {
            Ok(p) => row.build_dir = Set(p),
            Err(e) => {
                errors.insert("build_dir", e);
            }
        }
        match repo_path(&form.dockerfile) {
            Ok(p) => row.dockerfile = Set(p),
            Err(e) => {
                errors.insert("dockerfile", e);
            }
        }
        let args = form.build_args.replace("\r\n", "\n");
        match var_lines(&args) {
            Ok(a) => row.build_args = Set((!a.is_empty()).then(|| args.trim().to_string())),
            Err(e) => {
                errors.insert("build_args", e);
            }
        }
        let secrets = form.build_secrets.replace("\r\n", "\n");
        let min = crate::builder::MIN_MASKED;
        match var_lines(&secrets) {
            // Never echoed back: an error names the line's key at most.
            Ok(s) if s.iter().any(|(k, _)| k.starts_with("RAILPACK_")) => {
                errors.insert(
                    "build_secrets",
                    "RAILPACK_ settings configure Railpack: put them in build args.".into(),
                );
            }
            Ok(s) if s.iter().any(|(_, v)| v.len() < min) => {
                let short: Vec<&str> = s
                    .iter()
                    .filter(|(_, v)| v.len() < min)
                    .map(|(k, _)| k.as_str())
                    .collect();
                errors.insert(
                    "build_secrets",
                    format!(
                        "{} is shorter than {min} characters: the log could not mask it. Use a build arg.",
                        short.join(", ")
                    ),
                );
            }
            Ok(s) if !s.is_empty() => row.build_secrets = Set(Some(key.seal(secrets.trim()))),
            Ok(_) if form.clear_secrets.is_some() => row.build_secrets = Set(None),
            Ok(_) => {}
            Err(_) => {
                errors.insert(
                    "build_secrets",
                    "Write each secret as KEY=VALUE on its own line, KEY in letters, digits and _."
                        .into(),
                );
            }
        }
        if !errors.is_empty() {
            return Err(Ok(errors));
        }
        row.update(db).await.map_err(Err)
    }
}
