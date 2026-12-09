use std::ops::RangeInclusive;

pub mod html;
pub mod terminal;

/// This handles how the line numbers for diff are shown (currently only HTML renderer)
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum DiffLineNumbers {
    /// Removed lines don't get a line number, only new ones do. This is the default.
    #[default]
    NewOnly,
    /// Show both old removed and new line numbers using 2 columns
    Both,
}

/// All options you can select across renderers
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderOptions {
    /// A name/title for the codeblock
    pub name: Option<String>,
    /// Whether to show the line numbers in a gutter. Defaults to false.
    pub show_line_numbers: bool,
    /// How to show the diff line numbers. Only used if `show_line_numbers` is true
    /// and it's highlighting a diff. Ignored otherwise.
    pub diff_line_numbers: DiffLineNumbers,
    /// At which number do the line numbering start. Defaults to 1.
    pub line_number_start: usize,
    /// Which lines to highlight. Lines start from 1, not 0.
    /// If the selected theme doesn't have a highlight colour, this is a noop.
    pub highlight_lines: Vec<RangeInclusive<usize>>,
    /// Which lines to not render. Lines start from 1, not 0.
    pub hide_lines: Vec<RangeInclusive<usize>>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            name: None,
            show_line_numbers: false,
            diff_line_numbers: DiffLineNumbers::default(),
            line_number_start: 1,
            highlight_lines: Vec::new(),
            hide_lines: Vec::new(),
        }
    }
}

impl RenderOptions {
    /// Calculate the width needed for line numbers
    pub(crate) fn line_number_width(
        &self,
        line_count: usize,
        max_diff_line: Option<usize>,
    ) -> usize {
        if !self.show_line_numbers {
            return 0;
        }
        if let Some(max_diff_line) = max_diff_line {
            return max_diff_line.to_string().chars().count();
        }

        let first_line = self.line_number_start.to_string().chars().count();
        let last_line = line_count
            .saturating_add(self.line_number_start)
            .to_string()
            .chars()
            .count();
        first_line.max(last_line)
    }
}
