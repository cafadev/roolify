//! Watch paths: globs, one per line, that a push must change a file under
//! to deploy. A plain folder name counts for everything under it.

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// The non-empty lines, trimmed.
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty())
}

/// Compile the patterns. `*` stays within a folder; `**` crosses them.
///
/// # Errors
/// The first pattern that is not a glob, worded for the form.
pub fn parse(text: &str) -> Result<GlobSet, String> {
    let mut set = GlobSetBuilder::new();
    for line in lines(text) {
        if line.starts_with('!') {
            return Err(format!(
                "{line}: Exclusions are not supported. List the paths that should deploy."
            ));
        }
        let p = line.trim_start_matches("./").trim_start_matches('/');
        let folder = format!("{}/**", p.trim_end_matches('/'));
        for pat in [p, folder.as_str()] {
            let glob = GlobBuilder::new(pat)
                .literal_separator(true)
                .build()
                .map_err(|e| format!("{line} is not a glob: {}", e.kind()))?;
            set.add(glob);
        }
    }
    set.build().map_err(|e| e.to_string())
}

/// Whether any of `files` falls under the patterns.
#[must_use]
pub fn touches<'a>(set: &GlobSet, files: impl IntoIterator<Item = &'a str>) -> bool {
    files.into_iter().any(|f| set.is_match(f))
}
