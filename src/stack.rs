//! A person's own `docker-compose.yml`, read as an App with one component
//! per service. `x-roolify` keys, which Compose ignores, say where the App
//! goes and what Compose has no word for. Compose never runs. What cannot
//! become a component is refused by name, never dropped in silence.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_yaml_ng::{Mapping, Value};

use crate::{
    convert::{self, Planned},
    models::apps::Role,
    vars,
};

/// The top-level `x-roolify`: the App the file describes.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    app: Option<String>,
    project: Option<String>,
    environment: Option<String>,
}

/// A service's `x-roolify`. A field left out keeps what the panel holds.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Own {
    pub role: Option<String>,
    pub port: Option<u16>,
    pub domain: Option<String>,
    pub domains: Option<Vec<String>>,
    pub health_path: Option<String>,
    pub git_url: Option<String>,
    pub git_branch: Option<String>,
    /// A server's name; `""` for the panel's host.
    pub server: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Service {
    pub planned: Planned,
    pub own: Own,
}

#[derive(Debug, Clone)]
pub struct File {
    pub app: String,
    pub project: Option<String>,
    pub environment: Option<String>,
    pub services: Vec<Service>,
    /// Shared variables the services read, and whether one has to be set:
    /// a reference with a default does not.
    pub variables: BTreeMap<String, bool>,
    /// What the file says and Roolify does not apply.
    pub notes: Vec<String>,
}

/// Top-level keys that bring in what the file does not hold.
const NEEDS_MORE: [&str; 3] = ["include", "configs", "secrets"];

/// Read `text`. `given` are the variables sent with it: an image's
/// `${TAG}` is settled here, the rest at each deploy.
///
/// # Errors
/// Why the file cannot become an App, naming the service.
pub fn read(text: &str, given: &BTreeMap<String, String>) -> Result<File, String> {
    let mut doc: Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("This is not valid YAML: {e}"))?;
    doc.apply_merge()
        .map_err(|e| format!("This is not valid YAML: {e}"))?;
    for k in NEEDS_MORE {
        if doc.get(k).is_some() {
            return Err(format!(
                "Roolify does not read {k}: write everything in this file."
            ));
        }
    }
    let place: Place = own_keys(doc.get("x-roolify"), "x-roolify")?;
    let app = place
        .app
        .or_else(|| doc.get("name").and_then(Value::as_str).map(String::from))
        .ok_or("Say which App this is: add x-roolify with app at the top of the file.")?;
    let services = doc
        .get("services")
        .and_then(Value::as_mapping)
        .filter(|m| !m.is_empty())
        .ok_or("The file has no services.")?;
    let mut out = File {
        app: app.trim().into(),
        project: place.project,
        environment: place.environment,
        services: Vec::new(),
        variables: BTreeMap::new(),
        notes: Vec::new(),
    };
    let mut mounted: BTreeMap<String, String> = BTreeMap::new();
    for (name, svc) in services {
        let name = name.as_str().ok_or("A service has no name.")?;
        let svc = svc
            .as_mapping()
            .ok_or_else(|| format!("{name} has nothing in it."))?;
        // As with `docker compose up`, which leaves these out.
        if svc.contains_key("profiles") {
            out.notes
                .push(format!("{name} is left out: it is in a Compose profile."));
            continue;
        }
        let in_service = |why: String| format!("{name}: {why}");
        for volume in named_volumes(svc.get("volumes")).map_err(in_service)? {
            if external(&doc, &volume) {
                return Err(in_service(format!(
                    "{volume} is an external volume; a component has its own volumes."
                )));
            }
            if let Some(other) = mounted.insert(volume.clone(), name.into()) {
                return Err(format!(
                    "{other} and {name} share the volume {volume}; a component has its own volumes."
                ));
            }
        }
        let service = service(name, svc, given, &mut out).map_err(in_service)?;
        out.services.push(service);
    }
    clashes(&out.services)?;
    if out.services.is_empty() {
        return Err("Every service is in a Compose profile, so there is nothing to run.".into());
    }
    Ok(out)
}

/// Refuse two services that would be one component, or answer one domain.
fn clashes(services: &[Service]) -> Result<(), String> {
    let mut slugs = BTreeMap::new();
    let mut domains = BTreeMap::new();
    for Service { planned, own } in services {
        let name = &planned.name;
        if let Some(other) = slugs.insert(name.replace('_', "-"), name) {
            return Err(format!("{other} and {name} come to the same name."));
        }
        let all = own.domain.iter().chain(own.domains.iter().flatten());
        for d in all.map(|d| d.trim().to_lowercase()) {
            match domains.insert(d.clone(), name) {
                Some(other) if other != name && !d.is_empty() => {
                    return Err(format!("{other} and {name} both have the domain {d}."));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// The `x-roolify` keys in `v`, or which one is wrong.
fn own_keys<T: Default + serde::de::DeserializeOwned>(
    v: Option<&Value>,
    at: &str,
) -> Result<T, String> {
    v.map_or_else(
        || Ok(T::default()),
        |v| serde_yaml_ng::from_value(v.clone()).map_err(|e| format!("{at}: {e}")),
    )
}

fn service(
    name: &str,
    svc: &Mapping,
    given: &BTreeMap<String, String>,
    file: &mut File,
) -> Result<Service, String> {
    let own: Own = own_keys(svc.get("x-roolify"), "x-roolify")?;
    for (key, instead) in [
        ("extends", "write the whole service in this file"),
        (
            "env_file",
            "`roolify up` reads it for you; over the API, put its variables in environment",
        ),
        ("configs", "build the files into the image"),
        ("secrets", "use a variable"),
    ] {
        if svc.contains_key(key) {
            return Err(format!("Roolify does not read {key}; {instead}."));
        }
    }
    let image = match (&own.git_url, svc.get("image").and_then(Value::as_str)) {
        (Some(_), _) => String::new(),
        (None, Some(image)) => settled(image, given)?,
        (None, None) => return Err(
            "it has no image. Add image, or git_url under x-roolify to build it from a repository."
                .into(),
        ),
    };
    let host_ports = container_ports(svc.get("ports"));
    let serves = own.domain.as_deref().is_some_and(|d| !d.is_empty())
        || own.domains.as_ref().is_some_and(|d| !d.is_empty());
    let role = match own.role.as_deref() {
        None if serves => Role::Public,
        None => Role::Internal,
        Some(r) => Role::parse(r)
            .filter(|r| *r != Role::Job)
            .ok_or("role is public, internal or worker.")?,
    };
    let port = own
        .port
        .or_else(|| host_ports.first().copied())
        .or_else(|| container_ports(svc.get("expose")).first().copied())
        .filter(|_| role.has_port())
        .unwrap_or_default();
    if let (false, Role::Internal, None) = (host_ports.is_empty(), role, &own.role) {
        file.notes.push(format!(
            "{name} is not published on the server: give it a domain, or role: public, under x-roolify to serve it through Caddy."
        ));
    }
    // Caddy or the App's network reach a component; a host port would keep
    // the new container from starting beside the old one.
    let mut kept = svc.clone();
    for k in ["ports", "expose", "x-roolify", "restart"] {
        kept.remove(k);
    }
    let (planned, ignored) = convert::planned(name, &kept, image, role, port)?;
    if !ignored.is_empty() {
        file.notes
            .push(format!("{name}: not applied: {}.", ignored.join(", ")));
    }
    let texts = planned
        .env
        .iter()
        .map(|(_, v)| v.as_str())
        .chain(planned.command.as_deref())
        .chain(planned.advanced.as_deref());
    for (var, needed) in texts.flat_map(references) {
        *file.variables.entry(var).or_default() |= needed;
    }
    Ok(Service { planned, own })
}

/// `image` with its variables in place: a deploy pulls it as written.
fn settled(image: &str, given: &BTreeMap<String, String>) -> Result<String, String> {
    let image = vars::interpolate(image, given);
    match references(&image).first() {
        Some((var, _)) => Err(format!("its image needs the variable {var}.")),
        None => Ok(image),
    }
}

/// The variables an image is settled with, which are not the App's.
#[must_use]
pub fn image_variables(text: &str) -> BTreeSet<String> {
    let doc: Value = serde_yaml_ng::from_str(text).unwrap_or_default();
    doc.get("services")
        .and_then(Value::as_mapping)
        .into_iter()
        .flat_map(Mapping::values)
        .filter_map(|s| s.get("image").and_then(Value::as_str))
        .flat_map(references)
        .map(|(var, _)| var)
        .collect()
}

/// Each `${NAME}` in `text` and whether it needs a value. `$NAME` without
/// braces is left alone, since a command's shell may own it.
fn references(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        let tail = &rest[at + 1..];
        if let Some(escaped) = tail.strip_prefix('$') {
            rest = escaped;
            continue;
        }
        rest = tail;
        let Some((expr, after)) = tail.strip_prefix('{').and_then(|b| b.split_once('}')) else {
            continue;
        };
        rest = after;
        let len = expr
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(expr.len());
        let (name, op) = expr.split_at(len);
        if !name.is_empty() {
            out.push((name.into(), !op.starts_with(":-") && !op.starts_with('-')));
        }
    }
    out
}

/// The container's side of `ports` or `expose`, single ports only.
fn container_ports(v: Option<&Value>) -> Vec<u16> {
    let port = |s: &str| {
        let s = vars::interpolate(s, &BTreeMap::new());
        let s = s.split('/').next()?.rsplit(':').next()?.to_string();
        s.trim().parse().ok()
    };
    v.and_then(Value::as_sequence)
        .into_iter()
        .flatten()
        .filter_map(|p| match p {
            Value::Mapping(m) => m.get("target").and_then(Value::as_u64)?.try_into().ok(),
            Value::Number(n) => n.as_u64()?.try_into().ok(),
            Value::String(s) => port(s),
            _ => None,
        })
        .collect()
}

/// The named volumes of a service. A folder or file beside the Compose
/// file is not on the server, so mounting one is refused.
fn named_volumes(v: Option<&Value>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for entry in v.and_then(Value::as_sequence).into_iter().flatten() {
        let source = match entry {
            Value::Mapping(m) => {
                let get = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default();
                if !matches!(get("type"), "" | "volume" | "bind") || m.contains_key("content") {
                    return Err("write its volumes as name:/path.".into());
                }
                if get("type") == "bind" && !get("source").starts_with('/') {
                    return Err(local(get("source")));
                }
                get("source")
            }
            other => match other.as_str().unwrap_or_default().split_once(':') {
                Some((source, _)) => source,
                None => continue,
            },
        };
        if source.starts_with(['.', '~', '$']) || source.contains('/') {
            // `advanced` lets through the few host files a container may read.
            let one = format!("volumes: ['{source}:/x']");
            if !crate::advanced::parse(&one).is_ok_and(|a| !a.host_files.is_empty()) {
                return Err(local(source));
            }
        } else if !source.is_empty() {
            out.push(source.to_string());
        }
    }
    Ok(out)
}

fn local(source: &str) -> String {
    format!("{source} is on your computer, not on the server. Build it into the image, or use a named volume.")
}

fn external(doc: &Value, volume: &str) -> bool {
    doc.get("volumes")
        .and_then(|v| v.get(volume))
        .and_then(|v| v.get("external"))
        .is_some_and(|e| e.as_bool() != Some(false))
}

/// The `NAME=value` lines of an env file, quotes taken off. A `$` in
/// single quotes is a plain one, as Compose reads it.
#[must_use]
pub fn dotenv(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("export ").unwrap_or(l).split_once('='))
        .map(|(k, v)| {
            let v = v.trim();
            let quoted = |q: char| v.strip_prefix(q).and_then(|v| v.strip_suffix(q));
            let v = match (quoted('"'), quoted('\'')) {
                (Some(v), _) => v.to_string(),
                (_, Some(v)) => v.replace('$', "$$"),
                _ => v.split(" #").next().unwrap_or_default().trim().to_string(),
            };
            (k.trim().to_string(), v)
        })
        .collect()
}

/// `text` with each service's `env_file` read into its `environment`, as
/// Compose does before it runs; `open` returns a file's text.
///
/// # Errors
/// A file that is missing, or text that is not YAML.
pub fn with_env_files(
    text: &str,
    open: impl Fn(&str) -> Result<String, String>,
) -> Result<String, String> {
    let mut doc: Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("not valid YAML: {e}"))?;
    doc.apply_merge()
        .map_err(|e| format!("not valid YAML: {e}"))?;
    let services = doc.get_mut("services").and_then(Value::as_mapping_mut);
    for svc in services
        .into_iter()
        .flat_map(Mapping::values_mut)
        .filter_map(Value::as_mapping_mut)
    {
        let Some(files) = svc.remove("env_file") else {
            continue;
        };
        let files = match files {
            Value::Sequence(s) => s,
            one => vec![one],
        };
        let mut env = BTreeMap::new();
        for f in &files {
            let path = f
                .as_str()
                .or_else(|| f.get("path").and_then(Value::as_str))
                .ok_or("env_file is a path or a list of paths")?;
            let optional = f.get("required").and_then(Value::as_bool) == Some(false);
            match open(path) {
                Ok(text) => env.extend(dotenv(&text)),
                Err(_) if optional => {}
                Err(e) => return Err(format!("{path}: {e}")),
            }
        }
        // What `environment` says wins.
        env.extend(convert::env(svc.get("environment")));
        let env: Mapping = env
            .into_iter()
            .map(|(k, v)| (Value::String(k), Value::String(v)))
            .collect();
        svc.insert("environment".into(), Value::Mapping(env));
    }
    serde_yaml_ng::to_string(&doc).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    const SHOP: &str = r#"
x-roolify: {project: acme, app: shop, environment: staging}
x-common: &common
  init: true
services:
  web:
    <<: *common
    image: ghcr.io/acme/shop:${TAG:-latest}
    restart: unless-stopped
    ports: ["127.0.0.1:8080:3000/tcp"]
    command: ["serve", "--name", "a b"]
    environment:
      DATABASE_URL: postgres://app:${DB_PASSWORD}@db:5432/app
      LEVEL: ${LEVEL:-info}
    depends_on: [db]
    x-roolify: {domain: shop.example.com}
  db:
    image: postgres:17
    environment: [DB_PASSWORD, POSTGRES_USER=app]
    volumes: ["pg_data:/var/lib/postgresql/data"]
  mail:
    image: mailpit
    ports: ["8025:8025"]
  debug:
    image: busybox
    profiles: [dev]
volumes: {pg_data: {}}
"#;

    #[test]
    fn each_service_becomes_a_component() {
        let f = read(SHOP, &given(&[("TAG", "v2")])).unwrap();
        assert_eq!(
            (f.app.as_str(), f.project.as_deref()),
            ("shop", Some("acme"))
        );
        let [web, db, mail] = &f.services[..] else {
            panic!("{:?}", f.services)
        };
        let web = &web.planned;
        assert_eq!(web.image, "ghcr.io/acme/shop:v2");
        assert_eq!((web.role, web.port), (Role::Public, 3000));
        assert_eq!(web.command.as_deref(), Some("serve --name 'a b'"));
        let adv = web.advanced.as_deref().unwrap();
        assert!(adv.contains("init: true") && adv.contains("db"), "{adv}");
        assert!(!adv.contains("ports"), "{adv}");
        let db = &db.planned;
        assert_eq!((db.role, db.port), (Role::Internal, 0));
        assert_eq!(
            db.volumes,
            [("pg-data".into(), "/var/lib/postgresql/data".into())]
        );
        assert_eq!(
            (mail.planned.role, mail.planned.port),
            (Role::Internal, 8025)
        );
        assert_eq!(
            f.variables,
            [
                ("DB_PASSWORD".to_string(), true),
                ("LEVEL".to_string(), false)
            ]
            .into()
        );
        let notes = f.notes.join("\n");
        assert!(notes.contains("mail is not published"), "{notes}");
        assert!(notes.contains("debug is left out"), "{notes}");
        assert!(!notes.contains("restart"), "{notes}");
    }

    #[test]
    fn what_cannot_be_a_component_is_refused_by_name() {
        let refused = |service: &str, why: &str| {
            let e = read(
                &format!("name: shop\nservices:\n  web: {service}\n"),
                &given(&[]),
            )
            .expect_err(service);
            assert!(e.contains("web") && e.contains(why), "{service}: {e}");
        };
        refused("{build: .}", "git_url");
        refused("{image: a, env_file: .env}", "env_file");
        refused("{image: a, volumes: ['./conf:/etc/x']}", "./conf");
        refused("{image: a, volumes: ['/srv/data:/data']}", "/srv/data");
        refused(
            "{image: a, volumes: [{type: bind, source: conf, target: /x}]}",
            "conf",
        );
        refused("{image: a, privileged: true}", "privileged");
        refused("{image: a, network_mode: host}", "host network");
        refused("{image: 'a:${TAG}'}", "TAG");
        refused("{image: a, extends: {service: b}}", "extends");
        refused("{image: a, x-roolify: {domian: x.com}}", "domian");
        refused("{image: a, x-roolify: {role: job}}", "role");
        for (text, why) in [
            ("services: {web: {image: a}}", "which App"),
            ("name: shop", "no services"),
            ("name: shop\ninclude: [b.yml]\nservices: {web: {image: a}}", "include"),
            ("name: shop\nservices: {web: {image: a, volumes: ['d:/d']}, api: {image: a, volumes: ['d:/d']}}", "share the volume d"),
            ("name: shop\nvolumes: {d: {external: true}}\nservices: {web: {image: a, volumes: ['d:/d']}}", "external"),
            ("name: shop\nservices: {web: {image: a, x-roolify: {domain: a.com}}, api: {image: a, x-roolify: {domains: [A.com]}}}", "both have the domain a.com"),
            ("name: shop\nservices: {a_b: {image: a}, a-b: {image: a}}", "same name"),
            ("a: [", "YAML"),
        ] {
            let e = read(text, &given(&[])).expect_err(text);
            assert!(e.contains(why), "{text}: {e}");
        }
    }

    #[test]
    fn env_files_are_read_into_the_service() {
        let text = "name: a\nservices:\n  web:\n    image: a\n    env_file: [.env, {path: no, required: false}]\n    environment: {B: here}\n";
        let read_file = |p: &str| match p {
            ".env" => Ok("A=1\n# note\nB=file\n".to_string()),
            _ => Err("not found".to_string()),
        };
        let out = with_env_files(text, read_file).unwrap();
        let web = &read(&out, &given(&[])).unwrap().services[0];
        assert_eq!(
            web.planned.env,
            [("A".into(), "1".into()), ("B".into(), "here".into())]
        );
        let e = with_env_files(&text.replace("[.env, ", "[gone, "), read_file).unwrap_err();
        assert!(e.contains("gone"), "{e}");
    }

    #[test]
    fn an_env_file_is_read_as_compose_reads_it() {
        let text = "A=1 # one\nexport B=\"two words\"\nC='p$x'\n#D=4\n\nE=\n";
        let want = given(&[("A", "1"), ("B", "two words"), ("C", "p$$x"), ("E", "")]);
        assert_eq!(dotenv(text), want);
    }

    #[test]
    fn references_skip_what_compose_escapes() {
        assert_eq!(
            references("$$X ${A} $B ${C:-d} ${D-} ${E:?no} $${F}"),
            [("A", true), ("C", false), ("D", false), ("E", true)]
                .map(|(n, need)| (n.to_string(), need))
        );
        let text = "services: {web: {image: 'a:${TAG}', command: '${CMD}'}}";
        assert_eq!(image_variables(text), ["TAG".to_string()].into());
    }
}
