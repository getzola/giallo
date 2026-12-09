use giallo::{
    DiffLineNumbers, HighlightOptions, HtmlRenderer, Registry, ThemeVariant, parse_markdown_fence,
};
use std::fs;

const GIT_DIFF: &str = r#"diff --git a/src/lib.rs b/src/lib.rs
index d76b5b2..e5c5a9d 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -28,6 +28,7 @@ mod registry;
 mod scope;
 mod themes;

+mod diff;
-mod highlight;
 mod markdown_fence;
 mod renderers;
diff --git a/src/registry.rs b/src/registry.rs
index 519ec4f..7098cc0 100644
--- a/src/registry.rs
+++ b/src/registry.rs
@@ -400,6 +400,7 @@ impl Registry {
             .ok_or_else(|| Error::GrammarNotFound(options.lang.clone()))?;

         let normalized_content = normalize_string(content);
+        // TODO: remove diffs
         let (tokens, scope_interner) = self.tokenize(grammar_id, &normalized_content);

         let merging_options = MergingOptions {"#;

/// Each block is what follows the backticks in a Markdown code block and its content.
/// The language comes first, then the `diff` flag.
/// Those are the same diffs as the ones used in the tests in `src/diff.rs`.
/// The last item is how line numbers are shown in a diff: it cannot be set from the fence so we
/// set it on the render options ourselves.
const BLOCKS: [(&str, &str, &str, DiffLineNumbers); 4] = [
    (
        "Pasted from git diff",
        "rust,diff,linenos",
        GIT_DIFF,
        DiffLineNumbers::NewOnly,
    ),
    (
        "Pasted from git diff, with the old and new line numbers",
        "rust,diff,linenos",
        GIT_DIFF,
        DiffLineNumbers::Both,
    ),
    (
        "Written by hand",
        "rust,diff",
        r#"fn main() {
-    let x = 1;
+    let x = 2;
    println!("{x}");
}"#,
        DiffLineNumbers::NewOnly,
    ),
    (
        "No newline at the end of the file",
        "rust,diff",
        r#"@@ -1,2 +1,2 @@
 fn main() {
-}
\ No newline at end of file
+}"#,
        DiffLineNumbers::NewOnly,
    ),
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut registry = Registry::builtin()?;
    registry.link_grammars();

    // Create output directory
    fs::create_dir_all("html-diff")?;

    let light_theme = "catppuccin-latte";
    let dark_theme = "catppuccin-frappe";
    let prefix = "g-";

    // Generate CSS for both themes (light gets g-l-*, dark gets g-d-*).
    // It includes the background of added/removed lines: g-l-diff-add, g-d-diff-remove etc
    let (light_css, dark_css) = registry.generate_dual_css(light_theme, dark_theme, prefix)?;
    fs::write("html-diff/light.css", &light_css)?;
    fs::write("html-diff/dark.css", &dark_css)?;

    // Render with CSS classes instead of inline styles
    let renderer = HtmlRenderer {
        css_class_prefix: Some(prefix.to_string()),
        ..Default::default()
    };

    let mut blocks_html = String::new();
    for (title, fence, code, diff_line_numbers) in BLOCKS {
        // The fence parser tells us whether the block is a diff. We pass that on to the
        // highlighter since it changes what gets highlighted: the `+`/`-` are hidden from
        // the grammar so the code is highlighted as if they were not there.
        let parsed = parse_markdown_fence(fence);
        let options = HighlightOptions::new(
            &parsed.lang,
            ThemeVariant::Dual {
                light: light_theme,
                dark: dark_theme,
            },
        )
        .diff(parsed.diff);
        let highlighted = registry.highlight(code, &options)?;
        let render_options = giallo::RenderOptions {
            diff_line_numbers,
            ..parsed.options
        };
        let html_code = renderer.render(&highlighted, &render_options);

        blocks_html.push_str(&format!(
            "    <h2>{title}</h2>\n    <p><code>```{fence}</code></p>\n    {html_code}\n\n"
        ));
    }

    // Generate full HTML page with theme switcher
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>Giallo Diff Demo</title>
    <link id="light-css" rel="stylesheet" href="light.css" media="(prefers-color-scheme: light)">
    <link id="dark-css" rel="stylesheet" href="dark.css" media="(prefers-color-scheme: dark)">
    <style>
        body {{
            font-family: system-ui, -apple-system, sans-serif;
            max-width: 800px;
            margin: 0 auto;
            padding: 2rem;
            transition: background-color 0.3s, color 0.3s;
        }}
        @media (prefers-color-scheme: dark) {{
            body {{
                background-color: #303446;
                color: #c6d0f5;
            }}
        }}
        @media (prefers-color-scheme: light) {{
            body {{
                background-color: #eff1f5;
                color: #4c4f69;
            }}
        }}
        body.dark {{
            background-color: #303446;
            color: #c6d0f5;
        }}
        body.light {{
            background-color: #eff1f5;
            color: #4c4f69;
        }}
        h1 {{
            margin-bottom: 1rem;
        }}
        h2 {{
            margin: 2rem 0 0.25rem;
            font-size: 1.1rem;
        }}
        p {{
            margin: 0 0 0.5rem;
        }}
        .controls {{
            margin-bottom: 1rem;
        }}
        .controls label {{
            margin-left: 1rem;
        }}
        button {{
            padding: 0.5rem 1rem;
            font-size: 1rem;
            cursor: pointer;
            border: none;
            border-radius: 0.25rem;
            background-color: #7c3aed;
            color: white;
        }}
        button:hover {{
            background-color: #6d28d9;
        }}
        pre.giallo {{
            border-radius: 0.5rem;
            padding: 1rem 0;
            overflow-x: auto;
            border: 4px solid #7c7f93;
            font-size: 16px;
        }}
        {giallo_css}

        /* Everything below is up to the site, giallo only adds the classes */

        /* File and hunk headers from a pasted `git diff` are not code: dim them */
        .giallo-diff-file,
        .giallo-diff-hunk,
        .giallo-diff-no-newline {{
            opacity: 0.6;
        }}

        /* Optional: selecting the block only copies the new version of the code */
        body.copy-new-code .giallo-diff-marker,
        body.copy-new-code .giallo-diff-remove,
        body.copy-new-code .giallo-diff-file,
        body.copy-new-code .giallo-diff-hunk,
        body.copy-new-code .giallo-diff-no-newline {{
            user-select: none;
        }}
    </style>
</head>
<body>
    <h1>Giallo Diff Demo</h1>
    <div class="controls">
        <button onclick="toggleTheme()">Toggle Light/Dark</button>
        <span id="current-theme"></span>
        <label>
            <input type="checkbox" onchange="document.body.classList.toggle('copy-new-code', this.checked)">
            Selecting only copies the new code
        </label>
    </div>

{blocks_html}
    <script>
        let manualOverride = null; // null = follow system, 'light' or 'dark' = manual

        function getEffectiveTheme() {{
            if (manualOverride) return manualOverride;
            return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
        }}

        function applyTheme() {{
            const theme = getEffectiveTheme();
            const body = document.body;
            const lightCss = document.getElementById('light-css');
            const darkCss = document.getElementById('dark-css');
            const themeLabel = document.getElementById('current-theme');
            const name = theme === 'dark' ? 'Dark ({dark_theme})' : 'Light ({light_theme})';

            body.classList.remove('light', 'dark');

            if (manualOverride) {{
                // Manual override: force one stylesheet
                body.classList.add(theme);
                lightCss.media = theme === 'light' ? 'all' : 'not all';
                darkCss.media = theme === 'dark' ? 'all' : 'not all';
                themeLabel.textContent = 'Current: ' + name + ' (manual)';
            }} else {{
                // Follow system preference
                lightCss.media = '(prefers-color-scheme: light)';
                darkCss.media = '(prefers-color-scheme: dark)';
                themeLabel.textContent = 'Current: ' + name + ' (system)';
            }}
        }}

        function toggleTheme() {{
            const current = getEffectiveTheme();
            manualOverride = current === 'dark' ? 'light' : 'dark';
            applyTheme();
        }}

        // Listen for system theme changes
        window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {{
            if (!manualOverride) applyTheme();
        }});

        // Initialize
        applyTheme();
    </script>
</body>
</html>
"#,
        giallo_css = giallo::GIALLO_CSS,
    );

    fs::write("html-diff/index.html", html)?;

    println!("Generated files in html-diff/:");
    println!("  - light.css");
    println!("  - dark.css");
    println!("  - index.html");
    println!("\nOpen html-diff/index.html in a browser to see the demo.");

    Ok(())
}
