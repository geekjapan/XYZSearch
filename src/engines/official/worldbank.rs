// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use serde::Deserialize;

pub(super) const ORIGIN: &str = "https://api.worldbank.org";

pub(super) struct Series {
    country: String,
    indicator: &'static str,
    year: String,
    unit: &'static str,
}

impl Series {
    pub(super) fn from_query(raw: &str) -> Result<Self, EngineError> {
        let usage = || {
            EngineError::Message(
                "expected ISO3, indicator and year, e.g. JPN population 2023".into(),
            )
        };
        let terms = raw.replace(':', " ").to_ascii_uppercase();
        let parts: Vec<_> = terms.split_whitespace().collect();
        let [country, name @ .., year] = parts.as_slice() else {
            return Err(usage());
        };
        let country = match *country {
            "JAPAN" | "日本" => "JPN",
            code if code.len() == 3 && code.bytes().all(|c| c.is_ascii_uppercase()) => code,
            _ => return Err(usage()),
        };
        if year.len() != 4 || !year.bytes().all(|c| c.is_ascii_digit()) || year.starts_with('0') {
            return Err(usage());
        }
        let (indicator, unit) = match name {
            ["POPULATION" | "人口" | "総人口" | "SP.POP.TOTL"] | ["POPULATION,", "TOTAL"] => {
                ("SP.POP.TOTL", "people")
            }
            ["POPULATION", "GROWTH"] | ["人口増加率" | "SP.POP.GROW"] => {
                ("SP.POP.GROW", "annual %")
            }
            ["GDP" | "国内総生産" | "NY.GDP.MKTP.CD"] => ("NY.GDP.MKTP.CD", "current US$"),
            _ => return Err(usage()),
        };
        Ok(Self {
            country: country.to_owned(),
            indicator,
            year: (*year).to_owned(),
            unit,
        })
    }

    fn id(&self) -> String {
        format!("{}:{}:{}", self.country, self.indicator, self.year)
    }

    pub(super) fn path(&self) -> String {
        format!(
            "/v2/country/{}/indicator/{}?date={}&source=2&format=json",
            self.country, self.indicator, self.year
        )
    }

    pub(super) fn parse(&self, response: &EngineResponse) -> Result<Vec<EngineItem>, EngineError> {
        let (page, rows): (Page, Option<Vec<Observation>>) =
            serde_json::from_slice(&response.body).map_err(|_| invalid())?;
        if page.sourceid != "2" || page.lastupdated.parse::<chrono::NaiveDate>().is_err() {
            return Err(invalid());
        }
        let mut rows = rows.unwrap_or_default();
        if rows.is_empty() && page.total == 0 {
            return Ok(Vec::new());
        }
        if page.total != 1 || rows.len() != 1 {
            return Err(invalid());
        }
        let row = rows.pop().ok_or_else(invalid)?;
        if row.date != self.year
            || row.countryiso3code != self.country
            || row.indicator.id != self.indicator
        {
            return Err(invalid());
        }
        let (unit, unit_source) = if row.unit.trim().is_empty() {
            (self.unit, "indicator_definition")
        } else {
            (row.unit.as_str(), "api")
        };
        let citation = format!("{ORIGIN}{}", self.path());
        let title = format!(
            "{} · {} ({})",
            row.country.value, row.indicator.value, row.date
        );
        let mut hit = SearchResult::new(citation, title)
            .with_metadata("id", self.id())
            .with_metadata("version", page.lastupdated)
            .with_metadata("year", row.date)
            .with_metadata("country", row.countryiso3code)
            .with_metadata("indicator", row.indicator.id)
            .with_metadata("unit", unit)
            .with_metadata("unit_source", unit_source)
            .with_metadata("observation_status", row.obs_status)
            .with_metadata("terms", "https://data.worldbank.org/summary-terms-of-use");
        let display = match row.value {
            Some(number) => {
                hit = hit
                    .with_metadata("value", number.to_string())
                    .with_metadata("value_status", "reported");
                format!("{number} {unit}")
            }
            None => {
                hit = hit.with_metadata("value_status", "missing");
                "Missing observation".into()
            }
        };
        hit.content = format!(
            "{display} · World Bank, World Development Indicators ({})",
            self.indicator
        );
        Ok(vec![EngineItem::Result(hit)])
    }
}

pub(crate) fn valid_id(raw: &str) -> bool {
    Series::from_query(raw).is_ok_and(|series| series.id().eq_ignore_ascii_case(raw))
}

#[derive(Deserialize)]
struct Page {
    sourceid: String,
    lastupdated: String,
    total: u32,
}

#[derive(Deserialize)]
struct Observation {
    indicator: Label,
    country: Label,
    countryiso3code: String,
    date: String,
    unit: String,
    obs_status: String,
    value: Option<serde_json::Number>,
}

#[derive(Deserialize)]
struct Label {
    id: String,
    value: String,
}
