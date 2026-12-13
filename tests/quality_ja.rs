use rustxng::localindex::{LocalIndex, Page};

#[test]
fn bilingual_first_results() {
    let dir = tempfile::tempdir().unwrap();
    let writer = LocalIndex::open_for_write(dir.path()).unwrap();
    for (key, title, lang) in [
        ("weather", "東京 天気予報", "ja"),
        ("climate", "大阪 天気予報", "ja"),
        ("tokyo", "東京の歴史", "ja"),
        ("history", "京都 歴史資料", "ja"),
        ("temples", "京都の寺院", "ja"),
        ("journey", "神戸 大阪 鉄道", "ja"),
        ("trains", "神戸から姫路", "ja"),
        ("ownership", "Rust 所有権 借用", "ja"),
        ("wheels", "Rust wheels and bearings", "en"),
        ("memory", "Rust memory safety", "en"),
        ("forecast", "Tokyo weather forecast", "en"),
        ("capital", "Tokyo city history", "en"),
    ] {
        writer
            .add(&Page {
                url: &format!("https://example.org/{key}"),
                title,
                body: "",
                lang,
                snippet: "",
            })
            .unwrap();
    }
    writer.commit().unwrap();
    drop(writer);
    let index = LocalIndex::open(dir.path()).unwrap();
    let mut misses = Vec::new();
    for (query, key) in [
        ("東京の天気", "weather"),
        ("京都の歴史", "history"),
        ("神戸から大阪", "journey"),
        ("Rust 所有権と借用", "ownership"),
        ("Rust memory", "memory"),
        ("Tokyo weather", "forecast"),
        ("Tokyo history", "capital"),
        ("Rust wheels", "wheels"),
    ] {
        let hits = index.search(query, 10).unwrap();
        let first = hits.first().map(|hit| hit.url.as_str());
        if first != Some(&format!("https://example.org/{key}")) {
            misses.push(format!("{query}: expected {key}, got {first:?}"));
        }
    }
    assert!(misses.is_empty(), "{misses:#?}");
}
