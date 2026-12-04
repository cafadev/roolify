//! Variable references in component settings, resolved at deploy time
//! the way Compose resolves them: `$NAME`, `${NAME}`, `${NAME:-default}`,
//! `${NAME-default}`, and `$$` for a literal `$`.

use std::collections::BTreeMap;

/// Replace references to names in `vars`. A reference to a name `vars`
/// lacks, with no default, stays as written: `$HOME` in a command is the
/// container shell's business, not the panel's.
#[must_use]
pub fn interpolate(text: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        if let Some(after) = tail.strip_prefix('$') {
            out.push('$');
            rest = after;
        } else if let Some(body) = tail.strip_prefix('{') {
            let Some(end) = body.find('}') else {
                out.push_str(&rest[at..]);
                return out;
            };
            let expr = &body[..end];
            match braced(expr, vars) {
                Some(v) => out.push_str(&v),
                None => out.push_str(&rest[at..at + 2 + end + 1]),
            }
            rest = &body[end + 1..];
        } else {
            let len = name_len(tail);
            match vars.get(&tail[..len]).filter(|_| len > 0) {
                Some(v) => {
                    out.push_str(v);
                    rest = &tail[len..];
                }
                None => {
                    out.push('$');
                    rest = tail;
                }
            }
        }
    }
    out.push_str(rest);
    out
}

fn name_len(s: &str) -> usize {
    let b = s.as_bytes();
    if b.first()
        .is_none_or(|c| !(c.is_ascii_alphabetic() || *c == b'_'))
    {
        return 0;
    }
    b.iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
        .count()
}

/// The value of `NAME`, `NAME:-default` or `NAME-default`, or `None` to
/// keep the reference as written.
fn braced(expr: &str, vars: &BTreeMap<String, String>) -> Option<String> {
    let len = name_len(expr);
    let (name, op) = expr.split_at(len);
    if name.is_empty() {
        return None;
    }
    let value = vars.get(name);
    if op.is_empty() {
        return value.cloned();
    }
    if let Some(default) = op.strip_prefix(":-") {
        return Some(
            value
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| default.into()),
        );
    }
    if let Some(default) = op.strip_prefix('-') {
        return Some(value.cloned().unwrap_or_else(|| default.into()));
    }
    // `${NAME:?error}`: the value when set, else kept as written.
    if op.starts_with(":?") || op.starts_with('?') {
        return value.cloned();
    }
    None
}
