//! What a cloned App's variables become. Regenerated secrets and the
//! original's hosts are rewritten to the copy's; a value that still points
//! at something the copy must not use (another App, or an address the copy
//! has no replacement for) is dropped so the person sets it again.

use regex::Regex;

/// What may sit right before a host: the start, a scheme's `//`, `@` of a
/// login, `=` of a keyword DSN, `(` of `tcp(host:3306)`, a separator.
const BEFORE: &str = r#"(^|//|[\s=,;(@"'])"#;
/// The same without `@`, for public domains: `hello@shop.com` is a mailbox.
const BEFORE_DOMAIN: &str = r#"(^|//|[\s=,;("'])"#;
/// What may follow a host: the end, a port (`:` not followed by `//`,
/// which makes the name a URL scheme), a path, a query, a separator.
const AFTER: &str = r#"($|:$|:[^/]|[/?#\s,;)"'])"#;
/// Where a password stands as a value: the whole value, after the `:` of
/// a login or a keyword's `=`, before the `@` of a host or a separator.
const BEFORE_SECRET: &str = r#"(^|[:=\s,;"'])"#;
const AFTER_SECRET: &str = r#"($|[@\s,;&"'/])"#;

fn host_re(before: &str, host: &str) -> Regex {
    bounded(before, host, AFTER)
}

fn bounded(before: &str, text: &str, after: &str) -> Regex {
    Regex::new(&format!("{before}{}{after}", regex::escape(text))).expect("escaped text")
}

/// `re` replaced by `to` until nothing changes: a match consumes the
/// separator after it, which the next occurrence needs before it. Bounded,
/// in case the replacement itself contains a match.
fn replace_stable(re: &Regex, value: String, to: &str) -> String {
    let mut v = value;
    for _ in 0..4 {
        let next = re.replace_all(&v, to).into_owned();
        if next == v {
            break;
        }
        v = next;
    }
    v
}

/// One variable of the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Copied as it was.
    Same,
    /// Rewritten for the copy.
    Changed(String),
    /// Not copied: it would reach the original or something outside the
    /// copy.
    Dropped,
}

#[derive(Debug, Default, Clone)]
pub struct Rewrite {
    secrets: Vec<(Regex, String)>,
    /// A host of the original and the copy's, or `None` when the copy has
    /// none to offer.
    hosts: Vec<(Regex, Option<String>, String)>,
    outside_hosts: Vec<(Regex, String)>,
    outside_secrets: Vec<String>,
}

impl Rewrite {
    /// A secret the copy got a fresh value for; every mention follows.
    pub fn secret(&mut self, old: &str, new: &str) {
        if !old.is_empty() {
            let to = format!("${{1}}{}${{2}}", new.replace('$', "$$"));
            self.secrets
                .push((bounded(BEFORE_SECRET, old, AFTER_SECRET), to));
        }
    }

    /// A component's slug, as its siblings name it, and the copy's.
    pub fn sibling(&mut self, old: &str, new: &str) {
        self.hosts.push((
            host_re(BEFORE, old),
            Some(format!("${{1}}{new}${{2}}")),
            old.into(),
        ));
    }

    /// A public address of the original (a domain, or an sslip host) and
    /// the copy's sslip host, if it has one. A domain's `https://` becomes
    /// `http://`: sslip hosts are served over HTTP.
    pub fn address(&mut self, old: &str, new: Option<&str>) {
        let https = host_re(BEFORE_DOMAIN, &format!("https://{old}"));
        let bare = host_re(BEFORE_DOMAIN, old);
        let to = |scheme: &str| new.map(|n| format!("${{1}}{scheme}{n}${{2}}"));
        self.hosts.push((https, to("http://"), old.into()));
        self.hosts.push((bare, to(""), old.into()));
    }

    /// A name on the shared network the copy must not reach.
    pub fn outside_host(&mut self, host: &str) {
        self.outside_hosts
            .push((host_re(BEFORE, host), host.into()));
    }

    /// A public address (domain or sslip host) of an App outside the copy.
    pub fn outside_address(&mut self, host: &str) {
        self.outside_hosts
            .push((host_re(BEFORE_DOMAIN, host), host.into()));
    }

    /// A credential of an App outside the copy.
    pub fn outside_secret(&mut self, secret: &str) {
        // Shorter values are too likely to appear by chance.
        if secret.len() >= 6 {
            self.outside_secrets.push(secret.into());
        }
    }

    /// The value for the copy, or what it reaches that the copy must not.
    /// Without `hosts`, only secrets are looked at.
    fn rewrite(&self, value: &str, hosts: bool) -> Result<String, String> {
        let mut v = value.to_string();
        for (re, to) in &self.secrets {
            v = replace_stable(re, v, to);
        }
        if hosts {
            for (re, to, name) in &self.hosts {
                match to {
                    Some(to) => v = replace_stable(re, v, to),
                    None if re.is_match(&v) => return Err(name.clone()),
                    None => {}
                }
            }
            if let Some((_, name)) = self.outside_hosts.iter().find(|(re, _)| re.is_match(&v)) {
                return Err(name.clone());
            }
        }
        if self.outside_secrets.iter().any(|s| v.contains(s.as_str())) {
            return Err("a credential of another App".into());
        }
        Ok(v)
    }

    /// A value read as an address wherever it could be one.
    #[must_use]
    pub fn apply(&self, value: &str) -> Value {
        Self::outcome(value, self.rewrite(value, true))
    }

    /// Variable `key`'s value. A bare word such as `redis` is an address
    /// only under a key that names one (`REDIS_HOST`, `CACHE_URL`); under
    /// `CACHE_DRIVER` it is a word, and only secrets apply to it.
    #[must_use]
    pub fn apply_var(&self, key: &str, value: &str) -> Value {
        Self::outcome(value, self.var(key, value))
    }

    fn var(&self, key: &str, value: &str) -> Result<String, String> {
        let word = !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        self.rewrite(value, !word || address_key(key))
    }

    /// A Compose file, read only where a value can hold an address:
    /// `environment` (map or list), `command`, `entrypoint`,
    /// `healthcheck.test`, `extra_hosts`, `links` and `external_links`.
    /// Service keys, `image`, `depends_on`, networks and labels are names
    /// inside the project, not addresses. A file that is not YAML is read
    /// as free text.
    ///
    /// # Errors
    /// What a value still reaches, as `apply_text`.
    pub fn apply_compose(&self, text: &str) -> Result<Option<String>, String> {
        use serde_yaml_ng::Value as Y;
        let Ok(mut doc) = serde_yaml_ng::from_str::<Y>(text) else {
            return self.apply_text(text);
        };
        let mut changed = false;
        let services = doc.get_mut("services").and_then(Y::as_mapping_mut);
        for svc in services
            .into_iter()
            .flat_map(|m| m.values_mut())
            .filter_map(Y::as_mapping_mut)
        {
            for field in [
                "command",
                "entrypoint",
                "extra_hosts",
                "links",
                "external_links",
            ] {
                if let Some(v) = svc.get_mut(field) {
                    self.scan(v, &mut changed)?;
                }
            }
            if let Some(t) = svc.get_mut("healthcheck").and_then(|h| h.get_mut("test")) {
                self.scan(t, &mut changed)?;
            }
            match svc.get_mut("environment") {
                Some(Y::Mapping(m)) => {
                    for (k, v) in m.iter_mut() {
                        if let Y::String(s) = v {
                            let new = self.var(k.as_str().unwrap_or(""), s)?;
                            changed |= new != *s;
                            *s = new;
                        }
                    }
                }
                Some(Y::Sequence(list)) => {
                    for item in list {
                        let Y::String(s) = item else { continue };
                        let Some((k, val)) = s.split_once('=') else {
                            continue;
                        };
                        let new = format!("{k}={}", self.var(k, val)?);
                        changed |= new != *s;
                        *s = new;
                    }
                }
                _ => {}
            }
        }
        if !changed {
            return Ok(None);
        }
        serde_yaml_ng::to_string(&doc)
            .map(Some)
            .map_err(|e| format!("a value that could not be written back ({e})"))
    }

    /// Rewrite every string in `v`, map keys included.
    fn scan(&self, v: &mut serde_yaml_ng::Value, changed: &mut bool) -> Result<(), String> {
        use serde_yaml_ng::Value as Y;
        match v {
            Y::String(s) => {
                let new = self.rewrite(s, true)?;
                *changed |= new != *s;
                *s = new;
            }
            Y::Sequence(list) => {
                for i in list {
                    self.scan(i, changed)?;
                }
            }
            Y::Mapping(m) => {
                let old = std::mem::take(m);
                for (mut k, mut val) in old {
                    self.scan(&mut k, changed)?;
                    self.scan(&mut val, changed)?;
                    m.insert(k, val);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A config file, command, Advanced block or Compose file: `Ok(None)`
    /// as it was, `Ok(Some)` rewritten, `Err` with what it still reaches.
    /// A text is never cut; the person edits it.
    ///
    /// # Errors
    /// The outside name, or "a credential of another App".
    pub fn apply_text(&self, text: &str) -> Result<Option<String>, String> {
        self.rewrite(text, true).map(|v| (v != text).then_some(v))
    }

    fn outcome(value: &str, r: Result<String, String>) -> Value {
        match r {
            Err(_) => Value::Dropped,
            Ok(v) if v == value => Value::Same,
            Ok(v) => Value::Changed(v),
        }
    }
}

/// Whether variable `key` names an address: `HOST`, `*_HOST`, `*_URL`...
fn address_key(key: &str) -> bool {
    const SUFFIXES: [&str; 9] = [
        "HOST", "HOSTNAME", "URL", "URI", "DSN", "ADDR", "ADDRESS", "SERVER", "ENDPOINT",
    ];
    SUFFIXES
        .iter()
        .any(|s| key == *s || key.strip_suffix(s).is_some_and(|k| k.ends_with('_')))
}

#[cfg(test)]
mod tests {
    use super::{Rewrite, Value};

    fn changed(r: &Rewrite, v: &str) -> String {
        match r.apply(v) {
            Value::Changed(s) => s,
            other => panic!("{v}: {other:?}"),
        }
    }

    #[test]
    fn a_domain_is_rewritten_only_as_a_whole_host() {
        let mut r = Rewrite::default();
        r.address("shop.com", Some("shop-staging.1-2-3-4.sslip.io"));
        assert_eq!(
            changed(&r, "https://shop.com/cb"),
            "http://shop-staging.1-2-3-4.sslip.io/cb"
        );
        assert_eq!(
            changed(&r, "a.com,shop.com"),
            "a.com,shop-staging.1-2-3-4.sslip.io"
        );
        for v in [
            "hello@shop.com",
            "https://cdn.shop.com",
            "shop.com.au",
            "myshop.com",
        ] {
            assert_eq!(r.apply(v), Value::Same, "{v}");
        }
    }

    #[test]
    fn without_a_new_address_a_value_naming_the_old_one_is_dropped() {
        let mut r = Rewrite::default();
        r.address("shop.com", None);
        assert_eq!(r.apply("https://shop.com"), Value::Dropped);
        assert_eq!(r.apply("hello@shop.com"), Value::Same);
    }

    #[test]
    fn a_sibling_is_found_in_every_connection_string_form() {
        let mut r = Rewrite::default();
        r.sibling("shop-db", "shop-staging-db");
        for (v, want) in [
            (
                "postgres://u:p@shop-db:5432/x",
                "postgres://u:p@shop-staging-db:5432/x",
            ),
            ("host=shop-db port=5432", "host=shop-staging-db port=5432"),
            ("u:p@tcp(shop-db:3306)/x", "u:p@tcp(shop-staging-db:3306)/x"),
            ("shop-db:6379", "shop-staging-db:6379"),
            ("shop-db", "shop-staging-db"),
        ] {
            assert_eq!(changed(&r, v), want);
        }
        assert_eq!(r.apply("shop-dbx:1"), Value::Same);
    }

    #[test]
    fn a_regenerated_secret_follows_whatever_its_length() {
        let mut r = Rewrite::default();
        r.secret("pw", "fresh");
        assert_eq!(changed(&r, "postgres://u:pw@db"), "postgres://u:fresh@db");
    }

    #[test]
    fn a_host_repeated_next_to_itself_is_rewritten_every_time() {
        let mut r = Rewrite::default();
        r.sibling("shop-db", "shop-staging-db");
        assert_eq!(
            changed(&r, "shop-db,shop-db"),
            "shop-staging-db,shop-staging-db"
        );
    }

    #[test]
    fn a_secret_is_swapped_only_where_it_stands_as_a_value() {
        let mut r = Rewrite::default();
        r.secret("postgres", "fresh");
        assert_eq!(changed(&r, "postgres"), "fresh");
        assert_eq!(
            changed(&r, "postgres://postgres:postgres@db:5432/postgres"),
            "postgres://postgres:fresh@db:5432/postgres"
        );
        assert_eq!(
            changed(&r, "password=postgres host=db"),
            "password=fresh host=db"
        );
        assert_eq!(r.apply("my-postgres-tool"), Value::Same);
    }

    const SCHEMES: [&str; 6] = [
        "redis",
        "postgres",
        "postgresql",
        "mysql",
        "mongodb",
        "amqp",
    ];

    #[test]
    fn a_url_scheme_is_not_a_host_of_the_same_name() {
        for scheme in SCHEMES {
            let mut r = Rewrite::default();
            r.sibling(scheme, &format!("staging-{scheme}"));
            assert_eq!(
                changed(&r, &format!("{scheme}://{scheme}:6379/0")),
                format!("{scheme}://staging-{scheme}:6379/0")
            );
            let mut r = Rewrite::default();
            r.outside_host(scheme);
            assert_eq!(
                r.apply(&format!("{scheme}://shop-db:6379")),
                Value::Same,
                "{scheme}"
            );
            assert_eq!(r.apply(&format!("{scheme}://{scheme}:1")), Value::Dropped);
        }
    }

    #[test]
    fn a_bare_word_drops_only_under_an_address_key() {
        let mut r = Rewrite::default();
        r.outside_host("redis");
        r.outside_secret("prod-secret-1");
        assert_eq!(r.apply_var("CACHE_DRIVER", "redis"), Value::Same);
        for k in ["REDIS_HOST", "REDIS_URL", "CACHE_ADDRESS", "HOST", "DB_DSN"] {
            assert_eq!(r.apply_var(k, "redis"), Value::Dropped, "{k}");
        }
        assert_eq!(
            r.apply_var("CACHE_DRIVER", "redis://redis:6379"),
            Value::Dropped
        );
        assert_eq!(r.apply_var("DB_PASS", "prod-secret-1"), Value::Dropped);
    }

    #[test]
    fn a_text_reaching_outside_names_what_it_reaches() {
        let mut r = Rewrite::default();
        r.sibling("shop-db", "shop-staging-db");
        r.outside_host("billing-db");
        r.outside_secret("prod-secret-1");
        assert_eq!(
            r.apply_text("host: shop-db\nport: 5432\n"),
            Ok(Some("host: shop-staging-db\nport: 5432\n".into()))
        );
        assert_eq!(r.apply_text("x: 1\n"), Ok(None));
        assert_eq!(
            r.apply_text("DATABASE_URL: postgres://u:pw@billing-db:5432/b\n"),
            Err("billing-db".into())
        );
        assert_eq!(
            r.apply_text("pw: prod-secret-1"),
            Err("a credential of another App".into())
        );
    }

    #[test]
    fn a_compose_file_is_read_only_where_it_can_hold_an_address() {
        let mut r = Rewrite::default();
        r.sibling("shop-db", "shop-staging-db");
        for name in ["web", "postgres", "db", "billing-db"] {
            r.outside_host(name);
        }
        let ok = "services:\n  web:\n    image: postgres:16\n    depends_on: [db]\n    networks: [web]\n    labels: {web: billing-db}\n";
        assert_eq!(r.apply_compose(ok), Ok(None));
        let own = "services:\n  web:\n    image: app\n    environment:\n      DB_HOST: shop-db\n      MODE: web\n    command: wait-for shop-db:5432\n";
        let out = r.apply_compose(own).unwrap().unwrap();
        assert!(out.contains("DB_HOST: shop-staging-db"), "{out}");
        assert!(out.contains("wait-for shop-staging-db:5432"), "{out}");
        for bad in [
            "services:\n  web:\n    environment:\n      DATABASE_URL: postgres://u:p@billing-db:5432/b\n",
            "services:\n  web:\n    environment:\n      - DATABASE_URL=postgres://u:p@billing-db:5432/b\n",
            "services:\n  web:\n    entrypoint: [wait-for, billing-db]\n",
            "services:\n  web:\n    healthcheck:\n      test: [CMD, pg_isready, -h, billing-db]\n",
            "services:\n  web:\n    extra_hosts: [\"billing-db:10.0.0.2\"]\n",
            "services:\n  web:\n    external_links: [billing-db]\n",
        ] {
            assert_eq!(r.apply_compose(bad), Err("billing-db".into()), "{bad}");
        }
    }

    #[test]
    fn anything_reaching_an_app_outside_the_copy_is_dropped() {
        let mut r = Rewrite::default();
        r.outside_host("billing-db");
        r.outside_secret("0123456789abcdef");
        assert_eq!(r.apply("postgres://u:x@billing-db:5432/b"), Value::Dropped);
        assert_eq!(r.apply("tok-0123456789abcdef"), Value::Dropped);
        assert_eq!(r.apply("billing-dbx"), Value::Same);
    }
}
