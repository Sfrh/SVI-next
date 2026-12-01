//! Every `SVI_*` switch the documents name is read by the code (#49).
//!
//! A switch is read through a string literal of its whole name
//! (`std::env::var("SVI_X")`, `crate::switch::on("SVI_X")`,
//! `crate::ab::pick("SVI_X")`), so a name the Markdown files give must
//! appear quoted in at least one Rust file. xtask's own files are left out
//! of the search: this module's tests name switches of their own.

use std::collections::BTreeSet;

/// The `SVI_*` names in `text`, without trailing underscores (a prefix
/// such as `SVI_` alone or `SVI_...` is not a name).
fn names(text: &str) -> BTreeSet<String> {
    const PREFIX: &str = "SVI_";
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let tail = &rest[at + PREFIX.len()..];
        let len = tail
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        let suffix = tail[..len].trim_end_matches('_');
        if !suffix.is_empty() {
            found.insert(format!("{PREFIX}{suffix}"));
        }
        rest = &tail[len..];
    }
    found
}

/// The names of `documented` that no text of `sources` holds in quotes.
fn unread<'a>(documented: &'a BTreeSet<String>, sources: &[String]) -> Vec<&'a str> {
    documented
        .iter()
        .filter(|name| {
            let quoted = format!("\"{name}\"");
            !sources.iter().any(|s| s.contains(&quoted))
        })
        .map(String::as_str)
        .collect()
}

#[test]
fn documented_switches_are_read() {
    let root = crate::workspace_root();
    let files = crate::policy::list_files(&root, false).unwrap();
    let read = |path: &String| std::fs::read_to_string(root.join(path)).ok();
    let mut documented = BTreeSet::new();
    let mut doc_of = Vec::new();
    for path in files.iter().filter(|p| p.ends_with(".md")) {
        for name in names(&read(path).unwrap_or_default()) {
            doc_of.push((name.clone(), path.clone()));
            documented.insert(name);
        }
    }
    let sources: Vec<String> = files
        .iter()
        .filter(|p| p.ends_with(".rs") && !p.starts_with("xtask/"))
        .filter_map(read)
        .collect();
    assert!(
        !documented.is_empty(),
        "no SVI_* names found in the Markdown files"
    );
    let dead = unread(&documented, &sources);
    let report: Vec<String> = dead
        .iter()
        .map(|name| {
            let docs: Vec<&str> = doc_of
                .iter()
                .filter(|(n, _)| n == name)
                .map(|(_, p)| p.as_str())
                .collect();
            format!("{name} (named in {})", docs.join(", "))
        })
        .collect();
    assert!(
        dead.is_empty(),
        "switches the documents name but no Rust source reads: {}",
        report.join("; ")
    );
}

#[test]
fn finds_whole_names_only() {
    let text =
        "`SVI_LATE_WAIT=3`, SVI_LATE_WAITS, `SVI_...`, SVI_ alone, SVI_X_ end";
    let found: Vec<String> = names(text).into_iter().collect();
    assert_eq!(
        found,
        ["SVI_LATE_WAIT", "SVI_LATE_WAITS", "SVI_X"]
    );
}

#[test]
fn a_longer_name_does_not_read_a_shorter_one() {
    let documented = names("SVI_LATE_WAIT and SVI_WIDE_BACK");
    let sources = [
        "std::env::var_os(\"SVI_LATE_WAITS\")".to_owned(),
        "on(\"SVI_WIDE_BACK\")".to_owned(),
    ];
    assert_eq!(unread(&documented, &sources), ["SVI_LATE_WAIT"]);
}
