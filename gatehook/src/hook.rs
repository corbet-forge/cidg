//! `cidg-hook`: the command of the bridge's push hook, one repository per call.
//!
//! Order, as before: resolve the gate key of the pushed repository, refresh the forge source mirror (`git fetch`, or the
//! first `git clone --mirror`), `cfrg gate enqueue`, clone the mirror of every queued repository that has none yet,
//! ONE `cfrg gate flush` (writing only when `GATE_EXECUTE` is `1`, with `--create --execute`), and `cfrg gate status`.
//! The exit code is 75 when the flush answered that (work a wait alone releases) and the status succeeded, else the one of
//! `cfrg gate status`; 1 for an empty repository argument, a failed source refresh or a
//! failed enqueue; 0 when the repository is not listed or has no source. No limit and no retry is added here.
use crate::sh::{cat_substitution, dirname, jq_raw, jq_truthy, strip_prefix, strip_suffix};
use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// `cfrg gate flush` left work that a wait alone releases (`EX_TEMPFAIL`).
const RUN_AGAIN: i32 = 75;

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

/// Runs the hook for one repository (`owner/repo`) and returns the exit code. Without one (the caller's start, or its
/// follow-up to a flush that left work) nothing is enqueued: the queue as it is gets its flush.
pub fn run(
    options: &Options,
    repo: Option<&str>,
    exec: &mut dyn Exec,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if repo == Some("") {
        let _ = writeln!(err, "cidg-hook: owner/repo is required");
        return 1;
    }
    let state = options.state.as_str();
    let mut env: Vec<(String, OsString)> =
        vec![("CFRG_GITHUB_TOKEN".into(), secret(&options.token_file, err))];
    if let Some(key) = options.sync_key_file.as_deref().filter(|p| readable(p)) {
        env.push(("CFRG_SYNC_KEY".into(), secret(key, err)));
    }
    // The gate asks the forge whether a repository exists before it creates its copy; private ones need the token.
    if let Some(token) = options.forge_token_file.as_deref().filter(|p| readable(p)) {
        env.push(("CFRG_FORGEJO_TOKEN".into(), secret(token, err)));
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
    let prefix = format!("{state}/src/");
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

    // The repository this call is about: its key, its mirror refreshed, then enqueued.
    let pushed = |repo: &str,
                  exec: &mut dyn Exec,
                  out: &mut dyn Write,
                  err: &mut dyn Write|
     -> Result<(), i32> {
        let Some(key) = resolve_key(&config, repo, state).filter(|k| !k.is_empty()) else {
            let _ = writeln!(out, "gate: {repo} is not listed, nothing to do");
            return Err(0);
        };
        let Some(src) = source_of(&config, &key) else {
            let _ = writeln!(out, "gate: {key} has no source, nothing to do");
            return Err(0);
        };
        let forge_path = strip_suffix(strip_prefix(&src, &prefix), ".git").to_owned();
        mkdir_p(&dirname(&src), err);
        let url = format!("{}/{forge_path}.git", options.forge_url);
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
        if exec.run(&refresh) != 0 {
            let _ = writeln!(out, "gate: source refresh failed for {repo}");
            return Err(1);
        }
        if exec.run(&gate(options, &["enqueue", &key], &env)) != 0 {
            return Err(1);
        }

        Ok(())
    };
    if let Some(repo) = repo {
        if let Err(code) = pushed(repo, exec, out, err) {
            return code;
        }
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
        let clone = git([
            "clone",
            "-q",
            "--mirror",
            &format!("{}/{queued_forge}.git", options.forge_url),
            queued_src.as_str(),
        ]
        .map(String::from)
        .to_vec());
        if exec.run(&clone) != 0 {
            let _ = writeln!(out, "gate: source clone failed for {name}");
        }
    }

    let flushed = if options.execute {
        exec.run(&gate(options, &["flush", "--create", "--execute"], &env))
    } else {
        exec.run(&gate(options, &["flush"], &env))
    };
    // The flush says that a wait alone releases more work; that goes to the caller unless the status itself failed.
    match exec.run(&gate(options, &["status"], &env)) {
        0 if flushed == RUN_AGAIN => RUN_AGAIN,
        status => status,
    }
}
