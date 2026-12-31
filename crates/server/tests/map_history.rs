//! What the script of the map's changes over time makes of two versions of a
//! map. It runs in Node.js, and the test is skipped where that is missing.

// Test code asserts rather than propagating; see Rust code review.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

use std::process::Command;

use serde_json::{Value, json};

/// The value of the JavaScript expression `code`, with the script loaded.
/// `None` without Node.js.
fn eval(code: &str) -> Option<Value> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/map_history.js");
    let program = format!("require({script:?}); console.log(JSON.stringify({code}))");
    let output = match Command::new("node").args(["-e", &program]).output() {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipped: node is not installed");
            return None;
        }
        Err(e) => panic!("node could not be run: {e}"),
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(serde_json::from_slice(&output.stdout).unwrap())
}

fn component(id: &str, files: u32, paths: &[&str], depends_on: &[(&str, &str)]) -> Value {
    let links: Vec<_> = depends_on
        .iter()
        .map(|(on, why)| json!({"on": on, "why": why}))
        .collect();
    json!({"id": id, "name": id, "files": files, "paths": paths, "summary": "s", "guide": "g", "depends_on": links})
}

#[test]
fn two_versions_are_compared_by_component_and_link() {
    let was = json!({"overview": "Old.", "components": [
        component("api", 3, &["api", "web"], &[("core", "state"), ("old", "legacy")]),
        component("core", 4, &["core"], &[]),
        component("old", 1, &["old"], &[]),
    ]});
    let now = json!({"overview": "New.", "components": [
        component("api", 5, &["api", "http"], &[("core", "all state"), ("new", "speed")]),
        component("core", 4, &["core"], &[]),
        component("new", 1, &["new"], &[("core", "types")]),
    ]});
    let Some(diff) = eval(&format!("MapHistory.diff({was}, {now})")) else {
        return;
    };
    let nodes: Vec<_> = diff["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(
        nodes,
        [
            ("api", "edited"),
            ("core", "same"),
            ("old", "removed"),
            ("new", "added")
        ]
    );
    assert_eq!(
        diff["nodes"][0]["edits"],
        json!([
            "+2 files",
            "+1 path",
            "−1 path",
            "+1 link",
            "−1 link",
            "~1 link"
        ])
    );
    let links: Vec<_> = diff["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            let part = |name: &str| l[name].as_str().unwrap();
            (part("from"), part("to"), part("kind"))
        })
        .collect();
    assert_eq!(
        links,
        [
            ("api", "core", "edited"),
            ("api", "old", "removed"),
            ("api", "new", "added"),
            ("new", "core", "added")
        ]
    );
    assert_eq!(diff["overview"], true);

    // The first version has none to be compared with.
    let first = eval(&format!("MapHistory.diff(null, {now})")).unwrap();
    assert!(
        first["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["kind"] == "same")
    );
    assert_eq!(first["overview"], false);
}

#[test]
fn texts_are_compared_line_by_line() {
    let Some(runs) = eval(r#"MapHistory.compare(["a", "b", "c", "d"], ["a", "x", "c", "d", "e"])"#)
    else {
        return;
    };
    assert_eq!(
        runs,
        json!([
            {"op": " ", "items": ["a"]},
            {"op": "-", "items": ["b"]},
            {"op": "+", "items": ["x"]},
            {"op": " ", "items": ["c", "d"]},
            {"op": "+", "items": ["e"]},
        ])
    );
}
