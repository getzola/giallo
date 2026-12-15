use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use crate::HighlightedCode;
use crate::diff::parse_diff;
use crate::error::{Error, GialloResult};
use crate::grammars::caches::RegexCache;
use crate::grammars::{
    BASE_GLOBAL_RULE_REF, CompiledGrammar, GlobalRuleRef, GrammarId, InjectionPrecedence, Match,
    MatchStrategy, NO_OP_GLOBAL_RULE_REF, Pattern, ROOT_RULE_ID, RawGrammar, Rule, RuleMatcher,
    resolve_external_references,
};
use crate::highlight::{HighlightOptions, LineHighlighter};
use crate::scope::Scope;
use crate::themes::css::{DARK_SUFFIX, LIGHT_SUFFIX};
use crate::themes::{CompiledTheme, RawTheme, ThemeVariant};
use serde::de::DeserializeOwned;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GrammarEntry<G> {
    pub name: String,
    pub scope_name: String,
    pub aliases: Vec<String>,
    pub inject_to: Vec<String>,
    pub grammar: G,
}

#[derive(Debug, Clone)]
pub(crate) struct ThemeEntry {
    pub name: String, // original case, for get_theme_names
    pub theme: Arc<Lazy<CompiledTheme>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Lazy<T> {
    pub(crate) value: OnceLock<T>,
    #[allow(dead_code)]
    pub(crate) blob: Vec<u8>,
}

impl<T: DeserializeOwned> Lazy<T> {
    pub fn ready(value: T) -> Self {
        Self {
            value: OnceLock::from(value),
            blob: Vec::new(),
        }
    }

    #[cfg(not(feature = "dump"))]
    pub fn get(&self) -> &T {
        self.value
            .get()
            .expect("slots are always ready without the dump feature")
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut()
    }
}

/// The default grammar name, where nothing is highlighted
pub const PLAIN_GRAMMAR_NAME: &str = "plain";

#[inline]
pub(crate) fn normalize_string(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Debug, PartialEq)]
pub struct GrammarNameAndAliases<'a> {
    pub name: &'a str,
    pub aliases: &'a [String],
}

/// The main struct in giallo.
///
/// Holds all the grammars and themes and is responsible for highlighting a text. It is not
/// responsible for actually rendering those highlighted texts.
#[derive(Debug, Default)]
pub struct Registry {
    // Vector of compiled grammars for ID-based access
    pub(crate) grammars: Vec<GrammarEntry<Arc<Lazy<CompiledGrammar>>>>,
    // grammar scope name -> grammar ID lookup for string-based access
    // this is used internally only by grammars
    pub(crate) grammar_id_by_scope_name: HashMap<String, GrammarId>,
    // grammar name -> grammar ID lookup for string-based access
    // this is the name that end user will refer to
    pub(crate) grammar_id_by_name: HashMap<String, GrammarId>,
    // name given by user -> theme
    pub(crate) themes: HashMap<String, ThemeEntry>,
    // grammar ID quick lookup to find which external grammars can be loaded for each grammar
    // Most of the inner vecs will be empty since few grammars use injectTo
    pub(crate) injections_by_grammar: Vec<HashSet<GrammarId>>,
    // Once a registry has linked grammars, it's not possible to replace existing grammars.
    linked: bool,
    // We cache each static regex/regexset in there.
    // The pattern cache below is using that cache as well
    pub(crate) regex_cache: Arc<RegexCache>,
    // We cache the pattern set at the registry level it's compiled only once instead of per
    // highlight. To do that we had to check the end regex in the tokenizer separately from the
    // regset.
    matcher_cache: papaya::HashMap<(GrammarId, GlobalRuleRef), Arc<RuleMatcher>>,
    // Injections with the same precedence share the same RuleMatcher, using a RegexSet inside
    injection_matcher_cache: papaya::HashMap<(GrammarId, Vec<GlobalRuleRef>), Arc<RuleMatcher>>,
}

impl Clone for Registry {
    fn clone(&self) -> Self {
        Self {
            grammars: self.grammars.clone(),
            grammar_id_by_scope_name: self.grammar_id_by_scope_name.clone(),
            grammar_id_by_name: self.grammar_id_by_name.clone(),
            themes: self.themes.clone(),
            injections_by_grammar: self.injections_by_grammar.clone(),
            linked: self.linked,
            regex_cache: self.regex_cache.clone(),
            matcher_cache: papaya::HashMap::new(),
            injection_matcher_cache: papaya::HashMap::new(),
        }
    }
}

impl Registry {
    #[inline]
    pub(crate) fn grammar(&self, id: GrammarId) -> &CompiledGrammar {
        self.grammars[id.as_index()].grammar.get()
    }

    fn theme(&self, name: &str) -> Option<&CompiledTheme> {
        self.themes.get(name).map(|t| t.theme.get())
    }

    fn add_grammar_from_raw(&mut self, mut raw_grammar: RawGrammar) -> GialloResult<()> {
        if self.linked && self.grammar_id_by_name.contains_key(&raw_grammar.name) {
            return Err(Error::ReplacingGrammarPostLinking(
                raw_grammar.name.to_owned(),
            ));
        }
        let grammar_id = GrammarId(self.grammars.len() as u16);
        let inject_to = std::mem::take(&mut raw_grammar.inject_to);
        let grammar = CompiledGrammar::from_raw_grammar(raw_grammar, grammar_id);
        let grammar_name = grammar.name.to_lowercase();
        let grammar_scope_name = grammar.scope_name.to_lowercase();
        self.grammars.push(GrammarEntry {
            name: grammar.name.clone(),
            scope_name: grammar.scope_name.clone(),
            aliases: Vec::new(),
            inject_to,
            grammar: Arc::new(Lazy::ready(grammar)),
        });
        self.grammar_id_by_scope_name
            .insert(grammar_scope_name, grammar_id);
        self.grammar_id_by_name.insert(grammar_name, grammar_id);
        self.injections_by_grammar.push(HashSet::new());
        Ok(())
    }

    /// Reads the file and add it as a grammar.
    pub fn add_grammar_from_path(&mut self, path: impl AsRef<Path>) -> GialloResult<()> {
        let raw_grammar = RawGrammar::load_from_file(path)?;
        self.add_grammar_from_raw(raw_grammar)
    }

    /// Add a grammar from in-memory bytes
    pub fn add_grammar_from_bytes(&mut self, content: &[u8]) -> GialloResult<()> {
        self.add_grammar_from_raw(RawGrammar::load_from_bytes(content)?)
    }

    /// Adds an empty grammar that will not match any token. Useful as a fallback if the grammar is not found.
    ///
    /// It will get the `plain` grammar name.
    pub fn add_plain_grammar(&mut self, aliases: &[&str]) -> GialloResult<()> {
        let raw = RawGrammar {
            name: PLAIN_GRAMMAR_NAME.to_owned(),
            scope_name: PLAIN_GRAMMAR_NAME.to_owned(),
            ..Default::default()
        };
        self.add_grammar_from_raw(raw)?;
        for alias in aliases {
            self.add_alias(PLAIN_GRAMMAR_NAME, alias);
        }
        Ok(())
    }

    /// Adds an alias for the given grammar
    pub fn add_alias(&mut self, grammar_name: &str, alias: &str) {
        if let Some(grammar_id) = self
            .grammar_id_by_name
            .get(grammar_name.to_lowercase().as_str())
            .copied()
        {
            let alias = alias.to_lowercase();
            self.grammars[grammar_id.as_index()]
                .aliases
                .push(alias.clone());
            self.grammar_id_by_name.insert(alias, grammar_id);
        }
    }

    fn add_theme_from_raw(&mut self, raw_theme: RawTheme) -> GialloResult<()> {
        let compiled_theme = raw_theme.compile()?;
        self.themes.insert(
            compiled_theme.name.to_lowercase(),
            ThemeEntry {
                name: compiled_theme.name.clone(),
                theme: Arc::new(Lazy::ready(compiled_theme)),
            },
        );
        Ok(())
    }

    /// Reads the file and add it as a theme.
    pub fn add_theme_from_path(&mut self, path: impl AsRef<Path>) -> GialloResult<()> {
        let raw_theme = RawTheme::load_from_file(path)?;
        self.add_theme_from_raw(raw_theme)
    }

    /// Add a theme from in-memory bytes
    pub fn add_theme_from_bytes(&mut self, content: &[u8]) -> GialloResult<()> {
        let raw_theme = RawTheme::load_from_bytes(content)?;
        self.add_theme_from_raw(raw_theme)
    }

    /// Generates CSS stylesheet content for a theme.
    /// All classes will have the given prefix.
    ///
    /// Use this with `HtmlRenderer::css_class_prefix` to enable CSS-based theming,
    /// which allows JavaScript-based theme switching.
    pub fn generate_css(&self, theme_name: &str, prefix: &str) -> GialloResult<String> {
        let theme = self
            .theme(theme_name.to_lowercase().as_str())
            .ok_or_else(|| Error::ThemeNotFound(theme_name.to_string()))?;
        Ok(crate::themes::css::generate_css(theme, prefix))
    }

    /// Generates 2 CSS stylesheets content for light/dark themes.
    /// All classes will have the given prefix as well as a `l-` and `d-` to differentiate
    /// between the two themes.
    ///
    /// Use this with `HtmlRenderer::css_class_prefix` to enable CSS-based theming,
    /// which allows JavaScript-based theme switching.
    pub fn generate_dual_css(
        &self,
        light_theme: &str,
        dark_theme: &str,
        prefix: &str,
    ) -> GialloResult<(String, String)> {
        let lt = self
            .theme(light_theme.to_lowercase().as_str())
            .ok_or_else(|| Error::ThemeNotFound(light_theme.to_string()))?;
        let dt = self
            .theme(dark_theme.to_lowercase().as_str())
            .ok_or_else(|| Error::ThemeNotFound(dark_theme.to_string()))?;
        let lp = format!("{prefix}{LIGHT_SUFFIX}");
        let dp = format!("{prefix}{DARK_SUFFIX}");
        Ok((
            crate::themes::css::generate_css(lt, &lp),
            crate::themes::css::generate_css(dt, &dp),
        ))
    }

    /// Gets the name and aliases of all grammars in the registry
    pub fn get_grammar_names(&'_ self) -> Vec<GrammarNameAndAliases<'_>> {
        self.grammars
            .iter()
            .map(|grammar| GrammarNameAndAliases {
                name: &grammar.name,
                aliases: &grammar.aliases,
            })
            .collect()
    }

    /// Gets the names of all themes in the registry, sorted alphabetically
    pub fn get_theme_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.themes.values().map(|t| t.name.as_str()).collect();
        names.sort_by_cached_key(|n| n.to_lowercase());
        names
    }

    /// Checks whether the given lang is available in the registry with its grammar name
    /// or aliases
    pub fn contains_grammar(&self, name: &str) -> bool {
        self.grammar_id_by_name
            .contains_key(name.to_lowercase().as_str())
    }

    /// Checks whether the given theme is available in the registry
    pub fn contains_theme(&self, name: &str) -> bool {
        self.themes.contains_key(name.to_lowercase().as_str())
    }

    /// Creates a new `LineHighlighter` to highlight a document line by line.
    /// If you want to highlight a document and you already have all the content, use
    /// `Registry::highlight` instead.
    /// LineHighlighter does not support `diff`, use `Registry::highlight` as well.
    pub fn line_highlighter(
        &self,
        options: &HighlightOptions,
    ) -> GialloResult<LineHighlighter<'_>> {
        if !self.linked {
            return Err(Error::UnlinkedGrammars);
        }
        let grammar_id = *self
            .grammar_id_by_name
            .get(&options.lang)
            .or_else(|| {
                if options.fallback_to_plain {
                    self.grammar_id_by_name.get(PLAIN_GRAMMAR_NAME)
                } else {
                    None
                }
            })
            .ok_or_else(|| Error::GrammarNotFound(options.lang.clone()))?;

        let theme = match &options.theme {
            ThemeVariant::Single(theme_name) => {
                let theme = self
                    .theme(theme_name)
                    .ok_or_else(|| Error::ThemeNotFound(theme_name.clone()))?;
                ThemeVariant::Single(theme)
            }
            ThemeVariant::Dual { light, dark } => {
                let light = self
                    .theme(light)
                    .ok_or_else(|| Error::ThemeNotFound(light.clone()))?;
                let dark = self
                    .theme(dark)
                    .ok_or_else(|| Error::ThemeNotFound(dark.clone()))?;
                ThemeVariant::Dual { light, dark }
            }
        };
        let merging_options = options.as_merge_options();
        Ok(LineHighlighter::new(
            self,
            grammar_id,
            theme,
            merging_options,
        ))
    }

    /// The main entry point for the actual giallo usage.
    ///
    /// This returns the raw output of the tokenizer + theme matching. It's up to you to use
    /// a provided renderer or to use your own afterwards.
    ///
    /// Make sure `link_grammars` is called before calling `highlight`, this will error otherwise.
    pub fn highlight(
        &self,
        content: &str,
        options: &HighlightOptions,
    ) -> GialloResult<HighlightedCode<'_>> {
        let mut line_highlighter = self.line_highlighter(options)?;

        let input = if content.contains('\r') {
            Cow::Owned(normalize_string(content))
        } else {
            Cow::Borrowed(content)
        };
        let (input, diff_lines) = if options.diff {
            let (text, lines) = parse_diff(&input);
            (Cow::Owned(text), lines)
        } else {
            (input, Vec::new())
        };
        let highlighted_tokens: Vec<_> = if input.is_empty() {
            Vec::new()
        } else {
            input
                .split('\n')
                .enumerate()
                .map(|(i, line)| {
                    line_highlighter.highlight_diff_line(line, diff_lines.get(i).copied())
                })
                .collect()
        };

        Ok(HighlightedCode {
            language: &self.grammars[line_highlighter.tokenizer.base_grammar_id.as_index()].name,
            theme: *line_highlighter.theme(),
            tokens: highlighted_tokens,
            diff_lines,
        })
    }

    /// Will find all references to external grammars and use the correct target for them.
    /// This needs to be called before trying to highlight anything.
    pub fn link_grammars(&mut self) {
        for i in 0..self.grammars.len() {
            resolve_external_references(i, &mut self.grammars, &self.grammar_id_by_scope_name);

            for inject_to in &self.grammars[i].inject_to {
                if let Some(g_id) = self.grammar_id_by_scope_name.get(&inject_to.to_lowercase()) {
                    self.injections_by_grammar[g_id.as_index()].insert(GrammarId(i as u16));
                }
            }
        }

        self.linked = true;
    }

    fn get_rule_patterns(
        &self,
        base_grammar_id: GrammarId,
        mut rule_ref: GlobalRuleRef,
        visited: &mut HashSet<GlobalRuleRef>,
    ) -> Vec<(GlobalRuleRef, &Pattern)> {
        let mut out = vec![];
        if visited.contains(&rule_ref) || rule_ref == NO_OP_GLOBAL_RULE_REF {
            return out;
        }
        if rule_ref == BASE_GLOBAL_RULE_REF {
            rule_ref = GlobalRuleRef {
                grammar: base_grammar_id,
                rule: ROOT_RULE_ID,
            };
        }
        visited.insert(rule_ref);

        let grammar = self.grammar(rule_ref.grammar);
        let rule = &grammar.rules[rule_ref.rule];
        match rule {
            Rule::Match(Match { pattern_id, .. }) => {
                if let Some(pat_id) = pattern_id {
                    let re = &grammar.patterns[*pat_id];
                    out.push((rule_ref, re));
                }
            }
            Rule::IncludeOnly(i) => {
                out.extend(self.get_rule_matcher_data(base_grammar_id, &i.patterns, visited));
            }
            Rule::BeginEnd(b) => out.push((rule_ref, &grammar.patterns[b.begin])),
            Rule::BeginWhile(b) => out.push((rule_ref, &grammar.patterns[b.begin])),
            Rule::Noop => {}
        }
        out
    }

    fn get_rule_matcher_data(
        &self,
        base_grammar_id: GrammarId,
        rule_refs: &[GlobalRuleRef],
        visited: &mut HashSet<GlobalRuleRef>,
    ) -> Vec<(GlobalRuleRef, &Pattern)> {
        let mut out = Vec::new();

        for r in rule_refs {
            let rule_patterns = self.get_rule_patterns(base_grammar_id, *r, visited);
            out.extend(rule_patterns);
        }

        out
    }

    pub(crate) fn collect_patterns(
        &self,
        base_grammar_id: GrammarId,
        rule_ref: GlobalRuleRef,
    ) -> Vec<(GlobalRuleRef, &Pattern)> {
        let grammar = self.grammar(rule_ref.grammar);
        let base_patterns: &[GlobalRuleRef] = match &grammar.rules[rule_ref.rule] {
            Rule::IncludeOnly(a) => &a.patterns,
            Rule::BeginEnd(a) => &a.patterns,
            Rule::BeginWhile(a) => &a.patterns,
            Rule::Match(_) | Rule::Noop => &[],
        };
        let mut visited = HashSet::new();
        self.get_rule_matcher_data(base_grammar_id, base_patterns, &mut visited)
    }

    pub(crate) fn has_injection_patterns(&self, grammar_id: GrammarId) -> bool {
        !self.grammar(grammar_id).injections.is_empty()
            || !self.injections_by_grammar[grammar_id.as_index()].is_empty()
    }

    pub(crate) fn collect_injection_matchers(
        &self,
        target_grammar_id: GrammarId,
        scope_stack: &[Scope],
    ) -> Vec<(InjectionPrecedence, Arc<RuleMatcher>)> {
        let mut left = Vec::new();
        let mut right = Vec::new();

        for (matchers, rule) in &self.grammar(target_grammar_id).injections {
            for matcher in matchers {
                if matcher.matches(scope_stack) {
                    match matcher.precedence() {
                        InjectionPrecedence::Left => left.push(*rule),
                        InjectionPrecedence::Right => right.push(*rule),
                    }
                }
            }
        }

        // Get external injection grammars for the target grammar
        for &injector_id in &self.injections_by_grammar[target_grammar_id.as_index()] {
            let injector = self.grammar(injector_id);

            if let Some(matcher) = injector
                .injection_selector
                .iter()
                .find(|matcher| matcher.matches(scope_stack))
            {
                // in injector grammars, there should be just a root rule and we inject it all
                let rule = GlobalRuleRef {
                    grammar: injector_id,
                    rule: ROOT_RULE_ID,
                };

                match matcher.precedence() {
                    InjectionPrecedence::Left => left.push(rule),
                    InjectionPrecedence::Right => right.push(rule),
                }
            }
        }

        // left first, then right
        let mut out = Vec::with_capacity(2);
        if !left.is_empty() {
            out.push((
                InjectionPrecedence::Left,
                self.get_or_create_injection_matcher(target_grammar_id, left),
            ));
        }
        if !right.is_empty() {
            out.push((
                InjectionPrecedence::Right,
                self.get_or_create_injection_matcher(target_grammar_id, right),
            ));
        }
        out
    }

    #[doc(hidden)]
    pub fn clear_caches(&mut self) {
        self.clear_matcher_cache();
        self.regex_cache.clear();
        for entry in &mut self.grammars {
            if let Some(grammar) = Arc::make_mut(&mut entry.grammar).get_mut() {
                for pattern in &mut grammar.patterns {
                    pattern.reset();
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn clear_matcher_cache(&self) {
        self.matcher_cache.pin().clear();
        self.injection_matcher_cache.pin().clear();
    }

    fn get_or_create_injection_matcher(
        &self,
        base_grammar_id: GrammarId,
        rules: Vec<GlobalRuleRef>,
    ) -> Arc<RuleMatcher> {
        let cache_key = (base_grammar_id, rules);
        let guard = self.injection_matcher_cache.guard();
        if let Some(matcher) = self.injection_matcher_cache.get(&cache_key, &guard) {
            return Arc::clone(matcher);
        }

        let mut seen = HashSet::new();
        let mut matcher_patterns = Vec::new();

        for rule in &cache_key.1 {
            let patterns = self.collect_patterns(base_grammar_id, *rule);
            for (r, pat) in patterns {
                if seen.insert(pat.pattern()) {
                    matcher_patterns.push((r, pat));
                }
            }
        }

        let matcher = Arc::new(RuleMatcher::new(
            matcher_patterns,
            self.regex_cache.clone(),
            // We force a set for those, the last match cache will get res for all of them in
            // one call this way
            MatchStrategy::Set,
        ));
        Arc::clone(
            self.injection_matcher_cache
                .get_or_insert(cache_key, matcher, &guard),
        )
    }

    pub(crate) fn get_or_create_rule_matcher(
        &self,
        base_grammar_id: GrammarId,
        rule_ref: GlobalRuleRef,
    ) -> Arc<RuleMatcher> {
        let cache_key = (base_grammar_id, rule_ref);
        let guard = self.matcher_cache.guard();

        if let Some(matcher) = self.matcher_cache.get(&cache_key, &guard) {
            return Arc::clone(matcher);
        }

        let patterns = self.collect_patterns(base_grammar_id, rule_ref);
        let rule_matcher = Arc::new(RuleMatcher::new(
            patterns,
            self.regex_cache.clone(),
            MatchStrategy::Walk,
        ));

        // Use get_or_insert for concurrent-safe lazy init
        let inserted = self
            .matcher_cache
            .get_or_insert(cache_key, rule_matcher, &guard);

        Arc::clone(inserted)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::highlight::HighlightedText;
    use crate::scope::ScopeInterner;
    use crate::test_utils::get_registry;
    use crate::themes::font_style::FontStyle;
    use crate::tokenizer::{Token, Tokenizer};

    fn format_highlighted_tokens(
        highlighted_tokens: &[Vec<HighlightedText>],
        content: &str,
    ) -> String {
        let lines: Vec<&str> = content.lines().collect();
        let mut result = String::new();

        for (line_idx, line_tokens) in highlighted_tokens.iter().enumerate() {
            if line_idx >= lines.len() {
                break;
            }

            for token in line_tokens {
                let ThemeVariant::Single(style) = &token.style else {
                    unreachable!()
                };
                // Use proper hex format that includes alpha channel when needed
                let hex_color = style.foreground.as_hex();

                // Create font style abbreviation to match JavaScript format
                // JavaScript bit mapping: bit 1=italic, bit 2=bold, bit 4=underline, bit 8=strikethrough
                let font_style_abbr = if style.font_style.is_empty() {
                    "      ".to_string() // 6 spaces for empty style
                } else {
                    let mut abbr = String::from("[");

                    // Check each style flag and add corresponding character
                    if style.font_style.contains(FontStyle::BOLD) {
                        abbr.push('b');
                    }
                    if style.font_style.contains(FontStyle::ITALIC) {
                        abbr.push('i');
                    }
                    if style.font_style.contains(FontStyle::UNDERLINE) {
                        abbr.push('u');
                    }
                    if style.font_style.contains(FontStyle::STRIKETHROUGH) {
                        abbr.push('s');
                    }

                    abbr.push(']');
                    format!("{:<6}", abbr) // Pad to 6 characters
                };

                // Format: {color_padded_to_10}{fontStyleAbbr_padded_to_6}{tokenText}
                result.push_str(&format!(
                    "{:<10}{}{}\n",
                    hex_color, font_style_abbr, token.text
                ));
            }
        }

        result
    }

    fn format_tokens(
        input: &str,
        interner: &ScopeInterner,
        lines_tokens: Vec<Vec<Token>>,
    ) -> String {
        let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = normalized.split('\n').collect();

        let mut out = String::new();

        for (line_idx, line_tokens) in lines_tokens.iter().enumerate() {
            let line = lines.get(line_idx).unwrap_or(&"");

            for (token_idx, token) in line_tokens.iter().enumerate() {
                let text = &line[token.span.start..token.span.end];
                out.push_str(&format!(
                    "{}: '{}' (line {})\n", // Match fixture format: [start-end] (line N)
                    token_idx, text, line_idx
                ));

                for scope in &interner.get_scopes(token.scopes) {
                    out.push_str(&format!("  - {scope}\n"));
                }
                out.push('\n');
            }
        }

        out
    }

    fn get_output_folder_content(path: impl AsRef<Path>) -> Vec<(String, String)> {
        let mut out = Vec::new();

        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            let grammar_name = path.file_stem().unwrap().to_str().unwrap().to_string();
            let content = fs::read_to_string(&path).unwrap();
            out.push((grammar_name, content));
        }

        out
    }

    #[test]
    fn supported_languages() {
        let mut registry = Registry::default();
        registry
            .add_grammar_from_path("grammars-themes/packages/tm-grammars/grammars/shellscript.json")
            .unwrap();
        registry.add_alias("shellscript", "bash");

        assert_eq!(
            registry.get_grammar_names(),
            vec![GrammarNameAndAliases {
                name: &String::from("shellscript"),
                aliases: &[String::from("bash")],
            }]
        );

        registry.add_alias("shellscript", "bashs");
        assert_eq!(
            registry.get_grammar_names(),
            vec![GrammarNameAndAliases {
                name: &String::from("shellscript"),
                aliases: &[String::from("bash"), String::from("bashs")],
            }]
        );
    }

    #[test]
    fn supported_themes() {
        let mut registry = Registry::default();
        assert!(registry.get_theme_names().is_empty());

        for theme in ["github-dark", "andromeeda", "dracula"] {
            registry
                .add_theme_from_path(format!(
                    "grammars-themes/packages/tm-themes/themes/{theme}.json"
                ))
                .unwrap();
        }

        assert_eq!(
            registry.get_theme_names(),
            vec!["andromeeda", "dracula", "github-dark"]
        );
    }

    #[cfg(feature = "dump")]
    #[test]
    fn aliases_survive_dump_and_restore() {
        let mut registry = Registry::default();
        registry
            .add_grammar_from_path("grammars-themes/packages/tm-grammars/grammars/shellscript.json")
            .unwrap();
        registry.add_alias("shellscript", "bash");
        assert!(registry.contains_grammar("bash"));

        let dumped = registry.dump();
        let restored = Registry::load(&dumped).unwrap();

        assert!(restored.contains_grammar("bash"));
        assert_eq!(
            restored.grammar_id_by_name.get("bash"),
            restored.grammar_id_by_name.get("shellscript"),
        );
    }

    #[test]
    fn cannot_replace_grammar_after_linking() {
        let mut registry = Registry::default();

        registry
            .add_grammar_from_path("grammars-themes/packages/tm-grammars/grammars/json.json")
            .unwrap();
        registry.link_grammars();
        let result = registry
            .add_grammar_from_path("grammars-themes/packages/tm-grammars/grammars/json.json");
        assert!(result.is_err());
    }

    #[test]
    fn applies_inject_to_grammars() {
        let registry = get_registry();
        let js = registry.grammar_id_by_name["javascript"];
        let es_tag_css = registry.grammar_id_by_name["es-tag-css"];

        assert!(registry.injections_by_grammar[js.as_index()].contains(&es_tag_css));
        assert!(registry.has_injection_patterns(js));
    }

    #[test]
    fn can_tokenize_like_vscode_textmate() {
        let registry = get_registry();
        let expected_tokens = get_output_folder_content("src/fixtures/tokens");

        for (grammar, expected) in expected_tokens {
            let sample_path = format!("grammars-themes/samples/{grammar}.sample");
            println!("Checking {sample_path}");
            let sample_content = normalize_string(&fs::read_to_string(sample_path).unwrap());
            let mut tokenizer = Tokenizer::new(registry.grammar_id_by_name[&grammar], &registry);
            let tokens: Vec<_> = sample_content
                .split('\n')
                .map(|line| tokenizer.tokenize_line(line, None))
                .collect();
            let out = format_tokens(&sample_content, &tokenizer.scope_interner, tokens);
            assert_eq!(expected.trim(), out.trim());
        }
    }

    #[test]
    fn can_highlight_plain_grammar() {
        let mut registry = Registry::default();
        registry.add_plain_grammar(&[]).unwrap();
        registry
            .add_theme_from_path("grammars-themes/packages/tm-themes/themes/vitesse-black.json")
            .unwrap();
        registry.link_grammars();
        let sample_content = normalize_string(
            &fs::read_to_string("grammars-themes/samples/javascript.sample").unwrap(),
        );
        let highlighted = registry
            .highlight(
                &sample_content,
                &HighlightOptions::new(PLAIN_GRAMMAR_NAME, ThemeVariant::Single("vitesse-black"))
                    .merge_whitespace(false)
                    .merge_same_style_tokens(false),
            )
            .unwrap();
        let out = format_highlighted_tokens(&highlighted.tokens, &sample_content);
        insta::assert_snapshot!(out);

        // And then trying to render the same thing with plain fallback set and an unknown grammar
        // should give the same output
        let highlighted2 = registry
            .highlight(
                &sample_content,
                &HighlightOptions::new("unknown", ThemeVariant::Single("vitesse-black"))
                    .merge_whitespace(false)
                    .merge_same_style_tokens(false)
                    .fallback_to_plain(true),
            )
            .unwrap();
        let out2 = format_highlighted_tokens(&highlighted2.tokens, &sample_content);
        assert_eq!(out, out2);
    }

    #[test]
    fn can_highlight_like_vscode_textmate() {
        let registry = get_registry();
        let expected_snapshots = get_output_folder_content("src/fixtures/snapshots");

        for (grammar, expected) in expected_snapshots {
            let sample_path = format!("grammars-themes/samples/{grammar}.sample");
            println!("Checking {sample_path}");
            let sample_content = normalize_string(&fs::read_to_string(sample_path).unwrap());
            let highlighted = registry
                .highlight(
                    &sample_content,
                    &HighlightOptions::new(&grammar, ThemeVariant::Single("vitesse-black"))
                        .merge_whitespace(false)
                        .merge_same_style_tokens(false),
                )
                .unwrap();

            let out = format_highlighted_tokens(&highlighted.tokens, &sample_content);
            assert_eq!(expected.trim(), out.trim());
        }
    }

    #[test]
    fn handles_diff_stack_correctly() {
        let registry = get_registry();
        let options = HighlightOptions::new("rust", ThemeVariant::Single("vitesse-black"));

        let diff = "-/* old comment\n+/* new comment\n  * shared body\n  */\n fn main() {}";
        let new_file = "/* new comment\n * shared body\n */\nfn main() {}";

        let highlighted_diff = registry
            .highlight(diff, &options.clone().diff(true))
            .unwrap();
        let highlighted_new_file = registry.highlight(new_file, &options).unwrap();

        // Everything but the removed line should be highlighted like the new file
        assert_eq!(
            highlighted_diff.tokens[1..],
            highlighted_new_file.tokens[..]
        );
    }
}
