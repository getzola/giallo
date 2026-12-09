use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use crate::RenderOptions;
use crate::registry::PLAIN_GRAMMAR_NAME;

/// A parsed code block parameters
#[derive(Debug)]
pub struct ParsedFence {
    /// Language in use, first word of the fence
    pub lang: String,
    /// Whether this is a diff
    pub diff: bool,
    /// An optional file to include, with an optional anchor
    /// Giallo does not do anything about that, it's up to the application to handle it in some way
    /// Anchors
    pub include: Option<(String, Option<String>)>,
    /// Any known render options
    pub options: RenderOptions,
    /// Whatever we don't recognize
    pub rest: BTreeMap<String, String>,
}

impl Default for ParsedFence {
    fn default() -> Self {
        Self {
            lang: PLAIN_GRAMMAR_NAME.to_string(),
            include: None,
            diff: false,
            options: RenderOptions::default(),
            rest: BTreeMap::new(),
        }
    }
}

fn parse_range(s: &str) -> Option<RangeInclusive<usize>> {
    match s.find('-') {
        Some(dash) => {
            let mut from = s[..dash].parse().ok()?;
            let mut to = s[dash + 1..].parse().ok()?;
            if to < from {
                std::mem::swap(&mut from, &mut to);
            }
            Some(from..=to)
        }
        None => {
            let val = s.parse().ok()?;
            Some(val..=val)
        }
    }
}

/// Parses a markdown fence in the same shape as Zola's.
///
/// Eg `rust,linenos,linenostart=10,hl_lines=1-3 5,hide_lines=2,name=test`
///
/// Elements are split by `,` and the first element is the language.
/// For values containing a `,`, wrap them in quotes `"`.
///
/// For the rest, order does not matter but the following attributes are specific:
/// - `linenos`: will set the options to show line numbers
/// - `linenostart=n`: will the options line number start to `n`
/// - `hl_lines=1-3 5`: will highlight those lines. Ranges are 1 inclusive and separated by spaces
/// - `hide_lines`: will hide those lines. Ranges are 1 inclusive and separated by spaces
/// - `diff`: will highlight it as a diff. If it's a git hunk with line information,
///   it will ignore `linenostart`
pub fn parse_markdown_fence(fence: &str) -> ParsedFence {
    if fence.trim().is_empty() {
        return ParsedFence::default();
    }

    let mut language = None;
    let mut options = RenderOptions::default();
    let mut rest = BTreeMap::new();
    let mut diff = false;
    let mut include = None;

    let trim_quotes = |s: &str| {
        s.trim()
            .trim_start_matches('"')
            .trim_end_matches('"')
            .to_string()
    };

    let mut items = Vec::new();
    let mut curr = String::new();
    let mut in_quotes = false;
    for c in fence.chars() {
        if c == '"' {
            in_quotes = !in_quotes;
            curr.push(c);
            continue;
        } else if c == ',' && !in_quotes {
            items.push(curr);
            curr = String::new();
        } else {
            curr.push(c);
        }
    }
    if !curr.is_empty() {
        items.push(curr);
    }

    for token in &items {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }

        let (key, value) = match token.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (token, None),
        };

        match key {
            "linenostart" => {
                if let Some(start) = value.and_then(|s| s.parse().ok()) {
                    options.line_number_start = start;
                }
            }
            "name" | "title" => {
                if let Some(v) = value {
                    options.name = Some(trim_quotes(v));
                }
            }
            "include" => {
                if let Some(v) = value {
                    let val = trim_quotes(v);
                    if val.is_empty() {
                        continue;
                    }
                    if let Some((file, anchor)) = val.rsplit_once('#') {
                        if anchor.is_empty() {
                            include = Some((file.to_string(), None));
                        } else if file.is_empty() {
                            continue;
                        } else {
                            include = Some((file.to_string(), Some(anchor.to_string())));
                        }
                    } else {
                        include = Some((val, None));
                    }
                }
            }
            "diff" if language.is_some() => diff = true,
            "linenos" => options.show_line_numbers = true,
            "hl_lines" => {
                if let Some(ranges_str) = value {
                    for range_str in ranges_str.split(' ') {
                        if let Some(range) = parse_range(range_str) {
                            options.highlight_lines.push(range);
                        }
                    }
                }
            }
            "hide_lines" => {
                if let Some(ranges_str) = value {
                    for range_str in ranges_str.split(' ') {
                        if let Some(range) = parse_range(range_str) {
                            options.hide_lines.push(range);
                        }
                    }
                }
            }
            key => {
                if let Some(value) = value {
                    rest.insert(key.to_string(), trim_quotes(value));
                } else if language.is_none() {
                    language = Some(key);
                } else {
                    rest.insert(key.to_string(), String::new());
                }
            }
        }
    }

    ParsedFence {
        lang: language.unwrap_or(PLAIN_GRAMMAR_NAME).to_string(),
        diff,
        options,
        rest,
        include,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_language_only() {
        let result = parse_markdown_fence("rust");
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options, RenderOptions::default());
        assert!(result.rest.is_empty());
    }

    #[test]
    fn test_options_only() {
        let result = parse_markdown_fence("linenos,hl_lines=1-3 5");
        assert_eq!(result.lang, PLAIN_GRAMMAR_NAME);
        assert!(result.options.show_line_numbers);
        assert_eq!(result.options.highlight_lines, vec![1..=3, 5..=5]);
    }

    #[test]
    fn test_multiple_languages_only() {
        let result = parse_markdown_fence("rust,wrap");
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options, RenderOptions::default());
        assert_eq!(result.rest.get("wrap"), Some(&String::new()));
    }

    #[test]
    fn test_empty_string() {
        let result = parse_markdown_fence("");
        assert_eq!(result.lang, PLAIN_GRAMMAR_NAME);
        assert_eq!(result.options, RenderOptions::default());
        assert!(result.rest.is_empty());
    }

    #[test]
    fn test_line_numbers() {
        let result = parse_markdown_fence("python,linenos");
        assert_eq!(result.lang, "python");
        assert!(result.options.show_line_numbers);
    }

    #[test]
    fn test_line_number_start() {
        let result = parse_markdown_fence("javascript,linenos,linenostart=5");
        assert_eq!(result.lang, "javascript");
        assert!(result.options.show_line_numbers);
        assert_eq!(result.options.line_number_start, 5);
    }

    #[test]
    fn test_highlight_lines_multiple() {
        let result = parse_markdown_fence("rust,hl_lines=1-3 5 7-9");
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options.highlight_lines, vec![1..=3, 5..=5, 7..=9]);
    }

    #[test]
    fn test_hide_lines() {
        let result = parse_markdown_fence("rust,hide_lines=2 4-6");
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options.hide_lines, vec![2..=2, 4..=6]);
    }

    #[test]
    fn test_metadata() {
        let result = parse_markdown_fence("rust,name=example,copy=true");
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options.name, Some("example".to_string()));
        assert_eq!(result.rest.get("copy"), Some(&"true".to_string()));
    }

    #[test]
    fn test_complex_combination() {
        let result = parse_markdown_fence(
            "rust,linenos,linenostart=10,hl_lines=1-3 5,hide_lines=2,name=test,copy,diff",
        );
        assert_eq!(result.lang, "rust");
        assert!(result.diff);
        assert!(result.include.is_none());
        assert_eq!(result.options.name, Some("test".to_string()));
        assert!(result.options.show_line_numbers);
        assert_eq!(result.options.line_number_start, 10);
        assert_eq!(result.options.highlight_lines, vec![1..=3, 5..=5]);
        assert_eq!(result.options.hide_lines, vec![2..=2]);
        assert_eq!(result.rest.get("copy"), Some(&String::new()));
    }

    #[test]
    fn ok_with_equal_in_value() {
        let result = parse_markdown_fence(r#"rust,title="hello=world""#);
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options.name, Some("hello=world".to_string()));
    }

    #[test]
    fn ok_with_comma_in_value() {
        let result = parse_markdown_fence(r#"rust,title="hello,world""#);
        assert_eq!(result.lang, "rust");
        assert_eq!(result.options.name, Some("hello,world".to_string()));
    }

    #[test]
    fn test_include() {
        let inputs = vec![
            (
                "@/hey.rs#anchor",
                Some(("@/hey.rs".to_string(), Some("anchor".to_string()))),
            ),
            ("@/hey.rs", Some(("@/hey.rs".to_string(), None))),
            ("", None),
            ("hey.rs#", Some(("hey.rs".to_string(), None))),
            ("#hey", None),
        ];
        for (input, expected) in inputs {
            let result = parse_markdown_fence(&format!(r#"include="{input}""#));
            assert_eq!(result.include, expected);
        }
    }
}
