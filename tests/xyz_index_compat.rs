//! The first XYZSearch v4 and upstream RustXNG v4 used different Tantivy fields.
use std::path::Path;
use std::process::{Command, Output};

use rustxng::localindex::{IndexMeta, LocalIndex, Page, SearchOptions};
use tantivy::Index;
use tantivy::schema::{IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions};

fn create_legacy(dir: &Path, aliases: bool) {
    let text = |tokenizer: &str, option| {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(option),
        )
    };
    let plain = text("default", IndexRecordOption::WithFreqsAndPositions);
    let bigram = text("bigram", IndexRecordOption::WithFreqsAndPositions);
    let mut builder = Schema::builder();
    builder.add_text_field("url", STRING | STORED);
    builder.add_text_field("title", plain.clone() | STORED);
    builder.add_text_field("body", plain);
    builder.add_text_field("title_ja", bigram.clone() | STORED);
    builder.add_text_field("body_ja", bigram);
    builder.add_text_field("lang", STRING | STORED);
    builder.add_text_field("url_text", text("default", IndexRecordOption::WithFreqs));
    builder.add_text_field("snippet", STORED);
    builder.add_u64_field("indexed_at", STORED);
    if aliases {
        builder.add_text_field("canonical_lang", STRING);
    }
    Index::create_in_dir(dir, builder.build()).unwrap();
}

const GUIDE: Page<'static> = Page {
    url: "https://example.org/guide",
    title: "Rust tutorial",
    body: "Getting started with Rust",
    lang: "en",
    snippet: "",
};

const TRANSLATION: Page<'static> = Page {
    url: "https://example.org/ja",
    title: "Rust 入門教材",
    body: "東京 天気予報",
    lang: "ja",
    snippet: "日本語",
};

fn import_page(index: &Path) -> Output {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        r#"{"url":"https://example.org/new","title":"New","body":"freshvalue","lang":"en"}"#,
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_rustxng-index"))
        .arg("import-jsonl")
        .arg(file.path())
        .arg("--index")
        .arg(index)
        .output()
        .unwrap()
}

fn check_import_requires_migration(aliases: bool) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("index");
    std::fs::create_dir(&dir).unwrap();
    create_legacy(&dir, aliases);
    let index = LocalIndex::open_for_write(&dir).unwrap();
    index.add_crawled(&GUIDE, GUIDE.url).unwrap();
    index.commit().unwrap();
    drop(index);

    let rejected = import_page(&dir);
    assert_eq!(LocalIndex::open(&dir).unwrap().urls().unwrap(), [GUIDE.url]);
    assert!(!rejected.status.success());
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        error.contains("RustXNG v4") && error.contains("migrate"),
        "{error}"
    );

    assert!(LocalIndex::migrate(&dir).unwrap().migrated);
    let imported = import_page(&dir);
    assert!(imported.status.success(), "{imported:?}");
    let index = LocalIndex::open(&dir).unwrap();
    assert_eq!(
        index.urls().unwrap(),
        [GUIDE.url, "https://example.org/new"]
    );
}

#[test]
fn import_jsonl_requires_migration_of_v3() {
    check_import_requires_migration(false);
}

#[test]
fn import_jsonl_requires_migration_of_xyz_v4() {
    check_import_requires_migration(true);
}

#[test]
fn v3_indexes_remain_readable_and_writable() {
    let dir = tempfile::tempdir().unwrap();
    create_legacy(dir.path(), false);
    let index = LocalIndex::open_for_write(dir.path()).unwrap();
    assert_eq!(index.schema_version(), 3);
    index.add_crawled(&GUIDE, GUIDE.url).unwrap();
    index.commit().unwrap();
    drop(index);
    let reader = LocalIndex::open(dir.path()).unwrap();
    assert_eq!(reader.search("tutorial", 5).unwrap()[0].url, GUIDE.url);
}

#[test]
fn xyz_v4_keeps_full_text_and_aliases_until_explicit_migration() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("index");
    std::fs::create_dir(&dir).unwrap();
    create_legacy(&dir, true);
    let index = LocalIndex::open_for_write(&dir).unwrap();
    assert_eq!(index.schema_version(), 4);
    assert!(index.supports_canonical_aliases());
    index.add_crawled(&GUIDE, GUIDE.url).unwrap();
    index.add_crawled(&TRANSLATION, GUIDE.url).unwrap();
    index.commit().unwrap();
    drop(index);
    let index = LocalIndex::open(&dir).unwrap();
    assert_eq!(
        index.search("東京の天気", 2).unwrap()[0].url,
        TRANSLATION.url
    );
    assert_eq!(index.content_hash(GUIDE.url).unwrap(), None);
    assert_eq!(IndexMeta::load(&dir).unwrap(), None);
    assert_eq!(
        index.language(TRANSLATION.url).unwrap().as_deref(),
        Some("ja")
    );
    let report = index.verify().unwrap();
    assert!(
        report.ok
            && report
                .warnings
                .iter()
                .any(|s| s.contains("legacy XYZSearch"))
    );
    drop(index);

    let report = LocalIndex::migrate(&dir).unwrap();
    assert!(report.migrated);
    assert_eq!(report.num_docs, 2);
    let original = LocalIndex::open(&report.backup_dir.unwrap()).unwrap();
    assert_eq!(
        original.search("東京の天気", 2).unwrap()[0].url,
        TRANSLATION.url
    );
    let index = LocalIndex::open_for_write(&dir).unwrap();
    assert_eq!(index.schema_version(), 4);
    assert!(index.content_hash(GUIDE.url).unwrap().is_some());
    assert!(
        index
            .matches_crawled(TRANSLATION.url, "ja", GUIDE.url)
            .unwrap()
    );
    let mobile = Page {
        url: "https://example.org/mobile",
        ..TRANSLATION
    };
    index.add_crawled(&mobile, GUIDE.url).unwrap();
    index.commit().unwrap();
    assert_eq!(index.urls().unwrap(), [GUIDE.url, mobile.url]);
    assert_eq!(index.search("入門", 2).unwrap()[0].url, mobile.url);
    assert!(index.verify().unwrap().ok);
    drop(index);
    assert!(!LocalIndex::migrate(&dir).unwrap().migrated);
}

#[test]
fn upstream_v4_without_alias_field_keeps_time_filters_and_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let reference = tempfile::tempdir().unwrap();
    drop(LocalIndex::open_for_write(reference.path()).unwrap());
    let schema = Index::open_in_dir(reference.path()).unwrap().schema();
    let mut entries = serde_json::to_value(schema).unwrap();
    entries
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry["name"] != "canonical_lang");
    Index::create_in_dir(dir.path(), serde_json::from_value(entries).unwrap()).unwrap();
    let index = LocalIndex::open_for_write(dir.path()).unwrap();
    assert_eq!(index.schema_version(), 4);
    assert!(!index.supports_canonical_aliases());
    index.add_crawled(&GUIDE, GUIDE.url).unwrap();
    index.add_crawled(&TRANSLATION, GUIDE.url).unwrap();
    index.commit().unwrap();
    assert_eq!(index.document_count(), 2);
    assert!(index.content_hash(GUIDE.url).unwrap().is_some());
    let hits = index
        .search_with_options(
            "東京の天気",
            &SearchOptions {
                range: 0..2,
                indexed_after: Some(1),
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(hits[0].url, TRANSLATION.url);
    drop(index);
    assert!(!LocalIndex::migrate(dir.path()).unwrap().migrated);
    let imported = import_page(dir.path());
    assert!(imported.status.success(), "{imported:?}");
    let index = LocalIndex::open(dir.path()).unwrap();
    assert!(
        index
            .content_hash("https://example.org/new")
            .unwrap()
            .is_some()
    );
}

#[test]
fn ranking_files_survive_migration_and_checked_backup_restore() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("index");
    std::fs::create_dir(&dir).unwrap();
    create_legacy(&dir, true);
    let graph = dir.join("link-graph");
    std::fs::write(dir.join("parts-done.txt"), "part-1.bz2\n").unwrap();
    std::fs::create_dir(&graph).unwrap();
    let member = format!("{}.json", "a".repeat(64));
    let data = br#"{"url":"https://example.org/guide","updated":null,"links":{}}"#;
    std::fs::write(graph.join("revision"), [7; 16]).unwrap();
    std::fs::write(graph.join(&member), data).unwrap();
    std::fs::write(graph.join(".tmp"), "partial").unwrap();
    let check = |index: &Path| {
        assert_eq!(
            std::fs::read_to_string(index.join("parts-done.txt")).unwrap(),
            "part-1.bz2\n"
        );
        let graph = index.join("link-graph");
        assert_eq!(std::fs::read(graph.join(&member)).unwrap(), data);
        assert_eq!(std::fs::read(graph.join("revision")).unwrap(), [7; 16]);
        assert!(!graph.join(".tmp").exists());
    };
    assert!(LocalIndex::migrate(&dir).unwrap().migrated);
    check(&dir);
    let backup = root.path().join("backup");
    LocalIndex::open(&dir).unwrap().backup(&backup).unwrap();
    let restored = root.path().join("restored");
    LocalIndex::restore(&backup, &restored).unwrap();
    check(&restored);
    std::fs::write(backup.join("link-graph").join(&member), vec![0; data.len()]).unwrap();
    assert!(LocalIndex::restore(&backup, &restored).is_err());
    check(&restored);
}

#[cfg(unix)]
#[test]
fn ranking_files_cannot_escape_the_index() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("index");
    let index = LocalIndex::open_for_write(&dir).unwrap();
    let graph = dir.join("link-graph");
    let backup = root.path().join("backup");
    symlink(root.path(), &graph).unwrap();
    assert!(index.backup(&backup).is_err());
    std::fs::remove_file(&graph).unwrap();
    std::fs::create_dir(&graph).unwrap();
    symlink(dir.join("meta.json"), graph.join("revision")).unwrap();
    assert!(index.backup(&backup).is_err());
    assert!(!backup.exists());
}

/// Model a concurrent fork retaining a duplicate of a now-closed writer's
/// file descriptor until exec. This can happen while another test spawns the CLI.
#[cfg(unix)]
#[test]
fn inherited_writer_descriptor_is_not_a_second_writer() {
    use std::{fs::OpenOptions, thread, time::Duration};
    use tantivy::directory::INDEX_WRITER_LOCK;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("index");
    std::fs::create_dir(&dir).unwrap();
    create_legacy(&dir, true);

    for migrating in [false, true] {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(&INDEX_WRITER_LOCK.filepath))
            .unwrap();
        file.try_lock().unwrap();
        let inherited = file.try_clone().unwrap();
        drop(file);
        let child = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(inherited);
        });
        if migrating {
            assert!(LocalIndex::migrate(&dir).unwrap().migrated);
        } else {
            let old = LocalIndex::open_for_write(&dir).unwrap();
            old.add_crawled(&GUIDE, GUIDE.url).unwrap();
            old.commit().unwrap();
        }
        child.join().unwrap();
    }
    assert_eq!(LocalIndex::open(&dir).unwrap().urls().unwrap(), [GUIDE.url]);
}

#[test]
fn an_active_tantivy_writer_still_blocks_writer_open_and_migration() {
    use tantivy::directory::{Directory, INDEX_WRITER_LOCK, MmapDirectory};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("index");
    std::fs::create_dir(&dir).unwrap();
    create_legacy(&dir, true);
    let writer = MmapDirectory::open(&dir)
        .unwrap()
        .acquire_lock(&INDEX_WRITER_LOCK)
        .unwrap();
    assert!(LocalIndex::open_for_write(&dir).is_err());
    assert!(LocalIndex::migrate(&dir).is_err());
    drop(writer);
    assert!(LocalIndex::migrate(&dir).unwrap().migrated);
}
