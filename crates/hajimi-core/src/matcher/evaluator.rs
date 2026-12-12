//! Ordered, pausable matching; never an execution queue or a file-action runner.
use super::{LazyFileContext, MetadataMatcher};
use crate::{CoreError, FilterMode, LocalizedMessage, Profile};
use serde_json::json;

/// Original Profile.rules index plus a redacted explanation, not an action authorization.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleMatch {
    pub rule_index: usize,
    pub reason: LocalizedMessage,
}

struct CompiledRule {
    rule_index: usize,
    matcher: MetadataMatcher,
    filter_mode: FilterMode,
    condition_count: usize,
    continue_matching: bool,
}

/// Immutable compiled snapshot. Recompile after editing/enabling rules; keep the source
/// Profile paired with this evaluator when resolving rule_index to actions in a planner.
/// All enabled conditions are validated before any candidate IO, even unreachable rules.
/// Disabled rules are omitted without validation; actions are outside this matcher gate.
pub struct Evaluator {
    rules: Vec<CompiledRule>,
}

/// One forward-only pass. A hit pauses before any subsequent rule is evaluated.
pub struct Evaluation<'a> {
    remaining: std::slice::Iter<'a, CompiledRule>,
    stopped: bool,
}

impl Evaluator {
    pub fn compile(profile: &Profile) -> Result<Self, CoreError> {
        let mut rules = Vec::new();
        for (rule_index, rule) in profile.rules.iter().enumerate() {
            if !rule.enabled {
                continue;
            }
            let matcher = MetadataMatcher::compile(rule).map_err(|error| {
                let mut message = LocalizedMessage::new("evaluator.rule_invalid");
                message.params = error.message.params;
                message
                    .params
                    .insert("error_key".into(), json!(error.message.key));
                message
                    .params
                    .insert("rule_index".into(), json!(rule_index));
                CoreError::from(message)
            })?;
            rules.push(CompiledRule {
                rule_index,
                matcher,
                filter_mode: rule.filter_mode,
                condition_count: rule.conditions.len(),
                continue_matching: rule.continue_matching,
            });
        }
        Ok(Self { rules })
    }

    /// Start an independent pass in Profile.rules order (the model has no priority field).
    pub fn start(&self) -> Evaluation<'_> {
        Evaluation {
            remaining: self.rules.iter(),
            stopped: false,
        }
    }
}

impl Evaluation<'_> {
    /// Find the next hit on the CURRENT candidate. Only continue_matching=true permits
    /// another call to evaluate later rules; misses do not stop the pass. Exhaustion is final.
    /// After deriving a multi-action current path, supply a NEW LazyFileContext here.
    /// Reuse the same context only for the same unchanged candidate to retain IO caches.
    /// No later-rule results are prefetched; this method performs no file actions.
    pub fn next_match(&mut self, context: &LazyFileContext<'_>) -> Option<RuleMatch> {
        if self.stopped {
            return None;
        }
        for rule in self.remaining.by_ref() {
            let mut witness = None;
            let matched = rule.matcher.matches_observed(context, |index, value| {
                if value == Some(true) {
                    witness = Some(index);
                }
            });
            if !matched {
                continue;
            }
            self.stopped = !rule.continue_matching;
            let mut reason = LocalizedMessage::new(match rule.filter_mode {
                FilterMode::All => "evaluator.all_matched",
                FilterMode::Any => "evaluator.any_matched",
                FilterMode::None => "evaluator.none_matched",
            });
            if let Some(index) = witness.filter(|_| rule.filter_mode == FilterMode::Any) {
                reason.params.insert("condition_index".into(), json!(index));
            } else {
                reason
                    .params
                    .insert("condition_count".into(), json!(rule.condition_count));
            }
            return Some(RuleMatch {
                rule_index: rule.rule_index,
                reason,
            });
        }
        None
    }
}
