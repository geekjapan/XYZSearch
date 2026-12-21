// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::direct::{MAX_BODY_BYTES, is_fetchable};
use super::{AcceptLanguage, FetchScope, PageReader};
use crate::network::{CappedReadError, read_capped_body};

const RENDER_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REQUESTS: usize = 64;
const MAX_RESOURCE_BYTES: usize = 16 * 1024 * 1024;
static RENDERERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn bridge_vars(command: &[String], capture: bool) -> &'static [&'static str] {
    let [python, script] = command else {
        return &[];
    };
    let interpreter = std::path::Path::new(python)
        .file_name()
        .and_then(|s| s.to_str());
    let path = std::path::Path::new(script);
    let bundled = include_bytes!("../../deploy/render.py");
    if !matches!(interpreter, Some("python" | "python3" | "python.exe"))
        || !path.is_absolute()
        || !path.ends_with("render.py")
        || !path
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() == bundled.len() as u64)
        || !std::fs::read(path).is_ok_and(|bytes| bytes == bundled.as_slice())
    {
        return &[];
    }
    if capture {
        &["XYZ_RENDER", "XYZ_RENDER_URL"]
    } else {
        &["XYZ_RENDER", "FIRECRAWL_URL", "FIRECRAWL_API_KEY"]
    }
}

#[derive(Clone)]
pub(super) enum Route {
    AfterFetch,
    Always,
    Prefixes(std::sync::Arc<[reqwest::Url]>),
}

impl Route {
    pub(super) fn configure(command: &[String]) -> Self {
        // Only the bundled bridge understands a null HTML input.
        if !command
            .last()
            .is_some_and(|p| std::path::Path::new(p).ends_with("render.py"))
        {
            return Self::AfterFetch;
        }
        match std::env::var("XYZ_RENDER").as_deref() {
            Ok("always") => Self::Always,
            Ok("auto") | Err(_) => {
                let prefixes = std::env::var("XYZ_RENDER_PREFIXES").unwrap_or_default();
                Self::Prefixes(
                    prefixes
                        .split(',')
                        .filter_map(|s| reqwest::Url::parse(s.trim()).ok())
                        .filter(|p| {
                            is_fetchable(p) && p.query().is_none() && p.fragment().is_none()
                        })
                        .collect(),
                )
            }
            _ => Self::AfterFetch,
        }
    }

    pub(super) fn direct(&self, url: &reqwest::Url) -> bool {
        match self {
            Self::AfterFetch => false,
            Self::Always => true,
            Self::Prefixes(prefixes) => prefixes.iter().any(|prefix| {
                let path = prefix.path().trim_end_matches('/');
                url.origin() == prefix.origin()
                    && url
                        .path()
                        .strip_prefix(path)
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
            }),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Message {
    Navigate,
    Fetch {
        id: u64,
        url: String,
        method: String,
    },
    Html {
        body: String,
        layout: Option<crate::content::Layout>,
        #[serde(default, rename = "xRobotsTag")]
        x_robots_tag: Vec<String>,
    },
    Blocked {
        status_code: u16,
        challenged: bool,
    },
    Error {
        message: String,
    },
}

#[derive(serde::Serialize)]
pub(super) struct InitialResponse {
    #[serde(
        rename = "strict-transport-security",
        skip_serializing_if = "Option::is_none"
    )]
    hsts: Option<String>,
}

impl InitialResponse {
    pub(super) fn from_get(
        response: &reqwest::Response,
        body: &[u8],
        content: &str,
    ) -> Option<Self> {
        use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, STRICT_TRANSPORT_SECURITY};

        let url = response.url();
        if response.status() != reqwest::StatusCode::OK
            || url.scheme() != "https"
            || !is_fetchable(url)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || body.is_empty()
            || body.len() > 512 * 1024
            || body.starts_with(b"\xef\xbb\xbf")
            || body != content.as_bytes()
        {
            return None;
        }

        let headers = response.headers();
        // Reqwest removes Content-Length when decoding. HTTP/2 delimits the
        // stream independently, and read_capped_body has already read it to EOF.
        let length_matches = match headers.get(CONTENT_LENGTH) {
            Some(length) => length.to_str().ok()?.parse::<usize>().ok()? == body.len(),
            None => response.version() == reqwest::Version::HTTP_2,
        };
        if headers.len() != headers.keys_len()
            || !headers.keys().all(|name| {
                matches!(
                    name.as_str(),
                    "date" | "content-type" | "content-length" | "strict-transport-security"
                )
            })
            || !length_matches
        {
            return None;
        }
        let (mime, param) = headers.get(CONTENT_TYPE)?.to_str().ok()?.split_once(';')?;
        let (name, value) = param.split_once('=')?;
        if !mime.trim().eq_ignore_ascii_case("text/html")
            || !name.trim().eq_ignore_ascii_case("charset")
            || !value.trim().eq_ignore_ascii_case("utf-8")
        {
            return None;
        }
        let hsts = if let Some(value) = headers.get(STRICT_TRANSPORT_SECURITY) {
            let text = value.to_str().ok()?;
            if text.trim().is_empty()
                || text.len() > 256
                || text.bytes().any(|b| b.is_ascii_control())
            {
                return None;
            }
            Some(text.to_owned())
        } else {
            None
        };
        Some(Self { hsts })
    }
}

#[derive(serde::Serialize)]
pub(super) struct RenderInput {
    pub(super) url: String,
    pub(super) content_type: &'static str,
    pub(super) html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) needs_render: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) initial_response: Option<InitialResponse>,
    pub(super) max_bytes: usize,
}

impl RenderInput {
    fn for_bridge(mut self, vars: &[&str]) -> Self {
        if !vars.contains(&"XYZ_RENDER_URL") {
            self.initial_response = None;
        }
        self
    }
}

pub(super) enum Output {
    Html(
        String,
        crate::crawl::Directives,
        Option<crate::content::Layout>,
    ),
    Blocked(super::AccessIssue),
}

pub(super) async fn render(
    reader: &PageReader,
    scope: Option<FetchScope>,
    command: &[String],
    page: RenderInput,
    language: &AcceptLanguage,
) -> Result<Output, String> {
    let reader = reader.clone();
    let command = command.to_vec();
    let language = language.clone();
    let (cancel, mut cancelled) = tokio::sync::oneshot::channel::<()>();
    // Keep cleanup alive after caller cancellation.
    let result = tokio::spawn(async move {
        let _permit = tokio::select! {
            permit = RENDERERS.acquire() => permit.map_err(|error| error.to_string())?,
            _ = &mut cancelled => return Err("page rendering cancelled".into()),
        };
        run(reader, scope, command, page, language, &mut cancelled).await
    })
    .await
    .map_err(|error| format!("page renderer task failed: {error}"))?;
    drop(cancel);
    result
}

async fn run(
    reader: PageReader,
    scope: Option<FetchScope>,
    command: Vec<String>,
    page: RenderInput,
    language: AcceptLanguage,
    cancelled: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<Output, String> {
    let max_bytes = page.max_bytes;
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let mut process = tokio::process::Command::new(&command[0]);
    let capture = std::env::var_os("XYZ_RENDER_URL").is_some_and(|url| !url.is_empty());
    let vars = bridge_vars(&command, capture);
    let mut child = super::pdf::safe_child_env(&mut process)
        .envs(
            vars.iter()
                .filter_map(|&name| std::env::var_os(name).map(|value| (name, value))),
        )
        .args(&command[1..])
        .env("TMPDIR", directory.path())
        .env("TEMP", directory.path())
        .env("TMP", directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start page renderer: {error}"))?;
    let mut input = child.stdin.take().ok_or("page renderer has no stdin")?;
    let output = child.stdout.take().ok_or("page renderer has no stdout")?;
    let mut lines = BufReader::new(output.take((max_bytes * 2) as u64)).lines();
    let rendering = async {
        let mut navigation = (!vars.is_empty()).then(|| page.url.clone());
        let page = page.for_bridge(vars);
        if navigation.is_some() {
            #[derive(serde::Serialize)]
            struct CheckedBridge {
                #[serde(flatten)]
                page: RenderInput,
                check_navigation: bool,
            }
            write_message(
                &mut input,
                &CheckedBridge {
                    page,
                    check_navigation: true,
                },
            )
            .await?;
        } else {
            write_message(&mut input, &page).await?;
        }
        let mut requests = 0;
        let mut remaining = MAX_RESOURCE_BYTES;
        let rendered = loop {
            let line = lines
                .next_line()
                .await
                .map_err(|error| format!("cannot read page renderer: {error}"))?
                .ok_or("page renderer exited without HTML")?;
            let message: Message = serde_json::from_str(&line)
                .map_err(|_| "invalid page renderer response".to_string())?;
            match message {
                Message::Navigate => {
                    let target = navigation.take().ok_or("unexpected renderer navigation")?;
                    // The capture service cannot apply Rust regex filters to subresources.
                    let document_only = scope.as_ref().is_some_and(|scope| {
                        !scope.include.is_empty() || !scope.exclude.is_empty()
                    });
                    let policy = reader.browser_policy(&target, document_only).await?;
                    write_message(&mut input, &policy).await?;
                }
                Message::Fetch { id, url, method } => {
                    requests += 1;
                    if requests > MAX_REQUESTS {
                        return Err("page rendering exceeds 64 resource requests".into());
                    }
                    let (status, headers, body) =
                        resource(&reader, scope.as_ref(), &url, &method, remaining, &language)
                            .await?;
                    remaining -= body.len();
                    write_message(
                        &mut input,
                        &json!({"id": id, "status": status, "headers": headers,
                            "body": STANDARD.encode(body)}),
                    )
                    .await?;
                }
                Message::Html {
                    body,
                    x_robots_tag,
                    layout,
                } => {
                    let bytes = STANDARD
                        .decode(body)
                        .map_err(|_| "invalid rendered HTML encoding")?;
                    if bytes.len() > max_bytes {
                        return Err(format!(
                            "rendered HTML exceeds the {} body limit",
                            super::direct::body_limit_label(max_bytes)
                        ));
                    }
                    let html =
                        String::from_utf8(bytes).map_err(|_| "rendered HTML is not UTF-8")?;
                    let directives = crate::crawl::header_fields(
                        x_robots_tag.iter().map(String::as_str),
                        crate::crawl::WEB_AGENT,
                    );
                    break Output::Html(html, directives, layout);
                }
                Message::Blocked {
                    status_code,
                    challenged,
                } => {
                    let issue = super::AccessIssue::for_navigation(status_code, challenged)
                        .ok_or("invalid renderer access status")?;
                    break Output::Blocked(issue);
                }
                Message::Error { message } => {
                    let message: String = message.chars().take(1024).collect();
                    return Err(format!("page rendering failed: {message}"));
                }
            }
        };
        drop(input);
        let status = child
            .wait()
            .await
            .map_err(|error| format!("cannot wait for page renderer: {error}"))?;
        if !status.success() {
            return Err(format!("page renderer exited with {status}"));
        }
        Ok(rendered)
    };
    let result = tokio::select! {
        _ = cancelled => Err("page rendering cancelled".into()),
        result = tokio::time::timeout(RENDER_TIMEOUT, rendering) => result
            .map_err(|_| "page rendering exceeded 15 seconds".to_string())
            .and_then(|result| result),
    };
    if result.is_err()
        && !matches!(
            tokio::time::timeout(Duration::from_secs(3), child.wait()).await,
            Ok(Ok(_))
        )
    {
        let _ = child.kill().await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::remove_dir_all(directory.path()) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(format!(
                    "cannot remove page renderer temporary files: {error}"
                ));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    result
}

async fn write_message(
    input: &mut tokio::process::ChildStdin,
    message: &impl serde::Serialize,
) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(message).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    input
        .write_all(&bytes)
        .await
        .map_err(|error| format!("cannot write to page renderer: {error}"))
}

async fn resource(
    reader: &PageReader,
    scope: Option<&FetchScope>,
    url: &str,
    method: &str,
    remaining: usize,
    language: &AcceptLanguage,
) -> Result<(u16, BTreeMap<String, String>, Vec<u8>), String> {
    let url = reqwest::Url::parse(url).map_err(|_| "invalid rendered resource URL")?;
    if !is_fetchable(&url) || !url.username().is_empty() || url.password().is_some() {
        return Err("only public http(s) rendering resources can be read".into());
    }
    let method = match method {
        "GET" => reqwest::Method::GET,
        "HEAD" => reqwest::Method::HEAD,
        _ => return Err("page rendering only supports GET and HEAD resources".into()),
    };
    if scope.is_some_and(|scope| scope.origin != url.origin() || !scope.permits_path(&url)) {
        return Err("rendering resource left the permitted paths".into());
    }
    let mut response = reader
        .rendering_resource(url.clone(), method, language)
        .await?;
    if response.status().is_redirection() || response.url() != &url {
        return Err("redirected rendering resources are not supported".into());
    }
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "content-type"
                    | "access-control-allow-origin"
                    | "access-control-allow-credentials"
                    | "access-control-expose-headers"
            )
        })
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect();
    let limit = MAX_BODY_BYTES.min(remaining);
    let body = read_capped_body(&mut response, limit)
        .await
        .map_err(|error| match error {
            CappedReadError::Transport(error) => error.to_string(),
            CappedReadError::TooLarge => {
                "page rendering exceeds its decoded resource byte limit".to_string()
            }
        })?;
    Ok((status, headers, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use axum::http::{HeaderMap, header};
    use axum::{Router, routing::get};

    fn html_response(url: &str, status: u16, size: usize) -> reqwest::Response {
        use reqwest::ResponseBuilderExt;

        axum::http::Response::builder()
            .url(reqwest::Url::parse(url).unwrap())
            .status(status)
            .header("date", "Mon, 21 Dec 2026 00:00:00 GMT")
            .header("content-type", "Text/HTML ; Charset = UTF-8")
            .header("content-length", size)
            .body(Vec::<u8>::new())
            .unwrap()
            .into()
    }

    #[test]
    fn initial_response_preserves_only_hsts() {
        let html = "<script>document.title='日本語'</script>";
        let mut response = html_response("https://example.org/", 200, html.len());
        let envelope = |response: &reqwest::Response| {
            serde_json::to_value(InitialResponse::from_get(response, html.as_bytes(), html))
                .unwrap()
        };
        assert_eq!(envelope(&response), serde_json::json!({}));
        let hsts = "max-age=0; includeSubDomains; preload";
        response
            .headers_mut()
            .insert("strict-transport-security", hsts.parse().unwrap());
        assert_eq!(
            envelope(&response),
            serde_json::json!({"strict-transport-security": hsts})
        );
    }

    #[test]
    fn decoded_http2_documents_can_omit_content_length() {
        use reqwest::ResponseBuilderExt;

        let html = "<script>document.title='記事'</script>";
        let mut response: reqwest::Response = axum::http::Response::builder()
            .url(reqwest::Url::parse("https://example.org/").unwrap())
            .version(reqwest::Version::HTTP_2)
            .header("content-type", "text/html; charset=utf-8")
            .body(Vec::<u8>::new())
            .unwrap()
            .into();
        let eligible = |res: &reqwest::Response| {
            InitialResponse::from_get(res, html.as_bytes(), html).is_some()
        };
        assert!(eligible(&response));
        for (name, value) in [
            ("content-encoding", "br"),
            ("content-length", "1"),
            ("content-security-policy", "script-src 'none'"),
            ("set-cookie", "id=1"),
            ("vary", "accept-encoding"),
        ] {
            response.headers_mut().insert(name, value.parse().unwrap());
            assert!(!eligible(&response), "{name}");
            response.headers_mut().remove(name);
        }
    }

    #[test]
    fn initial_response_requires_an_unchanged_https_document() {
        let url = "https://example.org/";
        for (target, status) in [
            ("http://example.org/", 200),
            ("https://localhost/", 200),
            ("https://127.0.0.1/", 200),
            ("https://user:pass@example.org/", 200),
            ("https://example.org/?q=x", 200),
            ("https://example.org/#section", 200),
            (url, 206),
            (url, 304),
        ] {
            let response = html_response(target, status, 1);
            assert!(
                InitialResponse::from_get(&response, b"a", "a").is_none(),
                "{target} {status}"
            );
        }
        for (bytes, decoded) in [
            (&b"\xff"[..], "�"),
            (&b"\xef\xbb\xbfa"[..], "a"),
            (&b"a"[..], "b"),
        ] {
            let response = html_response(url, 200, bytes.len());
            assert!(InitialResponse::from_get(&response, bytes, decoded).is_none());
        }
        for (size, expected) in [(512 * 1024, true), (512 * 1024 + 1, false)] {
            let content = "a".repeat(size);
            let response = html_response(url, 200, size);
            assert_eq!(
                InitialResponse::from_get(&response, content.as_bytes(), &content).is_some(),
                expected
            );
        }
    }

    #[test]
    fn initial_response_rejects_ambiguous_or_unpreserved_headers() {
        let sample = || html_response("https://example.org/", 200, 1);
        let rejected =
            |response: &reqwest::Response| InitialResponse::from_get(response, b"a", "a").is_none();
        for name in [
            "set-cookie",
            "vary",
            "cache-control",
            "content-security-policy",
            "content-encoding",
            "x-unknown",
            "content-type",
        ] {
            let mut response = sample();
            response
                .headers_mut()
                .append(name, "text/html; charset=utf-8".parse().unwrap());
            assert!(rejected(&response), "{name}");
        }
        for name in ["content-length", "content-type"] {
            let mut response = sample();
            response.headers_mut().remove(name);
            assert!(rejected(&response), "{name}");
        }
        for (name, value) in [
            ("content-length", "2"),
            ("content-type", "text/html"),
            ("content-type", "text/html;charset=shift_jis"),
            ("content-type", "text/html;charset=utf-8;extra=1"),
            ("content-type", "application/xhtml+xml;charset=utf-8"),
            ("strict-transport-security", "max-age=0\t"),
            ("strict-transport-security", &"a".repeat(257)),
        ] {
            let mut response = sample();
            response.headers_mut().insert(name, value.parse().unwrap());
            assert!(rejected(&response), "{name} {value}");
        }
    }

    #[test]
    fn only_the_bundled_capture_bridge_receives_the_initial_response() {
        let bundled = [
            "python3".into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/render.py").into(),
        ];
        let request = |command: &[String], capture| {
            let page = RenderInput {
                url: "https://example.org/".into(),
                content_type: "text/html",
                html: Some("<script></script>".into()),
                needs_render: None,
                initial_response: Some(InitialResponse { hsts: None }),
                max_bytes: 1024,
            };
            serde_json::to_value(page.for_bridge(bridge_vars(command, capture))).unwrap()
        };
        let mut expected = json!({
            "url": "https://example.org/", "content_type": "text/html",
            "html": "<script></script>", "max_bytes": 1024
        });
        assert_eq!(request(&bundled, false), expected);
        assert_eq!(
            request(&["custom".into(), bundled[1].clone()], true),
            expected
        );
        expected["initial_response"] = json!({});
        assert_eq!(request(&bundled, true), expected);
    }

    #[test]
    fn only_the_firecrawl_bridge_receives_its_api_key() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("render.py");
        std::fs::write(&path, include_bytes!("../../deploy/render.py")).unwrap();
        let bridge = ["/usr/bin/python3".to_owned(), path.display().to_string()];
        assert!(bridge_vars(&bridge, false).contains(&"FIRECRAWL_API_KEY"));
        assert_eq!(bridge_vars(&bridge, true), ["XYZ_RENDER", "XYZ_RENDER_URL"]);
        assert!(bridge_vars(&["python3".into(), "/other/render.py".into()], false).is_empty());
        assert!(bridge_vars(&["custom".into(), bridge[1].clone()], false).is_empty());
        std::fs::write(&path, b"print('different script')").unwrap();
        assert!(bridge_vars(&bridge, false).is_empty());
    }

    #[tokio::test]
    async fn broker_applies_the_explicit_language_without_weakening_destination_checks() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let app = Router::new().route(
            "/resource",
            get(move |headers: HeaderMap| {
                let language = headers
                    .get(header::ACCEPT_LANGUAGE)
                    .map(|value| value.to_str().unwrap().to_string());
                observed.lock().unwrap().push(language);
                async { "resource text" }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let url = format!("http://example.test:{}/resource", address.port());
        let korean = AcceptLanguage::parse("ko-KR,ko;q=0.9").unwrap();
        for (method, language) in [
            ("GET", AcceptLanguage::default()),
            ("GET", korean.clone()),
            ("HEAD", korean.clone()),
        ] {
            assert_eq!(
                resource(&reader, None, &url, method, 1024, &language)
                    .await
                    .unwrap()
                    .0,
                200
            );
        }
        for (url, method) in [(format!("http://{address}/resource"), "GET"), (url, "POST")] {
            assert!(
                resource(&reader, None, &url, method, 1024, &korean)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            *requests.lock().unwrap(),
            [
                None,
                Some("ko-kr,ko;q=0.9".into()),
                Some("ko-kr,ko;q=0.9".into())
            ]
        );
        server.abort();
    }
}
