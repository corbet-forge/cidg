//! `cidg-hook`: the command of the bridge's push hook, one repository per call.
//!
//! Order, as before: resolve the gate key of the pushed repository, refresh the forge source mirror (`git fetch`, or the
//! first `git clone --mirror`), `cfrg gate enqueue`, clone the mirror of every queued repository that has none yet,
//! ONE `cfrg gate flush` (writing only when `GATE_EXECUTE` is `1`, with `--create --execute`), and `cfrg gate status`.
//! The exit code is the one of `cfrg gate status`; 1 for an empty repository argument, a failed source refresh or a
//! failed enqueue; 0 when the repository is not listed or has no source. No limit and no retry is added here.
//!
//! A public repository (no `"private": true`) is refreshed through the exchange check ([`crate::check`]): a finding, or a
//! check that cannot run, ends the call with 1 before the enqueue, and is written down ([`crate::refused`]). Before the
//! flush, every public mirror that never passed the check is removed.
use crate::check::{discard_unchecked, is_public, lock, unmark, Mirror, Stop};
use crate::refused;
use crate::sh::{cat_substitution, dirname, jq_raw, jq_truthy, strip_prefix, strip_suffix};
use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// What the caller says about the deployment; nothing of it is built in.
#[derive(Debug, Clone)]
pub struct Options {
    /// The gate's configuration (`gate-config.json`: `repos.<key>.source`, ...), also handed to `cfrg gate --config`.
    pub config: String,
    /// The gate's state directory: the source mirrors live under `<state>/src/<forge path>.git`, the queue in
    /// `<state>/gate/queue.json`.
    pub state: String,
    /// The forge the source mirrors are read from; a repository is `<forge_url>/<forge path>.git`.
    pub forge_url: String,
    /// The file holding the token of the outside forge, handed to `cfrg` as `CFRG_GITHUB_TOKEN`.
    pub token_file: PathBuf,
    /// A read-only token of the source forge; used when the file is readable.
    pub forge_token_file: Option<PathBuf>,
    /// The key of the sync hint, handed to `cfrg` as `CFRG_SYNC_KEY` when the file is readable.
    pub sync_key_file: Option<PathBuf>,
    /// The certificate authority file `git` trusts for the source forge.
    pub ca_file: Option<PathBuf>,
    /// The deployment's private patterns, handed to `cidx check --patterns`; without them no public mirror is refreshed.
    pub patterns: Option<PathBuf>,
    /// `GATE_EXECUTE` is `1`: the flush writes.
    pub execute: bool,
}

/// One child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub program: &'static str,
    pub args: Vec<String>,
    /// Variables set for the child, in this order.
    pub env: Vec<(String, OsString)>,
}

/// Runs a [`Call`] with the standard streams inherited and returns the exit code a shell would see.
pub trait Exec {
    fn run(&mut self, call: &Call) -> i32;
    /// Runs a [`Call`], returns its exit code and standard output, and discards its error output.
    fn capture(&mut self, call: &Call) -> (i32, Vec<u8>);
}

/// `cfrg gate --config` ... for one subcommand.
fn gate(options: &Options, rest: &[&str], env: &[(String, OsString)]) -> Call {
    let mut args = vec![
        "gate".to_owned(),
        "--config".to_owned(),
        options.config.clone(),
    ];
    args.extend(rest.iter().map(|s| (*s).to_owned()));
    Call {
        program: "cfrg",
        args,
        env: env.to_vec(),
    }
}

fn source_of(config: &Value, key: &str) -> Option<String> {
    let entry = config.get("repos")?.get(key)?;
    let source = entry.as_object()?.get("source")?;
    jq_truthy(source)
        .then(|| jq_raw(source))
        .filter(|s| !s.is_empty())
}

/// The key of the gate configuration a push event belongs to: the repository's own name when it is listed, else the
/// smallest key whose source is the mirror of that repository (the GitHub copy keeps its old name after a forge rename).
pub fn resolve_key(config: &Value, repo: &str, state: &str) -> Option<String> {
    let repos = config.get("repos")?.as_object()?;
    if repos.get(repo).is_some_and(jq_truthy) {
        return Some(repo.to_owned());
    }
    let wanted = format!("{state}/src/{repo}.git");
    let mut keys = Vec::new();
    for (key, entry) in repos {
        match entry {
            Value::Null => {}
            Value::Object(map) => {
                if map.get("source").and_then(Value::as_str) == Some(wanted.as_str()) {
                    keys.push(key.clone());
                }
            }
            // jq stops with an error on a value it cannot index: nothing is resolved
            _ => return None,
        }
    }
    keys.sort();
    keys.into_iter().next()
}

/// The repositories of the queue file (`.[]?.repo // empty`, words split as a shell splits them): jq stops at the first
/// element it cannot index, after the ones before it.
pub fn queued(queue: &Value) -> Vec<String> {
    let items: Vec<&Value> = match queue {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => return Vec::new(),
    };
    let mut words = Vec::new();
    for item in items {
        match item {
            Value::Null => {}
            Value::Object(map) => {
                if let Some(repo) = map.get("repo").filter(|v| jq_truthy(v)) {
                    words.extend(jq_raw(repo).split_whitespace().map(str::to_owned));
                }
            }
            _ => break,
        }
    }
    words
}

fn mkdir_p(path: &str, err: &mut dyn Write) {
    if let Err(e) = std::fs::create_dir_all(path) {
        let _ = writeln!(err, "cidg-hook: cannot create directory {path}: {e}");
    }
}

fn secret(path: &Path, err: &mut dyn Write) -> OsString {
    match cat_substitution(path) {
        Ok(bytes) => OsString::from_vec(bytes),
        Err(e) => {
            let _ = writeln!(err, "cidg-hook: {}: {e}", path.display());
            OsString::new()
        }
    }
}

fn readable(path: &Path) -> bool {
    std::fs::File::open(path).is_ok() || path.is_dir()
}

/// Runs the hook for one repository (`owner/repo`) and returns the exit code.
pub fn run(
    options: &Options,
    repo: &str,
    exec: &mut dyn Exec,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if repo.is_empty() {
        let _ = writeln!(err, "cidg-hook: owner/repo is required");
        return 1;
    }
    let state = options.state.as_str();
    let mut env: Vec<(String, OsString)> =
        vec![("CFRG_GITHUB_TOKEN".into(), secret(&options.token_file, err))];
    if let Some(key) = options.sync_key_file.as_deref().filter(|p| readable(p)) {
        env.push(("CFRG_SYNC_KEY".into(), secret(key, err)));
    }
    mkdir_p(&format!("{state}/gate"), err);
    mkdir_p(&format!("{state}/paused"), err);

    // A configuration the hook cannot read or parse is not "not listed": the gate cannot decide, so the push fails.
    // (The shell script went on with an empty key and answered 0.)
    let config: Value = match std::fs::read_to_string(&options.config) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(e) => {
                let _ = writeln!(
                    err,
                    "cidg-hook: the gate configuration {} is invalid ({e}); nothing was done",
                    options.config
                );
                return 1;
            }
        },
        Err(e) => {
            let _ = writeln!(
                err,
                "cidg-hook: the gate configuration {} cannot be read ({e}); nothing was done",
                options.config
            );
            return 1;
        }
    };
    let Some(key) = resolve_key(&config, repo, state).filter(|k| !k.is_empty()) else {
        let _ = writeln!(out, "gate: {repo} is not listed, nothing to do");
        return 0;
    };
    let Some(src) = source_of(&config, &key) else {
        let _ = writeln!(out, "gate: {key} has no source, nothing to do");
        return 0;
    };
    let prefix = format!("{state}/src/");
    let forge_path = strip_suffix(strip_prefix(&src, &prefix), ".git").to_owned();
    mkdir_p(&dirname(&src), err);
    let url = format!("{}/{forge_path}.git", options.forge_url);
    let mut auth: Vec<String> = Vec::new();
    if let Some(ca) = &options.ca_file {
        auth.extend(["-c".to_owned(), format!("http.sslCAInfo={}", ca.display())]);
    }
    if let Some(token_file) = options.forge_token_file.as_deref().filter(|p| readable(p)) {
        let token = secret(token_file, err);
        auth.extend([
            "-c".to_owned(),
            format!(
                "http.extraHeader=Authorization: token {}",
                token.to_string_lossy()
            ),
        ]);
    }
    let git = |rest: Vec<String>| {
        let mut args = auth.clone();
        args.extend(rest);
        Call {
            program: "git",
            args,
            env: env.clone(),
        }
    };

    let refreshed = if is_public(&config, &src) {
        Mirror {
            source: &src,
            url: &url,
            auth: &auth,
            env: &env,
            patterns: options.patterns.as_deref(),
        }
        .refresh(exec)
    } else {
        let refresh = if Path::new(&src).is_dir() {
            git([
                "-C",
                src.as_str(),
                "fetch",
                "-q",
                "--prune",
                "--tags",
                "origin",
                "+refs/heads/*:refs/heads/*",
                "+refs/tags/*:refs/tags/*",
            ]
            .map(String::from)
            .to_vec())
        } else {
            git(["clone", "-q", "--mirror", url.as_str(), src.as_str()]
                .map(String::from)
                .to_vec())
        };
        match lock(&src).and_then(|held| unmark(&src).map(|()| held)) {
            Ok(_held) => match exec.run(&refresh) {
                0 => Ok(()),
                _ => Err(Stop::Source),
            },
            Err(e) => {
                let _ = writeln!(err, "cidg-hook: {src}: {e}");
                Err(Stop::Source)
            }
        }
    };
    match refreshed {
        Ok(()) => refused::note(state, &config, &key, None, err),
        Err(Stop::Source) => {
            let _ = writeln!(out, "gate: source refresh failed for {repo}");
            return 1;
        }
        Err(Stop::Check(why)) => {
            let _ = writeln!(out, "gate: {repo} is public and not enqueued: {why}");
            refused::note(state, &config, &key, Some(&why), err);
            return 1;
        }
    }
    if exec.run(&gate(options, &["enqueue", &key], &env)) != 0 {
        return 1;
    }

    // A flush pushes whatever a queued repository's mirror holds, so no unchecked public mirror may be left for it.
    let stuck = discard_unchecked(&config, state);
    if !stuck.is_empty() {
        for failed in stuck {
            let _ = writeln!(
                err,
                "cidg-hook: an unchecked mirror cannot be removed: {failed}"
            );
        }
        return 1;
    }
    // Every queued repository needs its source to flush. One that has none yet is cloned once here; after that its own
    // push events keep it fresh. Only missing mirrors are cloned, so a steady-state call does no extra work.
    let queue = std::fs::read_to_string(format!("{state}/gate/queue.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    for name in queue.as_ref().map(queued).unwrap_or_default() {
        let Some(queued_src) = source_of(&config, &name) else {
            continue;
        };
        if Path::new(&queued_src).is_dir() {
            continue;
        }
        let queued_forge = strip_suffix(strip_prefix(&queued_src, &prefix), ".git").to_owned();
        mkdir_p(&dirname(&queued_src), err);
        let queued_url = format!("{}/{queued_forge}.git", options.forge_url);
        let cloned = if is_public(&config, &queued_src) {
            Mirror {
                source: &queued_src,
                url: &queued_url,
                auth: &auth,
                env: &env,
                patterns: options.patterns.as_deref(),
            }
            .refresh(exec)
        } else {
            let clone = git(
                ["clone", "-q", "--mirror", &queued_url, queued_src.as_str()]
                    .map(String::from)
                    .to_vec(),
            );
            match exec.run(&clone) {
                0 => Ok(()),
                _ => Err(Stop::Source),
            }
        };
        match cloned {
            Ok(()) => refused::note(state, &config, &name, None, err),
            Err(Stop::Source) => {
                let _ = writeln!(out, "gate: source clone failed for {name}");
            }
            Err(Stop::Check(why)) => {
                let _ = writeln!(out, "gate: {name} is public and not mirrored: {why}");
                refused::note(state, &config, &name, Some(&why), err);
            }
        }
    }

    if options.execute {
        exec.run(&gate(options, &["flush", "--create", "--execute"], &env));
    } else {
        exec.run(&gate(options, &["flush"], &env));
    }
    exec.run(&gate(options, &["status"], &env))
}
