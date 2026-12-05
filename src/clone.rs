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
/// What may follow a host: the end, a port, a path, a query, a separator.
const AFTER: &str = r#"($|[:/?#\s,;)"'])"#;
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

#[derive(Debug, Default)]
pub struct Rewrite {
    secrets: Vec<(Regex, String)>,
    /// A host of the original and the copy's, or `None` when the copy has
    /// none to offer.
    hosts: Vec<(Regex, Option<String>)>,
    outside_hosts: Vec<Regex>,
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
        self.hosts
            .push((host_re(BEFORE, old), Some(format!("${{1}}{new}${{2}}"))));
    }

    /// A public address of the original (a domain, or an sslip host) and
    /// the copy's sslip host, if it has one. A domain's `https://` becomes
    /// `http://`: sslip hosts are served over HTTP.
    pub fn address(&mut self, old: &str, new: Option<&str>) {
        let https = host_re(BEFORE_DOMAIN, &format!("https://{old}"));
        let bare = host_re(BEFORE_DOMAIN, old);
        let to = |scheme: &str| new.map(|n| format!("${{1}}{scheme}{n}${{2}}"));
        self.hosts.push((https, to("http://")));
        self.hosts.push((bare, to("")));
    }

    /// A name on the shared network the copy must not reach.
    pub fn outside_host(&mut self, host: &str) {
        self.outside_hosts.push(host_re(BEFORE, host));
    }

    /// A public address (domain or sslip host) of an App outside the copy.
    pub fn outside_address(&mut self, host: &str) {
        self.outside_hosts.push(host_re(BEFORE_DOMAIN, host));
    }

    /// A credential of an App outside the copy.
    pub fn outside_secret(&mut self, secret: &str) {
        // Shorter values are too likely to appear by chance.
        if secret.len() >= 6 {
            self.outside_secrets.push(secret.into());
        }
    }

    #[must_use]
    pub fn apply(&self, value: &str) -> Value {
        let mut v = value.to_string();
        for (re, to) in &self.secrets {
            v = replace_stable(re, v, to);
        }
        for (re, to) in &self.hosts {
            match to {
                Some(to) => v = replace_stable(re, v, to),
                None if re.is_match(&v) => return Value::Dropped,
                None => {}
            }
        }
        let outside = self.outside_hosts.iter().any(|re| re.is_match(&v))
            || self.outside_secrets.iter().any(|s| v.contains(s.as_str()));
        if outside {
            Value::Dropped
        } else if v == value {
            Value::Same
        } else {
            Value::Changed(v)
        }
    }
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
