//! The write gate's three files, derived from the forge: `gate-config.json`, `orgs.json`, `enqueue.json`.
//!
//! The gate's repository set is DERIVED, never listed by hand: every forge primary that is not somebody else's project
//! (the placement's `contributed`), not matched by the derive policy's `exclude` patterns, not on the skip lists, not held
//! and not empty. Per repository the gate gets the primary's description and visibility (and its website and topics, where
//! it has them, unless the catalog's `skip_words` names its owner or the repository), the lane `bulk` and its source
//! path. The gate key is the outside copy's name; the source is the forge primary's CURRENT name, so a repository renamed
//! on the forge keeps its existing key (the old source is resolved through the forge's redirect).
//!
//! The catalog's `held` repositories get no new entry. One whose entry, under that same name, already stands in the
//! template keeps it exactly as it is. Anything else that drops the repository (a placement hold, an exclude, ...) wins
//! over that: the entry goes, and the render says so.
//!
//! A rename of a due batch gets a row in `renames` while its old or new name is a forge primary; where the forge was
//! renamed first, the copy's entry takes the new name with the row.
//!
//! Rendering refuses (an `Err`) when two entries would write the same outside name, when a source is not declared by the
//! forge state (explicitly, or by the declaration's default: a private primary under a declared organisation), when a key
//! that differs from its source is neither in a due rename nor in the catalog's `former_names`, or when a `keep` key is
//! not a rendered repository.
use crate::forge::Forge;
use crate::settings::Settings;
use crate::text::{fnmatch, is_alnum};
use crate::Result;
use pyjson::{py_repr, truthy};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// What the renderer reads besides the forge.
pub struct Inputs<'a> {
    pub settings: &'a Settings,
    /// The forge's address in this run (a repository whose fork URL starts with it is on this forge).
    pub forge_url: &'a str,
    /// The catalog: budgets, organisations and their expected state, `ramp`, `skip_owners`, `skip_repositories`,
    /// `held`, `renames` (the due batches), `keep`, `diverged`, `own_identities`, `hold_tags`.
    pub catalog: &'a Value,
    /// The forge declaration (organizations, personal_namespaces, repositories).
    pub declaration: &'a Value,
    /// The daily placement document: `contributed`, `derive.exclude`, and the rows with their holds.
    pub placement: &'a Value,
    /// The gate configuration as it stands (its `repos` are the previous bindings, the rest is carried over).
    pub template: &'a Value,
    /// The text of the rename batch of that name (`old<TAB>new` per line).
    pub renames: &'a dyn Fn(&str) -> Result<String>,
}

#[derive(Debug)]
pub struct Rendered {
    /// File name and text, in the order they are written.
    pub files: Vec<(String, String)>,
    /// The gate keys, in rendered order.
    pub repos: Vec<String>,
    pub skipped: BTreeMap<String, u64>,
    /// What a person should read: a catalog-held repository whose standing entry another reason removed.
    pub notes: Vec<String>,
}

fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

fn lower_set(value: Option<&Value>) -> HashSet<String> {
    value
        .and_then(Value::as_object)
        .map(|m| m.keys().map(|k| k.to_lowercase()).collect())
        .unwrap_or_default()
}

/// The forge repository path named by a gate entry's source (`<prefix><owner>/<name>.git`).
fn source_repo(source: &str, prefix: &str) -> std::result::Result<String, String> {
    let invalid = || {
        format!(
            "github-gate-render: invalid source path: {}",
            py_repr(&Value::String(source.to_owned()))
        )
    };
    let repo = source
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(".git"))
        .ok_or_else(invalid)?;
    if repo.matches('/').count() != 1 || repo.split('/').any(str::is_empty) {
        return Err(invalid());
    }
    Ok(repo.to_owned())
}

/// `{lowercase path: hold text}` of the repositories whose row holds the repository as a whole (a hold on one destination
/// holds only that destination). An explicit, unheld GitHub destination on the row lifts it.
pub fn held_repositories(placement: &Value) -> Result<HashMap<String, String>> {
    let mut held = HashMap::new();
    let rows = match get(placement, "repositories") {
        None => return Ok(held),
        Some(Value::Array(rows)) => rows,
        Some(_) => return Err("the placement's `repositories` is not a list".into()),
    };
    for row in rows {
        let hold = match get(row, "hold") {
            Some(v) if truthy(v) => v.as_str().ok_or("a hold is not text")?.trim().to_owned(),
            _ => String::new(),
        };
        let mut explicit = false;
        if let Some(destinations) = get(row, "destinations") {
            for d in destinations
                .as_array()
                .ok_or("`destinations` is not a list")?
            {
                if get(d, "provider").and_then(Value::as_str) == Some("github")
                    && !get(d, "absent").is_some_and(truthy)
                    && !get(d, "hold").is_some_and(truthy)
                {
                    explicit = true;
                }
            }
        }
        if !hold.is_empty() && !explicit {
            let path = get(row, "path")
                .and_then(Value::as_str)
                .ok_or("a placement row has no path")?;
            held.insert(path.to_lowercase(), hold);
        }
    }
    Ok(held)
}

/// The gate's `renames` rows of the due batches whose old or new name is a forge primary, in batch and file order.
fn due_renames(
    inputs: &Inputs,
    primaries_by_lower: &HashMap<String, String>,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let batches = match get(inputs.catalog, "renames") {
        None => return Ok(rows),
        Some(Value::Array(b)) => b,
        Some(_) => return Err("the catalog's `renames` is not a list".into()),
    };
    for batch in batches {
        let batch = batch.as_str().ok_or("a rename batch is not text")?;
        if !is_alnum(batch) {
            return Err(format!(
                "renames: batch '{batch}' must be letters and digits"
            ));
        }
        let text = (inputs.renames)(batch)?;
        for line in pyjson::splitlines(&text) {
            if line.trim().is_empty() {
                continue;
            }
            let mut parts = line.split('\t');
            let (Some(old), Some(new), None) = (parts.next(), parts.next(), parts.next()) else {
                return Err(format!(
                    "renames: the line {line:?} of batch {batch} is not `old<TAB>new`"
                ));
            };
            if let Some(from) = primaries_by_lower.get(&old.to_lowercase()) {
                let mut row = Map::new();
                row.insert("batch".into(), batch.into());
                row.insert("from".into(), from.clone().into());
                row.insert("to".into(), new.into());
                rows.push(Value::Object(row));
            } else if primaries_by_lower.contains_key(&new.to_lowercase()) {
                // the forge was renamed first: the copy still carries the old name
                let mut row = Map::new();
                row.insert("batch".into(), batch.into());
                row.insert("from".into(), old.into());
                row.insert("to".into(), new.into());
                rows.push(Value::Object(row));
            }
        }
    }
    Ok(rows)
}

/// Refuse duplicate outside names, a name a rename or move left behind (`former` names the ones that may differ from
/// their source) and sources the forge declaration does not have.
fn check_entries(
    entries: &[(String, Value, String)],
    listed: &[Value],
    declaration: &Value,
    prefix: &str,
    former: &HashSet<String>,
) -> Result<()> {
    let mut seen: HashMap<String, (String, String)> = HashMap::new();
    for (key, _, source) in entries {
        let lower = key.to_lowercase();
        if let Some(other) = seen.get(&lower) {
            return Err(format!(
                "github-gate-render: two entries would write to the same GitHub name {}: {} (source {}) and {} (source {})",
                py_repr(&Value::String(key.clone())),
                py_repr(&Value::String(other.0.clone())),
                other.1,
                py_repr(&Value::String(key.clone())),
                source
            ));
        }
        seen.insert(lower, (key.clone(), source.clone()));
    }
    for (key, _, source) in entries {
        let path = source_repo(source, prefix)?;
        if key.to_lowercase() != path.to_lowercase() && !former.contains(&key.to_lowercase()) {
            return Err(format!(
                "github-gate-render: {} is not the name of its source {path}: a rename or move left its row behind (take the row out, or declare the name in `former_names` of configs/ci/github-gate.json when the GitHub copy still carries it)",
                py_repr(&Value::String(key.clone()))
            ));
        }
    }
    let mut owners: HashSet<String> = get(declaration, "organizations")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(Value::Array(personal)) = get(declaration, "personal_namespaces") {
        owners.extend(personal.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    let declared = get(declaration, "repositories").and_then(Value::as_object);
    let mut live: HashMap<String, &Value> = HashMap::new();
    for repo in listed {
        let name = get(repo, "full_name")
            .and_then(Value::as_str)
            .ok_or("a repository of the search has no full_name")?;
        live.insert(name.to_lowercase(), repo);
    }
    for (key, _, source) in entries {
        let path = source_repo(source, prefix)?;
        let owner = path.split('/').next().unwrap_or("");
        if !owners.contains(owner) {
            return Err(format!(
                "github-gate-render: source {path} of {key} belongs to {owner}, which configs/forge/forge-state.json does not declare"
            ));
        }
        let primary = live.get(&path.to_lowercase());
        if !declared.is_some_and(|d| d.contains_key(&path)) {
            // An undeclared repository is expected private by the declaration; a public one must be named there.
            if primary.is_none_or(|p| !get(p, "private").is_some_and(truthy)) {
                return Err(format!(
                    "github-gate-render: source {path} of {key} names a repository configs/forge/forge-state.json does not have"
                ));
            }
        } else if primary.is_none() {
            return Err(format!(
                "github-gate-render: source {path} of {key} is not a current forge primary (configs/forge/forge-state.json)"
            ));
        }
    }
    Ok(())
}

fn str_of<'a>(repo: &'a Value, key: &str) -> Result<&'a str> {
    get(repo, key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("a repository of the search has no text `{key}`"))
}

/// Renders the three files.
pub fn render(inputs: &Inputs, forge: &Forge) -> Result<Rendered> {
    let settings = inputs.settings;
    let catalog = inputs.catalog;
    let placement = inputs.placement;

    let mut contributed: HashSet<String> = HashSet::new();
    if let Some(items) = get(placement, "contributed") {
        for item in items.as_array().ok_or("`contributed` is not a list")? {
            if let Some(forks) = get(item, "forks") {
                for fork in forks.as_array().ok_or("`forks` is not a list")? {
                    let fork = fork.as_str().ok_or("a fork is not text")?;
                    if fork.starts_with(inputs.forge_url)
                        || settings
                            .forge_hosts
                            .iter()
                            .any(|h| fork.contains(h.as_str()))
                    {
                        let tail = fork
                            .splitn(4, '/')
                            .nth(3)
                            .ok_or_else(|| format!("the fork {fork:?} has no path"))?;
                        contributed
                            .insert(tail.strip_suffix(".git").unwrap_or(tail).to_lowercase());
                    }
                }
            }
        }
    }
    let exclude: Vec<String> = match get(placement, "derive").and_then(|d| get(d, "exclude")) {
        None => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or("an exclude pattern is not text")
            })
            .collect::<std::result::Result<_, _>>()?,
        Some(_) => return Err("`derive.exclude` is not a list".into()),
    };
    let skip_owners: HashSet<String> = get(catalog, "skip_owners")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let skip_repositories = lower_set(get(catalog, "skip_repositories"));
    // owners and repositories whose copies keep their own website and topics
    let skip_words = lower_set(get(catalog, "skip_words"));
    let held_catalog = lower_set(get(catalog, "held"));
    let held = held_repositories(placement)?;
    let template_repos = get(inputs.template, "repos").and_then(Value::as_object);

    let listed = forge.primaries()?;
    let mut by_lower: HashMap<String, String> = HashMap::new();
    for repo in &listed {
        let name = str_of(repo, "full_name")?;
        by_lower.insert(name.to_lowercase(), name.to_owned());
    }

    let renames = due_renames(inputs, &by_lower)?;
    let side = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
    // A copy which the gate renames after the forge: its key is the new name, never a second copy beside the old one.
    let renamed_copy: HashMap<String, String> = renames
        .iter()
        .map(|row| (side(row, "from").to_lowercase(), side(row, "to")))
        .filter(|(from, _)| !by_lower.contains_key(from))
        .collect();

    // Keep the outside copy's existing key when its previous forge source now redirects to a current primary.
    let mut bindings: HashMap<String, Vec<String>> = HashMap::new();
    for (key, entry) in template_repos.into_iter().flatten() {
        let Value::Object(entry) = entry else {
            continue;
        };
        let source = match entry.get("source") {
            None => "",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Err("a source in the gate configuration is not text".into()),
        };
        let Ok(old_path) = source_repo(source, &settings.source_prefix) else {
            continue;
        };
        let mut target = by_lower.get(&old_path.to_lowercase()).cloned();
        if target.is_none() {
            if let Some(resolved) = forge.resolve_source(&old_path)? {
                target = by_lower.get(&resolved.to_lowercase()).cloned();
            }
        }
        if let Some(target) = target {
            bindings.entry(target).or_default().push(key.clone());
        }
    }

    let standing: HashMap<String, (&String, &Value)> = template_repos
        .into_iter()
        .flatten()
        .map(|(key, entry)| (key.to_lowercase(), (key, entry)))
        .collect();
    let mut carried: Vec<(String, Value)> = Vec::new();
    let mut notes = Vec::new();
    let mut skipped: BTreeMap<String, u64> = BTreeMap::new();
    let mut entries: Vec<(String, Value, String)> = Vec::new();
    let mut sorted: Vec<&Value> = listed.iter().collect();
    sorted.sort_by_key(|r| {
        str_of(r, "full_name")
            .map(str::to_lowercase)
            .unwrap_or_default()
    });
    for repo in sorted {
        let path = str_of(repo, "full_name")?;
        let lower = path.to_lowercase();
        let owner = path.split('/').next().unwrap_or("");
        let throwaway = match get(repo, "topics") {
            Some(v) if truthy(v) => {
                let mut found = false;
                for topic in v.as_array().ok_or("`topics` is not a list")? {
                    found |=
                        topic.as_str().ok_or("a topic is not text")?.to_lowercase() == "throwaway";
                }
                found
            }
            _ => false,
        };
        let why = if settings.archive_owners.iter().any(|o| o == owner) {
            Some("archive")
        } else if skip_owners.contains(owner) {
            Some("skip_owners")
        } else if skip_repositories.contains(&lower) {
            Some("skip_repositories")
        } else if contributed.contains(&lower) {
            Some("contributed")
        } else if held.contains_key(&lower) {
            Some("held")
        } else if exclude.iter().any(|p| fnmatch(p, &lower)) {
            Some("excluded")
        } else if get(repo, "empty").is_some_and(truthy) {
            Some("empty")
        } else if get(repo, "mirror").is_some_and(truthy) {
            Some("pull-mirror")
        } else if throwaway {
            // a repository that carries the topic "throwaway" is never mirrored
            Some("throwaway")
        } else if held_catalog.contains(&lower) {
            Some("held_catalog")
        } else {
            None
        };
        // The catalog's hold keeps a standing entry only when nothing else drops the repository.
        if let (Some(why), Some((key, entry))) = (why, standing.get(&lower)) {
            if why == "held_catalog" {
                carried.push(((*key).clone(), (*entry).clone()));
            } else if held_catalog.contains(&lower) {
                notes.push(format!(
                    "github-gate-render: {path} is held in the catalog, and also {why}: its standing entry goes"
                ));
            }
        }
        if let Some(why) = why {
            *skipped.entry(why.to_owned()).or_default() += 1;
            continue;
        }
        let mut keys: Vec<String> = bindings
            .get(path)
            .into_iter()
            .flatten()
            .map(|k| renamed_copy.get(&k.to_lowercase()).unwrap_or(k).clone())
            .collect();
        keys.sort();
        keys.dedup();
        if keys.is_empty() {
            keys.push(path.to_owned());
        }
        let source = format!("{}{path}.git", settings.source_prefix);
        for key in keys {
            entries.push((key, repo.clone(), source.clone()));
        }
    }
    let mut former = lower_set(get(catalog, "former_names"));
    for row in &renames {
        former.insert(side(row, "from").to_lowercase());
        former.insert(side(row, "to").to_lowercase());
    }
    check_entries(
        &entries,
        &listed,
        inputs.declaration,
        &settings.source_prefix,
        &former,
    )?;

    let keep = get(catalog, "keep").and_then(Value::as_object);
    let mut repos: Map<String, Value> = Map::new();
    for (key, repo, source) in &entries {
        let mut entry = Map::new();
        let description = match get(repo, "description") {
            Some(v) if truthy(v) => v.clone(),
            _ => Value::String(String::new()),
        };
        entry.insert("description".into(), description);
        // the primary's website and topics, where it has them: without the key the gate leaves the copy's own alone
        let path = get(repo, "full_name")
            .and_then(Value::as_str)
            .ok_or("a repository of the search has no `full_name`")?
            .to_lowercase();
        let owner = path.split('/').next().unwrap_or_default();
        if !skip_words.contains(owner) && !skip_words.contains(&path) {
            if let Some(website) = get(repo, "website").filter(|v| truthy(v)) {
                entry.insert("homepage".into(), website.clone());
            }
            if let Some(topics) = get(repo, "topics").filter(|v| truthy(v)) {
                entry.insert("topics".into(), topics.clone());
            }
        }
        entry.insert("lane".into(), "bulk".into());
        entry.insert(
            "private".into(),
            Value::Bool(truthy(
                get(repo, "private").ok_or("a repository of the search has no `private`")?,
            )),
        );
        entry.insert("source".into(), source.clone().into());
        if let Some(patterns) = keep.and_then(|k| k.get(key)) {
            let list = match patterns {
                Value::Array(a) => a.clone(),
                Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
                Value::Object(o) => o.keys().map(|k| Value::String(k.clone())).collect(),
                _ => return Err(format!("the `keep` entry of {key} is not a list")),
            };
            entry.insert("keep".into(), Value::Array(list));
        }
        repos.insert(key.clone(), Value::Object(entry));
    }
    for (key, entry) in carried {
        if repos.keys().any(|k| k.to_lowercase() == key.to_lowercase()) {
            return Err(format!(
                "github-gate-render: {} is held with a standing entry, and another source would write to that name",
                py_repr(&Value::String(key))
            ));
        }
        // a declared hold wins over everything: the gate writes nothing to this copy, pushes and words included
        let mut entry = entry;
        if let Some(entry) = entry.as_object_mut() {
            entry.insert("held".into(), true.into());
        }
        repos.insert(key, entry);
    }
    for key in keep.into_iter().flat_map(|k| k.keys()) {
        if !repos.contains_key(key) {
            return Err(format!(
                "github-gate-render: keep names {}, which is not a rendered repository",
                py_repr(&Value::String(key.clone()))
            ));
        }
    }

    let mut budgets: Map<String, Value> = get(catalog, "budgets")
        .and_then(Value::as_object)
        .ok_or("the catalog has no `budgets` object")?
        .clone();
    if let Some(ramp) = get(catalog, "ramp").filter(|v| truthy(v)) {
        let ramp = ramp.as_object().ok_or("`ramp` is not an object")?;
        let mut sorted: Vec<(&String, &Value)> = ramp.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(b.0));
        budgets.insert(
            "new_repos_per_day_by_org".into(),
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
        );
    }
    let mut config: Map<String, Value> = Map::new();
    if let Some(template) = inputs.template.as_object() {
        for (k, v) in template {
            if !matches!(k.as_str(), "repos" | "budgets" | "renames") {
                config.insert(k.clone(), v.clone());
            }
        }
    }
    config.insert(
        "hold_tags".into(),
        get(catalog, "hold_tags")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    );
    config.insert(
        "diverged".into(),
        get(catalog, "diverged")
            .cloned()
            .unwrap_or_else(|| "hold".into()),
    );
    config.insert(
        "own_identities".into(),
        get(catalog, "own_identities")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new())),
    );
    config.insert("budgets".into(), Value::Object(budgets));
    config.insert("repos".into(), Value::Object(repos.clone()));
    if !renames.is_empty() {
        config.insert("renames".into(), Value::Array(renames));
    }
    // a tag the gate pushes to a copy is told to the bridge's own receiver, which then syncs the release (an event, no timer)
    config.insert("sync_hint".into(), settings.sync_hint.clone());
    if let Some(forge) = &settings.forge {
        config.insert("forge".into(), forge.clone());
    }

    let owners: std::collections::BTreeSet<String> = repos
        .keys()
        .map(|p| p.split('/').next().unwrap_or("").to_owned())
        .collect();
    let mut orgs: Map<String, Value> = Map::new();
    for (k, v) in get(catalog, "orgs")
        .and_then(Value::as_object)
        .ok_or("the catalog has no `orgs` object")?
    {
        orgs.insert(k.clone(), v.clone());
    }
    for owner in owners {
        if !orgs.contains_key(&owner) {
            let mut expected = Map::new();
            expected.insert("expected".into(), "normal".into());
            orgs.insert(owner, Value::Object(expected));
        }
    }
    let mut wrapper = Map::new();
    wrapper.insert("orgs".into(), Value::Object(orgs));
    // What is declared never to be copied, for cfrg's settings check: a missing copy of one is no finding.
    let mut never_copy: Vec<String> = skip_repositories.iter().cloned().collect();
    never_copy.sort();
    if !never_copy.is_empty() {
        wrapper.insert("never_copy".into(), never_copy.into());
    }

    let dump = pyjson::Dump {
        indent: Some(1),
        sort_keys: true,
        ensure_ascii: true,
    };
    Ok(Rendered {
        files: vec![
            (
                "gate-config.json".into(),
                pyjson::dumps_with(&Value::Object(config), dump) + "\n",
            ),
            (
                "orgs.json".into(),
                pyjson::dumps_with(&Value::Object(wrapper), dump) + "\n",
            ),
            ("enqueue.json".into(), "[]\n".into()),
        ],
        repos: repos.keys().cloned().collect(),
        skipped,
        notes,
    })
}
