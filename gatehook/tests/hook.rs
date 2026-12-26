//! The hook against synthetic configurations and a recording stand-in for `git` and `cfrg`.
use gatehook::hook::{queued, resolve_key, run, Call, Exec, Options};
use serde_json::json;
use std::ffi::OsString;
use std::path::Path;

struct Fake {
    calls: Vec<Call>,
    /// exit codes by (program, first interesting word); anything not listed exits 0
    fail: Vec<(&'static str, &'static str, i32)>,
}

impl Fake {
    fn new() -> Self {
        Fake {
            calls: vec![],
            fail: vec![],
        }
    }
}

impl Exec for Fake {
    fn run(&mut self, call: &Call) -> i32 {
        self.calls.push(call.clone());
        // a real `git clone --mirror` creates its target
        if call.program == "git" && call.args.iter().any(|a| a == "clone") {
            let _ = std::fs::create_dir_all(call.args.last().unwrap());
        }
        for (program, word, code) in &self.fail {
            if *program == call.program && call.args.iter().any(|a| a == word) {
                return *code;
            }
        }
        0
    }
}

struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn state(&self) -> String {
        self.dir.path().join("state").display().to_string()
    }
    fn options(&self, execute: bool) -> Options {
        Options {
            config: self
                .dir
                .path()
                .join("gate-config.json")
                .display()
                .to_string(),
            state: self.state(),
            forge_url: "https://forge.example.test:5444".into(),
            token_file: self.dir.path().join("token"),
            forge_token_file: Some(self.dir.path().join("forge-token")),
            sync_key_file: Some(self.dir.path().join("sync-key")),
            ca_file: Some(self.dir.path().join("ca.crt")),
            execute,
        }
    }
}

fn world(extra_queue: &[&str]) -> World {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let src = |name: &str| format!("{}/src/{name}.git", state.display());
    let config = json!({
        "budgets": {"pushes_per_day": 600},
        "repos": {
            "example-org/example-app": {"source": src("example-org/example-app")},
            "example-org/old-name": {"source": src("example-org/new-name")},
            "example-org/zzz-name": {"source": src("example-org/new-name")},
            "example-org/no-source": {},
            "example-org/queued": {"source": src("example-org/queued")},
            "example-org/queued-two": {"source": src("example-org/queued-two")},
        }
    });
    std::fs::write(dir.path().join("gate-config.json"), config.to_string()).unwrap();
    std::fs::write(dir.path().join("token"), "gh-token\n\n").unwrap();
    std::fs::write(dir.path().join("forge-token"), "forge-token\n").unwrap();
    std::fs::write(dir.path().join("sync-key"), "sync").unwrap();
    if !extra_queue.is_empty() {
        std::fs::create_dir_all(state.join("gate")).unwrap();
        let items: Vec<_> = extra_queue.iter().map(|r| json!({"repo": r})).collect();
        std::fs::write(state.join("gate/queue.json"), json!(items).to_string()).unwrap();
    }
    World { dir }
}

fn go(w: &World, execute: bool, repo: &str, fake: &mut Fake) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&w.options(execute), Some(repo), fake, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn sv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

fn auth(w: &World) -> Vec<String> {
    vec![
        "-c".into(),
        format!("http.sslCAInfo={}/ca.crt", w.dir.path().display()),
        "-c".into(),
        "http.extraHeader=Authorization: token forge-token".into(),
    ]
}

fn shape(calls: &[Call]) -> Vec<(&'static str, Vec<String>)> {
    calls.iter().map(|c| (c.program, c.args.clone())).collect()
}

#[test]
fn the_calls_come_in_the_order_refresh_enqueue_clone_missing_flush_status() {
    let w = world(&["example-org/queued", "example-org/queued-two"]);
    // one queued repository has its mirror already, the other has not
    std::fs::create_dir_all(format!("{}/src/example-org/queued-two.git", w.state())).unwrap();
    let mut fake = Fake::new();
    let (code, out, err) = go(&w, false, "example-org/example-app", &mut fake);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    let (state, cfg) = (w.state(), w.options(false).config);
    let mut clone_app = auth(&w);
    clone_app.extend(sv(&[
        "clone",
        "-q",
        "--mirror",
        "https://forge.example.test:5444/example-org/example-app.git",
    ]));
    clone_app.push(format!("{state}/src/example-org/example-app.git"));
    let mut clone_queued = auth(&w);
    clone_queued.extend(sv(&[
        "clone",
        "-q",
        "--mirror",
        "https://forge.example.test:5444/example-org/queued.git",
    ]));
    clone_queued.push(format!("{state}/src/example-org/queued.git"));
    let gate = |rest: &[&str]| {
        let mut a = sv(&["gate", "--config", &cfg]);
        a.extend(sv(rest));
        a
    };
    assert_eq!(
        shape(&fake.calls),
        vec![
            ("git", clone_app),
            ("cfrg", gate(&["enqueue", "example-org/example-app"])),
            ("git", clone_queued),
            ("cfrg", gate(&["flush"])),
            ("cfrg", gate(&["status"])),
        ]
    );
    // the state directories exist, as the script made them
    assert!(
        Path::new(&format!("{state}/gate")).is_dir()
            && Path::new(&format!("{state}/paused")).is_dir()
    );
}

#[test]
fn an_existing_mirror_is_fetched_and_the_flush_writes_only_when_asked() {
    let w = world(&[]);
    std::fs::create_dir_all(format!("{}/src/example-org/example-app.git", w.state())).unwrap();
    let mut fake = Fake::new();
    go(&w, true, "example-org/example-app", &mut fake);
    let mut fetch = auth(&w);
    fetch.extend(sv(&[
        "-C",
        &format!("{}/src/example-org/example-app.git", w.state()),
        "fetch",
        "-q",
        "--prune",
        "--tags",
        "origin",
        "+refs/heads/*:refs/heads/*",
        "+refs/tags/*:refs/tags/*",
    ]));
    assert_eq!(fake.calls[0].args, fetch);
    assert_eq!(
        fake.calls[2].args[3..],
        sv(&["flush", "--create", "--execute"])[..]
    );
    assert_eq!(fake.calls.len(), 4);
}

#[test]
fn the_secrets_reach_the_children_without_trailing_newlines() {
    let w = world(&[]);
    let mut fake = Fake::new();
    go(&w, false, "example-org/example-app", &mut fake);
    let expect: Vec<(String, OsString)> = vec![
        ("CFRG_GITHUB_TOKEN".into(), "gh-token".into()),
        ("CFRG_SYNC_KEY".into(), "sync".into()),
        ("CFRG_FORGEJO_TOKEN".into(), "forge-token".into()),
    ];
    assert!(fake.calls.iter().all(|c| c.env == expect));
}

#[test]
fn a_missing_sync_key_is_left_out_and_a_missing_token_is_empty_as_before() {
    let w = world(&[]);
    std::fs::remove_file(w.dir.path().join("sync-key")).unwrap();
    std::fs::remove_file(w.dir.path().join("token")).unwrap();
    let mut fake = Fake::new();
    let (code, _, err) = go(&w, false, "example-org/example-app", &mut fake);
    assert_eq!(code, 0);
    assert!(err.contains("token"));
    assert_eq!(
        fake.calls[0].env,
        vec![
            ("CFRG_GITHUB_TOKEN".to_owned(), OsString::new()),
            ("CFRG_FORGEJO_TOKEN".to_owned(), "forge-token".into())
        ]
    );
}

#[test]
fn a_repository_that_is_not_listed_or_has_no_source_ends_quietly_with_0() {
    let w = world(&[]);
    for (repo, line) in [
        (
            "example-org/other",
            "gate: example-org/other is not listed, nothing to do\n",
        ),
        (
            "example-org/no-source",
            "gate: example-org/no-source has no source, nothing to do\n",
        ),
    ] {
        let mut fake = Fake::new();
        let (code, out, _) = go(&w, false, repo, &mut fake);
        assert_eq!((code, out.as_str()), (0, line));
        assert!(fake.calls.is_empty());
    }
}

#[test]
fn a_renamed_source_is_found_by_its_mirror_name() {
    let w = world(&[]);
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(w.dir.path().join("gate-config.json")).unwrap(),
    )
    .unwrap();
    let state = w.state();
    assert_eq!(
        resolve_key(&config, "example-org/example-app", &state).as_deref(),
        Some("example-org/example-app")
    );
    // two keys carry the mirror of new-name: the smallest wins
    assert_eq!(
        resolve_key(&config, "example-org/new-name", &state).as_deref(),
        Some("example-org/old-name")
    );
    assert_eq!(resolve_key(&config, "example-org/none", &state), None);
    // a falsy entry is not a listing
    assert_eq!(
        resolve_key(&json!({"repos": {"a/b": null}}), "a/b", &state),
        None
    );
    assert_eq!(
        resolve_key(&json!({"repos": {"a/b": false}}), "a/b", &state),
        None
    );
    assert_eq!(
        resolve_key(&json!({"repos": {"a/b": 0}}), "a/b", &state).as_deref(),
        Some("a/b")
    );
    // no repos object, or one jq cannot index: nothing
    assert_eq!(resolve_key(&json!({}), "a/b", &state), None);
    assert_eq!(resolve_key(&json!({"repos": ["x"]}), "a/b", &state), None);
    assert_eq!(
        resolve_key(&json!({"repos": {"a/c": "text"}}), "a/b", &state),
        None
    );
}

#[test]
fn the_failures_exit_where_the_script_exited() {
    let w = world(&["example-org/queued"]);
    // a failed source refresh: 1, and nothing after it
    let mut fake = Fake::new();
    fake.fail.push(("git", "clone", 128));
    let (code, out, _) = go(&w, false, "example-org/example-app", &mut fake);
    assert_eq!(
        (code, out.as_str(), fake.calls.len()),
        (
            1,
            "gate: source refresh failed for example-org/example-app\n",
            1
        )
    );
    // a failed enqueue: 1, nothing after it
    let w = world(&["example-org/queued"]);
    let mut fake = Fake::new();
    fake.fail.push(("cfrg", "enqueue", 7));
    assert_eq!(go(&w, false, "example-org/example-app", &mut fake).0, 1);
    assert_eq!(fake.calls.len(), 2);
    // a failed clone of a queued repository only says so; a failed flush is not looked at; the code is the status call's
    let w = world(&["example-org/queued"]);
    let mut fake = Fake::new();
    fake.fail.push((
        "git",
        "https://forge.example.test:5444/example-org/queued.git",
        128,
    ));
    fake.fail.push(("cfrg", "flush", 9));
    fake.fail.push(("cfrg", "status", 3));
    let (code, out, _) = go(&w, false, "example-org/example-app", &mut fake);
    assert_eq!(
        (code, out.as_str(), fake.calls.len()),
        (3, "gate: source clone failed for example-org/queued\n", 5)
    );
}

#[test]
fn an_empty_repository_argument_stops_as_the_unset_one_did() {
    let w = world(&[]);
    let mut fake = Fake::new();
    let (code, _, err) = go(&w, false, "", &mut fake);
    assert_eq!(code, 1);
    assert!(err.contains("owner/repo") && fake.calls.is_empty());
}

#[test]
fn the_queue_is_read_as_jq_read_it() {
    assert_eq!(
        queued(
            &json!([{"repo": "a/b"}, {"repo": "c/d e/f"}, null, {"x": 1}, {"repo": ""}, {"repo": null}])
        ),
        vec!["a/b", "c/d", "e/f"]
    );
    // jq stops at the first element it cannot index
    assert_eq!(
        queued(&json!([{"repo": "a/b"}, "text", {"repo": "c/d"}])),
        vec!["a/b"]
    );
    assert_eq!(queued(&json!({"first": {"repo": "a/b"}})), vec!["a/b"]);
    assert!(queued(&json!("text")).is_empty());
    assert!(queued(&json!([])).is_empty());
}

#[test]
fn an_unreadable_or_invalid_gate_configuration_fails_the_push_instead_of_passing_it() {
    for (what, text) in [
        ("missing", None),
        ("empty", Some("")),
        ("invalid", Some("{\"repos\": ")),
    ] {
        let w = world(&[]);
        let path = w.dir.path().join("gate-config.json");
        match text {
            Some(t) => std::fs::write(&path, t).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        let mut fake = Fake::new();
        let (code, out, err) = go(&w, true, "example-org/example-app", &mut fake);
        assert_eq!(code, 1, "{what}");
        assert_eq!(out, "", "{what}");
        assert!(
            err.contains("gate configuration") && err.contains("nothing was done"),
            "{what}: {err}"
        );
        assert_eq!(err.lines().count(), 1, "{what}: {err}");
        assert!(fake.calls.is_empty(), "{what}: no child was started");
    }
}

#[test]
fn a_flush_that_leaves_work_is_passed_on_unless_the_status_fails() {
    for (status, code) in [(0, 75), (3, 3)] {
        let w = world(&[]);
        let mut fake = Fake::new();
        fake.fail = vec![("cfrg", "flush", 75), ("cfrg", "status", status)];
        assert_eq!(go(&w, true, "example-org/example-app", &mut fake).0, code);
    }
}

#[test]
fn without_a_repository_the_queue_is_flushed_and_nothing_enqueued() {
    let w = world(&["example-org/queued"]);
    let mut fake = Fake::new();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&w.options(true), None, &mut fake, &mut out, &mut err);
    assert_eq!(code, 0);
    let words: Vec<&str> = fake
        .calls
        .iter()
        .filter_map(|c| {
            ["fetch", "enqueue", "clone", "flush", "status"]
                .into_iter()
                .find(|word| c.args.iter().any(|a| a == word))
        })
        .collect();
    assert_eq!(words, ["clone", "flush", "status"]);
}
