// SPDX-License-Identifier: AGPL-3.0-or-later
//! The browser owns the element handles. Only bounded public descriptors cross
//! the session boundary.
use super::*;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::mcp) struct Options {
    /// A single CSS root, default body.
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    /// Depth from the root. Defaults to 8.
    #[schemars(range(min = 1, max = 16))]
    #[serde(skip_serializing_if = "Option::is_none")]
    max_depth: Option<usize>,
    /// Defaults to 40.
    #[schemars(range(min = 1, max = 80))]
    #[serde(skip_serializing_if = "Option::is_none")]
    max_items: Option<usize>,
    /// Total Unicode characters across names.
    #[schemars(range(min = 1, max = 4096))]
    #[serde(skip_serializing_if = "Option::is_none")]
    max_chars: Option<usize>,
    /// Return changes since the last matching snapshot, or a new full snapshot.
    #[serde(default)]
    diff: bool,
}

impl Options {
    pub(super) fn check(&self) -> Result<(), String> {
        if self.scope.as_ref().is_some_and(|s| !valid_css(s))
            || !(1..=16).contains(&self.max_depth.unwrap_or(8))
            || !(1..=80).contains(&self.max_items.unwrap_or(40))
            || !(1..=4096).contains(&self.max_chars.unwrap_or(4096))
        {
            return Err("invalid accessibility scope or limits".into());
        }
        Ok(())
    }
}

fn valid_ref(value: &str) -> bool {
    value.len() == 24
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_name(role: &str, name: &str) -> bool {
    !role.is_empty()
        && role.len() <= 32
        && role.bytes().all(|b| b.is_ascii_lowercase())
        && !name.trim().is_empty()
        && name.chars().count() <= 160
}

/// Identify one previously observed control by reference or exact role and name.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(in crate::mcp) enum Target {
    Reference { r#ref: String },
    Named { role: String, name: String },
}

impl Target {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Reference { r#ref } => valid_ref(r#ref),
            Self::Named { role, name } => valid_name(role, name),
        }
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct State {
    #[serde(skip_serializing_if = "Option::is_none")]
    checked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mixed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expanded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pressed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    r#ref: String,
    role: String,
    name: String,
    state: State,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum View {
    Full {
        items: Vec<Item>,
        truncated: bool,
    },
    Diff {
        added: Vec<Item>,
        removed: Vec<String>,
        changed: Vec<Item>,
        truncated: bool,
    },
}

impl View {
    pub(super) fn fits(&self, options: &Options) -> bool {
        let max = options.max_items.unwrap_or(40);
        let mut chars = options.max_chars.unwrap_or(4096);
        let mut known = std::collections::HashSet::new();
        let (first, second): (&[Item], &[Item]) = match self {
            Self::Full { items, .. } => (items, &[]),
            Self::Diff {
                added,
                removed,
                changed,
                ..
            } => {
                if !options.diff
                    || removed.len() > max
                    || !removed.iter().all(|id| valid_ref(id) && known.insert(id))
                {
                    return false;
                }
                (added, changed)
            }
        };
        first.len() + second.len() <= max
            && first.iter().chain(second).all(|item| {
                let Some(left) = chars.checked_sub(item.name.chars().count()) else {
                    return false;
                };
                chars = left;
                valid_ref(&item.r#ref)
                    && known.insert(&item.r#ref)
                    && valid_name(&item.role, &item.name)
            })
    }
}
