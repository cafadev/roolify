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
    /// Whether it changes anything; a viewer token never sees these.
    write: bool,
    /// Whether it reads what an App prints; a viewer token never sees these either.
    reads_output: bool,
    /// `(argument, JSON type, description)`.
    args: &'static [(&'static str, &'static str, &'static str)],
    required: &'static [&'static str],
}

const APP: (&str, &str, &str) = (
    "app",
    "string",
    "Component slug, or App slug (the App's variables / all its components)",
);
const SHARED: (&str, &str, &str) = (
    "shared",
    "boolean",
    "true for the App's variables, shared by all its components",
);

const TOOLS: &[Tool] = &[
    Tool {
        name: "list_apps",
        description: "List components: slug, kind, domain, current deployment. GET /api/apps",
        write: false,
        reads_output: false,
        args: &[],
        required: &[],
    },
    Tool {
        name: "list_components",
        description: "List components with their App, role, image, domain and port. GET /api/components",
        write: false,
        reads_output: false,
        args: &[("app", "string", "Only the components of this App slug")],
        required: &[],
    },
    Tool {
        name: "deploy",
        description: "Queue a deploy of a component, or of every component of an App. POST /api/apps/{app}/deploy",
        write: true,
        reads_output: false,
        args: &[
            APP,
            ("all", "boolean", "Deploy every component of the component's App"),
        ],
        required: &["app"],
    },
    Tool {
        name: "get_deployment",
        description: "A deployment's status, error and log lines. GET /api/deployments/{id}",
        write: false,
        reads_output: false,
        args: &[("id", "integer", "Deployment id, as deploy returned it")],
        required: &["id"],
    },
    Tool {
        name: "cancel_deployment",
        description: "Cancel a queued deploy, or stop one still cloning or building. POST /api/deployments/{id}/cancel",
        write: true,
        reads_output: false,
        args: &[("id", "integer", "Deployment id, as deploy returned it")],
        required: &["id"],
    },
    Tool {
        name: "list_variables",
        description: "Variable names of a component or an App; values are never returned. GET /api/apps/{app}/variables",
        write: false,
        reads_output: false,
        args: &[APP, SHARED],
        required: &["app"],
    },
    Tool {
        name: "set_variable",
        description: "Set a variable; it applies on the next deploy. PUT /api/apps/{app}/variables",
        write: true,
        reads_output: false,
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
        description: "Remove a variable; it applies on the next deploy. DELETE /api/apps/{app}/variables/{key}",
        write: true,
        reads_output: false,
        args: &[APP, ("key", "string", "The variable name"), SHARED],
        required: &["app", "key"],
    },
    Tool {
        name: "set_domain",
        description: "Serve a component on a domain now; an empty domain removes it. PUT /api/apps/{app}/domain",
        write: true,
        reads_output: false,
        args: &[
            ("app", "string", "Component slug"),
            ("domain", "string", "Like app.example.com, or empty"),
        ],
        required: &["app", "domain"],
    },
    Tool {
        name: "get_logs",
        description: "The last lines a component's running containers printed, oldest first. GET /api/apps/{app}/logs",
        write: false,
        reads_output: true,
        args: &[
            ("app", "string", "Component slug"),
            ("lines", "integer", "How many lines, 1 to 1000 (default 200)"),
        ],
        required: &["app"],
    },
    Tool {
        name: "start",
        description: "Start a stopped component's containers, without a deploy. POST /api/apps/{app}/start",
        write: true,
        reads_output: false,
        args: &[("app", "string", "Component slug")],
        required: &["app"],
    },
    Tool {
        name: "stop",
        description: "Stop a component's containers; they stay stopped until started or deployed. POST /api/apps/{app}/stop",
        write: true,
        reads_output: false,
        args: &[("app", "string", "Component slug")],
        required: &["app"],
    },
    Tool {
        name: "restart",
        description: "Restart a component's containers, without a rebuild or deploy. POST /api/apps/{app}/restart",
        write: true,
        reads_output: false,
        args: &[("app", "string", "Component slug")],
        required: &["app"],
    },
    Tool {
        name: "import_dump",
        description: "Load a database dump into a Postgres, MySQL, MariaDB or MongoDB component, inside its container, from an https URL or a file in the backup storage (plain SQL, pg_dump -Fc or mongodump --archive, gzipped or not). Without confirm: true it only says what it would do. Runs in the background: read it with get_import. POST /api/apps/{app}/import",
        write: true,
        reads_output: false,
        args: &[
            ("app", "string", "Database component slug"),
            ("url", "string", "An https URL on a public address"),
            ("key", "string", "Or a file's path in the backup storage"),
            ("confirm", "boolean", "true to load it; the dump can replace tables or collections"),
        ],
        required: &["app"],
    },
    Tool {
        name: "get_import",
        description: "A dump import's status, error and log. GET /api/imports/{id}",
        write: false,
        reads_output: true,
        args: &[("id", "integer", "Import id, as import_dump returned it")],
        required: &["id"],
    },
];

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
        .map(|(n, ty, d)| ((*n).to_string(), json!({"type": ty, "description": d})))
        .collect();
    json!({
        "name": t.name,
        "description": t.description,
        "inputSchema": {"type": "object", "properties": props, "required": t.required},
        "annotations": {"readOnlyHint": !t.write},
    })
}

/// Run tool `t` through its API endpoint.
async fn run(ctx: &AppContext, role: Role, t: &Tool, a: &Value) -> Result<Reply> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default();
    let b = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or_default();
    match t.name {
        "list_apps" => api::apps_list(ctx).await,
        "list_components" => api::components(ctx, Some(s("app")).filter(|x| !x.is_empty())).await,
        "deploy" => api::deploy(ctx, role, s("app"), b("all")).await,
        "get_deployment" => {
            let id = a.get("id").and_then(Value::as_i64).unwrap_or_default();
            api::deployment(ctx, id).await
        }
        "cancel_deployment" => {
            let id = a.get("id").and_then(Value::as_i64).unwrap_or_default();
            api::cancel_deployment(ctx, role, id).await
        }
        "list_variables" => api::variables(ctx, s("app"), b("shared")).await,
        "set_variable" => {
            api::set_variable(ctx, role, s("app"), b("shared"), s("key"), s("value")).await
        }
        "delete_variable" => api::delete_variable(ctx, role, s("app"), b("shared"), s("key")).await,
        "set_domain" => api::set_domain(ctx, role, s("app"), s("domain")).await,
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
        "import_dump" => {
            api::import_dump(ctx, role, s("app"), s("url"), s("key"), b("confirm")).await
        }
        "get_import" => {
            let id = a.get("id").and_then(Value::as_i64).unwrap_or_default();
            api::read_import(ctx, role, id).await
        }
        other => Err(Error::string(&format!("tool {other} has no endpoint"))),
    }
}

/// A tool result: the API's JSON as text, or its error message.
fn text(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

async fn call(ctx: &AppContext, role: Role, params: &Value) -> std::result::Result<Value, Value> {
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
        _ => v.is_string(),
    };
    if let Some((name, ty, _)) = tool
        .args
        .iter()
        .find(|(n, ty, _)| args.get(*n).is_some_and(|v| !typed(v, ty)))
    {
        return Err(json!({"code": -32602, "message": format!("{name}: expected {ty}")}));
    }
    // An endpoint that fails with an error rather than a status still
    // answers as tool text, inside the JSON-RPC envelope.
    let (status, body) = api::answer(run(ctx, role, tool, &args).await);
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
                "instructions": "Roolify deploys containers on one server. An App groups components; deploy, read status and logs, read what a component prints and start, stop or restart it, set variables and domains, import a database dump.",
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
        "tools/call" => call(&ctx, role, &params).await,
        other => Err(json!({"code": -32601, "message": format!("method not found: {other}")})),
    };
    Ok(answer(id, outcome))
}
