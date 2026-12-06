//! Coolify templates: parsing, the public service, generated secrets.
use roolify::catalog::{self, TESTED};

#[test]
fn the_bundle_holds_every_curated_template() {
    let all = catalog::list().unwrap();
    assert!(all.len() > 300, "{}", all.len());
    for name in TESTED {
        let t = catalog::find(name)
            .unwrap()
            .unwrap_or_else(|| panic!("{name}"));
        assert!(t.tested);
        assert!(
            catalog::public(&t).is_some(),
            "{name} has no public service"
        );
    }
    assert!(!catalog::find("n8n").unwrap().unwrap().tested);
    assert!(catalog::find("nope").unwrap().is_none());
}

#[test]
fn public_reads_the_bare_fqdn_entry() {
    let t = |n| catalog::find(n).unwrap().unwrap();
    assert_eq!(
        catalog::public(&t("uptime-kuma")),
        Some(("uptime-kuma".into(), 3001))
    );
    // No port in the variable: the template's own port field.
    assert_eq!(
        catalog::public(&t("vaultwarden")),
        Some(("vaultwarden".into(), 80))
    );
    assert_eq!(catalog::public(&t("umami")), Some(("umami".into(), 3000)));
}

#[test]
fn secrets_are_generated_once_per_name() {
    let compose = "services:\n  a:\n    environment:\n      - 'U=$SERVICE_USER_POSTGRES'\n      - 'P=${SERVICE_PASSWORD_POSTGRES}'\n      - 'K=${SERVICE_PASSWORD_64_APP}'\n      - 'H=${SERVICE_HEX_32_KEY}'\n      - 'R=${SERVICE_REALBASE64_64_JWT}'\n      - 'B=${SERVICE_BASE64_128_X}'\n      - SERVICE_FQDN_A_80\n  b:\n    environment:\n      - 'P=${SERVICE_PASSWORD_POSTGRES}'\n      - 'T=${SERVICE_API_KEY}'\n";
    let s: std::collections::BTreeMap<String, String> =
        catalog::secrets(compose).into_iter().collect();
    let keys: Vec<&str> = s.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "SERVICE_BASE64_128_X",
            "SERVICE_HEX_32_KEY",
            "SERVICE_PASSWORD_64_APP",
            "SERVICE_PASSWORD_POSTGRES",
            "SERVICE_REALBASE64_64_JWT",
            "SERVICE_USER_POSTGRES"
        ]
    );
    assert_eq!(s["SERVICE_USER_POSTGRES"].len(), 16);
    assert_eq!(s["SERVICE_PASSWORD_POSTGRES"].len(), 32);
    assert_eq!(s["SERVICE_PASSWORD_64_APP"].len(), 64);
    assert_eq!(s["SERVICE_BASE64_128_X"].len(), 128);
    assert!(s["SERVICE_PASSWORD_POSTGRES"]
        .chars()
        .all(|c| c.is_ascii_alphanumeric()));
    assert_eq!(s["SERVICE_HEX_32_KEY"].len(), 32);
    assert!(s["SERVICE_HEX_32_KEY"]
        .chars()
        .all(|c| c.is_ascii_hexdigit()));
    // Real base64 of 64 bytes.
    assert_eq!(s["SERVICE_REALBASE64_64_JWT"].len(), 88);
    let again: std::collections::BTreeMap<String, String> =
        catalog::secrets(compose).into_iter().collect();
    assert_ne!(
        s["SERVICE_PASSWORD_POSTGRES"],
        again["SERVICE_PASSWORD_POSTGRES"]
    );
}

#[test]
fn url_vars_cover_fqdn_and_url_forms() {
    let compose = "services:\n  a:\n    environment:\n      - SERVICE_FQDN_A_3000\n      - 'D=${SERVICE_FQDN_A}'\n      - 'U=${SERVICE_URL_B}'\n";
    let mut v = catalog::url_vars(compose, "http://blog.1-2-3-4.sslip.io");
    v.sort();
    // The templates read FQDN as a URL, scheme included.
    let host = "http://blog.1-2-3-4.sslip.io".to_string();
    let url = "http://blog.1-2-3-4.sslip.io".to_string();
    assert_eq!(
        v,
        [
            ("SERVICE_FQDN_A".to_string(), host.clone()),
            ("SERVICE_FQDN_A_3000".to_string(), host),
            ("SERVICE_URL_B".to_string(), url),
        ]
    );
}

#[test]
fn normalize_strips_coolify_only_keys() {
    let compose = "services:\n  a:\n    image: x\n    exclude_from_hc: true\n    volumes:\n      - 'memos/:/var/opt/memos'\n      - './conf/:/conf'\n";
    let out = catalog::normalize(compose).unwrap();
    assert!(!out.contains("exclude_from_hc"));
    assert!(out.contains("memos:/var/opt/memos"), "{out}");
    assert!(out.contains("./conf/:/conf"));
    assert!(out.contains("image: x"));
}

#[test]
fn the_override_declares_named_volumes_only() {
    let compose = "services:\n  a:\n    image: x\n    volumes:\n      - 'uptime-kuma-data:/app/data'\n      - './conf:/conf'\n      - '/srv:/srv:ro'\n      - 'memos/:/var/opt/memos'\n      - type: volume\n        source: cache\n        target: /cache\n";
    let out = roolify::compose::override_file(compose, "kuma", Some("a")).unwrap();
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&out).unwrap();
    let vols: Vec<&str> = doc["volumes"]
        .as_mapping()
        .unwrap()
        .keys()
        .map(|k| k.as_str().unwrap())
        .collect();
    assert_eq!(vols, ["cache", "uptime-kuma-data"]);
}

#[test]
fn project_env_layers_defaults_urls_then_the_apps_own_vars() {
    // umami reads $POSTGRES_DB, which only `${POSTGRES_DB:-umami}` defines.
    let compose = "services:\n  a:\n    environment:\n      - 'URL=postgres://x@db/$POSTGRES_DB'\n      - SERVICE_FQDN_A_80\n  db:\n    environment:\n      - 'POSTGRES_DB=${POSTGRES_DB:-umami}'\n      - 'MODE=${MODE:-prod}'\n      - 'EMPTY=${EMPTY:-}'\n";
    let env = catalog::project_env(
        compose,
        Some("http://a.example.com"),
        vec![("MODE".into(), "dev".into())],
    );
    assert_eq!(
        env,
        vec![
            ("POSTGRES_DB".to_string(), "umami".to_string()),
            ("MODE".to_string(), "dev".to_string()),
            ("EMPTY".to_string(), String::new()),
            (
                "SERVICE_FQDN_A_80".to_string(),
                "http://a.example.com".to_string()
            ),
        ]
    );
}

#[test]
fn env_file_quotes_values_compose_would_misread() {
    use roolify::compose::env_file;
    let v = |k: &str, x: &str| (k.to_string(), x.to_string());
    assert_eq!(env_file(&[v("A", "plain $x")]), "A='plain $x'\n");
    // A trailing backslash would end a single-quoted value early.
    assert_eq!(env_file(&[v("B", "C:\\data\\")]), "B=\"C:\\\\data\\\\\"\n");
}

#[test]
fn compose_settings_never_reach_the_env_file() {
    let env = catalog::project_env(
        "services:\n  a:\n    image: x\n",
        None,
        vec![
            ("COMPOSE_FILE".into(), "evil.yaml".into()),
            ("KEEP".into(), "1".into()),
        ],
    );
    assert_eq!(env, vec![("KEEP".to_string(), "1".to_string())]);
}

#[test]
fn only_the_routed_service_joins_the_shared_network() {
    // Compose adds each service's name as an alias on every network it
    // joins: two apps with a `postgres` service on `roolify` would answer
    // for each other.
    let compose = "services:\n  web:\n    image: x\n  postgres:\n    image: y\n";
    let out = roolify::compose::override_file(compose, "blog", Some("web")).unwrap();
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&out).unwrap();
    assert_eq!(
        doc["services"]["web"]["networks"]["roolify"]["aliases"][0],
        "blog-web"
    );
    assert!(
        doc["services"]["postgres"].get("networks").is_none(),
        "{out}"
    );
    assert_eq!(doc["services"]["postgres"]["labels"]["roolify.app"], "blog");
    let none = roolify::compose::override_file(compose, "blog", None).unwrap();
    assert!(!none.contains("aliases"), "{none}");
}

#[test]
fn templates_name_their_vendored_logo() {
    let all = catalog::list().unwrap();
    let logo = |n: &str| all.iter().find(|e| e.name == n).unwrap().logo.clone();
    let kuma = logo("uptime-kuma").expect("uptime-kuma has a logo");
    assert_eq!(kuma, "uptime-kuma.svg");
    assert!(catalog::logo(&kuma).is_some());
    // The vendor script got a 404 for peertube's logo: no file, no logo.
    assert_eq!(logo("peertube"), None);
    let t = catalog::find("uptime-kuma").unwrap().unwrap();
    assert_eq!(t.logo.as_deref(), Some("uptime-kuma.svg"));
    assert!(catalog::logo("../secret").is_none());
    assert!(catalog::logo("nope.svg").is_none());
}

#[test]
fn the_override_caps_each_services_log_unless_it_sets_its_own() {
    let compose = "services:\n  web:\n    image: nginx\n  db:\n    image: postgres\n    logging:\n      driver: syslog\n";
    let out = roolify::compose::override_file(compose, "blog", Some("web")).unwrap();
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&out).unwrap();
    let web = &doc["services"]["web"]["logging"];
    assert_eq!(web["driver"].as_str(), Some("json-file"), "{out}");
    assert_eq!(web["options"]["max-size"].as_str(), Some("10m"));
    assert_eq!(web["options"]["max-file"].as_str(), Some("3"));
    assert!(doc["services"]["db"].get("logging").is_none(), "{out}");
}

#[test]
fn a_logging_set_through_a_merge_key_is_kept() {
    let compose = "x-logging: &logging\n  logging:\n    driver: syslog\nservices:\n  web:\n    image: nginx\n    <<: *logging\n";
    let out = roolify::compose::override_file(compose, "blog", Some("web")).unwrap();
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&out).unwrap();
    assert!(doc["services"]["web"].get("logging").is_none(), "{out}");
}
