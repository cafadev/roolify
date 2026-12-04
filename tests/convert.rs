//! Catalog templates become Apps with components, without Compose.
use roolify::{
    catalog::{self, TESTED},
    convert,
    models::apps::Role,
};

fn template(name: &str) -> catalog::Template {
    catalog::find(name).unwrap().unwrap()
}

#[test]
fn umami_becomes_two_components() {
    let plan = convert::convert(&template("umami"), Some("http://umami.example.com")).unwrap();
    let names: Vec<&str> = plan.components.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["umami", "postgresql"]);
    let (web, db) = (&plan.components[0], &plan.components[1]);
    assert_eq!((web.role, web.port), (Role::Public, 3000));
    assert_eq!(web.image, "ghcr.io/umami-software/umami:3.5.0");
    assert_eq!((db.role, db.port), (Role::Internal, 0));
    assert_eq!(
        db.volumes,
        vec![(
            "postgresql-data".to_string(),
            "/var/lib/postgresql/data".to_string()
        )]
    );
    let url = web.env.iter().find(|(k, _)| k == "DATABASE_URL").unwrap();
    assert!(url.1.contains("$SERVICE_PASSWORD_POSTGRES"), "{url:?}");
    assert!(web.env.contains(&(
        "SERVICE_FQDN_UMAMI_3000".into(),
        "${SERVICE_FQDN_UMAMI_3000}".into()
    )));
    assert!(plan
        .app_vars
        .contains(&("POSTGRES_DB".into(), "umami".into())));
    assert!(plan.app_vars.contains(&(
        "SERVICE_FQDN_UMAMI_3000".into(),
        "http://umami.example.com".into()
    )));
    assert!(plan
        .app_vars
        .iter()
        .any(|(k, v)| k == "SERVICE_PASSWORD_POSTGRES" && v.len() >= 16));
    let adv = roolify::advanced::parse(db.advanced.as_deref().unwrap()).unwrap();
    assert!(adv.healthcheck.is_some());
    let web_adv = roolify::advanced::parse(web.advanced.as_deref().unwrap()).unwrap();
    assert_eq!(web_adv.depends_on, vec!["postgresql"]);
}

#[test]
fn catalog_counts() {
    let all = catalog::list().unwrap();
    let blocked: Vec<String> = all
        .iter()
        .filter(|e| convert::blocked(&template(&e.name)).is_some())
        .map(|e| e.name.clone())
        .collect();
    assert_eq!(all.len(), 359);
    // The 34 of the design, plus espocrm: a service that mounts another
    // service's volumes (volumes_from) cannot share them across components.
    assert_eq!(blocked.len(), 35, "{blocked:?}");
    assert!(blocked.contains(&"espocrm".to_string()));
}

#[test]
fn tested_templates_convert() {
    for name in TESTED {
        let plan = convert::convert(&template(name), None);
        assert!(plan.is_ok(), "{name}: {:?}", plan.err());
    }
}

#[test]
fn supabase_is_blocked_by_the_socket() {
    assert_eq!(
        convert::blocked(&template("supabase")).as_deref(),
        Some("Needs full control of the server (Docker socket).")
    );
}

#[test]
fn config_files_and_folders_are_kept() {
    // A content file becomes a component file; every volume name is valid.
    let all = catalog::list().unwrap();
    let mut files = 0;
    for e in &all {
        let Ok(plan) = convert::convert(&template(&e.name), None) else {
            continue;
        };
        for c in &plan.components {
            files += c.files.len();
            for (name, mount) in &c.volumes {
                assert!(
                    roolify::models::app_volumes::validate_name(name).is_ok(),
                    "{}: {name}",
                    e.name
                );
                assert!(mount.starts_with('/'), "{}: {mount}", e.name);
            }
        }
    }
    assert_eq!(files, 58);
}

#[test]
fn no_component_repeats_a_variable_or_a_file() {
    for e in catalog::list().unwrap() {
        let Ok(plan) = convert::convert(&template(&e.name), None) else {
            continue;
        };
        for c in &plan.components {
            let mut keys: Vec<&str> = c.env.iter().map(|(k, _)| k.as_str()).collect();
            let n = keys.len();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), n, "{} {}: a repeated variable", e.name, c.name);
            let mut paths: Vec<&str> = c.files.iter().map(|(p, _)| p.as_str()).collect();
            let n = paths.len();
            paths.sort_unstable();
            paths.dedup();
            assert_eq!(paths.len(), n, "{} {}: a repeated file", e.name, c.name);
        }
    }
}
