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
