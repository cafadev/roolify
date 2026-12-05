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

/// Protocol versions this server speaks; the first is offered when the
/// client asks for one it does not know.
const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

struct Tool {
    name: &'static str,
    description: &'static str,
    /// Whether it changes anything; a viewer token never sees these.
    write: bool,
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
        args: &[],
        required: &[],
    },
    Tool {
        name: "list_components",
        description: "List components with their App, role, image, domain and port. GET /api/components",
        write: false,
        args: &[("app", "string", "Only the components of this App slug")],
        required: &[],
    },
    Tool {
        name: "deploy",
        description: "Queue a deploy of a component, or of every component of an App. POST /api/apps/{app}/deploy",
        write: true,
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
        args: &[("id", "integer", "Deployment id, as deploy returned it")],
        required: &["id"],
    },
    Tool {
        name: "list_variables",
        description: "Variable names of a component or an App; values are never returned. GET /api/apps/{app}/variables",
        write: false,
        args: &[APP, SHARED],
        required: &["app"],
    },
    Tool {
        name: "set_variable",
        description: "Set a variable; it applies on the next deploy. PUT /api/apps/{app}/variables",
        write: true,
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
        args: &[APP, ("key", "string", "The variable name"), SHARED],
        required: &["app", "key"],
    },
    Tool {
        name: "set_domain",
        description: "Serve a component on a domain now; an empty domain removes it. PUT /api/apps/{app}/domain",
        write: true,
        args: &[
            ("app", "string", "Component slug"),
            ("domain", "string", "Like app.example.com, or empty"),
        ],
        required: &["app", "domain"],
    },
];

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
async fn run(ctx: &AppContext, t: &Tool, a: &Value) -> Result<Reply> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default();
    let b = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or_default();
    match t.name {
        "list_apps" => api::apps_list(ctx).await,
        "list_components" => api::components(ctx, Some(s("app")).filter(|x| !x.is_empty())).await,
        "deploy" => api::deploy(ctx, s("app"), b("all")).await,
        "get_deployment" => {
            let id = a.get("id").and_then(Value::as_i64).unwrap_or_default();
            api::deployment(ctx, id).await
        }
        "list_variables" => api::variables(ctx, s("app"), b("shared")).await,
        "set_variable" => api::set_variable(ctx, s("app"), b("shared"), s("key"), s("value")).await,
        "delete_variable" => api::delete_variable(ctx, s("app"), b("shared"), s("key")).await,
        "set_domain" => api::set_domain(ctx, s("app"), s("domain")).await,
        other => Err(Error::string(&format!("tool {other} has no endpoint"))),
    }
}

/// A tool result: the API's JSON as text, or its error message.
fn text(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

async fn call(
    ctx: &AppContext,
    can_write: bool,
    params: &Value,
) -> Result<std::result::Result<Value, Value>> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(tool) = TOOLS.iter().find(|t| t.name == name) else {
        return Ok(Err(
            json!({"code": -32602, "message": format!("unknown tool: {name}")}),
        ));
    };
    if tool.write && !can_write {
        return Ok(Ok(text(READ_ONLY.into(), true)));
    }
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(missing) = tool.required.iter().find(|k| args.get(**k).is_none()) {
        return Ok(Ok(text(format!("missing argument: {missing}"), true)));
    }
    let (status, body) = run(ctx, tool, &args).await?;
    Ok(Ok(if status.is_success() {
        text(body.to_string(), false)
    } else {
        let msg = body["error"]
            .as_str()
            .map_or_else(|| body.to_string(), str::to_string);
        text(msg, true)
    }))
}

fn answer(id: &Value, outcome: std::result::Result<Value, Value>) -> Response {
    let body = match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    };
    Json(body).into_response()
}

pub async fn rpc(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    body: String,
) -> Result<Response> {
    let token = match api::authorized(&ctx, &headers, false).await {
        Ok(t) => t,
        Err(r) => return Ok(r),
    };
    let Ok(msg) = serde_json::from_str::<Value>(&body) else {
        return Ok(answer(
            &Value::Null,
            Err(json!({"code": -32700, "message": "parse error"})),
        ));
    };
    let (Some(method), Some(id)) = (msg.get("method").and_then(Value::as_str), msg.get("id"))
    else {
        // A notification or a response: nothing to answer.
        return Ok(StatusCode::ACCEPTED.into_response());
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
                "instructions": "Roolify deploys containers on one server. An App groups components; deploy, read status and logs, set variables and domains.",
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tools: Vec<Value> = TOOLS
                .iter()
                .filter(|t| token.can_write() || !t.write)
                .map(listing)
                .collect();
            Ok(json!({"tools": tools}))
        }
        "tools/call" => call(&ctx, token.can_write(), &params).await?,
        other => Err(json!({"code": -32601, "message": format!("method not found: {other}")})),
    };
    Ok(answer(id, outcome))
}
