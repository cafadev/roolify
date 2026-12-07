//! One-click databases: an app of a database kind with a pinned image, a
//! data volume, generated credentials and no public route.

/// A database Roolify can run.
pub struct Kind {
    pub kind: &'static str,
    pub label: &'static str,
    /// The default image; the page offers `tags` as alternatives.
    pub image: &'static str,
    /// Tags of the official image a person may pick from.
    pub tags: &'static [&'static str],
    pub port: u16,
    pub data_path: &'static str,
    /// The env var that holds the generated password.
    pub password_var: &'static str,
    /// A shell line the container runs when its image reads no password
    /// variable: it passes `$password_var` from the container's own
    /// environment, so the password never lands in the stored command.
    pub command: Option<&'static str>,
}

pub const KINDS: [Kind; 8] = [
    Kind {
        kind: "postgres",
        label: "PostgreSQL",
        image: "postgres:17-alpine",
        tags: &["17-alpine", "16-alpine", "15-alpine"],
        port: 5432,
        data_path: "/var/lib/postgresql/data",
        password_var: "POSTGRES_PASSWORD",
        command: None,
    },
    Kind {
        kind: "mysql",
        label: "MySQL",
        image: "mysql:8.4",
        tags: &["8.4", "8.0"],
        port: 3306,
        data_path: "/var/lib/mysql",
        password_var: "MYSQL_ROOT_PASSWORD",
        command: None,
    },
    Kind {
        kind: "redis",
        label: "Redis",
        image: "redis:7-alpine",
        tags: &["7-alpine", "8-alpine"],
        port: 6379,
        data_path: "/data",
        password_var: "REDIS_PASSWORD",
        command: Some("exec redis-server --requirepass \"$REDIS_PASSWORD\" --appendonly yes"),
    },
    Kind {
        kind: "mongodb",
        label: "MongoDB",
        image: "mongo:7",
        tags: &["7", "8"],
        port: 27017,
        data_path: "/data/db",
        password_var: "MONGO_INITDB_ROOT_PASSWORD",
        command: None,
    },
    Kind {
        kind: "mariadb",
        label: "MariaDB",
        image: "mariadb:11.8",
        tags: &["11.8", "11.4", "10.11"],
        port: 3306,
        data_path: "/var/lib/mysql",
        password_var: "MARIADB_ROOT_PASSWORD",
        command: None,
    },
    Kind {
        kind: "clickhouse",
        label: "ClickHouse",
        image: "clickhouse/clickhouse-server:26.8",
        tags: &["26.8", "26.3", "25.8"],
        port: 9000,
        data_path: "/var/lib/clickhouse",
        password_var: "CLICKHOUSE_PASSWORD",
        command: None,
    },
    // ponytail: KeyDB publishes no multi-arch version tag, only `latest`
    // (6.3.4, unmaintained since 2023).
    Kind {
        kind: "keydb",
        label: "KeyDB",
        image: "eqalpha/keydb:latest",
        tags: &["latest"],
        port: 6379,
        data_path: "/data",
        password_var: "KEYDB_PASSWORD",
        command: Some(
            "exec keydb-server --requirepass \"$KEYDB_PASSWORD\" --appendonly yes --dir /data",
        ),
    },
    // Dragonfly reads any flag from a DFLY_<flag> variable, so the image's
    // own command runs and the password never reaches argv.
    Kind {
        kind: "dragonfly",
        label: "Dragonfly",
        image: "docker.dragonflydb.io/dragonflydb/dragonfly:v2.1.0",
        tags: &["v2.1.0", "v1.40.2"],
        port: 6379,
        data_path: "/data",
        password_var: "DFLY_requirepass",
        command: None,
    },
];

#[must_use]
pub fn find(kind: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.kind == kind)
}

impl Kind {
    /// Whether the password reaches the server through `command`, so a
    /// custom command can start it without one.
    #[must_use]
    pub const fn password_by_command(&self) -> bool {
        self.command.is_some()
    }

    /// The env vars a fresh database starts with.
    #[must_use]
    pub fn env(&self, password: &str) -> Vec<(String, String)> {
        let mut env = vec![(self.password_var.to_string(), password.to_string())];
        match self.kind {
            "mongodb" => env.push(("MONGO_INITDB_ROOT_USERNAME".into(), "root".into())),
            // No append-only file: one snapshot every five minutes, under a
            // fixed name so each overwrites the last (the default name has
            // a timestamp and fills the disk).
            "dragonfly" => env.extend([
                ("DFLY_dbfilename".into(), "dump".into()),
                ("DFLY_snapshot_cron".into(), "*/5 * * * *".into()),
            ]),
            _ => {}
        }
        env
    }

    /// The official image's repository, as in `postgres`.
    #[must_use]
    pub fn repository(&self) -> &'static str {
        self.image.split_once(':').map_or(self.image, |(r, _)| r)
    }

    /// Whether `image` is the official image of this kind, at any tag or
    /// digest. Another registry or a look-alike name is not.
    #[must_use]
    pub fn is_official(&self, image: &str) -> bool {
        let name = image.split('@').next().unwrap_or(image);
        let name = match name.rsplit_once(':') {
            Some((repo, tag)) if !tag.contains('/') => repo,
            _ => name,
        };
        let name = name.strip_prefix("docker.io/").unwrap_or(name);
        let name = name.strip_prefix("library/").unwrap_or(name);
        name == self.repository()
    }

    /// Whether one of an image's registry digests (`repo@sha256:…`) comes
    /// from the official repository. A local build has none.
    #[must_use]
    pub fn has_official_digest(&self, digests: &[String]) -> bool {
        digests.iter().any(|d| {
            d.split_once('@')
                .is_some_and(|(repo, _)| self.is_official(repo))
        })
    }

    /// How an app on the Roolify network connects, with `password` in it.
    #[must_use]
    pub fn url(&self, host: &str, password: &str) -> String {
        let port = self.port;
        match self.kind {
            "postgres" => format!("postgres://postgres:{password}@{host}:{port}/postgres"),
            "mysql" | "mariadb" => format!("mysql://root:{password}@{host}:{port}/mysql"),
            "redis" | "keydb" | "dragonfly" => format!("redis://default:{password}@{host}:{port}"),
            "clickhouse" => format!("clickhouse://default:{password}@{host}:{port}/default"),
            _ => format!("mongodb://root:{password}@{host}:{port}/?authSource=admin"),
        }
    }
}

/// 32 hex characters from a random UUID: easy to paste, nothing to escape.
#[must_use]
pub fn new_password() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Shortest password a database may face the internet with.
pub const PUBLIC_MIN_LEN: usize = 16;
/// Fewest different characters in it.
pub const PUBLIC_MIN_DISTINCT: usize = 10;

/// Why a database `app` running `image` may not be published on its public
/// port, given its resolved variables; `None` when it may. Never names the
/// password.
#[must_use]
pub fn public_port_refusal(
    app: &super::apps::Model,
    image: &str,
    vars: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    let Some(kind) = find(&app.kind) else {
        return Some("Only a database has a public port.".into());
    };
    // Another image may serve the port without asking for the password.
    if !kind.is_official(image) {
        return Some(format!(
            "Only the official {} image ({}) may face the internet.",
            kind.label,
            kind.repository()
        ));
    }
    // Whether a database asks for the password is decided by how it
    // starts: a custom command or entrypoint can start it without one
    // (Redis without --requirepass, Postgres with trust in pg_hba.conf).
    let custom_command = app.command.as_deref().is_some_and(|c| !c.trim().is_empty());
    // Settings that do not parse count as custom: fail closed.
    let custom_entrypoint = app
        .advanced
        .as_deref()
        .is_some_and(|a| crate::advanced::parse(a).map_or(true, |a| a.entrypoint.is_some()));
    if custom_command || custom_entrypoint {
        return Some(format!(
            "This {} has a custom command or entrypoint, which may start it without its password. Clear them first.",
            kind.label
        ));
    }
    let Some(password) = vars.get(kind.password_var).filter(|p| !p.is_empty()) else {
        return Some(format!(
            "The database has no {} variable.",
            kind.password_var
        ));
    };
    let distinct = password
        .chars()
        .collect::<std::collections::HashSet<_>>()
        .len();
    (password.chars().count() < PUBLIC_MIN_LEN || distinct < PUBLIC_MIN_DISTINCT).then(|| {
        format!(
            "The password is too weak to face the internet: use at least {PUBLIC_MIN_LEN} characters with {PUBLIC_MIN_DISTINCT} or more different ones in {}.",
            kind.password_var
        )
    })
}

/// The host port to publish for a database `app`, or why it stays closed.
///
/// # Errors
/// The reason from [`public_port_refusal`].
pub fn public_port(
    app: &super::apps::Model,
    image: &str,
    vars: &std::collections::BTreeMap<String, String>,
) -> Result<Option<crate::advanced::PortMap>, String> {
    let (Some(host), Some(kind)) = (app.public_port, find(&app.kind)) else {
        return Ok(None);
    };
    if let Some(why) = public_port_refusal(app, image, vars) {
        return Err(why);
    }
    Ok(u16::try_from(host)
        .ok()
        .map(|host| crate::advanced::PortMap {
            host,
            container: kind.port,
            udp: false,
        }))
}

/// What the database says when a server's port is already published; see
/// migration `m20261212_000009_public_port_per_server`.
pub const PORT_TAKEN: &str = "public port taken on this server";

/// Whether `e` is the database refusing a port already published on the
/// same server.
#[must_use]
pub fn port_taken(e: &sea_orm::DbErr) -> bool {
    e.to_string().contains(PORT_TAKEN)
}

/// The slug of the other database publishing `port` on `app`'s server, if
/// any. The panel host counts as one server.
///
/// # Errors
/// Database failure.
pub async fn public_port_holder(
    db: &sea_orm::DatabaseConnection,
    app: &super::apps::Model,
    port: i64,
) -> Result<Option<String>, sea_orm::DbErr> {
    use super::_entities::{app_groups, apps};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let server_of = |group: Option<i64>| async move {
        Ok::<_, sea_orm::DbErr>(match group {
            Some(g) => app_groups::Entity::find_by_id(g)
                .one(db)
                .await?
                .and_then(|g| g.server_id),
            None => None,
        })
    };
    let mine = server_of(app.group_id).await?;
    for other in apps::Entity::find()
        .filter(apps::Column::PublicPort.eq(port))
        .filter(apps::Column::Id.ne(app.id))
        .all(db)
        .await?
    {
        if server_of(other.group_id).await? == mine {
            return Ok(Some(other.slug));
        }
    }
    Ok(None)
}

/// A database component to make.
pub struct New<'a> {
    pub slug: &'a str,
    /// The short name inside its App.
    pub name: &'a str,
    /// The App to join; `None` makes an App of one.
    pub group_id: Option<i64>,
    pub kind: &'static Kind,
    pub image: &'a str,
    pub project_id: i64,
}

/// Make a database component with its data volume and a new password,
/// sealed with `key`. Nothing deploys it.
///
/// # Errors
/// Database failure.
pub async fn insert(
    db: &sea_orm::DatabaseConnection,
    key: &crate::secrets::SecretKey,
    new: New<'_>,
) -> Result<super::apps::Model, sea_orm::DbErr> {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set, TransactionTrait};

    use super::_entities::{app_volumes, apps, env_vars};
    let password = new_password();
    let txn = db.begin().await?;
    let app = apps::ActiveModel {
        slug: Set(new.slug.to_string()),
        name: Set(Some(new.name.to_string())),
        group_id: Set(new.group_id),
        kind: Set(new.kind.kind.to_string()),
        image: Set(new.image.to_string()),
        port: Set(i64::from(new.kind.port)),
        project_id: Set(new.project_id),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set(new.kind.data_path.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for (k, value) in new.kind.env(&password) {
        env_vars::ActiveModel {
            app_id: Set(app.id),
            key: Set(k),
            value_sealed: Set(key.seal(&value)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(app)
}
