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

#[test]
fn one_restricted_source_prevents_the_entire_archive() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let deny = |mut row: Value| {
        if row["url"] == "https://example.org/guide" {
            row["url"] = json!("https://example.org/other");
        }
        let output = record(root, json!([response(), row]));
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("archive rejected"), "{error}");
        assert!(!error.contains("HUSH"));
        assert!(!root.join("vault").exists());
    };
    for key in ["rights", "retain_until", "fetched_at", "origin"] {
        let mut src = response();
        src.as_object_mut().unwrap().remove(key);
        deny(src);
    }
    for (key, value) in [
        ("status", json!(403)),
        ("robots_allowed", json!(false)),
        ("status", json!(206)),
    ] {
        let mut src = response();
        src["origin"][key] = value;
        deny(src);
    }
    for (name, value) in [
        ("X-Robots-Tag", "noindex"),
        ("X-Robots-Tag", "noarchive"),
        ("x-robots-tag", "nosnippet"),
        ("Cache-Control", "max-age=30, no-store"),
        ("Cache-Control", "private"),
        ("cf-mitigated", "challenge"),
        ("Cookie", "HUSH"),
        ("Set-Cookie", "HUSH"),
        ("Authorization", "Bearer HUSH"),
        ("X-Api-Key", "HUSH"),
        ("Content-Type", "application/pdf"),
    ] {
        let mut src = response();
        src["origin"]["headers"]
            .as_array_mut()
            .unwrap()
            .push(json!([name, value]));
        deny(src);
    }
    for url in [
        "http://127.0.0.1/private",
        "https://HUSH@example.org/",
        "https://example.org/page?key=HUSH",
        "https://example.org/page#HUSH",
        "https://example.org/token/HUSH",
        "https://example.org/path%3Fsession%3DHUSH",
    ] {
        let mut src = response();
        src["url"] = json!(url);
        deny(src);
    }
    for body in [
        "<title>Checking your browser</title><p>Verify you are human</p>",
        "<form><input type=password value='HUSH'></form>",
        "<meta name=robots content=noindex><article>HUSH</article>",
        "<meta name=robots content=noarchive><article>HUSH</article>",
        "<meta http-equiv=cache-control content='no-store'><article>HUSH</article>",
        "<article><a href='https://example.org/?key=HUSH'>link</a></article>",
        "<article data-token='HUSH'>Hello</article>",
        "<article>Authorization: Bearer HUSH</article>",
        "<article>API_KEY=HUSH</article>",
        "<article>Cookie: sid=HUSH</article>",
        "<article><script>window.api_key='HUSH'</script></article>",
    ] {
        let mut src = response();
        src["body"] = json!(body);
        deny(src);
    }
}

#[test]
fn compares_bm25_rank_extracted_text_and_verified_quote_positions() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let mut linked = response();
    linked["url"] = json!("https://example.org/resource");
    linked["body"] = json!("<article><p><a href='/Quartz'>View the mineral</a></p></article>");
    let input = json!([response(), linked]);
    let saved = success(record(root, input));
    let id = saved["id"].as_str().unwrap();
    let view = success(run(root, "inspect", &[id], &Value::Null));
    assert_eq!(view["baseline"][0]["rank"], 1);
    assert!(view["baseline"][1]["rank"].is_null());
    let diff = success(run(
        root,
        "replay",
        &[id, "markdown-v1", "Quartz"],
        &Value::Null,
    ));
    let changes = diff["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    assert!(changes[0]["text_digest"]["before"] != changes[0]["text_digest"]["after"]);
    assert!(
        changes[0]["quote"]["before"]["char_start"] != changes[0]["quote"]["after"]["char_start"]
    );
    assert_eq!(
        changes[0]["quote"]["before"]["digest"],
        changes[0]["quote"]["after"]["digest"]
    );
    assert!(changes[1]["rank"]["before"].is_null());
    assert!(changes[1]["rank"]["after"].is_number());
    assert!(!diff.to_string().contains("Quartz"));
    assert!(!diff.to_string().contains("example.org"));
    assert!(
        !run(root, "replay", &[id, "text-v1", "different"], &Value::Null)
            .status
            .success()
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

fn only_file(root: &Path) -> std::path::PathBuf {
    let vault = root.join("vault");
    assert_eq!(fs::read_dir(&vault).unwrap().count(), 1);
    fs::read_dir(vault).unwrap().next().unwrap().unwrap().path()
}

#[test]
fn enforces_owner_only_storage_links_deadlines_and_explicit_deletion() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let vault = root.join("vault");
    fs::create_dir(&vault).unwrap();
    fs::set_permissions(&vault, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!record(root, json!([response()])).status.success());
    assert_eq!(fs::read_dir(&vault).unwrap().count(), 0);
    fs::set_permissions(&vault, fs::Permissions::from_mode(0o700)).unwrap();
    let data = success(record(root, json!([response()])));
    let id = data["id"].as_str().unwrap();
    let file = only_file(root);
    let meta = file.metadata().unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    assert_eq!(
        success(run(root, "inspect", &[id], &Value::Null))["owner"],
        meta.uid()
    );
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!run(root, "inspect", &[id], &Value::Null).status.success());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let alias = root.join("alias");
    fs::hard_link(&file, &alias).unwrap();
    assert!(!run(root, "delete", &[id], &Value::Null).status.success());
    fs::remove_file(&alias).unwrap();
    fs::rename(&file, &alias).unwrap();
    symlink(&alias, &file).unwrap();
    assert!(!run(root, "inspect", &[id], &Value::Null).status.success());
    assert!(!run(root, "delete", &[id], &Value::Null).status.success());
    assert!(alias.exists());
    fs::rename(&alias, &file).unwrap();
    assert!(
        !run(root, "delete", &["../index-data"], &Value::Null)
            .status
            .success()
    );
    assert_eq!(
        success(run(root, "delete", &[id], &Value::Null))["deleted"],
        true
    );
    assert_eq!(
        success(run(root, "delete", &[id], &Value::Null))["deleted"],
        false
    );
    assert!(!file.exists());
}

#[test]
fn uses_the_shortest_permission_and_removes_expired_archives_without_fetching() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let deadline = Utc::now() + Duration::milliseconds(1500);
    let mut short = response();
    short["url"] = json!("https://example.org/short");
    short["retain_until"] = json!(deadline.to_rfc3339());
    let data = success(record(root, json!([response(), short])));
    assert_eq!(data["expires_at_ms"], deadline.timestamp_millis());
    let id = data["id"].as_str().unwrap();
    let file = only_file(root);
    let second = success(record(root, json!([short])));
    let kept = success(record(root, json!([response()])));
    std::thread::sleep(
        (deadline - Utc::now()).to_std().unwrap_or_default() + std::time::Duration::from_millis(10),
    );
    assert!(
        !run(root, "replay", &[id, "text-v1", "Quartz"], &Value::Null)
            .status
            .success()
    );
    assert!(!file.exists());
    assert_eq!(success(run(root, "prune", &[], &Value::Null))["deleted"], 1);
    assert!(
        !run(
            root,
            "inspect",
            &[second["id"].as_str().unwrap()],
            &Value::Null
        )
        .status
        .success()
    );
    assert!(
        run(
            root,
            "inspect",
            &[kept["id"].as_str().unwrap()],
            &Value::Null
        )
        .status
        .success()
    );
    assert_eq!(success(run(root, "prune", &[], &Value::Null))["deleted"], 0);
}

fn unpack(data: &[u8]) -> String {
    use std::io::Read;
    let mut raw = String::new();
    flate2::read::MultiGzDecoder::new(data)
        .read_to_string(&mut raw)
        .unwrap();
    raw
}
fn compress(raw: &[u8]) -> Vec<u8> {
    let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    writer.write_all(raw).unwrap();
    writer.finish().unwrap()
}

#[test]
fn rejects_damaged_containers_and_unknown_framing_before_reporting_any_difference() {
    use std::os::unix::fs::OpenOptionsExt;
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let result = success(record(root, json!([response()])));
    let id = result["id"].as_str().unwrap();
    let file = only_file(root);
    let data = fs::read(&file).unwrap();
    let raw = unpack(&data);
    assert!(raw.starts_with("WARC/1.1\r\nWARC-Type: metadata\r\n"));
    assert!(raw.contains("WARC-Type: response\r\n"));
    assert!(raw.contains("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n"));
    assert!(raw.contains("WARC-Payload-Digest: sha256:"));
    assert!(!raw.contains("NOT-PERSISTED"));
    assert!(!raw.contains("x-ignored"));
    let damaged = compress(raw.replace("Quartz", "Qwerty").as_bytes());
    fs::write(&file, &damaged).unwrap();
    let assert_refused = |key: &str| {
        let out = run(root, "replay", &[key, "text-v1", "Quartz"], &Value::Null);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("WARC"));
    };
    assert_refused(id);
    // Even when a new outer checksum is supplied the inner records must
    // still be well formed and agree with the permission manifest.
    let forged = |bytes: &[u8]| {
        let key = format!(
            "{}-{}",
            id.split_once('-').unwrap().0,
            &rustxng::crawl::body_digest(bytes)[7..]
        );
        let path = root.join("vault").join(format!("xyz-warc-{key}.warc.gz"));
        fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
        assert_refused(&key);
    };
    forged(&damaged);
    forged(&data[..data.len() - 5]);
    forged(&compress(
        raw.replace("WARC-Type: response", "WARC-Type: request")
            .as_bytes(),
    ));
    forged(&compress(
        raw.replace("Content-Length: ", "Content-Length: 18446744073709551615")
            .as_bytes(),
    ));
    forged(&compress(format!("{raw}{raw}").as_bytes()));
    forged(&compress(&vec![0; 2 * 1024 * 1024 + 1]));
    forged(&vec![0; 2 * 1024 * 1024 + 1]);
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn refuses_expired_incomplete_oversized_or_unlicensed_inputs() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let docs = |count: usize, bytes: usize| {
        Value::Array(
            (0..count)
                .map(|i| {
                    let mut source = response();
                    source["url"] = json!(format!("https://example.org/{i}"));
                    source["body"] = json!("x".repeat(bytes));
                    source
                })
                .collect(),
        )
    };
    for rows in [
        docs(0, 0),
        docs(9, 80),
        docs(1, 256 * 1024 + 1),
        docs(5, 220 * 1024),
        docs(1, 2 * 1024 * 1024),
        json!([response(), response()]),
    ] {
        assert!(!record(root, rows).status.success());
    }
    for (field, value) in [
        ("rights", json!("uncertain")),
        (
            "retain_until",
            json!((Utc::now() - Duration::seconds(10)).to_rfc3339()),
        ),
        (
            "retain_until",
            json!((Utc::now() + Duration::days(31)).to_rfc3339()),
        ),
        (
            "fetched_at",
            json!((Utc::now() + Duration::hours(1)).to_rfc3339()),
        ),
        ("body", json!("")),
        ("unknown", json!(42)),
    ] {
        let mut source = response();
        source[field] = value;
        assert!(!record(root, json!([source])).status.success());
    }
    assert!(!root.join("vault").exists());
}

#[test]
fn handles_distributed_text_as_resources_and_keeps_bilingual_citations_private() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let mut source = response();
    source["url"] = json!("https://example.org/ja/guide.html");
    source["origin"] = json!({"kind":"distribution","url":"https://example.org/ja/archive.zip",
        "sha256":"ab".repeat(32),"media_type":"text/plain"});
    source["rights"] = json!("licensed");
    source["body"] = json!("石英の英語名は Quartz です。");
    let saved = success(record(root, json!([response(), source])));
    let id = saved["id"].as_str().unwrap();
    let raw = unpack(&fs::read(only_file(root)).unwrap());
    assert!(raw.contains("WARC-Type: resource\r\n"));
    assert_eq!(raw.matches("HTTP/1.1 200 OK").count(), 1);
    let view = success(run(root, "inspect", &[id], &Value::Null));
    assert!(
        view["baseline"][1]["quote"]["digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert!(view["baseline"][1]["rank"].is_number());
    assert_eq!(view["records"][1]["source"]["sha256"], "ab".repeat(32));
    assert!(!view.to_string().contains("石英"));
    let same = success(run(
        root,
        "replay",
        &[id, "text-v1", "Quartz"],
        &Value::Null,
    ));
    assert_eq!(same["changes"], json!([]));
    let diff = success(run(
        root,
        "replay",
        &[id, "markdown-v1", "Quartz"],
        &Value::Null,
    ));
    assert!(
        diff["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["record"] == 1 || r.get("text_digest").is_none())
    );
    assert!(!diff.to_string().contains("石英"));
}

#[test]
fn rejects_secret_shaped_paths_and_encoded_or_split_credentials() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    for (field, value) in [
        ("url", "https://example.org/sk-example0123456789"),
        ("url", "https://example.org/reset-password/HUSH"),
        ("body", "<article>API&#95;KEY=HUSH</article>"),
        (
            "body",
            "<article>Authoriza<b>tion</b>: Basic HUSH</article>",
        ),
        ("body", "<article>session_id=HUSH</article>"),
        ("body", "<article>client_secret=HUSH</article>"),
        (
            "body",
            "<article><a href='javascript:show()'>more</a></article>",
        ),
        (
            "body",
            "<article><span data-apiKey='HUSH'>more</span></article>",
        ),
    ] {
        let mut row = response();
        row[field] = json!(value);
        assert!(
            !record(root, json!([row])).status.success(),
            "unexpectedly accepted {field} {value}"
        );
        assert!(!root.join("vault").exists());
    }
}
