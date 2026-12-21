// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional views of the same bounded, access-checked HTML response.

mod charts;
mod grid;
mod numbers;

use super::{Items, Rows, default_limit};
use crate::content::{normalise, visibility};
use rmcp::{
    Json,
    schemars::{self, JsonSchema},
};
use scraper::{ElementRef, Html, Selector};
use serde::Deserialize;
use serde_json::{Value, json};

const SOURCES: usize = 32;
const FIELD_BYTES: usize = 2048;
const LABEL_BYTES: usize = 256;

#[derive(Default, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Format {
    #[default]
    Rows,
    Cells,
    Series,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct TableRequest {
    pub(super) url: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    format: Format,
    /// Zero-based table (cells) or chart (series) index. Omit to read all.
    #[serde(default)]
    index: Option<usize>,
}

impl TableRequest {
    fn rows(&self) -> Rows {
        Rows {
            url: self.url.clone(),
            offset: self.offset,
            limit: self.limit,
        }
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        self.rows().validate()?;
        if self
            .index
            .is_some_and(|i| i >= SOURCES || self.format == Format::Rows)
        {
            return Err("index requires cells or series and must be below 32".into());
        }
        Ok(())
    }

    pub(super) fn extract(&self, doc: &Html, source: String) -> Result<Json<Items>, String> {
        let args = self.rows();
        match self.format {
            Format::Rows => {
                // Keep the wire format and document order of the original reader.
                let rows = Selector::parse("table tr").unwrap();
                args.page(
                    source,
                    doc.select(&rows)
                        .filter(|r| visibility::displayed(*r))
                        .map(|row| {
                            let cells: Vec<_> = row
                                .child_elements()
                                .filter(|el| {
                                    matches!(el.value().name(), "th" | "td")
                                        && !visibility::hidden(*el)
                                })
                                .map(|el| text(el, true))
                                .collect();
                            json!(cells)
                        }),
                )
            }
            Format::Cells => grid::extract(doc, source, &args, self.index),
            Format::Series => charts::extract(doc, source, &args, self.index),
        }
    }
}

/// Headers and values use the text of this cell only. The legacy representation
/// includes nested table text. In both cases omit controls and hidden descendants.
fn text(el: ElementRef<'_>, nested: bool) -> String {
    let mut raw = String::new();
    let mut stack = visibility::children(el).rev().collect::<Vec<_>>();
    while let Some(node) = stack.pop() {
        if let Some(t) = node.value().as_text() {
            raw.push_str(t);
        } else if let Some(child) = ElementRef::wrap(node) {
            let name = child.value().name();
            if !visibility::hidden(child)
                && (nested || name != "table")
                && !matches!(
                    name,
                    "script" | "style" | "noscript" | "template" | "textarea" | "select" | "input"
                )
            {
                if !nested
                    && matches!(
                        name,
                        "br" | "p" | "div" | "li" | "sup" | "sub" | "hr" | "dt" | "dd"
                    )
                {
                    raw.push(' ');
                }
                stack.extend(visibility::children(child).rev());
            }
        }
    }
    normalise(&visibility::prose(&raw))
}

fn bounded(s: String, limit: usize) -> Result<String, String> {
    if s.len() > limit {
        return Err("table or chart field exceeds byte limit".into());
    }
    Ok(s)
}

#[cfg(test)]
mod tests;
