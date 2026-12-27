//! `gate flush --create` without `--execute`: one line for every creation, rename and publication a fill would make, and
//! one for everything listed that it would leave alone, decided by the functions the executing flush decides with. It
//! writes nothing to the state folder and nothing to GitHub. Budgets and gaps do not shorten it: they only spread the work
//! over days.

use crate::cli::gate::{self as flush, Publication};
use crate::cli::{gate_copies, gate_settings, github_rename};
use crate::gate::{self, Config};
use cfrgl::Result;
use std::collections::BTreeSet;

#[derive(Default)]
struct Totals {
    public: usize,
    private: usize,
    renamed: usize,
    published: usize,
    settings: usize,
    nothing: usize,
    kept: usize,
}

impl Totals {
    fn nothing(&mut self, name: &str, why: &str) {
        self.nothing += 1;
        say!("would do nothing: {name}: {why}");
    }
}

pub(crate) fn preview(config: &Config, token_env: &str, api: &str, origin: &str) -> Result<()> {
    let now = flush::now();
    // As for every run of the gate: under the kill switch and in a wait that GitHub asked for, GitHub is asked nothing.
    let token = std::env::var(token_env)
        .ok()
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()));
    let unasked = if config.kill_switch.exists() {
        Some("the kill switch is set".to_owned())
    } else if config.pace(now).wait_until > now {
        Some("GitHub asked for a wait".to_owned())
    } else if token.is_none() {
        Some(format!("{token_env} holds no credential"))
    } else {
        None
    };
    let token = token.filter(|_| unasked.is_none());
    let copies = match &token {
        Some(token) => {
            let (copies, unlisted) = gate_copies::read(config, api, token, now);
            for row in unlisted {
                say!("{row}");
            }
            copies
        }
        None => gate_copies::load_copies(&config.state_dir)?,
    };
    let done = github_rename::load_done(config)?;
    let due = github_rename::due_names(config)?;
    let mut seen = gate_copies::load_seen(&config.state_dir)?;
    seen.extend(copies.repos.keys().cloned());
    let mut totals = Totals::default();
    let mut requests: usize = 0;
    if token.is_some() {
        for org in &copies.orgs {
            let prefix = format!("{org}/");
            let held = copies.repos.keys().filter(|r| r.starts_with(&prefix));
            requests += held.count() / 100 + 1;
        }
    }
    // What a fill would write into the copies that are there. A held name is never written.
    let held = gate::load_diverged(&config.state_dir)?
        .into_keys()
        .collect::<BTreeSet<_>>();
    let refused = gate::Ledger::new(&config.state_dir).refused()?;
    for (name, entry, about) in gate_settings::candidates(config, &copies, &held, &due) {
        let mut wanted = gate_settings::compare(entry, about);
        let (org, repo) = gate::split(name)?;
        wanted.writes.retain(|write| {
            let known = write.refused_before(&refused, org, repo, entry);
            if let Some(status) = known {
                say!("settings not tried again: {name}: GitHub refused them (HTTP {status}) until the configured words change: {}", write.says);
            }
            known.is_none()
        });
        for why in wanted.skipped {
            say!("settings left alone: {name}: {why}");
        }
        if !wanted.writes.is_empty() {
            totals.settings += 1;
        }
        for write in wanted.writes {
            say!("would set settings {name}: {}", write.says);
        }
    }
    // The names a rename concerns get the rename's line and no other.
    let mut renaming = BTreeSet::new();
    for row in config
        .renames
        .iter()
        .filter(|r| !done.contains_key(&r.from))
    {
        renaming.insert(row.from.to_lowercase());
        let (_, to) = gate::split(&row.to)?;
        if config.held(&row.from) || config.held(&row.to) {
            totals.nothing(&row.from, flush::HELD);
            continue;
        }
        let Some(token) = &token else {
            if copies.repos.contains_key(&row.from.to_lowercase()) {
                totals.renamed += 1;
                say!("would rename {} to {} (GitHub not asked)", row.from, to);
            } else {
                totals.nothing(&row.from, "a rename is due and GitHub was not asked");
            }
            continue;
        };
        requests += 2;
        match github_rename::look(config, api, token, &row.from, to)? {
            github_rename::Plan::Rename => {
                totals.renamed += 1;
                say!("would rename {} to {}", row.from, to);
            }
            github_rename::Plan::AlreadyRenamed => totals.nothing(&row.from, "already renamed"),
            github_rename::Plan::Absent => {
                totals.nothing(&row.from, "no GitHub copy under either name");
            }
            github_rename::Plan::Refused(why) => totals.nothing(&row.from, why),
        }
    }
    let read_env = match &token {
        Some(token) => flush::auth_environment(token),
        None => flush::git_env(&[]),
    };
    for (name, entry) in &config.repos {
        let lower = name.to_lowercase();
        if renaming.contains(&lower) {
            continue;
        }
        if entry.held {
            totals.nothing(name, flush::HELD);
            continue;
        }
        let (org, _) = gate::split(name)?;
        if due.contains(&lower) && !copies.repos.contains_key(&lower) {
            totals.nothing(
                name,
                "waits for its rename: nothing is created under the new name",
            );
        } else if let Some(&private) = copies.repos.get(&lower) {
            if entry.private || !private {
                totals.kept += 1;
                continue;
            }
            let url = format!("{origin}/{name}.git");
            let asked = Publication {
                config,
                api,
                token: None,
                url: &url,
                read_env: &read_env,
                name,
                entry,
            };
            match asked.held_back(token.is_some()) {
                Ok(None) => {
                    totals.published += 1;
                    say!("would make public {name}");
                }
                Ok(Some(why)) => totals.nothing(name, &format!("copy stays private: {why}")),
                Err(e) => totals.nothing(name, &format!("copy stays private: {e}")),
            }
        } else if !copies.orgs.contains(&org.to_lowercase()) {
            totals.nothing(name, "the list of its organisation was not read");
        } else if seen.contains(&lower) {
            totals.nothing(name, "was on GitHub and is gone: not created again");
        } else if entry.source.exists() && !gate_copies::has_content(&entry.source) {
            totals.nothing(name, "source has no branches yet");
        } else if let Some(why) = flush::creation_refusal(
            config,
            api,
            token.as_deref().unwrap_or_default(),
            name,
            entry,
        )? {
            totals.nothing(name, &why);
        } else {
            let visibility = if entry.private {
                totals.private += 1;
                "private"
            } else {
                totals.public += 1;
                "public"
            };
            let source = match flush::source_private(config, &entry.source) {
                Some(true) => "private",
                Some(false) => "public",
                None => "not readable",
            };
            let path = entry.source.display();
            let absent = if entry.source.exists() {
                ""
            } else {
                "; its git copy is not on this host yet"
            };
            say!("would create {name} {visibility} (source {path} is {source}{absent})");
        }
    }
    let lists = match unasked {
        None => format!("{requests} GitHub API requests"),
        Some(why) => format!(
            "GitHub not asked ({why}): lists as read at {}",
            copies.read_at
        ),
    };
    say!(
        "total: {} listed; would create {} public and {} private, rename {}, make public {}, set settings of {}; nothing for {}; {} in place; {} creations a day; {lists}; the exchange check was not run (it reads each public repository before it is created or published); nothing was written",
        config.repos.len(),
        totals.public,
        totals.private,
        totals.renamed,
        totals.published,
        totals.settings,
        totals.nothing,
        totals.kept,
        config.budgets.new_repos_per_day,
    );
    Ok(())
}
