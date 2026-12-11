use serde::{Deserialize, Serialize};

use super::{CustomAiProvider, ProviderRoute, redact_secrets};

pub const DEFAULT_CONTEXT_BUDGET: usize = 24_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderSelection {
    Builtin {
        model: String,
    },
    Custom {
        id: String,
        model: String,
        endpoint: String,
        route: ProviderRoute,
    },
}

impl ProviderSelection {
    pub fn custom(profile: &CustomAiProvider) -> Self {
        Self::Custom {
            id: profile.id.clone(),
            model: profile.model.clone(),
            endpoint: profile.endpoint.clone(),
            route: profile.route,
        }
    }

    pub fn model(&self) -> &str {
        match self {
            Self::Builtin { model } | Self::Custom { model, .. } => model,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ConversationContext {
    pub messages: Vec<(String, String)>,
    pub summary: Option<String>,
}

impl ConversationContext {
    pub fn messages_with_summary(&self) -> Vec<(String, String)> {
        match &self.summary {
            Some(summary) => {
                let mut messages = vec![(
                    String::from("user"),
                    format!("Earlier conversation summary for reference:\n{summary}"),
                )];
                messages.extend(self.messages.clone());
                messages
            }
            None => self.messages.clone(),
        }
    }
}

/// The per-message allowance covers role formatting. Counting UTF-8 bytes gives a conservative
/// bound without assuming that different providers and models share a tokenizer.
pub fn build_conversation_context(
    history: &[(String, String)],
    prior_summary: Option<&str>,
    budget: usize,
) -> ConversationContext {
    const ROLE_ALLOWANCE: usize = 16;
    let history: Vec<_> = history
        .iter()
        .filter(|(role, _)| matches!(role.as_str(), "user" | "assistant"))
        .map(|(role, text)| (role.clone(), redact_secrets(text).text))
        .collect();
    let total = history.iter().fold(0usize, |sum, (_, text)| {
        sum.saturating_add(text.len() + ROLE_ALLOWANCE)
    });
    let prior = prior_summary.map(|text| redact_secrets(text).text);
    let prior_cost = prior.as_deref().map_or(0, |text| text.len() + 64);
    if total.saturating_add(prior_cost) <= budget {
        return ConversationContext {
            messages: history,
            summary: prior,
        };
    }

    let summary_budget = (budget / 4).min(6000);
    let recent_budget = budget.saturating_sub(summary_budget + 64);
    let mut bytes = 0usize;
    let keep = history
        .iter()
        .rev()
        .take_while(|(_, text)| {
            bytes = bytes.saturating_add(text.len() + ROLE_ALLOWANCE);
            bytes <= recent_budget
        })
        .count();
    let split = history.len() - keep;
    let texts = history[..split].iter().map(|(role, text)| {
        let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{role}: {}", utf8_prefix(&collapsed, 360))
    });
    let earlier = prior;
    let mut summary = String::new();
    for line in earlier
        .into_iter()
        .map(|value| utf8_prefix(&value, summary_budget / 2).to_owned())
        .chain(texts)
    {
        let remaining = summary_budget.saturating_sub(summary.len());
        if remaining < 2 {
            break;
        }
        if !summary.is_empty() {
            summary.push('\n');
        }
        summary.push_str(utf8_prefix(&line, remaining - 1));
    }
    ConversationContext {
        messages: history[split..].to_vec(),
        summary: (!summary.is_empty()).then_some(summary),
    }
}

fn utf8_prefix(value: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_preserves_recent_turns_and_bounds_the_summary() {
        let turns: Vec<_> = (0..12)
            .map(|n| ("user".to_owned(), format!("turn {n} {}", "語".repeat(55))))
            .collect();
        let context = build_conversation_context(&turns, None, 900);
        assert!(context.summary.is_some());
        assert!(
            context
                .messages
                .last()
                .is_some_and(|(_, last)| last.starts_with("turn 11"))
        );
        assert!(
            context
                .messages_with_summary()
                .iter()
                .map(|(_, text)| text.len() + 16)
                .sum::<usize>()
                <= 900
        );
    }
}
