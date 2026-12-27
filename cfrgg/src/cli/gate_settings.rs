//! The words a copy carries: description, homepage and topics are the primary's. The gate writes them at creation; a fill
//! compares what the organisation lists with the configuration and writes the difference, one write per repository and
//! run, under the creation gap and budgets. Visibility is not one of them.

use crate::cli::gate::{self as flush, github};
use crate::cli::gate_copies::{About, Copies};
use crate::gate::{self, Config, Entry, Kind, Ledger, RepoConfig};
use cfrgl::Result;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// GitHub's limit for a description.
const DESCRIPTION_MAX: usize = 350;

/// One write to GitHub: the path after `/repos/{org}/{repo}`, its method and body, and what a person reads about it.
pub(crate) struct Write {
    method: &'static str,
    path: &'static str,
    body: Value,
    pub(crate) says: String,
}

/// What a copy needs: the writes, and why one of its words cannot be written.
#[derive(Default)]
pub(crate) struct Wanted {
    pub(crate) writes: Vec<Write>,
    pub(crate) skipped: Vec<String>,
}

fn said(field: &str, live: &str, wanted: &str) -> String {
    if wanted.is_empty() {
        format!("{field} {live:?} is cleared (the forge has none)")
    } else {
        format!("{field} {live:?} -> {wanted:?}")
    }
}

fn topic_set(topics: &[String]) -> BTreeSet<String> {
    topics.iter().map(|t| t.trim().to_lowercase()).collect()
}

/// Compares one listed entry with what GitHub lists for its copy.
pub(crate) fn compare(entry: &RepoConfig, about: &About) -> Wanted {
    let mut wanted = Wanted::default();
    let mut body = Map::new();
    let mut says = Vec::new();
    let description = entry.description.trim();
    if about.description.trim() != description {
        if description.chars().count() > DESCRIPTION_MAX
            || description.chars().any(char::is_control)
        {
            wanted
                .skipped
                .push("description is longer than GitHub takes or has control characters".into());
        } else {
            says.push(said("description", &about.description, description));
            body.insert("description".into(), description.into());
        }
    }
    if let Some(homepage) = entry.homepage.as_deref().map(str::trim) {
        if about.homepage.trim() != homepage {
            says.push(said("homepage", &about.homepage, homepage));
            body.insert("homepage".into(), homepage.into());
        }
    }
    if !body.is_empty() {
        wanted.writes.push(Write {
            method: "PATCH",
            path: "",
            body: Value::Object(body),
            says: says.join(", "),
        });
    }
    if let Some(topics) = &entry.topics {
        let (want, live) = (topic_set(topics), topic_set(&about.topics));
        if want != live {
            let names: Vec<&String> = want.iter().collect();
            wanted.writes.push(Write {
                method: "PUT",
                path: "/topics",
                says: format!("topics {live:?} -> {names:?}"),
                body: json!({"names": names}),
            });
        }
    }
    if about.archived && !(wanted.writes.is_empty() && wanted.skipped.is_empty()) {
        wanted.writes.clear();
        wanted.skipped = vec!["the copy is archived".into()];
    }
    wanted
}

/// The listed names a fill may compare: those with a listed copy that no hold and no due rename concerns.
pub(crate) fn candidates<'a>(
    config: &'a Config,
    copies: &'a Copies,
    held: &'a BTreeSet<String>,
    due: &'a BTreeSet<String>,
) -> impl Iterator<Item = (&'a String, &'a RepoConfig, &'a About)> {
    config.repos.iter().filter_map(move |(name, entry)| {
        let lower = name.to_lowercase();
        if held.contains(name) || due.contains(&lower) {
            return None;
        }
        copies.about.get(&lower).map(|about| (name, entry, about))
    })
}

fn last_write(entries: &[Entry], org: &str, repo: &str) -> Option<u64> {
    entries
        .iter()
        .filter(|e| e.kind == Kind::Settings && e.org == org && e.repo == repo)
        .map(|e| e.ts)
        .max()
}

/// Writes what differs, those tried longest ago first. Returns the report rows and whether another flush has something to
/// do that only a wait holds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    config: &Config,
    api: &str,
    token: &str,
    copies: &Copies,
    held: &BTreeSet<String>,
    due: &BTreeSet<String>,
    ledger: &Ledger,
    entries: &mut Vec<Entry>,
) -> Result<(Vec<Value>, bool)> {
    let mut report = Vec::new();
    let mut pending = Vec::new();
    let mut skipped = BTreeMap::new();
    for (name, entry, about) in candidates(config, copies, held, due) {
        let wanted = compare(entry, about);
        if !wanted.skipped.is_empty() {
            skipped.insert(name, wanted.skipped);
        }
        if let Some(write) = wanted.writes.into_iter().next() {
            let (org, repo) = gate::split(name)?;
            pending.push((last_write(entries, org, repo), name, entry, about, write));
        }
    }
    for (name, why) in skipped {
        report.push(json!({"repo": name, "verdict": "settings left alone", "why": why}));
    }
    pending.sort_by_key(|p| p.0);
    let mut left = false;
    for (tried, name, entry, about, write) in pending {
        let (org, repo) = gate::split(name)?;
        let now = flush::now();
        let world = gate::World {
            now,
            ledger: entries,
            kill_switch_set: config.kill_switch.exists(),
            pace: config.pace(now),
        };
        if let Err(deny) = gate::decide(
            &config.budgets,
            &world,
            gate::Lane::Bulk,
            org,
            repo,
            Kind::Settings,
        ) {
            // A write already tried today and not taken is no reason to come back.
            left |= deny.ends_by_itself() && tried.is_none_or(|t| t + gate::DAY <= now);
            continue;
        }
        // A copy that is not private takes nothing from a source that is not public.
        if let Some(why) = flush::visibility_refusal(
            config,
            api,
            token,
            (org, repo),
            &entry.source,
            Some(about.private),
        )? {
            report.push(json!({"repo": name, "verdict": format!("settings refused: {why}")}));
            continue;
        }
        // Count first: a crash between this line and the call can only over-count.
        let record = Entry {
            ts: now,
            kind: Kind::Settings,
            org: org.into(),
            repo: repo.into(),
            lane: gate::Lane::Bulk,
        };
        ledger.append(&record)?;
        entries.push(record);
        let path = format!("/repos/{org}/{repo}{}", write.path);
        match github(
            config,
            org,
            api,
            token,
            write.method,
            &path,
            Some(&write.body),
        ) {
            Ok(a) if a.status == 200 => report
                .push(json!({"repo": name, "verdict": "settings written", "what": write.says})),
            Ok(a) => report.push(json!({"repo": name,
                "verdict": format!("settings not written: GitHub API HTTP {}", a.status)})),
            Err(e) => {
                report.push(json!({"repo": name, "verdict": format!("settings not written: {e}")}));
                break;
            }
        }
    }
    Ok((report, left))
}
