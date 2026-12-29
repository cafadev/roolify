//! The panel as an MCP server: JSON-RPC 2.0 over Streamable HTTP, one POST
//! to `/api/mcp` per message, answered with plain JSON (no event stream).
//! Each tool calls one JSON API endpoint with the caller's token, so its
//! auth and role checks are the API's; an API error comes back as tool text.

use axum::{
    http::{HeaderMap, StatusCode},
    Json,
};
use loco_rs::prelude::*;
use serde_json::{json, Value};

use super::api::{self, Reply, READ_ONLY};
use crate::models::users::Role;

/// Protocol versions this server speaks; the first is offered when the
/// client asks for one it does not know.
const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

struct Tool {
    name: &'static str,
    description: &'static str,
    /// The API call it makes: method and path, as the OpenAPI spec has them.
    endpoint: (&'static str, &'static str),
    /// Whether it changes anything; a viewer token never sees these.
    write: bool,
    /// Whether it reads what an App prints; a viewer token never sees these either.
    reads_output: bool,
    /// What it would do, for a tool that destroys or interrupts: without
    /// `confirm: true` it does nothing and says this instead. `{arg}` is
    /// the argument's value.
    confirm: Option<&'static str>,
    /// The boolean argument that makes `confirm` needed; `None`: always.
    confirm_if: Option<&'static str>,
    /// `(argument, JSON type, description)`; `array` is a list of strings.
    args: &'static [(&'static str, &'static str, &'static str)],
    required: &'static [&'static str],
}

const APP: (&str, &str, &str) = (
    "app",
    "string",
    "Component slug, or App slug (the App's variables / all its components)",
);
const COMPONENT: (&str, &str, &str) = ("app", "string", "Component slug");
const SHARED: (&str, &str, &str) = (
    "shared",
    "boolean",
    "true for the App's variables, shared by all its components",
);
const CONFIRM: (&str, &str, &str) = (
    "confirm",
    "boolean",
    "true to do it; without it the tool only says what it would do",
);

const TOOLS: &[Tool] = &[
    Tool {
        name: "list_apps",
        description: "List components: slug, kind, domain, current deployment.",
        endpoint: ("GET", "/api/apps"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[],
        required: &[],
    },
    Tool {
        name: "list_components",
        description: "List components with their App, role, image, domain and port.",
        endpoint: ("GET", "/api/components"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[("app", "string", "Only the components of this App slug")],
        required: &[],
    },
    Tool {
        name: "list_servers",
        description: "The servers a component can run on, by id and name, besides the panel's host.",
        endpoint: ("GET", "/api/servers"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[],
        required: &[],
    },
    Tool {
        name: "create_app",
        description: "Create an App with no components yet. Every component and database belongs to one: create it first, then add them with create_component and create_database.",
        endpoint: ("POST", "/api/apps"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("name", "string", "Lowercase letters, digits and dashes; also its slug"),
            ("project", "string", "A project slug; the default project without it"),
            ("environment", "string", "An environment of the project, by name; its first without it"),
        ],
        required: &["name"],
    },
    Tool {
        name: "create_component",
        description: "Add a component to an App, from an image or a Git repository. Deploy it next. A Git SSH URL answers with a deploy_key to add to the repository.",
        endpoint: ("POST", "/api/components"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("app", "string", "The slug of the App it belongs to, made with create_app"),
            ("name", "string", "Its name in the App"),
            ("image", "string", "A Docker image such as ghcr.io/acme/web:1.2; or give git_url"),
            ("git_url", "string", "A repository to build instead of an image"),
            ("git_branch", "string", "The branch that deploys; main by default"),
            ("port", "integer", "The port it listens on; needed for a public component"),
            ("domain", "string", "Its main domain"),
            ("domains", "array", "More domains, such as example.com/api"),
            ("health_path", "string", "An HTTP path the health check calls"),
            ("role", "string", "public (default), internal, worker or job"),
            ("command", "string", "Replaces the image's command"),
            ("server", "integer", "The server it runs on, from list_servers; 0 is the panel's host. Without it, where the App's newest component runs, or the panel's host in an empty App"),
        ],
        required: &["app", "name"],
    },
    Tool {
        name: "create_database",
        description: "Add a database to an App, with a volume and a generated password, and queue its first deploy. The password stays sealed in the variable the answer names.",
        endpoint: ("POST", "/api/databases"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("app", "string", "The slug of the App it belongs to, made with create_app"),
            ("name", "string", "Its name in the App"),
            ("kind", "string", "postgres, mysql, mariadb, mongodb, redis, keydb, dragonfly or clickhouse"),
            ("image", "string", "The image to run; the engine's default without it"),
            ("server", "integer", "The server it runs on, from list_servers; 0 is the panel's host. Without it, where the App's newest component runs, or the panel's host in an empty App"),
        ],
        required: &["app", "name", "kind"],
    },
    Tool {
        name: "delete_component",
        description: "Delete a component: its containers, route, variables and history. Volumes stay on the server.",
        endpoint: ("DELETE", "/api/apps/{slug}"),
        write: true,
        reads_output: false,
        confirm: Some("delete_component would delete {app}: its containers, route, variables, backup schedule and deploy history. Its volumes stay on the server."),
        confirm_if: None,
        args: &[COMPONENT, CONFIRM],
        required: &["app"],
    },
    Tool {
        name: "deploy",
        description: "Queue a deploy of a component, or of every component of an App.",
        endpoint: ("POST", "/api/apps/{slug}/deploy"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            APP,
            ("all", "boolean", "Deploy every component of the component's App"),
        ],
        required: &["app"],
    },
    Tool {
        name: "rollback",
        description: "Serve an earlier successful deploy's image again, without a rebuild.",
        endpoint: ("POST", "/api/apps/{slug}/rollback"),
        write: true,
        reads_output: false,
        confirm: Some("rollback would replace what {app} runs now with an earlier image: deployment {deployment}, or with none given, the last successful deploy before the live one."),
        confirm_if: None,
        args: &[
            COMPONENT,
            ("deployment", "integer", "The deploy to go back to; the one before the live one without it"),
            CONFIRM,
        ],
        required: &["app"],
    },
    Tool {
        name: "get_deployment",
        description: "A deployment's status, error and log lines.",
        endpoint: ("GET", "/api/deployments/{id}"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[("id", "integer", "Deployment id, as deploy returned it")],
        required: &["id"],
    },
    Tool {
        name: "cancel_deployment",
        description: "Cancel a queued deploy, or stop one still cloning or building.",
        endpoint: ("POST", "/api/deployments/{id}/cancel"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[("id", "integer", "Deployment id, as deploy returned it")],
        required: &["id"],
    },
    Tool {
        name: "list_variables",
        description: "Variable names of a component or an App; values are never returned.",
        endpoint: ("GET", "/api/apps/{slug}/variables"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[APP, SHARED],
        required: &["app"],
    },
    Tool {
        name: "set_variable",
        description: "Set a variable; it applies on the next deploy.",
        endpoint: ("PUT", "/api/apps/{slug}/variables"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            APP,
            ("key", "string", "Upper-case name, like DATABASE_URL"),
            ("value", "string", "The value"),
            SHARED,
        ],
        required: &["app", "key", "value"],
    },
    Tool {
        name: "delete_variable",
        description: "Remove a variable; it applies on the next deploy.",
        endpoint: ("DELETE", "/api/apps/{slug}/variables/{key}"),
        write: true,
        reads_output: false,
        confirm: Some("delete_variable would remove variable {key} from {app}; its value cannot be read back, and the next deploy runs without it."),
        confirm_if: None,
        args: &[APP, ("key", "string", "The variable name"), SHARED, CONFIRM],
        required: &["app", "key"],
    },
    Tool {
        name: "set_domain",
        description: "Serve a component on its main domain now; an empty domain removes it.",
        endpoint: ("PUT", "/api/apps/{slug}/domain"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[COMPONENT, ("domain", "string", "Like app.example.com, or empty")],
        required: &["app", "domain"],
    },
    Tool {
        name: "set_domains",
        description: "Replace a component's More domains and serve them now; an empty list removes them.",
        endpoint: ("PUT", "/api/apps/{slug}/domains"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            COMPONENT,
            ("domains", "array", "Up to 20, each a domain or a domain and path such as example.com/api"),
        ],
        required: &["app", "domains"],
    },
    Tool {
        name: "get_logs",
        description: "The last lines a component's running containers printed, oldest first.",
        endpoint: ("GET", "/api/apps/{slug}/logs"),
        write: false,
        reads_output: true,
        confirm: None,
        confirm_if: None,
        args: &[
            COMPONENT,
            ("lines", "integer", "How many lines, 1 to 1000 (default 200)"),
        ],
        required: &["app"],
    },
    Tool {
        name: "start",
        description: "Start a stopped component's containers, without a deploy.",
        endpoint: ("POST", "/api/apps/{slug}/start"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[COMPONENT],
        required: &["app"],
    },
    Tool {
        name: "stop",
        description: "Stop a component's containers; they stay stopped until started or deployed.",
        endpoint: ("POST", "/api/apps/{slug}/stop"),
        write: true,
        reads_output: false,
        confirm: Some("stop would stop {app}'s containers: it serves nothing until started or deployed again."),
        confirm_if: None,
        args: &[COMPONENT, CONFIRM],
        required: &["app"],
    },
    Tool {
        name: "restart",
        description: "Restart a component's containers, without a rebuild or deploy.",
        endpoint: ("POST", "/api/apps/{slug}/restart"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[COMPONENT],
        required: &["app"],
    },
    Tool {
        name: "link_database",
        description: "Write a database's connection URL, password included, as a variable of a component (or with shared, of its App). The value is never returned; it applies on the next deploy. The database must be in the same project. On another server than its reader, its public port must be open: the URL then goes through that server's address.",
        endpoint: ("POST", "/api/apps/{slug}/link"),
        write: true,
        reads_output: false,
        confirm: Some("link_database would replace variable {variable} of {app} (DATABASE_URL when no variable is given) with the connection URL of {database}; the old value cannot be read back."),
        confirm_if: Some("overwrite"),
        args: &[
            APP,
            ("database", "string", "The database component's slug"),
            ("variable", "string", "The variable to write; DATABASE_URL by default"),
            ("overwrite", "boolean", "Replace the variable if it is set; needs confirm"),
            SHARED,
            CONFIRM,
        ],
        required: &["app", "database"],
    },
    Tool {
        name: "list_projects",
        description: "The projects, by slug and name, for create_app and create_database.",
        endpoint: ("GET", "/api/projects"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[],
        required: &[],
    },
    Tool {
        name: "create_project",
        description: "Create a project, with a production environment. Needs a token that reaches every project.",
        endpoint: ("POST", "/api/projects"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("name", "string", "Its name"),
            ("slug", "string", "Lowercase letters, digits and dashes; made from the name without it"),
            ("description", "string", "What it is for"),
        ],
        required: &["name"],
    },
    Tool {
        name: "apply_compose",
        description: "Keep an App as a docker-compose.yml says, one component per service. Makes the project, environment and App it names, deploys only what changed and deletes no component. Call it with dry_run: true first to see the changes.",
        endpoint: ("POST", "/api/compose"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("compose", "string", "The file's text. A top-level x-roolify gives project, app and environment; one in a service gives role, port, domain, domains, health_path, git_url, git_branch and server"),
            ("variables", "object", "Values for the ${NAME}s the file reads, sealed as the App's variables"),
            ("dry_run", "boolean", "true answers what would change and changes nothing"),
        ],
        required: &["compose"],
    },
    Tool {
        name: "create_environment",
        description: "Add an environment to a project, for create_app.",
        endpoint: ("POST", "/api/projects/{slug}/environments"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("project", "string", "The project's slug"),
            ("name", "string", "Lowercase letters, digits and dashes, such as staging"),
        ],
        required: &["project", "name"],
    },
    Tool {
        name: "get_component",
        description: "One component: its source, port, domains, health path, command, server and volumes.",
        endpoint: ("GET", "/api/components/{slug}"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            COMPONENT,
        ],
        required: &["app"],
    },
    Tool {
        name: "update_component",
        description: "Change a component; a field left out stays and an empty one is cleared. Domains are served now, the rest applies on the next deploy.",
        endpoint: ("PATCH", "/api/components/{slug}"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            COMPONENT,
            ("image", "string", "A Docker image; only for a component made from one"),
            ("git_url", "string", "The repository; only for a component made from Git"),
            ("git_branch", "string", "The branch that deploys"),
            ("port", "integer", "The port it listens on; 0 for none"),
            ("domain", "string", "Its main domain"),
            ("domains", "array", "All its other domains, such as example.com/api"),
            ("health_path", "string", "An HTTP path the health check calls"),
            ("role", "string", "public, internal, worker or job"),
            ("command", "string", "Replaces the image's command"),
        ],
        required: &["app"],
    },
    Tool {
        name: "add_volume",
        description: "Add a volume to a component; it mounts on the next deploy.",
        endpoint: ("POST", "/api/components/{slug}/volumes"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            COMPONENT,
            ("name", "string", "Lowercase letters, digits and dashes"),
            ("mount_path", "string", "Where it mounts, such as /data"),
        ],
        required: &["app", "name", "mount_path"],
    },
    Tool {
        name: "list_deployments",
        description: "A component's deploys, newest first, a page at a time, with their ids for rollback.",
        endpoint: ("GET", "/api/apps/{slug}/deployments"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            COMPONENT,
            ("page", "integer", "From 1 (default)"),
            ("per_page", "integer", "1 to 100 (default 20)"),
        ],
        required: &["app"],
    },
    Tool {
        name: "list_backups",
        description: "A component's backup schedule and its last ten backups, newest first, with their ids.",
        endpoint: ("GET", "/api/apps/{slug}/backups"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[COMPONENT],
        required: &["app"],
    },
    Tool {
        name: "backup_now",
        description: "Back up a component now, to the bucket set in Settings; follow it with list_backups.",
        endpoint: ("POST", "/api/apps/{slug}/backups"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[COMPONENT],
        required: &["app"],
    },
    Tool {
        name: "restore_backup",
        description: "Put a backup back into its component, replacing its data; answers once done.",
        endpoint: ("POST", "/api/backups/{id}/restore"),
        write: true,
        reads_output: false,
        confirm: Some("restore_backup would replace the data of backup {id}'s component with that backup: everything written since is lost."),
        confirm_if: None,
        args: &[("id", "integer", "Backup id, from list_backups"), CONFIRM],
        required: &["id"],
    },
    Tool {
        name: "import_dump",
        description: "Load a database dump into a Postgres, MySQL, MariaDB or MongoDB component, inside its container, from an https URL or a file in the backup storage (plain SQL, pg_dump -Fc or mongodump --archive, gzipped or not). Runs in the background: follow it with get_import.",
        endpoint: ("POST", "/api/apps/{slug}/import"),
        write: true,
        reads_output: false,
        confirm: Some("import_dump would load the dump into {app}: a pg_dump custom-format dump replaces the tables it holds, a mongodump archive the collections it holds, and a SQL dump runs its statements on the data there now."),
        confirm_if: None,
        args: &[
            ("app", "string", "Database component slug"),
            ("url", "string", "An https URL on a public address"),
            ("key", "string", "Or a file's path in the backup storage"),
            CONFIRM,
        ],
        required: &["app"],
    },
    Tool {
        name: "get_import",
        description: "A dump import's status, error and log.",
        endpoint: ("GET", "/api/imports/{id}"),
        write: false,
        reads_output: true,
        confirm: None,
        confirm_if: None,
        args: &[("id", "integer", "Import id, as import_dump returned it")],
        required: &["id"],
    },
    Tool {
        name: "adopt_candidates",
        description: "The running PostgreSQL and Redis containers on a server that Roolify does not manage (Coolify's, say), with engine, version, volumes and networks. Needs an Admin token that reaches every project.",
        endpoint: ("GET", "/api/adopt-candidates"),
        write: false,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[("server", "integer", "A server's id; this server without it")],
        required: &[],
    },
    Tool {
        name: "adopt_database",
        description: "Adopt a running PostgreSQL or Redis container in place as a database component: nothing restarts, no data moves, it keeps its networks; credentials are read from its environment once and stored sealed. Deploys of it are refused until an Admin releases it.",
        endpoint: ("POST", "/api/adoptions"),
        write: true,
        reads_output: false,
        confirm: Some("adopt_database would bind a new database component of App {app} to the running container {container}. Nothing restarts. If Coolify created it, switch Coolify off rather than deleting the resource there: that deletes the container and its volume."),
        confirm_if: None,
        args: &[
            ("server", "integer", "A server's id; this server without it"),
            ("container", "string", "The container's name, from adopt_candidates"),
            ("app", "string", "The App it joins"),
            ("name", "string", "The component's name in the App; after the container without it"),
            CONFIRM,
        ],
        required: &["container", "app"],
    },
    Tool {
        name: "import_copy",
        description: "Copy the database in a container Roolify does not manage (Coolify's, named by its uuid) into a running, empty database component of the same engine on the same server, through a pipe between the two containers; the source is only read. Runs in the background: follow it with get_import. Needs an Admin token that reaches every project.",
        endpoint: ("POST", "/api/import-copies"),
        write: true,
        reads_output: false,
        confirm: Some("import_copy would load the data of container {source} into {target}: the tables, databases or collections it holds replace those of the same name in {target}. {source} is only read."),
        confirm_if: None,
        args: &[
            ("source", "string", "The source container's name"),
            ("target", "string", "The database component's slug; it must be empty"),
            ("replace", "boolean", "Copy into a component that holds data; it may be left partial if the copy stops early"),
            CONFIRM,
        ],
        required: &["source", "target"],
    },
    Tool {
        name: "coolify_leftovers",
        description: "List what Coolify leaves on this server or another: containers, the coolify network, /data/coolify, its SSH key (comment and fingerprint only) and its scheduled backups, each in_use, safe or by_hand, with warnings for databases Coolify backs up and Roolify does not. Removes nothing. A token passed here is used for this read only. Needs an Admin token that reaches every project.",
        endpoint: ("POST", "/api/coolify-leftovers"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("server", "integer", "The server to read, from list_servers; this server when left out"),
            ("url", "string", "Coolify's address, to list its scheduled backups"),
            ("token", "string", "Coolify's API token; without it its backups are unknown"),
        ],
        required: &[],
    },
    Tool {
        name: "import_plan",
        description: "Read Coolify, Dokploy, CapRover, Dokku or a repository's PaaS files and plan what Roolify would make: items to pick by key, and what is skipped and why, and for Coolify which databases are adoptable in place. Makes nothing. A credential passed here is used for this read only. Needs an Admin token that reaches every project.",
        endpoint: ("POST", "/api/import-plans"),
        write: true,
        reads_output: false,
        confirm: None,
        confirm_if: None,
        args: &[
            ("source", "string", "coolify, dokploy, caprover, dokku or repo"),
            ("url", "string", "The platform's address, or the repository's Git URL"),
            ("token", "string", "Coolify's API token or Dokploy's API key"),
            ("password", "string", "CapRover's panel password"),
            ("otp", "string", "CapRover's one-time code, when its two-factor is on"),
            ("server", "integer", "Dokku: the server to read. Coolify: the server its Apps run on, so their sslip.io names for it stay as domains. From list_servers; this server when left out"),
            ("branch", "string", "repo: the branch; main when left out"),
        ],
        required: &["source"],
    },
    Tool {
        name: "import_apply",
        description: "Make the picked items of a plan from import_plan, once. Each comes back made, already (an earlier import made it) or failed with the reason. Nothing deploys.",
        endpoint: ("POST", "/api/import-plans/{plan}/apply"),
        write: true,
        reads_output: false,
        confirm: Some("import_apply would make the items {keys} of plan {plan} as new Apps, components and databases (on server {server}, or this server), with new projects and environments where missing. Nothing deploys."),
        confirm_if: None,
        args: &[
            ("plan", "string", "The plan's id, from import_plan"),
            ("keys", "array", "The key of each item to make"),
            ("server", "integer", "Where the made components run, from list_servers; this server when left out"),
            ("apps", "object", "The App an item goes in, by its key, instead of the plan's app: one that exists, or a new one's name"),
            ("adopt", "array", "Keys from the plan's adoptable to adopt in place instead of making"),
            CONFIRM,
        ],
        required: &["plan", "keys"],
    },
];

/// Each tool's API call, `(method, path)`, so a test can hold them to the
/// OpenAPI spec.
#[must_use]
pub fn endpoints() -> Vec<(&'static str, &'static str)> {
    TOOLS.iter().map(|t| t.endpoint).collect()
}

impl Tool {
    /// The least role that may call it.
    fn min(&self) -> Role {
        if self.write || self.reads_output {
            Role::Developer
        } else {
            Role::Viewer
        }
    }
}

fn listing(t: &Tool) -> Value {
    let props: serde_json::Map<String, Value> = t
        .args
        .iter()
        .map(|(n, ty, d)| {
            let schema = match *ty {
                "array" => {
                    json!({"type": "array", "items": {"type": "string"}, "description": d})
                }
                "object" => {
                    json!({"type": "object", "additionalProperties": {"type": "string"}, "description": d})
                }
                _ => json!({"type": ty, "description": d}),
            };
            ((*n).to_string(), schema)
        })
        .collect();
    let (method, path) = t.endpoint;
    json!({
        "name": t.name,
        "description": format!("{} {method} {path}", t.description),
        "inputSchema": {"type": "object", "properties": props, "required": t.required},
        "annotations": {"readOnlyHint": !t.write, "destructiveHint": t.confirm.is_some()},
    })
}

/// What tool `t` would do with `args`, and how to make it do it.
fn unconfirmed(what: &str, args: &Value) -> String {
    // One pass over the template: a value is written out, never scanned,
    // so an argument holding `{app}` stays as typed.
    let mut out = String::with_capacity(what.len());
    let mut rest = what;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((name, tail)) = after.split_once('}') else {
            break;
        };
        out.push_str(before);
        match args.get(name) {
            Some(Value::String(s)) => out.push_str(s),
            Some(v) => out.push_str(&v.to_string()),
            None => out.push_str("(none)"),
        }
        rest = tail;
    }
    out.push_str(rest);
    format!("{out} Nothing was done. Call again with confirm: true to do it.")
}

/// Run tool `t` through its API endpoint.
async fn run(
    ctx: &AppContext,
    role: Role,
    owner: Option<i64>,
    t: &Tool,
    a: &Value,
) -> Result<Reply> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default();
    let b = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or_default();
    let id = || a.get("id").and_then(Value::as_i64).unwrap_or_default();
    // The create tools take the API's body as their arguments.
    let refused = |e: serde_json::Error| {
        Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": e.to_string()}),
        ))
    };
    match t.name {
        "list_apps" => api::apps_list(ctx).await,
        "list_components" => api::components(ctx, Some(s("app")).filter(|x| !x.is_empty())).await,
        "list_servers" => api::servers_list(ctx).await,
        "create_app" => match serde_json::from_value(a.clone()) {
            Ok(new) => api::new_app(ctx, new).await,
            Err(e) => refused(e),
        },
        "create_component" => match serde_json::from_value(a.clone()) {
            Ok(new) => api::new_component(ctx, role, new).await,
            Err(e) => refused(e),
        },
        "create_database" => match serde_json::from_value(a.clone()) {
            Ok(new) => api::new_database(ctx, new).await,
            Err(e) => refused(e),
        },
        "delete_component" => api::delete_component(ctx, role, s("app"), false).await,
        "deploy" => api::deploy(ctx, role, s("app"), b("all")).await,
        "rollback" => {
            let to = a.get("deployment").and_then(Value::as_i64);
            api::rollback(ctx, role, s("app"), to).await
        }
        "get_deployment" => api::deployment(ctx, id()).await,
        "cancel_deployment" => api::cancel_deployment(ctx, role, id()).await,
        "list_variables" => api::variables(ctx, s("app"), b("shared")).await,
        "set_variable" => {
            api::set_variable(ctx, role, s("app"), b("shared"), s("key"), s("value")).await
        }
        "delete_variable" => api::delete_variable(ctx, role, s("app"), b("shared"), s("key")).await,
        "set_domain" => api::set_domain(ctx, role, s("app"), s("domain")).await,
        "set_domains" => {
            let domains: Vec<String> = a
                .get("domains")
                .and_then(Value::as_array)
                .map(|d| {
                    d.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            api::set_domains(ctx, role, s("app"), &domains).await
        }
        "get_logs" => {
            let lines = a
                .get("lines")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok());
            api::runtime_logs(ctx, role, s("app"), lines).await
        }
        "start" | "stop" | "restart" => {
            let action = crate::runtime::Action::parse(t.name)
                .ok_or_else(|| Error::string("unknown action"))?;
            api::control(ctx, role, s("app"), action).await
        }
        "link_database" => {
            let link = api::Link {
                database: s("database").into(),
                variable: s("variable").into(),
                overwrite: b("overwrite"),
            };
            api::link(ctx, role, s("app"), b("shared"), link).await
        }
        "list_projects" => api::projects_list(ctx).await,
        "create_project" => match serde_json::from_value(a.clone()) {
            Ok(new) => api::new_project(ctx, new).await,
            Err(e) => refused(e),
        },
        "apply_compose" => match serde_json::from_value(a.clone()) {
            Ok(file) => api::apply(ctx, role, file).await,
            Err(e) => refused(e),
        },
        "create_environment" => api::new_environment(ctx, s("project"), s("name")).await,
        "get_component" => api::read_component(ctx, s("app")).await,
        "update_component" => {
            // The rest of the arguments are the API's body.
            let mut patch = a.clone();
            if let Some(p) = patch.as_object_mut() {
                p.remove("app");
            }
            match serde_json::from_value(patch) {
                Ok(p) => api::patch_component(ctx, role, s("app"), p).await,
                Err(e) => refused(e),
            }
        }
        "add_volume" => api::new_volume(ctx, role, s("app"), s("name"), s("mount_path")).await,
        "list_deployments" => {
            let n = |k: &str| a.get(k).and_then(Value::as_u64);
            api::deployments_list(ctx, s("app"), n("page"), n("per_page")).await
        }
        "list_backups" => api::backups(ctx, s("app")).await,
        "backup_now" => api::backup_now(ctx, role, s("app")).await,
        "restore_backup" => api::restore(ctx, role, id()).await,
        "import_dump" => api::import_dump(ctx, role, s("app"), s("url"), s("key")).await,
        "get_import" => api::read_import(ctx, role, id()).await,
        "adopt_candidates" => {
            api::adopt_candidates(ctx, role, a.get("server").and_then(Value::as_i64)).await
        }
        "adopt_database" => {
            let server = a.get("server").and_then(Value::as_i64);
            api::adopt_database(ctx, role, server, s("container"), s("app"), s("name")).await
        }
        "import_copy" => api::import_copy(ctx, role, s("source"), s("target"), b("replace")).await,
        "coolify_leftovers" => match serde_json::from_value(a.clone()) {
            Ok(q) => api::coolify_leftovers(ctx, role, q).await,
            Err(e) => refused(e),
        },
        "import_plan" => match serde_json::from_value(a.clone()) {
            Ok(p) => api::import_plan(ctx, role, owner.ok_or(Error::NotFound)?, p).await,
            Err(e) => refused(e),
        },
        "import_apply" => {
            let keys = a.get("keys").cloned().unwrap_or_else(|| json!([]));
            let apps = a.get("apps").cloned().unwrap_or_else(|| json!({}));
            let adopt = a.get("adopt").cloned().unwrap_or_else(|| json!([]));
            let body =
                json!({"keys": keys, "server": a.get("server"), "adopt": adopt, "apps": apps});
            match serde_json::from_value(body) {
                Ok(p) => {
                    let owner = owner.ok_or(Error::NotFound)?;
                    api::import_apply(ctx, role, owner, s("plan"), p).await
                }
                Err(e) => refused(e),
            }
        }
        other => Err(Error::string(&format!("tool {other} has no endpoint"))),
    }
}

/// Whether every target `args` names is within the token's projects.
async fn in_scope(ctx: &AppContext, tool: &Tool, args: &Value) -> Result<bool> {
    use crate::scope::Kind;
    let access = crate::scope::current();
    if access == crate::scope::Access::All {
        return Ok(true);
    }
    let by_id = if tool.name.contains("backup") {
        Kind::Backup
    } else if tool.name.contains("import") {
        Kind::Import
    } else {
        Kind::Deployment
    };
    let targets = [
        ("app", Kind::App),
        ("database", Kind::App),
        ("project", Kind::Project),
        ("deployment", Kind::Deployment),
        ("id", by_id),
    ];
    for (key, kind) in targets {
        let value = match args.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        let project = crate::scope::project_of(&ctx.db, kind, &value).await?;
        if project.is_some_and(|p| !access.allows(p)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A tool result: the API's JSON as text, or its error message.
fn text(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

async fn call(
    ctx: &AppContext,
    role: Role,
    owner: Option<i64>,
    params: &Value,
) -> std::result::Result<Value, Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(tool) = TOOLS.iter().find(|t| t.name == name) else {
        return Err(json!({"code": -32602, "message": format!("unknown tool: {name}")}));
    };
    if role < tool.min() {
        return Ok(text(READ_ONLY.into(), true));
    }
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(missing) = tool.required.iter().find(|k| args.get(**k).is_none()) {
        return Ok(text(format!("missing argument: {missing}"), true));
    }
    let typed = |v: &Value, ty: &str| match ty {
        "integer" => v.is_i64(),
        "boolean" => v.is_boolean(),
        "array" => v
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "object" => v
            .as_object()
            .is_some_and(|o| o.values().all(Value::is_string)),
        _ => v.is_string(),
    };
    if let Some((name, ty, _)) = tool
        .args
        .iter()
        .find(|(n, ty, _)| args.get(*n).is_some_and(|v| !typed(v, ty)))
    {
        return Err(json!({"code": -32602, "message": format!("{name}: expected {ty}")}));
    }
    // A tool names its targets in its arguments, not a path: each must be
    // in the token's projects, as `api::authorized` checks a path.
    if !in_scope(ctx, tool, &args).await.unwrap_or(false) {
        return Ok(text("not found".into(), true));
    }
    let needed = tool
        .confirm_if
        .is_none_or(|flag| args.get(flag) == Some(&Value::Bool(true)));
    if let (Some(what), true) = (tool.confirm, needed) {
        if args.get("confirm") != Some(&Value::Bool(true)) {
            return Ok(text(unconfirmed(what, &args), true));
        }
    }
    // An endpoint that fails with an error rather than a status still
    // answers as tool text, inside the JSON-RPC envelope.
    let (status, body) = api::answer(run(ctx, role, owner, tool, &args).await);
    if tool.write && status.is_success() {
        super::audit::action(format!("mcp {}", tool.name));
        let on = ["app", "slug", "id", "deployment", "project", "name"]
            .iter()
            .find_map(|k| match args.get(*k) {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            });
        super::audit::target(on.unwrap_or_default());
    }
    Ok(if status.is_success() {
        text(body.to_string(), false)
    } else {
        let msg = body["error"]
            .as_str()
            .map_or_else(|| body.to_string(), str::to_string);
        text(msg, true)
    })
}

fn answer(id: &Value, outcome: std::result::Result<Value, Value>) -> Response {
    let body = match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    };
    Json(body).into_response()
}

/// A browser page from another site: its `Origin` names a host other than
/// the one it calls. Tools without a browser send no `Origin`.
fn foreign_origin(headers: &HeaderMap) -> bool {
    let header = |h| headers.get(h).and_then(|v| v.to_str().ok());
    let Some(origin) = header(axum::http::header::ORIGIN) else {
        return false;
    };
    let origin_host = origin.split_once("://").map(|(_, rest)| rest);
    origin_host != header(axum::http::header::HOST)
}

pub async fn rpc(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    body: String,
) -> Result<Response> {
    if foreign_origin(&headers) {
        return Ok((StatusCode::FORBIDDEN, "origin not allowed").into_response());
    }
    let role = match api::authorized(&ctx, &headers, false).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    let Ok(msg) = serde_json::from_str::<Value>(&body) else {
        return Ok(answer(
            &Value::Null,
            Err(json!({"code": -32700, "message": "parse error"})),
        ));
    };
    if msg.is_array() {
        return Ok(answer(
            &Value::Null,
            Err(
                json!({"code": -32600, "message": "batches are not supported; send one message per request"}),
            ),
        ));
    }
    let Some(id) = msg.get("id") else {
        // A notification: nothing to answer.
        return Ok(StatusCode::ACCEPTED.into_response());
    };
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        if msg.get("result").is_some() || msg.get("error").is_some() {
            // A response to a request this server never sends.
            return Ok(StatusCode::ACCEPTED.into_response());
        }
        return Ok(answer(
            id,
            Err(json!({"code": -32600, "message": "invalid request: no method"})),
        ));
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let outcome = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = VERSIONS
                .into_iter()
                .find(|v| Some(*v) == asked)
                .unwrap_or(VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "roolify", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Roolify deploys containers on its own host and on servers it manages. An App groups components; each component runs on a server of its own choosing, and only those on the same server share the App's private network. Create components from an image or a Git repository and databases, deploy, roll back or cancel, read a deploy's status and logs and what a component prints, start, stop or restart it, set variables and domains, link a database's URL into a variable without reading it, back up and restore, import a database dump, import Apps from another platform (import_plan, then import_apply), delete. Tools that destroy, interrupt or make many things at once (delete_component, delete_variable, rollback, restore_backup, import_dump, import_apply, stop, and link_database with overwrite) only say what they would do until called again with confirm: true; ask the user before confirming.",
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tools: Vec<Value> = TOOLS
                .iter()
                .filter(|t| role >= t.min())
                .map(listing)
                .collect();
            Ok(json!({"tools": tools}))
        }
        "tools/call" => {
            let owner = api::token_owner(&ctx, &headers).await.ok().flatten();
            call(&ctx, role, owner, &params).await
        }
        other => Err(json!({"code": -32601, "message": format!("method not found: {other}")})),
    };
    Ok(answer(id, outcome))
}
