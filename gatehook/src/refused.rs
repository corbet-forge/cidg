//! What the exchange check refused and has not passed since: `<state>/gate/refused.json`, one entry per gate key with the
//! time and the reason (which names no found value). A refusal is otherwise one line in a log that nobody reads;
//! `cidg-flag-probe` exports the number of entries.
use crate::{check, clock};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

fn file(state: &Path) -> PathBuf {
    state.join("gate/refused.json")
}

fn read(state: &Path) -> std::io::Result<Map<String, Value>> {
    match std::fs::read_to_string(file(state)) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e),
    }
}

/// The number of refused repositories; `None` when the file is there and cannot be read.
pub fn count(state: &Path) -> Option<usize> {
    read(state).ok().map(|entries| entries.len())
}

fn write(state: &str, config: &Value, key: &str, why: Option<&str>) -> std::io::Result<()> {
    let path = file(Path::new(state));
    let _held = check::lock(&path.display().to_string())?;
    // a file that cannot be parsed is started over: the refusal at hand matters more
    let before = read(Path::new(state)).unwrap_or_default();
    let mut entries = before.clone();
    // a repository that left the configuration can never pass again
    entries.retain(|name, _| config.get("repos").and_then(|r| r.get(name)).is_some());
    match why {
        Some(why) => {
            entries.insert(
                key.to_owned(),
                json!({"time": clock::now_iso(), "why": why}),
            );
        }
        None => {
            entries.remove(key);
        }
    }
    if entries == before {
        return Ok(());
    }
    let partial = path.with_extension("json.new");
    std::fs::write(&partial, Value::Object(entries).to_string() + "\n")?;
    std::fs::rename(partial, path)
}

/// Writes down that `key` was refused (`why`) or passed (`None`). A failure is said and does not change the call's result.
pub fn note(state: &str, config: &Value, key: &str, why: Option<&str>, err: &mut dyn Write) {
    if let Err(e) = write(state, config, key, why) {
        let _ = writeln!(err, "cidg-hook: {}: {e}", file(Path::new(state)).display());
    }
}
