//! The cases of the former Python tool's own tests (`github-gate-render.test.py`), same names and same expectations,
//! over a forge in memory; plus the byte format and the other guards.
mod common;
use common::{repo, FakeForge, Fixture};
use render::gate::held_repositories;
use serde_json::{json, Value};

fn row(path: &str, hold: Option<&str>, destinations: Vec<Value>) -> Value {
    json!({"path": path, "hold": hold, "destinations": destinations})
}

fn github(absent: bool, hold: Option<&str>) -> Value {
    json!({"provider": "github", "absent": absent, "hold": hold})
}

fn config(rendered: &render::gate::Rendered) -> Value {
    serde_json::from_str(&rendered.files[0].1).unwrap()
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn test_a_repository_hold_excludes_it_a_destination_hold_does_not() {
    let placement = json!({"repositories": [
        row("o/History", Some("Private-history containment"), vec![]),
        row("o/lfs", None, vec![json!({"provider": "bitbucket", "hold": "LFS endpoint refuses the token"})]),
        row("o/plain", None, vec![]),
    ]});
    let held = held_repositories(&placement).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held["o/history"], "Private-history containment");
}

#[test]
fn test_an_explicit_unheld_github_destination_lifts_the_hold() {
    let placement = json!({"repositories": [
        row("o/a", Some("size decision"), vec![github(false, None)]),
        row("o/b", Some("size decision"), vec![github(true, None)]),
        row("o/c", Some("size decision"), vec![github(false, Some("still held"))]),
    ]});
    let mut keys: Vec<String> = held_repositories(&placement).unwrap().into_keys().collect();
    keys.sort();
    assert_eq!(keys, ["o/b", "o/c"]);
}

#[test]
fn test_the_rendered_config_drops_held_and_archive_repositories() {
    let mut f = Fixture::new();
    f.placement = json!({"contributed": [], "derive": {"exclude": []}, "repositories": [
        row("archive-org/Foss--private-history", Some("Private-history containment"), vec![]),
        row("archive-org/cnbd", None, vec![]),
    ]});
    f.declaration = json!({
        "organizations": {"archive-org": {"id": 18, "visibility": "public"}, "libre-org": {"id": 1, "visibility": "public"}},
        "personal_namespaces": [],
        "repositories": {"libre-org/ccht": {"visibility": "public"}},
    });
    let forge = FakeForge::new().search(&[
        repo("archive-org/Foss--private-history", true, ""),
        repo("archive-org/cnbd", true, "d"),
        repo("libre-org/ccht", false, ""),
    ]);
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["libre-org/ccht"]);
    assert_eq!(
        rendered
            .skipped
            .iter()
            .map(|(k, v)| (k.as_str(), *v))
            .collect::<Vec<_>>(),
        [("archive", 2)]
    );
    assert_eq!(sorted_keys(&config(&rendered)["repos"]), rendered.repos);
}

fn due_batch_fixture(batches: &[&str]) -> Fixture {
    let mut f = Fixture::new();
    f.catalog["renames"] = json!(batches);
    f.renames
        .insert("A2".into(), "o/a-old\to/a\no/b-old\to/b\n".into());
    f.renames.insert("B1".into(), "o/c-old\to/c\n".into());
    f.declaration =
        json!({"organizations": {"o": {"id": 1}}, "personal_namespaces": [], "repositories": {}});
    f
}

#[test]
fn test_a_due_batch_lists_the_rows_whose_old_name_is_still_a_primary() {
    let f = due_batch_fixture(&["A2"]);
    let forge = FakeForge::new().search(&[repo("o/A-old", true, ""), repo("o/c-old", true, "")]);
    let c = config(&f.render(&forge).unwrap());
    // b-old was renamed on the forge already; B1 is not due
    assert_eq!(
        c["renames"],
        json!([{"batch": "A2", "from": "o/A-old", "to": "o/a"}])
    );
    let none = config(&due_batch_fixture(&[]).render(&forge).unwrap());
    assert!(none.get("renames").is_none());
    let bad = due_batch_fixture(&["A-2"]);
    assert!(bad
        .render(&forge)
        .unwrap_err()
        .contains("must be letters and digits"));
}

fn decl(orgs: &[&str]) -> Value {
    let organizations: serde_json::Map<String, Value> = orgs
        .iter()
        .map(|o| ((*o).to_owned(), json!({"id": 1, "visibility": "public"})))
        .collect();
    json!({"organizations": organizations, "personal_namespaces": [], "repositories": {}})
}

fn entry(source: &str, description: &str) -> Value {
    json!({"description": description, "lane": "bulk", "private": true, "source": source})
}

#[test]
fn test_a_renamed_repository_keeps_its_old_github_key_and_uses_the_current_forge_source() {
    let mut f = Fixture::new();
    f.declaration = decl(&["know-org"]);
    f.template = json!({"repos": {"know-org/coding": entry("/state/src/know-org/coding.git", "old")}, "budgets": {}});
    let forge = FakeForge::new()
        .search(&[repo("know-org/ckgc", true, "new")])
        .renamed("know-org/coding", "know-org/ckgc");
    // a key that differs from its source has to be declared, or it is a row a rename left behind
    assert!(f
        .render(&forge)
        .unwrap_err()
        .contains("left its row behind"));
    f.catalog["former_names"] = json!({"know-org/coding": "the copy keeps the old name"});
    let forge = FakeForge::new()
        .search(&[repo("know-org/ckgc", true, "new")])
        .renamed("know-org/coding", "know-org/ckgc");
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["know-org/coding"]);
    let c = config(&rendered);
    assert_eq!(
        c["repos"]["know-org/coding"]["source"],
        "/state/src/know-org/ckgc.git"
    );
    assert_eq!(c["repos"]["know-org/coding"]["description"], "new");
}

#[test]
fn test_an_archive_repository_is_left_out_and_a_moved_one_is_dropped() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o", "archive-org"]);
    f.template = json!({"repos": {
        "consulting/decks": entry("/state/src/consulting/decks.git", "d"),
        "o/meetings-old": entry("/state/src/o/meetings-old.git", "m"),
    }, "budgets": {}});
    f.catalog["former_names"] = json!({"o/meetings-old": "the copy keeps the old name"});
    let forge = FakeForge::new()
        .search(&[
            repo("archive-org/decks", true, "d"),
            repo("o/meetings", true, "m"),
        ])
        .renamed("consulting/decks", "archive-org/decks")
        .renamed("o/meetings-old", "o/meetings");
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/meetings-old"]);
    assert_eq!(
        config(&rendered)["repos"]["o/meetings-old"]["source"],
        "/state/src/o/meetings.git"
    );
    assert_eq!(rendered.skipped.get("archive"), Some(&1));
}

#[test]
fn test_a_skipped_repository_leaves_the_set_also_under_its_old_github_key() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["skip_repositories"] = json!({"O/Vault": "never copied"});
    f.template =
        json!({"repos": {"o/vault-old": entry("/state/src/o/vault-old.git", "v")}, "budgets": {}});
    let forge = FakeForge::new()
        .search(&[repo("o/vault", true, "v"), repo("o/notes", true, "n")])
        .renamed("o/vault-old", "o/vault");
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/notes"]);
    assert_eq!(rendered.skipped.get("skip_repositories"), Some(&1));
    let orgs = &rendered
        .files
        .iter()
        .find(|(n, _)| n == "orgs.json")
        .unwrap()
        .1;
    let orgs: serde_json::Value = serde_json::from_str(orgs).unwrap();
    assert_eq!(orgs["never_copy"], json!(["o/vault"]));
}

#[test]
fn test_a_catalog_held_repository_leaves_the_set_also_under_its_old_github_key() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["held"] = json!({"O/Vault": "held as diverged"});
    f.template =
        json!({"repos": {"o/vault-old": entry("/state/src/o/vault-old.git", "v")}, "budgets": {}});
    let forge = FakeForge::new()
        .search(&[repo("o/vault", true, "v"), repo("o/notes", true, "n")])
        .renamed("o/vault-old", "o/vault");
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/notes"]);
    assert_eq!(rendered.skipped.get("held_catalog"), Some(&1));
}

#[test]
fn held_catalog_sits_between_skip_repositories_and_contributed() {
    // A repository in both `skip_repositories` and `catalog.held` counts as `skip_repositories`.
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["skip_repositories"] = json!({"o/a": "never copied"});
    f.catalog["held"] = json!({"o/a": "held as diverged"});
    let forge = FakeForge::new().search(&[repo("o/a", true, ""), repo("o/kept", true, "k")]);
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/kept"]);
    assert_eq!(rendered.skipped.get("skip_repositories"), Some(&1));
    assert_eq!(rendered.skipped.get("held_catalog"), None);

    // What else drops a repository wins over `catalog.held` and is what it counts as.
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["held"] = json!({"o/b": "held as diverged", "O/C": "held as diverged"});
    f.placement = json!({
        "contributed": [{"forks": ["https://forge.example.test/o/b.git"]}],
        "derive": {"exclude": []},
        "repositories": [row("o/c", Some("placement hold"), vec![])],
    });
    let forge = FakeForge::new().search(&[
        repo("o/b", true, ""),
        repo("o/c", true, ""),
        repo("o/kept", true, "k"),
    ]);
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/kept"]);
    assert_eq!(rendered.skipped.get("held_catalog"), None);
    assert_eq!(rendered.skipped.get("contributed"), Some(&1));
    assert_eq!(rendered.skipped.get("held"), Some(&1));

    // A `catalog.keep` key excluded by `catalog.held` refuses the render.
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["held"] = json!({"o/d": "held as diverged"});
    f.catalog["keep"] = json!({"o/d": ["refs/heads/x"]});
    let forge = FakeForge::new().search(&[repo("o/d", true, ""), repo("o/kept", true, "k")]);
    assert!(f
        .render(&forge)
        .unwrap_err()
        .contains("not a rendered repository"));
}

#[test]
fn a_catalog_hold_keeps_the_standing_entry_and_another_reason_still_removes_it() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["held"] = json!({"O/Vault": "held", "o/gone": "held"});
    f.template = json!({"repos": {
        "o/vault": entry("/state/src/o/vault.git", "as it stood"),
        "o/gone": entry("/state/src/o/gone.git", "g"),
    }, "budgets": {}});
    f.placement = json!({
        "contributed": [],
        "derive": {"exclude": []},
        "repositories": [row("o/gone", Some("placement hold"), vec![])],
    });
    let forge = FakeForge::new().search(&[repo("o/vault", true, "new"), repo("o/gone", true, "g")]);
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/vault"]);
    assert_eq!(
        config(&rendered)["repos"]["o/vault"]["description"],
        "as it stood"
    );
    assert_eq!(config(&rendered)["repos"]["o/vault"]["held"], true);
    assert_eq!(rendered.notes.len(), 1, "{:?}", rendered.notes);
    assert!(rendered.notes[0].contains("o/gone is held in the catalog, and also held"));
}

#[test]
fn a_repository_renamed_at_the_forge_first_takes_the_new_name_with_its_row() {
    let mut f = due_batch_fixture(&["b1"]);
    f.declaration = decl(&["o"]);
    f.renames.insert("b1".into(), "o/old\to/new\n".into());
    f.template = json!({"repos": {"o/old": entry("/state/src/o/old.git", "d")}, "budgets": {}});
    let forge = FakeForge::new()
        .search(&[repo("o/new", true, "d")])
        .renamed("o/old", "o/new");
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/new"]);
    assert_eq!(
        config(&rendered)["renames"],
        json!([{"batch": "b1", "from": "o/old", "to": "o/new"}])
    );
}

#[test]
fn the_website_and_topics_of_the_primary_go_into_the_entry_only_where_it_has_them() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    let mut with = repo("o/a", true, "a");
    with["website"] = json!("https://a.example.test");
    with["topics"] = json!(["rust", "nix"]);
    let mut without = repo("o/b", true, "b");
    without["website"] = json!("");
    let forge = FakeForge::new().search(&[with, without]);
    let c = config(&f.render(&forge).unwrap());
    assert_eq!(c["repos"]["o/a"]["homepage"], "https://a.example.test");
    assert_eq!(c["repos"]["o/a"]["topics"], json!(["rust", "nix"]));
    let b = c["repos"]["o/b"].as_object().unwrap();
    assert!(
        !b.contains_key("homepage") && !b.contains_key("topics"),
        "{b:?}"
    );
}

#[test]
fn skip_words_keeps_website_and_topics_out_by_owner_and_by_repository() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o", "p"]);
    f.catalog["skip_words"] = json!({"O": "left alone", "p/Quiet": "left alone"});
    let with = |name: &str| {
        let mut r = repo(name, true, "d");
        r["website"] = json!("https://example.test");
        r["topics"] = json!(["rust"]);
        r
    };
    let forge = FakeForge::new().search(&[with("o/a"), with("p/quiet"), with("p/b")]);
    let c = config(&f.render(&forge).unwrap());
    for name in ["o/a", "p/quiet"] {
        let e = c["repos"][name].as_object().unwrap();
        assert!(
            !e.contains_key("homepage") && !e.contains_key("topics"),
            "{e:?}"
        );
        assert_eq!(e["description"], "d");
    }
    assert_eq!(c["repos"]["p/b"]["topics"], json!(["rust"]));
}

#[test]
fn test_two_entries_writing_the_same_github_name_are_refused() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    // old key o/a points at o/old (now o/x); a new primary o/a would claim the same GitHub name o/a
    f.template = json!({"repos": {"o/a": entry("/state/src/o/old.git", "")}, "budgets": {}});
    let forge = FakeForge::new()
        .search(&[repo("o/x", true, ""), repo("o/a", true, "")])
        .renamed("o/old", "o/x");
    let error = f.render(&forge).unwrap_err();
    assert!(error.contains("same GitHub name"), "{error}");
    assert_eq!(
        error,
        "github-gate-render: two entries would write to the same GitHub name 'o/a': 'o/a' (source /state/src/o/a.git) and 'o/a' (source /state/src/o/x.git)"
    );
}

#[test]
fn test_a_source_the_forge_declaration_does_not_have_is_refused() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    let forge = FakeForge::new().search(&[repo("o/undeclared", false, "")]);
    let error = f.render(&forge).unwrap_err();
    assert_eq!(error, "github-gate-render: source o/undeclared of o/undeclared names a repository configs/forge/forge-state.json does not have");
}

#[test]
fn test_keep_own_identities_and_diverged_are_rendered() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["keep"] = json!({"o/a": ["refs/heads/feature-*", "refs/tags/keep-*"]});
    f.catalog["diverged"] = json!("force-ours");
    f.catalog["own_identities"] = json!(["Some Name <*>", "* <ci@example.test>"]);
    let forge = FakeForge::new().search(&[repo("o/a", true, "a"), repo("o/b", true, "b")]);
    let c = config(&f.render(&forge).unwrap());
    assert_eq!(
        c["repos"]["o/a"]["keep"],
        json!(["refs/heads/feature-*", "refs/tags/keep-*"])
    );
    assert!(c["repos"]["o/b"].get("keep").is_none());
    assert_eq!(c["diverged"], "force-ours");
    assert_eq!(
        c["own_identities"],
        json!(["Some Name <*>", "* <ci@example.test>"])
    );
}

#[test]
fn test_a_keep_key_for_an_unknown_repository_is_refused() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["keep"] = json!({"o/a": ["refs/heads/x"], "o/missing": ["refs/heads/y"]});
    let forge = FakeForge::new().search(&[repo("o/a", true, "a")]);
    assert!(f
        .render(&forge)
        .unwrap_err()
        .contains("not a rendered repository"));
}

#[test]
fn the_skip_ladder_runs_in_the_old_order() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o", "skipped-org"]);
    f.catalog["skip_owners"] = json!({"skipped-org": "x"});
    f.placement = json!({
        "contributed": [{"forks": ["https://forge.example.test/o/theirs.git", "https://github.com/x/y.git", "https://git.example.test/o/also.git"]}],
        "derive": {"exclude": ["o/tmp-*"]},
        "repositories": [],
    });
    let mut empty = repo("o/empty", true, "");
    empty["empty"] = json!(true);
    let mut mirror = repo("o/mirror", true, "");
    mirror["mirror"] = json!(true);
    let mut thrown = repo("o/thrown", true, "");
    thrown["topics"] = json!(["Throwaway"]);
    let forge = FakeForge::new().search(&[
        repo("skipped-org/a", true, ""),
        repo("o/theirs", true, ""),
        repo("o/also", true, ""),
        repo("o/tmp-1", true, ""),
        empty,
        mirror,
        thrown,
        repo("o/kept", true, "k"),
    ]);
    let rendered = f.render(&forge).unwrap();
    assert_eq!(rendered.repos, ["o/kept"]);
    let skipped: Vec<(&str, u64)> = rendered
        .skipped
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    assert_eq!(
        skipped,
        [
            ("contributed", 2),
            ("empty", 1),
            ("excluded", 1),
            ("pull-mirror", 1),
            ("skip_owners", 1),
            ("throwaway", 1)
        ]
    );
}

#[test]
fn the_files_have_pythons_format_sorted_keys_indent_one_and_ascii() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.catalog["budgets"] = json!({"pushes_per_day": 600, "alpha": 1});
    f.catalog["ramp"] = json!({"zz": 2, "aa": 1});
    f.catalog["orgs"] = json!({"known": {"expected": "flagged"}});
    f.template =
        json!({"repos": {}, "budgets": {"x": 1}, "kill_switch": "/state/kill", "renames": [1]});
    let forge = FakeForge::new().search(&[repo("o/a", true, "Zürich \u{2014} d")]);
    let rendered = f.render(&forge).unwrap();
    let want_orgs = "{\n \"orgs\": {\n  \"known\": {\n   \"expected\": \"flagged\"\n  },\n  \"o\": {\n   \"expected\": \"normal\"\n  }\n }\n}\n";
    assert_eq!(rendered.files[1].1, want_orgs);
    assert_eq!(
        rendered.files[2],
        ("enqueue.json".to_owned(), "[]\n".to_owned())
    );
    let text = &rendered.files[0].1;
    assert!(
        text.contains("\"description\": \"Z\\u00fcrich \\u2014 d\""),
        "{text}"
    );
    assert!(text.starts_with("{\n \"budgets\": {\n  \"alpha\": 1,\n  \"new_repos_per_day_by_org\": {\n   \"aa\": 1,\n   \"zz\": 2\n  },\n  \"pushes_per_day\": 600\n },\n \"diverged\": \"hold\","), "{text}");
    assert!(text.contains("\"kill_switch\": \"/state/kill\"") && !text.contains("\"renames\""));
    // the gate is told where to ask whether a source is private
    assert!(text.contains("\"forge\": {\n  \"ca_file\": \"/ca/ca.crt\",\n  \"url\": \"https://forge.example.test\"\n }"));
    assert!(text.contains("\"sync_hint\": {\n  \"ca_file\": \"/ca/ca.crt\",\n  \"key_env\": \"SYNC_KEY\",\n  \"url\": \"https://bridge.example.test/hooks/sync\"\n }"));
    assert!(text.ends_with("}\n"));
}

#[test]
fn a_lookup_that_fails_for_another_reason_stops_the_render() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    f.template = json!({"repos": {"o/old": entry("/state/src/o/old.git", "")}, "budgets": {}});
    let mut forge = FakeForge::new().search(&[repo("o/new", true, "")]);
    forge.answers.insert(
        "https://forge.example.test/api/v1/repos/o/old".into(),
        (500, None, json!({})),
    );
    assert_eq!(
        f.render(&forge).unwrap_err(),
        "github-gate-render: resolving forge source 'o/old' failed: HTTP 500"
    );
    // a gone repository (404) and a redirect loop are not errors: the old key drops out
    forge.answers.insert(
        "https://forge.example.test/api/v1/repos/o/old".into(),
        (404, None, json!({})),
    );
    assert_eq!(f.render(&forge).unwrap().repos, ["o/new"]);
}

#[test]
fn the_search_reads_every_page_and_sends_the_token() {
    let mut f = Fixture::new();
    f.declaration = decl(&["o"]);
    let many: Vec<Value> = (0..120)
        .map(|i| repo(&format!("o/r{i:03}"), true, ""))
        .collect();
    let forge = FakeForge::new().search(&many);
    assert_eq!(f.render(&forge).unwrap().repos.len(), 120);
    let seen = forge.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen[0]
        .1
        .contains(&("Authorization".to_owned(), "token x".to_owned())));
    assert!(seen[0]
        .1
        .contains(&("User-Agent".to_owned(), "example-render".to_owned())));
}
