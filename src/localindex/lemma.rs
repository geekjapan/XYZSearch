//! Optional query-side Japanese inflection lookup with a local UTF-8 IPAdic.
use std::{
    collections::HashMap,
    io::{Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// One invocation per query. Keep input within a single pipe buffer and drain
/// output to an anonymous file, so a full output pipe cannot stall the deadline.
pub(super) fn lookup(words: &[String]) -> Option<HashMap<String, String>> {
    let binary = std::env::var_os("XYZ_MECAB_BIN")?;
    let selected: Vec<_> = words
        .iter()
        .filter(|word| word.chars().any(|ch| ('ぁ'..='ゖ').contains(&ch)))
        .map(String::as_str)
        .collect();
    let input = selected.join("\n");
    if !Path::new(&binary).is_absolute() || input.is_empty() || input.len() >= 4096 {
        return None;
    }
    let mut output = tempfile::tempfile().ok()?;
    let mut child = Command::new(binary)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(output.try_clone().ok()?)
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    let sent = child.stdin.take()?.write_all(input.as_bytes()).is_ok();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() && sent => break,
            Ok(Some(_)) => return None,
            Ok(None) if sent && start.elapsed() < Duration::from_millis(500) => {
                std::thread::sleep(Duration::from_millis(2))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    output.rewind().ok()?;
    let mut text = String::new();
    output.take(512 * 1024).read_to_string(&mut text).ok()?;
    let sentences: Vec<_> = text.split_terminator("EOS\n").collect();
    if sentences.len() != selected.len() {
        return None;
    }
    Some(
        selected
            .into_iter()
            .zip(sentences)
            .filter_map(|(word, sentence)| {
                let base = normalize(sentence)?;
                (word != base && base.chars().count() >= 2).then(|| (word.to_owned(), base))
            })
            .collect(),
    )
}

fn normalize(sentence: &str) -> Option<String> {
    let mut result = String::new();
    let mut changed = false;
    for line in sentence.lines() {
        let (surface, features) = line.split_once('\t')?;
        let mut fields = features.split(',');
        match fields.next()? {
            "動詞" | "形容詞" => {
                let lemma = fields.nth(5)?;
                if lemma == "*" {
                    return None;
                }
                result.push_str(lemma);
                changed = true;
            }
            "助動詞" if changed && matches!(surface, "た" | "ます" | "まし") => {}
            "助動詞" if changed => return None,
            _ => result.push_str(surface),
        }
    }
    changed.then_some(result)
}

#[test]
fn past_tense_uses_dictionary_form() {
    let parsed = "走っ\t動詞,自立,*,*,五段・ラ行,連用タ接続,走る,ハシッ,ハシッ\nた\t助動詞,*,*,*,特殊・タ,基本形,た,タ,タ\n";
    assert_eq!(normalize(parsed).as_deref(), Some("走る"));
    assert!(normalize("東京\t名詞,固有名詞,地域,一般,*,*,東京\n").is_none());
}
