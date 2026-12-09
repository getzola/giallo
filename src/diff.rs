use std::sync::LazyLock;

static GIT_HUNK_REGEX: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    fancy_regex::Regex::new(r"^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@")
        .expect("Invalid selector regex")
});

/// A diff has a few pieces and we need to know before the tokenizer
/// whether to even bother highlighting a line as well as removing the +/- in the code
#[derive(Debug, PartialEq, Copy, Clone)]
#[non_exhaustive]
pub enum DiffLine {
    /// Line starting  with `+`
    Add,
    /// Line starting  with `-`
    Remove,
    /// The line starting with eg `@@ -32,6 +32,7 @@ mod highlight;`
    HunkHeader {
        /// The hunk old starting line, 32 in the example (-32,6)
        old_start: usize,
        /// The hunk new starting line, 32 in the example (+32,7)
        new_start: usize,
    },
    /// The git diff heeder output, like (each is a line)
    ///
    /// ```diff
    /// diff --git a/src/lib.rs b/src/lib.rs
    /// index d76b5b2..29be666 100644
    /// --- a/src/lib.rs
    /// +++ b/src/lib.rs
    /// ```
    FileHeader,
    /// A normal line providing context around the diff.
    /// It starts as a vec
    Context,
    /// Same as Context, but we didn't remove anything from that line
    Plain,
    /// The `\ No newline at end of file` text
    NoNewline,
}

impl DiffLine {
    pub(crate) fn skip_highlighting(&self) -> bool {
        matches!(
            self,
            DiffLine::HunkHeader { .. } | DiffLine::FileHeader | DiffLine::NoNewline
        )
    }

    /// Whether the code after that line should start a new tokenization
    pub(crate) fn starts_new_snippet(&self) -> bool {
        matches!(self, DiffLine::HunkHeader { .. } | DiffLine::FileHeader)
    }

    /// The class used in HTML
    pub(crate) fn class_name(&self) -> &'static str {
        match self {
            DiffLine::Add => "giallo-diff-add",
            DiffLine::Remove => "giallo-diff-remove",
            DiffLine::HunkHeader { .. } => "giallo-diff-hunk",
            DiffLine::FileHeader => "giallo-diff-file",
            DiffLine::NoNewline => "giallo-diff-no-newline",
            _ => "",
        }
    }

    /// The marker char for that type of line
    pub fn marker(&self) -> Option<&'static str> {
        match self {
            DiffLine::Add => Some("+"),
            DiffLine::Remove => Some("-"),
            DiffLine::Context => Some(" "),
            _ => None,
        }
    }
}

fn parse_hunk(line: &str) -> Option<(usize, usize)> {
    let caps = GIT_HUNK_REGEX.captures(line).ok()??;
    Some((caps[1].parse().ok()?, caps[2].parse().ok()?))
}

/// We can compute the line numbers from the parsed hunk (if we have one)
/// This is only used when showing line numbers in the HTML rendered for now.
pub(crate) fn get_diff_line_numbers(
    diff_lines: &[DiffLine],
    line_start_num: usize,
) -> Vec<(Option<usize>, Option<usize>)> {
    let (mut old, mut new) = (line_start_num, line_start_num);
    diff_lines
        .iter()
        .map(|d| match d {
            DiffLine::HunkHeader {
                old_start,
                new_start,
            } => {
                old = *old_start;
                new = *new_start;
                (None, None)
            }
            DiffLine::FileHeader | DiffLine::NoNewline => (None, None),
            DiffLine::Context | DiffLine::Plain => {
                old += 1;
                new += 1;
                (Some(old - 1), Some(new - 1))
            }
            DiffLine::Add => {
                new += 1;
                (None, Some(new - 1))
            }
            DiffLine::Remove => {
                old += 1;
                (Some(old - 1), None)
            }
        })
        .collect()
}

/// This assumes that the text is normalized and that `diff` is enabled
/// This returns for each line the diff context if there is one
pub(crate) fn parse_diff(text: &str) -> (String, Vec<DiffLine>) {
    // we need to do it in multiple steps because a simple diff might not have all lines
    // with a space at the beginning like a git diff does
    let mut in_git_header = false;
    let mut diff_lines: Vec<_> = text
        .split('\n')
        .map(|line| {
            if let Some((old_start, new_start)) = parse_hunk(line) {
                in_git_header = false;
                DiffLine::HunkHeader {
                    old_start,
                    new_start,
                }
            } else if in_git_header || line.starts_with("diff --git ") {
                in_git_header = true;
                DiffLine::FileHeader
            } else if line.starts_with("\\ No newline at end of file") {
                DiffLine::NoNewline
            } else {
                match line.as_bytes().first() {
                    Some(b'+') => DiffLine::Add,
                    Some(b'-') => DiffLine::Remove,
                    _ => DiffLine::Context,
                }
            }
        })
        .collect();

    // if every non-empty context line stats with a space, then it's probably a `git diff` output
    let is_git_diff = text
        .split('\n')
        .zip(&diff_lines)
        .all(|(l, k)| *k != DiffLine::Context || l.is_empty() || l.starts_with(' '));

    // then we have to do some stripping for +/- and maybe the context lines if it's a git diff
    let mut stripped = String::with_capacity(text.len());
    for (line, kind) in text.split('\n').zip(&mut diff_lines) {
        let needs_removal = match kind {
            DiffLine::Add | DiffLine::Remove => true,
            DiffLine::Context => is_git_diff && !line.is_empty(),
            _ => false,
        };
        if *kind == DiffLine::Context && !needs_removal {
            *kind = DiffLine::Plain;
        }
        stripped.push_str(if needs_removal { &line[1..] } else { line });
        stripped.push('\n');
    }
    stripped.pop();

    (stripped, diff_lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_parse_git_hunk() {
        let inputs = [
            ("@@ -400,6 +400,7 @@ impl Registry {", Some((400, 400))),
            ("@@ -0,0 +1,3 @@", Some((0, 1))),
            ("@@ -1,3 +0,0 @@", Some((1, 0))),
            ("@@ -1 +1 @@", Some((1, 1))),
            ("@@ -3,2 +3 @@", Some((3, 3))),
            ("@@ fn @@", None),
            ("@@ -a,2 +b @@", None),
        ];

        for (input, expected) in inputs {
            println!("{input}");
            assert_eq!(parse_hunk(input), expected);
        }
    }

    #[test]
    fn can_parse_diff() {
        let inputs = [
            r#"diff --git a/src/lib.rs b/src/lib.rs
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

         let merging_options = MergingOptions {"#,
            r#"fn main() {
-    let x = 1;
+    let x = 2;
    println!("{x}");
}"#,
            r#"@@ -1,2 +1,2 @@
 fn main() {
-}
\ No newline at end of file
+}"#,
        ];

        for input in inputs {
            let (stripped, diff_lines) = parse_diff(input);
            assert_eq!(input.split('\n').count(), diff_lines.len());
            assert_eq!(input.split('\n').count(), stripped.split('\n').count());
            let out = diff_lines
                .iter()
                .zip(input.split('\n'))
                .zip(stripped.split('\n'))
                .map(|((kind, before), after)| (kind, before, after))
                .collect::<Vec<_>>();
            insta::assert_debug_snapshot!(out);
        }
    }
}
