// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated themes never open the shared writer. A normal job copies the
//! active commit once, applies the batch, verifies it, then swaps one pointer.
//! Job results already contain the text. Checkpoint only their cursor and
//! decision so interrupted jobs can resume without a second store of bodies.
use super::*;
use crate::localindex::maintenance::BACKUP_MANIFEST_FILE;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::mcp::jobs) struct Pending {
    cursor: usize,
    requested: String,
    url: String,
    insert: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep: Option<String>,
}

#[derive(Deserialize)]
struct SavedPage {
    url: String,
    requested_url: String,
    title: Option<String>,
    markdown: Option<String>,
    language: Option<String>,
    robots: Option<String>,
}

impl Pending {
    pub(in crate::mcp::jobs) fn new(
        cursor: usize,
        requested: &str,
        url: &str,
        insert: bool,
    ) -> Self {
        Self {
            cursor,
            requested: requested.to_owned(),
            url: url.to_owned(),
            insert,
            keep: None,
        }
    }

    pub(in crate::mcp::jobs) fn duplicate(
        cursor: usize,
        requested: &str,
        url: &str,
        representative: &str,
    ) -> Option<Self> {
        if requested == representative && url == representative {
            return None;
        }
        let mut change = Self::new(cursor, requested, url, false);
        if requested == representative || url == representative {
            change.keep = Some(representative.to_owned());
        }
        Some(change)
    }

    pub(in crate::mcp::jobs) fn touches(&self, requested: &str, url: &str) -> bool {
        [self.url.as_str(), self.requested.as_str()]
            .into_iter()
            .any(|target| {
                self.keep.as_deref() != Some(target) && (target == requested || target == url)
            })
    }

    fn change(&self, folder: &Path) -> Result<(String, CrawledPage, bool), String> {
        let stored: SavedPage =
            serde_json::from_reader(File::open(folder.join(self.cursor.to_string())).map_err(err)?)
                .map_err(err)?;
        if stored.url != self.url || stored.requested_url != self.requested {
            return Err("page does not match its checkpoint".into());
        }
        if let Some(keep) = &self.keep {
            // A redirect can join the first copy. Only retire its other URL.
            let target = if keep == &stored.url {
                stored.requested_url
            } else {
                stored.url
            };
            return Ok((
                target.clone(),
                CrawledPage {
                    url: target,
                    ..Default::default()
                },
                false,
            ));
        }
        let page = CrawledPage {
            url: stored.url,
            title: stored.title,
            markdown: stored.markdown,
            language: stored.language,
            robots: stored.robots,
            ..Default::default()
        };
        if self.insert && page.directives().noindex {
            return Err("cannot publish a withdrawn document".into());
        }
        Ok((stored.requested_url, page, self.insert))
    }
}

fn pointer(base: &Path) -> PathBuf {
    base.join("current.json")
}

fn active(base: &Path) -> Result<Option<String>, String> {
    let file = match File::open(pointer(base)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(err(error)),
    };
    let id: String = serde_json::from_reader(file).map_err(err)?;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid theme generation".into());
    }
    Ok(Some(id))
}

fn location(base: &Path, id: &str) -> PathBuf {
    base.join("generations").join(id)
}

impl Theme {
    pub(super) fn active(&self) -> Result<Option<String>, String> {
        active(&path(&self.name)?)
    }

    pub(super) fn index_path(&self) -> Result<Option<PathBuf>, String> {
        let base = path(&self.name)?;
        if self.isolated() {
            return Ok(active(&base)?.map(|id| location(&base, &id)));
        }
        let index = base.join("index");
        Ok(index.join("meta.json").is_file().then_some(index))
    }

    pub(super) fn find(&self, owner: &str, query: &str) -> Result<Matches, String> {
        let base = path(&self.name)?;
        let _guard = if self.isolated() {
            let file = File::open(base.join("lock")).map_err(err)?;
            file.lock_shared().map_err(err)?;
            Self::lookup(&self.name, owner)?;
            Some(file)
        } else {
            None
        };
        let Some(index) = self.index_path()? else {
            return Ok(Matches {
                generation: None,
                results: vec![],
            });
        };
        let generation = if self.isolated() {
            active(&base)?
        } else {
            None
        };
        search_index(&index, query, generation)
    }

    /// A scope change must never expose documents selected by the old scope.
    /// Detach its pointer first, restoring it if the config write fails.
    pub(super) fn save_config(&self, file: &Path, retire: bool) -> Result<(), String> {
        let base = path(&self.name)?;
        let Some(id) = (if retire { active(&base)? } else { None }) else {
            return save(file, self);
        };
        fs::remove_file(pointer(&base)).map_err(err)?;
        if let Err(error) = save(file, self) {
            save(&pointer(&base), &id)?;
            return Err(error);
        }
        let _ = fs::remove_dir_all(location(&base, &id));
        Ok(())
    }

    /// The shared operator may withdraw exact known URLs, never bring a new
    /// URL or replacement content across an isolated theme boundary.
    pub(super) fn withdraw_existing(&self, requested: &str, served: &str) -> Result<(), String> {
        let Some(current) = self.active()? else {
            return Ok(());
        };
        let index = LocalIndex::open(&location(&path(&self.name)?, &current))?;
        let mut changes = Vec::new();
        for url in BTreeSet::from([requested, served]) {
            if index.has_url(url) {
                changes.push((
                    url.to_owned(),
                    CrawledPage {
                        url: url.to_owned(),
                        ..Default::default()
                    },
                    false,
                ));
            }
        }
        drop(index);
        if !changes.is_empty() {
            self.publish("", Some(&current), None, &changes)?;
        }
        Ok(())
    }

    fn publish(
        &self,
        owner: &str,
        expected: Option<&str>,
        cancel: Option<&Path>,
        changes: &[(String, CrawledPage, bool)],
    ) -> Result<Option<String>, String> {
        let base = path(&self.name)?;
        let writer = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(base.join("publish.lock"))
            .map_err(err)?;
        writer.lock().map_err(err)?;
        self.current(owner)?;
        if active(&base)?.as_deref() != expected {
            return Err("theme generation changed; start a new crawl".into());
        }
        let generations = base.join("generations");
        fs::create_dir_all(&generations).map_err(err)?;
        let staging = tempfile::tempdir_in(&generations).map_err(err)?;
        let candidate = staging.path().join("candidate");
        if let Some(previous) = expected {
            LocalIndex::open(&location(&base, previous))?.backup(&candidate)?;
            // This copy becomes the writable candidate, not a reusable backup.
            fs::remove_file(candidate.join(BACKUP_MANIFEST_FILE)).map_err(err)?;
        }
        let db = LocalIndex::open_for_write(&candidate)?;
        let mut expected_urls = BTreeMap::new();
        for (requested, page, insert) in changes {
            if self.excludes(&page.url) || self.excludes(requested) {
                return Err("page outside theme scope".into());
            }
            write_page(&db, requested, page, *insert)?;
            expected_urls.insert(requested.as_str(), false);
            expected_urls.insert(page.url.as_str(), *insert);
        }
        db.commit()?;
        drop(db);
        let report = LocalIndex::verify_dir(&candidate)?;
        if !report.ok
            || !report.checksum_ok
            || report.schema_version != 4
            || !report.warnings.is_empty()
        {
            return Err("theme generation failed structural or checksum verification".into());
        }
        let verified = LocalIndex::open(&candidate)?;
        if expected_urls
            .iter()
            .any(|(url, expected)| verified.has_url(url) != *expected)
        {
            return Err("theme generation failed changed URL verification".into());
        }
        drop(verified);
        // Readers pin their selected generation only for the local search.
        // ACL updates are free to revoke this writer during the staging copy.
        let guard = File::options()
            .write(true)
            .open(base.join("lock"))
            .map_err(err)?;
        guard.lock().map_err(err)?;
        self.current(owner)?;
        if active(&base)?.as_deref() != expected {
            return Err("theme generation changed; start a new crawl".into());
        }
        if cancel.is_some_and(Path::exists) {
            return Ok(None);
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(err)?;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        let next = location(&base, &id);
        fs::rename(&candidate, &next).map_err(err)?;
        if let Err(error) = save(&pointer(&base), &id) {
            let _ = fs::remove_dir_all(next);
            return Err(error);
        }
        if let Some(previous) = expected {
            let _ = fs::remove_dir_all(location(&base, previous));
        }
        if self
            .record(
                changes
                    .iter()
                    .map(|(url, page, insert)| (url.as_str(), page, *insert)),
            )
            .is_err()
        {
            tracing::warn!("theme refresh history unavailable after publication");
        }
        Ok(Some(id))
    }
}

impl Checkpoint {
    pub(in crate::mcp::jobs) async fn publish_pending(
        &mut self,
        folder: &Path,
        urgent: Option<Pending>,
    ) -> Result<(), String> {
        let Some(theme) = self.theme.as_ref().filter(|t| t.isolated()).cloned() else {
            return Ok(());
        };
        let cancel = urgent.is_none().then(|| folder.join("cancel"));
        let pending = if let Some(change) = urgent {
            self.pending
                .retain(|p| !p.touches(&change.requested, &change.url));
            vec![change]
        } else {
            if self.pending.is_empty() || self.progress.status == Phase::Cancelled {
                return Ok(());
            }
            self.pending.clone()
        };
        let owner = self.owner.clone();
        let expected = self.progress.generation.clone();
        let folder = folder.to_owned();
        let regular = cancel.is_some();
        let count = pending.iter().filter(|p| p.insert).count();
        let published = tokio::task::spawn_blocking(move || {
            let changes = pending
                .iter()
                .map(|p| p.change(&folder))
                .collect::<Result<Vec<_>, String>>()?;
            theme.publish(&owner, expected.as_deref(), cancel.as_deref(), &changes)
        })
        .await
        .map_err(err)??;
        let Some(id) = published else {
            self.progress.status = Phase::Cancelled;
            if let Some(report) = self.progress.exploration.as_mut() {
                report.reason = Some("cancelled".into());
            }
            return Ok(());
        };
        if regular {
            self.pending.clear();
        }
        self.progress.indexed += count;
        self.progress.generation = Some(id);
        Ok(())
    }
}

#[cfg(test)]
#[path = "generation_bench.rs"]
mod bench;
