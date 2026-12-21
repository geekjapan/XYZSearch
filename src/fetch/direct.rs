// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct page fetching shared by MCP `read_page` and HTTP raw content, safe
//! against server-side request forgery.
//!
//! Search results come from third parties, so a returned URL may point at a
//! private service, a hostname may resolve to one, and a public page may
//! redirect to one. This fetcher therefore:
//!
//! - refuses literal addresses that are not globally routable, IPv4 and IPv6,
//! - resolves hostnames itself and connects only to public addresses (the
//!   checked answers are the ones used, so DNS rebinding cannot swap them),
//! - checks every redirect hop the same way,
//! - stops reading a body after `MAX_BODY_BYTES` decoded bytes, and
//! - parses at most `MAX_CONCURRENT` pages at a time, off the async runtime.
//!
//! It does not use the shared response cache, whose entries may have been
//! fetched without these checks. The separate page cache stores only responses
//! admitted through this path; it is never shared with engine response caching.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::cache::{CacheMetadata, CachePolicy, PageCache, ServedPage, ServedPageBody};
use super::render::{InitialResponse, RenderInput};
use super::{AcceptLanguage, AccessIssue};
use crate::network::{CappedReadError, read_capped_body};

/// Decoded body bytes read from one page at most.
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Hard upper bound for the configured decoded body limit (32 MiB).
pub const MAX_BODY_BYTES_MAX: usize = 32 * 1024 * 1024;

/// Format a byte count the way readers and settings mention it.
pub(crate) fn body_limit_label(bytes: usize) -> String {
    format!("{} MiB", bytes / (1024 * 1024))
}

/// Decode a text body the way a browser would: the `charset` parameter of
/// the Content-Type wins, a `<meta charset>` hint in the first KiB comes
/// next, and UTF-8 is the fallback. Without this a Shift_JIS or EUC-JP
/// page — still common on older sites — is read as mojibake.
fn decode_text(body: &[u8], content_type: &str) -> String {
    let label = content_type
        .split(';')
        .skip(1)
        .filter_map(|param| param.trim().strip_prefix("charset="))
        .next()
        .map(|label| label.trim_matches(['"', '\'']));
    let encoding = label
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .or_else(|| sniff_meta_charset(body))
        .unwrap_or(encoding_rs::UTF_8);
    // `decode` honours a BOM over the declared label and maps malformed
    // sequences to U+FFFD, matching browser behaviour.
    encoding.decode(body).0.into_owned()
}

/// The `<meta charset>` prescan a browser runs over the first KiB of
/// markup; used only when the header carried no charset.
fn sniff_meta_charset(body: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let head = String::from_utf8_lossy(&body[..body.len().min(1024)]).to_ascii_lowercase();
    let from = head.find("charset")?;
    let after = head[from + "charset".len()..].trim_start();
    let after = after.strip_prefix('=')?.trim_start_matches(['"', '\'']);
    let label: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
        .collect();
    encoding_rs::Encoding::for_label(label.as_bytes())
}

/// Classify a page-read error for the `raw_content_status` field. Returns
/// an access category, `too_large`, `robots_blocked`, `render_failed`,
/// `extract_failed`, `fetch_failed` or `unknown`.
pub fn classify_fetch_error(error: &str) -> &'static str {
    if let Some(issue) = AccessIssue::from_message(error) {
        issue.kind()
    } else if error.contains("decoded body limit") || error.contains("body limit") {
        "too_large"
    } else if error.contains("robots.txt") {
        "robots_blocked"
    } else if error.contains("page rendering") || error.contains("page renderer") {
        "render_failed"
    } else if error.contains("no readable text") {
        "extract_failed"
    } else if [
        "answered",
        "could not be fetched",
        "could not be read",
        "took too long",
        "not a text page",
        "not a valid URL",
        "only public",
        "not a PDF",
    ]
    .iter()
    .any(|needle| error.contains(needle))
    {
        "fetch_failed"
    } else {
        "unknown"
    }
}

/// Pages fetched and parsed at the same time at most.
const MAX_CONCURRENT: usize = 4;
/// Time for connecting, redirects and the whole body.
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_REDIRECTS: usize = 5;
/// How long a site's robots.txt is remembered.
const ROBOTS_TTL: Duration = Duration::from_secs(3600);
/// Robots policies are remembered per origin; the cache is capped so a
/// public scrape endpoint walked across many hosts cannot grow it without
/// limit. A full cache of fresh entries simply stops remembering.
const MAX_ROBOTS_HOSTS: usize = 512;

/// Whether an address is globally routable (not loopback, private, link
/// local, shared, multicast, documentation or otherwise reserved).
pub fn is_global(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_global_v4(address),
        IpAddr::V6(address) => is_global_v6(address),
    }
}

fn is_global_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (18..20).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

fn is_global_v6(address: Ipv6Addr) -> bool {
    if let Some(v4) = address.to_ipv4_mapped() {
        return is_global_v4(v4);
    }
    let segments = address.segments();
    let embedded_v4 = |high: u16, low: u16| {
        Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
    };
    match segments[0] {
        // NAT64 (64:ff9b::/96) reaches the embedded IPv4 address.
        0x0064 if segments[1] == 0xff9b && segments[2..6] == [0; 4] => {
            is_global_v4(embedded_v4(segments[6], segments[7]))
        }
        // 6to4 (2002::/16) reaches the embedded IPv4 address.
        0x2002 => is_global_v4(embedded_v4(segments[1], segments[2])),
        // Teredo, benchmarking and other IETF protocol assignments; documentation.
        0x2001 => segments[1] >= 0x0200 && segments[1] != 0x0db8,
        // Only global unicast (2000::/3) is public; this also excludes
        // ::/8 (loopback, unspecified, IPv4-compatible), fc00::/7, fe80::/10
        // and ff00::/8.
        first => (0x2000..0x4000).contains(&first) && first != 0x3fff,
    }
}

/// Whether a URL may be fetched: http(s) and not a literal non-global address.
/// Hostnames are checked when they are resolved.
pub fn is_fetchable(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(address)) => is_global_v4(address),
        Some(url::Host::Ipv6(address)) => is_global_v6(address),
        Some(url::Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            domain != "localhost" && !domain.ends_with(".localhost")
        }
        None => false,
    }
}

struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addresses: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Resolve once, keep only the global addresses from the answer, and pass
/// those exact checked addresses to the connector (no second lookup).
///
/// Split-horizon DNS and carrier-grade NAT commonly mix a public address with
/// a private or shared one for the same name. Rejecting the whole answer made
/// such names unreachable, so non-global entries are dropped instead; the set
/// that is connected to is still fully checked, and an answer with no global
/// address at all is refused.
struct PublicResolver(Arc<dyn Resolve>);

/// A fresh validating resolver for standalone clients (the self-updater):
/// sized so `ClientBuilder::dns_resolver` accepts it without a newtype.
pub(crate) fn public_resolver() -> impl Resolve {
    PublicResolver(Arc::new(SystemResolver))
}

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let answer = self.0.resolve(name);
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = answer.await?.collect();
            let total = addresses.len();
            let addresses: Vec<SocketAddr> = addresses
                .into_iter()
                .filter(|address| is_global(address.ip()))
                .collect();
            let dropped = total - addresses.len();
            if dropped > 0 {
                tracing::warn!(
                    host = %host,
                    dropped,
                    kept = addresses.len(),
                    "ignoring non-public DNS answers"
                );
            }
            if addresses.is_empty() {
                return Err(format!(
                    "DNS answer for {host} contains no public address ({total} address(es))"
                )
                .into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// The validating resolver, with the operator-configured engine hosts allowed
/// to answer with any address.
///
/// A search engine endpoint is trusted configuration: an operator may point it
/// at a service on their own network, so those names are exempt from the
/// global-address rule. Every other name, including a redirect target, is
/// still resolved once and only its global addresses are connected to; an
/// answer with no global address is rejected.
pub(crate) fn validated_resolver(allow: Vec<String>) -> Arc<dyn Resolve> {
    let allow: BTreeSet<String> = allow
        .iter()
        .map(|name| name.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    Arc::new(AllowedResolver {
        inner: Arc::new(PublicResolver(Arc::new(SystemResolver))),
        allow,
    })
}

/// Whether a configured engine endpoint owns this name.
pub(crate) fn is_configured_engine_name(allow: &BTreeSet<String>, name: &str) -> bool {
    allow.contains(&name.trim().trim_end_matches('.').to_ascii_lowercase())
}

struct AllowedResolver {
    inner: Arc<dyn Resolve>,
    allow: BTreeSet<String>,
}

impl Resolve for AllowedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        if is_configured_engine_name(&self.allow, name.as_str()) {
            return Arc::new(SystemResolver).resolve(name);
        }
        self.inner.resolve(name)
    }
}

/// Build the direct-only client shared by untrusted page and media reads.
/// Configured engine endpoints never grant exceptions to this client.
pub(crate) fn public_client(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
) -> Result<(reqwest::Client, bool), String> {
    public_client_with_resolver(outgoing, overrides, Arc::new(SystemResolver))
}

fn public_client_with_resolver(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
    resolver: Arc<dyn Resolve>,
) -> Result<(reqwest::Client, bool), String> {
    public_client_with_redirects(outgoing, overrides, resolver, true)
}

fn public_client_with_redirects(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
    resolver: Arc<dyn Resolve>,
    automatic_redirects: bool,
) -> Result<(reqwest::Client, bool), String> {
    let checked_redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if attempt
            .previous()
            .iter()
            .any(crate::network::url_has_credentials)
            && attempt
                .previous()
                .last()
                .is_some_and(|previous| previous.origin() != attempt.url().origin())
        {
            attempt.error("credentialed requests require same-origin redirects")
        } else if is_fetchable(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("redirect to a non-public address")
        }
    });
    let redirects = if automatic_redirects {
        checked_redirects
    } else {
        reqwest::redirect::Policy::none()
    };
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .referer(false)
        .redirect(redirects)
        .dns_resolver(Arc::new(PublicResolver(resolver)))
        .timeout(FETCH_TIMEOUT)
        .connect_timeout(Duration::from_secs(4))
        .pool_max_idle_per_host(outgoing.pool_connections)
        .pool_idle_timeout(
            Duration::try_from_secs_f64(outgoing.keepalive_expiry)
                .map_err(|_| "invalid outgoing.keepalive_expiry")?,
        )
        .danger_accept_invalid_certs(!outgoing.verify)
        .user_agent(crate::network::identified_user_agent(&outgoing.contact));
    if !outgoing.enable_http2 {
        builder = builder.http1_only();
    }
    // A proxy can resolve names itself and bypass PublicResolver. Disable
    // implicit environment proxies. Explicit proxy configurations fail page
    // reads closed, while search remains available through the proxy.
    let proxy_blocked =
        !outgoing.proxies.is_empty() || outgoing.using_tor_proxy || environment_proxy_configured();
    if let Some(path) = &outgoing.ca_bundle {
        let pem = std::fs::read(path).map_err(|e| format!("cannot read CA bundle: {e}"))?;
        let certificates = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|e| format!("invalid CA bundle: {e}"))?;
        if certificates.is_empty() {
            return Err("CA bundle contains no certificates".into());
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    for (host, address) in overrides {
        builder = builder.resolve(host, *address);
    }
    Ok((
        builder.build().map_err(|error| error.to_string())?,
        proxy_blocked,
    ))
}

/// Direct-only crawler client. Callers validate literal URLs and each redirect.
pub fn public_blocking_client(user_agent: &str) -> Result<reqwest::blocking::Client, String> {
    if environment_proxy_configured() {
        return Err("crawling is unavailable with configured proxies: destination validation requires direct connections".into());
    }
    blocking_client_with_resolver(user_agent, Arc::new(SystemResolver))
}

fn blocking_client_with_resolver(
    user_agent: &str,
    resolver: Arc<dyn Resolve>,
) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicResolver(resolver)))
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(4))
        .user_agent(user_agent)
        .build()
        .map_err(|error| format!("crawler client: {error}"))
}

/// Inject DNS before the production address check; address overrides are only
/// for an owned redirect entry server and bypass DNS deliberately.
#[cfg(test)]
pub(crate) fn test_public_client(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
    resolver: Arc<dyn Resolve>,
) -> reqwest::Client {
    public_client_with_resolver(outgoing, overrides, resolver)
        .unwrap()
        .0
}

/// Headers from the final successful HTTP response, before extraction.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct HttpMetadata {
    pub status_code: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

enum PageBody {
    Text {
        url: reqwest::Url,
        content: String,
        html_media_type: Option<&'static str>,
        selection: crate::content::Selection,
        /// Lower-cased media type without parameters, for structured documents.
        media_type: String,
        /// The response restrictions applicable to the reader's product token.
        x_robots_tag: Option<String>,
        /// `Last-Modified` of the final response, for freshness callers.
        last_modified: Option<String>,
        /// `ETag` of the final response, for conditional re-fetch callers.
        etag: Option<String>,
        /// `Link:` response header values, joined — RFC 8288 pagination
        /// (`rel=next`/`prev`) lives there, never in the markup.
        link_header: Option<String>,
        cache_policy: CachePolicy,
        body_bytes: usize,
    },
    Pdf {
        x_robots_tag: Option<String>,
        bytes: Vec<u8>,
        url: reqwest::Url,
        last_modified: Option<String>,
        etag: Option<String>,
        cache_policy: CachePolicy,
        body_bytes: usize,
    },
    /// A 304: no body, but the response may carry refreshed validators.
    NotModified {
        x_robots_tag: Option<String>,
        url: reqwest::Url,
        last_modified: Option<String>,
        etag: Option<String>,
        cache_policy: Option<CachePolicy>,
    },
}

impl PageBody {
    fn provenance(&self) -> Option<crate::content::ReadProvenance> {
        use crate::content::ReadProvenance;
        match self {
            Self::Text {
                url,
                content,
                media_type,
                selection,
                x_robots_tag,
                ..
            } => {
                let mut provenance = ReadProvenance::new(url, media_type, content, x_robots_tag)?;
                provenance.body_source = selection.source;
                if selection.source == Some(crate::content::BodySource::Markdown) {
                    provenance.source_kind = crate::content::SourceKind::Markdown;
                }
                Some(provenance)
            }
            Self::Pdf {
                url, x_robots_tag, ..
            } => ReadProvenance::new(url, "application/pdf", "", x_robots_tag),
            Self::NotModified { .. } => None,
        }
    }
}

/// A served page with its kind preserved for a caller that wants more than
/// text: markup it parses itself, or PDF bytes it extracts.
pub enum ServedBody {
    Markup {
        http: Option<HttpMetadata>,
        body: String,
        selection: crate::content::Selection,
        x_robots_tag: Option<String>,
        last_modified: Option<String>,
        etag: Option<String>,
        /// `Link:` response header values, joined (RFC 8288 pagination).
        link_header: Option<String>,
    },
    Pdf {
        x_robots_tag: Option<String>,
        http: Option<HttpMetadata>,
        bytes: Vec<u8>,
        last_modified: Option<String>,
        etag: Option<String>,
    },
    /// The validators the caller sent still hold: a 304 carries no body,
    /// only (possibly refreshed) validators.
    NotModified {
        x_robots_tag: Option<String>,
        last_modified: Option<String>,
        etag: Option<String>,
    },
}

/// Validators for a conditional re-fetch (`If-Modified-Since` +
/// `If-None-Match`), from a previous answer's `last_modified`/`etag`.
#[derive(Debug, Clone, Default)]
pub struct ConditionalHeaders {
    pub if_modified_since: Option<String>,
    pub if_none_match: Option<String>,
}

impl ConditionalHeaders {
    /// No conditional headers — the common case.
    pub const NONE: ConditionalHeaders = ConditionalHeaders {
        if_modified_since: None,
        if_none_match: None,
    };

    /// Whether no validators were supplied — an unconditional fetch must
    /// not take a 304 at face value.
    pub fn is_unconditional(&self) -> bool {
        self.if_modified_since.is_none() && self.if_none_match.is_none()
    }

    /// Validate header values from an API caller: bounded, non-empty and
    /// free of control characters — a CR/LF would smuggle extra headers.
    pub fn parse(
        if_modified_since: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<Self, String> {
        fn checked(name: &str, value: Option<&str>) -> Result<Option<String>, String> {
            let Some(value) = value else { return Ok(None) };
            let value = value.trim();
            if value.is_empty() {
                return Err(format!("{name} must not be empty"));
            }
            if value.len() > 256 {
                return Err(format!("{name} must be at most 256 bytes"));
            }
            if value.chars().any(|c| c.is_control()) {
                return Err(format!("{name} must not contain control characters"));
            }
            Ok(Some(value.to_string()))
        }
        Ok(Self {
            if_modified_since: checked("if_modified_since", if_modified_since)?,
            if_none_match: checked("if_none_match", if_none_match)?,
        })
    }

    fn apply(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(value) = &self.if_modified_since {
            request = request.header(reqwest::header::IF_MODIFIED_SINCE, value);
        }
        if let Some(value) = &self.if_none_match {
            request = request.header(reqwest::header::IF_NONE_MATCH, value);
        }
        request
    }
}

/// Extracted page text and whether the readable source exceeded the limit.
pub use crate::fetch::FetchedPage as PageContent;

fn cache_policy(headers: &reqwest::header::HeaderMap) -> Option<CachePolicy> {
    let mut policy = CachePolicy::default();
    let mut values = headers
        .get_all(reqwest::header::CACHE_CONTROL)
        .iter()
        .peekable();
    values.peek()?;
    for directive in values
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let (name, value) = directive.split_once('=').unwrap_or((directive, ""));
        match name.trim().to_ascii_lowercase().as_str() {
            "no-store" | "private" | "no-cache" => policy.prohibited = true,
            "max-age" => {
                let age = Duration::from_secs(value.trim().trim_matches('"').parse().unwrap_or(0));
                policy.max_age = Some(policy.max_age.map_or(age, |previous| age.min(previous)));
            }
            _ => {}
        }
    }
    Some(policy)
}

/// An access screen served at /robots.txt is not an empty policy. Some
/// intermediaries return login pages with status 200 and even text/plain.
pub fn robots_policy(
    status: u16,
    headers: &reqwest::header::HeaderMap,
    body: &[u8],
    product: &str,
) -> crate::robots::Robots {
    use crate::robots::Robots;
    if AccessIssue::challenged(headers) || headers.contains_key(reqwest::header::CONTENT_RANGE) {
        return Robots::deny_all();
    }
    let text = String::from_utf8_lossy(body);
    if (200..300).contains(&status) {
        let content = text.trim_start_matches('\u{feff}').trim_start();
        // Hosts sometimes label even valid directives and empty policies
        // as text/html. Check for actual markup after comments and whitespace.
        let markup = content.lines().any(|line| {
            let line = line.split('#').next().unwrap_or_default().trim_start();
            line.starts_with('<')
                || line
                    .split_once('<')
                    .is_some_and(|(_, tag)| tag.contains('>'))
        });
        if markup || AccessIssue::in_text(content).is_some() {
            return Robots::deny_all();
        }
    }
    Robots::from_response(status, &text, product)
}

/// Shared cache limit for CLI and direct robots policies. Never cache a failure.
pub fn robots_cache_ttl(status: u16, headers: &reqwest::header::HeaderMap) -> Duration {
    let cache = cache_policy(headers).unwrap_or_default();
    if cache.prohibited || !matches!(status, 200 | 204 | 404 | 410) {
        return Duration::ZERO;
    }
    cache.max_age.unwrap_or(ROBOTS_TTL).min(ROBOTS_TTL)
}

fn response_content_type(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("text/html")
        .to_ascii_lowercase()
}

async fn checked_text(
    url: &reqwest::Url,
    content_type: &str,
    bytes: &[u8],
) -> Result<(String, crate::crawl::Directives), FetchError> {
    let content = decode_text(bytes, content_type);
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if matches!(
        media_type,
        "text/plain" | "text/markdown" | "text/x-markdown"
    ) && let Some(issue) = AccessIssue::in_text(&content)
    {
        return Err(FetchError::Access(issue));
    }
    if matches!(media_type, "text/html" | "application/xhtml+xml")
        || matches!(
            media_type,
            "text/plain" | "text/markdown" | "text/x-markdown" | "application/octet-stream"
        ) && content.trim_start().starts_with('<')
    {
        return super::access::inspect_html(url, content).await;
    }
    Ok((content, crate::crawl::Directives::default()))
}

fn accepts_text_media_type(media_type: &str, markup: bool) -> bool {
    media_type.starts_with("text/")
        || media_type.ends_with("+xml")
        || media_type.ends_with("+json")
        || matches!(media_type, "application/json" | "application/xml")
        || (markup && media_type == "application/octet-stream")
}

fn served_page_from_body(body: &PageBody, fetched_at: String) -> Option<ServedPage> {
    match body {
        PageBody::Text {
            url,
            content,
            media_type,
            x_robots_tag,
            last_modified,
            etag,
            link_header,
            ..
        } => Some(ServedPage {
            body: ServedPageBody::Text(content.clone()),
            etag: etag.clone(),
            last_modified: last_modified.clone(),
            media_type: media_type.clone(),
            final_url: url.to_string(),
            fetched_at,
            x_robots_tag: x_robots_tag.clone(),
            link_header: link_header.clone(),
            redirect_hops: 0,
        }),
        PageBody::Pdf {
            bytes,
            x_robots_tag,
            url,
            last_modified,
            etag,
            ..
        } => Some(ServedPage {
            body: ServedPageBody::Pdf(bytes.clone()),
            etag: etag.clone(),
            last_modified: last_modified.clone(),
            media_type: "application/pdf".into(),
            final_url: url.to_string(),
            fetched_at,
            x_robots_tag: x_robots_tag.clone(),
            link_header: None,
            redirect_hops: 0,
        }),
        PageBody::NotModified { .. } => None,
    }
}

fn page_body_from_served(page: &ServedPage, metadata: &CacheMetadata) -> PageBody {
    let html_media_type = match page.media_type.as_str() {
        "text/html" => Some("text/html"),
        "application/xhtml+xml" => Some("application/xhtml+xml"),
        _ => None,
    };
    match &page.body {
        ServedPageBody::Text(content) => PageBody::Text {
            url: reqwest::Url::parse(&page.final_url).expect("cache stores valid final URLs"),
            content: content.clone(),
            selection: Default::default(),
            html_media_type,
            media_type: page.media_type.clone(),
            x_robots_tag: page.x_robots_tag.clone(),
            last_modified: page.last_modified.clone(),
            etag: page.etag.clone(),
            link_header: page.link_header.clone(),
            cache_policy: metadata.policy,
            body_bytes: metadata.body_bytes,
        },
        ServedPageBody::Pdf(bytes) => PageBody::Pdf {
            bytes: bytes.clone(),
            x_robots_tag: page.x_robots_tag.clone(),
            url: reqwest::Url::parse(&page.final_url).expect("cache stores valid final URLs"),
            last_modified: page.last_modified.clone(),
            etag: page.etag.clone(),
            cache_policy: metadata.policy,
            body_bytes: metadata.body_bytes,
        },
    }
}

const MAX_EXTRACTED_PAGES: usize = 8;
const MAX_EXTRACTED_ENTRY_BYTES: usize = 1024 * 1024;

struct ExtractedPage {
    key: String,
    max_chars: usize,
    content: PageContent,
    validity: Validity,
}

/// What a session-cached extraction depends on.
enum Validity {
    /// Lives as long as the page-cache entry it was extracted from.
    Generation(Arc<()>),
    /// The page cache holds no redirected page: every requested URL must
    /// still be permitted whenever the text is reused.
    Redirected {
        chain: Vec<reqwest::Url>,
        expires_at: Instant,
        /// Storing needs the key's epoch to be unchanged since the fetch.
        epoch: u64,
    },
    External {
        expires_at: Instant,
    },
}

#[derive(Debug)]
pub(crate) enum FetchError {
    Access(AccessIssue),
    Upstream {
        status: reqwest::StatusCode,
        retry_hint: String,
    },
    Other(String),
}

impl FetchError {
    fn upstream(response: &reqwest::Response) -> Self {
        // Keep the site's hint when the requested wait exceeded our cap.
        let retry_hint = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                let hint: String = value.trim().chars().take(30).collect();
                format!("; the site asks to retry after {hint}")
            })
            .unwrap_or_default();
        Self::Upstream {
            status: response.status(),
            retry_hint,
        }
    }
}

impl From<String> for FetchError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for FetchError {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}

impl From<FetchError> for String {
    fn from(error: FetchError) -> Self {
        match error {
            FetchError::Access(issue) => issue.to_string(),
            FetchError::Upstream { status, retry_hint } => {
                let answer = format!("the page answered {status}{retry_hint}");
                if let Some(issue) = AccessIssue::for_status(status.as_u16()) {
                    format!("{answer}. {issue}")
                } else {
                    answer
                }
            }
            FetchError::Other(message) => message,
        }
    }
}

/// Keep the key locked until we know the rendered document is usable.
struct PendingPage {
    key: String,
    page: ServedPage,
    metadata: CacheMetadata,
    _guard: super::cache::FetchGuard,
}

/// One answered page request, straight from its origin or the page cache.
struct Fetched {
    body: PageBody,
    http: Option<HttpMetadata>,
    initial_response: Option<InitialResponse>,
    pending: Option<Box<PendingPage>>,
    /// A checked HTML HEAD response has no static body to fall back to.
    probe: bool,
    hops: u16,
    /// Every requested URL in order; empty when the page cache has the body.
    chain: Vec<reqwest::Url>,
    /// Earliest end of freshness over all hops, from each response's receipt.
    expires_at: Instant,
    /// When the body left its origin or was last revalidated.
    fetched_at: String,
    /// Set when the page cache holds this body for reuse.
    generation: Option<Arc<()>>,
    /// The key's epoch before the first request, plus this fetch's own bump.
    epoch: u64,
}

/// A page read before extraction, or the session's earlier extraction of it.
enum ReadOutcome {
    Extracted(PageContent),
    Fetched(Box<Fetched>),
}

/// Keys sharing a slot only cost each other a skipped store.
const EPOCH_SLOTS: usize = 32;

/// The session's extractions, least recently used first.
#[derive(Default)]
struct ExtractedPages {
    entries: VecDeque<ExtractedPage>,
    /// Invalidations per key slot, so that a read overtaken by one cannot
    /// restore the entry it removed.
    epochs: [u64; EPOCH_SLOTS],
}

impl ExtractedPages {
    fn epoch(&mut self, key: &str) -> &mut u64 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        &mut self.epochs[hasher.finish() as usize % EPOCH_SLOTS]
    }
}

type ExtractedCache = Arc<Mutex<ExtractedPages>>;

/// robots.txt policies by site, with their expiry times.
type RobotsCache = HashMap<String, (Instant, Arc<crate::robots::Robots>)>;

#[derive(Clone)]
pub(crate) struct FetchScope {
    pub origin: url::Origin,
    pub include: Vec<regex::Regex>,
    pub exclude: Vec<regex::Regex>,
}

impl From<&reqwest::Url> for FetchScope {
    fn from(origin: &reqwest::Url) -> Self {
        Self {
            origin: origin.origin(),
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

impl FetchScope {
    pub(super) fn permits_path(&self, url: &reqwest::Url) -> bool {
        if self.include.is_empty() && self.exclude.is_empty() {
            return true;
        }
        crate::crawl::admitted_path(url, &self.include, &self.exclude)
            && crate::crawl::normalize_url(url.as_str())
                .and_then(|target| reqwest::Url::parse(&target).ok())
                .is_some_and(|target| {
                    crate::crawl::admitted_path(&target, &self.include, &self.exclude)
                })
    }
}

struct FetchValidators<'a> {
    conditional: &'a ConditionalHeaders,
    cache_key: Option<&'a str>,
    probe: bool,
}

/// Hop and cache information captured before reading the bounded body.
struct Opened {
    response: reqwest::Response,
    redirects: u16,
    chain: Vec<reqwest::Url>,
    epoch: u64,
    policy: Option<CachePolicy>,
    combined_policy: CachePolicy,
    expires_at: Instant,
    probe: bool,
}

/// A caller-selected source is checked afresh, with no automatic retry or
/// redirect back to the address for which an alternative was requested.
#[derive(Clone)]
struct ExplicitRead {
    excluded: Option<String>,
}

/// Fetches pages and caches their extracted text.
#[derive(Clone)]
pub struct PageReader {
    client: reqwest::Client,
    /// Page requests follow redirects manually so every hop can be checked
    /// against robots.txt and, for /crawl, the seed origin.
    page_client: reqwest::Client,
    permits: Arc<tokio::sync::Semaphore>,
    /// Validated served responses, isolated from the engine HTTP cache.
    page_cache: PageCache,
    extracted: ExtractedCache,
    proxy_blocked: bool,
    verify_tls: bool,
    /// robots.txt per origin (scheme, host and port), kept for at most an hour.
    robots: Arc<Mutex<RobotsCache>>,
    pacing: Arc<super::pacing::Pacing>,
    explicit: Option<ExplicitRead>,
    /// Optional external backend, such as a provider API. `None` keeps the
    /// direct fetcher.
    source: Option<Arc<dyn crate::fetch::PageSource>>,
    renderer_command: Arc<[String]>,
    render_route: super::render::Route,
    renderer_fallback: crate::settings::PageRendererFallback,
    /// Decoded body bytes read from one page at most (configurable).
    max_body_bytes: usize,
}

impl PageReader {
    pub(crate) fn isolated_cache(&self) -> Self {
        Self {
            robots: Arc::default(),
            ..self.isolated_page_cache()
        }
    }

    pub(crate) fn isolated_page_cache(&self) -> Self {
        Self {
            page_cache: PageCache::new(self.page_cache.max_bytes(), self.page_cache.ttl()),
            extracted: ExtractedCache::default(),
            ..self.clone()
        }
    }

    /// Keep the shared host pacing and robots policy. Only the caller's
    /// explicit URL is selected, any alternative is a separate request.
    pub(crate) fn explicit_read(&self, excluded: Option<&str>) -> Self {
        Self {
            explicit: Some(ExplicitRead {
                excluded: excluded.and_then(crate::crawl::normalize_url),
            }),
            ..self.clone()
        }
    }

    /// Auxiliary probes must not invoke an operator's paid page backend.
    pub(crate) fn is_direct(&self) -> bool {
        self.source.is_none()
    }

    #[cfg(test)]
    pub(crate) fn with_test_client(mut self, client: reqwest::Client) -> Self {
        self.page_client = client.clone();
        self.client = client;
        self.proxy_blocked = false;
        self
    }

    /// A reader using the outgoing settings' TLS, HTTP/2 and proxy choices.
    /// `overrides` pin hostnames to addresses without checks; tests use it
    /// to serve pages from loopback.
    pub fn new(
        outgoing: &crate::settings::Outgoing,
        overrides: &[(String, SocketAddr)],
    ) -> Result<Self, String> {
        let (client, proxy_blocked) = public_client(outgoing, overrides)?;
        let (page_client, _) =
            public_client_with_redirects(outgoing, overrides, Arc::new(SystemResolver), false)?;
        Ok(Self {
            client,
            page_client,
            proxy_blocked,
            verify_tls: outgoing.verify,
            renderer_command: Arc::from([]),
            render_route: super::render::Route::AfterFetch,
            permits: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT)),
            page_cache: PageCache::default(),
            extracted: ExtractedCache::default(),
            robots: Arc::new(Mutex::new(HashMap::new())),
            pacing: Arc::default(),
            explicit: None,
            source: None,
            renderer_fallback: crate::settings::PageRendererFallback::default(),
            max_body_bytes: MAX_BODY_BYTES,
        })
    }

    /// A reader with the backend selected by `[fetch]`. Provider-specific code
    /// lives in [`crate::fetch`], not in this module.
    pub fn from_settings(
        outgoing: &crate::settings::Outgoing,
        fetch: &crate::settings::FetchSettings,
        overrides: &[(String, SocketAddr)],
    ) -> Result<Self, String> {
        Ok(Self::new(outgoing, overrides)?
            .with_source(crate::fetch::from_settings(fetch, outgoing)?))
    }

    /// Replace the optional external backend. `None` keeps the direct fetcher.
    pub fn with_source(mut self, source: Option<Arc<dyn crate::fetch::PageSource>>) -> Self {
        self.source = source;
        self.extracted = ExtractedCache::default();
        self
    }

    /// Applies the configured cache expiry to the shared page reader.
    pub fn with_cache_ttl(self, ttl: Duration) -> Self {
        let max_bytes = self.page_cache.max_bytes();
        self.with_page_cache(PageCache::new(max_bytes, ttl))
    }

    /// Replace the validated page cache, primarily for bounded-cache tests.
    pub fn with_page_cache(mut self, cache: super::cache::PageCache) -> Self {
        self.page_cache = cache;
        self.extracted = ExtractedCache::default();
        self
    }

    pub fn page_cache(&self) -> super::cache::PageCache {
        self.page_cache.clone()
    }

    /// Empty commands keep static HTML extraction.
    pub fn with_renderer(
        mut self,
        command: Vec<String>,
        fallback: crate::settings::PageRendererFallback,
    ) -> Self {
        self.render_route = super::render::Route::configure(&command);
        self.renderer_command = command.into();
        self.extracted = ExtractedCache::default();
        self.renderer_fallback = fallback;
        self
    }

    /// Cap the decoded body bytes read from one page. Values are bounded
    /// between 1 byte and [`MAX_BODY_BYTES_MAX`]; the default is
    /// [`MAX_BODY_BYTES`].
    pub fn with_max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes.clamp(1, MAX_BODY_BYTES_MAX);
        self.extracted = ExtractedCache::default();
        self
    }

    /// The readable text of a page, up to `max_chars` characters (with a
    /// trailing '…' when there was more), or an explanation.
    pub async fn text(&self, url: &str, max_chars: usize) -> Result<Arc<str>, String> {
        Ok(self.read(url, max_chars).await?.text)
    }

    /// Fetch and extract a page. `source_truncated` is set when readable text
    /// exceeded `max_chars`; callers can keep it distinct from output slicing.
    pub async fn read(&self, url: &str, max_chars: usize) -> Result<PageContent, String> {
        self.read_with_language(url, max_chars, &AcceptLanguage::default())
            .await
    }

    /// Read a language variant. The same preference must be used when paging.
    pub async fn read_with_language(
        &self,
        url: &str,
        max_chars: usize,
        language: &AcceptLanguage,
    ) -> Result<PageContent, String> {
        if self.source.is_some() && language.as_str().is_some() {
            return Err("accept_language requires the direct page fetch provider".into());
        }
        if self.source.is_none() && self.proxy_blocked {
            return Err("page reads are unavailable with configured proxies: destination validation requires direct connections".into());
        }
        let parsed = reqwest::Url::parse(url).map_err(|_| "not a valid URL".to_string())?;
        if !is_fetchable(&parsed) {
            return Err("only public http(s) pages can be read".into());
        }
        let key = PageCache::key(&parsed, language.as_str());
        if let Some(source) = &self.source {
            if let Some(page) = self.extracted_page(&key, max_chars, None) {
                return Ok(page);
            }
            let _permit = self.acquire_fetch_permit().await?;
            let mut page = source.fetch(&parsed, max_chars).await?;
            page.fetched_at
                .get_or_insert_with(crate::evidence::now_rfc3339);
            let expires_at = self.expiry(Instant::now(), None);
            self.store_extracted(key, max_chars, &page, Validity::External { expires_at });
            return Ok(page);
        }
        // Revalidating a cached redirect may fetch robots.txt for every hop, so
        // it shares one deadline with the fetch it can fall back to.
        let mut permit = None;
        let outcome = tokio::time::timeout(FETCH_TIMEOUT, async {
            if let Some(page) = self.permitted_redirected_page(&key, max_chars).await? {
                return Ok(ReadOutcome::Extracted(page));
            }
            // The direct fetch checks robots.txt on the initial URL and every
            // redirect before sending a page request.
            self.fetch_cached(
                parsed.clone(),
                language,
                false,
                None,
                &ConditionalHeaders::NONE,
                &mut permit,
            )
            .await
            .map(|fetched| ReadOutcome::Fetched(Box::new(fetched)))
        })
        .await
        .map_err(|_| "the page took too long to load".to_string())??;
        let mut fetched = match outcome {
            ReadOutcome::Extracted(page) => return Ok(page),
            ReadOutcome::Fetched(fetched) => *fetched,
        };
        if let Some(generation) = &fetched.generation
            && let Some(page) = self.extracted_page(&key, max_chars, Some(generation))
        {
            // A 304 renews the page while its extracted text stays valid.
            let fetched_at = Some(crate::evidence::normalize_timestamp(&fetched.fetched_at));
            let mut provenance = page.provenance;
            if let Some(previous) = &mut provenance
                && let Some(current) = fetched.body.provenance()
            {
                previous.restrictions = current.restrictions;
            }
            return Ok(PageContent {
                fetched_at,
                provenance,
                ..page
            });
        }
        let render_error = self
            .render_fetched(&mut fetched, parsed, language, false, None, &mut permit)
            .await?;
        let Fetched {
            body,
            hops,
            chain,
            expires_at,
            fetched_at,
            generation,
            epoch,
            ..
        } = fetched;
        let fetched_at = Some(crate::evidence::normalize_timestamp(&fetched_at));
        let provenance = body.provenance();
        let prohibited = match &body {
            PageBody::Text { cache_policy, .. } | PageBody::Pdf { cache_policy, .. } => {
                cache_policy.prohibited
            }
            PageBody::NotModified { .. } => true,
        };
        let (text, source_truncated) = match body {
            PageBody::Text {
                content,
                html_media_type,
                media_type,
                selection,
                ..
            } => tokio::task::spawn_blocking(move || {
                if html_media_type.is_some() {
                    let page = selection.parse(&content)?;
                    let text = page.text(max_chars);
                    let truncated = text.chars().count() > max_chars;
                    Ok::<_, String>((text, truncated))
                } else {
                    let document =
                        crate::content::render_document(&media_type, &content, max_chars);
                    Ok((document.markdown, document.truncated))
                }
            })
            .await
            .map_err(|error| error.to_string())??,
            PageBody::Pdf { bytes, .. } => {
                let text = super::pdf::extract(bytes, max_chars).await?;
                let truncated = text.chars().count() > max_chars;
                (text, truncated)
            }
            // `read` sends no validators, so a 304 is the server misbehaving.
            PageBody::NotModified { .. } => {
                return Err("the page answered 304 Not Modified".into());
            }
        };
        if text.is_empty() {
            return Err("the page has no readable text".into());
        }
        let text: Arc<str> = text.into();
        let content = PageContent {
            provenance,
            source_truncated,
            text,
            status: render_error.as_ref().map(|_| "render_failed".to_owned()),
            error: render_error,
            fetched_at,
        };
        if let Some(generation) = generation {
            let validity = Validity::Generation(generation);
            self.store_extracted(key, max_chars, &content, validity);
        } else if hops > 0 && !prohibited {
            // A direct page without a generation was refused by the page cache.
            let validity = Validity::Redirected {
                chain,
                expires_at,
                epoch,
            };
            self.store_extracted(key, max_chars, &content, validity);
        }
        Ok(content)
    }

    /// When a response received at `received` stops being fresh.
    fn expiry(&self, received: Instant, max_age: Option<Duration>) -> Instant {
        let ttl = self.page_cache.ttl();
        let lifetime = max_age.map_or(ttl, |age| age.min(ttl));
        received.checked_add(lifetime).unwrap_or(received)
    }

    /// The session's text of a redirected page, while it is fresh and every
    /// hop is still a public address that robots.txt lets us read.
    async fn permitted_redirected_page(
        &self,
        key: &str,
        max_chars: usize,
    ) -> Result<Option<PageContent>, String> {
        let Some((page, chain, expires_at)) = self.extracted_redirected_page(key, max_chars) else {
            return Ok(None);
        };
        let _permit = self.acquire_fetch_permit().await?;
        for hop in &chain {
            if let Err(error) = self.check_robots(hop).await {
                self.remove_extracted(key);
                return Err(error);
            }
        }
        // Waiting for robots.txt may have outlived the entry.
        Ok((Instant::now() < expires_at).then_some(page))
    }

    fn extracted_redirected_page(
        &self,
        key: &str,
        max_chars: usize,
    ) -> Option<(PageContent, Vec<reqwest::Url>, Instant)> {
        if self.page_cache.ttl().is_zero() {
            return None;
        }
        let now = Instant::now();
        let mut extracted = self.lock_extracted();
        let cache = &mut extracted.entries;
        let position = cache.iter().position(|entry| {
            entry.key == key
                && entry.max_chars == max_chars
                && matches!(&entry.validity,
                    Validity::Redirected { expires_at, .. } if now < *expires_at)
        })?;
        let entry = cache.remove(position)?;
        let result = match &entry.validity {
            Validity::Redirected {
                chain, expires_at, ..
            } => Some((entry.content.clone(), chain.clone(), *expires_at)),
            _ => None,
        };
        cache.push_back(entry);
        result
    }

    fn extracted_page(
        &self,
        key: &str,
        max_chars: usize,
        generation: Option<&Arc<()>>,
    ) -> Option<PageContent> {
        let mut extracted = self.lock_extracted();
        let cache = &mut extracted.entries;
        let position = cache.iter().position(|entry| {
            entry.key == key
                && entry.max_chars == max_chars
                && match (&entry.validity, generation) {
                    (Validity::Generation(saved), Some(current)) => Arc::ptr_eq(saved, current),
                    (Validity::External { expires_at }, None) => Instant::now() < *expires_at,
                    _ => false,
                }
        })?;
        let entry = cache.remove(position)?;
        let content = entry.content.clone();
        cache.push_back(entry);
        Some(content)
    }

    fn store_extracted(
        &self,
        key: String,
        max_chars: usize,
        content: &PageContent,
        validity: Validity,
    ) {
        if key.len() + content.text.len() > MAX_EXTRACTED_ENTRY_BYTES
            || self.page_cache.ttl().is_zero()
            || content.status.is_some()
            || content.error.is_some()
        {
            return;
        }
        let mut extracted = self.lock_extracted();
        let reusable = match &validity {
            Validity::Generation(generation) => self
                .page_cache
                .lookup(&key, true)
                .is_some_and(|(_, metadata)| Arc::ptr_eq(generation, &metadata.generation)),
            Validity::Redirected {
                expires_at, epoch, ..
            } => Instant::now() < *expires_at && *extracted.epoch(&key) == *epoch,
            Validity::External { expires_at } => Instant::now() < *expires_at,
        };
        if !reusable {
            return;
        }
        let cache = &mut extracted.entries;
        cache.retain(|entry| entry.key != key || entry.max_chars != max_chars);
        if cache.len() == MAX_EXTRACTED_PAGES {
            cache.pop_front();
        }
        cache.push_back(ExtractedPage {
            key,
            max_chars,
            content: content.clone(),
            validity,
        });
    }

    /// The served body before text extraction, for callers that parse it.
    ///
    /// The same reachability checks as [`Self::read`] apply: public URL,
    /// robots.txt and the configured body cap. The raw response cache is
    /// validated before rendering, so a hit is still the page as served rather
    /// than a rendered variant. XML sitemaps and structured documents are
    /// accepted. PDF bodies and external page providers are refused: neither carries
    /// markup these callers parse.
    pub async fn raw(&self, url: &str) -> Result<String, String> {
        self.raw_resolved(url, &AcceptLanguage::default())
            .await
            .map(|(body, _final_url)| body)
    }

    /// Like [`raw`](Self::raw), but also reports the address the page was
    /// finally served from. Redirects are followed hop by hop, so markup
    /// fetched through one resolves `<a href>` relative to the *final* URL —
    /// callers that read links or label the answer must use it rather than
    /// the requested URL. `language` sets the Accept-Language preference.
    pub async fn raw_resolved(
        &self,
        url: &str,
        language: &AcceptLanguage,
    ) -> Result<(String, String), String> {
        self.raw_resolved_with_origin(url, None, language)
            .await
            .map(|(body, final_url, _)| (body, final_url))
    }

    pub(crate) async fn raw_resolved_with_origin(
        &self,
        url: &str,
        origin: Option<FetchScope>,
        language: &AcceptLanguage,
    ) -> Result<(String, String, Option<String>), String> {
        match self
            .fetch_served(url, origin, language, &ConditionalHeaders::NONE)
            .await?
            .body
        {
            PageBody::Text {
                content,
                url: final_url,
                x_robots_tag,
                ..
            } => Ok((content, final_url.to_string(), x_robots_tag)),
            PageBody::Pdf { .. } => Err("the page is a PDF, not markup".into()),
            PageBody::NotModified { .. } => Err("the page answered 304 Not Modified".into()),
        }
    }

    /// The served body of a page for `/scrape`: markup to parse, or PDF
    /// bytes to extract — with the address it was finally served from and
    /// how many redirects led there.
    /// The same reachability checks as [`Self::raw`] apply.
    pub async fn served_resolved(
        &self,
        url: &str,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<(ServedBody, String, u16), String> {
        self.served_resolved_with_origin(url, None, language, conditional)
            .await
            .map(|(body, url, hops, _)| (body, url, hops))
            .map_err(String::from)
    }

    /// Like [`served_resolved`](Self::served_resolved) but every redirect
    /// hop must stay within `origin` — the /crawl boundary rule.
    pub async fn served_resolved_same_origin(
        &self,
        url: &str,
        origin: &reqwest::Url,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<(ServedBody, String, u16), String> {
        self.served_resolved_with_origin(url, Some(origin.into()), language, conditional)
            .await
            .map(|(body, url, hops, _)| (body, url, hops))
            .map_err(String::from)
    }

    /// Reports when the served body was fetched or last revalidated.
    pub(crate) async fn served_resolved_with_origin(
        &self,
        url: &str,
        origin: Option<FetchScope>,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<(ServedBody, String, u16, String), FetchError> {
        let Fetched {
            body,
            http,
            hops,
            fetched_at,
            ..
        } = self
            .fetch_served(url, origin, language, conditional)
            .await?;
        let (served, url) = match body {
            PageBody::Text {
                content,
                url: final_url,
                x_robots_tag,
                selection,
                last_modified,
                etag,
                link_header,
                ..
            } => (
                ServedBody::Markup {
                    http,
                    body: content,
                    selection,
                    x_robots_tag,
                    last_modified,
                    etag,
                    link_header,
                },
                final_url,
            ),
            PageBody::Pdf {
                bytes,
                url,
                x_robots_tag,
                last_modified,
                etag,
                ..
            } => (
                ServedBody::Pdf {
                    http,
                    x_robots_tag,
                    bytes,
                    last_modified,
                    etag,
                },
                url,
            ),
            PageBody::NotModified {
                url,
                x_robots_tag,
                last_modified,
                etag,
                ..
            } => (
                ServedBody::NotModified {
                    x_robots_tag,
                    last_modified,
                    etag,
                },
                url,
            ),
        };
        Ok((served, url.to_string(), hops, fetched_at))
    }

    async fn fetch_served(
        &self,
        url: &str,
        origin: Option<FetchScope>,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<Fetched, FetchError> {
        if self.source.is_some() {
            return Err("raw reads require the direct page fetch provider".into());
        }
        if self.proxy_blocked {
            return Err("page reads are unavailable with configured proxies: destination validation requires direct connections".into());
        }
        let parsed = reqwest::Url::parse(url).map_err(|_| "not a valid URL".to_string())?;
        if !is_fetchable(&parsed) {
            return Err("only public http(s) pages can be read".into());
        }
        let mut permit = None;
        let mut fetched = tokio::time::timeout(
            FETCH_TIMEOUT,
            self.fetch_cached(
                parsed.clone(),
                language,
                true,
                origin.clone(),
                conditional,
                &mut permit,
            ),
        )
        .await
        .map_err(|_| "the page took too long to load".to_string())??;
        if let Some(error) = self
            .render_fetched(&mut fetched, parsed, language, true, origin, &mut permit)
            .await?
        {
            tracing::warn!("page rendering failed; serving the static markup instead: {error}");
        }
        Ok(fetched)
    }

    /// Both read_page and /scrape render after validation. Never cache a HEAD
    /// probe as if it were a body, or hand empty markup to a static fallback.
    async fn render_fetched<'a>(
        &'a self,
        fetched: &mut Fetched,
        requested: reqwest::Url,
        language: &AcceptLanguage,
        markup: bool,
        origin: Option<FetchScope>,
        permit: &mut Option<tokio::sync::SemaphorePermit<'a>>,
    ) -> Result<Option<String>, FetchError> {
        if let PageBody::Text {
            url,
            content,
            html_media_type,
            media_type,
            cache_policy,
            selection,
            x_robots_tag,
            ..
        } = &mut fetched.body
        {
            *selection = crate::content::Selection::response(media_type, url, content);
            let Some(media_type) = html_media_type else {
                return Ok(None);
            };
            let automatic = matches!(self.render_route, super::render::Route::Prefixes(_));
            if !fetched.probe && (automatic || self.renderer_command.is_empty()) {
                let raw = std::mem::take(content);
                let base = url.clone();
                let (raw, chosen) = crate::content::run_parser(move || {
                    let chosen = crate::content::selection::automatic(&base, &raw)?;
                    Ok::<_, String>((raw, chosen))
                })
                .await??;
                *content = raw;
                if let Some(chosen) = chosen {
                    *selection = chosen;
                    if let Some(pending) = fetched.pending.take() {
                        fetched.generation =
                            self.store_page(&pending.key, pending.page, pending.metadata);
                    }
                    return Ok(None);
                }
            }
            if self.renderer_command.is_empty() {
                return Ok(None);
            }
            match super::render::render(
                self,
                origin.clone(),
                &self.renderer_command,
                RenderInput {
                    url: url.to_string(),
                    content_type: media_type,
                    html: (!fetched.probe).then(|| content.clone()),
                    needs_render: (automatic && !fetched.probe).then_some(true),
                    initial_response: fetched.initial_response.take(),
                    max_bytes: self.max_body_bytes,
                },
                language,
            )
            .await
            {
                Ok(super::render::Output::Blocked(issue)) => return Err(FetchError::Access(issue)),
                Ok(super::render::Output::Html(rendered, mut directives, observed)) => {
                    let (rendered, rendered_rules) =
                        super::access::inspect_html(url, rendered).await?;
                    directives.merge(rendered_rules);
                    *selection = crate::content::Selection::browser(observed);
                    *content = rendered;
                    // The initial response carries its meta rules even when
                    // a script removes the tag before the rendered snapshot.
                    if let Some(tags) = x_robots_tag.as_deref() {
                        directives.merge(crate::crawl::header_directives(
                            tags,
                            crate::crawl::WEB_AGENT,
                        ));
                    }
                    *x_robots_tag = directives.label();
                    if directives.noindex {
                        cache_policy.prohibited = true;
                        self.discard_response(url, language);
                    } else if let Some(pending) = fetched.pending.take() {
                        fetched.generation =
                            self.store_page(&pending.key, pending.page, pending.metadata);
                    }
                }
                Err(error)
                    if self.renderer_fallback == crate::settings::PageRendererFallback::Static =>
                {
                    if fetched.probe {
                        // Redo the checked request as a GET, without another render attempt.
                        *fetched = tokio::time::timeout(
                            FETCH_TIMEOUT,
                            self.fetch(
                                requested,
                                language,
                                markup,
                                origin,
                                FetchValidators {
                                    conditional: &ConditionalHeaders::NONE,
                                    cache_key: None,
                                    probe: false,
                                },
                                permit,
                            ),
                        )
                        .await
                        .map_err(|_| "the page took too long to load".to_string())??;
                    }
                    return Ok(Some(error.chars().take(200).collect()));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }

    /// The pause the site's robots.txt asks for between two requests, when
    /// it asks for one (`Crawl-delay`, matched for this reader's agent).
    ///
    /// Destination validation runs before the robots fetch like every page
    /// read: a crawl seed must never trigger an unchecked request.
    pub async fn crawl_delay(&self, url: &str) -> Option<Duration> {
        if self.proxy_blocked {
            return None;
        }
        let parsed = reqwest::Url::parse(url).ok()?;
        if !is_fetchable(&parsed) {
            return None;
        }
        self.fetch_robots(&parsed).await.ok()?.crawl_delay()
    }

    /// Check the navigation before handing it to the sandbox, which validates
    /// DNS, redirects and subresources at request time.
    pub(crate) async fn check_browser_target(
        &self,
        target: &str,
    ) -> Result<(reqwest::Url, Arc<crate::robots::Robots>), String> {
        let url = reqwest::Url::parse(target).map_err(|_| "invalid browser URL")?;
        if self.proxy_blocked
            || target.len() > 4096
            || !is_fetchable(&url)
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("browser requires a public HTTP(S) URL without credentials".into());
        }
        let policy = self
            .checked_policy(&url, "browser target disallowed by robots.txt")
            .await?;
        Ok((url, policy))
    }

    pub(crate) async fn browser_policy(
        &self,
        target: &str,
        document_only: bool,
    ) -> Result<serde_json::Value, String> {
        let (url, policy) = self.check_browser_target(target).await?;
        self.pacing
            .reserve(&url, policy.crawl_delay().unwrap_or_default())
            .await?;
        Ok(policy.browser_policy(url.origin(), document_only))
    }

    async fn checked_policy(
        &self,
        url: &reqwest::Url,
        denied: &str,
    ) -> Result<Arc<crate::robots::Robots>, String> {
        let policy = self.fetch_robots(url).await?;
        let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
        if !policy.allowed(target) {
            return Err(denied.into());
        }
        Ok(policy)
    }

    async fn check_robots(&self, url: &reqwest::Url) -> Result<Arc<crate::robots::Robots>, String> {
        self.checked_policy(
            url,
            "the site's robots.txt asks automated tools not to read this page",
        )
        .await
    }

    async fn prepare_request(&self, url: &reqwest::Url) -> Result<(), String> {
        if let Some(read) = &self.explicit {
            if crate::network::url_has_credentials(url) || url.as_str().len() > 4096 {
                return Err("redirect to an invalid source URL".into());
            }
            if read.excluded.is_some() && read.excluded == crate::crawl::normalize_url(url.as_str())
            {
                return Err("redirect back to the original source".into());
            }
        }
        let policy = self.check_robots(url).await?;
        self.pacing
            .reserve(url, policy.crawl_delay().unwrap_or_default())
            .await
    }

    pub(super) async fn rendering_resource(
        &self,
        url: reqwest::Url,
        method: reqwest::Method,
        language: &AcceptLanguage,
    ) -> Result<reqwest::Response, String> {
        self.prepare_request(&url).await?;
        let response = language
            .apply(self.page_client.request(method, url))
            .send()
            .await
            .map_err(|error| {
                format!(
                    "rendering resource could not be fetched: {}",
                    error.without_url()
                )
            })?;
        self.pacing.retry_after(&response)?;
        Ok(response)
    }

    fn cached_robots(&self, site: &str) -> Option<Arc<crate::robots::Robots>> {
        let robots = self.robots.lock().ok()?;
        let (expires, policy) = robots.get(site)?;
        (*expires > Instant::now()).then(|| Arc::clone(policy))
    }

    pub(crate) fn cached_crawl_delay(&self, url: &reqwest::Url) -> Option<Duration> {
        self.cached_robots(&url.origin().ascii_serialization())?
            .crawl_delay()
    }

    pub(crate) async fn fetch_robots(
        &self,
        url: &reqwest::Url,
    ) -> Result<Arc<crate::robots::Robots>, String> {
        if self.proxy_blocked || !is_fetchable(url) {
            return Err("only public http(s) pages can be read".into());
        }
        let site = url.origin().ascii_serialization();
        let _guard = self.page_cache.inflight(&format!("robots:{site}")).await;
        if let Some(policy) = self.cached_robots(&site) {
            return Ok(policy);
        }
        self.pacing.reserve(url, Duration::ZERO).await?;
        let mut response = self
            .client
            .get(format!("{site}/robots.txt"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| "robots.txt is unavailable")?;
        let status = response.status().as_u16();
        if let Some(delay) = self.pacing.retry_after(&response)? {
            let seconds = delay
                .as_secs()
                .saturating_add(u64::from(delay.subsec_nanos() != 0));
            return Err(format!(
                "robots.txt is unavailable (HTTP {status}); the site asks to retry after {seconds}"
            ));
        }
        let expires = Instant::now() + robots_cache_ttl(status, response.headers());
        let reusable = !crate::network::url_has_credentials(response.url());
        let body = if response.status().is_success() {
            read_capped_body(&mut response, crate::robots::MAX_BYTES)
                .await
                .map_err(|_| "robots.txt is unavailable (incomplete response)")?
        } else {
            Vec::new()
        };
        let policy = Arc::new(robots_policy(
            status,
            response.headers(),
            &body,
            crate::crawl::WEB_AGENT,
        ));
        if policy.is_unreachable() {
            return Err(format!("robots.txt is unavailable (HTTP {status})"));
        }
        if reusable
            && expires > Instant::now()
            && let Ok(mut robots) = self.robots.lock()
        {
            if robots.len() >= MAX_ROBOTS_HOSTS {
                robots.retain(|_, (until, _)| *until > Instant::now());
            }
            if robots.len() < MAX_ROBOTS_HOSTS {
                robots.insert(site, (expires, Arc::clone(&policy)));
            }
        }
        Ok(policy)
    }

    /// Fetch through the isolated page cache. Caller-supplied conditional
    /// requests and origin-bound crawl fetches bypass it because their 304
    /// and redirect semantics belong to the caller rather than the cache.
    async fn fetch_cached<'a>(
        &'a self,
        url: reqwest::Url,
        language: &AcceptLanguage,
        markup: bool,
        origin: Option<FetchScope>,
        conditional: &ConditionalHeaders,
        permit: &mut Option<tokio::sync::SemaphorePermit<'a>>,
    ) -> Result<Fetched, FetchError> {
        let key = PageCache::key(&url, language.as_str());
        let _guard = self.page_cache.inflight(&key).await;
        // Wait for the cache key first so retries can reacquire a fetch permit.
        *permit = Some(self.acquire_fetch_permit().await?);
        let probe = conditional.is_unconditional()
            && language.as_str().is_none()
            && self.render_route.direct(&url);
        if self.explicit.is_some() || probe || origin.is_some() || !conditional.is_unconditional() {
            return self
                .fetch(
                    url,
                    language,
                    markup,
                    origin,
                    FetchValidators {
                        conditional,
                        cache_key: None,
                        probe,
                    },
                    permit,
                )
                .await;
        }
        let matches_request = |page: &ServedPage| {
            page.redirect_hops == 0
                && reqwest::Url::parse(&page.final_url).is_ok_and(|final_url| {
                    super::cache::canonical_url(&url) == super::cache::canonical_url(&final_url)
                })
        };
        if let Some((page, metadata)) = self.page_cache.lookup(&key, true)
            && matches_request(&page)
        {
            self.check_robots(&url).await?;
            self.check_cached_body(&page, &metadata, markup)?;
            return Ok(Fetched {
                body: page_body_from_served(&page, &metadata),
                http: metadata.http,
                initial_response: None,
                pending: None,
                probe: false,
                hops: 0,
                chain: Vec::new(),
                expires_at: self.expiry(Instant::now(), metadata.policy.max_age),
                fetched_at: page.fetched_at.clone(),
                generation: Some(metadata.generation),
                epoch: 0,
            });
        }

        let stale = self
            .page_cache
            .lookup(&key, false)
            .filter(|(page, metadata)| {
                matches_request(page) && self.check_cached_body(page, metadata, markup).is_ok()
            });
        let conditional = stale
            .as_ref()
            .map_or_else(ConditionalHeaders::default, |(page, _)| {
                ConditionalHeaders {
                    if_modified_since: page.last_modified.clone(),
                    if_none_match: page.etag.clone(),
                }
            });
        let mut fetched = self
            .fetch(
                url,
                language,
                markup,
                None,
                FetchValidators {
                    conditional: &conditional,
                    cache_key: Some(&key),
                    probe: false,
                },
                permit,
            )
            .await?;
        if let PageBody::NotModified {
            x_robots_tag,
            last_modified,
            etag,
            cache_policy,
            ..
        } = fetched.body
        {
            let (page, mut metadata) =
                stale.ok_or("the page answered not-modified without being asked for it")?;
            let mut page = (*page).clone();
            if let Some(tags) = x_robots_tag {
                page.x_robots_tag = (!tags.is_empty()).then_some(tags);
            }
            page.last_modified = last_modified.or(page.last_modified);
            page.etag = etag.or(page.etag);
            page.fetched_at = fetched.fetched_at.clone();
            if let Some(policy) = cache_policy {
                metadata.policy = policy;
            }
            let body = page_body_from_served(&page, &metadata);
            let http = metadata.http.clone();
            let generation = self.store_page(&key, page, metadata);
            return Ok(Fetched {
                body,
                http,
                generation,
                chain: Vec::new(),
                ..fetched
            });
        }
        if fetched.hops == 0 {
            let (policy, body_bytes) = match &fetched.body {
                PageBody::Text {
                    cache_policy,
                    body_bytes,
                    ..
                }
                | PageBody::Pdf {
                    cache_policy,
                    body_bytes,
                    ..
                } => (*cache_policy, *body_bytes),
                PageBody::NotModified { .. } => unreachable!(),
            };
            if !policy.prohibited {
                let page = served_page_from_body(&fetched.body, fetched.fetched_at.clone())
                    .expect("body is cacheable");
                let metadata = CacheMetadata {
                    http: fetched.http.clone(),
                    policy,
                    body_bytes,
                    generation: Arc::new(()),
                };
                if !self.renderer_command.is_empty()
                    && matches!(
                        fetched.body,
                        PageBody::Text {
                            html_media_type: Some(_),
                            ..
                        }
                    )
                {
                    fetched.pending = Some(Box::new(PendingPage {
                        key,
                        page,
                        metadata,
                        _guard,
                    }));
                } else {
                    fetched.generation = self.store_page(&key, page, metadata);
                }
            }
        }
        Ok(fetched)
    }

    fn store_page(&self, key: &str, page: ServedPage, metadata: CacheMetadata) -> Option<Arc<()>> {
        let can_reuse_extraction =
            metadata.policy.max_age != Some(Duration::ZERO) && !self.page_cache.ttl().is_zero();
        let generation = Arc::clone(&metadata.generation);
        let stored = self.page_cache.store(key, page, metadata);
        if !stored || !can_reuse_extraction {
            self.remove_extracted(key);
        }
        (stored && can_reuse_extraction).then_some(generation)
    }

    fn lock_extracted(&self) -> MutexGuard<'_, ExtractedPages> {
        self.extracted.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn discard_response(&self, url: &reqwest::Url, language: &AcceptLanguage) {
        let key = PageCache::key(url, language.as_str());
        self.page_cache.remove(&key);
        let mut extracted = self.lock_extracted();
        *extracted.epoch(&key) += 1;
        // A previously cacheable extraction may also live under the URL
        // that redirected here. No other alias may retain a withdrawn copy.
        extracted.entries.retain(|entry| {
            entry.key != key && !matches!(&entry.validity, Validity::Redirected { chain, .. }
                if chain.iter().any(|hop| hop[..url::Position::AfterQuery] == url[..url::Position::AfterQuery]))
        });
    }

    fn remove_extracted(&self, key: &str) {
        let mut extracted = self.lock_extracted();
        *extracted.epoch(key) += 1;
        extracted.entries.retain(|entry| entry.key != key);
    }

    fn check_cached_body(
        &self,
        page: &ServedPage,
        metadata: &CacheMetadata,
        markup: bool,
    ) -> Result<(), String> {
        if metadata.body_bytes > self.max_body_bytes {
            return Err(format!(
                "page exceeds the {} decoded body limit",
                body_limit_label(self.max_body_bytes)
            ));
        }
        if matches!(&page.body, ServedPageBody::Text(_))
            && !accepts_text_media_type(&page.media_type, markup)
        {
            let shown: String = page.media_type.chars().take(80).collect();
            return Err(format!("not a text page ({shown})"));
        }
        Ok(())
    }

    async fn acquire_fetch_permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>, String> {
        tokio::time::timeout(Duration::from_secs(2), self.permits.acquire())
            .await
            .map_err(
                |_| "the page could not be fetched: fetch capacity is temporarily unavailable",
            )?
            .map_err(|error| error.to_string())
    }

    async fn open_page<'a>(
        &'a self,
        mut url: reqwest::Url,
        language: &AcceptLanguage,
        origin: Option<FetchScope>,
        validators: FetchValidators<'_>,
        permit: &mut Option<tokio::sync::SemaphorePermit<'a>>,
    ) -> Result<Opened, FetchError> {
        let FetchValidators {
            conditional,
            cache_key,
            mut probe,
        } = validators;
        let mut redirects: u16 = 0;
        let mut epoch = cache_key.map_or(0, |key| *self.lock_extracted().epoch(key));
        let mut chain: Vec<reqwest::Url> = Vec::new();
        let mut combined_policy = CachePolicy::default();
        let mut earliest_expiry: Option<Instant> = None;
        // One politeness retry when a site asks for it: a 429/503 carrying a
        // Retry-After gets one bounded wait, never an open-ended loop.
        // An explicit one-shot read returns the hint without trying again.
        let mut rate_retried = self.explicit.is_some();
        // Validators describe the requested document only: a redirect to
        // another origin must not leak the caller's ETag/Last-Modified to a
        // third-party host, nor answer its 304 for a different resource.
        if !is_fetchable(&url) {
            return Err("the page could not be fetched: redirect to a non-public address".into());
        }
        let first_origin = url.origin();
        let (response, policy, expires_at) = loop {
            if !is_fetchable(&url) {
                return Err(
                    "the page could not be fetched: redirect to a non-public address".into(),
                );
            }
            if let Some(scope) = &origin {
                if scope.origin != url.origin() {
                    return Err("redirect left the crawl's origin".into());
                }
                if redirects > 0 && !scope.permits_path(&url) {
                    return Err("the redirect left the permitted paths".into());
                }
            }
            self.prepare_request(&url).await?;
            if chain.last() != Some(&url) {
                chain.push(url.clone());
            }
            let method = if probe {
                reqwest::Method::HEAD
            } else {
                reqwest::Method::GET
            };
            let request = self.page_client.request(method, url.clone()).header(
                "Accept",
                "text/html,application/xhtml+xml;q=0.9,application/pdf;q=0.9,application/json;q=0.8,application/rss+xml;q=0.8,application/atom+xml;q=0.8,application/xml;q=0.8,text/xml;q=0.8,text/markdown;q=0.8,text/csv;q=0.8,text/tab-separated-values;q=0.8,text/plain;q=0.8",
            );
            let sent_validators =
                url.origin() == first_origin && (cache_key.is_none() || redirects == 0);
            let request = if sent_validators {
                conditional.apply(request)
            } else {
                request
            };
            let received = language.apply(request).send().await.map_err(|error| {
                format!("the page could not be fetched: {}", error.without_url())
            })?;
            let received_at = Instant::now();
            let status = received.status();
            // A challenge is terminal for this page but its wait applies to every sibling.
            let retry_after = self.pacing.retry_after(&received)?;
            if AccessIssue::challenged(received.headers()) {
                return Err(FetchError::Access(AccessIssue::Challenge));
            }
            let mut policy = cache_policy(received.headers());
            if crate::crawl::response_directives(received.headers(), crate::crawl::WEB_AGENT)
                .noindex
            {
                // This includes a 304 withdrawing consent for a cached 200.
                policy.get_or_insert_default().prohibited = true;
            }
            let hop_expiry = self.expiry(received_at, policy.and_then(|policy| policy.max_age));
            let expires_at = earliest_expiry.map_or(hop_expiry, |at| at.min(hop_expiry));
            earliest_expiry = Some(expires_at);
            if let Some(hop_policy) = policy {
                combined_policy.prohibited |= hop_policy.prohibited;
                if let Some(age) = hop_policy.max_age {
                    combined_policy.max_age =
                        Some(combined_policy.max_age.map_or(age, |prev| prev.min(age)));
                }
            }
            let redirected = status.is_redirection() && status != reqwest::StatusCode::NOT_MODIFIED;
            if let Some(key) = cache_key
                && redirects == 0
                && (status.is_success() || redirected)
            {
                self.page_cache.remove(key);
                self.remove_extracted(key);
                epoch += 1;
            }
            if (status.is_success() || status.is_redirection())
                && policy.is_some_and(|policy| {
                    policy.prohibited
                        || (cache_key.is_none() && policy.max_age == Some(Duration::ZERO))
                })
            {
                self.discard_response(&url, language);
            }
            // 304 is technically a redirection status but carries no
            // Location — it answers the conditional fetch, not a hop.
            if redirected {
                if usize::from(redirects) >= MAX_REDIRECTS {
                    return Err("too many redirects".into());
                }
                let location = received
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| "redirect has no valid Location".to_string())?;
                url = url
                    .join(location)
                    .map_err(|_| "redirect has an invalid Location".to_string())?;
                probe &= self.render_route.direct(&url);
                redirects += 1;
                continue;
            }
            if probe
                && (matches!(received.status().as_u16(), 405 | 501)
                    || (received.status().is_success()
                        && !received
                            .headers()
                            .get(reqwest::header::CONTENT_TYPE)
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| value.split(';').next())
                            .is_some_and(|mime| {
                                mime.trim().eq_ignore_ascii_case("text/html")
                                    || mime.trim().eq_ignore_ascii_case("application/xhtml+xml")
                            })))
            {
                probe = false;
                continue;
            }
            if let Some(delay) = retry_after
                && !rate_retried
                && delay <= super::MAX_RETRY_AFTER
            {
                rate_retried = true;
                drop(received);
                drop(permit.take());
                tokio::time::sleep(delay).await;
                *permit = Some(self.acquire_fetch_permit().await?);
                continue;
            }
            break (received, policy, expires_at);
        };
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            // A 304 is only a valid answer to the conditional request this
            // loop actually sent: an unconditional fetch, or a redirect
            // hop whose validators were stripped at the origin change,
            // must not take a foreign 304 as proof of freshness.
            if conditional.is_unconditional()
                || url.origin() != first_origin
                || (cache_key.is_some() && redirects != 0)
            {
                return Err("the page answered not-modified without being asked for it".into());
            }
        }
        Ok(Opened {
            response,
            redirects,
            chain,
            epoch,
            policy,
            combined_policy,
            expires_at,
            probe,
        })
    }

    async fn read_limited(
        &self,
        response: &mut reqwest::Response,
        max_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        // Read at most the configured decoded bytes, whatever Content-Length says.
        read_capped_body(response, max_bytes)
            .await
            .map_err(|error| match error {
                CappedReadError::Transport(error) => {
                    format!("the page could not be read: {error}")
                }
                CappedReadError::TooLarge => format!(
                    "page exceeds the {} decoded body limit",
                    body_limit_label(max_bytes)
                ),
            })
    }

    /// Use the same checked hop loop for PDF/Office downloads and page reads.
    pub(crate) async fn document_bytes(&self, target: &str) -> Result<(String, Vec<u8>), String> {
        let url = reqwest::Url::parse(target).map_err(|_| "invalid document URL")?;
        if self.source.is_some()
            || self.proxy_blocked
            || !is_fetchable(&url)
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("document requires a direct public URL".into());
        }
        tokio::time::timeout(FETCH_TIMEOUT, async {
            let mut permit = Some(self.acquire_fetch_permit().await?);
            let mut response = self
                .open_page(
                    url,
                    &AcceptLanguage::default(),
                    None,
                    FetchValidators {
                        conditional: &ConditionalHeaders::NONE,
                        cache_key: None,
                        probe: false,
                    },
                    &mut permit,
                )
                .await?
                .response;
            if !response.status().is_success() {
                return Err(String::from(FetchError::upstream(&response)));
            }
            let source = response.url().to_string();
            let bytes = self
                .read_limited(&mut response, self.max_body_bytes.min(MAX_BODY_BYTES))
                .await?;
            // A PDF/Office link may have redirected to an HTML login page.
            // Preserve genuine document bytes even if their MIME type is wrong.
            if !bytes.starts_with(b"%PDF-") && !bytes.starts_with(b"PK\x03\x04") {
                let content_type = response_content_type(&response);
                if content_type.starts_with("text/")
                    || content_type.starts_with("application/xhtml+xml")
                {
                    checked_text(response.url(), &content_type, &bytes).await?;
                }
            }
            Ok((source, bytes))
        })
        .await
        .map_err(|_| "the document took too long to load".to_string())?
    }

    /// `markup` widens the accepted media types for [`Self::raw`]: XML
    /// documents (sitemaps) and untyped `octet-stream` bodies, which are
    /// sniffed for the PDF magic below like any other response.
    async fn fetch<'a>(
        &'a self,
        url: reqwest::Url,
        language: &AcceptLanguage,
        markup: bool,
        origin: Option<FetchScope>,
        validators: FetchValidators<'_>,
        permit: &mut Option<tokio::sync::SemaphorePermit<'a>>,
    ) -> Result<Fetched, FetchError> {
        let automatic_get = self.verify_tls
            && matches!(self.render_route, super::render::Route::Prefixes(_))
            && !validators.probe
            && validators.conditional.is_unconditional()
            && language.as_str().is_none();
        let Opened {
            mut response,
            redirects,
            chain,
            epoch,
            policy,
            combined_policy,
            expires_at,
            probe,
        } = self
            .open_page(url, language, origin, validators, permit)
            .await?;
        let unchanged_url = redirects == 0 && chain.first() == Some(response.url());
        let http = HttpMetadata {
            status_code: response.status().as_u16(),
            content_type: response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .filter(|s| s.len() <= 512)
                .map(str::to_owned),
        };
        let fetched_at = chrono::Utc::now().to_rfc3339();
        let fetched = |body| Fetched {
            body,
            http: Some(http),
            initial_response: None,
            pending: None,
            probe,
            hops: redirects,
            chain,
            expires_at,
            fetched_at,
            generation: None,
            epoch,
        };
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            let take = |name: reqwest::header::HeaderName| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok().map(str::to_string))
            };
            return Ok(fetched(PageBody::NotModified {
                x_robots_tag: response.headers().contains_key("x-robots-tag").then(|| {
                    crate::crawl::response_directives(response.headers(), crate::crawl::WEB_AGENT)
                        .label()
                        .unwrap_or_default()
                }),
                url: response.url().clone(),
                last_modified: take(reqwest::header::LAST_MODIFIED),
                etag: take(reqwest::header::ETAG),
                cache_policy: policy,
            }));
        }
        if !response.status().is_success() {
            return Err(FetchError::upstream(&response));
        }
        let content_type = response_content_type(&response);
        let media_type = content_type.split(';').next().unwrap_or_default().trim();
        let is_text = accepts_text_media_type(media_type, markup);
        let is_pdf = media_type == "application/pdf";
        if !(is_text || is_pdf || media_type == "application/octet-stream") {
            // The header is upstream-controlled: keep the diagnostic but
            // bound it like the other echoed strings.
            let shown: String = content_type.trim().chars().take(80).collect();
            return Err(format!("not a text page ({shown})").into());
        }
        let html_media_type = match media_type {
            "text/html" => Some("text/html"),
            "application/xhtml+xml" => Some("application/xhtml+xml"),
            _ => None,
        };
        let mut directives =
            crate::crawl::response_directives(response.headers(), crate::crawl::WEB_AGENT);
        let last_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|value| value.to_str().ok().map(str::to_string));
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok().map(str::to_string));
        let link_header = {
            let values: Vec<String> = response
                .headers()
                .get_all(reqwest::header::LINK)
                .iter()
                .filter_map(|value| value.to_str().ok().map(str::to_string))
                .collect();
            (!values.is_empty()).then(|| values.join(", "))
        };
        let mut cache_policy = combined_policy;
        let body = self
            .read_limited(&mut response, self.max_body_bytes)
            .await?;
        let body_bytes = body.len();
        if body.starts_with(b"%PDF-") {
            Ok(fetched(PageBody::Pdf {
                x_robots_tag: directives.label(),
                bytes: body,
                url: response.url().clone(),
                last_modified,
                etag,
                cache_policy,
                body_bytes,
            }))
        } else if is_pdf {
            Err("the response is not a PDF document".into())
        } else if is_text {
            let (content, meta) = if probe {
                Default::default()
            } else {
                checked_text(response.url(), &content_type, &body).await?
            };
            directives.merge(meta);
            if meta.noindex {
                cache_policy.prohibited = true;
                self.discard_response(response.url(), language);
            }
            let x_robots_tag = directives.label();
            let initial_response = if automatic_get && unchanged_url {
                InitialResponse::from_get(&response, &body, &content)
            } else {
                None
            };
            let mut page = fetched(PageBody::Text {
                url: response.url().clone(),
                content,
                selection: Default::default(),
                html_media_type,
                media_type: media_type.to_string(),
                x_robots_tag,
                last_modified,
                etag,
                link_header,
                cache_policy,
                body_bytes,
            });
            page.initial_response = initial_response;
            Ok(page)
        } else {
            let shown: String = content_type.trim().chars().take(80).collect();
            Err(format!("not a text page ({shown})").into())
        }
    }
}

/// Environment proxies are deliberately rejected: using one would delegate
/// DNS resolution and destination selection to the proxy, bypassing our pin.
fn environment_proxy_configured() -> bool {
    [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ]
    .iter()
    .any(|name| {
        std::env::var(name)
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn a_charset_header_decodes_a_legacy_body() {
        let (body, _, _) = encoding_rs::SHIFT_JIS.encode("日本語テスト");
        assert_eq!(
            decode_text(&body, "text/html; charset=shift_jis"),
            "日本語テスト"
        );
        assert_eq!(
            decode_text(&body, "text/html; charset=\"Shift_JIS\""),
            "日本語テスト"
        );
    }

    #[test]
    fn a_meta_charset_decodes_when_the_header_is_silent() {
        let (text, _, _) = encoding_rs::SHIFT_JIS.encode("<p>日本語</p>");
        let mut body = b"<html><head><meta charset=shift_jis></head>".to_vec();
        body.extend_from_slice(&text);
        assert_eq!(
            decode_text(&body, "text/html"),
            "<html><head><meta charset=shift_jis></head><p>日本語</p>"
        );
        // The header wins over a contradicting meta hint.
        let (euc, _, _) = encoding_rs::EUC_JP.encode("<p>日本語</p>");
        let mut euc_body = b"<meta charset=shift_jis>".to_vec();
        euc_body.extend_from_slice(&euc);
        assert_eq!(
            decode_text(&euc_body, "text/html; charset=euc-jp"),
            "<meta charset=shift_jis><p>日本語</p>"
        );
    }

    #[test]
    fn an_unknown_or_absent_charset_stays_utf8() {
        assert_eq!(decode_text("héllo".as_bytes(), "text/plain"), "héllo");
        assert_eq!(
            decode_text("héllo".as_bytes(), "text/plain; charset=bogus-99"),
            "héllo"
        );
        // A UTF-8 BOM is honoured over a contradictory label.
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("héllo".as_bytes());
        assert_eq!(decode_text(&bom, "text/plain; charset=shift_jis"), "héllo");
    }

    #[tokio::test]
    async fn robots_failures_and_partial_or_private_responses_are_not_reused() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let cases = [
            ("", false),
            ("503 Service Unavailable\r\n\r\n", false),
            (
                "200 OK\r\nContent-Length: 100\r\n\r\nUser-agent: *\n",
                false,
            ),
            ("429 Too Many Requests\r\n\r\n", false),
            ("206 Partial Content\r\n\r\nUser-agent: *\n", false),
            (
                "200 OK\r\nCache-Control: private\r\n\r\nUser-agent: *\nDisallow: /",
                false,
            ),
            ("404 Not Found\r\nCache-Control: max-age=0\r\n\r\n", true),
            ("200 OK\r\n\r\nUser-agent: *\nDisallow: /", false),
        ];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for (response, _) in cases {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
                    line.clear();
                }
                if !response.is_empty() {
                    stream
                        .write_all(format!("HTTP/1.1 {response}").as_bytes())
                        .await
                        .unwrap();
                }
            }
        });
        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let url = format!("http://example.test:{}/page", address.port());
        for (response, expected) in cases {
            let session = reader.isolated_page_cache();
            let result = session.check_browser_target(&url).await;
            assert_eq!(result.is_ok(), expected, "response {response:?}");
        }
    }

    #[tokio::test]
    async fn http_page_cache_expires_while_session_paging_stays_stable() {
        use axum::{Router, http::Uri, routing::get};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let app = Router::new().fallback(get(move |uri: Uri| {
            let count = Arc::clone(&count);
            async move {
                if uri.path() == "/robots.txt" {
                    return (axum::http::StatusCode::NOT_FOUND, String::new());
                }
                let request = count.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::OK,
                    format!("page version {request}"),
                )
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let session = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let http = session.clone().with_cache_ttl(Duration::ZERO);
        let next_offset = session.clone();
        let url = format!("http://example.test:{}/page", address.port());

        let first = session.read(&url, 100).await.unwrap();
        assert_eq!(&*first.text, "page version 0");
        assert_eq!(&*http.read(&url, 100).await.unwrap().text, "page version 1");
        assert_eq!(
            &*http.clone().read(&url, 100).await.unwrap().text,
            "page version 2"
        );
        let next = next_offset.read(&url, 100).await.unwrap();
        assert!(Arc::ptr_eq(&first.text, &next.text));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        server.abort();
    }

    /// A redirect across two hosts whose robots.txt answers slowly once
    /// `slow` is set; the pages are fresh for `max_age` seconds.
    async fn slow_robots_reader(
        max_age: u32,
        slow: Arc<std::sync::atomic::AtomicBool>,
        delay: Duration,
    ) -> (PageReader, String, Arc<std::sync::atomic::AtomicUsize>) {
        use axum::http::{StatusCode, Uri, header};
        use axum::response::IntoResponse;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&reads);
        let target = format!("http://final.test:{}/target", address.port());
        let app = axum::Router::new().fallback(axum::routing::get(move |uri: Uri| {
            let (slow, count, target) = (slow.clone(), count.clone(), target.clone());
            async move {
                let fresh = (header::CACHE_CONTROL, format!("max-age={max_age}"));
                match uri.path() {
                    "/robots.txt" => {
                        if slow.load(Ordering::SeqCst) {
                            tokio::time::sleep(delay).await;
                        }
                        StatusCode::NOT_FOUND.into_response()
                    }
                    "/jump" => {
                        let location = (header::LOCATION, target);
                        (StatusCode::FOUND, [fresh, location]).into_response()
                    }
                    _ => {
                        let read = count.fetch_add(1, Ordering::SeqCst);
                        ([fresh], format!("version {read}")).into_response()
                    }
                }
            }
        }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[
                ("example.test".into(), address),
                ("final.test".into(), address),
            ],
        )
        .unwrap();
        let url = format!("http://example.test:{}/jump", address.port());
        (reader, url, reads)
    }

    #[tokio::test]
    async fn a_cached_redirect_that_expires_during_robots_checks_is_fetched_again() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let slow = Arc::new(AtomicBool::new(false));
        let delay = Duration::from_millis(1_200);
        let (reader, url, reads) = slow_robots_reader(2, slow.clone(), delay).await;
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "version 0");
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "version 0");
        reader.robots.lock().unwrap().clear();
        slow.store(true, Ordering::SeqCst);
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "version 1");
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_extraction_is_stored_only_in_the_epoch_it_was_fetched_in() {
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        let content = PageContent {
            text: Arc::from("text"),
            ..PageContent::default()
        };
        let store = |epoch| {
            let validity = Validity::Redirected {
                chain: Vec::new(),
                expires_at: Instant::now() + Duration::from_secs(60),
                epoch,
            };
            reader.store_extracted("key".into(), 10, &content, validity);
            reader.extracted_redirected_page("key", 10).is_some()
        };
        let epoch = *reader.lock_extracted().epoch("key");
        assert!(store(epoch));
        reader.remove_extracted("key");
        assert!(!store(epoch));
        assert!(store(epoch + 1));
    }

    #[tokio::test]
    async fn revalidating_a_cached_redirect_obeys_the_fetch_timeout() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let slow = Arc::new(AtomicBool::new(false));
        let delay = Duration::from_millis(4_700);
        let (reader, url, reads) = slow_robots_reader(60, slow.clone(), delay).await;
        reader.read(&url, 100).await.unwrap();
        reader.robots.lock().unwrap().clear();
        slow.store(true, Ordering::SeqCst);
        let started = Instant::now();
        let error = reader.read(&url, 100).await.unwrap_err();
        assert!(error.contains("took too long"), "{error}");
        assert!(started.elapsed() < FETCH_TIMEOUT + Duration::from_secs(1));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_configured_engine_names_are_exempt_from_the_global_rule() {
        let allow: BTreeSet<String> = ["engine.internal", "Example.COM."]
            .into_iter()
            .map(|name| name.trim().trim_end_matches('.').to_ascii_lowercase())
            .collect();
        assert!(is_configured_engine_name(&allow, "engine.internal"));
        assert!(is_configured_engine_name(&allow, "EXAMPLE.com"));
        assert!(is_configured_engine_name(&allow, "Example.COM."));
        assert!(!is_configured_engine_name(&allow, "evil.internal"));
        assert!(!is_configured_engine_name(&allow, "127.0.0.1.nip.io"));
        assert!(!is_configured_engine_name(
            &BTreeSet::new(),
            "engine.internal"
        ));
    }

    #[test]
    fn only_global_addresses_are_public() {
        for private in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::808:808",
            "2002:7f00:1::",
            "2001::1",
            "2001:db8::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "100::1",
        ] {
            assert!(!is_global(private.parse().unwrap()), "{private}");
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.215.14",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::",
            "2606:4700::1111",
            "2a00:1450::1",
            "2001:4860::8888",
        ] {
            assert!(is_global(public.parse().unwrap()), "{public}");
        }
    }

    #[tokio::test]
    async fn fetch_queue_times_out_when_all_permits_are_held() {
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        let _permits = reader
            .permits
            .acquire_many(MAX_CONCURRENT as u32)
            .await
            .unwrap();
        let error = reader.acquire_fetch_permit().await.unwrap_err();
        assert!(error.contains("fetch capacity is temporarily unavailable"));
        assert_eq!(classify_fetch_error(&error), "fetch_failed");
    }

    #[test]
    fn literal_hosts_and_schemes_are_checked() {
        for refused in [
            "http://127.0.0.1/",
            "http://[::ffff:127.0.0.1]:8080/",
            "http://[fe80::1]/",
            "http://localhost/",
            "http://a.localhost/",
            "http://LOCALHOST./",
            "file:///etc/passwd",
            "ftp://example.com/",
            "http://169.254.169.254/latest",
        ] {
            assert!(
                !is_fetchable(&reqwest::Url::parse(refused).unwrap()),
                "{refused}"
            );
        }
        for allowed in [
            "https://example.com/",
            "http://8.8.8.8/",
            "https://[2606:4700::1111]/",
        ] {
            assert!(
                is_fetchable(&reqwest::Url::parse(allowed).unwrap()),
                "{allowed}"
            );
        }
    }

    #[tokio::test]
    async fn configured_proxies_fail_closed() {
        let mut outgoing = crate::settings::Outgoing::default();
        outgoing
            .proxies
            .insert("all".into(), "http://127.0.0.1:8080".into());
        let reader = PageReader::new(&outgoing, &[]).unwrap();
        let error = reader.text("https://example.com/", 100).await.unwrap_err();
        assert!(error.contains("configured proxies"));
    }

    #[tokio::test]
    async fn external_sources_are_used_instead_of_the_direct_fetcher() {
        use crate::fetch::{FetchedPage, PageSource};
        use futures::future::BoxFuture;

        #[derive(Default)]
        struct StaticSource(std::sync::atomic::AtomicUsize);
        impl PageSource for StaticSource {
            fn fetch<'a>(
                &'a self,
                _url: &'a reqwest::Url,
                _max_chars: usize,
            ) -> BoxFuture<'a, Result<FetchedPage, String>> {
                Box::pin(async {
                    self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(FetchedPage {
                        text: Arc::from("from an external source"),
                        source_truncated: false,
                        ..Default::default()
                    })
                })
            }
        }

        let source = Arc::new(StaticSource::default());
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[])
            .unwrap()
            .with_source(Some(source.clone()));
        let page = reader
            .read("https://example.com/article", 100)
            .await
            .unwrap();
        assert_eq!(&*page.text, "from an external source");
        assert!(!page.source_truncated);
        let next = reader
            .clone()
            .read("https://example.com/article", 100)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&page.text, &next.text));
        assert_eq!(source.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        let error = reader
            .read_with_language(
                "https://example.com/article",
                100,
                &AcceptLanguage::parse("ko-KR").unwrap(),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("requires the direct page fetch provider"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn configured_body_limit_is_enforced_and_classified() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0u8; 1024];
                loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 || buffer[..count].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buffer).into_owned();
                let is_robots = request.starts_with("GET /robots.txt ");
                let body: Vec<u8> = if is_robots {
                    Vec::new()
                } else {
                    vec![b'a'; 200]
                };
                let status = if is_robots { "404 Not Found" } else { "200 OK" };
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });

        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), address)],
        )
        .unwrap()
        .with_max_body_bytes(100);
        let error = reader
            .read("http://example.org/page", 100)
            .await
            .unwrap_err();
        assert!(error.contains("decoded body limit"), "{error}");
        assert_eq!(crate::fetch::classify_fetch_error(&error), "too_large");
    }

    #[tokio::test]
    async fn firecrawl_direct_render_obeys_page_guards() {
        use axum::{
            Json, Router,
            http::Method,
            response::Html,
            routing::{get, post},
        };
        use serde_json::{Value, json};
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let loads = Arc::new(AtomicUsize::new(0));
        let renders = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/robots.txt", get(async || "User-agent: *\nDisallow: /js/denied"))
            .route("/js/redirect", get(async || axum::response::Redirect::temporary("https://other.example/")))
            .route("/v2/scrape", post({
                let renders = renders.clone();
                async move |headers: axum::http::HeaderMap, Json(request): Json<Value>| {
                    assert_eq!(headers["authorization"], "Bearer test-bridge");
                    renders.fetch_add(1, SeqCst);
                    let url = request["url"].as_str().unwrap();
                    if url.ends_with("failure") {
                        return Json(json!({"success":false}));
                    }
                    let status = if url.ends_with("limited") { 429 } else { 200 };
                    let body = if url.ends_with("gate") { "<p>Verify you are human</p>" } else { "<p>generated</p>" };
                    Json(json!({"success":true,"data":{"rawHtml":body,"metadata":{"url":url,"statusCode":status}}}))
                }
            }))
            .fallback({
                let loads = loads.clone();
                async move |method: Method| {
                    if method == Method::GET {
                        loads.fetch_add(1, SeqCst);
                    }
                    Html("<p>static</p>")
                }
            });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "fetch::direct::tests::direct_render_worker",
            ])
            .env("XYZ_RENDER", "auto")
            .env_remove("XYZ_RENDER_URL")
            .env("FIRECRAWL_URL", format!("http://{addr}"))
            .env("FIRECRAWL_API_KEY", "test-bridge")
            .env("XYZ_RENDER_PREFIXES", "http://example.org/js/")
            .output()
            .await
            .unwrap();
        let log = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && log.contains("1 passed"), "{log}");
        assert_eq!(loads.load(SeqCst), 2);
        assert_eq!(renders.load(SeqCst), 5);
    }

    #[tokio::test]
    #[ignore = "runs in a child process with isolated renderer configuration"]
    async fn direct_render_worker() {
        let addr: SocketAddr = std::env::var("FIRECRAWL_URL")
            .unwrap()
            .strip_prefix("http://")
            .unwrap()
            .parse()
            .unwrap();
        assert!(addr.ip().is_loopback());
        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), addr)],
        )
        .unwrap()
        .with_renderer(
            vec![
                "python3".into(),
                concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/render.py").into(),
            ],
            crate::settings::PageRendererFallback::Static,
        );
        let origin = reqwest::Url::parse("http://example.org").unwrap();
        let language = AcceptLanguage::default();
        let crawl = |path| {
            reader.served_resolved_same_origin(path, &origin, &language, &ConditionalHeaders::NONE)
        };
        let page = reader.read("http://example.org/js/one", 100).await.unwrap();
        assert_eq!(page.text.as_ref(), "generated");
        let (body, _, _) = crawl("http://example.org/js/two").await.unwrap();
        assert!(matches!(body, ServedBody::Markup {body,..} if body.contains("generated")));

        for url in [
            "http://example.org/js/denied",
            "http://example.org/js/redirect",
            "http://127.0.0.1/js/",
        ] {
            assert!(crawl(url).await.is_err());
        }
        let page = reader
            .read("http://example.org/js-other", 100)
            .await
            .unwrap();
        assert_eq!(page.text.as_ref(), "static");

        for (path, kind) in [("gate", "challenge"), ("limited", "rate_limited")] {
            let url = format!("http://example.org/js/{path}");
            let error = reader.read(&url, 100).await.unwrap_err();
            assert_eq!(classify_fetch_error(&error), kind, "{error}");
            let key = PageCache::key(&url.parse().unwrap(), None);
            assert!(reader.page_cache().get_stale(&key).is_none());
        }
        let page = reader
            .read("http://example.org/js/failure", 100)
            .await
            .unwrap();
        assert_eq!(page.text.as_ref(), "static");
        assert_eq!(page.status.as_deref(), Some("render_failed"));
        assert_eq!(
            page.provenance.unwrap().body_source,
            Some(crate::content::BodySource::Html)
        );
    }

    #[tokio::test]
    async fn renderer_fallback_static_keeps_the_extracted_text() {
        use axum::{Router, response::Html, routing::get};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let site = Router::new()
            .route("/robots.txt", get(async || "User-agent: *\nAllow: /"))
            .route(
                "/article",
                get(async || Html("<html><body>static fixture text</body></html>")),
            );
        tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });

        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), address)],
        )
        .unwrap()
        .with_renderer(
            vec!["/nonexistent-renderer".into()],
            crate::settings::PageRendererFallback::Static,
        );
        let page = reader
            .read("http://example.org/article", 100)
            .await
            .unwrap();
        assert!(page.text.contains("static fixture text"), "{}", page.text);
        assert_eq!(page.status.as_deref(), Some("render_failed"));
        assert!(
            page.error
                .as_deref()
                .is_some_and(|e| e.contains("renderer")),
            "{page:?}"
        );

        let strict = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), address)],
        )
        .unwrap()
        .with_renderer(
            vec!["/nonexistent-renderer".into()],
            crate::settings::PageRendererFallback::None,
        );
        let error = strict
            .read("http://example.org/article", 100)
            .await
            .unwrap_err();
        assert!(error.contains("renderer"), "{error}");
        assert_eq!(crate::fetch::classify_fetch_error(&error), "render_failed");
    }

    #[tokio::test]
    async fn names_resolving_to_private_addresses_are_refused() {
        let error = PublicResolver(Arc::new(SystemResolver))
            .resolve("localhost".parse().unwrap())
            .await
            .err()
            .expect("localhost must not resolve");
        assert!(error.to_string().contains("no public address"), "{error}");
    }

    struct Answers(Mutex<VecDeque<Vec<SocketAddr>>>);

    impl Resolve for Answers {
        fn resolve(&self, _: Name) -> Resolving {
            let addresses = self.0.lock().unwrap().pop_front().unwrap();
            Box::pin(async move { Ok(Box::new(addresses.into_iter()) as Addrs) })
        }
    }

    #[test]
    fn blocking_crawler_rejects_private_dns_answers_before_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let resolver = Arc::new(Answers(Mutex::new(VecDeque::from([vec![address]]))));
        let client = blocking_client_with_resolver("rustxng-index", resolver.clone()).unwrap();
        assert!(
            client
                .get(format!("http://example.test:{}/", address.port()))
                .send()
                .is_err()
        );
        assert!(
            resolver.0.lock().unwrap().is_empty(),
            "the production DNS check was reached"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn dns_answers_with_private_addresses_keep_only_the_global_ones() {
        let public: SocketAddr = "8.8.8.8:80".parse().unwrap();
        let public_v6: SocketAddr = "[2001:4860:4860::8888]:443".parse().unwrap();
        let private: SocketAddr = "100.64.0.1:80".parse().unwrap();
        let inner = Arc::new(Answers(Mutex::new(VecDeque::from([vec![
            private,
            public,
            "[fd00::1]:80".parse().unwrap(),
            "[::ffff:127.0.0.1]:80".parse().unwrap(),
            public_v6,
        ]]))));
        let resolver = PublicResolver(inner.clone());
        let checked: Vec<_> = resolver
            .resolve("example.test".parse().unwrap())
            .await
            .unwrap()
            .collect();
        assert_eq!(checked, [public, public_v6]);
        assert!(
            inner.0.lock().unwrap().is_empty(),
            "one lookup per connection"
        );
    }

    #[tokio::test]
    async fn dns_answers_without_a_global_address_are_refused() {
        for answer in [
            Vec::<SocketAddr>::new(),
            vec!["100.64.0.1:80".parse().unwrap()],
            vec!["127.0.0.1:80".parse().unwrap()],
            vec!["[fd00::1]:80".parse().unwrap()],
            vec!["[::ffff:127.0.0.1]:80".parse().unwrap()],
            vec!["[64:ff9b::a9fe:a9fe]:80".parse().unwrap()],
        ] {
            let resolver = PublicResolver(Arc::new(Answers(Mutex::new(VecDeque::from([answer])))));
            let error = resolver
                .resolve("example.test".parse().unwrap())
                .await
                .err()
                .expect("an answer without a public address must fail");
            assert!(error.to_string().contains("no public address"), "{error}");
        }
    }
}
