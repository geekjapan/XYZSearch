// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{
    FIELD_BYTES, Items, Json, LABEL_BYTES, Rows, SOURCES, Value, bounded, json, numbers, text,
    visibility,
};
use scraper::{ElementRef, Html, Selector};

const COLUMNS: usize = 32;
const LEVELS: usize = 8;
const MAX_SPAN: usize = 1000;

#[derive(Default)]
struct Column {
    until: usize,
    headers: Vec<String>,
    row_header: Option<String>,
}

/// Process one HTML row group at a time. Spans carry positions, not copies
/// of the data, and never cross a thead/tbody/tfoot boundary.
#[derive(Default)]
struct Grid {
    columns: [Column; COLUMNS],
    next: usize,
    in_data: bool,
}

fn span(cell: ElementRef<'_>, attr: &str, limit: usize) -> Result<usize, String> {
    let Some(raw) = cell.attr(attr) else {
        return Ok(1);
    };
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|v| *v <= limit && (*v != 0 || attr == "rowspan"))
        .ok_or_else(|| "invalid or oversized table span".into())
}

impl Grid {
    fn row(
        &mut self,
        table_index: usize,
        caption: Option<&str>,
        row: ElementRef<'_>,
        remaining: usize,
        emit: bool,
    ) -> Result<Option<Value>, String> {
        let row_index = self.next;
        self.next += 1;
        let cells = || {
            row.child_elements()
                .filter(|e| matches!(e.value().name(), "th" | "td"))
        };
        let header_row = row
            .parent()
            .and_then(ElementRef::wrap)
            .is_some_and(|p| p.value().name() == "thead")
            || cells().all(|e| {
                e.value().name() == "th" && !matches!(e.attr("scope"), Some("row" | "rowgroup"))
            });
        let visible = visibility::displayed(row);
        if visible && header_row && self.in_data {
            for col in &mut self.columns {
                col.headers.clear();
            }
        }
        if visible {
            self.in_data = !header_row;
        }
        let mut output = Vec::new();
        let mut present = false;
        let mut column = 0;
        for cell in cells() {
            let colspan = span(cell, "colspan", COLUMNS)?;
            let rowspan = span(cell, "rowspan", MAX_SPAN)?;
            let rowspan = if rowspan == 0 {
                remaining
            } else {
                rowspan.min(remaining)
            };
            while column < COLUMNS && self.columns[column].until > row_index {
                column += 1;
            }
            let Some(occupied) = self.columns.get_mut(column..column + colspan) else {
                return Err("table exceeds 32 columns".into());
            };
            if occupied.iter().any(|c| c.until > row_index) {
                return Err("overlapping cells have no unambiguous column".into());
            }
            for col in occupied.iter_mut() {
                col.until = row_index + rowspan;
                col.row_header = None;
            }
            if visible && !visibility::hidden(cell) {
                let header = cell.value().name() == "th" || header_row;
                present = true;
                if !emit && !header {
                    column += colspan;
                    continue;
                }
                let raw = bounded(
                    text(cell, false),
                    if header { LABEL_BYTES } else { FIELD_BYTES },
                )?;
                let column_header = matches!(cell.attr("scope"), Some("col" | "colgroup"))
                    || header_row && !matches!(cell.attr("scope"), Some("row" | "rowgroup"));
                if emit {
                    // A data cell spanning different columns has no single inferred
                    // header. Explicit HTML references must also never be guessed.
                    let headers = if cell.attr("headers").is_none()
                        && occupied.iter().all(|c| c.headers == occupied[0].headers)
                    {
                        occupied[0].headers.as_slice()
                    } else {
                        &[]
                    };
                    let (kind, value, unit) = numbers::typed(
                        &raw,
                        headers,
                        header
                            || cell.attr("headers").is_some()
                            || colspan > 1
                            || cell.descendent_elements().any(|el| {
                                matches!(el.value().name(), "sup" | "sub" | "del" | "s" | "strike")
                            }),
                    );
                    output.push(json!({"column":column,"rowspan":rowspan,"colspan":colspan,
                    "header":header,"headers":headers,"raw":raw,"kind":kind,"value":value,"unit":unit}));
                }
                if column_header && !raw.is_empty() {
                    for col in occupied {
                        if col.headers.len() >= LEVELS {
                            return Err("table exceeds eight header levels".into());
                        }
                        col.headers.push(raw.clone());
                    }
                } else if header && !raw.is_empty() {
                    occupied[0].row_header = Some(raw);
                }
            }
            column += colspan;
        }
        if !present {
            return Ok(None);
        }
        if !emit {
            return Ok(Some(Value::Null));
        }
        let row_headers: Vec<_> = self
            .columns
            .iter()
            .filter(|c| c.until > row_index)
            .filter_map(|c| c.row_header.as_ref())
            .collect();
        Ok(Some(
            json!({"table_index":table_index,"caption":caption,"row_index":row_index,
            "row_headers":row_headers,"cells":output}),
        ))
    }
}

pub(super) fn extract(
    doc: &Html,
    source: String,
    args: &Rows,
    index: Option<usize>,
) -> Result<Json<Items>, String> {
    let selector = Selector::parse("table").unwrap();
    let tables = doc
        .select(&selector)
        .filter(|e| visibility::displayed(*e))
        .take(SOURCES + 1)
        .enumerate()
        .filter(|(i, _)| index.is_none_or(|n| n == *i))
        .collect::<Vec<_>>();
    if tables.len() > SOURCES {
        return Err("more than 32 tables, select an index".into());
    }
    // Skipped rows still determine alignment and carried headers, but do
    // not require serialisation or a copy of each value.
    let skipped = &std::cell::Cell::new(args.offset);
    let rows = tables.into_iter().flat_map(|(i, table)| {
        let mut grid = Grid::default();
        let caption = table
            .child_elements()
            .find(|e| e.value().name() == "caption" && !visibility::hidden(*e))
            .map(|el| bounded(text(el, false), LABEL_BYTES))
            .transpose();
        table
            .child_elements()
            .filter(|e| matches!(e.value().name(), "thead" | "tbody" | "tfoot"))
            .flat_map(move |section| {
                let section_rows = section
                    .child_elements()
                    .filter(|e| e.value().name() == "tr")
                    .take(MAX_SPAN + 1)
                    .collect::<Vec<_>>();
                let len = section_rows.len();
                // Keep only handles to at most 1,001 rows. The page consumer
                // requests a maximum of 1,000 plus one for continuation.
                section_rows
                    .into_iter()
                    .enumerate()
                    .map(move |(n, row)| (n, row, len - n))
            })
            .filter_map(move |(n, row, remaining)| {
                if n == 0 {
                    for c in &mut grid.columns {
                        c.until = 0;
                        c.row_header = None;
                    }
                }
                match &caption {
                    Err(err) => Some(Err(err.clone())),
                    Ok(caption) => {
                        let left = skipped.get();
                        match grid.row(i, caption.as_deref(), row, remaining, left == 0) {
                            Ok(Some(_)) if left > 0 => {
                                skipped.set(left - 1);
                                None
                            }
                            result => result.transpose(),
                        }
                    }
                }
            })
    });
    args.try_page(source, rows)
}
