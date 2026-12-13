// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Ocr {
    #[default]
    Auto,
    Never,
    Always,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    url: Option<String>,
    /// Inline PDF or OOXML file instead of a URL. No filesystem paths.
    data_base64: Option<String>,
    /// Auto uses OCR for pages without a text layer.
    #[serde(default)]
    ocr: Ocr,
    /// Installed Tesseract languages, e.g. eng, jpn or eng+jpn.
    language: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct Block {
    number: usize,
    text: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct Parsed {
    format: String,
    blocks: Vec<Block>,
    ocr_pages: Vec<usize>,
    truncated: bool,
}

#[derive(Serialize, JsonSchema)]
struct Document {
    source_url: Option<String>,
    markdown: String,
    #[serde(flatten)]
    parsed: Parsed,
    note: String,
}

async fn decode(bytes: Vec<u8>, mode: Ocr, lang: &str) -> Result<Parsed, String> {
    let mode = match mode {
        Ocr::Auto => "auto",
        Ocr::Never => "never",
        Ocr::Always => "always",
    };
    let mut child = tokio::process::Command::new("python3")
        .args(["-I", "-c", include_str!("document.py"), mode, lang])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("OMP_THREAD_LIMIT", "1")
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "document parsing requires Python 3 on Linux")?;
    let mut stdin = child.stdin.take().ok_or("document input unavailable")?;
    stdin
        .write_all(&bytes)
        .await
        .map_err(|_| "document reader unavailable")?;
    drop(stdin);
    let output = child
        .wait_with_output()
        .await
        .map_err(|_| "document reader failed")?;
    if !output.status.success() || output.stdout.len() > 180_000 {
        return Err("document reader exceeded limits or is unavailable".into());
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "invalid document response")?;
    if let Some(message) = parsed["error"].as_str() {
        return Err(message.into());
    }
    serde_json::from_value(parsed).map_err(|_| "invalid document structure".into())
}

#[tool_router(router=document_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Read a PDF with optional local OCR or a DOCX/XLSX/PPTX file. Supply url or data_base64. Returns text by page, sheet or slide.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn parse_document(
        &self,
        Parameters(input): Parameters<Input>,
    ) -> Result<Json<Document>, String> {
        static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let _permit = LIMIT.try_acquire().map_err(|_| "document reader busy")?;
        let lang = input.language.as_deref().unwrap_or("eng");
        if lang.len() > 32
            || !lang.split('+').all(|part| {
                !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphabetic() || c == b'_')
            })
        {
            return Err("invalid OCR language".into());
        }
        let (source_url, bytes) = match (input.url, input.data_base64) {
            (Some(url), None) if self.can_fetch(&url) => {
                let (source, data) = self.pages.document_bytes(&url).await?;
                (Some(source), data)
            }
            (None, Some(data)) if data.len() <= 5_592_408 => {
                (None, STANDARD.decode(data).map_err(|_| "invalid base64")?)
            }
            _ => {
                return Err(
                    "supply one authorized URL or up to 4 MiB of base64 encoded document data"
                        .into(),
                );
            }
        };
        if bytes.len() > 4 * 1024 * 1024
            || !(bytes.starts_with(b"%PDF-") || bytes.starts_with(b"PK\x03\x04"))
        {
            return Err("expected a PDF or OOXML document of up to 4 MiB".into());
        }
        let parsed = tokio::time::timeout(Duration::from_secs(45), decode(bytes, input.ocr, lang))
            .await
            .map_err(|_| "document parsing timed out")??;
        let markdown = parsed
            .blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        Ok(Json(Document {
            source_url,
            markdown,
            parsed,
            note: UNTRUSTED.into(),
        }))
    }
}
