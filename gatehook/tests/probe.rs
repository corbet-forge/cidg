//! The probe against a table of answers: state files, events, pause directories, metrics.
use gatehook::probe::{classify, run, serve, Ask, Options};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

struct Table {
    codes: HashMap<String, String>,
    asked: RefCell<Vec<String>>,
    slept: RefCell<u32>,
}

impl Ask for Table {
    fn code(&self, url: &str) -> String {
        self.asked.borrow_mut().push(url.to_owned());
        self.codes.get(url).cloned().unwrap_or_else(|| "000".into())
    }
    fn sleep(&self, _: Duration) {
        *self.slept.borrow_mut() += 1;
    }
}

fn table(rows: &[(&str, &str, &str)]) -> Table {
    let mut codes = HashMap::new();
    for (org, site, api) in rows {
        codes.insert(
            format!("https://site.example.test/{org}"),
            (*site).to_owned(),
        );
        codes.insert(
            format!("https://api.example.test/orgs/{org}"),
            (*api).to_owned(),
        );
    }
    Table {
        codes,
        asked: RefCell::new(vec![]),
        slept: RefCell::new(0),
    }
}

fn options(dir: &Path, now: &str) -> Options {
    Options {
        state: dir.join("state"),
        orgs_file: dir.join("orgs.json"),
        www: dir.join("www"),
        user_agent: "example-probe".into(),
        site_base: "https://site.example.test/".into(),
        api_base: "https://api.example.test/orgs/".into(),
        pause: Duration::ZERO,
        now: Some(now.into()),
    }
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

const ORGS: &str = r#"{"orgs": {"zeta": {"expected": "normal"}, "alpha": {"expected": "flagged"}, "mid": {"expected": "normal"}}}"#;

#[test]
fn classification_follows_the_two_codes() {
    assert_eq!(classify("404", "200"), "flagged");
    assert_eq!(classify("200", "200"), "normal");
    assert_eq!(classify("404", "404"), "absent");
    for (a, b) in [
        ("200", "404"),
        ("500", "200"),
        ("000", "000"),
        ("301", "200"),
        ("200", "403"),
    ] {
        assert_eq!(classify(a, b), "unknown", "{a} {b}");
    }
}

#[test]
fn a_three_run_sequence_keeps_the_state_the_events_and_the_pauses() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("orgs.json"), ORGS).unwrap();
    let state = dir.path().join("state");

    // run 1: the state is created; alpha is flagged (as declared), zeta normal, mid unclear
    let ask = table(&[
        ("alpha", "404", "200"),
        ("zeta", "200", "200"),
        ("mid", "500", "200"),
    ]);
    run(&options(dir.path(), "2026-01-01T05:10:00Z"), &ask).unwrap();
    // the organisations are asked in sorted order, the page first; one pause per organisation
    assert_eq!(
        ask.asked
            .borrow()
            .iter()
            .map(|u| u.rsplit('/').next().unwrap().to_owned())
            .collect::<Vec<_>>(),
        ["alpha", "alpha", "mid", "mid", "zeta", "zeta"]
    );
    assert_eq!(*ask.slept.borrow(), 3);
    assert_eq!(
        read(&state, "flags.json"),
        "{\n  \"alpha\": {\n    \"state\": \"flagged\",\n    \"since\": \"2026-01-01T05:10:00Z\",\n    \"checked\": \"2026-01-01T05:10:00Z\",\n    \"expected\": \"flagged\"\n  },\n  \"zeta\": {\n    \"state\": \"normal\",\n    \"since\": \"2026-01-01T05:10:00Z\",\n    \"checked\": \"2026-01-01T05:10:00Z\",\n    \"expected\": \"normal\"\n  }\n}\n"
    );
    assert_eq!(read(&state, "events.log"), "2026-01-01T05:10:00Z alpha  -> flagged (expected flagged)\n2026-01-01T05:10:00Z zeta  -> normal (expected normal)\n");
    assert_eq!(read(&state, "flag-errors.json"), "{\n  \"mid\": 1\n}\n");
    assert!(state.join("paused/alpha").is_dir() && !state.join("paused/zeta").exists());

    // run 2: nothing changes but the checked time
    let ask = table(&[
        ("alpha", "404", "200"),
        ("zeta", "200", "200"),
        ("mid", "200", "200"),
    ]);
    run(&options(dir.path(), "2026-01-02T05:10:00Z"), &ask).unwrap();
    let flags = read(&state, "flags.json");
    assert!(
        flags.contains("\"since\": \"2026-01-01T05:10:00Z\"")
            && flags.contains("\"checked\": \"2026-01-02T05:10:00Z\"")
    );
    // mid became normal, so it is new: a new event and an entry at the end
    assert!(read(&state, "events.log")
        .ends_with("2026-01-02T05:10:00Z mid  -> normal (expected normal)\n"));
    assert!(flags.find("\"zeta\"").unwrap() < flags.find("\"mid\"").unwrap());

    // run 3: zeta turns flagged (a change); the pause of alpha stays
    let ask = table(&[
        ("alpha", "200", "200"),
        ("zeta", "404", "200"),
        ("mid", "200", "200"),
    ]);
    run(&options(dir.path(), "2026-01-03T05:10:00Z"), &ask).unwrap();
    assert!(read(&state, "events.log")
        .contains("2026-01-03T05:10:00Z zeta normal -> flagged (expected normal)\n"));
    assert!(read(&state, "events.log")
        .contains("2026-01-03T05:10:00Z alpha flagged -> normal (expected flagged)\n"));
    assert!(state.join("paused/zeta").is_dir() && state.join("paused/alpha").is_dir());

    let metrics = read(&dir.path().join("www"), "metrics");
    let want = "\
# HELP github_flag_probe_flagged 1 when the GitHub organisation is flagged (site 404, API 200), else 0
# TYPE github_flag_probe_flagged gauge
github_flag_probe_flagged{org=\"alpha\"} 0
github_flag_probe_flagged{org=\"zeta\"} 1
github_flag_probe_flagged{org=\"mid\"} 0
# HELP github_flag_probe_expected_flagged 1 when the organisation is DECLARED flagged (orgs.json expected), else 0: alert on flagged != expected
# TYPE github_flag_probe_expected_flagged gauge
github_flag_probe_expected_flagged{org=\"zeta\"} 0
github_flag_probe_expected_flagged{org=\"alpha\"} 1
github_flag_probe_expected_flagged{org=\"mid\"} 0
# HELP github_flag_probe_last_success_timestamp_seconds Unix time of the last clear observation of the organisation
# TYPE github_flag_probe_last_success_timestamp_seconds gauge
github_flag_probe_last_success_timestamp_seconds{org=\"alpha\"} 1767417000
github_flag_probe_last_success_timestamp_seconds{org=\"zeta\"} 1767417000
github_flag_probe_last_success_timestamp_seconds{org=\"mid\"} 1767417000
# HELP github_flag_probe_errors_total Unclear answers (neither normal, flagged nor absent) since the state was created
# TYPE github_flag_probe_errors_total counter
github_flag_probe_errors_total{org=\"alpha\"} 0
github_flag_probe_errors_total{org=\"zeta\"} 0
github_flag_probe_errors_total{org=\"mid\"} 1
# HELP github_flag_probe_gate_refused_repositories Repositories the exchange check refused and has not passed since (gate/refused.json)
# TYPE github_flag_probe_gate_refused_repositories gauge
github_flag_probe_gate_refused_repositories 0
";
    assert_eq!(metrics, want);
}

#[test]
fn an_unclear_answer_changes_only_its_counter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("orgs.json"),
        r#"{"orgs": {"a": {"expected": "normal"}}}"#,
    )
    .unwrap();
    let ask = table(&[("a", "200", "200")]);
    run(&options(dir.path(), "2026-01-01T00:00:00Z"), &ask).unwrap();
    let before = read(&dir.path().join("state"), "flags.json");
    for _ in 0..2 {
        run(
            &options(dir.path(), "2026-01-02T00:00:00Z"),
            &table(&[("a", "000", "000")]),
        )
        .unwrap();
    }
    assert_eq!(read(&dir.path().join("state"), "flags.json"), before);
    assert_eq!(
        read(&dir.path().join("state"), "flag-errors.json"),
        "{\n  \"a\": 2\n}\n"
    );
}

#[test]
fn a_missing_expected_is_written_as_null_text_like_jq() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("orgs.json"), r#"{"orgs": {"a": {}}}"#).unwrap();
    run(
        &options(dir.path(), "2026-01-01T00:00:00Z"),
        &table(&[("a", "404", "404")]),
    )
    .unwrap();
    assert!(read(&dir.path().join("state"), "events.log").ends_with("(expected null)\n"));
}

#[test]
fn the_metrics_are_served_for_the_given_time() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("www")).unwrap();
    std::fs::write(dir.path().join("www/metrics"), "x 1\n").unwrap();
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap().to_string();
    drop(probe);
    let (www, listen) = (dir.path().join("www"), addr.clone());
    let server = std::thread::spawn(move || serve(&listen, &www, Duration::from_millis(1500)));
    std::thread::sleep(Duration::from_millis(300));
    let get = |path: &str| {
        let mut stream = std::net::TcpStream::connect(&addr).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        text
    };
    let first = get("/metrics");
    assert!(
        first.starts_with("HTTP/1.0 200 OK\r\n") && first.ends_with("\r\n\r\nx 1\n"),
        "{first}"
    );
    assert!(get("/metrics").ends_with("x 1\n"));
    assert!(get("/nothing").starts_with("HTTP/1.0 404"));
    server.join().unwrap().unwrap();
}

#[test]
fn the_refused_repositories_are_counted_and_an_unreadable_file_gives_no_sample() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("orgs.json"), r#"{"orgs": {}}"#).unwrap();
    std::fs::create_dir_all(dir.path().join("state/gate")).unwrap();
    let refused = dir.path().join("state/gate/refused.json");
    let metrics = || {
        run(&options(dir.path(), "2026-01-01T00:00:00Z"), &table(&[])).unwrap();
        read(&dir.path().join("www"), "metrics")
    };
    std::fs::write(&refused, r#"{"o/a": {}, "o/b": {}}"#).unwrap();
    assert!(metrics().contains("\ngithub_flag_probe_gate_refused_repositories 2\n"));
    std::fs::write(&refused, "{").unwrap();
    assert!(!metrics().contains("gate_refused_repositories"));
}
