// SPDX-License-Identifier: AGPL-3.0-or-later
//! Offline comparison with a fixed synthetic baseline. Run manually; ordinary
//! tests exercise the same code through authenticated HTTP and a mock site.
use super::*;

#[test]
#[ignore = "100k document offline timing comparison"]
fn compare_publication_strategies() {
    if std::env::var_os("XYZ_PRIVATE_BENCH").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(tmp.path())
            .env_clear()
            .env("XYZ_JOB_DIR", tmp.path())
            .env("XYZ_PRIVATE_BENCH", "1")
            .args(["compare_publication_strategies", "--ignored", "--nocapture"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stdout);
        print!("{log}");
        assert!(
            output.status.success() && log.contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    const N: usize = 100_000;
    let seed = "https://fixture.example/";
    let baseline = Path::new("baseline");
    let db = LocalIndex::open_for_write(baseline).unwrap();
    for i in 0..N {
        db.add(&Page{url:&format!("{seed}{i}"),title:&format!("API entry {i}"),
            body:&format!("Reference for method {i} and its usage in module {}. The next chapter gives examples of applying this function.",i%1000),
            lang:"en",snippet:""}).unwrap();
    }
    db.commit().unwrap();
    drop(db);
    let db = LocalIndex::open(baseline).unwrap();
    assert_eq!(db.document_count(), N as u64);
    let updates = (0..8)
        .map(|i| {
            let url = format!("{seed}{i}");
            (
                url.clone(),
                CrawledPage {
                    url,
                    title: Some(format!("API version {i}")),
                    markdown: Some(format!("updated documentation {i}")),
                    ..Default::default()
                },
                true,
            )
        })
        .collect::<Vec<_>>();
    for (name, size) in [("batch", updates.len()), ("per_page", 1)] {
        let mut theme: Theme = serde_json::from_value(
            json!({"name":name,"seeds":[seed],"keywords":["documentation"],
            "access":{},"max_pages":100,"max_depth":1,"per_host":100}),
        )
        .unwrap();
        theme.persist().unwrap();
        let base = path(name).unwrap();
        let mut id = "0".repeat(32);
        let dir = location(&base, &id);
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        let initial = db.backup(&dir).unwrap().total_bytes;
        fs::remove_file(dir.join(BACKUP_MANIFEST_FILE)).unwrap();
        save(&pointer(&base), &id).unwrap();
        let started = std::time::Instant::now();
        for chunk in updates.chunks(size) {
            id = theme.publish("", Some(&id), None, chunk).unwrap().unwrap();
        }
        let millis = started.elapsed().as_millis();
        let after = LocalIndex::open(&location(&base, &id)).unwrap();
        assert_eq!(after.document_count(), N as u64);
        assert_eq!(after.search("updated", 10).unwrap().len(), updates.len());
        println!(
            "strategy={name} documents={N} initial_bytes={initial} updates={} copies={} millis={millis}",
            updates.len(),
            updates.len() / size
        );
    }
}
