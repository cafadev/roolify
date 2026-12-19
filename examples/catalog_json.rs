//! Print the one-click services Roolify installs, as JSON for the website:
//! `cargo run --example catalog_json > site/services.json`.
//!
//! The site reads this file instead of deciding again which templates
//! install and what each one runs.

use roolify::{catalog, convert};
use serde_json::json;

fn main() {
    let mut out = Vec::new();
    for e in catalog::list().expect("the catalog bundle parses") {
        if e.blocked.is_some() {
            continue;
        }
        let Some(t) = catalog::find(&e.name).expect("the catalog bundle parses") else {
            continue;
        };
        let Ok(plan) = convert::convert(&t, None) else {
            continue;
        };
        let components: Vec<_> = plan
            .components
            .iter()
            .map(|c| {
                json!({
                    "name": c.name, "image": c.image,
                    "public": c.role == roolify::models::apps::Role::Public,
                    "volumes": c.volumes.len(),
                })
            })
            .collect();
        out.push(json!({
            "name": e.name, "slogan": e.slogan,
            "category": catalog::category(&e.category).1,
            "tested": e.tested, "logo": e.logo, "components": components,
        }));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&out).expect("plain JSON")
    );
}
