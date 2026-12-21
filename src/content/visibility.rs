// SPDX-License-Identifier: AGPL-3.0-or-later
//! Visibility signals from HTML or an already rendered snapshot.

use std::borrow::Cow;

use cssparser::{Delimiter, ParseError, Parser, Token, parse_important};
use scraper::ElementRef;

/// A closed disclosure still displays its first summary.
fn collapsed(element: ElementRef<'_>) -> bool {
    element.value().name() == "details" && element.attr("open").is_none()
}

pub(super) fn children(
    element: ElementRef<'_>,
) -> impl DoubleEndedIterator<Item = ego_tree::NodeRef<'_, scraper::Node>> {
    let folded = collapsed(element);
    let summary = folded
        .then(|| {
            element
                .child_elements()
                .find(|child| child.value().name() == "summary")
        })
        .flatten();
    element
        .children()
        .filter(move |node| !folded || summary.is_some_and(|el| el.id() == node.id()))
}

pub(crate) fn displayed(element: ElementRef<'_>) -> bool {
    if hidden(element) {
        return false;
    }
    let mut child = element;
    for (depth, parent) in element.ancestors().filter_map(ElementRef::wrap).enumerate() {
        if depth >= super::MAX_HTML_DEPTH
            || matches!(
                parent.value().name(),
                "template" | "noscript" | "script" | "style"
            )
            || hidden(parent)
            || (collapsed(parent) && children(parent).next() != Some(*child))
        {
            return false;
        }
        child = parent;
    }
    true
}

pub(crate) fn hidden(element: ElementRef<'_>) -> bool {
    element.attr("hidden").is_some()
        || element.attr("inert").is_some()
        || element
            .attr("aria-hidden")
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("true"))
        || (element.value().name() == "dialog" && element.attr("open").is_none())
        || element.attr("style").is_some_and(hidden_style)
}

/// First parse whole CSS declarations. Quoted strings, custom properties and
/// overridden declarations must not hide an otherwise readable paragraph.
fn hidden_style(style: &str) -> bool {
    let mut css = Parser::new(style);
    let mut active = std::collections::BTreeMap::new();
    while !css.is_exhausted() {
        let declaration = css.parse_until_after(Delimiter::Semicolon, parse_declaration);
        if let Ok((name, matches, important)) = declaration {
            let entry = active.entry(name).or_insert((false, false));
            if important || !entry.1 {
                *entry = (matches, important);
            }
        }
    }
    let positioned = active.get("position").is_some_and(|&(yes, _)| yes);
    active.iter().any(|(name, &(yes, _))| {
        yes && match name.as_str() {
            "position" => false,
            "left" | "top" | "right" | "bottom" | "clip" => positioned,
            _ => true,
        }
    })
}

fn parse_declaration(p: &mut Parser<'_>) -> Result<(String, bool, bool), ParseError<()>> {
    let name = p.expect_ident_cloned()?.to_ascii_lowercase();
    p.expect_colon()?;
    let value = p.next()?.clone();
    let keyword = |word: &str| matches!(&value, Token::Ident(s) if s.eq_ignore_ascii_case(word));
    let matches = match name.as_str() {
        "display" => keyword("none"),
        "visibility" => keyword("hidden") || keyword("collapse"),
        "content-visibility" => keyword("hidden"),
        "opacity" => {
            matches!(value, Token::Number { value, .. } | Token::Percentage { unit_value: value, .. } if value <= 0.0)
        }
        "font-size" => zero(&value),
        "position" => keyword("absolute") || keyword("fixed"),
        "left" | "top" | "right" | "bottom" | "text-indent" => {
            matches!(&value, Token::Dimension { value, unit, .. } if *value <= -9999.0 && unit.eq_ignore_ascii_case("px"))
        }
        "clip" if matches!(&value, Token::Function(f) if f.eq_ignore_ascii_case("rect")) => p
            .parse_nested_block(|args| {
                for i in 0..4 {
                    if i > 0 {
                        let _ = args.try_parse(Parser::expect_comma);
                    }
                    if !zero(args.next()?) {
                        return Ok(false);
                    }
                }
                Ok(true)
            })?,
        "clip-path" if matches!(&value, Token::Function(f) if f.eq_ignore_ascii_case("inset")) => {
            p.parse_nested_block(|args| Ok(args.expect_percentage()? >= 0.5))?
        }
        "clip" | "clip-path" => false,
        _ => return Err(ParseError::custom(())),
    };
    let important = p.try_parse(parse_important).is_ok();
    Ok((name, matches, important))
}

fn zero(value: &Token<'_>) -> bool {
    matches!(
        value,
        Token::Number { value: 0.0, .. }
            | Token::Percentage {
                unit_value: 0.0,
                ..
            }
            | Token::Dimension { value: 0.0, .. }
    )
}

/// Joiners, variation selectors and combining marks can carry meaning.
/// Ignore discretionary line breaks and directional overrides in prose.
pub(crate) fn formatting(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

/// Carry original character positions into quote verification. Only discard a
/// joiner when it separates two ASCII letters or digits in a single word.
pub(crate) fn prose_chars(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let bytes = text.as_bytes();
    text.char_indices()
        .enumerate()
        .filter_map(move |(index, (byte, c))| {
            let splits_word = matches!(c, '\u{200c}' | '\u{200d}')
                && byte > 0
                && bytes[byte - 1].is_ascii_alphanumeric()
                && bytes
                    .get(byte + c.len_utf8())
                    .is_some_and(u8::is_ascii_alphanumeric);
            (!formatting(c) && !splits_word).then_some((index, c))
        })
}

pub(crate) fn prose(text: &str) -> Cow<'_, str> {
    if text.is_ascii() || !text.contains(|c| formatting(c) || matches!(c, '\u{200c}' | '\u{200d}'))
    {
        return Cow::Borrowed(text);
    }
    Cow::Owned(prose_chars(text).map(|(_, c)| c).collect())
}

/// Evidence available to an extractor. Neither case proves that a user
/// could see every retained glyph.
#[derive(Clone, Copy, Debug, serde::Serialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    HtmlOnly,
    ComputedStyles,
}

/// A bounded list of tag names, child counts and CSS exclusions. The original
/// HTML and its digest never include these hints.
#[derive(Debug, serde::Deserialize)]
pub struct Layout(String);

pub(crate) fn parse_snapshot(
    body: &str,
    layout: Option<&Layout>,
) -> Result<(scraper::Html, Visibility), String> {
    let mut document = super::parse_html(body)?;
    let visibility = apply_layout(&mut document, layout);
    Ok((document, visibility))
}

/// A round trip through an HTML parser can change the tree. Verify the whole
/// structure before assigning an observation to any element.
pub(crate) fn apply_layout(document: &mut scraper::Html, layout: Option<&Layout>) -> Visibility {
    let Some(layout) = layout.filter(|data| data.0.len() <= 128 * 1024) else {
        return Visibility::HtmlOnly;
    };
    let selector = scraper::Selector::parse("html, body, body *").expect("static selector");
    let mut rows = layout.0.split(',');
    let mut changes = Vec::new();
    for node in document.select(&selector) {
        let Some((state, tag, count)) = rows.next().and_then(|row| {
            let (state, rest) = row.split_at_checked(1)?;
            let (tag, count) = rest.rsplit_once(':')?;
            Some((state, tag, count.parse::<usize>().ok()?))
        }) else {
            return Visibility::HtmlOnly;
        };
        if !matches!(state, "+" | "-")
            || node.value().name() != tag
            || node.child_elements().count() != count
        {
            return Visibility::HtmlOnly;
        }
        if state == "-"
            || (node.attr("style").is_some()
                && !matches!(
                    tag,
                    "script" | "style" | "meta" | "link" | "template" | "annotation"
                ))
        {
            changes.push((node.id(), state == "-"));
        }
    }
    if rows.next().is_some() {
        return Visibility::HtmlOnly;
    }
    for (id, hidden) in changes {
        let mut node = document.tree.get_mut(id).expect("selected node");
        let scraper::Node::Element(element) = node.value() else {
            unreachable!()
        };
        // A stylesheet can override an inline declaration. Use the computed
        // decision in this extraction tree, preserving explicit hidden/ARIA.
        element
            .attrs
            .retain(|(name, _)| name.local.as_str() != "style");
        if hidden && element.attr("hidden").is_none() {
            let mut attribute = element.name.clone();
            attribute.ns = Default::default();
            attribute.prefix = None;
            attribute.local = "hidden".into();
            let index = element.attrs.partition_point(|(key, _)| key < &attribute);
            element.attrs.insert(index, (attribute, "".into()));
        }
    }
    Visibility::ComputedStyles
}
