// SPDX-License-Identifier: AGPL-3.0-or-later
use chrono::NaiveDate;
use serde_json::Value;

// Treat a parenthetical suffix as a unit only for known units. In particular a
// year, country or a footnote in parentheses does not establish a unit.
const UNITS: &[&str] = &[
    "円",
    "千円",
    "万円",
    "百万円",
    "億円",
    "人",
    "万人",
    "千人",
    "件",
    "台",
    "ドル",
    "米ドル",
    "%",
    "％",
    "USD",
    "EUR",
    "JPY",
    "people",
    "persons",
    "kg",
    "g",
    "km",
    "m",
    "ms",
    "s",
    "kWh",
    "MWh",
    "t",
    "°C",
];
pub(super) fn unit(label: &str) -> Option<&str> {
    let label = label.trim();
    for (a, b) in [('(', ')'), ('（', '）'), ('[', ']')] {
        if let Some((_, s)) = label.strip_suffix(b).and_then(|s| s.rsplit_once(a)) {
            let s = s.trim();
            return UNITS.contains(&s).then_some(s);
        }
    }
    None
}

fn identifier(header: &str) -> bool {
    [
        "番号",
        "識別",
        "コード",
        "郵便",
        "電話",
        "型番",
        "品番",
        "年月",
        "年度",
        "日付",
    ]
    .iter()
    .any(|word| header.contains(word))
        || matches!(header, "年" | "月" | "日")
        || header
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| {
                matches!(
                    part.to_ascii_lowercase().as_str(),
                    "identifier"
                        | "id"
                        | "ids"
                        | "numbering"
                        | "no"
                        | "code"
                        | "sku"
                        | "key"
                        | "zip"
                        | "isbn"
                        | "issn"
                        | "phone"
                        | "year"
                        | "date"
                        | "serial"
                        | "postcode"
                        | "postal"
                        | "account"
                        | "index"
                        | "uid"
                        | "uuid"
                )
            })
}

pub(super) fn decimal(input: &str, grouped: bool) -> Option<f64> {
    let unsigned = input.strip_prefix('-').unwrap_or(input);
    let (integer, fraction) = unsigned
        .split_once('.')
        .map_or((unsigned, None), |(i, f)| (i, Some(f)));
    if integer.is_empty()
        || integer.len() > 1 && integer.starts_with('0')
        || fraction.is_some_and(|f| f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let mut groups = integer.split(',');
    let first = groups.next()?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(first)
        || (integer.contains(',')
            && (!grouped || first.len() > 3 || !groups.all(|s| s.len() == 3 && digits(s))))
    {
        return None;
    }
    if input.bytes().filter(u8::is_ascii_digit).count() > 15 {
        return None;
    }
    input
        .replace(',', "")
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

pub(super) fn typed<'a>(
    raw: &'a str,
    mut headers: impl Iterator<Item = &'a str> + Clone,
    skip_inference: bool,
) -> (&'static str, Value, Option<&'a str>) {
    let text = ("text", Value::Null, None);
    if skip_inference {
        return text;
    }
    let mut units = headers.clone().filter_map(unit);
    let label = units.next();
    if units.any(|u| Some(u) != label) {
        return text;
    }
    if matches!(raw, "" | "-" | "—" | "–" | "N/A" | "n/a" | "欠損" | "…") {
        return ("missing", Value::Null, label);
    }
    if raw.len() == 10
        && raw.as_bytes()[4] == b'-'
        && raw.as_bytes()[7] == b'-'
        && NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok()
        && label.is_none()
        && !headers
            .clone()
            .any(|h| identifier(h) && !matches!(h.to_ascii_lowercase().as_str(), "date" | "日付"))
    {
        return ("date", Value::String(raw.to_owned()), None);
    }
    if headers.any(identifier) {
        return text;
    }
    let (number, suffix) = if let Some(prefix) = ["$", "¥", "￥", "€", "£"]
        .into_iter()
        .find(|s| raw.starts_with(s))
    {
        (raw[prefix.len()..].trim(), Some(prefix))
    } else if let Some(suffix) = UNITS
        .iter()
        .copied()
        .filter(|s| raw.ends_with(s))
        .max_by_key(|s| s.len())
    {
        (raw[..raw.len() - suffix.len()].trim(), Some(suffix))
    } else {
        (raw, None)
    };
    if label.is_some() && suffix.is_some() && label != suffix {
        return text;
    }
    let unit = suffix.or(label);
    // A bare 1,234 may be a decimal comma. Only accept grouped digits in
    // a context that disambiguates the notation.
    let grouped = number.contains('.')
        || number.matches(',').count() >= 2
        || unit.is_some_and(|u| {
            matches!(
                u,
                "円" | "¥" | "￥" | "USD" | "$" | "JPY" | "人" | "件" | "台"
            )
        });
    match decimal(number, grouped) {
        Some(n) => ("number", Value::from(n), unit),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifiers_locales_and_ambiguous_units_stay_text() {
        for (s, h) in [
            ("0001", "n"),
            ("818", "市区コード"),
            ("99", "Product ID"),
            ("0.2", "Zip"),
            ("1,234", "Count"),
            ("1,23", "Price"),
            ("1.23.4", "n"),
            ("2025-02-29", "date"),
            ("12%", "Value (kg)"),
            ("1234567890123456", "n"),
            ("NaN", "n"),
            ("09/01/02", "date"),
            ("0,012", "金額（円）"),
            ("2,004", "Date"),
        ] {
            assert_eq!(
                typed(s, std::iter::once(h), false),
                ("text", Value::Null, None),
                "{h} {s}"
            );
        }
        for (s, h, v, u) in [
            ("1,234", "総額（円）", 1234., "円"),
            ("-45.5%", "r", -45.5, "%"),
            ("1,111.00", "amount [USD]", 1111., "USD"),
            ("3万人", "数", 3., "万人"),
        ] {
            assert_eq!(
                typed(s, std::iter::once(h), false),
                ("number", Value::from(v), Some(u))
            );
        }
    }
}
