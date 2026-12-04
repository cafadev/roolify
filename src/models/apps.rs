pub use super::_entities::apps::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type Apps = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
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

/// Database kinds: never two containers on one volume, never routed.
pub const DATABASE_KINDS: [&str; 4] = ["postgres", "mysql", "redis", "mongodb"];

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
fn default_role(kind: &str, compose_service: Option<&str>) -> Role {
    match kind {
        k if DATABASE_KINDS.contains(&k) => Role::Internal,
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
        let kind = match &this.kind {
            Set(k) => Some(k.clone()),
            _ => None,
        };
        let service = match &this.compose_service {
            Set(s) => s.clone(),
            _ => None,
        };
        this.role = Set(
            default_role(kind.as_deref().unwrap_or("app"), service.as_deref())
                .as_str()
                .into(),
        );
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
    #[must_use]
    pub fn role(&self) -> Role {
        Role::parse(&self.role).unwrap_or(Role::Public)
    }

    /// Whether a deploy stops the old container before starting the new one.
    #[must_use]
    pub fn stops_first(&self, has_volumes: bool) -> bool {
        self.one_at_a_time || has_volumes || DATABASE_KINDS.contains(&self.kind.as_str())
    }

    /// # Errors
    /// Database failure.
    pub async fn find_by_slug(db: &DatabaseConnection, slug: &str) -> Result<Option<Self>, DbErr> {
        Entity::find().filter(Column::Slug.eq(slug)).one(db).await
    }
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
    #[serde(default)]
    pub health_path: String,
    #[serde(default)]
    pub compose: String,
    #[serde(default)]
    pub compose_service: String,
    /// Empty means the default project.
    #[serde(default)]
    pub project_id: String,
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
            source: match (self.kind.as_str(), self.is_git()) {
                ("compose", _) => "compose",
                (_, true) => "git",
                _ => "image",
            }
            .into(),
            image: self.image.clone(),
            git_url: self.git_url.clone().unwrap_or_default(),
            git_branch: self.git_branch.clone().unwrap_or_default(),
            port: self.port.to_string(),
            domain: self.domain.clone().unwrap_or_default(),
            health_path: self.health_path.clone().unwrap_or_default(),
            compose: self.compose.clone().unwrap_or_default(),
            compose_service: self.compose_service.clone().unwrap_or_default(),
            project_id: self.project_id.to_string(),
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

    /// Check what create and edit share: the source, port, domain and health
    /// path. `editing` is the app being edited, which may keep its domain.
    async fn check_runtime(
        &self,
        db: &DatabaseConnection,
        panel_domain: Option<&str>,
        editing: Option<i64>,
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
            row.image = Set(String::new());
            row.git_url = Set(Some(url.to_string()));
            row.git_branch = Set(Some(branch));
        } else {
            let image = self.image.trim();
            if image.is_empty() {
                errors.insert("image", "Image is required.".into());
            } else if image.chars().any(char::is_whitespace) {
                errors.insert("image", "Image must not contain spaces.".into());
            }
            row.image = Set(image.to_string());
            row.git_url = Set(None);
            row.git_branch = Set(None);
        }
        let port = self.port.trim().parse::<u16>().ok().filter(|p| *p > 0);
        if port.is_none() && (port_needed || !self.port.trim().is_empty()) {
            errors.insert("port", "Port must be between 1 and 65535.".into());
        }
        row.port = Set(i64::from(port.unwrap_or_default()));
        let domain = opt(&self.domain);
        if let Some(d) = &domain {
            if let Err(e) = validate_domain(d) {
                errors.insert("domain", e.to_string());
            } else if panel_domain == Some(d.as_str()) {
                errors.insert("domain", format!("{d} is the panel's domain."));
            } else if let Some(other) = Entity::find()
                .filter(Column::Domain.eq(d.as_str()))
                .one(db)
                .await?
                .filter(|o| Some(o.id) != editing)
            {
                errors.insert("domain", format!("{d} is already used by {}.", other.slug));
            }
        }
        row.domain = Set(domain);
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
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn validate(
        &self,
        db: &DatabaseConnection,
        panel_domain: Option<&str>,
    ) -> Checked<ActiveModel> {
        use sea_orm::ActiveValue::Set;
        let mut errors = FormErrors::new();
        let slug = self.slug.trim();
        if let Err(e) = validate_slug(slug) {
            errors.insert("slug", e.to_string());
        } else if Model::find_by_slug(db, slug).await.map_err(Err)?.is_some() {
            errors.insert("slug", format!("{slug} is already taken."));
        }
        let mut row = self
            .check_runtime(db, panel_domain, None, &mut errors)
            .await
            .map_err(Err)?;
        let project_id = match self.project_id.trim() {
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

    /// Check an edit of `app`: its source stays, the rest may change.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn validate_edit(
        &self,
        db: &DatabaseConnection,
        panel_domain: Option<&str>,
        app: &Model,
    ) -> Checked<ActiveModel> {
        let mut form = self.clone();
        form.source = app.form().source;
        let mut errors = FormErrors::new();
        let mut row = form
            .check_runtime(db, panel_domain, Some(app.id), &mut errors)
            .await
            .map_err(Err)?;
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

use std::sync::LazyLock;

use super::FieldError;

static SLUG: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z][a-z0-9-]{0,30}[a-z0-9]$").unwrap());
static LABEL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").unwrap());

/// # Errors
/// When `slug` is not 2 to 32 lowercase letters, digits or dashes, starting
/// with a letter and not ending with a dash.
/// A component may run the image of another component of its App that
/// has a source of its own: not itself, not a job, not a dependent.
///
/// # Errors
/// The reason, shown next to the field. A database failure reads as an
/// unknown component.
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

pub fn validate_slug(slug: &str) -> Result<(), FieldError> {
    if SLUG.is_match(slug) {
        Ok(())
    } else {
        Err(FieldError(
            "Use 2 to 32 lowercase letters, digits or dashes, starting with a letter.",
        ))
    }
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
