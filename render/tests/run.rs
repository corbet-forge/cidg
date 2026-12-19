//! `--check` and the writes, over a temporary deployment on disk and a stand-in for Nix.
mod common;
use common::{repo, FakeForge, SETTINGS};
use render::placement::Nix;
use render::run::{all, gate, placement, replicate, Env};
use render::settings::Settings;
use serde_json::json;
use std::path::Path;

struct StubNix(String);

impl Nix for StubNix {
    fn eval(&self, expr: &str, cwd: &Path) -> Result<String, String> {
        assert_eq!(expr, "EXPR");
        assert!(cwd.ends_with("infra"));
        Ok(self.0.clone())
    }
}

fn put(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn world() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let (infra, wl) = (dir.path().join("infra"), dir.path().join("wl"));
    put(
        &infra,
        "configs/catalog.json",
        &json!({"budgets": {"a": 1}, "orgs": {}, "renames": []}).to_string(),
    );
    put(
        &infra,
        "configs/state.json",
        &json!({"organizations": {"o": {}}, "personal_namespaces": [], "repositories": {}})
            .to_string(),
    );
    put(
        &infra,
        "configs/repositories.json",
        &json!({"x": {"ci": "actions", "locations": {"forgejo": "o/x", "gitlab": "g/x"}}})
            .to_string(),
    );
    put(
        &infra,
        "configs/placement.json",
        &json!({"native": {"repositories": []}}).to_string(),
    );
    put(&wl, "bridge/daily-placement.json", "{}");
    put(
        &wl,
        "gate/gate-config.json",
        &json!({"repos": {}, "budgets": {}}).to_string(),
    );
    dir
}

fn env<'a>(
    dir: &'a tempfile::TempDir,
    settings: &'a Settings,
    forge: &'a FakeForge,
    nix: &'a StubNix,
    check: bool,
) -> Env<'a> {
    Env {
        settings,
        infra: Box::leak(Box::new(dir.path().join("infra"))),
        workloads: Box::leak(Box::new(dir.path().join("wl"))),
        check,
        forge_url: "https://forge.example.test",
        token: Some("x"),
        follow: forge,
        nofollow: forge,
        nix,
    }
}

fn run(
    f: fn(&Env, &mut dyn std::io::Write, &mut dyn std::io::Write) -> Result<i32, String>,
    e: &Env,
) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = f(e, &mut out, &mut err).unwrap();
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn write_then_check_then_stale_for_every_command() {
    let dir = world();
    let settings = Settings::parse(SETTINGS).unwrap();
    let forge = FakeForge::new().search(&[repo("o/a", true, "a")]);
    let nix = StubNix("{\"placement\": 1}\n\n".into());
    let wl = dir.path().join("wl");

    // everything is stale at first
    for f in [gate, replicate, placement] {
        assert_eq!(run(f, &env(&dir, &settings, &forge, &nix, true)).0, 1);
    }
    assert!(!wl.join("gate/orgs.json").exists() && !wl.join("bridge/replicate-list.json").exists());
    let (code, out, _) = run(all, &env(&dir, &settings, &forge, &nix, false));
    assert_eq!(code, 0);
    assert!(out.starts_with("{\n \"derived\": 1,\n \"per_org\": {\n  \"o\": 1\n },\n \"skipped\": {},\n \"written\": [\n  \"gate-config.json\",\n  \"orgs.json\",\n  \"enqueue.json\"\n ]\n}\n"), "{out}");
    // the nix text is written without its trailing newlines, the list as one entry per line
    assert_eq!(
        std::fs::read_to_string(wl.join("bridge/daily-placement.json")).unwrap(),
        "{\"placement\": 1}"
    );
    assert_eq!(
        std::fs::read_to_string(wl.join("bridge/replicate-list.json")).unwrap(),
        "[\n  \"example-org/core-a\",\n  \"o/x\"\n]\n"
    );
    for f in [gate, replicate, placement, all] {
        assert_eq!(
            run(f, &env(&dir, &settings, &forge, &nix, true)),
            (0, String::new(), String::new())
        );
    }
    // a second write changes nothing and says so
    let (_, out, _) = run(gate, &env(&dir, &settings, &forge, &nix, false));
    assert!(out.contains("\"written\": []"), "{out}");

    // one file edited: stale, named, and nothing written under --check
    std::fs::write(wl.join("gate/orgs.json"), "{}\n").unwrap();
    let (code, _, err) = run(gate, &env(&dir, &settings, &forge, &nix, true));
    assert_eq!(
        (code, err.as_str()),
        (1, "stale: orgs.json (run `cidg-render gate`)\n")
    );
    assert_eq!(
        std::fs::read_to_string(wl.join("gate/orgs.json")).unwrap(),
        "{}\n"
    );
    // a missing file is stale too
    std::fs::remove_file(wl.join("bridge/replicate-list.json")).unwrap();
    assert_eq!(
        run(replicate, &env(&dir, &settings, &forge, &nix, true)).0,
        1
    );
    // the placement under --check compares without trailing newlines, as the shell did
    std::fs::write(
        wl.join("bridge/daily-placement.json"),
        "{\"placement\": 1}\n\n\n",
    )
    .unwrap();
    assert_eq!(
        run(placement, &env(&dir, &settings, &forge, &nix, true)).0,
        0
    );
    std::fs::write(wl.join("bridge/daily-placement.json"), "other").unwrap();
    assert_eq!(
        run(placement, &env(&dir, &settings, &forge, &nix, true)).0,
        1
    );
}

#[test]
fn all_stops_at_the_first_command_that_fails() {
    let dir = world();
    let settings = Settings::parse(SETTINGS).unwrap();
    let forge = FakeForge::new().search(&[repo("o/a", true, "a")]);
    let nix = StubNix("new placement".into());
    // `placement` is stale under --check: the gate and the list are not looked at
    let (code, out, err) = run(all, &env(&dir, &settings, &forge, &nix, true));
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(
        err.starts_with("stale: ")
            && err.contains("daily-placement.json")
            && !err.contains("gate-config")
    );
    assert!(forge.seen.lock().unwrap().is_empty());
}

#[test]
fn a_missing_token_stops_the_gate_before_any_request() {
    let dir = world();
    let settings = Settings::parse(SETTINGS).unwrap();
    let forge = FakeForge::new();
    let nix = StubNix(String::new());
    let mut e = env(&dir, &settings, &forge, &nix, false);
    e.token = None;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert!(gate(&e, &mut out, &mut err).is_err());
    assert!(forge.seen.lock().unwrap().is_empty());
}
