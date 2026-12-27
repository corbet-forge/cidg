//! The replication list of the bridge's `/hooks/replicate`: the forge paths whose content replication covers them.
//!
//! The content replication covers only the repositories that have a destination without a live native mirror. A push to
//! any other repository starts a job that ends with nothing to do, so the bridge drops those pushes at the hook. The list
//! is DERIVED here, by the same rules the replication runs (`replicated` is the pure form of that function), so the two
//! never disagree about what is covered.
use crate::settings::Settings;
use crate::Result;
use pyjson::truthy;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// The three fact files of the infrastructure tree, parsed.
pub struct Facts {
    /// The forge declaration (`repositories`: the visibility of every declared repository).
    pub state: Value,
    /// The extra repositories of the replication: `{name: {"ci", "locations": {forge: path}, ...}}`.
    pub repositories: Value,
    /// The placement (`native.repositories`: the destinations with a live native mirror).
    pub placement: Value,
}

fn locations(entry: &Value, what: &str) -> Result<Map<String, Value>> {
    entry
        .get("locations")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("{what} has no `locations` object"))
}

/// The forge paths of the repositories the replication covers, sorted without case (ties by spelling), spelled as the forge does.
pub fn replicated(settings: &Settings, facts: &Facts) -> Result<Vec<String>> {
    let extra = facts
        .repositories
        .as_object()
        .ok_or("the repositories file is not an object")?;
    facts
        .state
        .get("repositories")
        .and_then(Value::as_object)
        .ok_or("the forge state has no `repositories` object")?;
    let native = facts
        .placement
        .get("native")
        .and_then(|n| n.get("repositories"))
        .and_then(Value::as_array)
        .ok_or("the placement has no native.repositories list")?;

    // the core repositories first, then the file's: an entry of the file replaces the core's of the same name in place
    type Entry = (String, (String, Map<String, Value>));
    let mut merged: Vec<Entry> = Vec::new();
    for (name, path) in &settings.core {
        let mut locations = Map::new();
        locations.insert("forgejo".into(), path.clone().into());
        locations.insert("gitlab".into(), path.clone().into());
        merged.push((name.clone(), (settings.core_ci.clone(), locations)));
    }
    for (name, entry) in extra {
        let ci = entry
            .get("ci")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{name} has no `ci`"))?
            .to_owned();
        let value = (ci, locations(entry, name)?);
        match merged.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = value,
            None => merged.push((name.clone(), value)),
        }
    }

    // the live native mirrors per forge path
    let mut live: Vec<(&str, Vec<&str>)> = Vec::new();
    for row in native {
        let path = row
            .get("path")
            .and_then(Value::as_str)
            .ok_or("a placement row has no path")?;
        let mut providers = Vec::new();
        for d in row
            .get("destinations")
            .and_then(Value::as_array)
            .ok_or("a placement row has no destinations")?
        {
            let hold_none = d.get("hold").is_none_or(Value::is_null);
            let remote = d.get("remote_name").is_some_and(|v| !v.is_null());
            let absent = d.get("absent").is_some_and(truthy);
            if hold_none && remote && !absent {
                providers.push(
                    d.get("provider")
                        .and_then(Value::as_str)
                        .ok_or("a destination has no provider")?,
                );
            }
        }
        match live.iter_mut().find(|(p, _)| *p == path) {
            Some(slot) => slot.1 = providers,
            None => live.push((path, providers)),
        }
    }

    let mut covered: BTreeSet<String> = BTreeSet::new();
    for (_, (ci, locations)) in &merged {
        // profile repositories (a dot-named location) are not mirrored raw: their writes are not scheduled
        let dotted = locations.values().any(|p| {
            p.as_str()
                .is_some_and(|p| p.rsplit('/').next().unwrap_or("").starts_with('.'))
        });
        if dotted {
            continue;
        }
        let primary = settings
            .primary
            .iter()
            .find(|(k, _)| k == ci)
            .map(|(_, v)| v.as_str())
            .ok_or_else(|| format!("`replicate.primary` has no entry for the ci {ci:?}"))?;
        let forgejo = locations
            .get("forgejo")
            .and_then(Value::as_str)
            .ok_or("a repository has no forgejo location")?;
        let have: &[&str] = live
            .iter()
            .find(|(p, _)| *p == forgejo)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[]);
        // a destination the placement holds is never written
        let held = held_destinations(native, forgejo);
        if locations
            .keys()
            .any(|f| f != primary && !have.contains(&f.as_str()) && !held.contains(f.as_str()))
        {
            covered.insert(forgejo.to_owned());
        }
    }
    let mut paths: Vec<String> = covered.into_iter().collect();
    paths.sort_by(|a, b| (a.to_lowercase(), a.as_str()).cmp(&(b.to_lowercase(), b.as_str())));
    Ok(paths)
}

/// The forges the placement holds for `path` (compared without case): a held destination, and every outside forge of a
/// held row. A later row of the same path with a hold replaces an earlier one.
fn held_destinations<'a>(native: &'a [Value], path: &str) -> BTreeSet<&'a str> {
    let set = |v: &Value| !v.is_null();
    let path = path.to_lowercase();
    let mut held = BTreeSet::new();
    for row in native {
        if row["path"].as_str().map(str::to_lowercase) != Some(path.clone()) {
            continue;
        }
        let mut of_row: BTreeSet<&str> = row["destinations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d.get("hold").is_some_and(set))
            .filter_map(|d| d["provider"].as_str())
            .collect();
        if row.get("hold").is_some_and(set) {
            // as the replication does it: a held row holds these, whatever its destinations say
            of_row = ["gitlab", "bitbucket", "github"].into();
        }
        if !of_row.is_empty() {
            held = of_row;
        }
    }
    held
}

/// The file's text: a JSON array, one entry per line. An empty list is refused, never written.
pub fn render(names: &[String]) -> Result<String> {
    if names.is_empty() {
        return Err("forge-bridge-replicate-render: the replication covers no repository; refusing to write an empty list".into());
    }
    let flat = pyjson::Dump {
        indent: None,
        sort_keys: false,
        ensure_ascii: true,
    };
    let lines: Vec<String> = names
        .iter()
        .map(|n| format!("  {}", pyjson::dumps_with(&Value::String(n.clone()), flat)))
        .collect();
    Ok(format!("[\n{}\n]\n", lines.join(",\n")))
}
