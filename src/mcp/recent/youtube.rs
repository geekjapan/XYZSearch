// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use reqwest::header::HeaderValue;

mod captions;

pub(super) const CUE_LIMIT: usize = 20;

pub(super) struct CaptionRequest<'a> {
    language: &'a str,
    oauth: &'a HeaderValue,
}

impl McpServer {
    pub(super) fn caption_request<'a>(
        &'a self,
        language: Option<&'a str>,
    ) -> Result<Option<CaptionRequest<'a>>, Reason> {
        let Some(language) = language else {
            return Ok(None);
        };
        Ok(Some(CaptionRequest {
            language,
            oauth: &self.caption_access()?.token,
        }))
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct UndatedVideo {
    evidence: Evidence,
    url: String,
    title: String,
    snippet: String,
    details: Details,
}

impl UndatedVideo {
    pub(super) fn new(hit: SearchResult, video: Video) -> Self {
        Self {
            evidence: Evidence::ProviderMetadata,
            url: hit.url,
            title: truncate_chars(&hit.title, 180).0,
            snippet: truncate_chars(&hit.content, 300).0,
            details: Details::Youtube(video),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Video {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    statistics: Option<Statistics>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing_fields: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    chapters: Vec<Chapter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    captions: Option<captions::Captions>,
}

#[derive(Serialize, JsonSchema)]
struct Statistics {
    views: Option<u64>,
    likes: Option<u64>,
    comments: Option<u64>,
}

impl api::Api<'_> {
    pub(super) async fn youtube_search(
        &mut self,
        query: &str,
        start: NaiveDate,
    ) -> Result<Vec<Item>, Reason> {
        let data = self
            .get(
                "/youtube/v3/search",
                &[
                    ("q", query),
                    ("part", "snippet"),
                    ("type", "video"),
                    ("order", "date"),
                    ("maxResults", &SEARCH_LIMIT.to_string()),
                    ("publishedAfter", &format!("{start}T00:00:00Z")),
                ],
            )
            .await?;
        self.stats.has_more = data["nextPageToken"]
            .as_str()
            .is_some_and(|t| !t.is_empty());
        let mut seen = BTreeSet::new();
        Ok(data["items"]
            .as_array()
            .ok_or(Reason::InvalidResponse)?
            .iter()
            .take(SEARCH_LIMIT)
            .filter_map(|row| {
                let id = social::youtube_id(row["id"]["videoId"].as_str()?)?;
                seen.insert(id.clone()).then(|| video_item(row, &id, false))
            })
            .collect())
    }

    pub(super) async fn youtube_lookup(
        &mut self,
        ids: &BTreeSet<String>,
        captions: Option<CaptionRequest<'_>>,
    ) -> Result<Vec<Item>, Reason> {
        let selected = ids.iter().map(String::as_str).collect::<Vec<_>>().join(",");
        let data = self
            .get(
                "/youtube/v3/videos",
                &[("id", &selected), ("part", "snippet,statistics,status")],
            )
            .await?;
        let rows = data["items"].as_array().ok_or(Reason::InvalidResponse)?;
        let mut items = Vec::new();
        for id in ids {
            let row = rows.iter().find(|row| row["id"] == *id);
            let reason = match row {
                None => Reason::NotFound,
                Some(row) if row["status"]["uploadStatus"] == "deleted" => Reason::Deleted,
                Some(row) if row["status"]["privacyStatus"] == "private" => Reason::Private,
                Some(row) => {
                    items.push(video_item(row, id, true));
                    continue;
                }
            };
            self.stats.unavailable.insert(id.clone(), reason);
            self.stats.warning.get_or_insert(reason);
        }
        if let (
            Some(request),
            Some(Item {
                details: Some(Details::Youtube(video)),
                ..
            }),
        ) = (captions, items.first_mut())
        {
            match self.youtube_captions(&video.id, request).await {
                Ok(track) => video.captions = Some(track),
                Err(reason) => self.stats.warning = Some(reason),
            }
        }
        Ok(items)
    }
}

fn video_item(row: &Value, id: &str, lookup: bool) -> Item {
    let snippet = &row["snippet"];
    let statistics = row["statistics"].as_object().map(|metrics| {
        let count = |name: &str| metrics.get(name)?.as_str()?.parse().ok();
        Statistics {
            views: count("viewCount"),
            likes: count("likeCount"),
            comments: count("commentCount"),
        }
    });
    let title = snippet["title"].as_str().unwrap_or_default();
    let description = snippet["description"].as_str().unwrap_or_default();
    let published = snippet["publishedAt"]
        .as_str()
        .filter(|value| parse_date(value).is_some());
    let missing_fields = [
        ("title", title.is_empty()),
        ("description", description.is_empty()),
        ("published_at", published.is_none()),
        ("statistics", lookup && statistics.is_none()),
    ]
    .into_iter()
    .filter_map(|(field, missing)| missing.then_some(field))
    .collect();
    Item {
        hit: SearchResult {
            url: format!("https://www.youtube.com/watch?v={id}"),
            title: title.into(),
            content: description.into(),
            published_date: published.map(String::from),
            ..Default::default()
        },
        feed_sources: Vec::new(),
        details: Some(Details::Youtube(Video {
            id: id.into(),
            statistics,
            missing_fields,
            captions: None,
            chapters: if lookup {
                chapters(id, description)
            } else {
                Vec::new()
            },
            channel: snippet["channelTitle"]
                .as_str()
                .map(|s| truncate_chars(s, 180).0),
        })),
    }
}

pub(super) fn language_tag(raw: &str) -> bool {
    let mut parts = raw.split('-');
    let first = parts.next().unwrap_or_default();
    raw.len() <= 63
        && (2..=8).contains(&first.len())
        && first.bytes().all(|c| c.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}

#[derive(Serialize, JsonSchema)]
struct Chapter {
    start_seconds: u64,
    title: String,
    url: String,
}

fn timestamp_url(id: &str, seconds: u64) -> String {
    format!("https://www.youtube.com/watch?v={id}&t={seconds}s")
}

fn clock_seconds(raw: &str) -> Option<u64> {
    let mut parts = raw.rsplit(':');
    let field = |s: &str| {
        (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let seconds = field(parts.next()?)?;
    let minutes = parts.next()?;
    let hours = parts.next();
    if parts.next().is_some()
        || seconds >= 60
        || !(1..=2).contains(&minutes.len())
        || !minutes.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let minutes = minutes.parse::<u64>().ok()?;
    let hours = match hours {
        None => 0,
        Some(s)
            if (1..=3).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_digit())
                && minutes < 60 =>
        {
            s.parse().ok()?
        }
        _ => return None,
    };
    Some(hours * 3600 + minutes * 60 + seconds)
}

fn chapters(id: &str, description: &str) -> Vec<Chapter> {
    let mut chapters = Vec::<Chapter>::new();
    for line in description.lines() {
        let Some((time, title)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let Some(start_seconds) = clock_seconds(time) else {
            continue;
        };
        if chapters.last().map_or(start_seconds != 0, |last| {
            start_seconds < last.start_seconds + 10
        }) {
            return Vec::new();
        }
        chapters.push(Chapter {
            start_seconds,
            title: truncate_chars(title.trim(), 180).0,
            url: timestamp_url(id, start_seconds),
        });
        if chapters.len() == 50 {
            break;
        }
    }
    if chapters.len() >= 3 {
        chapters
    } else {
        Vec::new()
    }
}
