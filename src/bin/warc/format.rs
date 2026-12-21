// SPDX-License-Identifier: AGPL-3.0-or-later
//! WARC/1.1 subset, one gzip member per record. Only archives emitted here
//! have the baseline and authorization metadata necessary for replay.
use super::{
    LIMIT, Manifest, Result, bounded,
    policy::{BODY_BYTES, RECORDS, Record, Source},
};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use rustxng::crawl::body_digest;
use sha2::{Digest, Sha256};
use std::io::Write;

const INVALID: &str = "invalid, modified or unsupported WARC archive";
const TRAILER: &[u8] = b"\r\n\r\n";
const HEADER_MAX: usize = 8192;
const MANIFEST_MAX: usize = 64 * 1024;

fn record_id(header: &str) -> String {
    let mut digest = Sha256::digest(header);
    digest[6] = 0x80 | (digest[6] & 0xf);
    digest[8] = 0x80 | (digest[8] & 0x3f);
    let raw = digest[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    format!(
        "<urn:uuid:{}-{}-{}-{}-{}>",
        &raw[..8],
        &raw[8..12],
        &raw[12..16],
        &raw[16..20],
        &raw[20..]
    )
}

fn record(kind: &str, date: &str, media: &str, source: Option<&Record>, block: &[u8]) -> Vec<u8> {
    let mut head = format!("WARC/1.1\r\nWARC-Type: {kind}\r\nWARC-Date: {date}\r\n");
    if let Some(entry) = source {
        head.push_str(&format!(
            "WARC-Target-URI: {}\r\nWARC-Payload-Digest: {}\r\n",
            entry.url, entry.body_digest
        ));
    }
    head.push_str(&format!("WARC-Block-Digest: {}\r\n", body_digest(block)));
    let id = record_id(&head);
    head.push_str(&format!(
        "WARC-Record-ID: {id}\r\nContent-Type: {media}\r\nContent-Length: {}\r\n\r\n",
        block.len()
    ));
    [head.as_bytes(), block, TRAILER].concat()
}

fn manifest_record(data: &Manifest) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(data).map_err(|_| INVALID)?;
    if payload.len() > MANIFEST_MAX {
        return Err(INVALID);
    }
    let date = chrono::DateTime::from_timestamp_millis(data.created_ms)
        .ok_or(INVALID)?
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    Ok(record(
        "metadata",
        &date,
        "application/json",
        None,
        &payload,
    ))
}

fn document(entry: &Record, body: &str) -> Vec<u8> {
    let mime = format!("{}; charset=utf-8", entry.media_type.mime());
    match entry.source {
        Source::Http => {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            record(
                "response",
                &entry.fetched_at,
                "application/http; msgtype=response",
                Some(entry),
                &[head.as_bytes(), body.as_bytes()].concat(),
            )
        }
        Source::Distribution { .. } => record(
            "resource",
            &entry.fetched_at,
            &mime,
            Some(entry),
            body.as_bytes(),
        ),
    }
}

pub(super) fn encode(data: &Manifest, bodies: &[String]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut expanded = 0;
    let items = std::iter::once(manifest_record(data)?).chain(
        data.records
            .iter()
            .zip(bodies)
            .map(|(entry, body)| document(entry, body)),
    );
    for item in items {
        expanded += item.len() as u64;
        if expanded > LIMIT {
            return Err(INVALID);
        }
        let mut writer = GzEncoder::new(&mut bytes, Compression::fast());
        writer.write_all(&item).map_err(|_| INVALID)?;
        writer.finish().map_err(|_| INVALID)?;
    }
    if bytes.len() as u64 > LIMIT {
        return Err(INVALID);
    }
    Ok(bytes)
}

fn boundary(data: &[u8]) -> Result<usize> {
    data[..data.len().min(HEADER_MAX)]
        .windows(TRAILER.len())
        .position(|w| w == TRAILER)
        .map(|n| n + TRAILER.len())
        .ok_or(INVALID)
}

/// Slice before allocating. Round-trip the full record (including framing,
/// digests and headers) against the canonical representation below.
fn split<'a>(input: &mut &'a [u8], max: usize) -> Result<(&'a [u8], &'a [u8])> {
    let start = boundary(input)?;
    let len = std::str::from_utf8(&input[..start])
        .map_err(|_| INVALID)?
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|n| *n <= max)
        .ok_or(INVALID)?;
    let (whole, rest) = input
        .split_at_checked(start + len + TRAILER.len())
        .ok_or(INVALID)?;
    *input = rest;
    Ok((whole, &whole[start..start + len]))
}

pub(super) fn decode(bytes: &[u8]) -> Result<(Manifest, Vec<String>)> {
    let expanded = bounded(MultiGzDecoder::new(bytes)).map_err(|_| INVALID)?;
    let mut input = expanded.as_slice();
    let (whole, json) = split(&mut input, MANIFEST_MAX)?;
    let data: Manifest = serde_json::from_slice(json).map_err(|_| INVALID)?;
    if !(1..=RECORDS).contains(&data.records.len())
        || data.baseline.len() != data.records.len()
        || whole != manifest_record(&data)?
    {
        return Err(INVALID);
    }
    let mut bodies = Vec::new();
    for entry in &data.records {
        let (whole, block) = split(&mut input, BODY_BYTES + HEADER_MAX)?;
        let raw = match entry.source {
            Source::Http => &block[boundary(block)?..],
            Source::Distribution { .. } => block,
        };
        let body = std::str::from_utf8(raw).map_err(|_| INVALID)?;
        if body.len() > BODY_BYTES
            || whole != document(entry, body)
            || entry.body_digest != body_digest(raw)
        {
            return Err(INVALID);
        }
        bodies.push(body.to_owned());
    }
    if !input.is_empty() {
        return Err(INVALID);
    }
    Ok((data, bodies))
}
