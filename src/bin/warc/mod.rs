// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private WARC archives are separate from index generations, jobs and caches.
mod analysis;
mod format;
mod isolation;
mod policy;
mod store;

use analysis::{Analysis, Observation};
use policy::Record;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io::Read, path::Path};
use store::Vault;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    owner: u32,
    created_ms: i64,
    expires_at_ms: i64,
    analysis: Analysis,
    binary_version: String,
    query_digest: String,
    records: Vec<Record>,
    baseline: Vec<Observation>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

type Result<T> = std::result::Result<T, &'static str>;
const REJECTED: &str = "archive rejected: expected approved, unrestricted public UTF-8 documents";
const LIMIT: u64 = 2 * 1024 * 1024;

fn bounded(input: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| REJECTED)?;
    if bytes.len() as u64 > LIMIT {
        return Err(REJECTED);
    }
    Ok(bytes)
}

fn save(root: &Path, owner: u32, version: &str, query: &str) -> Result<Value> {
    let (analysis, query_digest) = analysis::parameters(version, query)?;
    let (records, bodies) = policy::admit(&bounded(std::io::stdin().lock())?)?;
    let created_ms = now();
    let expires_at_ms = policy::check(&records, &bodies, created_ms)?;
    let baseline = analysis::observe(analysis, query, &records, &bodies)?;
    let data = Manifest {
        owner,
        created_ms,
        expires_at_ms,
        analysis,
        binary_version: env!("CARGO_PKG_VERSION").into(),
        query_digest,
        records,
        baseline,
    };
    let bytes = format::encode(&data, &bodies)?;
    let vault = Vault::open(root, owner, true)?;
    let id = vault.save(expires_at_ms, &bytes)?;
    Ok(
        json!({"id":id,"records":data.records.len(),"bytes":bytes.len(),"expires_at_ms":expires_at_ms}),
    )
}

fn report(vault: &Vault<'_>, id: &str, request: Option<(&str, &str)>) -> Result<Value> {
    let (data, bodies) = vault.load(id)?;
    let output = match request {
        None => json!(data),
        Some((version, query)) => {
            let (analysis, digest) = analysis::parameters(version, query)?;
            if digest != data.query_digest {
                return Err("use the original archive query");
            }
            let after = analysis::observe(analysis, query, &data.records, &bodies)?;
            json!({"from":data.analysis,"to":analysis,"changes":analysis::changes(&data.baseline,&after)})
        }
    };
    if now() >= data.expires_at_ms {
        vault.delete(id)?;
        return Err("unknown or expired archive");
    }
    Ok(output)
}

fn command(args: &[&str], owner: u32) -> Result<Value> {
    match args {
        ["record", dir, "--allow-storage", version, query] => {
            save(Path::new(dir), owner, version, query)
        }
        ["inspect", dir, id] => report(&Vault::open(Path::new(dir), owner, false)?, id, None),
        ["replay", dir, id, version, query] => report(
            &Vault::open(Path::new(dir), owner, false)?,
            id,
            Some((version, query)),
        ),
        ["delete", dir, id] => {
            Ok(json!({"deleted":Vault::open(Path::new(dir),owner,false)?.delete(id)?}))
        }
        ["prune", dir] => Ok(json!({"deleted":Vault::open(Path::new(dir),owner,false)?.prune()?})),
        _ => Err(
            "warc requires an explicit operation, private directory and, for record, --allow-storage. See rustxng-index --help",
        ),
    }
}

pub(super) fn run(args: &[String]) -> std::result::Result<(), String> {
    let owner = isolation::enter()?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    println!("{}", command(&args, owner)?);
    Ok(())
}
