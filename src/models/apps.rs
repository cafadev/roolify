pub use super::_entities::apps::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type Apps = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

impl Model {
    /// # Errors
    /// Database failure.
    pub async fn find_by_slug(db: &DatabaseConnection, slug: &str) -> Result<Option<Self>, DbErr> {
        Entity::find().filter(Column::Slug.eq(slug)).one(db).await
    }
}

/// The new-app form as typed. Empty optional fields mean "none".
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct AppForm {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub port: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub health_path: String,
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

impl AppForm {
    /// Check every field, including uniqueness against other apps and the
    /// panel's own domain, and return the row to insert.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn validate(
        &self,
        db: &DatabaseConnection,
        panel_domain: Option<&str>,
    ) -> Result<ActiveModel, Result<FormErrors, DbErr>> {
        let mut errors = FormErrors::new();
        let slug = self.slug.trim();
        let image = self.image.trim();
        if let Err(e) = validate_slug(slug) {
            errors.insert("slug", e.to_string());
        } else if Model::find_by_slug(db, slug).await.map_err(Err)?.is_some() {
            errors.insert("slug", format!("{slug} is already taken."));
        }
        if image.is_empty() {
            errors.insert("image", "Image is required.".into());
        } else if image.chars().any(char::is_whitespace) {
            errors.insert("image", "Image must not contain spaces.".into());
        }
        let port = self.port.trim().parse::<u16>().ok().filter(|p| *p > 0);
        if port.is_none() {
            errors.insert("port", "Port must be between 1 and 65535.".into());
        }
        let domain = opt(&self.domain);
        if let Some(d) = &domain {
            if let Err(e) = validate_domain(d) {
                errors.insert("domain", e.to_string());
            } else if panel_domain == Some(d.as_str()) {
                errors.insert("domain", format!("{d} is the panel's domain."));
            } else if let Some(other) = Entity::find()
                .filter(Column::Domain.eq(d.as_str()))
                .one(db)
                .await
                .map_err(Err)?
            {
                errors.insert("domain", format!("{d} is already used by {}.", other.slug));
            }
        }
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
        let health_path = opt(&self.health_path);
        if let Some(p) = &health_path {
            if let Err(e) = validate_health_path(p) {
                errors.insert("health_path", e.to_string());
            }
        }
        if !errors.is_empty() {
            return Err(Ok(errors));
        }
        Ok(ActiveModel {
            slug: sea_orm::ActiveValue::Set(slug.to_string()),
            image: sea_orm::ActiveValue::Set(image.to_string()),
            port: sea_orm::ActiveValue::Set(i64::from(port.unwrap_or_default())),
            domain: sea_orm::ActiveValue::Set(domain),
            health_path: sea_orm::ActiveValue::Set(health_path),
            project_id: sea_orm::ActiveValue::Set(project_id.unwrap_or_default()),
            ..Default::default()
        })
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
/// When `path` does not start with `/` or contains whitespace.
pub fn validate_health_path(path: &str) -> Result<(), FieldError> {
    if path.starts_with('/') && !path.chars().any(char::is_whitespace) {
        Ok(())
    } else {
        Err(FieldError("Use a path that starts with /."))
    }
}
