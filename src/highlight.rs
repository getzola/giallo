use std::fmt::Write;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::grammars::GrammarId;
use crate::renderers::html::HtmlEscaped;
use crate::scope::{EMPTY_SCOPE_LIST, ScopeInterner, ScopeListId};
use crate::themes::compiled::ThemeType;
use crate::themes::css::{DARK_SUFFIX, LIGHT_SUFFIX};
use crate::themes::font_style::FontStyle;
use crate::themes::{Color, CompiledTheme, Style, ThemeVariant};
use crate::tokenizer::{Token, Tokenizer};
use crate::{DiffLine, Registry};

/// Options for highlighting by the registry, NOT rendering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HighlightOptions {
    pub(crate) lang: String,
    pub(crate) theme: ThemeVariant<String>,
    pub(crate) merge_whitespaces: bool,
    pub(crate) merge_same_style_tokens: bool,
    pub(crate) fallback_to_plain: bool,
    pub(crate) diff: bool,
}

impl HighlightOptions {
    /// Creates a new highlight options with the given language and theme.
    /// Language and themes are case-insensitive.
    ///
    /// For dual themes (light/dark), `merge_same_style_tokens` is automatically
    /// disabled since tokens might get merged differently depending on theme.
    /// Even if you set it back to `true`, it will be ignored when rendering.
    pub fn new(lang: impl AsRef<str>, theme: ThemeVariant<&str>) -> Self {
        let merge_same_style_tokens = matches!(theme, ThemeVariant::Single(_));
        let theme = match theme {
            ThemeVariant::Single(t) => ThemeVariant::Single(t.to_lowercase()),
            ThemeVariant::Dual { light, dark } => ThemeVariant::Dual {
                light: light.to_lowercase(),
                dark: dark.to_lowercase(),
            },
        };
        Self {
            lang: lang.as_ref().to_lowercase(),
            theme,
            merge_same_style_tokens,
            merge_whitespaces: true,
            fallback_to_plain: false,
            diff: false,
        }
    }

    /// Whitespace tokens are merged with the next non-ws tokens.
    pub fn merge_whitespace(mut self, value: bool) -> Self {
        self.merge_whitespaces = value;
        self
    }

    /// Merges tokens with the same style into a single token
    pub fn merge_same_style_tokens(mut self, value: bool) -> Self {
        self.merge_same_style_tokens = value;
        self
    }

    /// Whether to fallback to the plain grammar if the requested
    /// grammar is not found.
    pub fn fallback_to_plain(mut self, value: bool) -> Self {
        self.fallback_to_plain = value;
        self
    }

    /// Whether we're highlighting a diff
    pub fn diff(mut self, value: bool) -> Self {
        self.diff = value;
        self
    }

    pub(crate) fn as_merge_options(&self) -> MergingOptions {
        MergingOptions {
            merge_whitespaces: self.merge_whitespaces,
            merge_same_style_tokens: self.merge_same_style_tokens,
        }
    }
}

/// Highlighted code with language, theme, and tokens
#[derive(Debug, Clone)]
pub struct HighlightedCode<'a> {
    /// The requested language
    pub language: &'a str,
    /// The compiled theme(s) we got from the registry based on the requested themes
    pub theme: ThemeVariant<&'a CompiledTheme>,
    /// The generated tokens. Each line is a Vector
    pub tokens: Vec<Vec<HighlightedText>>,
    /// What each line from a diff pov
    pub diff_lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// A token with associated styling information
pub struct HighlightedText {
    /// The text from the input string for that specific token
    pub text: String,
    /// The assigned style. It can be a single theme or dual theme if light/dark
    /// support was requested.
    pub style: ThemeVariant<Style>,
}

impl HighlightedText {
    /// Renders this highlighted text using terminal ANSI escape codes
    pub(crate) fn as_ansi(
        &self,
        theme: &ThemeVariant<&CompiledTheme>,
        theme_type: Option<ThemeType>,
        bg_color: Option<Color>,
        f: &mut String,
    ) {
        let s = self.text.as_str();

        let (style, theme) = match (self.style, theme) {
            (ThemeVariant::Single(style), ThemeVariant::Single(theme)) => (style, theme),
            (
                ThemeVariant::Dual {
                    dark: dark_style, ..
                },
                ThemeVariant::Dual {
                    dark: dark_theme, ..
                },
            ) if theme_type == Some(ThemeType::Dark) => (dark_style, dark_theme),
            (
                ThemeVariant::Dual {
                    light: light_style, ..
                },
                ThemeVariant::Dual {
                    light: light_theme, ..
                },
            ) if theme_type == Some(ThemeType::Light) => (light_style, light_theme),
            _ => unreachable!(),
        };

        let default = &theme.default_style;
        if style == *default {
            f.push_str(s);
            return;
        }

        f.push_str("\x1b[");
        if style.foreground != default.foreground {
            style.foreground.as_ansi_fg(f);
        }
        if style.background != default.background {
            style.background.as_ansi_bg(f);
        }
        style.font_style.ansi_escapes(f);
        f.push('m');

        // Highlight background color
        if let Some(bg) = bg_color {
            f.push_str("\x1b[");
            bg.as_ansi_bg(f);
            f.push('m');
        }

        f.push_str(s);
        // reset
        f.push_str("\x1b[0m");
    }

    /// Renders this highlighted text as an HTML span element with either classes or inline style.
    pub(crate) fn as_html(
        &self,
        theme: &ThemeVariant<&CompiledTheme>,
        css_class_prefix: Option<&str>,
    ) -> String {
        let escaped = HtmlEscaped(self.text.as_str());

        // CSS class mode
        if let Some(prefix) = css_class_prefix {
            return self.as_css_html(theme, prefix, &escaped);
        }

        // Inline style mode
        match (&self.style, theme) {
            (ThemeVariant::Single(style), ThemeVariant::Single(t)) => {
                let default = &t.default_style;
                if *style == *default {
                    return format!("<span>{escaped}</span>");
                }

                let mut css = String::with_capacity(30);
                if style.foreground != default.foreground {
                    css.push_str(&style.foreground.as_css_color_property());
                }
                if style.background != default.background {
                    css.push_str(&style.background.as_css_bg_color_property());
                }
                for font_attr in style.font_style.css_attributes() {
                    css.push_str(font_attr);
                }
                format!(r#"<span style="{css}">{escaped}</span>"#)
            }
            (
                ThemeVariant::Dual { light, dark },
                ThemeVariant::Dual {
                    light: lt,
                    dark: dt,
                },
            ) => {
                let light_default = &lt.default_style;
                let dark_default = &dt.default_style;

                if *light == *light_default && *dark == *dark_default {
                    return format!("<span>{escaped}</span>");
                }

                let mut css = String::with_capacity(60);

                if light.foreground != light_default.foreground
                    || dark.foreground != dark_default.foreground
                {
                    css.push_str(&Color::as_css_light_dark_color_property(
                        &light.foreground,
                        &dark.foreground,
                    ));
                }

                if light.background != light_default.background
                    || dark.background != dark_default.background
                {
                    css.push_str(&Color::as_css_light_dark_bg_color_property(
                        &light.background,
                        &dark.background,
                    ));
                }

                for font_attr in light.font_style.css_attributes() {
                    css.push_str(font_attr);
                }

                if css.is_empty() {
                    format!("<span>{escaped}</span>")
                } else {
                    format!(r#"<span style="{css}">{escaped}</span>"#)
                }
            }
            _ => unreachable!(),
        }
    }

    fn as_css_html(
        &self,
        theme: &ThemeVariant<&CompiledTheme>,
        prefix: &str,
        escaped: &HtmlEscaped,
    ) -> String {
        let mut classes = String::new();

        let mut add_classes = |style: &Style, theme: &CompiledTheme, pref: &str| {
            if let Some(id) = theme.style_map.fg_id(style.foreground) {
                if !classes.is_empty() {
                    classes.push(' ');
                }
                write!(classes, "{pref}{id}").unwrap();
            }
            if let Some(id) = theme.style_map.bg_id(style.background) {
                if !classes.is_empty() {
                    classes.push(' ');
                }
                write!(classes, "{pref}bg{id}").unwrap();
            }
            let default_fs = theme.default_style.font_style;
            if style.font_style != default_fs {
                if style.font_style.contains(FontStyle::BOLD) {
                    write!(classes, " {pref}b").unwrap();
                }
                if style.font_style.contains(FontStyle::ITALIC) {
                    write!(classes, " {pref}i").unwrap();
                }
                if style.font_style.contains(FontStyle::UNDERLINE)
                    && style.font_style.contains(FontStyle::STRIKETHROUGH)
                {
                    write!(classes, " {pref}us").unwrap();
                } else if style.font_style.contains(FontStyle::UNDERLINE) {
                    write!(classes, " {pref}u").unwrap();
                } else if style.font_style.contains(FontStyle::STRIKETHROUGH) {
                    write!(classes, " {pref}s").unwrap();
                }
                if !default_fs.is_empty() && style.font_style.is_empty() {
                    write!(classes, " {pref}fr").unwrap();
                }
            }
        };

        match (&self.style, theme) {
            (ThemeVariant::Single(style), ThemeVariant::Single(t)) => {
                add_classes(style, t, prefix);
            }
            (
                ThemeVariant::Dual { light, dark },
                ThemeVariant::Dual {
                    light: lt,
                    dark: dt,
                },
            ) => {
                let ltp = format!("{prefix}{LIGHT_SUFFIX}");
                let dtp = format!("{prefix}{DARK_SUFFIX}");
                add_classes(light, lt, &ltp);
                add_classes(dark, dt, &dtp);
            }
            _ => unreachable!(),
        }

        if classes.is_empty() {
            format!("<span>{escaped}</span>")
        } else {
            format!(r#"<span class="{classes}">{escaped}</span>"#)
        }
    }
}

/// Options for token merging behavior
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergingOptions {
    pub merge_whitespaces: bool,
    pub merge_same_style_tokens: bool,
}

impl Default for MergingOptions {
    fn default() -> Self {
        Self {
            merge_whitespaces: true,
            merge_same_style_tokens: true,
        }
    }
}

/// Highlighter that applies theme styles to tokenized code
#[derive(Debug, Clone)]
pub(crate) struct Highlighter<'r> {
    // 1 theme for Single, 2 for Dual
    themes: Vec<&'r CompiledTheme>,
    // Separate cache per theme (max 2)
    // The index is the interned scopes id
    cache: [Vec<Option<Style>>; 2],
}

impl<'r> Highlighter<'r> {
    pub(crate) fn new(theme: ThemeVariant<&'r CompiledTheme>) -> Self {
        let themes = match theme {
            ThemeVariant::Single(style) => {
                vec![style]
            }
            ThemeVariant::Dual { light, dark } => {
                vec![light, dark]
            }
        };
        Self {
            themes,
            cache: [Vec::new(), Vec::new()],
        }
    }

    /// Match a scope stack against theme rules, building styles hierarchically
    /// like vscode-textmate does.
    fn match_scopes(
        &mut self,
        scope_interner: &ScopeInterner,
        scopes: ScopeListId,
    ) -> ThemeVariant<Style> {
        match self.themes.len() {
            1 => {
                let style = self.match_scopes_for_theme(scope_interner, scopes, 0);
                ThemeVariant::Single(style)
            }
            2 => {
                let light_style = self.match_scopes_for_theme(scope_interner, scopes, 0);
                let dark_style = self.match_scopes_for_theme(scope_interner, scopes, 1);
                ThemeVariant::Dual {
                    light: light_style,
                    dark: dark_style,
                }
            }
            _ => unreachable!("Highlighter supports only 1 or 2 themes"),
        }
    }

    /// Match scopes for a specific theme index with caching
    fn match_scopes_for_theme(
        &mut self,
        scope_interner: &ScopeInterner,
        scope_id: ScopeListId,
        theme_index: usize,
    ) -> Style {
        if let Some(Some(cached)) = self.cache[theme_index].get(scope_id.as_index()) {
            return *cached;
        }

        // cache miss, we compute the style
        self.cache[theme_index].resize(scope_interner.num_nodes(), None);
        let theme = self.themes[theme_index];

        let mut uncached = Vec::with_capacity(6);
        let mut current = scope_id;
        let mut current_style = theme.default_style;
        while current != EMPTY_SCOPE_LIST {
            if let Some(cached) = self.cache[theme_index][current.as_index()] {
                current_style = cached;
                break;
            }
            uncached.push(current);
            current = scope_interner.parent(current);
        }

        let scopes = scope_interner.get_scopes(scope_id);
        let ancestor_depth = scopes.len() - uncached.len();

        for (idx, node) in uncached.into_iter().rev().enumerate() {
            let current_scope_path = &scopes[0..ancestor_depth + idx + 1];
            for &rule_idx in theme.candidates_for(current_scope_path) {
                let rule = &theme.rules[rule_idx as usize];
                if rule.selector.matches(current_scope_path) {
                    current_style = rule.style_modifier.apply_to(&current_style);
                }
            }
            self.cache[theme_index][node.as_index()] = Some(current_style);
        }

        current_style
    }

    /// Apply highlighting to the given line
    pub(crate) fn highlight_line(
        &mut self,
        line: &str,
        line_tokens: Vec<Token>,
        scope_interner: &ScopeInterner,
        options: MergingOptions,
    ) -> Vec<HighlightedText> {
        if line_tokens.is_empty() {
            return Vec::new();
        }

        let mut line_result: Vec<(Range<usize>, ThemeVariant<Style>)> = line_tokens
            .into_iter()
            .map(|x| {
                let style = self.match_scopes(scope_interner, x.scopes);
                (x.span, style)
            })
            .collect();

        // first merge all ws by prepending to the next non-ws token
        if options.merge_whitespaces {
            let num_tokens = line_result.len();
            let mut merged: Vec<(Range<usize>, ThemeVariant<Style>)> =
                Vec::with_capacity(num_tokens);
            let mut carry_on_range: Option<Range<usize>> = None;

            for (idx, (span, theme_style)) in line_result.into_iter().enumerate() {
                let could_merge = !theme_style.has_decoration();
                let token_content = &line[span.clone()];
                let is_whitespace_with_next = could_merge
                    && token_content.chars().all(|c| c.is_whitespace())
                    && idx + 1 < num_tokens;

                if is_whitespace_with_next {
                    // Extend or initialize the carried range
                    carry_on_range = Some(match carry_on_range {
                        Some(range) => range.start..span.end,
                        None => span.clone(),
                    });
                } else if let Some(carried_range) = &carry_on_range {
                    // We've hit a non-whitespace token or the last token in the line
                    if could_merge {
                        // We can prepend all the WS to that token
                        merged.push((carried_range.start..span.end, theme_style))
                    } else {
                        // We need to push 2 tokens here, one for the carried WS and one
                        // for the current token
                        let ws_style = if self.themes.len() == 1 {
                            ThemeVariant::Single(self.themes[0].default_style)
                        } else {
                            ThemeVariant::Dual {
                                light: self.themes[0].default_style,
                                dark: self.themes[1].default_style,
                            }
                        };
                        merged.push((carried_range.clone(), ws_style));
                        merged.push((span, theme_style));
                    }
                    carry_on_range = None;
                } else {
                    merged.push((span, theme_style));
                }
            }

            line_result = merged;
        }

        // then merge same style tokens after we did the WS
        if options.merge_same_style_tokens && self.themes.len() == 1 {
            let num_tokens = line_result.len();
            let mut merged: Vec<(Range<usize>, ThemeVariant<Style>)> =
                Vec::with_capacity(num_tokens);

            for (span, theme_style) in line_result {
                if let Some((prev_span, prev_theme_style)) = merged.last_mut() {
                    if &theme_style == prev_theme_style {
                        prev_span.end = span.end;
                    } else {
                        merged.push((span, theme_style));
                    }
                } else {
                    merged.push((span, theme_style));
                }
            }

            line_result = merged;
        }

        // then transform into HighlightedText
        line_result
            .into_iter()
            .map(|(span, style)| HighlightedText {
                style,
                text: line[span].to_string(),
            })
            .collect()
    }
}

/// A line by line highlighter
/// You need to create a new `LineHighlighter` for each new document you want to highlight,
/// otherwise you might have to issues if you try to re-use them.
#[derive(Debug)]
pub struct LineHighlighter<'r> {
    pub(crate) tokenizer: Tokenizer<'r>,
    highlighter: Highlighter<'r>,
    theme: ThemeVariant<&'r CompiledTheme>,
    merging_options: MergingOptions,
}

impl<'r> LineHighlighter<'r> {
    pub(crate) fn new(
        registry: &'r Registry,
        base_grammar_id: GrammarId,
        theme: ThemeVariant<&'r CompiledTheme>,
        merging_options: MergingOptions,
    ) -> Self {
        let tokenizer = Tokenizer::new(base_grammar_id, registry);
        let highlighter = Highlighter::new(theme);
        Self {
            tokenizer,
            highlighter,
            merging_options,
            theme,
        }
    }

    /// Call this method to highlight a line from the same document.
    pub fn highlight(&mut self, line: &str) -> Vec<HighlightedText> {
        self.highlight_diff_line(line, None)
    }

    pub(crate) fn highlight_diff_line(
        &mut self,
        line: &str,
        diff_line: Option<DiffLine>,
    ) -> Vec<HighlightedText> {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let tokens = self.tokenizer.tokenize_line(line, diff_line);
        self.highlighter.highlight_line(
            line,
            tokens,
            &self.tokenizer.scope_interner,
            self.merging_options,
        )
    }

    /// The current theme(s) in use
    pub fn theme(&self) -> &ThemeVariant<&'r CompiledTheme> {
        &self.theme
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::{EMPTY_SCOPE_LIST, Scope, ScopeInterner};
    use crate::themes::compiled::{CompiledThemeRule, StyleModifier, ThemeType};
    use crate::themes::compiled::{RulesByPrefix, StyleMap};
    use crate::themes::font_style::FontStyle;
    use crate::themes::raw::{Colors, TokenColorRule, TokenColorSettings};
    use crate::themes::selector::parse_selector;
    use crate::themes::{Color, CompiledTheme, RawTheme};
    use crate::tokenizer::Token;
    use std::ops::Range;
    use std::path::PathBuf;

    // Helper functions
    fn scope(name: &str) -> Scope {
        Scope::new(name)[0]
    }

    fn color(hex: &str) -> Color {
        Color::from_hex(hex).unwrap()
    }

    fn token(interner: &mut ScopeInterner, start: usize, end: usize, scope_name: &str) -> Token {
        Token {
            span: Range { start, end },
            scopes: interner.extend(EMPTY_SCOPE_LIST, &[scope(scope_name)]),
        }
    }

    fn test_theme() -> CompiledTheme {
        let rules = vec![
            CompiledThemeRule {
                selector: parse_selector("comment").unwrap(),
                style_modifier: StyleModifier {
                    foreground: Some(color("#6A9955")),
                    background: None,
                    font_style: Some(FontStyle::ITALIC),
                },
            },
            CompiledThemeRule {
                selector: parse_selector("keyword").unwrap(),
                style_modifier: StyleModifier {
                    foreground: Some(color("#569CD6")),
                    background: None,
                    font_style: Some(FontStyle::BOLD),
                },
            },
        ];
        let default_style = Style {
            foreground: color("#D4D4D4"),
            background: color("#1E1E1E"),
            font_style: FontStyle::default(),
        };
        let style_map = StyleMap::new(&rules, default_style);
        let rules_by_prefix = RulesByPrefix::new(&rules);
        CompiledTheme {
            name: "Test".to_string(),
            theme_type: ThemeType::Dark,
            default_style,
            line_number_foreground: None,
            highlight_background: None,
            diff_added_background: Color::DEFAULT_DIFF_ADDED_BG,
            diff_removed_background: Color::DEFAULT_DIFF_REMOVED_BG,
            style_map,
            rules,
            rules_by_prefix,
        }
    }

    #[test]
    fn test_match_scopes() {
        let test_theme = ThemeVariant::Single(&test_theme());
        let mut interner = ScopeInterner::default();
        let comment = interner.extend(EMPTY_SCOPE_LIST, &[scope("comment")]);
        let keyword = interner.extend(EMPTY_SCOPE_LIST, &[scope("keyword")]);
        let unknown = interner.extend(EMPTY_SCOPE_LIST, &[scope("unknown")]);
        let mut highlighter = Highlighter::new(test_theme);

        // Test matching scopes
        let ThemeVariant::Single(comment_style) = highlighter.match_scopes(&interner, comment)
        else {
            unreachable!()
        };
        assert_eq!(comment_style.foreground, color("#6A9955"));
        assert_eq!(comment_style.font_style, FontStyle::ITALIC);

        let ThemeVariant::Single(keyword_style) = highlighter.match_scopes(&interner, keyword)
        else {
            unreachable!()
        };
        assert_eq!(keyword_style.foreground, color("#569CD6"));
        assert_eq!(keyword_style.font_style, FontStyle::BOLD);

        // Test unmatched scope returns default
        let unknown_style = highlighter.match_scopes(&interner, unknown);
        assert_eq!(
            unknown_style,
            ThemeVariant::Single(highlighter.themes[0].default_style)
        );
    }

    #[test]
    fn test_highlight_tokens() {
        let test_theme = ThemeVariant::Single(&test_theme());
        let mut interner = ScopeInterner::default();
        let tokens = vec![
            vec![
                token(&mut interner, 0, 2, "keyword"),
                token(&mut interner, 3, 8, "unknown"),
            ],
            vec![token(&mut interner, 0, 2, "comment")],
        ];
        let mut highlighter = Highlighter::new(test_theme);
        let content = "if hello\n//";

        let highlighted: Vec<_> = content
            .split('\n')
            .zip(tokens)
            .map(|(line, tokens)| {
                highlighter.highlight_line(line, tokens, &interner, MergingOptions::default())
            })
            .collect();

        assert_eq!(highlighted.len(), 2);
        assert_eq!(highlighted[0].len(), 2);
        assert_eq!(highlighted[1].len(), 1);

        // Keyword token
        assert_eq!(highlighted[0][0].text, "if");
        let ThemeVariant::Single(s) = &highlighted[0][0].style else {
            unreachable!()
        };
        assert_eq!(s.foreground, color("#569CD6"));

        // Unknown token uses default
        assert_eq!(highlighted[0][1].text, "hello");
        let ThemeVariant::Single(s) = &highlighted[0][1].style else {
            unreachable!()
        };
        assert_eq!(s.foreground, color("#D4D4D4"));

        // Comment token
        assert_eq!(highlighted[1][0].text, "//");
        let ThemeVariant::Single(s) = &highlighted[1][0].style else {
            unreachable!()
        };
        assert_eq!(s.foreground, color("#6A9955"));
    }

    #[test]
    fn test_style_modifier_apply_to() {
        let base = Style {
            foreground: color("#FFFFFF"),
            background: color("#000000"),
            font_style: FontStyle::default(),
        };

        let modifier = StyleModifier {
            foreground: Some(color("#FF0000")),
            background: None,
            font_style: Some(FontStyle::BOLD),
        };

        let result = modifier.apply_to(&base);
        assert_eq!(result.foreground, color("#FF0000"));
        assert_eq!(result.background, color("#000000")); // unchanged
        assert_eq!(result.font_style, FontStyle::BOLD);
    }

    #[test]
    fn test_theme_inheritance() {
        // Create RawTheme using proper theme structure
        let raw_theme = RawTheme {
            name: "Inheritance Test".to_string(),
            kind: Some("dark".to_string()),
            colors: Colors {
                foreground: "#D4D4D4".to_string(),
                background: "#1E1E1E".to_string(),
                highlight_background: None,
                line_number_foreground: None,
                diff_added_background: None,
                diff_removed_background: None,
            },
            token_colors: vec![
                // Parent: constant - has both foreground and fontStyle
                TokenColorRule {
                    scope: vec!["constant".to_string()],
                    settings: TokenColorSettings {
                        foreground: Some("#300000".to_string()),
                        background: None,
                        font_style: Some("italic".to_string()),
                    },
                },
                // Child: constant.numeric - only foreground (should inherit italic)
                TokenColorRule {
                    scope: vec!["constant.numeric".to_string()],
                    settings: TokenColorSettings {
                        foreground: Some("#400000".to_string()),
                        background: None,
                        font_style: None, // Should inherit italic from constant
                    },
                },
                // Grandchild: constant.numeric.hex - only fontStyle (should inherit foreground)
                TokenColorRule {
                    scope: vec!["constant.numeric.hex".to_string()],
                    settings: TokenColorSettings {
                        foreground: None, // Should inherit #400000 from constant.numeric
                        background: None,
                        font_style: Some("bold".to_string()),
                    },
                },
            ],
        };

        // Compile using proper pipeline (automatically sorts by specificity)
        let inheritance_theme = CompiledTheme::from_raw_theme(raw_theme).unwrap();
        let mut interner = ScopeInterner::default();
        let constant = interner.extend(EMPTY_SCOPE_LIST, &[scope("constant")]);
        let numeric = interner.extend(
            EMPTY_SCOPE_LIST,
            &[scope("constant"), scope("constant.numeric")],
        );
        let hex = interner.extend(
            EMPTY_SCOPE_LIST,
            &[
                scope("constant"),
                scope("constant.numeric"),
                scope("constant.numeric.hex"),
            ],
        );
        let mut highlighter = Highlighter::new(ThemeVariant::Single(&inheritance_theme));

        // Test: constant should get its own values
        let ThemeVariant::Single(style) = highlighter.match_scopes(&interner, constant) else {
            unreachable!()
        };
        assert_eq!(style.foreground, color("#300000"));
        assert_eq!(style.font_style, FontStyle::ITALIC);

        // Test: constant.numeric should inherit fontStyle from constant but override foreground
        let ThemeVariant::Single(style) = highlighter.match_scopes(&interner, numeric) else {
            unreachable!()
        };
        assert_eq!(style.foreground, color("#400000")); // Overridden
        assert_eq!(style.font_style, FontStyle::ITALIC);

        // Test: constant.numeric.hex should inherit foreground from constant.numeric but override fontStyle
        let ThemeVariant::Single(style) = highlighter.match_scopes(&interner, hex) else {
            unreachable!()
        };
        assert_eq!(style.foreground, color("#400000")); // Should inherit from constant.numeric
        assert_eq!(style.font_style, FontStyle::BOLD); // Overridden
    }

    #[test]
    fn test_real_world_theme_inheritance() {
        // Load the Vitesse Black theme - a real production theme
        let theme_path =
            PathBuf::from("grammars-themes/packages/tm-themes/themes/vitesse-black.json");
        let raw_theme = RawTheme::load_from_file(theme_path).unwrap();
        let compiled_theme = CompiledTheme::from_raw_theme(raw_theme).unwrap();
        let mut interner = ScopeInterner::default();

        // Test real tokenizer output from ASP.NET Core Razor with invalid HTML tag
        // Token 1: '<' - HTML tag begin punctuation
        let token1_scopes = interner.extend(
            EMPTY_SCOPE_LIST,
            &[
                scope("text.aspnetcorerazor"),
                scope("meta.element.structure.svg.html"),
                scope("meta.element.object.svg.foreignObject.html"),
                scope("meta.element.other.invalid.html"),
                scope("meta.tag.other.invalid.start.html"),
                scope("punctuation.definition.tag.begin.html"),
            ],
        );

        // Token 2: 'p' - Invalid/unrecognized HTML tag name
        let token2_scopes = interner.extend(
            EMPTY_SCOPE_LIST,
            &[
                scope("text.aspnetcorerazor"),
                scope("meta.element.structure.svg.html"),
                scope("meta.element.object.svg.foreignObject.html"),
                scope("meta.element.other.invalid.html"),
                scope("meta.tag.other.invalid.start.html"),
                scope("entity.name.tag.html"),
                scope("invalid.illegal.unrecognized-tag.html"),
            ],
        );

        // Token 3: '>' - HTML tag end punctuation
        let token3_scopes = interner.extend(
            EMPTY_SCOPE_LIST,
            &[
                scope("text.aspnetcorerazor"),
                scope("meta.element.structure.svg.html"),
                scope("meta.element.object.svg.foreignObject.html"),
                scope("meta.element.other.invalid.html"),
                scope("meta.tag.other.invalid.start.html"),
                scope("punctuation.definition.tag.end.html"),
            ],
        );

        let mut highlighter = Highlighter::new(ThemeVariant::Single(&compiled_theme));
        let style1 = highlighter.match_scopes(&interner, token1_scopes);
        let style2 = highlighter.match_scopes(&interner, token2_scopes);
        let style3 = highlighter.match_scopes(&interner, token3_scopes);

        // Verify that styles are not default (theme inheritance is working)
        assert_ne!(style1, ThemeVariant::Single(compiled_theme.default_style));
        assert_ne!(style2, ThemeVariant::Single(compiled_theme.default_style));
        assert_ne!(style3, ThemeVariant::Single(compiled_theme.default_style));

        // Token 2 should have distinct styling due to invalid.illegal scope
        // which typically gets error/warning colors in themes
        assert_ne!(style1, style2);
        assert_ne!(style2, style3);

        // Token 'p' should get pink color from invalid.illegal rule (#FDAEB7)
        let ThemeVariant::Single(s2) = &style2 else {
            unreachable!()
        };
        assert_eq!(
            s2.foreground,
            Color {
                r: 253,
                g: 174,
                b: 183,
                a: 255,
            }
        );
    }

    #[test]
    fn test_as_html_empty() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Single(test_theme.default_style),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), None);
        insta::assert_snapshot!(res, @"<span>hello</span>");
    }

    #[test]
    fn test_as_html_content_escape() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "<script></script>".to_string(),
            style: ThemeVariant::Single(test_theme.default_style),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), None);
        insta::assert_snapshot!(res, @"<span>&lt;script&gt;&lt;/script&gt;</span>");
    }

    #[test]
    fn test_as_html_hex_fg_diff() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Single(Style {
                foreground: color("#FFFF00"),
                ..test_theme.default_style
            }),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), None);
        insta::assert_snapshot!(res, @r#"<span style="color: #FFFF00;">hello</span>"#);
    }

    #[test]
    fn test_as_html_hex_bg_diff() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Single(Style {
                background: color("#FFFF00"),
                ..test_theme.default_style
            }),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), None);
        insta::assert_snapshot!(res, @r#"<span style="background-color: #FFFF00;">hello</span>"#);
    }

    #[test]
    fn test_as_html_hex_fontstyle_diff() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Single(Style {
                font_style: FontStyle::ITALIC,
                ..test_theme.default_style
            }),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), None);
        insta::assert_snapshot!(res, @r#"<span style="font-style: italic;">hello</span>"#);
    }

    #[test]
    fn test_as_html_hex_completely_different() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Single(Style {
                foreground: color("#FFFF00"),
                background: color("#FFFF00"),
                font_style: FontStyle::ITALIC,
            }),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), None);
        insta::assert_snapshot!(res, @r#"<span style="color: #FFFF00;background-color: #FFFF00;font-style: italic;">hello</span>"#);
    }

    #[test]
    fn test_as_html_dual_both_default() {
        let light = test_theme();
        let dark = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Dual {
                light: light.default_style,
                dark: dark.default_style,
            },
        };
        let res = ht.as_html(
            &ThemeVariant::Dual {
                light: &light,
                dark: &dark,
            },
            None,
        );
        insta::assert_snapshot!(res, @"<span>hello</span>");
    }

    #[test]
    fn test_as_html_dual_fg_differs() {
        let light = test_theme();
        let dark = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Dual {
                light: Style {
                    foreground: color("#FF0000"),
                    ..light.default_style
                },
                dark: Style {
                    foreground: color("#00FF00"),
                    ..dark.default_style
                },
            },
        };
        let res = ht.as_html(
            &ThemeVariant::Dual {
                light: &light,
                dark: &dark,
            },
            None,
        );
        insta::assert_snapshot!(res, @r#"<span style="color: light-dark(#FF0000, #00FF00);">hello</span>"#);
    }

    #[test]
    fn test_as_html_dual_bg_differs() {
        let light = test_theme();
        let dark = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Dual {
                light: Style {
                    background: color("#FFFFFF"),
                    ..light.default_style
                },
                dark: Style {
                    background: color("#000000"),
                    ..dark.default_style
                },
            },
        };
        let res = ht.as_html(
            &ThemeVariant::Dual {
                light: &light,
                dark: &dark,
            },
            None,
        );
        insta::assert_snapshot!(res, @r#"<span style="background-color: light-dark(#FFFFFF, #000000);">hello</span>"#);
    }

    #[test]
    fn test_as_html_dual_both_differ() {
        let light = test_theme();
        let dark = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Dual {
                light: Style {
                    foreground: color("#FF0000"),
                    background: color("#FFFFFF"),
                    font_style: FontStyle::BOLD,
                },
                dark: Style {
                    foreground: color("#00FF00"),
                    background: color("#000000"),
                    font_style: FontStyle::BOLD,
                },
            },
        };
        let res = ht.as_html(
            &ThemeVariant::Dual {
                light: &light,
                dark: &dark,
            },
            None,
        );
        insta::assert_snapshot!(res, @r#"<span style="color: light-dark(#FF0000, #00FF00);background-color: light-dark(#FFFFFF, #000000);font-weight: bold;">hello</span>"#);
    }

    #[test]
    fn test_as_html_with_css_classes() {
        let test_theme = test_theme();
        let ht = HighlightedText {
            text: "hello".to_string(),
            style: ThemeVariant::Single(Style {
                foreground: color("#6A9955"),
                font_style: FontStyle::ITALIC,
                ..test_theme.default_style
            }),
        };
        let res = ht.as_html(&ThemeVariant::Single(&test_theme), Some("g-"));
        // Should have a foreground color class and italic class
        assert!(res.contains("g-"));
        assert!(res.contains("g-i"));
        assert!(res.starts_with("<span class=\""));
    }
}
