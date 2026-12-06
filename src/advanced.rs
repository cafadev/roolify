//! A component's advanced settings, written in Compose syntax: entrypoint,
//! user, healthcheck, start order, published ports and the container
//! options a shared server can afford. One parser serves the template
//! converter and the Settings form, so both follow the same rule: what
//! cannot reach the server is accepted, what can is refused with a reason.

use serde_yaml_ng::{Mapping, Value};

/// Capabilities that do not give a container control of the server.
pub const SAFE_CAPS: [&str; 12] = [
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "SETUID",
    "SETGID",
    "KILL",
    "NET_BIND_SERVICE",
    "NET_RAW",
    "SYS_PTRACE",
    "SYS_NICE",
    "IPC_LOCK",
    "SYS_RESOURCE",
];

/// Host files a container may read.
const HOST_FILES: [&str; 3] = ["/etc/localtime", "/etc/timezone", "/dev/urandom"];

/// Host folders that belong to the server, never to an app.
const SYSTEM_PATHS: [&str; 10] = [
    "/var", "/run", "/proc", "/sys", "/dev", "/etc", "/lib", "/usr", "/boot", "/root",
];

/// Keys the component holds in fields of its own.
const OWN_FIELDS: [&str; 3] = ["image", "environment", "command"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    /// Docker's form: `CMD` or `CMD-SHELL` first.
    pub test: Vec<String>,
    pub interval_secs: u64,
    pub timeout_secs: u64,
    pub retries: u32,
    pub start_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortMap {
    pub host: u16,
    pub container: u16,
    pub udp: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Advanced {
    pub entrypoint: Option<Vec<String>>,
    pub user: Option<String>,
    pub working_dir: Option<String>,
    pub healthcheck: Option<Health>,
    /// Components of the same App this one starts after.
    pub depends_on: Vec<String>,
    pub ports: Vec<PortMap>,
    /// Extra names on the App network.
    pub aliases: Vec<String>,
    /// `source:target:ro` binds of the allowed host files.
    pub host_files: Vec<String>,
    /// `(name, soft, hard)`.
    pub ulimits: Vec<(String, i64, i64)>,
    pub shm_size: Option<i64>,
    pub init: Option<bool>,
    pub read_only: Option<bool>,
    pub tmpfs: Vec<String>,
    pub sysctls: Vec<(String, String)>,
    pub mem_limit: Option<i64>,
    /// Billionths of a CPU, Docker's unit for `cpus`.
    pub nano_cpus: Option<i64>,
    pub pids_limit: Option<i64>,
    pub stop_signal: Option<String>,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub security_opt: Vec<String>,
    pub extra_hosts: Vec<String>,
    /// Keys Roolify does not apply, for the install page to list.
    pub ignored: Vec<String>,
}

/// Why a Developer's `ports` are refused: a host port skips Caddy, its
/// basic auth and every check, so only an Admin publishes one.
pub const PORTS_ADMIN_ONLY: &str = "Only an Admin can publish host ports (ports).";

/// Whether advanced settings publish a host port.
#[must_use]
pub fn publishes_ports(yaml: &str) -> bool {
    parse(yaml).is_ok_and(|a| !a.ports.is_empty())
}

/// Parse settings typed in the panel.
///
/// # Errors
/// The reason, worded for the person reading the form.
pub fn parse(yaml: &str) -> Result<Advanced, String> {
    if yaml.trim().is_empty() {
        return Ok(Advanced::default());
    }
    match serde_yaml_ng::from_str::<Value>(yaml) {
        Ok(Value::Mapping(m)) => from_service(&m),
        Ok(Value::Null) => Ok(Advanced::default()),
        Ok(_) => Err("Write one setting per line, as key: value.".into()),
        Err(e) => Err(format!("This is not valid YAML: {e}")),
    }
}

/// Read a Compose service. Named volumes are left to the caller; only
/// host paths are judged here.
///
/// # Errors
/// The reason the service cannot run on a shared server.
pub fn from_service(svc: &Mapping) -> Result<Advanced, String> {
    let mut a = Advanced::default();
    for (k, v) in svc {
        let Some(k) = k.as_str() else { continue };
        match k {
            k if OWN_FIELDS.contains(&k) => {}
            "volumes" => host_volumes(v, &mut a)?,
            "privileged" if v.as_bool() == Some(true) => return Err("Runs privileged.".into()),
            "network_mode" => {
                return Err(if text(v).is_some_and(|m| m.starts_with("host")) {
                    "Uses the host network.".into()
                } else {
                    "Uses another container's network.".into()
                })
            }
            "pid" | "ipc" if text(v).as_deref() == Some("host") => {
                return Err(format!("Shares the server's {k} namespace."))
            }
            "devices" => return Err("Needs devices of the server.".into()),
            "volumes_from" => return Err("Shares volumes with another service.".into()),
            "cap_add" => {
                for cap in strings(v) {
                    let cap = cap.to_uppercase();
                    let cap = cap.trim_start_matches("CAP_").to_string();
                    if !SAFE_CAPS.contains(&cap.as_str()) {
                        return Err(format!("Asks for capability {cap}."));
                    }
                    a.cap_add.push(cap);
                }
            }
            "cap_drop" => a.cap_drop = strings(v),
            "security_opt" => {
                for opt in strings(v) {
                    if opt.contains("unconfined") {
                        return Err("Turns off the kernel's security profile.".into());
                    }
                    if opt.starts_with("no-new-privileges") {
                        a.security_opt.push(opt);
                    } else {
                        a.ignored.push(format!("security_opt {opt}"));
                    }
                }
            }
            "healthcheck" => a.healthcheck = health(v)?,
            "depends_on" => {
                a.depends_on = match v {
                    Value::Mapping(m) => m.keys().filter_map(text).collect(),
                    _ => strings(v),
                }
            }
            "ports" => ports(v, &mut a),
            "container_name" | "hostname" => a.aliases.extend(text(v)),
            "entrypoint" => a.entrypoint = Some(argv(v)?),
            "user" => a.user = text(v),
            "working_dir" => a.working_dir = text(v),
            "ulimits" => a.ulimits = ulimits(v)?,
            "shm_size" => a.shm_size = Some(size_of(k, v)?),
            "mem_limit" => a.mem_limit = Some(size_of(k, v)?),
            "cpus" => {
                a.nano_cpus = Some(
                    text(v)
                        .map(|s| crate::vars::interpolate(&s, &std::collections::BTreeMap::new()))
                        .as_deref()
                        .and_then(nano_cpus)
                        .ok_or("cpus is a number of cores such as 0.5.")?,
                );
            }
            "init" => a.init = v.as_bool(),
            "read_only" => a.read_only = v.as_bool(),
            "tmpfs" => a.tmpfs = strings(v),
            "sysctls" => a.sysctls = sysctls(v)?,
            "pids_limit" => a.pids_limit = v.as_i64(),
            "stop_signal" => a.stop_signal = text(v),
            "extra_hosts" => {
                a.extra_hosts = match v {
                    Value::Mapping(m) => m
                        .iter()
                        .filter_map(|(h, ip)| Some(format!("{}:{}", text(h)?, text(ip)?)))
                        .collect(),
                    _ => strings(v),
                }
            }
            "privileged" => {}
            other => a.ignored.push(other.into()),
        }
    }
    Ok(a)
}

/// Service keys a Compose file may use as typed besides the ones
/// [`from_service`] reads: none reaches the server.
const PLAIN_COMPOSE_KEYS: [&str; 13] = [
    "restart",
    "labels",
    "expose",
    "networks",
    "stdin_open",
    "tty",
    "platform",
    "pull_policy",
    "stop_grace_period",
    "profiles",
    "links",
    "env_file",
    "build",
];

/// Keys whose values may hold `${VAR}`: they cannot reach the server
/// whatever the variable holds.
const INTERPOLATED_KEYS: [&str; 6] = [
    "image",
    "environment",
    "command",
    "entrypoint",
    "healthcheck",
    "labels",
];

/// A path inside the app's own folder: relative, without `..` or `~`.
fn own_path(p: &str) -> bool {
    !p.starts_with('/') && !p.starts_with('~') && !p.split(['/', '\\']).any(|c| c == "..")
}

/// Whether a YAML tag appears anywhere: Compose reads `!x value` as the
/// plain value, while every check here would skip it.
fn has_tag(v: &Value) -> bool {
    match v {
        Value::Tagged(_) => true,
        Value::Sequence(items) => items.iter().any(has_tag),
        Value::Mapping(m) => m.iter().any(|(k, v)| has_tag(k) || has_tag(v)),
        _ => false,
    }
}

fn scalar(v: &Value) -> bool {
    matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

/// Keys whose value Compose takes as a string or a list of strings; any
/// other shape is refused rather than skipped.
const STRING_KEYS: [&str; 10] = [
    "cap_add",
    "cap_drop",
    "security_opt",
    "tmpfs",
    "network_mode",
    "pid",
    "ipc",
    "user",
    "working_dir",
    "dns",
];

fn has_var(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('$'),
        Value::Sequence(items) => items.iter().any(has_var),
        Value::Mapping(m) => m.iter().any(|(k, v)| has_var(k) || has_var(v)),
        Value::Tagged(t) => has_var(&t.value),
        _ => false,
    }
}

/// Every bind source must be an allowed host file or a path in the app's
/// folder; named volumes pass.
fn own_binds(v: &Value) -> Result<(), String> {
    let Value::Sequence(entries) = v else {
        return Err("volumes must be a list.".into());
    };
    for entry in entries {
        let (source, read_only) = match entry {
            Value::Mapping(m) => {
                let raw = |k: &str| m.get(Value::String(k.into()));
                if ["type", "source"]
                    .iter()
                    .any(|k| raw(k).is_some_and(|v| !scalar(v)))
                {
                    return Err("A volume's type and source must be plain text.".into());
                }
                let get = |k: &str| raw(k).and_then(text);
                if get("type").is_some_and(|t| t != "bind" && t != "volume") {
                    return Err(format!("Mounts {}.", get("type").unwrap_or_default()));
                }
                match raw("volume") {
                    None => {}
                    Some(Value::Mapping(opts)) => {
                        if let Some(sub) = opts.get(Value::String("subpath".into())) {
                            if !scalar(sub) || !text(sub).is_some_and(|p| own_path(&p)) {
                                return Err("A volume's subpath must stay inside it.".into());
                            }
                        }
                    }
                    Some(_) => return Err("A volume's options must be a mapping.".into()),
                }
                (
                    get("source").unwrap_or_default(),
                    raw("read_only").and_then(Value::as_bool) == Some(true),
                )
            }
            other => {
                let Some(s) = text(other) else {
                    return Err("Each volume must be text or a mapping.".into());
                };
                let mut parts = s.splitn(3, ':');
                let source = parts.next().unwrap_or_default().to_string();
                if parts.next().is_none() {
                    continue;
                }
                let ro = parts
                    .next()
                    .is_some_and(|o| o.split(',').any(|o| o == "ro"));
                (source, ro)
            }
        };
        let named = !source.is_empty()
            && !source.contains('/')
            && !source.starts_with('.')
            && !source.starts_with('~');
        let path = source.trim_end_matches('/');
        if HOST_FILES.contains(&path) {
            if !read_only {
                return Err(format!("Mounts {path} writable; add :ro."));
            }
        } else if !(named || (!source.is_empty() && own_path(&source))) {
            return Err(format!("Needs {source} from the server."));
        }
    }
    Ok(())
}

/// A service's networks: its own ones by name, never Roolify's shared
/// network, and no fixed addresses or extra names to answer for others.
fn own_networks(v: &Value) -> Result<(), String> {
    let names: Vec<(String, Option<&Value>)> = match v {
        Value::Sequence(items) => items
            .iter()
            .map(|n| text(n).filter(|_| scalar(n)).map(|n| (n, None)))
            .collect::<Option<_>>()
            .ok_or("networks must list names.")?,
        Value::Mapping(m) => m
            .iter()
            .map(|(n, o)| text(n).filter(|_| scalar(n)).map(|n| (n, Some(o))))
            .collect::<Option<_>>()
            .ok_or("networks must list names.")?,
        _ => return Err("networks must list names.".into()),
    };
    for (name, opts) in names {
        if name == crate::deploy::NETWORK {
            return Err(format!(
                "Joins {name}; Roolify adds the routed service to it."
            ));
        }
        match opts {
            None | Some(Value::Null) => {}
            Some(Value::Mapping(o)) => {
                for key in ["aliases", "ipv4_address", "ipv6_address", "link_local_ips"] {
                    if o.contains_key(Value::String(key.into())) {
                        return Err(format!("Sets {key} on {name}."));
                    }
                }
            }
            Some(_) => return Err(format!("{name}'s settings must be a mapping.")),
        }
    }
    Ok(())
}

fn screen_service(svc: &Mapping) -> Result<(), String> {
    for key in STRING_KEYS {
        if let Some(v) = svc.get(Value::String(key.into())) {
            let ok = scalar(v)
                || v.as_sequence()
                    .is_some_and(|items| items.iter().all(scalar));
            if !ok {
                return Err(format!("{key} must be text or a list of text."));
            }
        }
    }
    let a = from_service(svc)?;
    if !a.ports.is_empty() {
        return Err(PORTS_ADMIN_ONLY.into());
    }
    for (k, v) in svc {
        let key = k.as_str().unwrap_or_default();
        if key == "privileged" && v.as_bool() != Some(false) {
            return Err("Runs privileged.".into());
        }
        if has_var(v) && !INTERPOLATED_KEYS.contains(&key) {
            return Err(format!(
                "{key} takes a ${{variable}}; write the value itself."
            ));
        }
    }
    if let Some(key) = a
        .ignored
        .iter()
        .find(|k| !PLAIN_COMPOSE_KEYS.contains(&k.as_str()))
    {
        return Err(format!("Uses {key}, which only an admin may run."));
    }
    let get = |k: &str| svc.get(Value::String(k.into()));
    if let Some(v) = get("volumes") {
        own_binds(v)?;
    }
    if let Some(v) = get("networks") {
        own_networks(v)?;
    }
    if let Some(f) = get("env_file") {
        let entries = match f {
            Value::Sequence(items) => items.iter().collect(),
            other => vec![other],
        };
        for e in entries {
            // Short form `path`, or long form `{path: ..., required: ...}`.
            let path = match e {
                Value::Mapping(m) => m.get(Value::String("path".into())).and_then(|p| {
                    if scalar(p) {
                        text(p)
                    } else {
                        None
                    }
                }),
                other if scalar(other) => text(other),
                _ => None,
            };
            match path {
                Some(p) if own_path(&p) => {}
                Some(p) => return Err(format!("Reads {p} from the server.")),
                None => return Err("env_file must name files in the app's folder.".into()),
            }
        }
    }
    match get("build") {
        None => {}
        Some(Value::Mapping(b)) => {
            for (k, v) in b {
                let k = k.as_str().unwrap_or_default();
                if !["context", "dockerfile", "args", "target"].contains(&k) {
                    return Err(format!("Builds with {k}, which only an admin may run."));
                }
                if k == "args" {
                    continue;
                }
                // context, dockerfile and target: plain text inside the folder.
                if !scalar(v) || !text(v).is_some_and(|p| own_path(&p)) {
                    return Err(format!("Builds with a {k} outside the app's folder."));
                }
            }
        }
        Some(v) if !scalar(v) || !text(v).is_some_and(|p| own_path(&p)) => {
            return Err("Builds from outside the app's folder.".into());
        }
        Some(_) => {}
    }
    Ok(())
}

/// Screen a Compose file a non-admin wants run as written: every service
/// passes [`from_service`], may only add keys that stay inside its
/// containers, binds only the app's own folder, and top-level volumes and
/// networks are plain named ones. Admins skip this: they are root anyway.
///
/// # Errors
/// The first service or key that could reach the server, and why.
pub fn screen_compose(yaml: &str) -> Result<(), String> {
    let mut doc: Value =
        serde_yaml_ng::from_str(yaml).map_err(|e| format!("Not valid YAML: {e}"))?;
    // Fail closed: a check that cannot read a value must not skip it.
    if has_tag(&doc) {
        return Err("YAML tags such as !override are for admins only.".into());
    }
    // Compose applies `<<:` merges, so judge what Compose will see.
    doc.apply_merge()
        .map_err(|e| format!("Not valid YAML: {e}"))?;
    let Value::Mapping(top) = doc else {
        return Err("The file needs a services: section.".into());
    };
    for (k, v) in &top {
        let key = k.as_str().unwrap_or_default();
        match key {
            "services" => {
                for (name, svc) in v.as_mapping().into_iter().flatten() {
                    let name = name.as_str().unwrap_or_default();
                    let Value::Mapping(svc) = svc else {
                        return Err(format!("{name}: not a service."));
                    };
                    screen_service(svc).map_err(|e| format!("{name}: {e}"))?;
                }
            }
            "volumes" | "networks" => {
                for (name, def) in v.as_mapping().into_iter().flatten() {
                    let name = name.as_str().unwrap_or_default();
                    let plain = match def {
                        Value::Null => true,
                        Value::Mapping(m) => m.keys().all(|k| k.as_str() == Some("labels")),
                        _ => false,
                    };
                    if !plain {
                        return Err(format!(
                            "{name}: only an admin may set a driver, a name or external."
                        ));
                    }
                }
            }
            "name" | "version" => {}
            k if k.starts_with("x-") => {}
            other => return Err(format!("{other}: only an admin may use it.")),
        }
    }
    Ok(())
}

/// Bytes in `256m`, `1gb`, `1G` or `512000`.
#[must_use]
pub fn sizes(s: &str) -> Option<i64> {
    let s = s.trim().to_ascii_lowercase();
    let s = s.strip_suffix('b').unwrap_or(&s);
    let (num, mult) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 1i64 << 10),
        'm' => (&s[..s.len() - 1], 1 << 20),
        'g' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    let n: f64 = num.trim().parse().ok()?;
    #[allow(clippy::cast_precision_loss)]
    let bytes = n * mult as f64;
    // `as` would turn inf or 1e300g into i64::MAX bytes.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    (n >= 0.0 && bytes.is_finite() && bytes < i64::MAX as f64).then_some(bytes as i64)
}

/// Billionths of a CPU in a number of cores such as `0.5` or `2`; above
/// zero, at most 1024.
#[must_use]
pub fn nano_cpus(s: &str) -> Option<i64> {
    let n: f64 = s.trim().parse().ok()?;
    #[allow(clippy::cast_possible_truncation)]
    (n > 0.0 && n <= 1024.0).then(|| (n * 1e9).round() as i64)
}

/// Seconds in a Compose duration such as `5s`, `1m30s` or `500ms`,
/// rounded up.
fn secs(s: &str) -> Option<u64> {
    let re = regex::Regex::new(r"(\d+)(ms|us|ns|h|m|s)").expect("static regex");
    let mut ms: u64 = 0;
    let mut any = false;
    for c in re.captures_iter(s) {
        any = true;
        let n: u64 = c[1].parse().ok()?;
        ms += match &c[2] {
            "h" => n * 3_600_000,
            "m" => n * 60_000,
            "s" => n * 1000,
            "ms" => n,
            _ => 0,
        };
    }
    any.then(|| ms.div_ceil(1000))
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Sequence(items) => items.iter().filter_map(text).collect(),
        other => text(other).into_iter().collect(),
    }
}

fn argv(v: &Value) -> Result<Vec<String>, String> {
    match v {
        Value::Sequence(_) => Ok(strings(v)),
        other => {
            let s = text(other).unwrap_or_default();
            shlex::split(&s).ok_or_else(|| format!("entrypoint has unbalanced quotes: {s}"))
        }
    }
}

fn size_of(key: &str, v: &Value) -> Result<i64, String> {
    // `${MEM:-2g}` takes its default, as Compose does with no .env.
    text(v)
        .map(|s| crate::vars::interpolate(&s, &std::collections::BTreeMap::new()))
        .as_deref()
        .and_then(sizes)
        .ok_or_else(|| format!("{key} is not a size such as 256m or 1g."))
}

fn health(v: &Value) -> Result<Option<Health>, String> {
    let Value::Mapping(m) = v else {
        return Err("healthcheck takes test, interval, timeout and retries.".into());
    };
    let get = |k: &str| m.get(Value::String(k.into()));
    if get("disable").and_then(Value::as_bool) == Some(true) {
        return Ok(None);
    }
    let test = match get("test") {
        Some(Value::Sequence(_)) => strings(get("test").unwrap_or(&Value::Null)),
        Some(other) => vec!["CMD-SHELL".into(), text(other).unwrap_or_default()],
        // Only timings: the image's own healthcheck stays in charge.
        None => return Ok(None),
    };
    if test.first().is_some_and(|t| t == "NONE") {
        return Ok(None);
    }
    let dur = |k: &str, default: u64| {
        get(k)
            .and_then(text)
            .map_or(Some(default), |s| secs(&s))
            .ok_or_else(|| format!("healthcheck {k} is not a duration such as 5s."))
    };
    Ok(Some(Health {
        test,
        interval_secs: dur("interval", 30)?,
        timeout_secs: dur("timeout", 30)?,
        retries: get("retries")
            .and_then(Value::as_u64)
            .and_then(|r| u32::try_from(r).ok())
            .unwrap_or(3),
        start_secs: dur("start_period", 0)?,
    }))
}

fn ports(v: &Value, a: &mut Advanced) {
    for p in v.as_sequence().into_iter().flatten() {
        let parsed = match p {
            Value::Mapping(m) => {
                let num = |k: &str| {
                    m.get(Value::String(k.into()))
                        .and_then(text)
                        .and_then(|s| s.parse().ok())
                };
                let udp = m
                    .get(Value::String("protocol".into()))
                    .and_then(text)
                    .is_some_and(|s| s == "udp");
                num("published")
                    .zip(num("target"))
                    .map(|(host, container)| PortMap {
                        host,
                        container,
                        udp,
                    })
            }
            other => text(other).and_then(|s| short_port(&s)),
        };
        match parsed {
            Some(pm) => a.ports.push(pm),
            None => a.ignored.push(format!(
                "ports {}",
                text(p).unwrap_or_else(|| "entry".into())
            )),
        }
    }
}

/// `[ip:]host:container[/proto]`; a lone container port or a range is
/// not something a shared server can publish.
fn short_port(s: &str) -> Option<PortMap> {
    let (spec, proto) = s.split_once('/').unwrap_or((s, "tcp"));
    let parts: Vec<&str> = spec.rsplitn(3, ':').collect();
    let [container, host, ..] = parts.as_slice() else {
        return None;
    };
    Some(PortMap {
        host: host.parse().ok()?,
        container: container.parse().ok()?,
        udp: proto == "udp",
    })
}

fn ulimits(v: &Value) -> Result<Vec<(String, i64, i64)>, String> {
    let Value::Mapping(m) = v else {
        return Err("ulimits takes a name with a number or soft and hard.".into());
    };
    m.iter()
        .map(|(k, v)| {
            let name = text(k).unwrap_or_default();
            match v {
                Value::Mapping(sh) => {
                    let get = |x: &str| sh.get(Value::String(x.into())).and_then(Value::as_i64);
                    get("soft")
                        .zip(get("hard"))
                        .map(|(s, h)| (name.clone(), s, h))
                        .ok_or_else(|| format!("ulimit {name} needs soft and hard."))
                }
                other => other
                    .as_i64()
                    .map(|n| (name.clone(), n, n))
                    .ok_or_else(|| format!("ulimit {name} is not a number.")),
            }
        })
        .collect()
}

fn sysctls(v: &Value) -> Result<Vec<(String, String)>, String> {
    let pairs: Vec<(String, String)> = match v {
        Value::Mapping(m) => m
            .iter()
            .filter_map(|(k, v)| Some((text(k)?, text(v)?)))
            .collect(),
        _ => strings(v)
            .into_iter()
            .filter_map(|s| s.split_once('=').map(|(k, v)| (k.into(), v.into())))
            .collect(),
    };
    if let Some((k, _)) = pairs.iter().find(|(k, _)| !k.starts_with("net.")) {
        return Err(format!("Sets kernel parameter {k}, outside net.*."));
    }
    Ok(pairs)
}

fn host_volumes(v: &Value, a: &mut Advanced) -> Result<(), String> {
    for entry in v.as_sequence().into_iter().flatten() {
        let (source, target) = match entry {
            Value::Mapping(m) => {
                let get = |k: &str| m.get(Value::String(k.into())).and_then(text);
                (
                    get("source").unwrap_or_default(),
                    get("target").unwrap_or_default(),
                )
            }
            other => {
                let s = text(other).unwrap_or_default();
                let mut parts = s.splitn(3, ':');
                (
                    parts.next().unwrap_or_default().to_string(),
                    parts.next().unwrap_or_default().to_string(),
                )
            }
        };
        if !source.starts_with('/') {
            continue;
        }
        if source.contains("docker.sock") || source.contains("podman.sock") {
            return Err("Needs full control of the server (Docker socket).".into());
        }
        let path = source.trim_end_matches('/');
        if HOST_FILES.contains(&path) {
            a.host_files.push(format!("{path}:{target}:ro"));
        } else if SYSTEM_PATHS
            .iter()
            .any(|p| path == *p || path.starts_with(&format!("{p}/")))
        {
            return Err(format!("Needs {path} from the server."));
        }
    }
    Ok(())
}
