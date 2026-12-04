use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::diff::{DiffLine, parse_diff};
use crate::error::{Error, GialloResult};
use crate::grammars::caches::RegexCache;
use crate::grammars::{
    BASE_GLOBAL_RULE_REF, CompiledGrammar, GlobalRuleRef, GrammarId, InjectionPrecedence, Match,
    MatchStrategy, NO_OP_GLOBAL_RULE_REF, Pattern, ROOT_RULE_ID, RawGrammar, Rule, RuleMatcher,
    resolve_external_references,
};
use crate::highlight::{HighlightedText, Highlighter, MergingOptions};
#[cfg(feature = "dump")]
use crate::scope::ScopeRepository;
use crate::scope::{Scope, ScopeInterner};
use crate::themes::css::{DARK_SUFFIX, LIGHT_SUFFIX};
use crate::themes::{CompiledTheme, RawTheme, ThemeVariant};
use crate::tokenizer::{Token, Tokenizer};
use serde::{Deserialize, Serialize};

#[cfg(feature = "dump")]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Dump {
    grammars: Vec<CompiledGrammar>,
    themes: Vec<CompiledTheme>,
    atoms: Vec<String>,
}

#[cfg(feature = "dump")]
impl Dump {
    pub fn restore(self) -> (Registry, ScopeRepository) {
        let registry = Registry::restore(self.grammars, self.themes);
        let scope_repo = ScopeRepository::from_atoms(self.atoms);
        (registry, scope_repo)
    }

    pub fn build(registry: &Registry, scope_repo: &ScopeRepository) -> Self {
        Dump {
            grammars: registry.grammars.clone(),
            themes: registry.themes.values().cloned().collect(),
            atoms: scope_repo.atoms.clone(),
        }
    }
}

#[cfg(feature = "dump")]
const BUILTIN_DATA: &[u8] = include_bytes!("../builtin.zst");

/// The default grammar name, where nothing is highlighted
pub const PLAIN_GRAMMAR_NAME: &str = "plain";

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
    pub(crate) grammars: Vec<CompiledGrammar>,
    // grammar scope name -> grammar ID lookup for string-based access
    // this is used internally only by grammars
    grammar_id_by_scope_name: HashMap<String, GrammarId>,
    // grammar name -> grammar ID lookup for string-based access
    // this is the name that end user will refer to
    pub(crate) grammar_id_by_name: HashMap<String, GrammarId>,
    // name given by user -> theme
    themes: HashMap<String, CompiledTheme>,
    // grammar ID quick lookup to find which external grammars can be loaded for each grammar
    // Most of the inner vecs will be empty since few grammars use injectTo
    injections_by_grammar: Vec<HashSet<GrammarId>>,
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
    #[cfg(feature = "dump")]
    /// Restore a registry from a list of grammars and themes.
    /// This is used in loading dumps.
    fn restore(grammars: Vec<CompiledGrammar>, all_themes: Vec<CompiledTheme>) -> Self {
        let mut grammar_id_by_scope_name = HashMap::with_capacity(grammars.len());
        let mut grammar_id_by_name = HashMap::with_capacity(grammars.len());
        let mut injections_by_grammar = Vec::with_capacity(grammars.len());
        let mut themes = HashMap::with_capacity(all_themes.len());

        for grammar in &grammars {
            grammar_id_by_scope_name.insert(grammar.scope_name.to_lowercase(), grammar.id);
            grammar_id_by_name.insert(grammar.name.to_lowercase(), grammar.id);
            for alias in &grammar.aliases {
                grammar_id_by_name.insert(alias.clone(), grammar.id);
            }
            injections_by_grammar.push(HashSet::with_capacity(grammar.injections.len()));
        }

        for theme in all_themes {
            themes.insert(theme.name.to_lowercase(), theme);
        }

        let mut this = Self {
            grammars,
            grammar_id_by_scope_name,
            grammar_id_by_name,
            themes,
            injections_by_grammar,
            linked: false,
            regex_cache: Arc::new(RegexCache::default()),
            matcher_cache: papaya::HashMap::new(),
            injection_matcher_cache: papaya::HashMap::new(),
        };
        this.link_grammars();

        this
    }

    fn add_grammar_from_raw(&mut self, raw_grammar: RawGrammar) -> GialloResult<()> {
        if self.linked && self.grammar_id_by_name.contains_key(&raw_grammar.name) {
            return Err(Error::ReplacingGrammarPostLinking(
                raw_grammar.name.to_owned(),
            ));
        }
        let grammar_id = GrammarId(self.grammars.len() as u16);
        let grammar = CompiledGrammar::from_raw_grammar(raw_grammar, grammar_id);
        let grammar_name = grammar.name.to_lowercase();
        let grammar_scope_name = grammar.scope_name.clone();
        self.grammars.push(grammar);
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
        self.themes
            .insert(compiled_theme.name.to_lowercase(), compiled_theme);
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
            .themes
            .get(theme_name.to_lowercase().as_str())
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
            .themes
            .get(light_theme.to_lowercase().as_str())
            .ok_or_else(|| Error::ThemeNotFound(light_theme.to_string()))?;
        let dt = self
            .themes
            .get(dark_theme.to_lowercase().as_str())
            .ok_or_else(|| Error::ThemeNotFound(dark_theme.to_string()))?;
        let lp = format!("{prefix}{LIGHT_SUFFIX}");
        let dp = format!("{prefix}{DARK_SUFFIX}");
        Ok((
            crate::themes::css::generate_css(lt, &lp),
            crate::themes::css::generate_css(dt, &dp),
        ))
    }

    pub(crate) fn tokenize(
        &self,
        grammar_id: GrammarId,
        content: &str,
        diff_lines: &[DiffLine],
    ) -> (Vec<Vec<Token>>, ScopeInterner) {
        let mut tokenizer = Tokenizer::new(grammar_id, self);
        let tokens = tokenizer.tokenize_string(content, diff_lines);
        (tokens, tokenizer.into_scope_interner())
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

        let normalized_content = normalize_string(content);

        let (input, diff_lines) = if options.diff {
            parse_diff(&normalized_content)
        } else {
            (normalized_content, Vec::new())
        };
        let (tokens, scope_interner) = self.tokenize(grammar_id, &input, &diff_lines);

        let merging_options = MergingOptions {
            merge_whitespaces: options.merge_whitespaces,
            merge_same_style_tokens: options.merge_same_style_tokens,
        };

        match &options.theme {
            ThemeVariant::Single(theme_name) => {
                let theme = self
                    .themes
                    .get(theme_name)
                    .ok_or_else(|| Error::ThemeNotFound(theme_name.clone()))?;

                let mut highlighter = Highlighter::new(theme, &scope_interner);
                let highlighted_tokens =
                    highlighter.highlight_tokens(&input, tokens, merging_options);

                Ok(HighlightedCode {
                    language: &self.grammars[grammar_id].name,
                    theme: ThemeVariant::Single(theme),
                    tokens: highlighted_tokens,
                    diff_lines,
                })
            }
            ThemeVariant::Dual { light, dark } => {
                let light_theme = self
                    .themes
                    .get(light)
                    .ok_or_else(|| Error::ThemeNotFound(light.clone()))?;
                let dark_theme = self
                    .themes
                    .get(dark)
                    .ok_or_else(|| Error::ThemeNotFound(dark.clone()))?;

                let mut highlighter =
                    Highlighter::new_dual(light_theme, dark_theme, &scope_interner);
                let highlighted_tokens =
                    highlighter.highlight_tokens(&input, tokens, merging_options);

                Ok(HighlightedCode {
                    language: &self.grammars[grammar_id].name,
                    theme: ThemeVariant::Dual {
                        light: light_theme,
                        dark: dark_theme,
                    },
                    tokens: highlighted_tokens,
                    diff_lines,
                })
            }
        }
    }

    /// Will find all references to external grammars and use the correct target for them.
    /// This needs to be called before trying to highlight anything.
    pub fn link_grammars(&mut self) {
        for i in 0..self.grammars.len() {
            resolve_external_references(i, &mut self.grammars, &self.grammar_id_by_scope_name);

            let grammar = &self.grammars[i];
            for inject_to in &grammar.inject_to {
                if let Some(g_id) = self.grammar_id_by_scope_name.get(&inject_to.to_lowercase()) {
                    self.injections_by_grammar[g_id.as_index()].insert(grammar.id);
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

        let grammar = &self.grammars[rule_ref.grammar];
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
        let grammar = &self.grammars[rule_ref.grammar];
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
        !self.grammars[grammar_id].injections.is_empty()
            || !self.injections_by_grammar[grammar_id.as_index()].is_empty()
    }

    pub(crate) fn collect_injection_matchers(
        &self,
        target_grammar_id: GrammarId,
        scope_stack: &[Scope],
    ) -> Vec<(InjectionPrecedence, Arc<RuleMatcher>)> {
        let mut left = Vec::new();
        let mut right = Vec::new();

        for (matchers, rule) in &self.grammars[target_grammar_id].injections {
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
            let injector = &self.grammars[injector_id];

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
        for grammar in &mut self.grammars {
            for pattern in &mut grammar.patterns {
                pattern.reset();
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

    #[cfg(feature = "dump")]
    /// Dump the registry + scope repository to a binary file that can be loaded later.
    pub fn dump(&self) -> GialloResult<Vec<u8>> {
        use crate::scope::lock_global_scope_repo;
        if self.linked {
            return Err(Error::DumpAfterLinking);
        }

        let dump = {
            let scope_repo = lock_global_scope_repo();
            Dump::build(self, &scope_repo)
        };

        let bitcode_data = bitcode::serialize(&dump)?;
        let compressed = zstd::encode_all(bitcode_data.as_slice(), 5)?;

        Ok(compressed)
    }

    #[cfg(feature = "dump")]
    /// Loads a byte slice from a dump.
    pub fn load(buf: &[u8]) -> GialloResult<Self> {
        use crate::scope::replace_global_scope_repo;
        use std::io::Read;

        let mut decoder = zstd::Decoder::new(buf)?;
        let mut data = Vec::new();
        decoder.read_to_end(&mut data)?;
        let dump: Dump = bitcode::deserialize(&data)?;
        let (registry, scope_repo) = dump.restore();
        replace_global_scope_repo(scope_repo);

        Ok(registry)
    }

    #[cfg(feature = "dump")]
    /// Read a binary dump from giallo and load registry + scope repository from it
    /// This is a no-op when called multiple times: eg if you have multiple threads all trying
    /// to call Registry::load_from_file, only the first one will actually load things.
    pub fn load_from_file(path: impl AsRef<Path>) -> GialloResult<Self> {
        let compressed_data = std::fs::read(path)?;
        Self::load(&compressed_data)
    }

    #[cfg(feature = "dump")]
    /// Load the builtin registry containing all grammars and themes from grammars-themes
    /// This is a no-op when called multiple times: eg if you have multiple threads all trying
    /// to call Registry::builtin, only the first one will actually load things.
    pub fn builtin() -> GialloResult<Self> {
        Self::load(BUILTIN_DATA)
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

        let dumped = registry.dump().unwrap();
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
            let (tokens, scope_interner) =
                registry.tokenize(registry.grammar_id_by_name[&grammar], &sample_content, &[]);
            let out = format_tokens(&sample_content, &scope_interner, tokens);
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
}
