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
        // @xterm/xterm 5.5.0 and @xterm/addon-fit 0.10.0, as npm ships them.
        (
            "assets/static/vendor/xterm-5.5.0.js",
            "1f991ac3b4b283ebf96e60ae23a00a52765dd3a2e46fa6fdda9f1aab032f7495",
        ),
        (
            "assets/static/vendor/xterm-5.5.0.css",
            "ba8e6985669488981ccf40c0cefe3aba80722cb6c92de7ad628b0bd717faf2b6",
        ),
        (
            "assets/static/vendor/addon-fit-0.10.0.js",
            "bdaefa370b1bfc42ee88d46fe6072400902a4d4b2d45cd93438dda9b23c97089",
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
