// SPDX-License-Identifier: AGPL-3.0-or-later
//! Only typed numeric features cross the storage boundary. Never persist a page,
//! request URL, field selector, raw attribute, or worker result.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Save,
    Apply,
    Delete,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    pub action: Action,
    id: String,
    version: u32,
    /// Allowed on save only. Defaults to 1 day, maximum 30 days.
    ttl_seconds: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Report {
    pub action: Action,
    pub expires_at_ms: Option<i64>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct RowShape {
    id: u64,
    tag: u64,
    // Tag, parent, neighbors, class, itemprop, child tags, product, value category.
    // Entries follow the lexical order of the request's field names.
    fields: Vec<Option<[u64; 9]>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    expires_at_ms: i64,
    signature: [u8; 32],
    rows: Vec<RowShape>,
}

#[derive(Clone)]
pub(super) struct Store {
    file: PathBuf,
    signature: [u8; 32],
    fields: usize,
}

const UNKNOWN: &str = "Unknown or expired row rule";
const IO_ERROR: &str = "Cannot access the row rule store";

impl Rule {
    pub fn validate(&self, server: &McpServer) -> Result<(), String> {
        if !server.trusted_session {
            return Err("Row rules require an identified account".into());
        }
        if self.action != Action::Apply && !server.allow_index {
            return Err("Row rule writes require explicit index permission".into());
        }
        if self.version == 0
            || !(1..=64).contains(&self.id.len())
            || !self
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            || self
                .ttl_seconds
                .is_some_and(|ttl| self.action != Action::Save || !(1..=2_592_000).contains(&ttl))
        {
            return Err("Expected a row rule ID, positive version and a save-only TTL of 1 to 2592000 seconds".into());
        }
        Ok(())
    }

    pub fn store(&self, owner: &str, source: &str, request: &RowRequest) -> Result<Store, String> {
        let origin = crate::content::source_url(source)
            .ok_or("Invalid rule origin")?
            .origin()
            .ascii_serialization();
        let root = rules_root();
        let key = Sha256::digest(
            json!([owner, origin, self.id, self.version])
                .to_string()
                .as_bytes(),
        );
        let signature = Sha256::digest(
            json!([
                request.syntax,
                request.selector,
                request.fields,
                request.attributes,
                request.schema
            ])
            .to_string()
            .as_bytes(),
        )
        .into();
        Ok(Store {
            file: root.join(format!("{}.json", crate::engine::util::hex_encode(&key))),
            signature,
            fields: request.fields.len(),
        })
    }

    pub fn lifetime(&self) -> Duration {
        Duration::from_secs(u64::from(self.ttl_seconds.unwrap_or(86400)))
    }
}

fn read(path: &Path) -> Result<Option<Stored>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(IO_ERROR.into()),
    };
    if file.metadata().map_err(|_| IO_ERROR)?.len() > 120_000 {
        return Err(IO_ERROR.into());
    }
    serde_json::from_reader(BufReader::new(file))
        .map(Some)
        .map_err(|_| IO_ERROR.into())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn rules_root() -> PathBuf {
    PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap_or_else(|| ".xyz-jobs".into()))
        .join("row-rules")
}

fn lock(file: &Path) -> Result<File, String> {
    let root = file.parent().ok_or(IO_ERROR)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".lock"))
        .map_err(|_| IO_ERROR)?;
    lock.lock().map_err(|_| IO_ERROR)?;
    Ok(lock)
}

impl Store {
    fn valid_rows(&self, rows: &[RowShape]) -> bool {
        (1..=50).contains(&rows.len())
            && rows.iter().all(|r| r.fields.len() == self.fields)
            && rows.iter().any(|r| r.fields.iter().any(Option::is_some))
    }

    pub fn load(&self) -> Result<(Vec<RowShape>, i64), String> {
        let data = read(&self.file)?.ok_or(UNKNOWN)?;
        if data.expires_at_ms <= now() {
            self.erase(true)?;
            return Err(UNKNOWN.into());
        }
        if data.signature != self.signature || !self.valid_rows(&data.rows) {
            return Err(UNKNOWN.into());
        }
        Ok((data.rows, data.expires_at_ms))
    }

    fn write(&self, rows: Vec<RowShape>, ttl: Duration) -> Result<i64, String> {
        if !self.valid_rows(&rows) {
            return Err("No eligible structural features to save".into());
        }
        let root = self.file.parent().ok_or(IO_ERROR)?;
        fs::create_dir_all(root).map_err(|_| IO_ERROR)?;
        let _guard = lock(&self.file)?;
        if let Some(existing) = read(&self.file)?
            && existing.expires_at_ms > now()
        {
            if existing.signature == self.signature && existing.rows == rows {
                return Ok(existing.expires_at_ms);
            }
            return Err(
                "Row rule version already exists. Select a new version or delete the old version."
                    .into(),
            );
        }
        let expires_at_ms = now() + ttl.as_millis() as i64;
        let data = Stored {
            expires_at_ms,
            signature: self.signature,
            rows,
        };
        let bytes = serde_json::to_vec(&data).map_err(|_| IO_ERROR)?;
        if bytes.len() > 120_000 {
            return Err("Row rule too large".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(root).map_err(|_| IO_ERROR)?;
        std::io::Write::write_all(&mut tmp, &bytes).map_err(|_| IO_ERROR)?;
        tmp.persist(&self.file).map_err(|_| IO_ERROR)?;
        Ok(expires_at_ms)
    }

    pub async fn save(self, rows: Vec<RowShape>, ttl: Duration) -> Result<i64, String> {
        off_thread(move || self.write(rows, ttl)).await
    }

    pub fn erase(&self, expired_only: bool) -> Result<(), String> {
        erase_record(&self.file, expired_only)
    }
}

fn erase_record(file: &Path, expired_only: bool) -> Result<(), String> {
    if !file.try_exists().map_err(|_| IO_ERROR)? {
        return Ok(());
    }
    let _guard = lock(file)?;
    if expired_only && read(file)?.is_none_or(|record| record.expires_at_ms > now()) {
        return Ok(());
    }
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(IO_ERROR.into()),
    }
}

// Sweep the store once per service, including records left over after a
// restart. Load still checks the deadline synchronously. The locked recheck
// protects any replacement written after the directory entry was inspected.
fn reap_expired(root: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(IO_ERROR.into()),
    };
    for entry in entries {
        let entry = entry.map_err(|_| IO_ERROR)?;
        if !entry.file_type().is_ok_and(|ty| ty.is_file()) {
            continue;
        }
        let path = entry.path();
        let managed = path
            .file_name()
            .and_then(|v| v.to_str())
            .and_then(|s| s.strip_suffix(".json"))
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()));
        if managed
            && read(&path)
                .is_ok_and(|stored| stored.is_some_and(|item| item.expires_at_ms <= now()))
        {
            erase_record(&path, true)?;
        }
    }
    Ok(())
}

/// Start one bounded maintenance loop for the managed rule directory.
pub fn schedule_rule_cleanup() {
    let root = rules_root();
    if std::env::var("XYZ_ALLOW_INDEX").as_deref() != Ok("1") && !root.is_dir() {
        return;
    }
    tokio::spawn(async move {
        loop {
            let directory = root.clone();
            if off_thread(move || reap_expired(&directory)).await.is_err() {
                tracing::warn!("could not expire stored row rules");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> RowRequest {
        serde_json::from_value(json!({
            "url":"https://store.example/items", "syntax":"css", "selector":"article",
            "fields":{"price":"span"},"schema":{},
            "rule":{"id":"catalog","action":"save","version":1}
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn only_identified_accounts_can_use_rules_and_only_writers_can_mutate_them() {
        let mut settings = crate::settings::Settings::defaults();
        settings.engines.clear();
        settings.mcp.auth_token.clear();
        let searcher = Arc::new(Searcher::new(settings).unwrap());
        let mut anonymous = McpServer::http_session(searcher.clone(), None).unwrap();
        anonymous.allow_index = true;
        let mut user = McpServer::new(searcher).unwrap();
        let mut rule = request().rule.unwrap();
        for action in [Action::Save, Action::Delete, Action::Apply] {
            rule.action = action;
            assert!(rule.validate(&anonymous).is_err());
            user.allow_index = false;
            assert_eq!(
                rule.validate(&user).is_ok(),
                matches!(action, Action::Apply)
            );
            user.allow_index = true;
            assert!(rule.validate(&user).is_ok());
        }
        rule.ttl_seconds = Some(60);
        assert!(rule.validate(&user).is_err());
        rule.action = Action::Save;
        for ttl in [0, 2_592_001] {
            rule.ttl_seconds = Some(ttl);
            assert!(rule.validate(&user).is_err());
        }
    }

    #[test]
    fn rule_keys_use_the_final_origin_and_selector_changes_invalidate_templates() {
        let mut args = request();
        let rule = args.rule.take().unwrap();
        let store = rule.store("one", &args.url, &args).unwrap();
        let same = rule
            .store("one", "https://store.example:443/page", &args)
            .unwrap();
        assert_eq!(store.file, same.file);
        for (owner, url) in [
            ("two", "https://store.example/items"),
            ("one", "http://store.example/items"),
            ("one", "https://store.example:8443/items"),
        ] {
            assert_ne!(store.file, rule.store(owner, url, &args).unwrap().file);
        }
        args.selector = "section".into();
        assert_ne!(
            store.signature,
            rule.store("one", &args.url, &args).unwrap().signature
        );
        for url in [
            "file:///tmp/file",
            "http://127.0.0.1/",
            "https://user:pass@store.example/",
        ] {
            assert!(rule.store("one", url, &args).is_err());
        }
    }

    #[test]
    fn sweep_rechecks_expiry_after_restart_without_touching_unmanaged_files() {
        let dir = tempfile::tempdir().unwrap();
        let inactive = Store {
            file: dir.path().join(format!("{}.json", "a".repeat(64))),
            fields: 1,
            signature: [0; 32],
        };
        let active = Store {
            file: dir.path().join(format!("{}.json", "b".repeat(64))),
            ..inactive.clone()
        };
        let rows = || {
            vec![RowShape {
                id: 42,
                tag: 21,
                fields: vec![Some([1; 9])],
            }]
        };
        inactive.write(rows(), Duration::ZERO).unwrap();
        active.write(rows(), Duration::from_secs(30)).unwrap();
        let other = dir.path().join("other.json");
        fs::copy(&inactive.file, &other).unwrap();
        reap_expired(dir.path()).unwrap();
        assert!(!inactive.file.exists());
        assert!(active.load().is_ok());
        assert!(other.exists());
    }

    #[test]
    fn replays_preserve_expiry_and_old_timers_cannot_erase_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            file: dir.path().join("record.json"),
            fields: 1,
            signature: [0; 32],
        };
        let rows = || {
            vec![RowShape {
                id: 42,
                tag: 21,
                fields: vec![Some([1; 9])],
            }]
        };
        assert!(store.load().is_err());
        assert!(!store.file.exists());
        store.write(rows(), Duration::ZERO).unwrap();
        assert!(store.load().is_err());
        assert!(!store.file.exists());
        let expiry = store.write(rows(), Duration::from_secs(60)).unwrap();
        assert_eq!(
            expiry,
            store.write(rows(), Duration::from_secs(3600)).unwrap()
        );
        let mut incompatible = store.clone();
        incompatible.signature = [1; 32];
        assert!(incompatible.load().is_err());
        assert!(incompatible.write(rows(), Duration::from_secs(60)).is_err());
        store.erase(true).unwrap();
        assert!(store.load().is_ok());
        store.erase(false).unwrap();
        store.erase(false).unwrap();
        assert!(!store.file.exists());
    }
}
