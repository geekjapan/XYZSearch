//! Immutable generations installed by tools/index_release.py. The identifier is
//! the digest of the exact manifest bytes. Files are opened only below the
//! verified generation, never by joining a path supplied by the manifest.
use super::files::{open_regular, read_bounded};
use super::{LocalIndex, schema::INDEX_META_FILE};
use crate::engine::util::hex_encode;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::Path;

const POINTERS: [&str; 2] = ["xyz-active", "xyz-previous"];

#[derive(Deserialize)]
struct Manifest {
    format_version: u32,
    documents: u64,
    files: BTreeMap<String, String>,
}

pub(super) fn managed(path: &Path) -> Result<bool, String> {
    for name in POINTERS {
        match path.join(name).symlink_metadata() {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("inspect release pointer: {e}")),
        }
    }
    Ok(false)
}

pub(super) fn sealed(path: &Path) -> bool {
    path.ends_with("index")
        && path.parent().is_some_and(|p| {
            p.join("manifest.json").is_file()
                && p.parent()
                    .is_some_and(|parent| parent.ends_with("generations"))
        })
}

pub(super) fn open(root: &Path) -> Result<LocalIndex, String> {
    for name in POINTERS {
        let Ok(bytes) = read_bounded(&root.join(name), 130) else {
            continue;
        };
        let Ok(ids) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for id in ids.lines().take(2) {
            match checked(root, id) {
                Ok(index) => return Ok(index),
                Err(error) => tracing::warn!(name, %error, "cannot use index release"),
            }
        }
    }
    Err("no valid index release".into())
}

fn checked(root: &Path, id: &str) -> Result<LocalIndex, String> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid generation id".into());
    }
    let generations = root.join("generations");
    let folder = generations.join(id);
    let index = folder.join("index");
    for dir in [&generations, &folder, &index] {
        if !dir.symlink_metadata().is_ok_and(|s| s.is_dir()) {
            return Err("missing or linked generation directory".into());
        }
    }
    let raw =
        read_bounded(&folder.join("manifest.json"), 8 * 1024 * 1024).map_err(|e| e.to_string())?;
    if hex_encode(&Sha256::digest(&raw)) != id {
        return Err("release manifest checksum mismatch".into());
    }
    let manifest: Manifest = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    if manifest.format_version != 1
        || manifest.documents == 0
        || !index.join(INDEX_META_FILE).is_file()
    {
        return Err("invalid index release".into());
    }
    let mut files = BTreeMap::new();
    collect(&index, "index", 0, &mut files).map_err(|e| e.to_string())?;
    for name in ["quality.json", "sources.json"] {
        files.insert(
            name.to_owned(),
            hash_file(&folder.join(name)).map_err(|e| e.to_string())?,
        );
    }
    if manifest.files != files {
        return Err("release files or checksums differ".into());
    }
    let quality: serde_json::Value = serde_json::from_slice(
        &read_bounded(&folder.join("quality.json"), 1024 * 1024).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if quality["passed"] != true
        || quality["measured"] != 90
        || !quality["errors"].as_object().is_some_and(|v| v.is_empty())
        || !quality["failures"].as_array().is_some_and(|v| v.is_empty())
    {
        return Err("release was not approved".into());
    }
    let mut handle = LocalIndex::open_inner(&index, false, false)?;
    if !handle.uses_v4_tokenizers() || handle.document_count() != manifest.documents {
        return Err("released index does not match the manifest".into());
    }
    handle.generation = Some(id.to_owned());
    Ok(handle)
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = open_regular(path)?;
    let mut digest = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    Ok(hex_encode(&digest.finalize()))
}

fn collect(
    path: &Path,
    prefix: &str,
    depth: usize,
    files: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| ErrorKind::InvalidData)?;
        let key = format!("{prefix}/{name}");
        if kind.is_dir() && depth < 4 {
            collect(&entry.path(), &key, depth + 1, files)?;
        } else if !kind.is_file() || files.len() >= 50_000 {
            return Err(ErrorKind::InvalidData.into());
        } else if depth != 0
            || !matches!(name.as_str(), ".tantivy-meta.lock" | ".tantivy-writer.lock")
        {
            files.insert(key, hash_file(&entry.path())?);
        }
    }
    Ok(())
}
