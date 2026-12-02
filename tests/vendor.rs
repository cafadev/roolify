//! The vendored front-end files are the exact releases the plan pins.

use sha2::{Digest, Sha256};

fn sha(path: &str) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn vendored_assets_match_their_pinned_hashes() {
    for (path, want) in [
        (
            "assets/static/vendor/htmx-4.0.2.min.js",
            "fd25ba3fe5e44768756f23862a6daa4f928192199a121e825e882e719bc8aabd",
        ),
        (
            "assets/static/vendor/hx-sse-4.0.2.min.js",
            "650d88a96a017a50ca0e16ffcf8663ca9ebd12a7e2e73ab22086540e5924ce5f",
        ),
        (
            "assets/static/vendor/evoheim-1.0.0.css",
            "237010b4d7c4f210477a4b248c10b00c07b8c49e03002157746fdf241489d4fe",
        ),
    ] {
        assert_eq!(sha(path), want, "{path}");
    }
}
