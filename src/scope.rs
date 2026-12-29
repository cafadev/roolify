//! Project scope: which projects a member or an API token reaches.
//!
//! An Admin reaches every project. A Developer or Viewer reaches every
//! project, or only those an Admin chose (`users.projects`). A token
//! reaches what its owner reaches, narrowed to its own list when it has one
//! (`api_tokens.projects`). A list is a JSON array of project ids; no list
//! means every project.
//!
//! Three places enforce it, so no handler has to remember:
//! - [`check_route`], from `session::require_member` and
//!   `api::authorized`: a path naming a project, App, component,
//!   deployment or backup outside the scope answers 404.
//! - [`current`], read by the list queries, so pages and API lists show
//!   only what is in scope.
//! - [`allows_save`], from the `apps`, `app_groups` and `projects` save
//!   hooks: nothing is created in, or moved to, a project outside the
//!   scope, whatever form or tool asked.

use std::sync::{Arc, Mutex};

use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter};

use crate::models::{
    _entities::{app_groups, apps, backup_jobs, backups, deployments, dump_imports, projects},
    users::Role,
};

/// The project id of what belongs to no project (the panel's own backup):
/// no project list contains it.
pub const NO_PROJECT: i64 = 0;

/// Why a save outside the scope fails.
pub const OUTSIDE: &str = "that project is outside your access";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Access {
    #[default]
    All,
    Only(Vec<i64>),
}

impl Access {
    /// A stored list: `None` is every project. A value that is not a list
    /// of ids reaches nothing, so a bad row never widens access.
    #[must_use]
    pub fn parse(raw: Option<&str>) -> Self {
        raw.map_or(Self::All, |s| {
            Self::Only(serde_json::from_str(s).unwrap_or_default())
        })
    }

    /// What to store for this access.
    #[must_use]
    pub fn to_column(&self) -> Option<String> {
        match self {
            Self::All => None,
            Self::Only(ids) => Some(serde_json::to_string(ids).unwrap_or_else(|_| "[]".into())),
        }
    }

    #[must_use]
    pub fn allows(&self, project: i64) -> bool {
        match self {
            Self::All => true,
            Self::Only(ids) => ids.contains(&project),
        }
    }

    /// What both reach.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::All, x) | (x, Self::All) => x,
            (Self::Only(a), Self::Only(b)) => {
                Self::Only(a.into_iter().filter(|p| b.contains(p)).collect())
            }
        }
    }

    /// What a member with `role` and stored list `projects` reaches.
    #[must_use]
    pub fn of_member(role: Role, projects: Option<&str>) -> Self {
        if role == Role::Admin {
            Self::All
        } else {
            Self::parse(projects)
        }
    }
}

/// The route of the request being served, its path values, and who it
/// reaches.
#[derive(Default)]
struct Slot {
    route: Option<String>,
    params: Vec<(String, String)>,
    access: Access,
}

tokio::task_local! {
    static SLOT: Arc<Mutex<Slot>>;
}

/// Run `fut` as the request for `route` with path values `params`; it
/// reaches everything until [`enter`] narrows it.
pub async fn serve<F: std::future::Future>(
    route: Option<String>,
    params: Vec<(String, String)>,
    fut: F,
) -> F::Output {
    let slot = Slot {
        route,
        params,
        access: Access::All,
    };
    SLOT.scope(Arc::new(Mutex::new(slot)), fut).await
}

/// What reading the request's slot found.
enum Got<T> {
    /// Not in a request: a worker or a schedule, which reaches everything.
    NoRequest,
    /// A panic left the slot poisoned: the request reaches nothing.
    Poisoned,
    Read(T),
}

fn with<T>(f: impl FnOnce(&mut Slot) -> T) -> Got<T> {
    match SLOT.try_with(|s| s.lock().ok().map(|mut s| f(&mut s))) {
        Err(_) => Got::NoRequest,
        Ok(None) => Got::Poisoned,
        Ok(Some(t)) => Got::Read(t),
    }
}

/// What the current request reaches. Every project outside a request
/// (deploy workers, schedules).
#[must_use]
pub fn current() -> Access {
    match with(|s| s.access.clone()) {
        Got::NoRequest => Access::All,
        Got::Poisoned => Access::Only(Vec::new()),
        Got::Read(a) => a,
    }
}

/// The project of a request's target, by kind.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// A project slug.
    Project,
    /// A component slug, else an App slug.
    App,
    /// An App slug.
    Group,
    Deployment,
    Backup,
    /// A dump import, by id.
    Import,
}

/// The project `value` (of kind `kind`) is in; `None` when there is no
/// such thing, which its handler answers itself.
///
/// # Errors
/// Database failure.
pub async fn project_of<C: ConnectionTrait>(
    db: &C,
    kind: Kind,
    value: &str,
) -> Result<Option<i64>, DbErr> {
    let id = || value.parse::<i64>().ok();
    let group = |slug: String| async move {
        Ok::<_, DbErr>(
            app_groups::Entity::find()
                .filter(app_groups::Column::Slug.eq(slug))
                .one(db)
                .await?
                .map(|g| g.project_id),
        )
    };
    Ok(match kind {
        Kind::Project => projects::Entity::find()
            .filter(projects::Column::Slug.eq(value))
            .one(db)
            .await?
            .map(|p| p.id),
        Kind::App => match apps::Entity::find()
            .filter(apps::Column::Slug.eq(value))
            .one(db)
            .await?
        {
            Some(c) => Some(c.project_id),
            None => group(value.to_string()).await?,
        },
        Kind::Group => group(value.to_string()).await?,
        Kind::Deployment => match id() {
            Some(i) => {
                app_project(
                    db,
                    deployments::Entity::find_by_id(i)
                        .one(db)
                        .await?
                        .map(|d| d.app_id),
                )
                .await?
            }
            None => None,
        },
        Kind::Import => match id() {
            Some(i) => {
                let row = dump_imports::Entity::find_by_id(i).one(db).await?;
                app_project(db, row.map(|r| r.app_id)).await?
            }
            None => None,
        },
        Kind::Backup => {
            let Some(b) = (match id() {
                Some(i) => backups::Entity::find_by_id(i).one(db).await?,
                None => None,
            }) else {
                return Ok(None);
            };
            let job = backup_jobs::Entity::find_by_id(b.job_id).one(db).await?;
            match job.map(|j| j.app_id) {
                // The panel's own backup.
                Some(None) => Some(NO_PROJECT),
                Some(app) => app_project(db, app).await?,
                None => None,
            }
        }
    })
}

async fn app_project<C: ConnectionTrait>(db: &C, app: Option<i64>) -> Result<Option<i64>, DbErr> {
    Ok(match app {
        Some(a) => apps::Entity::find_by_id(a)
            .one(db)
            .await?
            .map(|c| c.project_id),
        None => None,
    })
}

/// The kind of target a route names with its first path value, if any.
fn kind_of(route: &str) -> Option<(Kind, &'static str)> {
    let r = route.strip_prefix("/api").unwrap_or(route);
    let under = |p: &str| r == p || r.starts_with(&format!("{p}/"));
    if under("/projects/{slug}") {
        Some((Kind::Project, "slug"))
    } else if under("/apps/{slug}") || under("/components/{slug}") {
        Some((Kind::App, "slug"))
    } else if under("/groups/{slug}") {
        Some((Kind::Group, "slug"))
    } else if under("/deployments/{id}") {
        Some((Kind::Deployment, "id"))
    } else if under("/backups/{id}") {
        Some((Kind::Backup, "id"))
    } else if under("/imports/{id}") {
        Some((Kind::Import, "id"))
    } else {
        None
    }
}

/// Narrow the current request to `access`, and whether its route's target
/// (if it names one) is within it.
///
/// # Errors
/// Database failure.
pub async fn enter<C: ConnectionTrait>(db: &C, access: Access) -> Result<bool, DbErr> {
    let target = with(|s| {
        s.access = access.clone();
        s.route
            .as_deref()
            .and_then(kind_of)
            .and_then(|(kind, key)| {
                s.params
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| (kind, v.clone()))
            })
    });
    let target = match target {
        Got::NoRequest => None,
        Got::Poisoned => return Ok(false),
        Got::Read(t) => t,
    };
    let Some((kind, value)) = target else {
        return Ok(true);
    };
    if access == Access::All {
        return Ok(true);
    }
    Ok(project_of(db, kind, &value)
        .await?
        .is_none_or(|p| access.allows(p)))
}

/// A query filter on `column` (a project id) for what the current request
/// reaches.
#[must_use]
pub fn filter(column: impl ColumnTrait) -> sea_orm::Condition {
    match current() {
        Access::All => sea_orm::Condition::all(),
        Access::Only(ids) => sea_orm::Condition::all().add(column.is_in(ids)),
    }
}

/// Whether the current request may put something in `project`; see the
/// module docs.
#[must_use]
pub fn allows_save(project: i64) -> bool {
    current().allows(project)
}

/// The save hooks' check: refuse a component or App created in, or moved
/// to, a project outside the current request's reach.
///
/// # Errors
/// `DbErr::Custom` with [`OUTSIDE`].
pub fn check_save(project: &sea_orm::ActiveValue<i64>, insert: bool) -> Result<(), DbErr> {
    use sea_orm::ActiveValue::{NotSet, Set};
    let p = match project {
        Set(p) => Some(*p),
        NotSet if insert => Some(crate::models::projects::DEFAULT_ID),
        _ => None,
    };
    match p {
        Some(p) if !allows_save(p) => Err(DbErr::Custom(OUTSIDE.into())),
        _ => Ok(()),
    }
}

/// Whether the current request may create a project: only with every
/// project in reach, or the new one would be out of sight at once.
#[must_use]
pub fn may_create_project() -> bool {
    current() == Access::All
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_narrows_and_a_bad_row_reaches_nothing() {
        assert_eq!(Access::parse(None), Access::All);
        assert_eq!(Access::parse(Some("[1,2]")), Access::Only(vec![1, 2]));
        assert_eq!(Access::parse(Some("nope")), Access::Only(vec![]));
        assert_eq!(
            Access::Only(vec![1, 2]).and(Access::Only(vec![2, 3])),
            Access::Only(vec![2])
        );
        assert_eq!(
            Access::All.and(Access::Only(vec![4])),
            Access::Only(vec![4])
        );
        assert!(!Access::Only(vec![1]).allows(NO_PROJECT));
        assert_eq!(
            Access::of_member(Role::Admin, Some("[1]")),
            Access::All,
            "an Admin reaches every project"
        );
        assert_eq!(Access::Only(vec![3]).to_column().as_deref(), Some("[3]"));
    }

    #[tokio::test]
    async fn a_poisoned_slot_reaches_nothing() {
        assert_eq!(current(), Access::All, "a worker reaches everything");
        serve(None, Vec::new(), async {
            let _ = std::panic::catch_unwind(|| {
                SLOT.with(|s| {
                    let _held = s.lock().unwrap();
                    panic!("poison the slot");
                });
            });
            assert_eq!(current(), Access::Only(Vec::new()));
            assert!(!allows_save(1));
        })
        .await;
    }

    #[test]
    fn routes_name_their_target() {
        assert!(matches!(
            kind_of("/apps/{slug}/env"),
            Some((Kind::App, "slug"))
        ));
        assert!(matches!(
            kind_of("/api/apps/{slug}"),
            Some((Kind::App, "slug"))
        ));
        assert!(matches!(
            kind_of("/api/components/{slug}/volumes"),
            Some((Kind::App, "slug"))
        ));
        assert!(matches!(
            kind_of("/api/deployments/{id}/cancel"),
            Some((Kind::Deployment, "id"))
        ));
        assert!(matches!(
            kind_of("/projects/{slug}"),
            Some((Kind::Project, "slug"))
        ));
        assert!(matches!(
            kind_of("/api/imports/{id}"),
            Some((Kind::Import, "id"))
        ));
        assert!(kind_of("/projects/new").is_none());
        assert!(kind_of("/apps").is_none());
    }
}
