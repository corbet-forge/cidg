//! Which repositories have a copy on GitHub: the organisations are listed at an executing fill, the list and the failed
//! creations are kept in the state directory, and from them the gate queues what is missing by itself and says in
//! `status` where each listed repository stands.

use crate::cli::gate::{failure, github};
use crate::gate::{self, Config, Entry, Kind, Queued};
use cfrgl::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

/// GitHub's names are case-insensitive: every key here is lower case.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Copies {
    pub read_at: u64,
    /// The organisations whose list was read.
    pub orgs: BTreeSet<String>,
    /// `org/repo` of every repository listed there, and whether it is private.
    pub repos: BTreeMap<String, bool>,
    /// The same names with the words GitHub lists for them.
    #[serde(default)]
    pub about: BTreeMap<String, About>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct About {
    pub private: bool,
    pub description: String,
    pub homepage: String,
    pub topics: Vec<String>,
    pub archived: bool,
}

/// A creation that failed, with its reason.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Failure {
    pub reason: String,
    pub at: u64,
}

pub(crate) type Failures = BTreeMap<String, Failure>;

fn load<T: Default + serde::de::DeserializeOwned>(dir: &Path, file: &str) -> Result<T> {
    match fs::read_to_string(dir.join(file)) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

fn save<T: Serialize>(dir: &Path, file: &str, value: &T) -> Result<()> {
    fs::create_dir_all(dir)?;
    let partial = dir.join(format!("{file}.new"));
    fs::write(&partial, serde_json::to_string_pretty(value)? + "\n")?;
    fs::rename(partial, dir.join(file))?;
    Ok(())
}

pub(crate) fn load_copies(dir: &Path) -> Result<Copies> {
    load(dir, "copies.json")
}

pub(crate) fn save_copies(dir: &Path, copies: &Copies) -> Result<()> {
    save(dir, "copies.json", copies)
}

/// Every name (lower case) that has had a copy: listed, pushed to or created. What is in it and no longer on GitHub was
/// taken away there, and only a person brings it back (`cfrg gate create`).
pub(crate) type Seen = BTreeSet<String>;

pub(crate) fn load_seen(dir: &Path) -> Result<Seen> {
    load(dir, "seen.json")
}

pub(crate) fn save_seen(dir: &Path, seen: &Seen) -> Result<()> {
    save(dir, "seen.json", seen)
}

pub(crate) fn load_failures(dir: &Path) -> Result<Failures> {
    load(dir, "failed.json")
}

pub(crate) fn save_failures(dir: &Path, failures: &Failures) -> Result<()> {
    save(dir, "failed.json", failures)
}

/// Lists the repositories of every organisation with a listed repository. An organisation that cannot be listed (GitHub
/// hides a flagged one) is left out and nothing is said about its repositories.
pub(crate) fn read(config: &Config, api: &str, token: &str, now: u64) -> (Copies, Vec<Value>) {
    let mut copies = Copies {
        read_at: now,
        ..Copies::default()
    };
    let mut report = Vec::new();
    let orgs: BTreeSet<&str> = config
        .repos
        .keys()
        .filter_map(|name| name.split_once('/').map(|(org, _)| org))
        .collect();
    for org in orgs {
        if config.kill_switch.exists() || config.pace(now).wait_until > now {
            break;
        }
        match list(config, api, token, org) {
            Ok(repos) => {
                copies.orgs.insert(org.to_lowercase());
                for (name, about) in repos {
                    copies.repos.insert(name.clone(), about.private);
                    copies.about.insert(name, about);
                }
            }
            Err(e) => {
                report.push(json!({"org": org, "verdict": format!("copies not listed: {e}")}))
            }
        }
    }
    (copies, report)
}

fn list(config: &Config, api: &str, token: &str, org: &str) -> Result<Vec<(String, About)>> {
    let mut repos = Vec::new();
    for page in 1.. {
        let answer = github(
            config,
            org,
            api,
            token,
            "GET",
            &format!("/orgs/{org}/repos?type=all&per_page=100&page={page}"),
            None,
        )?;
        if answer.status != 200 {
            return Err(failure(format!("GitHub API HTTP {}", answer.status)));
        }
        let rows: Vec<Value> = serde_json::from_slice(&answer.body)
            .map_err(|_| failure("Malformed GitHub repository list"))?;
        let full = rows.len() == 100;
        for row in rows {
            if let Some(name) = row["name"].as_str() {
                let text = |key: &str| row[key].as_str().unwrap_or("").to_owned();
                let topics = row["topics"].as_array().into_iter().flatten();
                let about = About {
                    private: row["private"].as_bool().unwrap_or(true),
                    description: text("description"),
                    homepage: text("homepage"),
                    topics: topics
                        .filter_map(|t| t.as_str().map(str::to_owned))
                        .collect(),
                    archived: row["archived"].as_bool().unwrap_or(false),
                };
                repos.push((format!("{org}/{name}").to_lowercase(), about));
            }
        }
        if !full {
            break;
        }
    }
    Ok(repos)
}

/// Whether the source holds a branch.
pub(crate) fn has_content(source: &Path) -> bool {
    let heads = |dir: &Path| fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some());
    heads(&source.join("refs/heads"))
        || fs::read_to_string(source.join("packed-refs"))
            .is_ok_and(|text| text.contains(" refs/heads/"))
}

/// Queues what needs no push to be due: a listed repository without a copy (as many as today's creation budgets still
/// allow; one whose source is here and empty is left out), and a private copy of a repository that is public. `due` are
/// the names a rename is about to give.
pub(crate) fn enqueue_missing(
    config: &Config,
    copies: &Copies,
    due: &BTreeSet<String>,
    seen: &Seen,
    entries: &[Entry],
    queue: &mut Vec<Queued>,
    now: u64,
) -> Vec<String> {
    let day = now.saturating_sub(gate::DAY);
    let created = |org: Option<&str>| {
        entries
            .iter()
            .filter(|e| e.ts > day && e.kind == Kind::Create && org.is_none_or(|o| e.org == o))
            .count() as u64
    };
    let missing = |name: &str| {
        let lower = name.to_lowercase();
        name.split_once('/')
            .is_some_and(|(org, _)| copies.orgs.contains(&org.to_lowercase()))
            && !copies.repos.contains_key(&lower)
            && !due.contains(&lower)
            && !seen.contains(&lower)
    };
    let mut waiting: BTreeMap<String, u64> = BTreeMap::new();
    for queued in queue
        .iter()
        .filter(|q| missing(&q.repo) && !config.held(&q.repo))
    {
        if let Some((org, _)) = queued.repo.split_once('/') {
            *waiting.entry(org.to_owned()).or_default() += 1;
        }
    }
    let mut added = Vec::new();
    for (name, entry) in &config.repos {
        // nothing is written for a held repository, so it takes no creation slot either
        if config.held(name) || queue.iter().any(|q| &q.repo == name) {
            continue;
        }
        let publish = !entry.private && copies.repos.get(&name.to_lowercase()) == Some(&true);
        if !publish {
            let Some((org, _)) = name.split_once('/') else {
                continue;
            };
            if !missing(name) || (entry.source.exists() && !has_content(&entry.source)) {
                continue;
            }
            let org_cap = config
                .budgets
                .new_repos_per_day_by_org
                .get(org)
                .copied()
                .unwrap_or(config.budgets.new_repos_per_day_org);
            let all: u64 = waiting.values().sum();
            if all + created(None) >= config.budgets.new_repos_per_day
                || waiting.get(org).copied().unwrap_or(0) + created(Some(org)) >= org_cap
            {
                continue;
            }
            *waiting.entry(org.to_owned()).or_default() += 1;
        }
        gate::enqueue(queue, name, now);
        added.push(name.clone());
    }
    added
}

/// Where the listed repositories stand on GitHub, from what the last fill read.
pub(crate) fn status(config: &Config, done: &BTreeMap<String, String>) -> Result<Value> {
    let copies = load_copies(&config.state_dir)?;
    let failures = load_failures(&config.state_dir)?;
    let seen = load_seen(&config.state_dir)?;
    let mut gone = Vec::new();
    let mut have = 0;
    let (mut old_name, mut none, mut unknown) = (Vec::new(), Vec::new(), Vec::new());
    let mut failed = BTreeMap::new();
    for name in config.repos.keys() {
        let lower = name.to_lowercase();
        if copies.repos.contains_key(&lower) {
            have += 1;
            continue;
        }
        let renamed_from = config.renames.iter().find(|row| {
            row.to.eq_ignore_ascii_case(name)
                && !done.contains_key(&row.from)
                && copies.repos.contains_key(&row.from.to_lowercase())
        });
        if let Some(row) = renamed_from {
            old_name.push(json!({"repo": name, "copy": row.from}));
        } else if let Some(failure) = failures.get(name) {
            failed.insert(name, failure);
        } else if name
            .split_once('/')
            .is_some_and(|(org, _)| copies.orgs.contains(&org.to_lowercase()))
        {
            if seen.contains(&lower) {
                gone.push(name);
            } else {
                none.push(name);
            }
        } else {
            unknown.push(name);
        }
    }
    Ok(json!({"github": {
        "read_at": copies.read_at,
        "listed": config.repos.len(),
        "have": have,
        "old_name": old_name,
        "none": none,
        // Had a copy once; not created again by itself.
        "gone": gone,
        "failed": failed,
        // Its organisation could not be listed, or nothing was read yet.
        "unknown": unknown,
    }}))
}
