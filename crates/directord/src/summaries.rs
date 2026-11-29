//! Short labels for long user messages (`plans/summaries.md`): the rail previews them, and a new
//! chat's title is its first message's. A free model writes each one; `Chat::run_summaries` makes
//! the calls. This file holds the parts with no `Chat` in them.
#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the worker, plans/summaries.md's step 2, calls them"
    )
)]

use crate::providers::{self, ProviderDef};

/// Longest label, in characters; a message no longer than this is its own label.
pub const LABEL_MAX_CHARS: usize = 60;

/// The models the summarizer tries, in order, when `DIRECTOR_SUMMARY_MODEL` is unset or empty.
const DEFAULT_MODELS: &[&str] = &[
    "nvidia/nemotron-3.5-lightning:free",
    "google/gemma-4-26b-a4b-it:free",
];

/// What turns the summarizer off in `DIRECTOR_SUMMARY_MODEL`.
const OFF: &str = "off";

/// What ends an OpenRouter model id whose variant is free: OpenRouter prices every one at zero.
const FREE_SUFFIX: &str = ":free";

/// What names an Ollama model in `DIRECTOR_SUMMARY_MODEL`, before its id.
const OLLAMA_PREFIX: &str = "ollama:";

/// A model the summarizer may call, from `DIRECTOR_SUMMARY_MODEL` or the default list.
pub struct SummaryModel {
    pub provider: &'static ProviderDef,
    pub model: String,
}

impl SummaryModel {
    /// `provider:model`, as `summaries.model` stores it.
    pub fn name(&self) -> String {
        format!("{}:{}", self.provider.id, self.model)
    }
}

/// `DIRECTOR_SUMMARY_MODEL`: comma-separated OpenRouter `:free` ids or `ollama:<model>`, tried in
/// order; empty for the default list. `None` for `off`. An error for a paid OpenRouter model or an
/// id that isn't valid, so the summarizer can never spend money.
pub fn parse_models(raw: &str) -> Result<Option<Vec<SummaryModel>>, String> {
    let raw = raw.trim();
    if raw == OFF {
        return Ok(None);
    }
    let names: Vec<&str> = match raw {
        "" => DEFAULT_MODELS.to_vec(),
        _ => raw.split(',').map(str::trim).collect(),
    };
    let mut models = Vec::new();
    for name in names {
        let (provider, model) = match name.strip_prefix(OLLAMA_PREFIX) {
            Some(model) => ("ollama", model),
            None => (providers::DEFAULT_PROVIDER, name),
        };
        let provider = providers::find(provider).expect("registered");
        providers::check_model(provider, model)
            .map_err(|why| format!("DIRECTOR_SUMMARY_MODEL: {why}"))?;
        if provider.id == providers::DEFAULT_PROVIDER && !model.ends_with(FREE_SUFFIX) {
            return Err(format!(
                "DIRECTOR_SUMMARY_MODEL: {model} isn't a free model; the summarizer takes only \
                 OpenRouter ids ending in :free, or ollama:<model>"
            ));
        }
        models.push(SummaryModel {
            provider,
            model: model.to_owned(),
        });
    }
    Ok(Some(models))
}

/// `text` with each run of whitespace made one space, and none at either end.
fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `text` is too long to be its own label: over `LABEL_MAX_CHARS` characters once its
/// whitespace is collapsed.
pub fn needs_summary(text: &str) -> bool {
    collapsed(text).chars().count() > LABEL_MAX_CHARS
}

/// Characters a label may come wrapped in, which it loses: quotes, and markdown's emphasis.
const WRAPPERS: &[(char, char)] = &[
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
    ('“', '”'),
    ('‘', '’'),
    ('«', '»'),
    ('*', '*'),
    ('_', '_'),
];

/// A model's reply as a label: its first non-blank line, without a markdown heading's `#`s,
/// wrapping quotes or emphasis, or a final period, control characters removed, cut to
/// `LABEL_MAX_CHARS` characters. `None` when nothing is left.
pub fn label(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line: String = line.chars().filter(|c| c.is_whitespace() || !c.is_control()).collect();
    let mut label = collapsed(line.trim_start_matches('#'));
    loop {
        let unwrapped = WRAPPERS.iter().find_map(|&(open, close)| {
            let inner = label.strip_prefix(open)?.strip_suffix(close)?;
            Some(inner.trim().to_owned())
        });
        match unwrapped {
            Some(inner) => label = inner,
            None => break,
        }
    }
    if label.ends_with('.') && !label.ends_with("..") {
        label.pop();
    }
    let label: String = label.chars().take(LABEL_MAX_CHARS).collect();
    let label = label.trim_end();
    (!label.is_empty()).then(|| label.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(raw: &str) -> Result<Option<Vec<String>>, String> {
        parse_models(raw)
            .map(|models| models.map(|models| models.iter().map(SummaryModel::name).collect()))
    }

    #[test]
    fn the_setting_names_free_models_ollama_or_off() {
        assert_eq!(
            names("").unwrap().unwrap(),
            [
                "openrouter:nvidia/nemotron-3.5-lightning:free",
                "openrouter:google/gemma-4-26b-a4b-it:free"
            ]
        );
        assert_eq!(names(" off ").unwrap(), None);
        assert_eq!(
            names("liquid/lfm-3-1.7b:free, ollama:gemma4:4b")
                .unwrap()
                .unwrap(),
            ["openrouter:liquid/lfm-3-1.7b:free", "ollama:gemma4:4b"]
        );
        for paid in ["anthropic/claude-haiku-5.5", "openrouter/free", "a/free"] {
            let err = names(paid).unwrap_err();
            assert!(err.contains("isn't a free model"), "{paid}: {err}");
        }
        for bad in ["nemotron:free", "a/b:free,", "ollama:", "ollama:a b"] {
            assert!(names(bad).is_err(), "{bad} was taken");
        }
    }

    #[test]
    fn a_message_needs_a_summary_past_60_characters_of_collapsed_text() {
        assert!(!needs_summary(&"a".repeat(60)));
        assert!(needs_summary(&"a".repeat(61)));
        // Whitespace runs count as one space, and the ends not at all.
        let spaced = format!("  {}\n\n\t{}  ", "a".repeat(30), "b".repeat(29));
        assert!(!needs_summary(&spaced));
        // Characters, not bytes.
        assert!(!needs_summary(&"é".repeat(60)));
    }

    #[test]
    fn a_reply_becomes_a_clean_label() {
        let cases = [
            (
                "Fixing the login redirect",
                Some("Fixing the login redirect"),
            ),
            (
                "\"Fixing the login redirect.\"",
                Some("Fixing the login redirect"),
            ),
            ("**`Plan a trip`**", Some("Plan a trip")),
            ("“Résumé tips”", Some("Résumé tips")),
            ("# Weekly report\nmore text", Some("Weekly report")),
            ("\n\n  Two  spaces\there  \n", Some("Two spaces here")),
            ("Wait for it...", Some("Wait for it...")),
            ("bell\u{7} and\u{1b} escape", Some("bell and escape")),
            ("'90s music", Some("'90s music")),
            ("", None),
            ("  \n\"\"\n", None),
            (".", None),
        ];
        for (reply, want) in cases {
            assert_eq!(label(reply).as_deref(), want, "{reply:?}");
        }
    }

    #[test]
    fn a_long_label_is_cut_on_a_character_boundary() {
        let long = "word ".repeat(20);
        let cut = label(&long).unwrap();
        assert!(cut.chars().count() <= LABEL_MAX_CHARS, "{cut:?}");
        assert!(!cut.ends_with(' '));
        let emoji = "🎉".repeat(70);
        assert_eq!(label(&emoji).unwrap(), "🎉".repeat(60));
        let mixed = format!("{}é🎉", "a".repeat(59));
        assert_eq!(label(&mixed).unwrap(), format!("{}é", "a".repeat(59)));
    }
}
