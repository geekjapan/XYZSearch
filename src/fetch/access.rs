// SPDX-License-Identifier: AGPL-3.0-or-later
//! Identify responses that ask for access instead of serving a document.
use std::sync::LazyLock;

use scraper::{ElementRef, Html, Selector};
use url::Url;

const SHORT_PAGE: usize = 512;
const SHORT_LEAD: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessIssue {
    Challenge,
    LoginRequired,
    AccessDenied,
    RateLimited,
    Indeterminate,
}

impl AccessIssue {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Challenge => "challenge",
            Self::LoginRequired => "login_required",
            Self::AccessDenied => "access_denied",
            Self::RateLimited => "rate_limited",
            Self::Indeterminate => "indeterminate",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::Challenge => "The site requires human verification.",
            Self::LoginRequired => "The site requires sign-in.",
            Self::AccessDenied => "The site denied access.",
            Self::RateLimited => "The site limits requests. Wait before trying again.",
            Self::Indeterminate => "Could not distinguish an access check from a document.",
        }
    }

    pub fn for_status(status: u16) -> Option<Self> {
        match status {
            401 => Some(Self::LoginRequired),
            403 | 451 => Some(Self::AccessDenied),
            429 => Some(Self::RateLimited),
            _ => None,
        }
    }

    pub(crate) fn for_navigation(status: u16, challenged: bool) -> Option<Self> {
        if challenged {
            return Some(Self::Challenge);
        }
        Self::for_status(status)
    }

    /// A provider can challenge a 2xx body or an error response.
    pub fn challenged(headers: &reqwest::header::HeaderMap) -> bool {
        headers.get_all("cf-mitigated").iter().any(|value| {
            value
                .to_str()
                .is_ok_and(|s| s.trim().eq_ignore_ascii_case("challenge"))
        })
    }

    /// String-only reader and tool interfaces retain the original category.
    /// Never interpret a URL or an arbitrary Retry-After value as a category.
    pub(crate) fn from_message(message: &str) -> Option<Self> {
        if let Some(status) = message.strip_prefix("the page answered ") {
            return Self::for_status(status.split_whitespace().next()?.parse().ok()?);
        }
        [
            Self::Challenge,
            Self::LoginRequired,
            Self::AccessDenied,
            Self::RateLimited,
            Self::Indeterminate,
        ]
        .into_iter()
        .find(|issue| message.starts_with(issue.explanation()))
    }

    /// The CLI already has a parsed document. Use the same check as the reader.
    pub fn in_document(url: &Url, html: &Html) -> Option<Self> {
        let text = crate::content::main_text_limited(html, SHORT_PAGE + 1);
        static ARTICLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("article").unwrap());
        static CONTROLS: LazyLock<Selector> = LazyLock::new(|| {
            Selector::parse("input[type=password i], .g-recaptcha, .h-captcha, .cf-turnstile, #challenge-form, iframe[src*='recaptcha'], iframe[src*='hcaptcha']").unwrap()
        });
        let article = || !text.is_empty() && html.select(&ARTICLE).any(in_body);
        let mut controls = html.select(&CONTROLS).filter(|element| in_body(*element));
        if text.chars().count() > SHORT_PAGE {
            // Terms can dwarf a sign-in form. A long article can also have
            // an optional form after its content. Check the lead separately.
            if article() {
                return None;
            }
            let lead = normalized(text.lines().next().unwrap_or_default());
            let prompt = Self::in_text(&lead);
            if prompt.is_some() && lead.chars().count() <= SHORT_LEAD {
                return prompt;
            }
            let control = controls.next()?;
            let title = normalized(&crate::content::page_title(html).unwrap_or_default());
            if control.value().name() == "input" {
                return (prompt == Some(Self::LoginRequired)
                    || login_url(url)
                    || login_heading(&title)
                    || login_heading(&lead)
                    || leading_control(html, control))
                .then_some(Self::LoginRequired);
            }
            return (prompt == Some(Self::Challenge)
                || challenge_prompt(&title)
                || check_heading(&lead)
                || check_heading(&title))
            .then_some(Self::Challenge);
        }
        let mut widget = false;
        for element in controls {
            if element.value().name() == "input" {
                return Some(Self::LoginRequired);
            }
            widget = true;
        }
        if let Some(issue) = Self::in_text(&text) {
            // A quoted heading with a separate article body is not a gate.
            if !widget && text.contains('\n') && article() {
                return None;
            }
            return Some(issue);
        }
        if widget && text.is_empty() {
            return Some(Self::Challenge);
        }
        // A title may quote the exact prompt in a tutorial. Do not let
        // titles or optional widgets override a separate article body.
        if article() {
            return None;
        }
        let title = crate::content::page_title(html).unwrap_or_default();
        if let Some(issue) = Self::in_text(&title) {
            return Some(issue);
        }
        let title = normalized(&title);
        if login_url(url) && (text.is_empty() || login_heading(&title)) {
            return Some(Self::LoginRequired);
        }
        if (widget || check_heading(&title)) && text.chars().count() <= SHORT_LEAD {
            return Some(Self::Indeterminate);
        }
        None
    }

    /// Inspect complete, short text, before any caller-selected truncation.
    pub(super) fn in_text(text: &str) -> Option<Self> {
        if text.chars().take(SHORT_PAGE + 1).count() > SHORT_PAGE {
            return None;
        }
        // Only a separate, known access heading can precede the prompt.
        // Scanning arbitrary paragraphs would match examples and quotations.
        let text = text.trim_start_matches(['#', ' ', '\n']);
        let text = match text.split_once('\n') {
            Some((heading, rest))
                if matches!(
                    normalized(heading).as_str(),
                    "captcha"
                        | "security check"
                        | "human verification"
                        | "just a moment"
                        | "sign in"
                        | "log in"
                        | "login"
                        | "ログイン"
                        | "本人確認"
                ) =>
            {
                rest
            }
            _ => text,
        };
        let text = normalized(text);
        if challenge_prompt(&text) {
            return Some(Self::Challenge);
        }
        if login_prompt(&text) {
            return Some(Self::LoginRequired);
        }
        match text.as_str() {
            "access denied" | "403 forbidden" | "アクセス拒否" | "アクセス権がありません" => {
                Some(Self::AccessDenied)
            }
            "too many requests" | "rate limit exceeded" => Some(Self::RateLimited),
            _ => None,
        }
    }
}

impl std::fmt::Display for AccessIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} Use an official API or another authorized source. [{}]",
            self.explanation(),
            self.kind()
        )
    }
}

fn in_body(element: ElementRef<'_>) -> bool {
    !element
        .ancestors()
        .filter_map(ElementRef::wrap)
        .chain([element])
        .any(|node| {
            matches!(
                node.value().name(),
                "aside" | "header" | "nav" | "footer" | "template" | "noscript"
            ) || node.attr("hidden").is_some()
                || node.attr("aria-hidden") == Some("true")
                || matches!(
                    node.attr("role"),
                    Some("complementary" | "banner" | "navigation" | "contentinfo")
                )
                || ["class", "id"].iter().any(|key| {
                    node.attr(key).is_some_and(|s| {
                        s.split_whitespace()
                            .flat_map(|name| name.split(['-', '_']))
                            .any(|name| name.eq_ignore_ascii_case("sidebar"))
                    })
                })
        })
}

/// Optional login forms usually follow the article. Walk only up to the
/// first control or 100 non-whitespace characters of preceding content.
fn leading_control(html: &Html, control: ElementRef<'_>) -> bool {
    html.root_element()
        .descendants()
        .take_while(|node| node.id() != control.id())
        .filter_map(|node| {
            let text = node.value().as_text()?;
            let parent = node.parent().and_then(ElementRef::wrap)?;
            (!matches!(parent.value().name(), "script" | "style" | "title") && in_body(parent))
                .then_some(text)
        })
        .flat_map(|text| text.chars())
        .filter(|c| !c.is_whitespace())
        .take(SHORT_LEAD)
        .count()
        < SHORT_LEAD
}

fn login_heading(text: &str) -> bool {
    matches!(text, "sign in" | "login" | "log in" | "ログイン")
}

fn check_heading(text: &str) -> bool {
    matches!(text, "just a moment" | "security check" | "認証が必要です")
}

fn login_url(url: &Url) -> bool {
    url.path_segments()
        .and_then(|mut segments| segments.rfind(|s| !s.is_empty()))
        .is_some_and(|segment| {
            matches!(
                segment.to_ascii_lowercase().as_str(),
                "login" | "log-in" | "signin" | "sign-in" | "sso"
            )
        })
}

fn normalized(text: &str) -> String {
    crate::content::normalise(text)
        .trim_end_matches(['.', '。', '!', '?', '…', '！', '？'])
        .to_ascii_lowercase()
        .replace('’', "'")
}

fn instruction(text: &str, prompt: &str) -> bool {
    text.strip_prefix(prompt).is_some_and(|tail| {
        tail.is_empty()
            || tail.starts_with(['.', '。', '!', '！', '?', '？', ':', '…'])
            || [
                " to ",
                " by ",
                " before ",
                " below",
                " for ",
                "して",
                "します",
                "が必要",
                "する必要",
            ]
            .iter()
            .any(|continuation| tail.starts_with(continuation))
    })
}

fn challenge_prompt(text: &str) -> bool {
    let text = text.strip_prefix("please ").unwrap_or(text);
    [
        "verify you are human",
        "verify that you are human",
        "verify that you are a human",
        "verify that you're human",
        "verify you're human",
        "verify you are a human",
        "confirm you are human",
        "prove you are human",
        "verify you are not a robot",
        "verify that you are not a robot",
        "verify you're not a robot",
        "verify that you're not a robot",
        "are you a robot",
        "prove your humanity",
        "complete the captcha",
        "solve the captcha",
        "complete the verification",
        "complete the security check",
        "checking your browser",
        "checking if the site connection is secure",
        "enable javascript and cookies to continue",
        "人間であることを確認",
        "人間かどうかを確認",
        "ロボットではないことを確認",
        "私はロボットではありません",
        "ロボットでないことを確認",
        "ブラウザを確認しています",
    ]
    .iter()
    .any(|prompt| instruction(text, prompt))
}

fn login_prompt(text: &str) -> bool {
    if matches!(text, "please sign in" | "please log in" | "please login") {
        return true;
    }
    let text = text.strip_prefix("please ").unwrap_or(text);
    [
        "sign in to continue",
        "log in to continue",
        "login to continue",
        "sign in to view",
        "sign in to view this page",
        "sign in to view this content",
        "log in to view",
        "log in to view this page",
        "log in to view this content",
        "you must sign in",
        "you must log in",
        "login required",
        "sign in required",
        "ログインしてください",
        "ログインが必要です",
        "このページを閲覧するにはログイン",
        "このページを表示するにはログイン",
        "このページを読むにはログイン",
        "続行するにはログイン",
        "閲覧するにはログイン",
    ]
    .iter()
    .any(|prompt| instruction(text, prompt))
}

pub(crate) async fn check_html(url: &Url, body: String) -> Result<String, super::FetchError> {
    inspect_html(url, body).await.map(|(body, _)| body)
}

/// Inspect possible access screens and robots meta tags before publishing
/// either the response or its extracted text to a cache. Entity references
/// may encode an otherwise inconspicuous robots tag.
pub(super) async fn inspect_html(
    url: &Url,
    body: String,
) -> Result<(String, crate::crawl::Directives), super::FetchError> {
    static SIGNAL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)password|captcha|turnstile|challenge-form|human|robot\b|verification|security check|your browser|connection is secure|cookies to continue|just a moment|sign in|log ?in|access denied|forbidden|too many requests|rate limit|人間|ロボット|ブラウザ|ログイン|アクセス|認証").unwrap()
    });
    static META: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)robots|rustxng|&#").unwrap());
    let inspect_access = login_url(url) || SIGNAL.is_match(&body);
    if !inspect_access && !META.is_match(&body) {
        return Ok((body, crate::crawl::Directives::default()));
    }
    let url = url.clone();
    crate::content::run_parser(move || {
        let html = crate::content::parse_html(&body)?;
        if inspect_access && let Some(issue) = AccessIssue::in_document(&url, &html) {
            return Err(super::FetchError::Access(issue));
        }
        Ok((
            body,
            crate::crawl::meta_directives(&html, crate::crawl::WEB_AGENT),
        ))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn short_access_prompts_survive_headings_and_split_markup() {
        for (path, body, issue) in [
            (
                "check",
                "<h1>Security check</h1><p>Please verify that you are a human to continue.</p>",
                AccessIssue::Challenge,
            ),
            (
                "check",
                "<title>Just a moment...</title><p>Checking your browser before accessing example.org.</p>",
                AccessIssue::Challenge,
            ),
            (
                "check",
                "<p>Please verify <b>you are</b> human.</p>",
                AccessIssue::Challenge,
            ),
            (
                "check",
                "<div id='challenge-form'><iframe src='/captcha'></iframe></div>",
                AccessIssue::Challenge,
            ),
            (
                "check",
                "<p>ロボットではないことを確認してください。</p>",
                AccessIssue::Challenge,
            ),
            (
                "check",
                "<main>人間であることを確認してください。</main>",
                AccessIssue::Challenge,
            ),
            (
                "members",
                "<p>このページを閲覧するにはログインが必要です。</p>",
                AccessIssue::LoginRequired,
            ),
            (
                "members",
                "<form><input type='PASSWORD'></form>",
                AccessIssue::LoginRequired,
            ),
            (
                "members",
                "<h1>Sign in</h1><p>Please sign in to continue.</p>",
                AccessIssue::LoginRequired,
            ),
            (
                "members",
                "<p>Please log in.</p>",
                AccessIssue::LoginRequired,
            ),
            (
                "login",
                "<title>Login</title><button>Continue</button>",
                AccessIssue::LoginRequired,
            ),
            (
                "members",
                "<main>Access denied</main>",
                AccessIssue::AccessDenied,
            ),
            (
                "busy",
                "<main>Too many requests.</main>",
                AccessIssue::RateLimited,
            ),
            (
                "check",
                "<title>Just a moment...</title><p>Waiting</p>",
                AccessIssue::Indeterminate,
            ),
        ] {
            let url = Url::parse(&format!("https://example.org/{path}")).unwrap();
            let result = check_html(&url, body.to_string()).await;
            assert!(
                matches!(result, Err(super::super::FetchError::Access(got)) if got == issue),
                "{body}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn lengthy_terms_do_not_hide_the_main_access_form() {
        let url = Url::parse("https://example.org/members").unwrap();
        let terms = "By continuing you agree to our terms of use and data policy. ".repeat(16);
        for (gate, issue) in [
            (
                "<form><input type=password></form>",
                AccessIssue::LoginRequired,
            ),
            (
                "<form><input type=password><button>Log in</button></form>",
                AccessIssue::LoginRequired,
            ),
            (
                "<h1>ログインが必要です</h1><form><input type=password></form>",
                AccessIssue::LoginRequired,
            ),
            (
                "<h1>Verify you are human</h1><div class=cf-turnstile></div>",
                AccessIssue::Challenge,
            ),
            (
                "<h1>Security check</h1><form id=challenge-form></form>",
                AccessIssue::Challenge,
            ),
            ("<h1>Verify you are human</h1>", AccessIssue::Challenge),
            (
                "<h1>Please verify you are human to continue.</h1>",
                AccessIssue::Challenge,
            ),
        ] {
            let body = format!("<main>{gate}<p>{terms}</p></main>");
            let result = check_html(&url, body).await;
            assert!(
                matches!(result, Err(super::super::FetchError::Access(got)) if got == issue),
                "{gate}: {result:?}"
            );
        }
        let guide = "This article explains how CAPTCHA works. ".repeat(16);
        for body in [
            format!(
                "<article><h1>Verify you are human</h1><p>{guide}</p></article><form><input type=password></form>"
            ),
            format!("<main><p>{guide}</p><form><input type=password></form></main>"),
            format!("<article><p>{guide}</p><div class=cf-turnstile></div></article>"),
            format!("<main>{guide}</main><aside><input type=password></aside>"),
        ] {
            let result = check_html(&url, body).await;
            assert!(result.is_ok(), "{result:?}");
        }
    }

    #[tokio::test]
    async fn an_article_can_discuss_captcha_or_show_an_optional_sign_in_form() {
        let url = Url::parse("https://example.org/guide").unwrap();
        for body in [
            "<title>Verify you are human explained</title><article>How web challenges work</article>",
            "<title>Verify you are human</title><article>When CAPTCHA appears</article>",
            "<article><h1>Verify you are human</h1><p>This CAPTCHA message appears in several browsers.</p></article>",
            "<article><h1>Verify you are human.</h1><p>This CAPTCHA prompt appears on many sites.</p></article>",
            "<article>Public article</article><div id='left-sidebar'><input type=password></div>",
            "<article>ログインが必要ですという通知の意味を説明します。</article>",
            "<article>CAPTCHA and passwords</article><aside><form><input type=password></form></aside>",
            "<div role=complementary><input type=password></div><p>Short report</p>",
            "<header><input type=password></header><main>Public information</main>",
            "<article>Public article</article><form class=sidebar><input type=password></form>",
            "<nav><button>Login</button></nav><main>CAPTCHA docs</main>",
            "<article>Article with comments</article><footer><div class=g-recaptcha></div></footer>",
            "<main>Visible</main><script>const example = 'Verify you are human';</script>",
            "<input type=password hidden><p>Public text</p>",
            "<title>CAPTCHA</title><p>Different kinds of human verification.</p>",
        ] {
            let result = check_html(&url, body.to_owned()).await;
            assert!(
                result.as_deref().is_ok_and(|s| s == body),
                "{body}: {result:?}"
            );
        }
    }
}
