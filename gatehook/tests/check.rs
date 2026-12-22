//! The exchange check in front of a public mirror, with a real `git` on local repositories and stand-ins for `cidx` and `cfrg`.
use gatehook::check::is_public;
use gatehook::hook::{run, Call, Exec, Options};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What the stand-in `cidx` answers: it "finds" something when a commit it is asked about reaches the word `planted`.
#[derive(Clone, Copy, PartialEq)]
enum Cidx {
    Reads,
    Exits(i32),
    Prints(&'static str),
}

struct Stand {
    cidx: Cidx,
    cfrg: Vec<Vec<String>>,
    checked: Vec<Vec<String>>,
}

impl Stand {
    fn new(cidx: Cidx) -> Self {
        Stand {
            cidx,
            cfrg: vec![],
            checked: vec![],
        }
    }
    fn gate(&self) -> Vec<&str> {
        self.cfrg.iter().map(|a| a[3].as_str()).collect()
    }
}

fn git_output(args: &[String]) -> (i32, Vec<u8>) {
    let out = Command::new("git")
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    (out.status.code().unwrap(), out.stdout)
}

impl Exec for Stand {
    fn run(&mut self, call: &Call) -> i32 {
        match call.program {
            "git" => git_output(&call.args).0,
            "cfrg" => {
                self.cfrg.push(call.args.clone());
                0
            }
            other => panic!("{other} is not run with its output shown"),
        }
    }

    fn capture(&mut self, call: &Call) -> (i32, Vec<u8>) {
        match call.program {
            "git" => git_output(&call.args),
            "cidx" => {
                assert!(call.env.is_empty(), "the check gets no token");
                self.checked.push(call.args.clone());
                match self.cidx {
                    Cidx::Exits(code) => (code, Vec::new()),
                    Cidx::Prints(text) => (0, text.into()),
                    Cidx::Reads => {
                        let (repo, rev) = (&call.args[2], &call.args[4]);
                        let (code, log) =
                            git_output(&["-C", repo, "log", "-p", rev].map(String::from));
                        assert_eq!(code, 0);
                        if String::from_utf8_lossy(&log).contains("planted") {
                            (1, br#"{"findings":[{"excerpt":"planted-value","kind":"host","line":1,"part":"private","path":"planted-path"}],"parts":{}}"#.to_vec())
                        } else {
                            (0, br#"{"findings":[],"parts":{}}"#.to_vec())
                        }
                    }
                }
            }
            other => panic!("{other} is not captured"),
        }
    }
}

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .envs([
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
        ])
        .envs([
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A forge of local repositories under `forge/`, and a gate whose mirrors live under `state/src/`.
struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn new(private: serde_json::Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let world = World { dir };
        let mut entry = json!({"source": world.mirror("app").display().to_string()});
        if !private.is_null() {
            entry["private"] = private;
        }
        let other =
            json!({"private": false, "source": world.mirror("other").display().to_string()});
        let config = json!({"repos": {"o/app": entry, "o/other": other}});
        std::fs::write(world.path("gate-config.json"), config.to_string()).unwrap();
        std::fs::write(world.path("token"), "gh-token").unwrap();
        for name in ["app", "other"] {
            std::fs::create_dir_all(world.work(name)).unwrap();
            sh(&world.work(name), &["init", "-q"]);
            world.commit(name, "first");
        }
        world
    }
    fn path(&self, rest: &str) -> PathBuf {
        self.dir.path().join(rest)
    }
    fn work(&self, name: &str) -> PathBuf {
        self.path(&format!("forge/o/{name}.git"))
    }
    fn mirror(&self, name: &str) -> PathBuf {
        self.path(&format!("state/src/o/{name}.git"))
    }
    /// A commit on the current branch of the forge's repository whose file content is `text`.
    fn commit(&self, name: &str, text: &str) -> String {
        let work = self.work(name);
        std::fs::write(work.join("file"), format!("{text}\n")).unwrap();
        sh(&work, &["add", "file"]);
        sh(&work, &["commit", "-q", "--allow-empty", "-m", "change"]);
        sh(&work, &["rev-parse", "HEAD"])
    }
    /// Branches and tags of the mirror: what a flush would publish.
    fn published(&self, name: &str) -> String {
        sh(
            &self.mirror(name),
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/tags",
            ],
        )
    }
    fn options(&self, patterns: bool) -> Options {
        Options {
            config: self.path("gate-config.json").display().to_string(),
            state: self.path("state").display().to_string(),
            forge_url: self.path("forge").display().to_string(),
            token_file: self.path("token"),
            forge_token_file: None,
            sync_key_file: None,
            ca_file: None,
            patterns: patterns.then(|| self.path("patterns")),
            execute: true,
        }
    }
    /// Says in the gate configuration whether `o/app` is private.
    fn set_private(&self, private: bool) {
        let path = self.path("gate-config.json");
        let mut config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        config["repos"]["o/app"]["private"] = json!(private);
        std::fs::write(path, config.to_string()).unwrap();
    }
    fn refused(&self) -> serde_json::Value {
        std::fs::read_to_string(self.path("state/gate/refused.json"))
            .map(|text| serde_json::from_str(&text).unwrap())
            .unwrap_or_default()
    }
    fn push(&self, stand: &mut Stand, patterns: bool) -> (i32, String) {
        self.push_of("o/app", stand, patterns)
    }
    fn push_of(&self, repo: &str, stand: &mut Stand, patterns: bool) -> (i32, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&self.options(patterns), repo, stand, &mut out, &mut err);
        assert_eq!(String::from_utf8(err).unwrap(), "");
        (code, String::from_utf8(out).unwrap())
    }
}

#[test]
fn a_repository_is_public_unless_its_entry_says_private() {
    let config = json!({"repos": {
        "a/private": {"private": true, "source": "/s/p"},
        "a/public": {"private": false, "source": "/s/q"},
        "a/unsaid": {"source": "/s/u"},
        "a/text": {"private": "true", "source": "/s/t"},
        "a/old": {"private": true, "source": "/s/shared"},
        "a/new": {"private": false, "source": "/s/shared"},
    }});
    for (source, public) in [
        ("/s/p", false),
        ("/s/q", true),
        ("/s/u", true),
        ("/s/t", true),
        ("/s/shared", true),
    ] {
        assert_eq!(is_public(&config, source), public, "{source}");
    }
}

#[test]
fn a_clean_public_repository_is_checked_and_enqueued() {
    let w = World::new(json!(false));
    let mut stand = Stand::new(Cidx::Reads);
    let (code, out) = w.push(&mut stand, true);
    assert_eq!((code, out.as_str()), (0, ""));
    assert_eq!(stand.gate(), ["enqueue", "flush", "status"]);
    let tip = sh(&w.work("app"), &["rev-parse", "HEAD"]);
    assert_eq!(w.published("app"), format!("refs/heads/main {tip}"));
    let patterns = w.path("patterns").display().to_string();
    let beside = format!("{}.incoming", w.mirror("app").display());
    assert_eq!(
        stand.checked,
        [[
            "check",
            "--history",
            &beside,
            "--rev",
            &tip,
            "--patterns",
            &patterns,
            "--require-patterns",
            "--format",
            "json"
        ]
        .map(String::from)
        .to_vec()]
    );
    assert!(!Path::new(&beside).exists());
}

#[test]
fn a_finding_stops_the_enqueue_names_no_value_and_leaves_the_mirror_as_it_was() {
    let w = World::new(json!(false));
    w.push(&mut Stand::new(Cidx::Reads), true);
    let clean = w.published("app");
    // the value is gone again in the newest commit, but the history would publish it
    w.commit("app", "planted");
    w.commit("app", "removed again");
    let mut stand = Stand::new(Cidx::Reads);
    let (code, out) = w.push(&mut stand, true);
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "gate: o/app is public and not enqueued: the exchange check found private: host (`cidx check --history` on the repository names the places)\n"
    );
    assert!(stand.cfrg.is_empty(), "no enqueue and no flush");
    assert_eq!(w.published("app"), clean);
}

#[test]
fn a_refused_first_mirror_is_not_left_behind() {
    let w = World::new(json!(false));
    w.commit("app", "planted");
    let mut stand = Stand::new(Cidx::Reads);
    assert_eq!(w.push(&mut stand, true).0, 1);
    assert!(stand.cfrg.is_empty());
    assert!(!w.mirror("app").exists());
    assert!(!PathBuf::from(format!("{}.incoming", w.mirror("app").display())).exists());
}

#[test]
fn a_check_that_cannot_run_stops_the_enqueue() {
    for (what, cidx, patterns) in [
        ("no patterns", Cidx::Reads, false),
        ("not installed", Cidx::Exits(127), true),
        ("configuration error", Cidx::Exits(2), true),
        ("findings without a report", Cidx::Exits(1), true),
        ("success without a report", Cidx::Prints(""), true),
        ("success with another shape", Cidx::Prints("{}"), true),
    ] {
        let w = World::new(json!(false));
        let mut stand = Stand::new(cidx);
        let (code, out) = w.push(&mut stand, patterns);
        assert_eq!(code, 1, "{what}");
        assert!(
            out.contains("the exchange check cannot run"),
            "{what}: {out}"
        );
        assert!(stand.cfrg.is_empty(), "{what}");
        assert!(!w.mirror("app").exists(), "{what}");
    }
}

#[test]
fn a_repository_without_the_word_private_is_checked_and_a_private_one_is_not() {
    let w = World::new(serde_json::Value::Null);
    let mut stand = Stand::new(Cidx::Exits(2));
    assert_eq!(w.push(&mut stand, true).0, 1);
    assert_eq!(stand.checked.len(), 1);

    let w = World::new(json!(true));
    w.commit("app", "planted");
    let mut stand = Stand::new(Cidx::Exits(2));
    assert_eq!(w.push(&mut stand, false).0, 0);
    assert!(stand.checked.is_empty());
    assert_eq!(stand.gate(), ["enqueue", "flush", "status"]);
}

#[test]
fn every_branch_and_tag_a_flush_would_push_is_checked() {
    let w = World::new(json!(false));
    w.push(&mut Stand::new(Cidx::Reads), true);
    let clean = w.published("app");
    let app = w.work("app");
    for (make, undo) in [
        (
            &["checkout", "-q", "-b", "side"][..],
            &["branch", "-q", "-D", "side"][..],
        ),
        (
            &["checkout", "-q", "--detach"][..],
            &["tag", "-d", "only-tagged"][..],
        ),
    ] {
        sh(&app, make);
        w.commit("app", "planted");
        if undo[0] == "tag" {
            sh(&app, &["tag", "-a", "-m", "annotated", "only-tagged"]);
        }
        sh(&app, &["checkout", "-q", "main"]);
        assert_eq!(w.push(&mut Stand::new(Cidx::Reads), true).0, 1, "{undo:?}");
        assert_eq!(w.published("app"), clean, "{undo:?}");
        sh(&app, undo);
    }
    // nothing of the refused states holds the next clean one back, and deletions arrive
    sh(&app, &["tag", "v1"]);
    let tip = w.commit("app", "second");
    let mut stand = Stand::new(Cidx::Reads);
    assert_eq!(w.push(&mut stand, true).0, 0);
    assert_eq!(
        stand.checked.len(),
        1,
        "a tag behind a branch is in its history"
    );
    let first = sh(&app, &["rev-parse", "v1^{commit}"]);
    assert_eq!(
        w.published("app"),
        format!("refs/heads/main {tip}\nrefs/tags/v1 {first}")
    );
    sh(&app, &["tag", "-d", "v1"]);
    w.push(&mut Stand::new(Cidx::Reads), true);
    assert_eq!(w.published("app"), format!("refs/heads/main {tip}"));
}

#[test]
fn a_tag_that_names_no_commit_cannot_be_checked() {
    let w = World::new(json!(false));
    sh(&w.work("app"), &["tag", "tree", "HEAD^{tree}"]);
    let mut stand = Stand::new(Cidx::Reads);
    let (code, out) = w.push(&mut stand, true);
    assert_eq!(code, 1);
    assert!(out.contains("does not name a commit"), "{out}");
    assert!(stand.cfrg.is_empty());
}

#[test]
fn a_queued_public_repository_without_a_mirror_is_checked_before_it_is_cloned() {
    let w = World::new(json!(false));
    w.commit("other", "planted");
    std::fs::create_dir_all(w.path("state/gate")).unwrap();
    std::fs::write(w.path("state/gate/queue.json"), r#"[{"repo":"o/other"}]"#).unwrap();
    let mut stand = Stand::new(Cidx::Reads);
    let (code, out) = w.push(&mut stand, true);
    assert_eq!(code, 0);
    assert!(
        out.starts_with("gate: o/other is public and not mirrored: the exchange check found"),
        "{out}"
    );
    assert!(!w.mirror("other").exists());
    assert_eq!(stand.gate(), ["enqueue", "flush", "status"]);
}

#[test]
fn a_repository_queued_while_private_is_not_flushed_unchecked_once_it_is_public() {
    let w = World::new(json!(true));
    w.commit("app", "planted");
    w.push(&mut Stand::new(Cidx::Reads), true);
    assert!(w.mirror("app").is_dir());
    std::fs::write(w.path("state/gate/queue.json"), r#"[{"repo":"o/app"}]"#).unwrap();
    w.set_private(false);
    // the push of another repository runs the flush
    let mut stand = Stand::new(Cidx::Reads);
    let (code, out) = w.push_of("o/other", &mut stand, true);
    assert_eq!(code, 0);
    assert!(
        out.starts_with("gate: o/app is public and not mirrored: the exchange check found"),
        "{out}"
    );
    assert!(!w.mirror("app").exists(), "nothing is left for a flush");
    assert_eq!(stand.gate(), ["enqueue", "flush", "status"]);
}

#[test]
fn a_mirror_without_the_mark_is_cloned_again_through_the_check() {
    let w = World::new(json!(false));
    w.push(&mut Stand::new(Cidx::Reads), true);
    let marker = w.mirror("app").join("cidg-checked");
    assert!(marker.is_file());
    // as an older version left it: refs nobody checked, no mark
    std::fs::remove_file(&marker).unwrap();
    std::fs::write(w.mirror("app").join("leftover"), "").unwrap();
    let tip = w.commit("app", "second");
    let mut stand = Stand::new(Cidx::Reads);
    assert_eq!(w.push(&mut stand, true).0, 0);
    assert!(marker.is_file() && !w.mirror("app").join("leftover").exists());
    assert_eq!(w.published("app"), format!("refs/heads/main {tip}"));
    // a private refresh takes the mark away
    w.set_private(true);
    w.push(&mut Stand::new(Cidx::Reads), true);
    assert!(w.mirror("app").is_dir() && !marker.exists());
}

#[test]
fn a_second_call_cannot_slip_refs_under_the_names_being_checked() {
    let w = World::new(json!(false));
    w.push(&mut Stand::new(Cidx::Reads), true);
    w.commit("app", "clean");
    let mirror = w.mirror("app").display().to_string();
    let held = gatehook::check::lock(&mirror).unwrap();
    std::thread::scope(|scope| {
        let call = scope.spawn(|| w.push(&mut Stand::new(Cidx::Reads), true).0);
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(!call.is_finished(), "the call waits for the mirror's lock");
        drop(held);
        assert_eq!(call.join().unwrap(), 0);
    });
}

#[test]
fn a_refusal_is_written_down_until_the_repository_passes() {
    let w = World::new(json!(false));
    w.commit("app", "planted");
    w.push(&mut Stand::new(Cidx::Reads), true);
    let refused = w.refused();
    let entry = &refused["o/app"];
    assert_eq!(refused.as_object().unwrap().len(), 1);
    assert!(entry["why"].as_str().unwrap().contains("private: host"));
    assert!(entry["time"].as_str().unwrap().ends_with('Z'));
    assert!(!refused.to_string().contains("planted"), "{refused}");
    // history rewritten without the value
    sh(&w.work("app"), &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(w.push(&mut Stand::new(Cidx::Reads), true).0, 0);
    assert_eq!(w.refused(), json!({}));
}
