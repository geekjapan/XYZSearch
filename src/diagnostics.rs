//! Startup diagnostics: is this configuration able to search?
//!
//! The same answer is used by `/readyz` and by `rustxng --check-config`, so the
//! HTTP endpoint and the CLI cannot drift apart.

use serde::Serialize;

use crate::settings::{SearchMode, Settings};

/// Outcome of evaluating a configuration without contacting any provider.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Readiness {
    pub settings_schema_version: u32,
    pub ready: bool,
    /// Number of engines the registry built from the configuration.
    pub engines: usize,
    /// Whether a local index is available.
    pub local_index: bool,
    /// Content identifier of the generation actually serving queries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Why the instance cannot search. Empty when `ready` is true.
    pub reasons: Vec<String>,
    /// Configured sources that are broken, whether or not others can answer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<String>,
}

impl Readiness {
    /// Checks whether configured search sources are usable without network I/O.
    ///
    /// Local-only readiness requires a confirmed open index.
    pub fn evaluate(settings: &Settings, engines: usize, index_open: Option<bool>) -> Self {
        let configured = || {
            [
                settings.search.local_index_path.trim(),
                settings.search.wikipedia_index_path.trim(),
            ]
            .iter()
            .filter(|path| !path.is_empty())
            .any(|path| std::path::Path::new(path).join("meta.json").is_file())
        };
        let local_only = settings.search.mode == Some(SearchMode::LocalOnly);
        let local_index = index_open.unwrap_or_else(|| !local_only && configured());
        let ready = local_index || (!local_only && engines > 0);
        let reasons = if ready {
            Vec::new()
        } else if local_only {
            vec!["no local index is available".to_string()]
        } else {
            vec![
                "no search engine is enabled".to_string(),
                "no local index is available".to_string(),
            ]
        };
        Self {
            settings_schema_version: settings.settings_schema_version,
            ready,
            engines,
            local_index,
            generation: None,
            reasons,
            degraded: Vec::new(),
        }
    }

    /// Records configured indexes that exist on disk but did not open.
    ///
    /// A path nothing was built at is not a fault: the defaults name both.
    pub fn with_index_state(
        mut self,
        settings: &Settings,
        local_open: bool,
        wikipedia_open: bool,
    ) -> Self {
        for (name, path, open) in [
            ("local", &settings.search.local_index_path, local_open),
            (
                "wikipedia",
                &settings.search.wikipedia_index_path,
                wikipedia_open,
            ),
        ] {
            let path = path.trim();
            if !open && !path.is_empty() && std::path::Path::new(path).exists() {
                // `/readyz` is public, so the path itself stays out.
                self.degraded
                    .push(format!("the {name} index could not be opened"));
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_engine_or_an_index_is_enough() {
        let mut settings = Settings::defaults();
        settings.search.local_index_path = String::new();
        settings.search.wikipedia_index_path = String::new();
        assert_eq!(
            Readiness::evaluate(&settings, 1, None),
            Readiness {
                settings_schema_version: 1,
                ready: true,
                engines: 1,
                local_index: false,
                generation: None,
                reasons: Vec::new(),
                degraded: Vec::new()
            }
        );
        let empty = Readiness::evaluate(&settings, 0, None);
        assert!(!empty.ready);
        assert_eq!(empty.reasons.len(), 2);
    }

    #[test]
    fn only_an_existing_unopened_index_is_degraded() {
        let directory = tempfile::tempdir().unwrap();
        let mut settings = Settings::defaults();
        settings.search.local_index_path = directory.path().display().to_string();
        settings.search.wikipedia_index_path =
            directory.path().join("absent").display().to_string();
        let evaluate = |open| {
            Readiness::evaluate(&settings, 1, Some(open)).with_index_state(&settings, open, false)
        };
        assert_eq!(
            evaluate(false).degraded,
            ["the local index could not be opened"]
        );
        assert!(evaluate(false).ready, "an engine still answers");
        assert!(evaluate(true).degraded.is_empty());
    }

    #[test]
    fn local_only_requires_a_confirmed_open_index() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("meta.json"), "{}").unwrap();
        let mut settings = Settings::defaults();
        settings.search.local_index_path = directory.path().display().to_string();
        settings.search.mode = Some(SearchMode::LocalOnly);
        for index_open in [None, Some(false)] {
            let readiness = Readiness::evaluate(&settings, 2, index_open);
            assert!(!readiness.ready);
            assert!(!readiness.local_index);
            assert_eq!(readiness.reasons, ["no local index is available"]);
        }
        assert!(Readiness::evaluate(&settings, 0, Some(true)).ready);
    }
}
