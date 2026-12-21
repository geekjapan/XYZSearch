// SPDX-License-Identifier: AGPL-3.0-or-later
//! Structured values only. No JS, scales, pixel coordinates or linked datasets.
use super::{
    ElementRef, Html, Items, Json, LABEL_BYTES, Rows, SOURCES, Selector, Value, bounded, json,
    numbers, text, visibility,
};
use crate::mcp::media::ROW_CAP;

const JSON_LIMIT: usize = 128 * 1024;

#[derive(Clone, Copy)]
enum Kind {
    Svg,
    Image,
    Vega,
}

fn identify(el: ElementRef<'_>) -> Option<Kind> {
    match el.value().name() {
        "svg" if el.attr("role") == Some("img") || el.attr("data-chart").is_some() => {
            Some(Kind::Svg)
        }
        "figure"
            if el
                .child_elements()
                .any(|c| c.value().name() == "img" && !visibility::hidden(c)) =>
        {
            Some(Kind::Image)
        }
        "script"
            if el.attr("src").is_none()
                && matches!(
                    el.attr("type"),
                    Some("application/vnd.vegalite.v5+json" | "application/vnd.vegalite.v6+json")
                ) =>
        {
            Some(Kind::Vega)
        }
        _ => None,
    }
}

fn label(s: Option<&str>) -> Result<Option<&str>, String> {
    let s = s.map(str::trim).filter(|s| !s.is_empty());
    if s.is_some_and(|s| s.len() > LABEL_BYTES) {
        return Err("chart label exceeds 256 bytes".into());
    }
    Ok(s)
}

fn caption(el: ElementRef<'_>) -> Result<Option<String>, String> {
    let title = el
        .child_elements()
        .find(|c| matches!(c.value().name(), "title" | "figcaption") && !visibility::hidden(*c))
        .map(|c| text(c, false))
        .or_else(|| el.attr("aria-label").map(String::from));
    title.map(|s| bounded(s, LABEL_BYTES)).transpose()
}

fn svg(el: ElementRef<'_>, location: &str) -> Result<Vec<Value>, String> {
    let selector = Selector::parse("[data-value]").unwrap();
    let title = caption(el)?;
    let mut data = Vec::new();
    for (n, point) in el.select(&selector).enumerate().take(ROW_CAP + 1) {
        if !visibility::displayed(point)
            || point
                .ancestors()
                .filter_map(ElementRef::wrap)
                .find(|e| e.value().name() == "svg")
                != Some(el)
            || !matches!(
                point.value().name(),
                "circle" | "rect" | "path" | "line" | "ellipse" | "g" | "text" | "polygon"
            )
        {
            continue;
        }
        let field = |name: &str| {
            let ancestors = point
                .ancestors()
                .filter_map(ElementRef::wrap)
                .take_while(|c| *c != el);
            label(
                std::iter::once(point)
                    .chain(ancestors)
                    .chain([el])
                    .find_map(|e| e.attr(name)),
            )
        };
        let Some(raw) = label(point.attr("data-value"))? else {
            continue;
        };
        let Some(value) = numbers::decimal(raw, false) else {
            continue;
        };
        let Some(series) = field("data-series")? else {
            continue;
        };
        let Some(x) = label(point.attr("data-label"))? else {
            continue;
        };
        let y = field("data-y-axis")?;
        data.push(
            json!({"title":title,"series":series,"legend":field("data-legend")?,
          "x_axis":field("data-x-axis")?,"y_axis":y,"x":x,"raw":raw,"value":value,
          "unit":field("data-unit")?.or_else(||y.and_then(numbers::unit)),
          "location":format!("{location}/point[{n}]/@data-value")}),
        );
    }
    if data.is_empty() {
        data.push(json!({"title":title,"value":null,"location":location}));
    }
    Ok(data)
}

// Decode only a single untampered group of inline data with direct field
// encodings. An aggregation, transform, URL or layer would break the link
// from the reported value to the plotted observation.
fn vega(el: ElementRef<'_>, location: &str) -> Result<Vec<Value>, String> {
    let raw = el.text().collect::<String>();
    if raw.len() > JSON_LIMIT {
        return Err("Vega-Lite data exceeds 128 KiB".into());
    }
    let Ok(spec) = serde_json::from_str::<Value>(&raw) else {
        return Ok(vec![]);
    };
    let enc = &spec["encoding"];
    let y = &enc["y"];
    let color = &enc["color"];
    let simple = |s: &Value, allowed: &[&str]| {
        s.as_object()
            .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
    };
    if !simple(
        &spec,
        &[
            "$schema",
            "title",
            "description",
            "mark",
            "data",
            "encoding",
            "width",
            "height",
        ],
    ) || !matches!(
        spec["mark"].as_str(),
        Some("bar" | "line" | "point" | "circle" | "area" | "tick")
    ) || !simple(&spec["data"], &["values"])
        || !simple(enc, &["x", "y", "color"])
        || !simple(&enc["x"], &["field", "type", "title"])
        || !simple(y, &["field", "type", "title"])
        || y["type"] != "quantitative"
        || !color.is_null()
            && (!simple(color, &["field", "type", "legend", "title"]) || color["type"] != "nominal")
    {
        return Ok(vec![]);
    }
    let (Some(rows), Some(x_field), Some(y_field)) = (
        spec["data"]["values"].as_array(),
        label(enc["x"]["field"].as_str())?,
        label(y["field"].as_str())?,
    ) else {
        return Ok(vec![]);
    };
    let group = label(color["field"].as_str())?;
    if !color.is_null() && group.is_none() {
        return Ok(vec![]);
    }
    if [Some(x_field), Some(y_field), group]
        .into_iter()
        .flatten()
        .any(|k| k.contains(['.', '[', ']', '\\']))
    {
        return Ok(vec![]);
    }
    let y_axis = label(y["title"].as_str())?.unwrap_or(y_field);
    let x_axis = label(enc["x"]["title"].as_str())?.unwrap_or(x_field);
    let legend = label(color["legend"]["title"].as_str())?.or(label(color["title"].as_str())?);
    let title = label(spec["title"].as_str())?;
    let key = y_field.replace('~', "~0").replace('/', "~1");
    let mut data = Vec::new();
    for (n, row) in rows.iter().enumerate().take(ROW_CAP + 1) {
        let raw = &row[y_field];
        let Some(value) = raw
            .as_f64()
            .filter(|n| n.is_finite() && n.abs() <= 9_007_199_254_740_991.0)
        else {
            continue;
        };
        let series = if let Some(field) = group {
            let Some(name) = label(row[field].as_str())? else {
                continue;
            };
            name
        } else {
            y_field
        };
        let x = &row[x_field];
        if !x.is_number() && label(x.as_str())?.is_none() {
            continue;
        }
        data.push(
            json!({"title":title,"series":series,"legend":legend,"x_axis":x_axis,
            "y_axis":y_axis,"unit":numbers::unit(y_axis),"x":x,"value":value,"raw":raw,
            "location":format!("{location}#/data/values/{n}/{key}")}),
        );
    }
    Ok(data)
}

pub(super) fn extract(
    doc: &Html,
    source: String,
    args: &Rows,
    index: Option<usize>,
) -> Result<Json<Items>, String> {
    let selector = Selector::parse("svg, figure, script[type]").unwrap();
    let mut ordinals = [0; 3];
    let charts = doc
        .select(&selector)
        .filter_map(|el| {
            let kind = identify(el)?;
            if !visibility::displayed(el) {
                return None;
            }
            let order = &mut ordinals[kind as usize];
            *order += 1;
            Some((el, kind, *order - 1))
        })
        .take(SOURCES + 1)
        .enumerate()
        .filter(|(i, _)| index.is_none_or(|n| n == *i))
        .collect::<Vec<_>>();
    if charts.len() > SOURCES {
        return Err("more than 32 charts, select an index".into());
    }
    let mut records = Vec::new();
    for (i, (el, kind, n)) in charts {
        let name = match kind {
            Kind::Image => "image",
            Kind::Svg => "svg",
            Kind::Vega => "vega_lite",
        };
        let location = format!("{name}[{n}]");
        let points = match kind {
            Kind::Svg => svg(el, &location)?,
            Kind::Image => vec![json!({"title":caption(el)?,"location":location,"value":null})],
            Kind::Vega => vega(el, &location)?,
        };
        for mut point in points {
            point["chart_index"] = json!(i);
            point["kind"] = json!(name);
            records.push(point);
            if records.len() > args.limit + args.offset || records.len() > ROW_CAP {
                break;
            }
        }
        if records.len() > args.limit + args.offset || records.len() > ROW_CAP {
            break;
        }
    }
    args.page(source, records.into_iter())
}
