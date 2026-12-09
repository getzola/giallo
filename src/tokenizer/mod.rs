//! This file replicates the logic of <https://github.com/microsoft/vscode-textmate>

use crate::Registry;
use crate::diff::DiffLine;
use crate::grammars::anchors::AnchorActive;
use crate::grammars::{
    END_RULE_ID, GlobalRuleRef, GrammarId, InjectionPrecedence, PatternId, Rule, RuleMatch,
    RuleMatcher, engine, resolve_backreferences,
};
use crate::scope::{EMPTY_SCOPE_LIST, ScopeInterner, ScopeListId};
use crate::tokenizer::last_match::LastMatchCache;
use crate::tokenizer::stack::StateStack;
use fancy_regex::ByteSet;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

pub(crate) mod last_match;
mod stack;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Token {
    /// Byte span within the line (start inclusive, end exclusive, 0-based)
    pub span: Range<usize>,
    /// Hierarchical scope names, ordered from outermost to innermost
    /// (e.g., source.js -> string.quoted.double -> punctuation.definition.string).
    /// Interned so you need the interner
    pub(crate) scopes: ScopeListId,
}

/// Small wrapper so we make we only produce valid tokens.
/// Called in the tokenizer a few times and easier to use a struct than pass
/// mutable vec and usize everywhere
#[derive(Debug, Clone, Default)]
struct TokenAccumulator {
    tokens: Vec<Token>,
    /// Position up to which tokens have been generated
    /// (start of next token to be produced)
    last_end_pos: usize,
}

impl TokenAccumulator {
    fn produce(&mut self, end_pos: usize, scopes: ScopeListId) {
        // Skip empty tokens (can happen with zero-width matches)
        if self.last_end_pos >= end_pos {
            return;
        }

        self.tokens.push(Token {
            span: self.last_end_pos..end_pos,
            scopes,
        });

        // Advance to the end of this token
        self.last_end_pos = end_pos;
    }

    /// Similar to LineTokens.getResult in vscode-textmate except we don't push
    /// tokens for empty lines
    fn finalize(&mut self, line_len: usize) {
        // Pop the token for the added newline if there is one
        if let Some(tok) = self.tokens.last()
            && tok.span.start == line_len - 1
        {
            self.tokens.pop();
        }

        // If we have a token that includes the trailing newline,
        // decrement the end to not include it
        if let Some(t) = self.tokens.last_mut()
            && t.span.end == line_len
        {
            t.span.end -= 1;
        }
    }
}

#[derive(Debug)]
pub struct Tokenizer<'g> {
    /// The index in the grammars vec below we will use to start the process
    pub(crate) base_grammar_id: GrammarId,
    /// All the grammars in the registry
    registry: &'g Registry,
    /// Used only for end/while patterns
    /// Some end patterns will change depending on backrefs so we might have multiple
    /// versions of the same regex in there
    /// Some regex content use backref so they are essentially dynamic patterns
    pub(crate) scope_interner: ScopeInterner,
    last_match_cache: LastMatchCache,
    injection_matchers: HashMap<ScopeListId, Vec<(InjectionPrecedence, Arc<RuleMatcher>)>>,
    current_line_byte_set: ByteSet,
    root_scopes: ScopeListId,
    stack: StateStack,
    /// Used only on diff mode to highlight the removed lines
    old_stack: Option<StateStack>,
    is_first_line: bool,
}

impl<'g> Tokenizer<'g> {
    pub fn new(base_grammar_id: GrammarId, registry: &'g Registry) -> Self {
        let mut scope_interner = ScopeInterner::default();
        let root_scopes =
            scope_interner.push(EMPTY_SCOPE_LIST, registry.grammar(base_grammar_id).scope);

        Self {
            base_grammar_id,
            registry,
            scope_interner,
            last_match_cache: LastMatchCache::default(),
            injection_matchers: HashMap::new(),
            current_line_byte_set: ByteSet::default(),
            root_scopes,
            stack: StateStack::new(base_grammar_id, root_scopes),
            old_stack: None,
            is_first_line: true,
        }
    }

    /// Matches injection patterns at the current position
    /// Returns (precedence, best match)
    fn match_injections(
        &mut self,
        stack: &StateStack,
        line: &str,
        pos: usize,
        is_first_line: bool,
        match_start: Option<usize>,
        anchor_position: Option<usize>,
    ) -> Option<(InjectionPrecedence, RuleMatch)> {
        // No need to do any work if we know there are no injections possible
        if !self.registry.has_injection_patterns(self.base_grammar_id) {
            return None;
        }

        let anchor_context = AnchorActive::new(is_first_line, anchor_position, pos);
        let matchers = self
            .injection_matchers
            .entry(stack.top().content_scopes)
            .or_insert_with(|| {
                let scopes = self.scope_interner.get_scopes(stack.top().content_scopes);
                self.registry
                    .collect_injection_matchers(self.base_grammar_id, &scopes)
            });

        let mut best_match: Option<(InjectionPrecedence, RuleMatch)> = None;

        // Injections are already in the right order
        for (precedence, rule_matcher) in matchers.iter() {
            // Left injections can win a tie against normal match rules so we allow matches
            // to end on the same idx
            let limit = match_start.map(|start| {
                if *precedence == InjectionPrecedence::Left {
                    start + 1
                } else {
                    start
                }
            });
            if let Some(found) = rule_matcher.find_at(
                line,
                &self.current_line_byte_set,
                pos,
                anchor_context,
                limit,
                &mut self.last_match_cache,
            ) {
                if let Some((_, current_best_match)) = &best_match {
                    if found.start >= current_best_match.start {
                        continue;
                    }
                    let is_done = found.start == pos;
                    best_match = Some((*precedence, found));
                    if is_done {
                        break;
                    }
                } else {
                    let is_done = found.start == pos;
                    best_match = Some((*precedence, found));
                    // The first injection wins ties, and no match can start before pos.
                    if is_done {
                        break;
                    }
                }
            }
        }

        best_match
    }

    /// Matches both regular rule patterns and injections, returning the best match
    /// Follows vscode-textmate's comparison logic for rule vs injection precedence
    fn match_rule_or_injections(
        &mut self,
        stack: &mut StateStack,
        line: &str,
        pos: usize,
        is_first_line: bool,
        anchor_position: Option<usize>,
    ) -> Option<RuleMatch> {
        let anchor_context = AnchorActive::new(is_first_line, anchor_position, pos);

        // We query for the end pattern first since if we do find something, it means we can bound
        // the actual rules matching and skip some unnecessary regex calls.
        let end_match = self.match_end_pattern(stack, line, pos, anchor_context);
        let rule_ref = stack.top().rule_ref;
        let apply_end_pattern_last =
            self.registry.grammar(rule_ref.grammar).rules[rule_ref.rule].apply_end_pattern_last();
        let end_start = end_match.as_ref().map(|m| {
            // Regular rules should win if apply_end_pattern_last is true so we add 1 to not
            // avoid a match at the same idx
            if apply_end_pattern_last {
                m.start + 1
            } else {
                m.start
            }
        });

        let rule_matcher = match &stack.top().matcher {
            Some(matcher) => matcher.clone(),
            None => {
                let matcher = self.get_or_create_rule_matcher(stack);
                stack.top_mut().matcher = Some(matcher.clone());
                matcher
            }
        };
        let rules_match = rule_matcher.find_at(
            line,
            &self.current_line_byte_set,
            pos,
            anchor_context,
            end_start,
            &mut self.last_match_cache,
        );
        // First, decide between regular patterns and the end pattern
        let combined_match = match (rules_match, end_match) {
            (Some(r), Some(e)) => {
                if r.start < e.start {
                    Some(r)
                } else if e.start < r.start {
                    Some(e)
                } else if apply_end_pattern_last {
                    Some(r)
                } else {
                    Some(e)
                }
            }
            (a, b) => a.or(b),
        };

        // Get injection matches
        let injection_match = self.match_injections(
            stack,
            line,
            pos,
            is_first_line,
            combined_match.as_ref().map(|x| x.start),
            anchor_position,
        );

        // Then apply injection precedence rules

        match (combined_match, injection_match) {
            (Some(c), Some((precedence, inj))) => {
                if inj.start < c.start
                    || (inj.start == c.start && precedence == InjectionPrecedence::Left)
                {
                    Some(inj)
                } else {
                    Some(c)
                }
            }
            (a, b) => a.or(b.map(|(_, x)| x)),
        }
    }

    /// Check if there is a while condition active and if it's still true
    fn check_while_conditions(
        &mut self,
        stack: StateStack,
        line: &str,
        pos: &mut usize,
        acc: &mut TokenAccumulator,
        is_first_line: bool,
    ) -> (StateStack, Option<usize>, bool) {
        // Initialize anchor position: reset to 0 if previous rule captured EOL, otherwise use stack value
        let mut anchor_position: Option<usize> = if stack.top().begin_rule_has_captured_eol {
            Some(0)
        } else {
            None
        };
        let mut is_first_line = is_first_line;
        let mut stack = stack;

        let mut while_frame_indices = Vec::new();
        for (i, frame) in stack.frames.iter().enumerate().take(stack.frames.len()) {
            if let Some(Rule::BeginWhile(_)) = self
                .registry
                .grammar(frame.rule_ref.grammar)
                .rules
                .get(frame.rule_ref.rule.as_index())
            {
                while_frame_indices.push(i);
            }
        }

        if while_frame_indices.is_empty() {
            return (stack, anchor_position, is_first_line);
        }

        let active_anchor = AnchorActive::new(is_first_line, anchor_position, *pos);

        for &frame_idx in while_frame_indices.iter() {
            let frame = &stack.frames[frame_idx];
            let Rule::BeginWhile(b) =
                &self.registry.grammar(frame.rule_ref.grammar).rules[frame.rule_ref.rule]
            else {
                unreachable!()
            };

            let compiled_re = match &frame.end_regex {
                Some(re) => re.clone(),
                None => {
                    let resolved = frame.end_pattern.as_deref();
                    self.get_end_or_while_regex(resolved, frame.rule_ref.grammar, b.while_)
                }
            };

            let search_text = line.get(*pos..).unwrap_or("");

            if let Some(m) = compiled_re.search(search_text, 0, active_anchor)
                && m.start == 0
            // Must match at current position
            {
                // While condition matches - handle captures and advance position
                let absolute_start = *pos;
                let absolute_end = *pos + m.end;

                acc.produce(absolute_start, frame.content_scopes);
                // Handle while captures if they exist
                if let Some(Rule::BeginWhile(begin_while_rule)) = self
                    .registry
                    .grammar(frame.rule_ref.grammar)
                    .rules
                    .get(frame.rule_ref.rule.as_index())
                    && !begin_while_rule.while_captures.is_empty()
                {
                    let captures_pos: Vec<Option<(usize, usize)>> = m
                        .capture_pos
                        .iter()
                        .map(|c| c.map(|(s, e)| (*pos + s, *pos + e)))
                        .collect();

                    // Create temporary StateStack only for resolve_captures
                    let temp_while_stack = StateStack {
                        frames: stack.frames[0..=frame_idx].to_vec(),
                    };
                    self.resolve_captures(
                        &temp_while_stack,
                        line,
                        &begin_while_rule.while_captures,
                        &captures_pos,
                        acc,
                        is_first_line,
                    );
                }

                // Produce token for the while match itself
                acc.produce(absolute_end, frame.content_scopes);

                // Advance position and update anchor - matches VSCode behavior
                if absolute_end > *pos {
                    *pos = absolute_end;
                    anchor_position = Some(*pos);
                    is_first_line = false;
                }
            } else {
                // Create StateStack and pop the while frame
                let mut popped_stack = StateStack {
                    frames: stack.frames[0..=frame_idx].to_vec(),
                };
                popped_stack.pop();
                stack = popped_stack;
                break; // Stop checking further while conditions
            }
        }

        (stack, anchor_position, is_first_line)
    }

    fn get_or_create_rule_matcher(&self, stack: &StateStack) -> Arc<RuleMatcher> {
        let rule_ref = stack.top().rule_ref;

        self.registry
            .get_or_create_rule_matcher(self.base_grammar_id, rule_ref)
    }

    /// Get compiled regex for end/while pattern.
    /// If `resolved_pattern` is Some, the pattern has backrefs and we use the cache.
    /// If None, use the pre-compiled regex from grammar directly.
    fn get_end_or_while_regex(
        &mut self,
        resolved_pattern: Option<&str>,
        grammar_id: GrammarId,
        regex_id: PatternId,
    ) -> Arc<engine::Regex> {
        if let Some(pattern) = resolved_pattern {
            self.registry.regex_cache.get_regex(pattern)
        } else {
            self.registry.grammar(grammar_id).patterns[regex_id].regex(&self.registry.regex_cache)
        }
    }

    fn match_end_pattern(
        &mut self,
        stack: &StateStack,
        line: &str,
        pos: usize,
        active_anchor: AnchorActive,
    ) -> Option<RuleMatch> {
        let rule_ref = stack.top().rule_ref;
        let rule = &self.registry.grammar(rule_ref.grammar).rules[rule_ref.rule];

        let compiled_re = match rule {
            Rule::BeginEnd(b) => match &stack.top().end_regex {
                Some(re) => re.clone(),
                None => {
                    let resolved = stack.top().end_pattern.as_deref();
                    self.get_end_or_while_regex(resolved, rule_ref.grammar, b.end)
                }
            },
            _ => return None,
        };
        self.last_match_cache
            .search(
                Arc::as_ptr(&compiled_re) as usize,
                pos,
                compiled_re.anchor_usage(),
                active_anchor,
                || compiled_re.search(line, pos, active_anchor),
            )
            .map(|m| RuleMatch {
                rule_ref: GlobalRuleRef {
                    grammar: rule_ref.grammar,
                    rule: END_RULE_ID,
                },
                start: m.start,
                end: m.end,
                capture_pos: m.capture_pos,
            })
    }

    fn resolve_captures(
        &mut self,
        stack: &StateStack,
        line: &str,
        rule_captures: &[Option<GlobalRuleRef>],
        captures: &[Option<(usize, usize)>],
        accumulator: &mut TokenAccumulator,
        is_first_line: bool,
    ) {
        if rule_captures.is_empty() {
            return;
        }

        // (scopes, end_pos)[]
        let mut local_stack: Vec<(ScopeListId, usize)> = Vec::with_capacity(2);

        let min = std::cmp::min(rule_captures.len(), captures.len());

        for i in 0..min {
            let rule_ref = if let Some(&Some(r)) = rule_captures.get(i) {
                r
            } else {
                continue;
            };
            if captures.get(i).unwrap().is_none() {
                continue;
            }
            let (cap_start, cap_end) = captures.get(i).unwrap().unwrap();
            // Nothing captured
            if cap_start == cap_end {
                continue;
            }

            // pop captures while needed
            while !local_stack.is_empty()
                && let Some((scopes, end_pos)) = local_stack.last()
                && *end_pos <= cap_start
            {
                accumulator.produce(*end_pos, *scopes);
                local_stack.pop();
            }

            if let Some((scopes, _)) = local_stack.last() {
                accumulator.produce(cap_start, *scopes);
            } else {
                accumulator.produce(cap_start, stack.top().content_scopes);
            }

            //  Check if it has captures. If it does we need to call tokenize_string
            let rule = &self.registry.grammar(rule_ref.grammar).rules[rule_ref.rule];

            if rule.has_patterns() {
                let mut retokenization_stack = stack.clone();
                retokenization_stack.push(rule_ref, None, false, Some(cap_start));
                // Apply rule name scopes to the new state
                let name_scopes = self.scope_interner.extend(
                    retokenization_stack.top().name_scopes,
                    &rule.get_name_scopes(line, captures),
                );
                retokenization_stack.top_mut().name_scopes = name_scopes;

                // Start with name + content scopes for content scopes
                let content_scopes = self
                    .scope_interner
                    .extend(name_scopes, &rule.get_content_scopes(line, captures));
                retokenization_stack.top_mut().content_scopes = content_scopes;

                let substring = &line[0..cap_end];
                let last_match_cache = std::mem::take(&mut self.last_match_cache);
                let line_byte_set = self.current_line_byte_set;
                let (retokenized_acc, _) = self.tokenize_line_with_stack(
                    retokenization_stack,
                    substring,
                    cap_start,
                    is_first_line && cap_start == 0,
                    false,
                );
                self.last_match_cache = last_match_cache;
                self.current_line_byte_set = line_byte_set;

                for token in retokenized_acc.tokens {
                    // Only include tokens that are within the capture bounds (they should all be valid now)
                    accumulator.produce(token.span.end, token.scopes);
                }
                continue;
            }

            // For rules without patterns, we still need to apply their scopes
            let rule_scopes = rule.get_name_scopes(line, captures);

            if !rule_scopes.is_empty() {
                let mut base = if let Some((scopes, _)) = local_stack.last() {
                    *scopes
                } else {
                    stack.top().content_scopes
                };
                base = self.scope_interner.extend(base, &rule_scopes);
                local_stack.push((base, cap_end));
            }
        }

        while let Some((scopes, end_pos)) = local_stack.pop() {
            accumulator.produce(end_pos, scopes);
        }
    }

    fn tokenize_line_with_stack(
        &mut self,
        stack: StateStack,
        line: &str,
        line_pos: usize,
        is_first_line: bool,
        check_while_conditions: bool,
    ) -> (TokenAccumulator, StateStack) {
        self.last_match_cache.clear();
        let mut byteset = ByteSet::default();
        for b in line.as_bytes() {
            byteset.insert(*b);
        }
        self.current_line_byte_set = byteset;
        let mut accumulator = TokenAccumulator::default();
        let mut pos = line_pos;
        let mut anchor_position = None;
        let mut is_first_line = is_first_line;
        let mut stack = stack;

        // 1. We check if the while pattern is still truthy
        if check_while_conditions {
            let while_res =
                self.check_while_conditions(stack, line, &mut pos, &mut accumulator, is_first_line);
            stack = while_res.0;
            anchor_position = while_res.1;
            is_first_line = while_res.2;
        }

        // 2. We check for any matching patterns
        loop {
            if let Some(m) =
                self.match_rule_or_injections(&mut stack, line, pos, is_first_line, anchor_position)
            {
                // Track whether this match has advanced the position
                let has_advanced = m.end > pos;

                // We matched the `end` for this rule, can only happen for BeginEnd rules
                if m.rule_ref.rule == END_RULE_ID
                    && let Rule::BeginEnd(b) =
                        &self.registry.grammar(stack.top().rule_ref.grammar).rules
                            [stack.top().rule_ref.rule]
                {
                    accumulator.produce(m.start, stack.top().content_scopes);
                    let popped_enter_position = stack.top().enter_position; // Save for infinite loop protection
                    let popped_anchor_position = stack.top().anchor_position;
                    stack.set_content_scopes(stack.top().name_scopes);
                    self.resolve_captures(
                        &stack,
                        line,
                        &b.end_captures,
                        &m.capture_pos,
                        &mut accumulator,
                        is_first_line,
                    );
                    accumulator.produce(m.end, stack.top().content_scopes);

                    // Pop to parent state and update anchor position
                    let popped_frame = stack.pop().unwrap();
                    anchor_position = popped_anchor_position;

                    // Grammar pushed & popped a rule without advancing - infinite loop protection
                    // It happens eg for astro grammar
                    if !has_advanced && popped_enter_position == Some(pos) {
                        // See https://github.com/Microsoft/vscode-textmate/issues/12
                        // Like vscode-textmate, restore the popped frame to keep the rule active
                        stack.frames.push(popped_frame);
                        accumulator.produce(line.len(), stack.top().content_scopes);
                        break;
                    }
                } else {
                    let rule = &self.registry.grammar(m.rule_ref.grammar).rules[m.rule_ref.rule];
                    accumulator.produce(m.start, stack.top().content_scopes);
                    let mut new_scopes = stack.top().content_scopes;
                    new_scopes = self
                        .scope_interner
                        .extend(new_scopes, &rule.get_name_scopes(line, &m.capture_pos));
                    // Use push_with_scopes to avoid double-cloning
                    stack.push_with_scopes(
                        m.rule_ref,
                        anchor_position,
                        m.end == line.len(),
                        Some(pos),
                        new_scopes,
                    );
                    stack.top_mut().end_pattern = None;

                    let mut handle_begin_rule =
                        |re_id: PatternId,
                         end_has_backrefs: bool,
                         begin_captures: &[Option<GlobalRuleRef>]| {
                            let re = &self.registry.grammar(m.rule_ref.grammar).patterns[re_id];

                            self.resolve_captures(
                                &stack,
                                line,
                                begin_captures,
                                &m.capture_pos,
                                &mut accumulator,
                                is_first_line,
                            );
                            accumulator.produce(m.end, stack.top().content_scopes);
                            anchor_position = Some(m.end);
                            let mut content_scopes = stack.top().name_scopes;
                            content_scopes = self.scope_interner.extend(
                                content_scopes,
                                &rule.get_content_scopes(line, &m.capture_pos),
                            );
                            stack.set_content_scopes(content_scopes);

                            if end_has_backrefs {
                                let resolved_end =
                                    resolve_backreferences(re.pattern(), line, &m.capture_pos);
                                stack.set_end_pattern(resolved_end);
                            }

                            let compiled = self.get_end_or_while_regex(
                                stack.top().end_pattern.as_deref(),
                                m.rule_ref.grammar,
                                re_id,
                            );
                            stack.top_mut().end_regex = Some(compiled);
                        };

                    match rule {
                        Rule::BeginEnd(r) => {
                            handle_begin_rule(r.end, r.end_has_backrefs, &r.begin_captures);
                        }
                        Rule::BeginWhile(r) => {
                            handle_begin_rule(r.while_, r.while_has_backrefs, &r.begin_captures);
                        }
                        Rule::Match(r) => {
                            self.resolve_captures(
                                &stack,
                                line,
                                &r.captures,
                                &m.capture_pos,
                                &mut accumulator,
                                is_first_line,
                            );
                            accumulator.produce(m.end, stack.top().content_scopes);
                            // pop rule immediately since it is a MatchRule
                            stack.pop();

                            // Protection: grammar is not advancing, nor is it pushing/popping
                            // happens for some grammars eg astro
                            if !has_advanced {
                                stack.safe_pop();
                                accumulator.produce(line.len(), stack.top().content_scopes);
                                break;
                            }
                        }
                        _ => unreachable!("matched something without a regex??"),
                    }
                }

                if has_advanced {
                    // advance
                    pos = m.end;
                    is_first_line = false;
                }
            } else {
                // No more matches - emit final token and stop
                accumulator.produce(line.len(), stack.top().content_scopes);
                break;
            }
        }

        (accumulator, stack)
    }

    pub(crate) fn tokenize_line(&mut self, line: &str, diff_line: Option<DiffLine>) -> Vec<Token> {
        if let Some(d) = diff_line
            && d.skip_highlighting()
        {
            // Since it might be a new diff in the same file, we reset the stack
            if d.starts_new_snippet() {
                self.stack = StateStack::new(self.base_grammar_id, self.root_scopes);
                self.old_stack = None;
                if let DiffLine::HunkHeader {
                    old_start,
                    new_start,
                } = d
                {
                    // not perfect (eg some issues with -U0) but good enough for most cases
                    self.is_first_line = old_start == 1 || new_start == 1;
                }
            }

            return vec![Token {
                span: 0..line.len(),
                scopes: self.root_scopes,
            }];
        }

        // Always add a new line, some regex expect it
        let line = format!("{line}\n");

        // We do keep a separate stack to tokenize removed lines so it doesn't interfere with
        // added lines
        if diff_line == Some(DiffLine::Remove) {
            let is_first_line = self.is_first_line && self.old_stack.is_none();
            let old_stack = self.old_stack.take().unwrap_or_else(|| self.stack.clone());
            let (mut acc, mut old_stack) =
                self.tokenize_line_with_stack(old_stack, &line, 0, is_first_line, true);
            acc.finalize(line.len());
            old_stack.reset();
            self.old_stack = Some(old_stack);
            return acc.tokens;
        } else if diff_line == Some(DiffLine::Add) {
            if self.old_stack.is_none() {
                self.old_stack = Some(self.stack.clone());
            }
        } else {
            self.old_stack = None;
        }

        let stack = std::mem::take(&mut self.stack);
        let (mut acc, mut stack) =
            self.tokenize_line_with_stack(stack, &line, 0, self.is_first_line, true);
        acc.finalize(line.len());
        stack.reset();
        self.stack = stack;
        self.is_first_line = false;
        acc.tokens
    }
}
