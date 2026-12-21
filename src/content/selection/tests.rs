// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use serde_json::{Value, json};

const HEAD: &str = "Ownership";
const LEAD: &str = "Each value has one owner.";
const BODY: &str =
    "Each value has one owner. The owner drops that value once its scope comes to an end.";

fn choose(raw: &str) -> Option<BodySource> {
    automatic(&Url::parse("https://example.test/page").unwrap(), raw)
        .unwrap()
        .and_then(|s| s.source)
}

fn page(script: &str) -> String {
    format!("<main><h1>{HEAD}</h1><p>{LEAD}</p></main>{script}")
}

fn next(article: &Value) -> String {
    page(&format!(
        r#"<script type="application/json" id="__NEXT_DATA__">{}</script>"#,
        json!({"props":{"pageProps":{"article":article}}})
    ))
}

fn published() -> Value {
    json!({"title":HEAD,"url":"/page","body":BODY,"status":"published","visibility":"public"})
}

#[test]
fn sufficient_visible_html_depends_on_the_page() {
    for (name, html) in [
        ("article", format!("<h1>{HEAD}</h1><p>{BODY}</p>")),
        ("docs", "<h1>Build the client</h1><pre>cargo build --locked</pre>".into()),
        ("service", "<section><h2>Build faster</h2><p>Compile artifacts only once.</p></section><section><h2>Deploy</h2><p>Serve files worldwide.</p></section>".into()),
        ("forum", "<p class=post>Who owns the value after moving it?</p><p class=reply>The new owner does.</p>".into()),
        ("collection", "<article><a href='/a'>Volume one of two</a></article><article><a href='/b'>Volume two of two</a></article>".into()),
        ("listing", "<ul><li><a href='/a'>January</a></li><li><a href='/b'>February</a></li><li><a href='/c'>March</a></li></ul>".into()),
        ("product", "<div class=product><h1>Guide</h1><span class=price>¥800</span></div>".into()),
    ] {
        assert_eq!(choose(&format!("<main>{html}</main><script></script>")), Some(BodySource::Html), "{name}");
    }
    for (name, html) in [
        (
            "blank product price",
            "<div class=product><h1>Guide</h1><span class=price>Loading…</span></div>".into(),
        ),
        (
            "hidden product price",
            format!(
                "<div class=product><h1>Guide</h1><p>{}</p><span class=price hidden>¥800</span></div>",
                BODY.repeat(4)
            ),
        ),
        (
            "empty example",
            "<h1>Build the client and read the guide</h1><pre></pre>".into(),
        ),
        (
            "one post",
            format!(
                "<p class=post>{}</p><p class=reply hidden>Response</p>",
                BODY.repeat(4)
            ),
        ),
    ] {
        assert_eq!(
            choose(&format!("<main>{html}</main><script></script>")),
            None,
            "{name}"
        );
    }
}

#[test]
fn markdown_detection_respects_media_type_and_keeps_generic_code() {
    for (mime, path, raw, expected) in [
        ("text/markdown", "/p", "hello", true),
        ("text/x-markdown", "/p", "fn call<T>()", true),
        ("text/plain", "/README.MD?lang=en", "fn call<T>()", true),
        ("text/plain", "/p.mdx", "fn call<T>()", true),
        ("text/plain", "/p", "# heading\n\nfn call<T>()", true),
        ("text/plain", "/README.md", "<html><main>HTML</main>", false),
        ("application/json", "/p.md", "# heading", false),
        ("text/plain", "/p", "plain message", false),
    ] {
        let url = Url::parse(&format!("https://example.test{path}")).unwrap();
        let selected = Selection::response(mime, &url, raw);
        assert_eq!(
            selected.source == Some(BodySource::Markdown),
            expected,
            "{mime} {path}"
        );
        if expected {
            assert_eq!(selected.parse(raw).unwrap().markdown(None, 512).0, raw);
        }
    }
}

#[test]
fn publication_and_identity_must_be_unambiguous() {
    assert_eq!(choose(&next(&published())), Some(BodySource::NextJs));
    for (key, value) in [
        ("url", json!("")),
        ("url", json!("/another")),
        ("title", json!("another")),
        ("visibility", json!("private")),
        ("status", json!("draft")),
        ("isAccessibleForFree", json!(false)),
        ("requiresAuth", json!(true)),
        ("body", json!(format!("another excerpt{BODY}"))),
        ("body", json!(format!("{BODY}<p hidden>private</p>"))),
    ] {
        let mut article = published();
        article[key] = value;
        assert_eq!(choose(&next(&article)), None, "{key}");
    }
    let raw = next(&published());
    for suspect in [
        raw.replace("<p>", "<p hidden>"),
        raw.replace("<script", "<script hidden"),
        raw.replace("application/json", "text/javascript"),
        raw.replace("<script", "<script src='/another'"),
        raw.replace("</h1>", "</h1></main><main>"),
        raw.replace("pageProps\":{", "pageProps\":{\"requiresLogin\":true,"),
    ] {
        assert_eq!(choose(&suspect), None);
    }
}

#[test]
fn nuxt_does_not_expand_graphs_or_ignore_parent_restrictions() {
    for table in [
        json!([{"data":1,"requiresAuth":8},{"article":2},{"url":3,"title":4,"body":5,"visibility":6,"status":7},"/page",HEAD,BODY,"public","published",true]),
        json!([{"data":1},{"article":2,"isPublic":8},{"url":3,"title":4,"body":5,"visibility":6,"status":7},"/page",HEAD,BODY,"public","published",false]),
        json!([{"data":0}]),
        json!([{"data":9}]),
    ] {
        let script =
            format!(r#"<script type="application/json" id="__NUXT_DATA__">{table}</script>"#);
        assert_eq!(choose(&page(&script)), None);
    }
}

#[test]
fn excessive_json_is_ignored_even_if_the_article_fits() {
    let mut article = published();
    for padding in [
        json!("a".repeat(256 * 1024)),
        json!(vec![1; 8200]),
        (0..26).fold(Value::Null, |v, _| json!([v])),
    ] {
        article["extra"] = padding;
        assert_eq!(choose(&next(&article)), None);
    }
}

#[test]
fn records_respect_access_flags_at_the_graph_and_article_levels() {
    let hidden = "privatecanary";
    for root in [
        json!({"requiresLogin":true,"@graph":[{"@type":"Product","name":hidden}]}),
        json!({"@type":"TechArticle","name":"public","viewer":{"id":hidden},"author":{"name":"Ada","email":hidden}}),
        json!({"@type":"NewsArticle","headline":HEAD,"articleBody":hidden}),
        json!({"@type":"Product","name":hidden,"visibility":"private"}),
    ] {
        let raw = format!(r#"<script type="application/ld+json">{root}</script>"#);
        let records = crate::extract::records_from_document(
            "https://example.test/page",
            &Html::parse_document(&raw),
            10,
        );
        assert!(!serde_json::to_string(&records).unwrap().contains(hidden));
    }
}

#[test]
fn conflicting_publication_keys_are_not_a_grant() {
    let duplicated = next(&published()).replace(
        r#""visibility":"public""#,
        r#""visibility":"private","visibility":"public""#,
    );
    assert_eq!(choose(&duplicated), None);
}

#[test]
fn conflicting_article_evidence_requires_authorized_rendering() {
    let state = next(&published());
    for (free, body, expected) in [
        (true, BODY.to_owned(), Some(BodySource::JsonLd)),
        (false, BODY.to_owned(), None),
        (true, format!("{BODY} Additional text."), None),
    ] {
        let article = json!({"@type":"Article","url":"/page","headline":HEAD,
            "articleBody":body,"isAccessibleForFree":free});
        let script = format!(r#"<script type="application/ld+json">{article}</script>"#);
        assert_eq!(choose(&format!("{state}{script}")), expected);
    }
}
