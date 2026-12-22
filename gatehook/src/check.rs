//! The exchange check in front of a public mirror: `cidx check` over what a flush would publish.
//!
//! A flush pushes every branch and tag of a source mirror, also for a repository an earlier call queued. So the mirror of a
//! public repository takes new refs only after the check: they are fetched beside the branches and tags (under
//! `refs/cidg/incoming/`, which no flush pushes; a new mirror is cloned beside its place), checked, and only then moved.
//! A refused state therefore never reaches `refs/heads` or `refs/tags`, and the other queued repositories go out as before.
//!
//! A mirror that passed carries the file [`MARKER`]; a refresh without a check (a private repository) removes it. A public
//! mirror without it (filled while the repository was private, or before this check) is not evidence of anything: it is
//! removed and cloned again through the check. One file lock per mirror ([`lock`]) covers everything from the fetch to the
//! move, so that a second call cannot put other refs under the names the first one checked.
//!
//! The check runs once for every commit of `git merge-base --independent` over the branch and tag tips, with `--history`:
//! together that is everything the refs reach, also what a later commit removed again. Nothing of a found value is passed
//! on: of a report only the part and the kind of each finding are read, and the child's error output is discarded (it can
//! quote a pattern).
use crate::hook::{Call, Exec};
use crate::sh::jq_raw;
use serde_json::Value;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;

/// Where the refs of a public source wait for the check.
const INCOMING: &str = "refs/cidg/incoming";

/// The file inside a mirror that says its branches and tags passed the check.
pub const MARKER: &str = "cidg-checked";

/// The exclusive lock of one mirror (`<mirror>.lock`), held until it is dropped; a second caller waits.
pub fn lock(source: &str) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(format!("{source}.lock"))?;
    file.lock()?;
    Ok(file)
}

/// Takes a mirror's mark away, before refs go into it unchecked.
pub fn unmark(source: &str) -> std::io::Result<()> {
    match std::fs::remove_file(Path::new(source).join(MARKER)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes every public mirror under `<state>/src/` that has no mark, so that no flush can push from it. A source outside
/// that directory is not a mirror of this gate and is never removed.
pub fn discard_unchecked(config: &Value, state: &str) -> Vec<String> {
    let sources: BTreeSet<String> = config
        .get("repos")
        .and_then(Value::as_object)
        .map(|repos| {
            repos
                .values()
                .filter_map(|entry| entry.get("source").map(jq_raw))
                .collect()
        })
        .unwrap_or_default();
    let prefix = format!("{state}/src/");
    let mut failed = Vec::new();
    for source in sources {
        let unchecked = || Path::new(&source).is_dir() && !Path::new(&source).join(MARKER).exists();
        let inside = source.starts_with(&prefix) && !source.split('/').any(|part| part == "..");
        if !inside || !is_public(config, &source) || !unchecked() {
            continue;
        }
        // look again under the lock: another call may just have put a checked mirror there
        let removed = lock(&source).and_then(|_held| {
            if unchecked() {
                std::fs::remove_dir_all(&source)
            } else {
                Ok(())
            }
        });
        if let Err(e) = removed {
            failed.push(format!("{source}: {e}"));
        }
    }
    failed
}

/// Why a public source mirror did not take the new state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// git could not bring the new state over.
    Source,
    /// The check refused it or could not run; the text names no found value.
    Check(String),
}

/// A repository is public unless the gate configuration says `"private": true`; several keys can share one source mirror,
/// and one public key is enough.
pub fn is_public(config: &Value, source: &str) -> bool {
    config
        .get("repos")
        .and_then(Value::as_object)
        .is_some_and(|repos| {
            repos.values().any(|entry| {
                entry.get("source").map(jq_raw).as_deref() == Some(source)
                    && entry.get("private") != Some(&Value::Bool(true))
            })
        })
}

/// One public source mirror and how to reach its repository.
pub struct Mirror<'a> {
    /// The mirror's directory.
    pub source: &'a str,
    /// The address the mirror is cloned from.
    pub url: &'a str,
    /// The `git -c ...` words and the environment of a call that reaches the forge.
    pub auth: &'a [String],
    pub env: &'a [(String, OsString)],
    /// The private patterns of the deployment, handed to `cidx check --patterns`.
    pub patterns: Option<&'a Path>,
}

impl Mirror<'_> {
    fn forge(&self, rest: &[&str]) -> Call {
        let mut args = self.auth.to_vec();
        args.extend(rest.iter().map(|s| (*s).to_owned()));
        Call {
            program: "git",
            args,
            env: self.env.to_vec(),
        }
    }

    /// Brings the repository's state into the mirror if it passes the check.
    pub fn refresh(&self, exec: &mut dyn Exec) -> Result<(), Stop> {
        let patterns = self.patterns.ok_or_else(|| {
            Stop::Check("the exchange check cannot run: no --patterns file was given".into())
        })?;
        let place = |e: std::io::Error| {
            Stop::Check(format!(
                "the exchange check cannot run: the mirror cannot be prepared: {e}"
            ))
        };
        let _held = lock(self.source).map_err(place)?;
        if Path::new(self.source).join(MARKER).is_file() {
            return self.update(exec, patterns);
        }
        if Path::new(self.source).is_dir() {
            std::fs::remove_dir_all(self.source).map_err(place)?;
        }
        self.create(exec, patterns)
    }

    fn create(&self, exec: &mut dyn Exec, patterns: &Path) -> Result<(), Stop> {
        let beside = format!("{}.incoming", self.source);
        // what an interrupted call left
        let _ = std::fs::remove_dir_all(&beside);
        let clone = self.forge(&["clone", "-q", "--mirror", self.url, &beside]);
        let checked = if exec.run(&clone) == 0 {
            examine(exec, &beside, &["refs/heads", "refs/tags"], patterns)
        } else {
            Err(Stop::Source)
        };
        let placed = checked.and_then(|()| {
            std::fs::write(Path::new(&beside).join(MARKER), "")
                .and_then(|()| std::fs::rename(&beside, self.source))
                .map_err(|e| Stop::Check(format!("the checked mirror cannot be put in place: {e}")))
        });
        if placed.is_err() {
            let _ = std::fs::remove_dir_all(&beside);
        }
        placed
    }

    fn update(&self, exec: &mut dyn Exec, patterns: &Path) -> Result<(), Stop> {
        // `--refmap=`: without it git also updates the refs the mirror's own fetch line names, past the check
        let fetch = |from: &str, heads: &str, tags: &str| {
            [
                "-C",
                self.source,
                "fetch",
                "-q",
                "--prune",
                "--no-tags",
                "--refmap=",
                from,
                heads,
                tags,
            ]
            .map(str::to_owned)
            .to_vec()
        };
        let incoming = fetch(
            "origin",
            &format!("+refs/heads/*:{INCOMING}/heads/*"),
            &format!("+refs/tags/*:{INCOMING}/tags/*"),
        );
        let incoming: Vec<&str> = incoming.iter().map(String::as_str).collect();
        if exec.run(&self.forge(&incoming)) != 0 {
            return Err(Stop::Source);
        }
        examine(exec, self.source, &[INCOMING], patterns)?;
        let take = Call {
            program: "git",
            args: fetch(
                ".",
                &format!("+{INCOMING}/heads/*:refs/heads/*"),
                &format!("+{INCOMING}/tags/*:refs/tags/*"),
            ),
            env: Vec::new(),
        };
        if exec.run(&take) != 0 {
            return Err(Stop::Source);
        }
        Ok(())
    }
}

fn local(program: &'static str, args: Vec<String>) -> Call {
    Call {
        program,
        args,
        env: Vec::new(),
    }
}

/// The commit of every ref of `for-each-ref`; a ref that names anything else cannot be checked.
fn commits(listing: &str) -> Option<BTreeSet<String>> {
    listing
        .lines()
        .map(
            |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                ["commit", name] | ["tag", _, "commit", name] => Some(name.to_owned()),
                _ => None,
            },
        )
        .collect()
}

/// The check of everything the refs under `namespaces` reach.
fn examine(
    exec: &mut dyn Exec,
    repo: &str,
    namespaces: &[&str],
    patterns: &Path,
) -> Result<(), Stop> {
    let cannot = |what: &str| Stop::Check(format!("the exchange check cannot run: {what}"));
    let mut list = vec![
        "-C".to_owned(),
        repo.to_owned(),
        "for-each-ref".to_owned(),
        "--format=%(objecttype) %(objectname) %(*objecttype) %(*objectname)".to_owned(),
    ];
    list.extend(namespaces.iter().map(|s| (*s).to_owned()));
    let (code, listing) = exec.capture(&local("git", list));
    if code != 0 {
        return Err(cannot("the refs of the mirror cannot be read"));
    }
    let tips = commits(&String::from_utf8_lossy(&listing))
        .ok_or_else(|| cannot("a branch or tag does not name a commit"))?;
    if tips.is_empty() {
        return Ok(());
    }
    let mut independent = vec![
        "-C".to_owned(),
        repo.to_owned(),
        "merge-base".to_owned(),
        "--independent".to_owned(),
    ];
    independent.extend(tips);
    let (code, heads) = exec.capture(&local("git", independent));
    let heads = String::from_utf8_lossy(&heads).into_owned();
    if code != 0 || heads.trim().is_empty() {
        return Err(cannot("the commits of the mirror cannot be read"));
    }
    let mut found = BTreeSet::new();
    for head in heads.split_whitespace() {
        let args = vec![
            "check".to_owned(),
            "--history".to_owned(),
            repo.to_owned(),
            "--rev".to_owned(),
            head.to_owned(),
            "--patterns".to_owned(),
            patterns.display().to_string(),
            "--require-patterns".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
        ];
        let (code, report) = exec.capture(&local("cidx", args));
        let findings = serde_json::from_slice::<Value>(&report)
            .ok()
            .and_then(|report| report.get("findings")?.as_array().cloned());
        match (code, findings) {
            (0, Some(findings)) if findings.is_empty() => {}
            (1, Some(findings)) if !findings.is_empty() => {
                for finding in &findings {
                    let word = |key: &str| finding.get(key).and_then(Value::as_str).unwrap_or("?");
                    found.insert(format!("{}: {}", word("part"), word("kind")));
                }
            }
            _ => return Err(cannot(&format!("`cidx check` ended with {code}"))),
        }
    }
    if found.is_empty() {
        Ok(())
    } else {
        let found: Vec<String> = found.into_iter().collect();
        Err(Stop::Check(format!(
            "the exchange check found {} (`cidx check --history` on the repository names the places)",
            found.join(", ")
        )))
    }
}
