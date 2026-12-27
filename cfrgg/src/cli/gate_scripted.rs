//! The gate's GitHub calls against a scripted GitHub, in process: `gate::transport` hands out the `Http` installed on the
//! test's thread (so tests run in parallel), `gate::say` hands the result lines to the test. What the tests used to do with
//! a fake `curl` on `PATH` (`tests/it/gate_create.rs`, `tests/it/gate_rename.rs`) they do here with a fake `Http`; the
//! assertions are the same ones. No network.
use crate::cli::gate::{self, Options};
use cidf::http::{Http, Method, Request, Response};
use clap::Parser;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Once},
    time::{SystemTime, UNIX_EPOCH},
};

thread_local! {
    static HTTP: RefCell<Option<Arc<dyn Http>>> = const { RefCell::new(None) };
    static OUT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static AGAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DESTINATIONS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The transport installed for this thread, if any.
pub(crate) fn installed() -> Option<Arc<dyn Http>> {
    HTTP.with(|h| h.borrow().clone())
}

/// The flush would have ended the process with [`gate::RUN_AGAIN`].
pub(crate) fn asked_again() {
    AGAIN.with(|a| a.set(true));
}

/// The flush reads the destination of `name` (`git ls-remote`, which no scripted transport sees).
pub(crate) fn asked_destination(name: &str) {
    DESTINATIONS.with(|d| d.borrow_mut().push(name.to_owned()));
}

/// Keeps `line` for the test when this thread captures; false when it does not.
pub(crate) fn captured(line: &str) -> bool {
    OUT.with(|o| match o.borrow_mut().as_mut() {
        Some(lines) => {
            lines.push(line.to_owned());
            true
        }
        None => false,
    })
}

/// One request as the scripted GitHub saw it.
#[derive(Clone)]
struct Seen {
    /// `METHOD url`
    line: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

/// A GitHub that answers by method and path. `script`: lines `METHOD path status body` (the path is what follows
/// `https://api.example`; any other address is matched whole; `* *` matches every request); the first matching line answers; a request no line matches
/// fails like a transport that gave no answer. `headers` ride on every answer.
struct Scripted {
    script: String,
    headers: Vec<(String, String)>,
    log: Mutex<Vec<Seen>>,
}

impl Http for Scripted {
    fn send(&self, request: &Request) -> cidf::Result<Response> {
        self.log.lock().unwrap().push(Seen {
            line: format!("{} {}", request.method.as_str(), request.url),
            headers: request.headers.clone(),
            body: request.body.clone(),
        });
        let path = request.url.strip_prefix("https://api.example").unwrap_or(
            if request.url.starts_with("https://forge.example/") {
                "forge"
            } else {
                &request.url
            },
        );
        let prefix = format!("{} {path} ", request.method.as_str());
        let line = self
            .script
            .lines()
            .find(|l| l.starts_with(&prefix) || l.starts_with("* * "))
            .ok_or_else(|| cidf::Error::Transport {
                kind: cidf::TransportKind::Other,
                detail: "no scripted answer".into(),
            })?;
        let rest = line.strip_prefix(&prefix).unwrap_or(&line[4..]);
        let mut fields = rest.splitn(2, ' ');
        let status = fields.next().unwrap_or("0").parse().unwrap_or(0);
        Ok(Response {
            status,
            headers: self.headers.clone(),
            body: fields.next().unwrap_or("").as_bytes().to_vec(),
            url: request.url.clone(),
        })
    }
}

/// The scripted GitHub of one test.
struct Github(Arc<Scripted>);

impl Github {
    fn script(script: &str) -> Self {
        Self::answering(script, &[])
    }

    fn answering(script: &str, headers: &[(&str, &str)]) -> Self {
        let scripted = Arc::new(Scripted {
            script: script.to_owned(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            log: Mutex::new(Vec::new()),
        });
        HTTP.with(|h| *h.borrow_mut() = Some(scripted.clone()));
        Github(scripted)
    }

    /// `METHOD url` per request so far.
    fn log(&self) -> Vec<String> {
        self.0
            .log
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.line.clone())
            .collect()
    }

    fn seen(&self) -> Vec<Seen> {
        self.0.log.lock().unwrap().clone()
    }
}

impl Drop for Github {
    fn drop(&mut self) {
        HTTP.with(|h| *h.borrow_mut() = None);
    }
}

/// The credential variable of these tests: set once, shared, never changed.
const TOKEN_ENV: &str = "CFRG_GATE_SCRIPTED_TOKEN";

/// The key of the sync hint of these tests.
const HINT_KEY_ENV: &str = "CFRG_GATE_SCRIPTED_HINT_KEY";

fn token() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::env::set_var(TOKEN_ENV, "dummy");
        std::env::set_var(HINT_KEY_ENV, "k");
        // the git children of a flush read no configuration of the person who runs the tests
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    });
}

/// What `cfrg gate ...` did: its error text (what the command line prints on stderr) and its result lines.
struct Out {
    error: Option<String>,
    stdout: String,
}

impl Out {
    fn success(&self) -> bool {
        self.error.is_none()
    }

    fn stderr(&self) -> String {
        self.error.clone().unwrap_or_default()
    }

    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.lines().last().unwrap_or(""))
            .unwrap_or_else(|_| panic!("{} {:?}", self.stdout, self.error))
    }

    fn verdict(&self) -> String {
        self.json()["verdict"].as_str().unwrap().to_string()
    }
}

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

/// Runs `cfrg gate --config <root>/cfg.json --api https://api.example <args>` in this process, with the credential variable
/// set, unless `with_token` is false.
fn gate_with(root: &Path, with_token: bool, args: &[&str]) -> Out {
    gate_at(root, with_token, None, args)
}

/// `gate_with`, with the destination `origin` of the pushes (`--origin`) when given.
fn gate_at(root: &Path, with_token: bool, origin: Option<&str>, args: &[&str]) -> Out {
    token();
    let config = root.join("cfg.json");
    let token_env = if with_token {
        TOKEN_ENV
    } else {
        "CFRG_GATE_SCRIPTED_NO_TOKEN"
    };
    let mut argv = vec![
        "gate",
        "--config",
        config.to_str().unwrap(),
        "--token-env",
        token_env,
        "--api",
        "https://api.example",
    ];
    if let Some(origin) = origin {
        argv.extend(["--origin", origin]);
    }
    argv.extend(args);
    let options = Cli::try_parse_from(argv).unwrap().options;
    OUT.with(|o| *o.borrow_mut() = Some(Vec::new()));
    let result = gate::run(options);
    let lines = OUT.with(|o| o.borrow_mut().take()).unwrap_or_default();
    Out {
        error: result.err().map(|e| e.to_string()),
        stdout: lines.join("\n"),
    }
}

fn gate(root: &Path, args: &[&str]) -> Out {
    gate_with(root, true, args)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn setup(repos: Value) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::write(
        root.join("cfg.json"),
        json!({
            "repos": repos,
            "state_dir": root.join("state"),
            "paused_dir": root.join("paused"),
            "kill_switch": root.join("kill"),
            "forge": {"url": "https://forge.example"}
        })
        .to_string(),
    )
    .unwrap();
    (dir, root)
}

// ---- the settings and the request, which the scripted transport does not exercise ----

#[test]
fn the_gate_client_keeps_what_the_curl_flags_said() {
    let s = gate::settings();
    assert!(s.https_only, "--proto =https");
    assert_eq!(s.redirects, cidf::http::Redirects::None, "no --location");
    assert!(
        !s.ambient_proxy,
        "--disable and an environment of four names"
    );
    assert_eq!(s.connect_timeout, Some(std::time::Duration::from_secs(10)));
    assert_eq!(s.timeout, std::time::Duration::from_secs(30), "--max-time");
    assert_eq!(s.limit, 4 * 1024 * 1024, "--max-filesize");
}

#[test]
fn the_credential_is_a_header_of_the_one_request() {
    let get = gate::wire_request("https://api.example", "t0k", "GET", "/repos/o/r", None).unwrap();
    assert_eq!(get.method, Method::Get);
    assert_eq!(get.url, "https://api.example/repos/o/r");
    assert!(get.body.is_none());
    let header = |r: &Request, name: &str| {
        r.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(header(&get, "authorization").as_deref(), Some("token t0k"));
    assert_eq!(header(&get, "accept").as_deref(), Some("application/json"));
    assert_eq!(header(&get, "content-type"), None);
    let patch = gate::wire_request(
        "https://api.example",
        "t0k",
        "PATCH",
        "/repos/o/r",
        Some(&json!({"name": "n"})),
    )
    .unwrap();
    assert_eq!(patch.method, Method::Patch);
    assert_eq!(patch.body.as_deref(), Some(br#"{"name":"n"}"#.as_slice()));
    assert_eq!(
        header(&patch, "content-type").as_deref(),
        Some("application/json")
    );
    for (name, method) in [
        ("PUT", Method::Put),
        ("DELETE", Method::Delete),
        ("POST", Method::Post),
    ] {
        assert_eq!(
            gate::wire_request("https://a", "t", name, "/", None)
                .unwrap()
                .method,
            method
        );
    }
    assert!(gate::wire_request("https://a", "t", "TRACE", "/", None).is_err());
}

#[test]
fn the_notice_keeps_the_environment_proxy_and_sends_no_credential() {
    let s = crate::cli::github_rename::notice_settings();
    assert!(s.ambient_proxy, "curl inherited the whole environment");
    assert!(s.https_only);
    assert_eq!(s.redirects, cidf::http::Redirects::None);
    assert_eq!(s.connect_timeout, Some(std::time::Duration::from_secs(10)));
    assert_eq!(s.timeout, std::time::Duration::from_secs(30));
    let r = crate::cli::github_rename::notice_request("https://notice.example/t", "text");
    assert_eq!(r.method, Method::Post);
    assert_eq!(r.body.as_deref(), Some(b"text".as_slice()));
    assert!(r
        .headers
        .iter()
        .all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
}

// ---- gate create: GitHub's rate limit (was tests/it/gate_create.rs, fake curl) ----

fn create_setup() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    setup(json!({
        "o/build": {"lane": "build", "source": source},
        "o/bulk": {"lane": "bulk", "source": source}
    }))
}

fn create(root: &Path) -> Out {
    gate(root, &["create", "o/bulk", "--execute"])
}

fn pace_of(root: &Path) -> Value {
    let out = gate(root, &["status"]);
    assert!(out.success(), "{}", out.stderr());
    out.json()["pace"].clone()
}

#[test]
fn a_rate_limit_answer_is_waited_out_exactly_and_the_pace_is_halved() {
    let (_dir, root) = create_setup();
    let github = Github::answering(
        "GET forge 200 {\"full_name\":\"o/bulk\"}\n* * 429 {\"message\":\"You have exceeded a secondary rate limit.\"}\n",
        &[("retry-after", "120")],
    );
    let out = create(&root);
    assert!(!out.success(), "the call fails, so the flush ends");
    // one question to the forge, one request to GitHub
    assert_eq!(github.log().len(), 2);
    let pace = pace_of(&root);
    let wait = pace["wait_seconds"].as_u64().unwrap();
    assert!(
        (100..=120).contains(&wait),
        "exactly what GitHub said: {pace}"
    );
    assert_eq!(pace["halvings"], 1);
    // The default budgets: 20 an hour and a 600 s gap per repository become 10 and 1200 s, a 300 s creation gap becomes 600 s.
    assert_eq!(pace["pushes_per_hour"], 10);
    assert_eq!(pace["repo_min_gap_secs"], 1200);
    assert_eq!(pace["create_min_gap_secs"], 600);
    // While GitHub's wait runs the gate does not ask GitHub anything at all.
    let again = create(&root);
    assert!(!again.success());
    assert!(again.stdout.contains("GitHub asked to wait"));
    assert_eq!(github.log().len(), 2, "no request went out during the wait");
    // The credential went as a header of that one request, to the address the gate was given.
    let seen = github.seen();
    assert_eq!(seen[1].line, "GET https://api.example/repos/o/bulk");
    assert!(seen[1]
        .headers
        .contains(&("Authorization".into(), "token dummy".into())));
    // The wait and the halving end by themselves: the record of an answer from two hours ago holds nothing.
    let t = now();
    fs::write(
        root.join("paused/pace.json"),
        format!(
            r#"[{{"at":{},"wait_until":{},"cause":"HTTP 429"}}]"#,
            t - 7200,
            t - 7080
        ),
    )
    .unwrap();
    let pace = pace_of(&root);
    assert_eq!(
        (pace["wait_seconds"].clone(), pace["halvings"].clone()),
        (json!(0), json!(0))
    );
    assert_eq!(pace["pushes_per_hour"], 20);
}

#[test]
fn the_primary_limit_is_waited_out_until_its_reset_and_a_plain_refusal_is_no_rate_limit() {
    let (_dir, root) = create_setup();
    let reset = (now() + 300).to_string();
    let _github = Github::answering(
        "GET forge 200 {\"full_name\":\"o/bulk\"}\n* * 403 {\"message\":\"API rate limit exceeded\"}\n",
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset),
        ],
    );
    assert!(!create(&root).success());
    let wait = pace_of(&root)["wait_seconds"].as_u64().unwrap();
    assert!(
        (298..=300).contains(&wait),
        "until x-ratelimit-reset: {wait}"
    );

    let (_dir, root) = create_setup();
    let _github = Github::answering(
        "GET forge 200 {\"full_name\":\"o/bulk\"}\n* * 403 {\"message\":\"Resource not accessible by integration\"}\n",
        &[("x-ratelimit-remaining", "4000")],
    );
    assert!(!create(&root).success());
    assert!(
        !root.join("paused/pace.json").exists(),
        "a permission refusal is an ordinary error"
    );
    let pace = pace_of(&root);
    assert_eq!(
        (pace["wait_seconds"].clone(), pace["halvings"].clone()),
        (json!(0), json!(0))
    );
}

// ---- gate rename and the renames of a flush (was tests/it/gate_rename.rs, fake curl) ----

fn rename_setup() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    setup(json!({"o/new": {"lane": "bulk", "source": source}}))
}

fn rename(root: &Path, execute: bool) -> Out {
    let mut args = vec!["rename", "o/old", "--to", "new"];
    if execute {
        args.push("--execute");
    }
    gate(root, &args)
}

const HERE: &str =
    "GET /repos/o/old 200 {\"full_name\":\"o/old\",\"archived\":false}\nGET /repos/o/new 404 {}\n";

fn only_reads(github: &Github) -> bool {
    github.log().iter().all(|l| l.starts_with("GET "))
}

#[test]
fn a_dry_run_reads_twice_and_writes_nothing() {
    let (_d, root) = rename_setup();
    let github = Github::script(HERE);
    let out = rename(&root, false);
    assert!(out.success(), "{}", out.stderr());
    assert_eq!(out.verdict(), "would rename");
    assert_eq!(github.log().len(), 2);
    assert!(only_reads(&github));
    assert!(!root.join("state/ledger.jsonl").exists());
}

#[test]
fn execute_patches_once_and_counts_the_rename_with_the_creations() {
    let (_d, root) = rename_setup();
    let github = Github::script(&format!(
        "{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\n"
    ));
    let out = rename(&root, true);
    assert!(out.success(), "{}", out.stderr());
    assert_eq!(out.verdict(), "renamed");
    assert_eq!(
        github.log(),
        [
            "GET https://api.example/repos/o/old",
            "GET https://api.example/repos/o/new",
            "PATCH https://api.example/repos/o/old"
        ]
    );
    // The rename is one PATCH with the new name, and the credential is a header of every call.
    let seen = github.seen();
    assert_eq!(
        seen[2].body.as_deref(),
        Some(br#"{"name":"new"}"#.as_slice())
    );
    assert!(seen.iter().all(|s| s
        .headers
        .contains(&("Authorization".into(), "token dummy".into()))));
    let ledger = fs::read_to_string(root.join("state/ledger.jsonl")).unwrap();
    assert!(ledger.contains("\"kind\":\"rename\"") && ledger.contains("\"repo\":\"old\""));
    // the creation gap now holds the next write: a second rename right away is refused, before any write
    let again = rename(&root, true);
    assert!(!again.success());
    assert!(again.stdout.contains("creation gap"));
    assert_eq!(
        github
            .log()
            .iter()
            .filter(|l| l.starts_with("PATCH"))
            .count(),
        1
    );
}

#[test]
fn renames_use_up_the_daily_creation_budget() {
    let (_d, root) = rename_setup();
    fs::create_dir_all(root.join("state")).unwrap();
    let t = now() - 3600;
    let lines: Vec<String> = (0..3)
        .map(|i| json!({"ts": t - i, "kind": "rename", "org": "o", "repo": format!("r{i}"), "lane": "bulk"}).to_string())
        .collect();
    fs::write(root.join("state/ledger.jsonl"), lines.join("\n") + "\n").unwrap();
    let github = Github::script(&format!(
        "{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\n"
    ));
    let out = rename(&root, true);
    assert!(!out.success());
    assert!(out.stdout.contains("daily budget"));
    assert!(only_reads(&github));
}

#[test]
fn an_already_renamed_copy_is_left_alone_and_the_run_is_repeatable() {
    let (_d, root) = rename_setup();
    let github =
        Github::script("GET /repos/o/old 404 {}\nGET /repos/o/new 200 {\"full_name\":\"o/new\"}\n");
    let out = rename(&root, true);
    assert!(out.success());
    assert_eq!(out.verdict(), "already renamed");
    assert!(only_reads(&github));
    assert!(!root.join("state/ledger.jsonl").exists());
}

#[test]
fn a_taken_new_name_an_archived_copy_and_a_missing_copy_write_nothing() {
    let (_d, root) = rename_setup();
    let _github = Github::script("GET /repos/o/old 200 {\"full_name\":\"o/old\"}\nGET /repos/o/new 200 {\"full_name\":\"o/new\"}\n");
    let out = rename(&root, true);
    assert!(!out.success());
    assert_eq!(out.verdict(), "refused");
    let (_d, root) = rename_setup();
    let _github = Github::script("GET /repos/o/old 200 {\"full_name\":\"o/old\",\"archived\":true}\nGET /repos/o/new 404 {}\n");
    assert!(!rename(&root, true).success());
    let (_d, root) = rename_setup();
    let _github = Github::script("GET /repos/o/old 404 {}\nGET /repos/o/new 404 {}\n");
    let out = rename(&root, true);
    assert!(out.success());
    assert_eq!(out.verdict(), "no GitHub copy under either name");
}

#[test]
fn the_kill_switch_and_githubs_wait_stop_even_the_reads() {
    let (_d, root) = rename_setup();
    let github = Github::script(HERE);
    fs::write(root.join("kill"), "").unwrap();
    let out = rename(&root, true);
    assert!(!out.success());
    assert!(out.stdout.contains("kill switch"));
    assert!(github.log().is_empty());
    fs::remove_file(root.join("kill")).unwrap();
    fs::create_dir_all(root.join("paused")).unwrap();
    let t = now();
    fs::write(
        root.join("paused/pace.json"),
        format!(
            r#"[{{"at":{t},"wait_until":{},"cause":"HTTP 429"}}]"#,
            t + 600
        ),
    )
    .unwrap();
    let out = rename(&root, true);
    assert!(!out.success());
    assert!(out.stdout.contains("GitHub asked to wait"));
    assert!(github.log().is_empty());
}

#[test]
fn an_unlisted_pair_and_a_bad_name_are_refused_before_anything_is_read() {
    let (_d, root) = rename_setup();
    let github = Github::script(HERE);
    let out = gate(&root, &["rename", "o/x", "--to", "y"]);
    assert!(!out.success());
    assert!(out.stderr().contains("neither"));
    let out = gate_with(&root, false, &["rename", "o/old", "--to", "a/b"]);
    assert!(!out.success());
    assert!(github.log().is_empty());
}

// The renames list of the gate configuration: `cfrg gate flush` takes due renames first, at the creation pace, and writes the
// end of a batch once into the event log (and posts it once to the notice URL).

fn setup_renames(root: &Path, rows: Value) {
    fs::write(
        root.join("cfg.json"),
        json!({
            "repos": {"o/old": {"lane": "bulk", "source": root.join("source")}},
            "state_dir": root.join("state"),
            "paused_dir": root.join("paused"),
            "kill_switch": root.join("kill"),
            "renames": rows,
            "forge": {"url": "https://forge.example"},
            "notice_url": "https://notice.example/topic"
        })
        .to_string(),
    )
    .unwrap();
}

fn flush(root: &Path, execute: bool) -> Value {
    let out = gate(
        root,
        if execute {
            &["flush", "--execute"]
        } else {
            &["flush"]
        },
    );
    assert!(out.success(), "{}", out.stderr());
    out.json()
}

fn events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("events.log")).map_or(vec![], |t| {
        t.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    })
}

#[test]
fn a_flush_renames_a_due_batch_and_records_its_end_once() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}]),
    );
    fs::write(
        root.join("events.log"),
        "2000-01-01T00:00:00Z o normal -> normal (expected normal)\n",
    )
    .unwrap();
    let script = format!("{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\nPOST https://notice.example/topic 200 ok\n");
    let github = Github::script(&script);
    let report = flush(&root, true);
    let rows = report["flush"].as_array().unwrap();
    assert_eq!(rows[0]["verdict"], "renamed", "{report}");
    assert_eq!(rows[1]["event"], "rename-batch-done");
    assert_eq!(rows[1]["batch"], "A2");
    assert_eq!(rows[1]["notice"]["status"], "200");
    let calls = github.log();
    assert_eq!(calls.iter().filter(|l| l.starts_with("PATCH ")).count(), 1);
    assert_eq!(calls.iter().filter(|l| l.starts_with("POST ")).count(), 1);
    // The notice carries the text of the batch and no credential.
    let notice = github
        .seen()
        .into_iter()
        .find(|s| s.line.starts_with("POST "))
        .unwrap();
    assert_eq!(
        String::from_utf8(notice.body.unwrap()).unwrap(),
        "GitHub rename batch A2 is complete (1 repositories)"
    );
    assert!(notice
        .headers
        .iter()
        .all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
    let ev = events(&root);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["batch"], "A2");
    assert_eq!(ev[0]["repositories"][0]["to"], "o/new");
    let ledger = fs::read_to_string(root.join("state/ledger.jsonl")).unwrap();
    assert!(ledger.contains("\"rename\""), "{ledger}");
    // A second flush reads nothing, writes nothing and does not repeat the event or the notice.
    let before = github.log().len();
    let again = flush(&root, true);
    assert_eq!(github.log().len(), before, "{again}");
    assert_eq!(events(&root).len(), 1);
}

#[test]
fn a_flush_takes_one_rename_per_creation_gap_and_the_batch_waits() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}, {"from": "o/two", "to": "o/twonew", "batch": "A2"}]),
    );
    let script = format!(
        "{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\nGET /repos/o/two 200 {{\"full_name\":\"o/two\",\"archived\":false}}\nGET /repos/o/twonew 404 {{}}\n"
    );
    let github = Github::script(&script);
    let report = flush(&root, true);
    let rows = report["flush"].as_array().unwrap();
    assert_eq!(rows[0]["verdict"], "renamed", "{report}");
    assert!(
        rows[1]["verdict"]
            .as_str()
            .unwrap()
            .starts_with("rename held"),
        "{report}"
    );
    assert_eq!(
        github
            .log()
            .iter()
            .filter(|l| l.starts_with("PATCH "))
            .count(),
        1
    );
    assert!(events(&root).is_empty());
}

#[test]
fn a_dry_flush_lists_due_renames_and_asks_github_nothing() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}]),
    );
    let github = Github::script(HERE);
    let report = flush(&root, false);
    assert_eq!(report["flush"][0]["verdict"], "due (dry run: nothing read)");
    assert!(github.log().is_empty());
    assert!(events(&root).is_empty());
}

#[test]
fn the_kill_switch_stops_the_renames_and_the_whole_flush() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}]),
    );
    fs::create_dir_all(root.join("kill")).unwrap();
    let github = Github::script(HERE);
    let report = flush(&root, true);
    assert!(
        report["flush"][0]["verdict"]
            .as_str()
            .unwrap()
            .starts_with("rename held"),
        "{report}"
    );
    assert!(github.log().is_empty());
}

#[test]
fn a_rename_row_must_stay_in_its_organisation() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "p/new", "batch": "A2"}]),
    );
    let out = gate_with(&root, false, &["flush"]);
    assert!(!out.success());
    assert!(out.stderr().contains("organisation"));
}

// ---- the tag hint to the forge bridge (was tests/it/gate_flush.rs, fake curl) ----

/// `git` in `dir`, as the fixtures of the flush tests need it.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The forge router keeps relay pull request heads on the copy under `refs/heads/cforge/` (cfrg wiki "Bridge design" §3.3): a flush
/// leaves them alone, does not count them (the repository is in sync afterwards, so it is not pushed again on every flush), never
/// pushes a primary branch of that namespace, and hints the forge bridge about each tag it brought to the copy (R45).
#[test]
fn a_relay_head_on_the_copy_survives_the_flush_and_each_arriving_tag_is_hinted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("dest/o")).unwrap();
    git(root, &["init", "-q", "--bare", "src.git"]);
    git(root, &["init", "-q", "--bare", "dest/o/r.git"]);
    git(root, &["init", "-q", "work"]);
    let work = root.join("work");
    git(&work, &["commit", "-q", "--allow-empty", "-m", "old"]);
    git(
        &work,
        &[
            "push",
            "-q",
            "../dest/o/r.git",
            "HEAD:refs/heads/main",
            "HEAD:refs/heads/cforge/gitlab-7",
        ],
    );
    let relay = git(
        root,
        &["-C", "dest/o/r.git", "rev-parse", "cforge/gitlab-7"],
    );
    git(&work, &["commit", "-q", "--allow-empty", "-m", "new"]);
    git(&work, &["tag", "v1"]);
    git(
        &work,
        &[
            "push",
            "-q",
            "../src.git",
            "HEAD:refs/heads/main",
            "HEAD:refs/heads/cforge/own",
            "refs/tags/v1",
        ],
    );

    // The scripted bridge answers 202 and records the request it was given.
    let bridge = Github::script(
        "POST https://bridge.test/hooks/sync 202 \nGET forge 200 {\"private\":false,\"internal\":false}\nGET /repos/o/r 200 {\"private\":false}\n",
    );
    fs::write(
        root.join("cfg.json"),
        json!({
            "repos": {"o/r": {"lane": "bulk", "source": root.join("src.git")}},
            "state_dir": root.join("state"),
            "paused_dir": root.join("paused"),
            "kill_switch": root.join("kill"),
            "quiet_fill": false,
            "sync_hint": {"url": "https://bridge.test/hooks/sync", "key_env": HINT_KEY_ENV},
            "forge": {"url": "https://forge.example"}
        })
        .to_string(),
    )
    .unwrap();
    let origin = format!("file://{}", root.join("dest").display());
    let check = Checked::new(root);
    let flush = |args: &[&str]| -> Value {
        let out = gate_at(root, true, Some(&origin), &check.with(args));
        assert!(out.success(), "{}", out.stderr());
        out.json()
    };

    flush(&["enqueue", "o/r"]);
    let done = flush(&["flush", "--execute"]);
    assert_eq!(done["flush"][0]["verdict"], "pushed", "{done}");
    assert_eq!(
        done["flush"][0]["sync_hints"],
        json!([{"tag": "v1", "status": 202}])
    );
    let dest = |rev: &str| {
        git(
            root,
            &["-C", "dest/o/r.git", "rev-parse", "--verify", "-q", rev],
        )
    };
    assert_eq!(
        dest("main"),
        git(root, &["-C", "src.git", "rev-parse", "main"])
    );
    assert_eq!(dest("v1"), git(root, &["-C", "src.git", "rev-parse", "v1"]));
    assert_eq!(
        dest("cforge/gitlab-7"),
        relay,
        "the relay head is untouched"
    );
    assert!(
        git(
            root,
            &[
                "-C",
                "dest/o/r.git",
                "for-each-ref",
                "refs/heads/cforge/own"
            ]
        )
        .is_empty(),
        "a primary branch in the relay namespace is never pushed"
    );

    // The hint is the bridge's interface: the body names repository and tag, the signature is its HMAC with the key.
    let seen: Vec<Seen> = bridge
        .seen()
        .into_iter()
        .filter(|s| s.line.starts_with("POST "))
        .collect();
    assert_eq!(seen.len(), 1, "one tag arrived, one hint");
    assert_eq!(seen[0].line, "POST https://bridge.test/hooks/sync");
    let body = String::from_utf8(seen[0].body.clone().unwrap()).unwrap();
    assert_eq!(body, r#"{"repository":"o/r","tag":"v1"}"#);
    let sig = seen[0]
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-forgejo-signature"))
        .map(|(_, v)| v.clone())
        .unwrap();
    assert!(cfrgl::hmac::verify_signature(b"k", body.as_bytes(), &sig));
    assert!(
        !seen[0].line.contains(&sig) && !body.contains(&sig),
        "the signature is a header, never part of the address or the body"
    );

    // The relay head does not count: the next flush finds the repository in sync instead of pushing it again.
    flush(&["enqueue", "o/r"]);
    let again = flush(&["flush", "--execute"]);
    assert_eq!(again["flush"][0]["verdict"], "in sync, dequeued", "{again}");
    assert_eq!(
        bridge
            .log()
            .iter()
            .filter(|l| l.starts_with("POST "))
            .count(),
        1,
        "no second hint"
    );
}

// ---- visibility: a private source never reaches a copy that is not private ----

/// A work tree, the gate's source of `o/r` and its destination on disk.
struct Sourced {
    _dir: tempfile::TempDir,
    root: PathBuf,
    check: Checked,
}

impl Sourced {
    fn new() -> Self {
        token();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        fs::create_dir_all(root.join("dest/o")).unwrap();
        git(&root, &["init", "-q", "--bare", "-b", "main", "src.git"]);
        git(
            &root,
            &["init", "-q", "--bare", "-b", "main", "dest/o/r.git"],
        );
        git(&root, &["init", "-q", "-b", "main", "work"]);
        fs::write(
            root.join("cfg.json"),
            json!({
                "repos": {"o/r": {"lane": "bulk", "source": root.join("src.git")}},
                "budgets": {"repo_min_gap_secs": 0},
                "state_dir": root.join("state"),
                "paused_dir": root.join("paused"),
                "kill_switch": root.join("kill"),
                "quiet_fill": false,
                "forge": {"url": "https://forge.example"}
            })
            .to_string(),
        )
        .unwrap();
        let check = Checked::new(&root);
        Self {
            _dir: dir,
            root,
            check,
        }
    }

    /// A commit on the source's main; returns its id.
    fn commit(&self, message: &str) -> String {
        let work = self.root.join("work");
        git(&work, &["commit", "-q", "--allow-empty", "-m", message]);
        git(&work, &["push", "-q", "../src.git", "HEAD:refs/heads/main"]);
        git(&work, &["rev-parse", "HEAD"]).trim().to_string()
    }

    /// The destination's main, empty when nothing arrived.
    fn pushed(&self) -> String {
        git(
            &self.root,
            &[
                "-C",
                "dest/o/r.git",
                "for-each-ref",
                "--format=%(objectname)",
                "refs/heads/main",
            ],
        )
        .trim()
        .to_string()
    }

    fn flush(&self) -> Value {
        let origin = format!("file://{}", self.root.join("dest").display());
        let at = |args: &[&str]| {
            let out = gate_at(&self.root, true, Some(&origin), args);
            assert!(out.success(), "{}", out.stderr());
            out.json()
        };
        at(&["enqueue", "o/r"]);
        at(&self.check.with(&["flush", "--execute"]))["flush"][0].clone()
    }
}

fn answering(forge: &str, github: &str) -> Github {
    Github::script(&format!("GET forge {forge}\nGET /repos/o/r {github}\n"))
}

#[test]
fn a_private_source_is_pushed_only_to_a_private_copy() {
    // (the forge says, GitHub says, pushed)
    for (source, github, pushed) in [
        (
            "200 {\"private\":true,\"internal\":false}",
            "200 {\"private\":true}",
            true,
        ),
        (
            "200 {\"private\":true,\"internal\":false}",
            "200 {\"private\":false}",
            false,
        ),
        ("200 {\"private\":true}", "502 {}", false),
        (
            "200 {\"private\":false,\"internal\":false}",
            "200 {\"private\":false}",
            true,
        ),
        ("404 {}", "200 {\"private\":false}", false),
        ("404 {}", "200 {\"private\":true}", true),
        (
            "200 {\"private\":false,\"internal\":true}",
            "200 {\"private\":false}",
            false,
        ),
        ("200 {\"private\":false}", "200 {\"private\":false}", false),
    ] {
        let world = Sourced::new();
        let tip = world.commit("one");
        let api = answering(source, github);
        let row = world.flush();
        // the copy is read only for a source that is not proven public: no request more for every other push
        assert_eq!(
            api.log()
                .iter()
                .any(|line| line.ends_with("/repos/o/r") && line.contains("api.example")),
            source != "200 {\"private\":false,\"internal\":false}",
            "{source} {github} {:?}",
            api.log()
        );
        assert_eq!(
            row["verdict"] == "pushed",
            pushed,
            "{source} {github} {row}"
        );
        assert_eq!(world.pushed() == tip, pushed, "{source} {github}");
    }
}

#[test]
fn a_private_source_is_not_created_as_a_public_repository() {
    let world = Sourced::new();
    let origin = format!("file://{}", world.root.join("dest").display());
    let api = Github::script(
        "GET forge 200 {\"full_name\":\"o/r\",\"private\":true,\"internal\":false}\nGET /repos/o/r 404 {}\n",
    );
    let out = gate_at(
        &world.root,
        true,
        Some(&origin),
        &["create", "o/r", "--execute"],
    );
    assert!(!out.success(), "{}", out.stdout);
    assert!(out.stdout.contains("nothing is created"), "{}", out.stdout);
    assert!(
        !api.log().iter().any(|line| line.starts_with("POST ")),
        "{:?}",
        api.log()
    );
}

/// The top-level keys of the configuration the deployed gate reads, plus the `forge` block.
#[test]
fn todays_configuration_with_the_forge_block_loads_and_without_it_an_executing_gate_refuses_at_start(
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut config = json!({
        "budgets": {}, "diverged": "force-ours", "hold_tags": false, "own_identities": [], "quiet_fill": true,
        "kill_switch": root.join("kill"), "paused_dir": root.join("paused"), "state_dir": root.join("state"),
        "repos": {"o/r": {"description": "d", "lane": "bulk", "private": false, "source": root.join("src.git")}},
        "sync_hint": {"ca_file": "/ca/ca.crt", "key_env": "CFRG_SYNC_KEY", "url": "https://bridge.test/hooks/sync"},
        "forge": {"url": "https://forge.example", "ca_file": "/ca/ca.crt"}
    });
    fs::write(root.join("cfg.json"), config.to_string()).unwrap();
    crate::gate::Config::load(&root.join("cfg.json")).unwrap();
    config.as_object_mut().unwrap().remove("forge");
    fs::write(root.join("cfg.json"), config.to_string()).unwrap();
    let out = gate_with(root, true, &["flush", "--execute"]);
    assert!(
        out.stderr().contains("no `forge` block"),
        "{}",
        out.stderr()
    );
}

/// A stand-in for `cidx check` over the refs it is handed. A commit message with the word of the pattern list is a private
/// finding, one with `NOLICENCE` a licence finding. A file `move` beside it names an object that `main` moves to while it
/// reads, as a fetch of another call would.
const CHECK: &str = r#"#!/bin/sh
repo=$3 rev=$5 refs=$7 list=$9 dir=${0%/*}
ids=$(cut -d' ' -f1 "$refs")
echo $ids >> "$dir/read"
not=
while [ $# -gt 0 ]; do if [ "$1" = --not ]; then not="$not ^$2"; fi; shift; done
said=$(git -C "$repo" log --format=%B $rev $ids $not)
found=
if echo "$said" | grep -q -f "$list"; then found='{"part":"private","kind":"private-identifier"}'; fi
# the licence part reads the tree at the revision, whatever is there already
if git -C "$repo" log --format=%B $rev | grep -q NOLICENCE; then found="$found${found:+,}"'{"part":"licence","kind":"missing-licence"}'; fi
if echo "$said" | grep -q DATED; then found="$found${found:+,}"'{"part":"private","kind":"date","report_only":true}'; fi
if [ -f "$dir/move" ]; then git -C "$repo" update-ref refs/heads/main "$(cat "$dir/move")"; fi
echo "{\"findings\":[$found]}"
[ -z "$(echo "$found" | sed 's/{[^}]*report_only[^}]*}//g; s/,//g')" ]
"#;

/// The private word of these tests.
const WORD: &str = "zyxmachine";

/// The stand-in check and its pattern list beside a test's gate.
struct Checked {
    dir: PathBuf,
}

impl Checked {
    fn new(root: &Path) -> Self {
        let dir = root.join("check");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("list"), format!("{WORD}\n")).unwrap();
        fs::write(dir.join("source"), CHECK).unwrap();
        // copied by another process, so that no thread of this one still holds the program open for writing
        let done = std::process::Command::new("install")
            .args(["-m", "755"])
            .arg(dir.join("source"))
            .arg(dir.join("cidx"))
            .status()
            .unwrap();
        assert!(done.success());
        Self { dir }
    }

    /// `args` behind the options that name the check.
    fn with<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        let path = |name: &str| -> &'a str {
            Box::leak(self.dir.join(name).display().to_string().into_boxed_str())
        };
        let mut all = Vec::new();
        for (option, file) in [("--check-program", "cidx"), ("--patterns", "list")] {
            if !args.contains(&option) {
                all.extend([option, path(file)]);
            }
        }
        all.extend(args);
        all
    }

    /// One line per run of the check: the ids it was handed.
    fn runs(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("read"))
            .map_or(vec![], |t| t.lines().map(String::from).collect())
    }
}

/// A work tree, the gate's source of `o/r` and its destination on disk.
struct Mirrored {
    _dir: tempfile::TempDir,
    root: PathBuf,
    check: Checked,
}

impl Mirrored {
    fn new(private: bool) -> Self {
        token();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        fs::create_dir_all(root.join("dest/o")).unwrap();
        git(&root, &["init", "-q", "--bare", "-b", "main", "src.git"]);
        git(
            &root,
            &["init", "-q", "--bare", "-b", "main", "dest/o/r.git"],
        );
        git(&root, &["init", "-q", "-b", "main", "work"]);
        let check = Checked::new(&root);
        let world = Self {
            _dir: dir,
            root,
            check,
        };
        world.configure(private, "pointers");
        world
    }

    fn configure(&self, private: bool, lfs: &str) {
        fs::write(
            self.root.join("cfg.json"),
            json!({
                "repos": {"o/r": {"lane": "bulk", "source": self.root.join("src.git"), "private": private, "lfs": lfs}},
                "budgets": {"repo_min_gap_secs": 0},
                "state_dir": self.root.join("state"),
                "paused_dir": self.root.join("paused"),
                "kill_switch": self.root.join("kill"),
                "quiet_fill": false,
                "forge": {"url": "https://forge.example"}
            })
            .to_string(),
        )
        .unwrap();
    }

    /// A commit on the source's main; returns its id.
    fn commit(&self, message: &str) -> String {
        let work = self.root.join("work");
        git(&work, &["commit", "-q", "--allow-empty", "-m", message]);
        git(&work, &["push", "-q", "../src.git", "HEAD:refs/heads/main"]);
        git(&work, &["rev-parse", "HEAD"]).trim().to_string()
    }

    fn pushed(&self) -> String {
        git(
            &self.root,
            &[
                "-C",
                "dest/o/r.git",
                "for-each-ref",
                "--format=%(objectname)",
                "refs/heads/main",
            ],
        )
        .trim()
        .to_string()
    }

    /// Enqueues `o/r` and flushes with `extra`; the row of the report.
    fn flush(&self, extra: &[&str]) -> Value {
        let origin = format!("file://{}", self.root.join("dest").display());
        let at = |args: &[&str]| -> Value {
            let out = gate_at(&self.root, true, Some(&origin), args);
            assert!(out.success(), "{}", out.stderr());
            out.json()
        };
        at(&["enqueue", "o/r"]);
        let _forge = self.forge();
        at(&self.check.with(extra))["flush"][0].clone()
    }

    /// Unless the test scripts its own answers: the forge says of the source what the configuration says of the entry.
    fn forge(&self) -> Option<Github> {
        if HTTP.with(|h| h.borrow().is_some()) {
            return None;
        }
        let config: Value =
            serde_json::from_str(&fs::read_to_string(self.root.join("cfg.json")).unwrap()).unwrap();
        let private = config["repos"]["o/r"]["private"] == true;
        Some(Github::script(&format!(
            "GET forge 200 {{\"private\":{private},\"internal\":false}}\nGET /repos/o/r 200 {{\"private\":{private}}}\n"
        )))
    }

    /// The events so far, as (stopped, data).
    fn events(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.root.join("state/events.jsonl")).unwrap_or_default();
        assert!(!text.contains(WORD), "{text}");
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .inspect(|event| assert_eq!(event["type"], "gate.publish_check"))
            .map(|event| event["data"].clone())
            .collect()
    }
}

const EXECUTE: &[&str] = &["flush", "--execute"];

#[test]
fn a_public_push_with_a_private_value_is_refused_recorded_and_not_read_again() {
    let world = Mirrored::new(false);
    world.commit(&format!("set up {WORD}"));
    let row = world.flush(EXECUTE);
    assert_eq!(
        row["verdict"], "held: the exchange check refused it",
        "{row}"
    );
    assert_eq!(row["check"]["private"], 1, "{row}");
    assert!(!row.to_string().contains(WORD), "{row}");
    assert_eq!(world.pushed(), "");
    let event = json!({"repository": "o/r", "stopped": true, "private": 1, "secrets": 0, "licence": 0, "stale_allow": 0});
    assert_eq!(world.events(), std::slice::from_ref(&event));

    let again = world.flush(EXECUTE);
    assert_eq!(again["diverged"]["hold"], "check-refused", "{again}");
    assert_eq!(
        world.check.runs().len(),
        1,
        "the same refs are not read twice"
    );
    assert_eq!(world.events(), [event]);

    // a new commit is read again, and the value is still in the history
    world.commit("another");
    let row = world.flush(EXECUTE);
    assert_eq!(
        row["verdict"], "held: the exchange check refused it",
        "{row}"
    );
    assert_eq!((world.check.runs().len(), world.events().len()), (2, 2));
}

#[test]
fn a_repository_that_turns_public_is_read_whole_before_its_next_push() {
    let world = Mirrored::new(true);
    let first = world.commit(&format!("set up {WORD}"));
    assert_eq!(world.flush(EXECUTE)["verdict"], "pushed");
    assert!(
        world.check.runs().is_empty(),
        "a private destination is not checked"
    );

    world.configure(false, "pointers");
    let second = world.commit("harmless");
    let row = world.flush(EXECUTE);
    assert_eq!(row["check"]["private"], 1, "{row}");
    assert_eq!((world.pushed(), world.check.runs()), (first, vec![second]));
}

#[test]
fn what_is_pushed_is_what_was_read_also_when_the_source_moves_meanwhile() {
    let world = Mirrored::new(false);
    let checked = world.commit("harmless");
    let later = world.commit(&format!("then {WORD}"));
    git(
        &world.root,
        &["-C", "src.git", "update-ref", "refs/heads/main", &checked],
    );
    fs::write(world.check.dir.join("move"), &later).unwrap();
    let row = world.flush(EXECUTE);
    assert_eq!(row["verdict"], "pushed", "{row}");
    assert_eq!(
        (world.pushed(), world.check.runs()),
        (checked.clone(), vec![checked])
    );

    fs::remove_file(world.check.dir.join("move")).unwrap();
    assert_eq!(world.flush(EXECUTE)["check"]["private"], 1);
}

#[test]
fn licence_findings_are_reported_and_stop_only_when_the_operator_says_so() {
    let world = Mirrored::new(false);
    let first = world.commit("NOLICENCE");
    let row = world.flush(EXECUTE);
    assert_eq!(
        (&row["verdict"], &row["check"]["licence"]),
        (&json!("pushed"), &json!(1)),
        "{row}"
    );
    assert_eq!(world.pushed(), first);
    assert_eq!(world.events()[0]["stopped"], false);

    world.commit("more");
    let row = world.flush(&["--licence-stops", "flush", "--execute"]);
    assert_eq!(
        row["verdict"], "held: the exchange check refused it",
        "{row}"
    );
    assert_eq!(world.pushed(), first);
    assert_eq!(world.events()[1]["stopped"], true);
    // without the setting the hold falls
    assert_eq!(world.flush(EXECUTE)["verdict"], "pushed");
}

#[test]
fn a_check_that_cannot_run_stops_the_push_and_is_tried_again() {
    let world = Mirrored::new(false);
    world.commit("harmless");
    // without a pattern list nothing public goes out
    let origin = format!("file://{}", world.root.join("dest").display());
    assert!(gate_at(&world.root, true, None, &["enqueue", "o/r"]).success());
    let row = gate_at(&world.root, true, Some(&origin), EXECUTE).json()["flush"][0].clone();
    let verdict = row["verdict"].as_str().unwrap();
    assert!(verdict.contains("no pattern list is configured"), "{row}");
    assert_eq!(world.pushed(), "");

    for (extra, why) in [
        (
            ["--check-program", "/no/such/program"],
            "`cidx` cannot be run",
        ),
        (["--check-program", "false"], "its report cannot be read"),
    ] {
        let row = world.flush(&[extra[0], extra[1], "flush", "--execute"]);
        let verdict = row["verdict"].as_str().unwrap();
        assert!(
            verdict.starts_with("held: the exchange check cannot run: "),
            "{row}"
        );
        assert!(verdict.contains(why), "{row}");
        assert_eq!(world.pushed(), "");
    }
    world.configure(false, "payload");
    let row = world.flush(EXECUTE);
    assert!(
        row["verdict"].as_str().unwrap().contains("LFS payloads"),
        "{row}"
    );
    let events = world.events();
    assert_eq!(events.len(), 4);
    assert!(
        events
            .iter()
            .all(|e| e["stopped"] == true && e["error"].is_string()),
        "{events:?}"
    );

    world.configure(false, "pointers");
    assert_eq!(world.flush(EXECUTE)["verdict"], "pushed");
}

#[test]
fn a_dry_run_reads_and_says_but_records_and_holds_nothing() {
    let world = Mirrored::new(false);
    world.commit(WORD);
    let row = world.flush(&["flush"]);
    assert_eq!(row["check"]["private"], 1, "{row}");
    assert!(world.events().is_empty());
    assert!(!world.root.join("state/diverged.json").exists());
}

#[test]
fn a_refused_repository_is_not_created() {
    let world = Mirrored::new(false);
    fs::remove_dir_all(world.root.join("dest/o/r.git")).unwrap();
    world.commit(WORD);
    // the forge has it, so that the check is what keeps it from being created
    let github = Github::script(&format!(
        "GET forge 200 {{\"full_name\":\"o/r\",\"private\":false,\"internal\":false}}\n{HERE}"
    ));
    let row = world.flush(&["flush", "--create", "--execute"]);
    assert_eq!(
        row["verdict"], "held: the exchange check refused it",
        "{row}"
    );
    assert!(
        github.log().iter().all(|call| !call.starts_with("POST ")),
        "{:?}",
        github.log()
    );
}

#[test]
fn what_the_destination_has_already_is_not_judged_again() {
    let world = Mirrored::new(false);
    world.commit(&format!("set up {WORD}"));
    // it is there already, however it got there
    git(
        &world.root.join("work"),
        &["push", "-q", "../dest/o/r.git", "HEAD:refs/heads/main"],
    );
    let next = world.commit("harmless");
    let row = world.flush(EXECUTE);
    assert_eq!(row["verdict"], "pushed", "{row}");
    assert_eq!(world.pushed(), next);
    world.commit(&format!("again {WORD}"));
    let row = world.flush(EXECUTE);
    assert_eq!(
        row["verdict"], "held: the exchange check refused it",
        "{row}"
    );
    assert_eq!(world.pushed(), next);
}

#[test]
fn a_kind_that_is_only_reported_does_not_hold() {
    let world = Mirrored::new(false);
    let first = world.commit("DATED");
    let row = world.flush(EXECUTE);
    assert_eq!(
        (&row["verdict"], &row["check"]["report_only"]),
        (&json!("pushed"), &json!(1)),
        "{row}"
    );
    assert_eq!(world.pushed(), first);
}

#[test]
fn a_hold_of_another_version_holds_and_does_not_fail_the_flush() {
    let world = Mirrored::new(false);
    world.commit(&format!("set up {WORD}"));
    world.flush(EXECUTE);
    let file = world.root.join("state/diverged.json");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("check-refused"), "{text}");
    fs::write(&file, text.replace("check-refused", "a-later-word")).unwrap();
    let row = world.flush(EXECUTE);
    assert_eq!(
        row["verdict"], "held, unknown reason; not pushed, see status",
        "{row}"
    );
    assert_eq!(world.pushed(), "");
}

#[test]
fn what_a_private_repository_got_without_this_check_is_read_when_it_turns_public() {
    let world = Mirrored::new(true);
    world.commit(&format!("set up {WORD}"));
    // it is on the destination, but no flush of this gate put it there
    git(
        &world.root.join("work"),
        &["push", "-q", "../dest/o/r.git", "HEAD:refs/heads/main"],
    );
    let there = world.pushed();
    assert_eq!(world.flush(EXECUTE)["verdict"], "in sync, dequeued");
    world.configure(false, "pointers");
    world.commit("harmless");
    let row = world.flush(EXECUTE);
    assert_eq!(
        row["verdict"], "held: the exchange check refused it",
        "{row}"
    );
    assert_eq!(world.pushed(), there);
}

// ---- an exact copy of every repository: what a fill queues, creates and publishes by itself ----

/// Bare sources `o/<name>.git` (with one commit on `main` unless named in `empty`) and the folder of the copies, with a
/// configuration without gaps between writes.
fn copies_setup(
    repos: &[(&str, bool)],
    empty: &[&str],
    extra: Value,
) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    git(&root, &["init", "-q", "work"]);
    git(
        &root.join("work"),
        &["commit", "-q", "--allow-empty", "-m", "one"],
    );
    let mut listed = serde_json::Map::new();
    for (name, private) in repos {
        let source = root.join(format!("src/{name}.git"));
        fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "-q", "--bare"]);
        if !empty.contains(name) {
            git(
                &root.join("work"),
                &[
                    "push",
                    "-q",
                    source.to_str().unwrap(),
                    "HEAD:refs/heads/main",
                ],
            );
        }
        listed.insert(
            (*name).into(),
            json!({"source": source, "private": private}),
        );
    }
    let mut config = json!({
        "repos": listed,
        "state_dir": root.join("state"),
        "paused_dir": root.join("paused"),
        "kill_switch": root.join("kill"),
        "quiet_fill": false,
        "forge": {"url": "https://forge.test"},
        "budgets": {"create_min_gap_secs": 0, "repo_min_gap_secs": 0}
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
        config[key] = value.clone();
    }
    fs::write(root.join("cfg.json"), config.to_string()).unwrap();
    (dir, root)
}

fn fill(root: &Path) -> Value {
    let origin = format!("file://{}", root.join("dest").display());
    let check = Checked::new(root);
    let out = gate_at(
        root,
        true,
        Some(&origin),
        &check.with(&["flush", "--create", "--execute"]),
    );
    assert!(out.success(), "{}", out.stderr());
    out.json()
}

fn listing(org: &str, repos: &str) -> String {
    format!("GET /orgs/{org}/repos?type=all&per_page=100&page=1 200 {repos}\n")
}

/// The forge's word that these sources are public.
fn public(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| {
            format!("GET https://forge.test/api/v1/repos/{name} 200 {{\"full_name\":\"{name}\",\"private\":false,\"internal\":false}}\n")
        })
        .collect()
}

fn verdict_of<'a>(report: &'a Value, repo: &str) -> &'a str {
    report["flush"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["repo"] == repo)
        .map_or("", |row| row["verdict"].as_str().unwrap())
}

fn writes(github: &Github) -> Vec<String> {
    github
        .log()
        .into_iter()
        .filter(|line| !line.starts_with("GET "))
        .collect()
}

#[test]
fn nothing_is_created_under_a_name_that_a_rename_is_still_to_give() {
    let (_dir, root) = copies_setup(
        &[("o/new", false)],
        &[],
        json!({"renames": [{"from": "o/old", "to": "o/new", "batch": "b1"}]}),
    );
    let github = Github::script(&format!(
        "GET /repos/o/old 200 {{\"full_name\":\"o/old\",\"archived\":true}}\nGET /repos/o/new 404 \n{}",
        listing("o", r#"[{"name":"old","private":false}]"#)
    ));
    let report = fill(&root);
    assert!(writes(&github).is_empty(), "{:?}", writes(&github));
    assert!(report.to_string().contains("rename refused"), "{report}");
    // Queued by a push of the new name, it waits; asked to create it by hand, the gate refuses.
    gate(&root, &["enqueue", "o/new"]);
    let report = fill(&root);
    assert!(
        verdict_of(&report, "o/new").starts_with("waits for its rename"),
        "{report}"
    );
    let out = gate(&root, &["create", "o/new", "--execute"]);
    assert!(out.stderr().contains("still due"), "{}", out.stderr());
    assert!(writes(&github).is_empty(), "{:?}", writes(&github));
    let status = gate(&root, &["status"]).json();
    assert_eq!(
        status["copies"]["github"]["old_name"],
        json!([{"repo": "o/new", "copy": "o/old"}])
    );
}

#[test]
fn a_listed_repository_with_content_and_no_copy_is_queued_without_a_push() {
    let (_dir, root) = copies_setup(
        &[("o/full", false), ("o/empty", false), ("hidden/r", false)],
        &["o/empty"],
        json!({}),
    );
    let github = Github::script(&format!(
        "{}{}GET /repos/o/full 404 \nPOST /orgs/o/repos 201 {{\"id\":1,\"private\":false}}\n",
        public(&["o/full"]),
        listing("o", "[]")
    ));
    let report = fill(&root);
    assert_eq!(
        writes(&github),
        ["POST https://api.example/orgs/o/repos"],
        "{report}"
    );
    let status = gate(&root, &["status"]).json();
    assert_eq!(
        status["copies"]["github"]["none"],
        json!(["o/empty"]),
        "{status}"
    );
    assert_eq!(
        status["copies"]["github"]["unknown"],
        json!(["hidden/r"]),
        "{status}"
    );
    assert_eq!(status["copies"]["github"]["have"], 1, "{status}");
}

#[test]
fn a_failed_creation_is_recorded_and_the_fill_goes_on_and_takes_it_last() {
    let (_dir, root) = copies_setup(&[("bad/r", false), ("o/r", false)], &[], json!({}));
    let github = Github::script(&format!(
        "{}{}{}GET /repos/bad/r 404 \nGET /repos/o/r 404 \nPOST /orgs/bad/repos 403 \nPOST /orgs/o/repos 201 {{\"id\":1}}\n",
        public(&["bad/r", "o/r"]),
        listing("bad", "[]"),
        listing("o", "[]")
    ));
    let report = fill(&root);
    assert_eq!(verdict_of(&report, "bad/r"), "creation failed", "{report}");
    assert_eq!(
        writes(&github),
        [
            "POST https://api.example/orgs/bad/repos",
            "POST https://api.example/orgs/o/repos"
        ],
        "{report}"
    );
    let status = gate(&root, &["status"]).json();
    assert!(
        status["copies"]["github"]["failed"]["bad/r"]["reason"]
            .as_str()
            .unwrap()
            .contains("403"),
        "{status}"
    );
    // The next fill takes what failed after the rest.
    let report = fill(&root);
    let order: Vec<&str> = report["flush"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["repo"].as_str())
        .collect();
    assert_eq!(order.last(), Some(&"bad/r"), "{report}");
}

#[test]
fn a_private_copy_of_a_public_repository_is_made_public_only_when_the_forge_has_all_it_holds() {
    let (_dir, root) = copies_setup(&[("o/same", false), ("o/more", false)], &[], json!({}));
    for name in ["same", "more"] {
        let copy = root.join(format!("dest/o/{name}.git"));
        fs::create_dir_all(&copy).unwrap();
        git(&copy, &["init", "-q", "--bare"]);
        git(
            &root.join("work"),
            &["push", "-q", copy.to_str().unwrap(), "HEAD:refs/heads/main"],
        );
    }
    git(&root, &["clone", "-q", "dest/o/more.git", "other"]);
    git(
        &root.join("other"),
        &["commit", "-q", "--allow-empty", "-m", "only on the copy"],
    );
    git(
        &root.join("other"),
        &["push", "-q", "origin", "HEAD:refs/pull/1/head"],
    );
    let github = Github::script(&format!(
        "{}{}PATCH /repos/o/same 200 {{}}\n",
        public(&["o/same", "o/more"]),
        listing(
            "o",
            r#"[{"name":"same","private":true},{"name":"more","private":true}]"#
        )
    ));
    let report = fill(&root);
    assert_eq!(
        verdict_of(&report, "o/same"),
        "copy made public",
        "{report}"
    );
    assert!(
        verdict_of(&report, "o/more").contains("the forge does not have refs/pull/1/head"),
        "{report}"
    );
    assert_eq!(writes(&github), ["PATCH https://api.example/repos/o/same"]);
}

#[test]
fn a_rename_that_fails_does_not_hold_back_the_ones_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup_renames(
        root,
        json!([{"from": "o/gone", "to": "o/g2", "batch": "b"}, {"from": "o/old", "to": "o/new", "batch": "b"}]),
    );
    let _github = Github::script("GET /repos/o/old 404 \nGET /repos/o/new 404 \n");
    let report = flush(root, true);
    let rows = report["flush"].to_string();
    assert!(
        rows.contains("rename failed") && rows.contains("no GitHub copy under either name"),
        "{report}"
    );
}

/// [`fill`], and whether the flush asked its caller to run it again.
fn fill_again(root: &Path) -> (Value, bool) {
    AGAIN.with(|a| a.set(false));
    let report = fill(root);
    let again = AGAIN.with(std::cell::Cell::get);
    assert_eq!(report["work_left"], again, "{report}");
    (report, again)
}

/// Two public repositories without a copy, `gap` seconds apart.
fn two_to_create(gap: u64, post: &str) -> (tempfile::TempDir, PathBuf, Github) {
    let (dir, root) = copies_setup(
        &[("o/a", false), ("o/b", false)],
        &[],
        json!({"budgets": {"create_min_gap_secs": gap, "repo_min_gap_secs": 0}}),
    );
    let github = Github::script(&format!(
        "{}{}GET /repos/o/a 404 \nGET /repos/o/b 404 \nPOST /orgs/o/repos {post}\n",
        public(&["o/a", "o/b"]),
        listing("o", "[]")
    ));
    (dir, root, github)
}

#[test]
fn a_creation_that_only_the_gap_holds_asks_for_another_flush() {
    let (_dir, root, _github) = two_to_create(300, "201 {\"id\":1}");
    let (report, again) = fill_again(&root);
    assert!(
        verdict_of(&report, "o/b").starts_with("creation held"),
        "{report}"
    );
    assert!(again, "{report}");
}

#[test]
fn a_held_run_asks_nothing_about_the_repositories_it_holds() {
    let names = ["o/a", "o/b", "o/c", "o/d"];
    let (_dir, root) = copies_setup(
        &names.map(|name| (name, false)),
        &[],
        json!({"budgets": {"create_min_gap_secs": 300, "repo_min_gap_secs": 0}}),
    );
    let github = Github::script(&format!(
        "{}{}POST /orgs/o/repos 201 {{\"id\":1}}\n",
        public(&names),
        listing("o", "[]")
    ));
    let asked = || DESTINATIONS.with(|d| d.take());
    let about = |log: &[String], name: &str| log.iter().filter(|l| l.ends_with(name)).count();
    // one creation: only the repository whose turn it is is asked about
    asked();
    let (_report, again) = fill_again(&root);
    assert!(again);
    assert_eq!(asked(), ["o/a"]);
    let first = github.log();
    for held in &names[1..] {
        assert_eq!(about(&first, held), 0, "{first:?}");
    }
    // the next run, inside the gap: the list of the organisation and nothing else (the new copy is not in it here)
    let (report, again) = fill_again(&root);
    assert!(again, "{report}");
    assert!(asked().is_empty(), "{report}");
    let second = github.log().split_off(first.len());
    assert_eq!(
        second,
        ["GET https://api.example/orgs/o/repos?type=all&per_page=100&page=1"],
        "{report}"
    );
    // a wait GitHub asked for: nothing at all is asked
    crate::gate::record_rate_limit(&root.join("paused"), now(), 900, "HTTP 429").unwrap();
    let before = github.log().len();
    let (report, again) = fill_again(&root);
    assert!(again, "{report}");
    assert!(asked().is_empty(), "{report}");
    assert_eq!(github.log().len(), before, "{report}");
}

#[test]
fn a_failed_creation_and_a_used_up_budget_are_not_work_left() {
    // the creation fails: it waits for an event, not for the gap
    let (_dir, root, _github) = two_to_create(0, "403 ");
    let (report, again) = fill_again(&root);
    assert_eq!(verdict_of(&report, "o/a"), "creation failed", "{report}");
    assert!(!again, "{report}");
    // the day's creations are used up
    let (_dir, root) = copies_setup(
        &[("o/a", false)],
        &[],
        json!({"budgets": {"new_repos_per_day": 0}}),
    );
    let _github = Github::script(&format!(
        "{}{}GET /repos/o/a 404 \n",
        public(&["o/a"]),
        listing("o", "[]")
    ));
    gate(&root, &["enqueue", "o/a"]);
    let (report, again) = fill_again(&root);
    assert!(
        verdict_of(&report, "o/a").starts_with("creation held"),
        "{report}"
    );
    assert!(!again, "{report}");
}

#[test]
fn a_wait_that_github_asked_for_is_work_left_while_something_is_queued() {
    let (_dir, root, _github) = two_to_create(0, "201 {\"id\":1}");
    crate::gate::record_rate_limit(&root.join("paused"), now(), 900, "HTTP 429").unwrap();
    gate(&root, &["enqueue", "o/a"]);
    let (report, again) = fill_again(&root);
    assert!(again, "{report}");
    // with the kill switch set nothing goes, however long one waits
    fs::write(root.join("kill"), "").unwrap();
    let (report, again) = fill_again(&root);
    assert!(!again, "{report}");
}

#[test]
fn nothing_is_created_for_a_repository_the_forge_does_not_have_under_that_name() {
    // renamed, deleted, answering under another name, and not answering at all; private ones too
    for forge in ["301 ", "404 {}", "200 {\"full_name\":\"o/newer\"}", "502 "] {
        let (_dir, root) = copies_setup(&[("o/r", true)], &[], json!({}));
        let github = Github::script(&format!(
            "{}GET https://forge.test/api/v1/repos/o/r {forge}\nGET /repos/o/r 404 \n",
            listing("o", "[]")
        ));
        let (report, again) = fill_again(&root);
        assert_eq!(
            verdict_of(&report, "o/r"),
            "listed, but not on the forge: nothing is created",
            "{forge} {report}"
        );
        assert!(writes(&github).is_empty(), "{:?}", writes(&github));
        assert!(!again, "{report}");
        let out = gate(&root, &["create", "o/r", "--private", "--execute"]);
        assert!(
            out.stderr().contains("not on the forge"),
            "{}",
            out.stderr()
        );
        assert!(writes(&github).is_empty(), "{:?}", writes(&github));
    }
}

#[test]
fn a_copy_that_was_there_and_is_gone_is_not_created_again_by_itself() {
    let (_dir, root) = copies_setup(&[("o/r", false)], &[], json!({}));
    {
        let _there = Github::script(&format!(
            "{}{}",
            public(&["o/r"]),
            listing("o", r#"[{"name":"r","private":false}]"#)
        ));
        fill(&root);
    }
    let github = Github::script(&format!(
        "{}{}GET /repos/o/r 404 \nPOST /orgs/o/repos 201 {{\"id\":1}}\n",
        public(&["o/r"]),
        listing("o", "[]")
    ));
    // deleted at GitHub: not queued by the fill, and not created when a push queues it
    let report = fill(&root);
    assert!(writes(&github).is_empty(), "{report}");
    let status = gate(&root, &["status"]).json();
    assert_eq!(
        status["copies"]["github"]["gone"],
        json!(["o/r"]),
        "{status}"
    );
    gate(&root, &["enqueue", "o/r"]);
    let (report, again) = fill_again(&root);
    assert!(
        verdict_of(&report, "o/r").starts_with("was on GitHub"),
        "{report}"
    );
    assert!(writes(&github).is_empty(), "{:?}", writes(&github));
    assert!(!again, "{report}");
    // a person brings it back
    let out = gate(&root, &["create", "o/r", "--execute"]);
    assert!(out.success(), "{}", out.stderr());
    assert_eq!(writes(&github), ["POST https://api.example/orgs/o/repos"]);
}

/// Every file below `dir` with its bytes.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    found.sort();
    found
}

#[test]
fn a_dry_fill_previews_every_creation_and_publication_and_writes_nothing() {
    let names = [
        "o/a", "o/b", "o/c", "o/gone", "o/empty", "o/shown", "o/kept",
    ];
    let (_dir, root) = copies_setup(
        &names.map(|name| (name, name == "o/b")),
        &["o/empty"],
        json!({"budgets": {"create_min_gap_secs": 300, "repo_min_gap_secs": 0}}),
    );
    fs::create_dir_all(root.join("state")).unwrap();
    fs::write(root.join("state/seen.json"), "[\"o/gone\"]").unwrap();
    let forge = public(&["o/a", "o/c", "o/shown"])
        + "GET https://forge.test/api/v1/repos/o/b 200 {\"full_name\":\"o/b\",\"private\":true,\"internal\":false}\n";
    let held = r#"[{"name":"shown","private":true},{"name":"kept","private":false}]"#;
    let github = Github::script(&format!("{forge}{}", listing("o", held)));
    let origin = format!("file://{}", root.join("dest").display());
    let preview = |root: &Path| {
        let out = gate_at(root, true, Some(&origin), &["flush", "--create"]);
        assert!(out.success(), "{}", out.stderr());
        out.stdout
    };
    let before = files(&root.join("state"));
    let said = preview(&root);
    for line in [
        "would create o/a public",
        "would create o/b private",
        "would create o/c public",
        "would do nothing: o/gone: was on GitHub",
        "would do nothing: o/empty: source has no branches",
        "would do nothing: o/shown: copy stays private",
        "would create 2 public and 1 private, rename 0, make public 0, set settings of 0; nothing for 3; 1 in place",
        "1 GitHub API requests",
    ] {
        assert!(said.contains(line), "{line}\n{said}");
    }
    assert_eq!(files(&root.join("state")), before);
    assert!(writes(&github).is_empty(), "{:?}", github.log());
    let listed: Vec<String> = github
        .log()
        .into_iter()
        .filter(|l| l.contains("api.example"))
        .collect();
    assert_eq!(listed.len(), 1, "{listed:?}");
    // under the kill switch every line is still there, from the lists a fill has read, and GitHub is not asked
    fs::write(
        root.join("state/copies.json"),
        r#"{"read_at":7,"orgs":["o"],"repos":{"o/kept":false}}"#,
    )
    .unwrap();
    fs::write(root.join("kill"), "").unwrap();
    let before = files(&root.join("state"));
    let asked = github.log().len();
    let said = preview(&root);
    for line in [
        "would create o/a public",
        "would create o/c public",
        "lists as read at 7",
    ] {
        assert!(said.contains(line), "{line}\n{said}");
    }
    assert_eq!(files(&root.join("state")), before);
    assert!(
        github.log()[asked..]
            .iter()
            .all(|l| l.contains("forge.test")),
        "{:?}",
        github.log()
    );
}

#[test]
fn a_held_repository_takes_no_creation_slot() {
    let (_dir, root) = copies_setup(
        &[("o/a", true), ("o/b", true)],
        &[],
        json!({"budgets": {"new_repos_per_day": 1, "create_min_gap_secs": 0, "repo_min_gap_secs": 0}}),
    );
    let file = root.join("cfg.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    config["repos"]["o/a"]["held"] = json!(true);
    fs::write(&file, config.to_string()).unwrap();
    let forge =
        "GET https://forge.test/api/v1/repos/o/b 200 {\"full_name\":\"o/b\",\"private\":true,\"internal\":false}\n";
    let _github = Github::script(&format!("{forge}{}", listing("o", "[]")));
    fill(&root);
    let queue = fs::read_to_string(root.join("state/queue.json")).unwrap_or_default();
    let ledger = fs::read_to_string(root.join("state/ledger.jsonl")).unwrap_or_default();
    assert!(
        queue.contains("o/b") || ledger.contains("\"repo\":\"b\""),
        "queue {queue} ledger {ledger}"
    );
    assert!(!queue.contains("o/a"), "{queue}");
}

// ---- the words of a copy: description, homepage and topics follow the primary ----

/// `o/<name>` listed with these words, and configured with those of `config`.
fn words_setup(
    name: &str,
    private: bool,
    config: Value,
    gap: u64,
) -> (tempfile::TempDir, PathBuf, String) {
    let (dir, root) = copies_setup(
        &[(name, private)],
        &[],
        json!({"budgets": {"create_min_gap_secs": gap, "repo_min_gap_secs": 0}}),
    );
    let file = root.join("cfg.json");
    let mut full: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    for (key, value) in config.as_object().unwrap() {
        full["repos"][name][key] = value.clone();
    }
    fs::write(&file, full.to_string()).unwrap();
    let forge = if private {
        format!("GET https://forge.test/api/v1/repos/{name} 404 \n")
    } else {
        public(&[name])
    };
    (dir, root, forge)
}

fn bodies(github: &Github) -> Vec<(String, Value)> {
    github
        .seen()
        .into_iter()
        .filter(|s| !s.line.starts_with("GET "))
        .map(|s| (s.line, serde_json::from_slice(&s.body.unwrap()).unwrap()))
        .collect()
}

#[test]
fn a_fill_writes_the_words_that_differ_one_write_per_run() {
    let (_d, root, forge) = words_setup(
        "o/r",
        false,
        json!({"description": "new", "homepage": "https://h.test", "topics": ["B", "a"]}),
        0,
    );
    let listed =
        r#"[{"name":"r","private":false,"description":"old","homepage":null,"topics":["a","b"]}]"#;
    let github = Github::script(&format!(
        "{forge}{}PATCH /repos/o/r 200 {{}}\n",
        listing("o", listed)
    ));
    let report = fill(&root);
    assert_eq!(verdict_of(&report, "o/r"), "settings written", "{report}");
    assert_eq!(
        bodies(&github),
        [(
            "PATCH https://api.example/repos/o/r".to_owned(),
            json!({"description": "new", "homepage": "https://h.test"})
        )]
    );
    let written = fs::read_to_string(root.join("state/settings.jsonl")).unwrap();
    assert!(written.contains("\"kind\":\"settings\""), "{written}");
}

#[test]
fn topics_are_a_write_of_their_own_and_wait_for_the_gap() {
    let (_d, root, forge) = words_setup("o/r", false, json!({"topics": ["x"]}), 300);
    let listed = r#"[{"name":"r","private":false,"description":null,"topics":[]}]"#;
    let github = Github::script(&format!(
        "{forge}{}PUT /repos/o/r/topics 200 {{}}\n",
        listing("o", listed)
    ));
    fill(&root);
    assert_eq!(
        bodies(&github),
        [(
            "PUT https://api.example/repos/o/r/topics".to_owned(),
            json!({"names": ["x"]})
        )]
    );
    // inside the creation gap nothing more is written
    fill(&root);
    assert_eq!(writes(&github).len(), 1);
}

#[test]
fn a_held_an_archived_and_a_kill_switched_copy_keep_their_words() {
    let (_d, root, forge) = words_setup("o/r", false, json!({"description": "new"}), 0);
    let listed = r#"[{"name":"r","private":false,"archived":true,"description":"old"}]"#;
    let github = Github::script(&format!("{forge}{}", listing("o", listed)));
    let report = fill(&root);
    assert_eq!(
        verdict_of(&report, "o/r"),
        "settings left alone",
        "{report}"
    );
    assert!(writes(&github).is_empty(), "{:?}", github.log());
    drop(github);
    let github = Github::script(&format!(
        "{forge}{}",
        listing("o", r#"[{"name":"r","private":false,"description":"old"}]"#)
    ));
    fs::create_dir_all(root.join("state")).unwrap();
    fs::write(
        root.join("state/diverged.json"),
        r#"{"o/r":{"since":1,"seen":1,"hold":"push-rejected","refs":[],"refs_total":0,"fingerprint":"f"}}"#,
    )
    .unwrap();
    fill(&root);
    assert!(writes(&github).is_empty(), "{:?}", github.log());
}

#[test]
fn a_public_copy_of_a_private_source_is_told_nothing() {
    let (_d, root, forge) = words_setup("o/r", true, json!({"description": "secret"}), 0);
    let github = Github::script(&format!(
        "{forge}{}",
        listing("o", r#"[{"name":"r","private":false,"description":"old"}]"#)
    ));
    let report = fill(&root);
    assert!(
        verdict_of(&report, "o/r").starts_with("settings refused"),
        "{report}"
    );
    assert!(writes(&github).is_empty(), "{:?}", github.log());
}

#[test]
fn a_dry_fill_says_what_it_would_write_and_that_a_description_is_cleared() {
    let (_d, root, forge) = words_setup("o/r", false, json!({}), 0);
    let github = Github::script(&format!(
        "{forge}{}",
        listing("o", r#"[{"name":"r","private":false,"description":"old"}]"#)
    ));
    let origin = format!("file://{}", root.join("dest").display());
    let out = gate_at(&root, true, Some(&origin), &["flush", "--create"]);
    assert!(out.success(), "{}", out.stderr());
    for line in [
        "would set settings o/r: description \"old\" is cleared",
        "set settings of 1",
    ] {
        assert!(out.stdout.contains(line), "{line}\n{}", out.stdout);
    }
    assert!(writes(&github).is_empty(), "{:?}", github.log());
}

#[test]
fn a_held_entry_is_written_nowhere_and_the_preview_names_it() {
    // not in diverged.json: the configuration alone holds it
    let (_d, root, forge) =
        words_setup("o/r", false, json!({"description": "new", "held": true}), 0);
    let github = Github::script(&format!(
        "{forge}{}",
        listing("o", r#"[{"name":"r","private":false,"description":"old"}]"#)
    ));
    let report = fill(&root);
    assert!(writes(&github).is_empty(), "{:?}", github.log());
    assert!(!report.to_string().contains("settings written"), "{report}");
    let preview = gate(&root, &["flush", "--create"]).stdout;
    assert!(
        preview.contains("would do nothing: o/r: held in the configuration"),
        "{preview}"
    );
    assert!(!preview.contains("would set settings"), "{preview}");
}

#[test]
fn words_github_refuses_are_not_sent_again_until_they_change() {
    let (_d, root, forge) = words_setup("o/r", false, json!({"description": "bad"}), 0);
    let listed = r#"[{"name":"r","private":false,"description":"old"}]"#;
    let script = format!("{forge}{}PATCH /repos/o/r 422 {{}}\n", listing("o", listed));
    let github = Github::script(&script);
    fill(&root);
    let report = fill(&root);
    assert_eq!(writes(&github).len(), 1, "{:?}", github.log());
    assert!(
        verdict_of(&report, "o/r").starts_with("settings not tried again"),
        "{report}"
    );
    // a gate of a version before settings reads this file alone
    assert!(fs::read_to_string(root.join("state/ledger.jsonl"))
        .unwrap_or_default()
        .is_empty());
    let status = gate(&root, &["status"]).stdout;
    assert!(status.contains("\"status\":422"), "{status}");
    assert!(
        status.contains("\"settings_written\":{\"day\":1"),
        "{status}"
    );
    drop(github);
    let file = root.join("cfg.json");
    let changed = fs::read_to_string(&file)
        .unwrap()
        .replace("\"bad\"", "\"good\"");
    fs::write(&file, changed).unwrap();
    let github = Github::script(&script);
    fill(&root);
    assert_eq!(writes(&github).len(), 1, "{:?}", github.log());
}
