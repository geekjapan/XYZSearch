//! Verify the on-disk handoff between the publisher and the lightweight reader.
use std::{fs, path::Path};

use rustxng::localindex::{LocalIndex, Page};
use serde_json::json;
use sha2::{Digest, Sha256};

fn digest(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for byte in Sha256::digest(data) {
        write!(s, "{byte:02x}").unwrap();
    }
    s
}

fn generation(root: &Path, url: &str) -> String {
    let temp = tempfile::tempdir_in(root).unwrap();
    let index = temp.path().join("index");
    let writer = LocalIndex::open_for_write(&index).unwrap();
    writer
        .upsert_page(&Page {
            url,
            title: "Manual",
            body: "edition",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    drop(writer);
    let mut files = std::collections::BTreeMap::new();
    for item in fs::read_dir(index).unwrap() {
        let file = item.unwrap();
        let name = file.file_name().into_string().unwrap();
        if !name.ends_with(".lock") {
            files.insert(
                format!("index/{name}"),
                digest(&fs::read(file.path()).unwrap()),
            );
        }
    }
    for (k, value) in [
        (
            "quality.json",
            json!({"passed":true,"measured":90,"errors":{},"failures":[]}),
        ),
        ("sources.json", json!({"schema":1,"scopes":{}})),
    ] {
        let data = serde_json::to_vec(&value).unwrap();
        fs::write(temp.path().join(k), &data).unwrap();
        files.insert(k.to_owned(), digest(&data));
    }
    let raw = serde_json::to_vec(&json!({"format_version":1,"documents":1,"files":files})).unwrap();
    let id = digest(&raw);
    fs::write(temp.path().join("manifest.json"), raw).unwrap();
    let parent = root.join("generations");
    fs::create_dir_all(&parent).unwrap();
    fs::rename(temp.path(), parent.join(&id)).unwrap();
    id
}

#[test]
fn corrupt_active_recovers_previous_without_mixing_readers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = generation(root, "https://example.org/a");
    let b = generation(root, "https://example.org/b");
    let active = root.join("xyz-active");
    fs::write(&active, &a).unwrap();
    let old = LocalIndex::open(root).unwrap();
    fs::write(root.join("xyz-previous"), &a).unwrap();
    fs::write(&active, format!("{b}\n{a}\n")).unwrap();
    assert_eq!(
        LocalIndex::open(root).unwrap().urls().unwrap(),
        ["https://example.org/b"]
    );
    assert_eq!(old.urls().unwrap(), ["https://example.org/a"]);
    assert!(LocalIndex::open_for_write(root).is_err());
    assert!(LocalIndex::open_for_write(&root.join("generations").join(&a).join("index")).is_err());
    fs::write(root.join("generations").join(&b).join("quality.json"), "{}").unwrap();
    assert_eq!(
        LocalIndex::open(root).unwrap().urls().unwrap(),
        ["https://example.org/a"]
    );
    fs::write(&active, "../untrusted").unwrap();
    assert_eq!(
        LocalIndex::open(root).unwrap().urls().unwrap(),
        ["https://example.org/a"]
    );
    fs::remove_file(root.join("xyz-previous")).unwrap();
    assert!(LocalIndex::open(root).is_err());
}

#[cfg(unix)]
#[test]
fn a_link_to_valid_data_is_not_an_approved_generation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let id = generation(root, "https://example.org/doc");
    fs::write(root.join("xyz-active"), &id).unwrap();
    let release = root.join("generations").join(&id);
    assert!(LocalIndex::open(root).is_ok());
    fs::rename(&release, root.join("other")).unwrap();
    std::os::unix::fs::symlink(root.join("other"), release).unwrap();
    assert!(LocalIndex::open(root).is_err());
}
