// SPDX-License-Identifier: AGPL-3.0-or-later
//! The archive surface is an offline, operator-only subcommand.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use chrono::{Duration, Utc};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn response() -> Value {
    json!({
        "url":"https://example.org/guide",
        "fetched_at": (Utc::now()-Duration::hours(1)).to_rfc3339(),
        "rights":"owned",
        "retain_until": (Utc::now()+Duration::hours(1)).to_rfc3339(),
        "origin":{
            "kind":"http","robots_allowed":true, "status":200,
            "headers":[["content-type","text/html; charset=utf-8"],["x-ignored","NOT-PERSISTED"]]
        },
        "body":"<article><h1>Public guide</h1><p>Quartz is available here.</p></article>"
    })
}

fn run(root: &Path, action: &str, args: &[&str], input: &Value) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rustxng-index"))
        .current_dir(root)
        .env_clear()
        .env("XYZ_JOB_DIR", root.join("jobs"))
        .env("XYZ_MECAB_BIN", root.join("external"))
        .args(["warc", action, "vault"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes());
    child.wait_with_output().unwrap()
}

fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn record(root: &Path, input: Value) -> Output {
    run(
        root,
        "record",
        &["--allow-storage", "text-v1", "Quartz"],
        &input,
    )
}

#[test]
fn captures_only_on_request_and_replays_without_touching_live_data() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    fs::create_dir(root.join("index-data")).unwrap();
    fs::write(root.join("index-data/meta.json"), "live").unwrap();
    let input = json!([response()]);
    let denied = run(root, "record", &["text-v1", "Quartz"], &input);
    assert!(!denied.status.success());
    assert!(!root.join("vault").exists());
    let saved = success(record(root, input));
    let id = saved["id"].as_str().unwrap();
    let view = success(run(root, "inspect", &[id], &Value::Null));
    assert_eq!(view["analysis"], "text-v1");
    assert_eq!(view["records"][0]["url"], "https://example.org/guide");
    assert_eq!(
        view["records"][0]["body_digest"],
        rustxng::crawl::body_digest(response()["body"].as_str().unwrap().as_bytes())
    );
    let same = success(run(
        root,
        "replay",
        &[id, "text-v1", "Quartz"],
        &Value::Null,
    ));
    assert_eq!(same["changes"], json!([]));
    assert!(!same.to_string().contains("Quartz"));
    assert_eq!(
        fs::read_to_string(root.join("index-data/meta.json")).unwrap(),
        "live"
    );
    assert_eq!(fs::read_dir(root.join("index-data")).unwrap().count(), 1);
    assert!(!root.join("jobs").exists());
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}
