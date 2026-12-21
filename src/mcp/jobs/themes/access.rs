// SPDX-License-Identifier: AGPL-3.0-or-later
//! Named agents may manage only an explicitly isolated theme. A theme grant
//! never grants a tool, direct fetch permission, or index-write permission.
use super::*;
use url::Url;

const DENIED: &str = "theme unavailable or access denied";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Access {
    #[serde(default)]
    readers: Vec<String>,
    #[serde(default)]
    managers: Vec<String>,
    #[serde(default)]
    origins: Vec<String>,
}

/// Only an omitted field means a legacy shared theme. Malformed access
/// configuration, including explicit null, must never silently opt into sharing.
pub(super) fn provided<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Access>, D::Error> {
    Access::deserialize(de).map(Some)
}

impl Access {
    pub(super) fn validate(&mut self) -> Result<(), String> {
        if self.readers.len() + self.managers.len() > 128
            || self.origins.len() > 64
            || self.readers.iter().chain(&self.managers).any(|name| {
                name.is_empty()
                    || name.len() > 128
                    || !name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
        {
            return Err("invalid theme access list".into());
        }
        for raw in &mut self.origins {
            let url = Url::parse(raw).map_err(|_| "invalid theme origin")?;
            if !valid_url(raw)
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err("expected a public origin without path, query or fragment".into());
            }
            *raw = url.origin().ascii_serialization();
        }
        Ok(())
    }
}

impl Theme {
    pub(in crate::mcp::jobs) fn isolated(&self) -> bool {
        self.access.is_some()
    }

    pub(in crate::mcp::jobs) fn allowed_origin(&self, raw: &str) -> bool {
        let Some(access) = &self.access else {
            return true;
        };
        let Ok(url) = Url::parse(raw) else {
            return false;
        };
        if crate::network::url_has_credentials(&url) {
            return false;
        }
        self.seeds
            .iter()
            .any(|seed| Url::parse(seed).is_ok_and(|s| crate::crawl::same_origin(&url, &s)))
            || access.origins.contains(&url.origin().ascii_serialization())
    }

    fn manages(&self, owner: &str) -> bool {
        owner.is_empty()
            || self
                .access
                .as_ref()
                .is_some_and(|a| a.managers.iter().any(|s| s == owner))
    }

    pub(in crate::mcp::jobs) fn current(&self, owner: &str) -> Result<(), String> {
        let latest = read(&self.name).map_err(|_| DENIED)?;
        if !latest.manages(owner)
            || serde_json::to_vec(&latest).map_err(err)? != serde_json::to_vec(self).map_err(err)?
        {
            return Err("theme permissions or configuration changed; start a new crawl".into());
        }
        Ok(())
    }

    pub(in crate::mcp::jobs) fn check_reader(&self, server: &McpServer) -> Result<(), String> {
        if !server.trusted_session
            || (!self.isolated() && !server.owner.is_empty())
            || Self::lookup(&self.name, &server.owner)?.revision != self.revision
        {
            return Err(DENIED.into());
        }
        Ok(())
    }

    pub(in crate::mcp::jobs) fn manager(&self, server: &McpServer) -> Result<(), String> {
        if !server.trusted_session
            || !server.direct
            || !server.allow_index
            || !self.manages(&server.owner)
            || (!server.owner.is_empty() && !server.tool_router.has_route("crawl_theme"))
        {
            return Err(DENIED.into());
        }
        self.current(&server.owner)
    }

    pub(in crate::mcp::jobs) fn lookup(name: &str, owner: &str) -> Result<Self, String> {
        let theme = read(name).map_err(|_| DENIED)?;
        if !theme.manages(owner)
            && theme
                .access
                .as_ref()
                .is_some_and(|a| !a.readers.iter().any(|s| s == owner))
        {
            return Err(DENIED.into());
        }
        Ok(theme)
    }

    pub(in crate::mcp::jobs) fn resume_guard(
        &self,
        server: &McpServer,
        id: &str,
    ) -> Result<File, String> {
        let base = path(&self.name)?;
        let guard = lock(&base)?;
        self.manager(server)?;
        if fs::read_to_string(base.join("latest")).ok().as_deref() != Some(id) {
            return Err("theme job superseded by a newer crawl".into());
        }
        Ok(guard)
    }

    pub(super) fn selected(&self, urls: Vec<String>) -> Result<Vec<String>, String> {
        if urls.is_empty() {
            return Ok(self.seeds.clone());
        }
        if !self.isolated() || urls.len() > self.max_pages {
            return Err("selection requires an isolated theme and must fit its page budget".into());
        }
        let mut seen = BTreeSet::new();
        let mut selected = Vec::new();
        for raw in urls {
            if !valid_url(&raw)
                || Url::parse(&raw).is_ok_and(|u| crate::network::url_has_credentials(&u))
            {
                return Err("invalid selection".into());
            }
            let url = crate::crawl::normalize_url(&raw).ok_or("invalid selection")?;
            if seen.contains(&url) {
                continue;
            }
            if !self.admit(&url, &seen) {
                return Err("selection exceeds theme scope or host budget".into());
            }
            seen.insert(url.clone());
            selected.push(url);
        }
        Ok(selected)
    }

    pub(super) fn persist(&mut self) -> Result<(), String> {
        self.validate()?;
        let base = path(&self.name)?;
        fs::create_dir_all(&base).map_err(err)?;
        let guard = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(base.join("lock"))
            .map_err(err)?;
        guard.lock().map_err(err)?;
        let file = base.join("theme.json");
        let mut retire = false;
        if file.try_exists().map_err(err)? {
            let old = read(&self.name)?;
            if old.isolated() != self.isolated() {
                return Err(
                    "use a new theme name to change between shared and isolated storage".into(),
                );
            }
            self.revision = old.revision.clone();
            if serde_json::to_vec(&old).map_err(err)? == serde_json::to_vec(self).map_err(err)? {
                return Ok(());
            }
            if let (Some(before), Some(after)) = (&old.access, &self.access)
                && (old.seeds != self.seeds
                    || old.keywords != self.keywords
                    || old.exclude != self.exclude
                    || old.restrict_css != self.restrict_css
                    || before.origins != after.origins)
            {
                retire = true;
            }
        }
        if self.isolated() {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(err)?;
            self.revision = Some(format!("{:032x}", u128::from_be_bytes(bytes)));
        } else {
            self.revision = None;
        }
        self.save_config(&file, retire)
    }
}
