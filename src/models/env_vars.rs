pub use super::_entities::env_vars::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type EnvVars = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

/// An app's env vars, by key. Values stay sealed.
///
/// # Errors
/// Database failure.
pub async fn for_app(db: &DatabaseConnection, app_id: i64) -> Result<Vec<Model>, DbErr> {
    use sea_orm::QueryOrder;
    Entity::find()
        .filter(Column::AppId.eq(app_id))
        .order_by_asc(Column::Key)
        .all(db)
        .await
}

/// Insert or replace one env var.
///
/// # Errors
/// Database failure.
pub async fn upsert(
    db: &DatabaseConnection,
    app_id: i64,
    key: &str,
    sealed: Vec<u8>,
) -> Result<(), DbErr> {
    use sea_orm::ActiveValue::Set;
    let existing = Entity::find()
        .filter(Column::AppId.eq(app_id))
        .filter(Column::Key.eq(key))
        .one(db)
        .await?;
    match existing {
        Some(row) => {
            let mut row: ActiveModel = row.into();
            row.value_sealed = Set(sealed);
            row.update(db).await?;
        }
        None => {
            ActiveModel {
                app_id: Set(app_id),
                key: Set(key.into()),
                value_sealed: Set(sealed),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

/// # Errors
/// Database failure.
pub async fn remove(db: &DatabaseConnection, app_id: i64, key: &str) -> Result<(), DbErr> {
    Entity::delete_many()
        .filter(Column::AppId.eq(app_id))
        .filter(Column::Key.eq(key))
        .exec(db)
        .await?;
    Ok(())
}

use std::sync::LazyLock;

use super::FieldError;

static KEY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Z_][A-Z0-9_]*$").unwrap());

/// # Errors
/// When `key` is not an upper-case shell variable name.
pub fn validate_key(key: &str) -> Result<(), FieldError> {
    if KEY.is_match(key) {
        Ok(())
    } else {
        Err(FieldError(
            "Use upper-case letters, digits and _, not starting with a digit.",
        ))
    }
}

/// What the editor shows instead of a saved value. A line left with it
/// keeps the value.
pub const HIDDEN: &str = "••••••";

/// What saving the editor's text does. Nothing here is saved yet.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Edit {
    /// The variables to write, with their new values.
    pub set: Vec<(String, String)>,
    pub remove: Vec<String>,
}

/// The saved variables as the editor shows them: a line each, no values.
#[must_use]
pub fn as_text(keys: &[String]) -> String {
    keys.iter().map(|k| format!("{k}={HIDDEN}\n")).collect()
}

/// Read the editor's text against the `saved` keys. `known` holds the keys
/// the editor showed when it opened, a line each: only those can be removed,
/// so a variable added meanwhile stays.
///
/// # Errors
/// The first line that cannot be read, by number.
pub fn edit(text: &str, known: &str, saved: &[String]) -> Result<Edit, String> {
    let mut edit = Edit::default();
    let mut seen: Vec<(String, usize)> = Vec::new();
    for Line { number, key, value } in lines(&text.replace("\r\n", "\n"))? {
        let is_saved = saved.contains(&key);
        // An adopted container may have brought a name this form refuses.
        if !is_saved {
            validate_key(&key).map_err(|e| format!("Line {number}, \"{key}\": {e}"))?;
        }
        if let Some((_, first)) = seen.iter().find(|(k, _)| *k == key) {
            return Err(format!("Line {number}: {key} is already on line {first}."));
        }
        match value {
            Some(v) => edit.set.push((key.clone(), v)),
            None if is_saved => {}
            None => {
                return Err(format!(
                    "Line {number}: {key} has no saved value to keep. Write its value."
                ))
            }
        }
        seen.push((key, number));
    }
    edit.remove = known
        .lines()
        .filter(|k| saved.iter().any(|s| s == k) && !seen.iter().any(|(s, _)| s == k))
        .map(String::from)
        .collect();
    Ok(edit)
}

/// One variable of the text; no value when it still shows [`HIDDEN`].
struct Line {
    number: usize,
    key: String,
    value: Option<String>,
}

/// The variables of `.env` text. An unquoted value is taken as it is, `#`
/// included; a quoted one can span lines.
fn lines(text: &str) -> Result<Vec<Line>, String> {
    let mut out = Vec::new();
    let mut rest = text;
    let mut number = 1;
    while !rest.is_empty() {
        let (line, mut after) = rest.split_once('\n').unwrap_or((rest, ""));
        let mut taken = 1;
        if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!(
                    "Line {number}: write it as KEY=value. Put a value of several lines in quotes."
                ));
            };
            let key = key.trim();
            let key = key.strip_prefix("export ").unwrap_or(key).trim();
            let value = value.trim();
            let value = if let Some(quote) =
                value.chars().next().filter(|c| matches!(c, '"' | '\''))
            {
                // From the quote on, past the end of this line.
                let body = rest.split_once(quote).map_or("", |(_, b)| b);
                let (value, tail) = quoted(body, quote)
                    .ok_or_else(|| format!("Line {number}: the quote of {key} never closes."))?;
                taken += body[..body.len() - tail.len()].matches('\n').count();
                let (note, next) = tail.split_once('\n').unwrap_or((tail, ""));
                if !note.trim().is_empty() && !note.trim_start().starts_with('#') {
                    return Err(format!(
                        "Line {number}: {key} has text after its closing quote."
                    ));
                }
                after = next;
                Some(value)
            } else {
                (value != HIDDEN).then(|| value.to_string())
            };
            out.push(Line {
                number,
                key: key.to_string(),
                value,
            });
        }
        rest = after;
        number += taken;
    }
    Ok(out)
}

/// The value up to its closing `quote`, and what follows it. Double quotes
/// read `\n`, `\"` and `\\`; single quotes take everything as it is.
fn quoted(body: &str, quote: char) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut chars = body.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Some((value, &body[i + 1..]));
        }
        let escaped = (c == '\\' && quote == '"')
            .then(|| match chars.peek() {
                Some((_, 'n')) => Some('\n'),
                Some((_, e @ ('"' | '\\'))) => Some(*e),
                _ => None,
            })
            .flatten();
        if escaped.is_some() {
            chars.next();
        }
        value.push(escaped.unwrap_or(c));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(text: &str) -> Vec<(String, String)> {
        edit(text, "", &[]).unwrap().set
    }

    fn one(text: &str) -> String {
        let mut all = set(text);
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0).1
    }

    fn refused(text: &str) -> String {
        edit(text, "", &["SAVED".into()]).unwrap_err()
    }

    #[test]
    fn an_unquoted_value_is_taken_as_it_is() {
        assert_eq!(one("A=p#ss=w\"o'rd ${B}"), "p#ss=w\"o'rd ${B}");
        assert_eq!(one("  export A = b c  "), "b c");
        assert_eq!(one("A="), "");
        assert_eq!(one("A={\"k\": 1}"), "{\"k\": 1}");
    }

    #[test]
    fn blank_lines_and_comments_are_skipped() {
        let all = set("\n# note A=1\nA=1\n\nB=2\n");
        assert_eq!(all, [("A".into(), "1".into()), ("B".into(), "2".into())]);
    }

    #[test]
    fn a_quoted_value_can_span_lines_and_escape() {
        let all = set("K=\"one\r\ntwo\" # note\r\nB=2");
        assert_eq!(
            all,
            [("K".into(), "one\ntwo".into()), ("B".into(), "2".into())]
        );
        assert_eq!(one(r#"A="x\ny \"q\" \\ \d""#), "x\ny \"q\" \\ \\d");
        assert_eq!(one(r"A='x\n #'"), r"x\n #");
        assert_eq!(
            one("A=\"••••••\""),
            "••••••",
            "quoted, the dots are a value"
        );
    }

    #[test]
    fn a_line_it_cannot_read_is_named_by_number() {
        assert!(refused("A=\"1\n2\"\nnope").starts_with("Line 3:"));
        assert!(refused("A=1\nB=\"x").starts_with("Line 2: the quote of B never closes"));
        assert!(refused("A='x' y").contains("after its closing quote"));
        assert!(refused("A=1\nA=2").contains("already on line 1"));
        assert!(refused("low=1").contains("upper-case"));
        assert!(refused("NEW=••••••").contains("no saved value"));
    }

    #[test]
    fn only_what_the_editor_showed_is_removed() {
        let saved = ["A".to_string(), "B".into(), "low".into()];
        let e = edit("low=••••••\nA=2", "A\r\nB\r\nGONE\r\nlow", &saved).unwrap();
        assert_eq!(e.set, [("A".into(), "2".into())]);
        assert_eq!(e.remove, ["B"]);
        assert_eq!(edit("", "A", &saved).unwrap().remove, ["A"]);
        // What it shows saves back to nothing.
        let same = edit(&as_text(&saved), &saved.join("\n"), &saved).unwrap();
        assert_eq!(same, Edit::default());
    }
}
