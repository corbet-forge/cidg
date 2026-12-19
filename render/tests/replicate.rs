//! The cases of the former Python tool's own tests (`forge-bridge-replicate-render.test.py`) and of the function it
//! imported (`settings_from` of the replication script), over synthetic fact files.
mod common;
use common::settings;
use render::replicate::{render, replicated, Facts};
use serde_json::json;

fn facts(extra: serde_json::Value, native: serde_json::Value) -> Facts {
    Facts {
        state: json!({"repositories": {}}),
        repositories: extra,
        placement: json!({"native": {"repositories": native}}),
    }
}

#[test]
fn test_the_covered_repositories_sorted_without_case_and_spelled_as_the_forge_does() {
    let f = facts(
        json!({
            "a": {"ci": "actions", "locations": {"forgejo": "o/Zed", "gitlab": "g/zed"}},
            "b": {"ci": "actions", "locations": {"forgejo": "o/alpha", "gitlab": "g/alpha", "bitbucket": "b/alpha"}},
            "c": {"ci": "actions", "locations": {"forgejo": "p/skip"}},
        }),
        json!([]),
    );
    // core-a (core) is covered too: it has a gitlab location and no live mirror
    assert_eq!(
        replicated(&settings(), &f).unwrap(),
        ["example-org/core-a", "o/alpha", "o/Zed"]
    );
}

#[test]
fn a_destination_with_a_live_native_mirror_is_not_replicated_and_the_rest_decides() {
    let f = facts(
        json!({
            "a": {"ci": "actions", "locations": {"forgejo": "o/a", "gitlab": "g/a"}},
            "b": {"ci": "actions", "locations": {"forgejo": "o/b", "gitlab": "g/b", "bitbucket": "b/b"}},
            "d": {"ci": "actions", "locations": {"forgejo": "o/d", "gitlab": "g/d"}},
            "e": {"ci": "actions", "locations": {"forgejo": "o/e", "gitlab": "g/e"}},
            "core-a": {"ci": "actions", "locations": {"forgejo": "example-org/core-a", "gitlab": "g/core"}},
        }),
        json!([
            {"path": "o/a", "destinations": [{"provider": "gitlab", "remote_name": "r", "hold": null, "absent": false}]},
            {"path": "o/b", "destinations": [{"provider": "gitlab", "remote_name": "r"}, {"provider": "bitbucket", "remote_name": null}]},
            {"path": "o/d", "destinations": [{"provider": "gitlab", "remote_name": "r", "hold": "held"}]},
            {"path": "o/e", "destinations": [{"provider": "gitlab", "remote_name": "r", "absent": true}]},
        ]),
    );
    // a: covered natively (not listed); b: bitbucket still missing; d: held, so not live; e: absent, so not live;
    // core-a: the file's entry replaces the core's of the same name (no gitlab mirror)
    assert_eq!(
        replicated(&settings(), &f).unwrap(),
        ["example-org/core-a", "o/b", "o/d", "o/e"]
    );
}

#[test]
fn profile_repositories_with_a_dot_named_location_are_left_out() {
    let f = facts(
        json!({"p": {"ci": "actions", "locations": {"forgejo": "o/.github", "gitlab": "g/.github"}}}),
        json!([]),
    );
    assert_eq!(replicated(&settings(), &f).unwrap(), ["example-org/core-a"]);
}

#[test]
fn a_ci_without_a_primary_location_is_an_error_like_the_old_key_error() {
    let f = facts(
        json!({"p": {"ci": "unknown", "locations": {"forgejo": "o/p", "gitlab": "g/p"}}}),
        json!([]),
    );
    assert!(replicated(&settings(), &f).is_err());
}

#[test]
fn test_the_file_is_a_json_array_one_entry_per_line() {
    let text = render(&["o/alpha".to_owned(), "o/Zed".to_owned()]).unwrap();
    assert_eq!(text, "[\n  \"o/alpha\",\n  \"o/Zed\"\n]\n");
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&text).unwrap(),
        ["o/alpha", "o/Zed"]
    );
}

#[test]
fn test_an_empty_replication_is_refused_not_written() {
    assert!(render(&[])
        .unwrap_err()
        .contains("refusing to write an empty list"));
}
