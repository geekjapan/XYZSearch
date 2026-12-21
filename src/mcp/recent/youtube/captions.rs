// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

const LIST_COST: usize = 50;
const DOWNLOAD_COST: usize = 200;

#[derive(Serialize, JsonSchema)]
pub(super) struct Captions {
    language: String,
    track_kind: TrackKind,
    cues: Vec<Cue>,
    has_more: bool,
}

#[derive(Serialize, JsonSchema)]
struct Cue {
    start_ms: u64,
    end_ms: u64,
    text: String,
    truncated: bool,
    url: String,
}

impl Video {
    pub(in crate::mcp::recent) fn mention(&self, claim: &str) -> Option<String> {
        self.captions
            .as_ref()?
            .cues
            .iter()
            .find(|cue| cue.text.to_lowercase().contains(claim))
            .map(|cue| cue.url.clone())
    }
}

impl api::Api<'_> {
    pub(super) async fn youtube_captions(
        &mut self,
        id: &str,
        request: CaptionRequest<'_>,
    ) -> Result<Captions, Reason> {
        let params = [("videoId", id), ("part", "snippet")];
        let body = self
            .get_bytes(
                "/youtube/v3/captions",
                &params,
                Some(request.oauth),
                LIST_COST,
            )
            .await?;
        let tracks: TrackList =
            serde_json::from_slice(&body).map_err(|_| Reason::InvalidResponse)?;
        let track = tracks.select(id, request.language)?;
        let track_id = &track.id;
        if !(1..=512).contains(&track_id.len())
            || !track_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        {
            return Err(Reason::InvalidResponse);
        }
        let body = self
            .get_bytes(
                &format!("/youtube/v3/captions/{track_id}"),
                &[("tfmt", "srt")],
                Some(request.oauth),
                DOWNLOAD_COST,
            )
            .await?;
        let (cues, has_more) = parse_srt(id, &body)?;
        Ok(Captions {
            language: track.snippet.language,
            track_kind: track.snippet.track_kind,
            cues,
            has_more,
        })
    }
}

#[derive(Deserialize)]
struct TrackList {
    items: Vec<Track>,
}

#[derive(Deserialize)]
struct Track {
    id: String,
    snippet: TrackInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrackInfo {
    video_id: String,
    language: String,
    #[serde(default)]
    is_draft: bool,
    status: Option<String>,
    #[serde(default)]
    track_kind: TrackKind,
}

#[derive(
    Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
enum TrackKind {
    #[default]
    Standard,
    #[serde(rename = "ASR")]
    Automatic,
    Forced,
}

impl TrackList {
    fn select(self, video: &str, language: &str) -> Result<Track, Reason> {
        let mut available = self
            .items
            .into_iter()
            .filter(|track| {
                let info = &track.snippet;
                info.video_id == video
                    && !info.is_draft
                    && info
                        .status
                        .as_deref()
                        .is_none_or(|value| value == "serving")
            })
            .peekable();
        if available.peek().is_none() {
            return Err(Reason::NoCaptions);
        }
        available
            .filter(|track| track.snippet.language.eq_ignore_ascii_case(language))
            .min_by_key(|track| track.snippet.track_kind)
            .ok_or(Reason::CaptionLanguageUnavailable)
    }
}

fn parse_srt(id: &str, body: &[u8]) -> Result<(Vec<Cue>, bool), Reason> {
    let raw = std::str::from_utf8(body)
        .map_err(|_| Reason::InvalidResponse)?
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n");
    let mut cues = Vec::new();
    for block in raw.split("\n\n").map(str::trim).filter(|s| !s.is_empty()) {
        if cues.len() == CUE_LIMIT {
            return Ok((cues, true));
        }
        let (sequence, rest) = block.split_once('\n').ok_or(Reason::InvalidResponse)?;
        let (timing, text) = rest.split_once('\n').ok_or(Reason::InvalidResponse)?;
        let (start, end) = timing.split_once("-->").ok_or(Reason::InvalidResponse)?;
        let start_ms = milliseconds(start).ok_or(Reason::InvalidResponse)?;
        let end_ms = milliseconds(end).ok_or(Reason::InvalidResponse)?;
        if start_ms >= end_ms || sequence.parse::<u32>().is_err() || text.trim().is_empty() {
            return Err(Reason::InvalidResponse);
        }
        let (text, truncated) = truncate_chars(text.trim(), 500);
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
            truncated,
            url: timestamp_url(id, start_ms / 1000),
        });
    }
    if cues.is_empty() {
        return Err(Reason::NoCaptions);
    }
    Ok((cues, false))
}

fn milliseconds(raw: &str) -> Option<u64> {
    let (clock, ms) = raw.trim().split_once(',')?;
    if ms.len() != 3 || !ms.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(clock_seconds(clock)? * 1000 + ms.parse::<u64>().ok()?)
}
