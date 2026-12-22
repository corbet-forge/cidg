//! The exchange check at the moment of publishing: before `flush` writes to a public destination, `cidx check` reads exactly
//! what the push will publish, namely the branches and tags the flush took from the source once, by their object ids. The
//! same ids are then pushed, so nothing that moves in the source meanwhile goes out unchecked.
//!
//! Findings of the private and secrets parts stop the push; licence findings stop it only when the operator says so. A check
//! that cannot run stops it too. Every finding and every such failure is one event (`cevt`) with the repository and the
//! number of findings per part; no path, ref name or value is ever in it.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How long one check may take; a push has the same.
const DEADLINE: Duration = Duration::from_secs(900);
/// The longest report that is read.
const REPORT_BYTES: u64 = 64 * 1024 * 1024;

/// What the operator says about the check.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The `cidx` program.
    pub program: PathBuf,
    /// The private values, one expression per line (`cidx check --pattern-list`). Without it nothing public is pushed.
    pub pattern_list: Option<PathBuf>,
    /// Licence findings stop a push.
    pub licence_stops: bool,
    /// The events file.
    pub events: PathBuf,
}

/// The number of findings per part of one report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub private: usize,
    pub secrets: usize,
    pub licence: usize,
    /// Accept entries that match nothing: reported, never a reason to stop.
    pub stale_allow: usize,
}

impl Counts {
    pub fn is_clean(&self) -> bool {
        *self == Self::default()
    }

    pub fn stops(&self, licence_stops: bool) -> bool {
        self.private + self.secrets > 0 || (licence_stops && self.licence > 0)
    }

    pub fn json(&self) -> Value {
        let mut out = Map::new();
        for (key, count) in [
            ("private", self.private),
            ("secrets", self.secrets),
            ("licence", self.licence),
            ("stale_allow", self.stale_allow),
        ] {
            out.insert(key.into(), json!(count));
        }
        Value::Object(out)
    }
}

/// What a check said: the findings, or why it could not run.
pub type Said = std::result::Result<Counts, String>;

/// The counts of a report that ended with `code`; an error says why the report cannot be trusted.
fn counts(code: Option<i32>, report: &[u8]) -> Said {
    let unreadable = || "its report cannot be read".to_string();
    let findings = match code {
        Some(code @ (0 | 1)) => {
            let report: Value = serde_json::from_slice(report).map_err(|_| unreadable())?;
            let findings = report
                .get("findings")
                .and_then(Value::as_array)
                .ok_or_else(unreadable)?
                .clone();
            // the exit status and the list must agree
            if findings.is_empty() != (code == 0) {
                return Err(unreadable());
            }
            findings
        }
        Some(code) => return Err(format!("`cidx check` ended with {code}")),
        None => return Err("`cidx check` was ended by a signal".into()),
    };
    let mut counts = Counts::default();
    for finding in &findings {
        let word = |key: &str| finding.get(key).and_then(Value::as_str);
        let part = match (word("kind"), word("part")) {
            (Some("stale-allow"), _) => &mut counts.stale_allow,
            (_, Some("private")) => &mut counts.private,
            (_, Some("secrets")) => &mut counts.secrets,
            (_, Some("licence")) => &mut counts.licence,
            _ => return Err(unreadable()),
        };
        *part += 1;
    }
    Ok(counts)
}

/// `<object id> <ref name>` per line.
fn listing(refs: &BTreeMap<String, String>) -> String {
    refs.iter()
        .map(|(name, id)| format!("{id} {name}\n"))
        .collect()
}

/// The revision whose tree gives the licence part and the allow-list: the main branch, else the first one.
fn head(refs: &BTreeMap<String, String>) -> Option<&String> {
    refs.get("refs/heads/main")
        .or_else(|| refs.get("refs/heads/master"))
        .or_else(|| {
            refs.iter()
                .find(|(name, _)| name.starts_with("refs/heads/"))
                .map(|(_, id)| id)
        })
}

/// Runs `command` with its output in `report`, ended after [`DEADLINE`].
fn run(mut command: Command, report: &Path) -> std::result::Result<Option<i32>, String> {
    let out = fs::File::create(report).map_err(|e| format!("its report cannot be written: {e}"))?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(out)
        // the program's messages can quote a pattern
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("`cidx` cannot be run: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.code()),
            Ok(None) if started.elapsed() < DEADLINE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("`cidx check` did not end in time".into());
            }
        }
    }
}

/// Checks everything `refs` (name to object id) of the repository `source` publishes. `scratch` is a directory only this
/// caller writes to. The error says why the check could not run.
pub fn check(
    settings: &Settings,
    source: &Path,
    refs: &BTreeMap<String, String>,
    scratch: &Path,
) -> Said {
    let list = settings
        .pattern_list
        .as_deref()
        .ok_or("no pattern list is configured")?;
    let rev = head(refs).ok_or("there is no branch")?;
    let prepared = |e: std::io::Error| format!("it cannot be prepared: {e}");
    fs::create_dir_all(scratch).map_err(prepared)?;
    let snapshot = scratch.join("check.refs");
    let report = scratch.join("check.report");
    fs::write(&snapshot, listing(refs)).map_err(prepared)?;
    let mut command = Command::new(&settings.program);
    command
        .args(["check", "--history"])
        .arg(source)
        .args(["--rev", rev, "--refs"])
        .arg(&snapshot)
        .arg("--pattern-list")
        .arg(list)
        .args(["--require-patterns", "--format", "json"]);
    let code = run(command, &report)?;
    let mut bytes = Vec::new();
    let read = fs::File::open(&report).and_then(|file| {
        std::io::Read::read_to_end(&mut std::io::Read::take(file, REPORT_BYTES), &mut bytes)
    });
    let _ = fs::remove_file(&report);
    let _ = fs::remove_file(&snapshot);
    read.map_err(|e| format!("its report cannot be read: {e}"))?;
    counts(code, &bytes)
}

/// What a verdict depends on: the refs, the pattern list and whether licence findings stop. A refusal stands until one of
/// them changes.
pub fn fingerprint(settings: &Settings, refs: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(listing(refs));
    hasher.update([u8::from(settings.licence_stops)]);
    if let Some(list) = &settings.pattern_list {
        hasher.update(fs::read(list).unwrap_or_default());
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The events of one flush.
pub struct Events(cevt::Recorder);

impl Events {
    pub fn new(path: &Path) -> Self {
        Self(cevt::Recorder::new(path, None, "cfrg"))
    }

    /// One event: what the check of `repository` said.
    pub fn record(&self, now: u64, repository: &str, stopped: bool, said: &Said) {
        let mut data = match said {
            Ok(counts) => counts.json(),
            Err(why) => json!({"error": why}),
        };
        data["repository"] = json!(repository);
        data["stopped"] = json!(stopped);
        let severity = if stopped {
            cevt::Severity::Warn
        } else {
            cevt::Severity::Info
        };
        self.0.record(
            cevt::Timestamp::from_secs(now),
            "gate.publish_check",
            cevt::Subject::with_id("repository", repository),
            severity,
            data,
        );
    }

    /// Writes what is still waiting; a lost event is said, and stops nothing.
    pub fn finish(self) {
        if let Some(lost) = self.0.finish() {
            eprintln!("gate: events not recorded: {lost:?}");
        }
    }
}
