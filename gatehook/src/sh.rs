//! The small pieces of shell and `jq` behaviour the two scripts relied on.
use serde_json::Value;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

/// `dirname`: the parent of a path as the coreutils tool prints it (`.` for a bare name, `/` at the top).
pub fn dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() {
            ".".into()
        } else {
            "/".into()
        };
    }
    match trimmed.rfind('/') {
        None => ".".into(),
        Some(i) => {
            let dir = trimmed[..i].trim_end_matches('/');
            if dir.is_empty() {
                "/".into()
            } else {
                dir.into()
            }
        }
    }
}

/// `${text#prefix}` with a literal prefix.
pub fn strip_prefix<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.strip_prefix(prefix).unwrap_or(text)
}

/// `${text%suffix}` with a literal suffix.
pub fn strip_suffix<'a>(text: &'a str, suffix: &str) -> &'a str {
    text.strip_suffix(suffix).unwrap_or(text)
}

/// The exit code a shell reports for a finished child: its code, or 128 plus the signal that ended it.
pub fn code_of(status: ExitStatus) -> i32 {
    match status.code() {
        Some(code) => code,
        None => 128 + status.signal().unwrap_or(0),
    }
}

/// `jq`'s truthiness: everything but `null` and `false`.
pub fn jq_truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

/// What `jq -r` prints for a value: a string as it is, anything else as compact JSON.
pub fn jq_raw(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `$(cat file)`: the file's bytes without trailing newlines.
pub fn cat_substitution(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = std::fs::read(path)?;
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirname_is_coreutils() {
        for (path, want) in [
            ("/state/src/o/r.git", "/state/src/o"),
            ("r.git", "."),
            ("/r", "/"),
            ("/", "/"),
            ("a/b/", "a"),
            ("a//b", "a"),
            ("", "."),
        ] {
            assert_eq!(dirname(path), want, "{path}");
        }
    }

    #[test]
    fn strips_are_literal() {
        assert_eq!(strip_prefix("/state/src/o/r.git", "/state/src/"), "o/r.git");
        assert_eq!(
            strip_prefix("/other/o/r.git", "/state/src/"),
            "/other/o/r.git"
        );
        assert_eq!(strip_suffix("o/r.git", ".git"), "o/r");
        assert_eq!(strip_suffix("o/r", ".git"), "o/r");
    }
}
