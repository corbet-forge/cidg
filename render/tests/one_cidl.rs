//! Every library of `cidl` this workspace links comes from one source: its `main`. A `rev` pin on one of them
//! builds a second, older copy of the letter next to the current one.

#[test]
fn every_cidl_library_in_the_lock_follows_main() {
    let lock = include_str!("../../Cargo.lock");
    let sources: std::collections::BTreeSet<&str> = lock
        .lines()
        .filter(|line| line.starts_with("source = ") && line.contains("/corbet-forge/cidl"))
        .collect();
    assert_eq!(sources.len(), 1, "cidl sources: {sources:?}");
    assert!(
        sources.iter().all(|s| s.contains("?branch=main#")),
        "cidl sources: {sources:?}"
    );
}
