use std::collections::BTreeMap;
use std::fmt::{self, Write};

use crate::diff::{DiffLine, get_diff_line_numbers};
use crate::highlight::HighlightedCode;
use crate::renderers::{DiffLineNumbers, RenderOptions};
use crate::themes::css::{DARK_SUFFIX, LIGHT_SUFFIX};
use crate::themes::{Color, ThemeVariant};
use serde::{Deserialize, Serialize};

/// Where to put the additional attributes
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DataAttrPosition {
    /// On the <pre> only
    Pre,
    #[default]
    /// On the <code> only
    Code,
    /// On both <pre> and <code>
    Both,
    /// Nowhere
    None,
}

/// Extra HTML content to include in the `<pre>` block.
///
/// This may be used to add extra UI elements to highlighted code blocks, e.g. a "Copy" button.
#[derive(Debug, PartialEq, Clone, Default, Serialize, Deserialize)]
pub struct ExtraHtmlContent {
    /// Additional HTML to insert **before** the `<code>` element.
    ///
    /// This string will _not_ be escaped automatically by [`HtmlRenderer`]. The caller is
    /// responsible for ensuring the correctness of the final HTML output.
    pub before: Option<String>,
    /// Additional HTML to insert **after** the `<code>` element.
    ///
    /// This string will _not_ be escaped automatically by [`HtmlRenderer`]. The caller is
    /// responsible for ensuring the correctness of the final HTML output.
    pub after: Option<String>,
}

#[derive(Debug, PartialEq, Clone, Serialize, Deserialize)]
/// A renderer that will output proper HTML code
pub struct HtmlRenderer {
    /// Any metadata we want to add as `<code>` data-* attribute
    pub other_metadata: BTreeMap<String, String>,
    /// Where to put the data attributes on the code blocks
    pub data_attr_position: DataAttrPosition,
    /// If set, output CSS classes instead of inline styles.
    /// The value is the class prefix (e.g., "g-" produces classes like "g-keyword").
    /// Generate corresponding CSS stylesheets using `Registry::generate_css`.
    pub css_class_prefix: Option<String>,
    /// Any extra HTML content to add before or after the `<code>` element
    pub extra_html_content: ExtraHtmlContent,
    /// If css output should set color-scheme when using a dual theme
    ///
    /// The default is `true`, which emits an inline `color-scheme` rule for every code block.
    ///
    /// If set to `false`, no `color-scheme` rule will be emitted.
    /// Use this option if you set `color-scheme` elsewhere and want it to apply to code blocks.
    pub add_color_scheme: bool,
}

impl Default for HtmlRenderer {
    fn default() -> Self {
        Self {
            other_metadata: Default::default(),
            data_attr_position: Default::default(),
            css_class_prefix: Default::default(),
            extra_html_content: Default::default(),
            add_color_scheme: true,
        }
    }
}

impl HtmlRenderer {
    /// Renders the given highlighted code to an HTML string.
    /// This will also handle automatic light/dark theming and escaping characters.
    pub fn render(&self, highlighted: &HighlightedCode, options: &RenderOptions) -> String {
        let lang = highlighted.language;
        let css_prefix = self.css_class_prefix.as_deref();

        // Precompute structural CSS classes (code, hl).
        // For dual themes, we insert both light and dark classes
        let (code_class, hl_class) = match css_prefix {
            Some(p) => match &highlighted.theme {
                ThemeVariant::Single(_) => (Some(format!("{p}code")), format!("{p}hl")),
                ThemeVariant::Dual { .. } => (
                    Some(format!("{p}{LIGHT_SUFFIX}code {p}{DARK_SUFFIX}code")),
                    format!("{p}{LIGHT_SUFFIX}hl {p}{DARK_SUFFIX}hl"),
                ),
            },
            None => (None, String::new()),
        };

        // Pre-compute highlight background CSS/class if available
        let highlight_attr = if !options.highlight_lines.is_empty() {
            if css_prefix.is_some() {
                // CSS class mode: use hl class
                Some(format!(r#" class="{hl_class}""#))
            } else {
                // Inline style mode
                match &highlighted.theme {
                    ThemeVariant::Single(theme) => theme
                        .highlight_background
                        .as_ref()
                        .map(|c| format!(r#" style="{}""#, c.as_css_bg_color_property())),
                    ThemeVariant::Dual { light, dark } => {
                        match (&light.highlight_background, &dark.highlight_background) {
                            (Some(l), Some(d)) => Some(format!(
                                r#" style="{}""#,
                                Color::as_css_light_dark_bg_color_property(l, d)
                            )),
                            _ => None,
                        }
                    }
                }
            }
        } else {
            None
        };

        // Pre-compute diff added/removed lines background CSS/class
        let (diff_added_attr, diff_removed_attr) = if !highlighted.diff_lines.is_empty() {
            match (css_prefix, &highlighted.theme) {
                (Some(p), ThemeVariant::Single(_)) => {
                    (format!("{p}diff-add"), format!("{p}diff-remove"))
                }
                (Some(p), ThemeVariant::Dual { .. }) => (
                    format!("{p}{LIGHT_SUFFIX}diff-add {p}{DARK_SUFFIX}diff-add"),
                    format!("{p}{LIGHT_SUFFIX}diff-remove {p}{DARK_SUFFIX}diff-remove"),
                ),
                (None, ThemeVariant::Single(theme)) => (
                    format!(
                        r#" style="{}""#,
                        theme.diff_added_background.as_css_bg_color_property()
                    ),
                    format!(
                        r#" style="{}""#,
                        theme.diff_removed_background.as_css_bg_color_property()
                    ),
                ),
                (None, ThemeVariant::Dual { light, dark }) => (
                    format!(
                        r#" style="{}""#,
                        Color::as_css_light_dark_bg_color_property(
                            &light.diff_added_background,
                            &dark.diff_added_background,
                        )
                    ),
                    format!(
                        r#" style="{}""#,
                        Color::as_css_light_dark_bg_color_property(
                            &light.diff_removed_background,
                            &dark.diff_removed_background,
                        )
                    ),
                ),
            }
        } else {
            // no diff
            (String::new(), String::new())
        };

        // Pre-compute line number color style if available (inline style mode only)
        let line_number_style = if options.show_line_numbers && css_prefix.is_none() {
            match &highlighted.theme {
                ThemeVariant::Single(theme) => theme
                    .line_number_foreground
                    .as_ref()
                    .map(|c| format!(r#" style="{}""#, c.as_css_color_property())),
                ThemeVariant::Dual { light, dark } => {
                    match (&light.line_number_foreground, &dark.line_number_foreground) {
                        (Some(l), Some(d)) => Some(format!(
                            r#" style="{}""#,
                            Color::as_css_light_dark_color_property(l, d)
                        )),
                        _ => None,
                    }
                }
            }
        } else {
            None
        };

        let diff_line_numbers =
            get_diff_line_numbers(&highlighted.diff_lines, options.line_number_start);

        let mut biggest_diff_num = 0;
        for (a, b) in &diff_line_numbers {
            if let Some(a1) = a
                && *a1 > biggest_diff_num
            {
                biggest_diff_num = *a1;
            }
            if let Some(b1) = b
                && *b1 > biggest_diff_num
            {
                biggest_diff_num = *b1;
            }
        }

        let line_numbers_size = options.line_number_width(
            highlighted.tokens.len(),
            if diff_line_numbers.is_empty() {
                None
            } else {
                Some(biggest_diff_num)
            },
        );
        let mut data_attrs = format!(r#"data-lang="{lang}""#);
        // Push name as data attribute for backwards compat
        if let Some(name) = options.name.as_ref() {
            data_attrs.push_str(&format!(r#" data-name="{}""#, HtmlEscaped(name)));
        }
        // Build data attributes from other_metadata
        for (key, value) in &self.other_metadata {
            // lowercase and replace non-alphanumeric chars with hyphens
            let slugified_key: String = key
                .to_lowercase()
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            data_attrs.push_str(&format!(
                r#" data-{slugified_key}="{}""#,
                HtmlEscaped(value)
            ));
        }
        let pre_data_attrs = match self.data_attr_position {
            DataAttrPosition::Pre | DataAttrPosition::Both => &data_attrs,
            _ => "",
        };
        let code_data_attrs = match self.data_attr_position {
            DataAttrPosition::Code | DataAttrPosition::Both => &data_attrs,
            _ => "",
        };

        // Additional HTML to inject into `<pre>` block
        let before_code_html = self
            .extra_html_content
            .before
            .as_deref()
            .unwrap_or_default();
        let after_code_html = self.extra_html_content.after.as_deref().unwrap_or_default();

        let pre_attrs = match (&code_class, &highlighted.theme) {
            // CSS class mode: output class instead of inline styles on <pre>
            (Some(code_class), _) => format!(r#"class="giallo {code_class}""#),
            // Inline style mode
            (None, ThemeVariant::Single(theme)) => {
                let fg = theme.default_style.foreground.as_css_color_property();
                let bg = theme.default_style.background.as_css_bg_color_property();
                format!(r#"class="giallo" style="{fg} {bg}""#)
            }
            (None, ThemeVariant::Dual { light, dark }) => {
                let fg = Color::as_css_light_dark_color_property(
                    &light.default_style.foreground,
                    &dark.default_style.foreground,
                );
                let bg = Color::as_css_light_dark_bg_color_property(
                    &light.default_style.background,
                    &dark.default_style.background,
                );
                let color_scheme = if self.add_color_scheme {
                    "color-scheme: light dark; "
                } else {
                    ""
                };
                format!(r#"class="giallo" style="{color_scheme}{fg} {bg}""#)
            }
        };
        let mut html = format!(
            r#"<pre {pre_attrs} {pre_data_attrs}>{before_code_html}<code {code_data_attrs}>"#
        );
        let header_len = html.len();
        // cache for the opening <span> tags
        let mut open_tags = rustc_hash::FxHashMap::default();
        let mut tokens = highlighted.tokens.iter().enumerate().peekable();

        while let Some((idx, line_tokens)) = tokens.next() {
            let line_num = idx + 1; // 1-indexed

            // Diffs add their marker (+/-/space) as HTML content
            let diff_line = highlighted.diff_lines.get(idx);
            let diff_class = diff_line.map(|x| x.class_name()).unwrap_or_default();
            let diff_marker = diff_line
                .and_then(|x| x.marker())
                .map(|m| format!(r#"<span class="giallo-diff-marker">{m}</span>"#))
                .unwrap_or_default();

            // Skip trailing empty line, unless it only has a diff marker
            if tokens.peek().is_none() && line_tokens.is_empty() && diff_marker.is_empty() {
                continue;
            }

            // Skip hidden lines
            if options.hide_lines.iter().any(|r| r.contains(&line_num)) {
                continue;
            }

            // Line number (uses original source line number, padded with spaces)
            let line_number_html = if options.show_line_numbers {
                let style = line_number_style.as_deref().unwrap_or_default();
                let lineno_span = |class: &str, num: Option<usize>| {
                    let s = num.map(|n| n.to_string()).unwrap_or_default();
                    format!(
                        r#"<span aria-hidden="true" class="{class}"{style}>{s:>line_numbers_size$}</span>"#
                    )
                };

                match (diff_line_numbers.get(idx), &options.diff_line_numbers) {
                    (Some((old, new)), DiffLineNumbers::Both) => format!(
                        "{}{}",
                        lineno_span("giallo-ln giallo-ln-old", *old),
                        lineno_span("giallo-ln giallo-ln-new", *new)
                    ),
                    (Some((_, new)), DiffLineNumbers::NewOnly) => lineno_span("giallo-ln", *new),
                    (None, _) => lineno_span("giallo-ln", Some(options.line_number_start + idx)),
                }
            } else {
                String::new()
            };

            // Build line span, with highlight if applicable
            let is_highlighted = options
                .highlight_lines
                .iter()
                .any(|r| r.contains(&line_num));
            let mut class = String::from("giallo-l");
            let mut style = "";
            if is_highlighted && let Some(attr) = &highlight_attr {
                if css_prefix.is_some() {
                    class.push(' ');
                    class.push_str(&hl_class);
                } else {
                    style = attr;
                }
            }
            if !diff_class.is_empty() {
                class.push(' ');
                class.push_str(diff_class);
            }

            let diff_attr = match diff_line {
                Some(DiffLine::Add) => Some(&diff_added_attr),
                Some(DiffLine::Remove) => Some(&diff_removed_attr),
                _ => None,
            };
            if let Some(attr) = diff_attr {
                if css_prefix.is_some() {
                    class.push(' ');
                    class.push_str(attr);
                } else {
                    // diff > highlight
                    style = attr;
                }
            }
            if html.len() > header_len {
                html.push('\n');
            }
            write!(
                html,
                r#"<span class="{class}"{style}>{line_number_html}{diff_marker}"#
            )
            .unwrap();
            for tok in line_tokens {
                let open_tag = open_tags
                    .entry(tok.style)
                    .or_insert_with(|| tok.open_tag(&highlighted.theme, css_prefix));
                html.push_str(open_tag);
                HtmlEscaped(&tok.text).write_to(&mut html).unwrap();
                html.push_str("</span>");
            }
            html.push_str("</span>");
        }
        html.push_str("</code>");
        html.push_str(after_code_html);
        html.push_str("</pre>");
        html
    }
}

// From syntect
pub(crate) struct HtmlEscaped<'a>(pub &'a str);
impl fmt::Display for HtmlEscaped<'_> {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_to(fmt)
    }
}

impl HtmlEscaped<'_> {
    fn write_to(&self, fmt: &mut impl Write) -> fmt::Result {
        // Because the internet is always right, turns out there's not that many
        // characters to escape: http://stackoverflow.com/questions/7381974
        let Self(s) = *self;
        let pile_o_bits = s;
        let mut last = 0;
        for (i, ch) in s.bytes().enumerate() {
            match ch as char {
                '<' | '>' | '&' | '\'' | '"' => {
                    fmt.write_str(&pile_o_bits[last..i])?;
                    let s = match ch as char {
                        '>' => "&gt;",
                        '<' => "&lt;",
                        '&' => "&amp;",
                        '\'' => "&#39;",
                        '"' => "&quot;",
                        _ => unreachable!(),
                    };
                    fmt.write_str(s)?;
                    last = i + 1;
                }
                _ => {}
            }
        }

        if last < s.len() {
            fmt.write_str(&pile_o_bits[last..])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlight::HighlightOptions;
    use crate::renderers::DiffLineNumbers;
    use crate::test_utils::get_registry;

    #[test]
    fn test_html_escaped() {
        let res = HtmlEscaped(r#"<a href="x">&'</a>"#).to_string();
        insta::assert_snapshot!(res, @"&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;");
    }

    #[test]
    fn test_diff() {
        let mut registry = get_registry();
        registry
            .add_theme_from_path("grammars-themes/packages/tm-themes/themes/vitesse-light.json")
            .unwrap();
        let code = "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,4 +1,4 @@ fn main() {\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }";

        let single = ThemeVariant::Single("vitesse-black");
        let dual = ThemeVariant::Dual {
            light: "vitesse-light",
            dark: "vitesse-black",
        };
        // (snapshot name, theme, css prefix)
        let cases = [
            ("diff", single, None),
            ("diff_dual_theme", dual, None),
            ("diff_class", single, Some("g-")),
            ("diff_dual_theme_class", dual, Some("g-")),
        ];

        for (name, theme, css_class_prefix) in cases {
            let options = HighlightOptions::new("rust", theme).diff(true);
            let highlighted = registry.highlight(code, &options).unwrap();
            let renderer = HtmlRenderer {
                css_class_prefix: css_class_prefix.map(String::from),
                ..Default::default()
            };
            let html = renderer.render(&highlighted, &RenderOptions::default());
            insta::assert_snapshot!(name, html);
        }
    }

    #[test]
    fn test_diff_line_numbers() {
        let registry = get_registry();
        let options =
            HighlightOptions::new("rust", ThemeVariant::Single("vitesse-black")).diff(true);
        // (snapshot name, code, line number start, mode)
        let cases = [
            (
                "diff_linenos_hunk",
                "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -98,4 +98,4 @@ fn main() {\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }",
                1,
                DiffLineNumbers::NewOnly,
            ),
            (
                "diff_linenos_no_hunk",
                "fn main() {\n-    let x = 1;\n+    let x = 2;\n}",
                100,
                DiffLineNumbers::NewOnly,
            ),
            (
                "diff_linenos_both",
                "@@ -8,3 +98,3 @@ fn main() {\n fn main() {\n-    let x = 1;\n+    let x = 2;\n }",
                1,
                DiffLineNumbers::Both,
            ),
        ];

        for (name, code, line_number_start, diff_line_numbers) in cases {
            let highlighted = registry.highlight(code, &options).unwrap();
            let render_options = RenderOptions {
                show_line_numbers: true,
                line_number_start,
                diff_line_numbers,
                ..Default::default()
            };
            let html = HtmlRenderer::default().render(&highlighted, &render_options);
            insta::assert_snapshot!(name, html);
        }
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn test_highlight_and_hide_lines() {
        let registry = get_registry();
        let code = "let a = 1;\n\nlet b = 2;\nlet c = 3;\nlet d = 4;\nlet e = 5;\n";
        let options = HighlightOptions::new("javascript", ThemeVariant::Single("vitesse-black"));
        let highlighted = registry.highlight(code, &options).unwrap();

        let render_options = RenderOptions {
            name: Some("Hello world".to_string()),
            show_line_numbers: true,
            diff_line_numbers: DiffLineNumbers::default(),
            line_number_start: 10,
            highlight_lines: vec![3..=3, 5..=5],
            hide_lines: vec![4..=4],
        };

        let mut other_metadata = BTreeMap::new();
        other_metadata.insert("copy".to_string(), "true".to_string());
        other_metadata.insert("name with space1".to_string(), "other".to_string());

        let html = HtmlRenderer {
            other_metadata: other_metadata.clone(),
            css_class_prefix: None,
            ..Default::default()
        }
        .render(&highlighted, &render_options);
        insta::assert_snapshot!(html);

        let html = HtmlRenderer {
            other_metadata: other_metadata.clone(),
            css_class_prefix: None,
            data_attr_position: DataAttrPosition::Both,
            ..Default::default()
        }
        .render(&highlighted, &render_options);
        insta::assert_snapshot!(html);

        let html = HtmlRenderer {
            other_metadata: other_metadata.clone(),
            css_class_prefix: None,
            data_attr_position: DataAttrPosition::None,
            ..Default::default()
        }
        .render(&highlighted, &render_options);
        insta::assert_snapshot!(html);

        let html = HtmlRenderer {
            other_metadata: other_metadata.clone(),
            css_class_prefix: None,
            extra_html_content: ExtraHtmlContent {
                before: Some("<span>javascript</span>".to_owned()),
                after: None,
            },
            ..Default::default()
        }
        .render(&highlighted, &render_options);
        insta::assert_snapshot!(html);

        let html = HtmlRenderer {
            other_metadata,
            css_class_prefix: None,
            extra_html_content: ExtraHtmlContent {
                before: Some(
                    "<span><span>javascript</span><button>Copy</button></span>".to_owned(),
                ),
                after: Some("<span>index.js</span>".to_owned()),
            },
            ..Default::default()
        }
        .render(&highlighted, &render_options);
        insta::assert_snapshot!(html);
    }
}
