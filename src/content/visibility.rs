// SPDX-License-Identifier: AGPL-3.0-or-later
//! Visibility signals available without requesting a stylesheet or running a page.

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
    for parent in element.ancestors().filter_map(ElementRef::wrap) {
        if hidden(parent) || (collapsed(parent) && children(parent).next() != Some(*child)) {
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
    matches!(c, '\u{ad}' | '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

pub(crate) fn prose(text: &str) -> Cow<'_, str> {
    if text.is_ascii() || !text.contains(formatting) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.chars().filter(|&c| !formatting(c)).collect())
}
