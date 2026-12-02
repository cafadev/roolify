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
            "assets/static/vendor/evoheim-1.1.0.css",
            "5eb757d03b6dc7e8e04a92273c83b65ad8290ebdda9416fcf774be52a1b8f6ce",
        ),
        (
            "assets/static/fonts/inter-variable.woff2",
            "a28eb6d3ccb534ae0c94ca999371df024aab60b08c3c8a5720ee9e32fa0faaa2",
        ),
        (
            "assets/static/fonts/montserrat-400_700.woff2",
            "6438d7b8ea9c7c3992d5e2fd2afdb1ff948570a3ef0bedae76247b51632960ba",
        ),
    ] {
        assert_eq!(sha(path), want, "{path}");
    }
}
