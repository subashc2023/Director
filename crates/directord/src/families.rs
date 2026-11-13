//! Which group and family a model belongs to, for the model lists: a provider's models are shown
//! and hidden by group (OpenRouter's author) and family ("GPT 6.1", "Claude 5.5"). Derived from
//! the id alone, so the daemon's lists and the visibility rules (`visibility`) agree on them.

/// Brands whose name isn't just the id's first word capitalized.
const BRANDS: &[(&str, &str)] = &[("gpt", "GPT"), ("glm", "GLM"), ("deepseek", "DeepSeek")];

/// Claude's tiers, which a family spans: its models differ by tier, not by family.
const TIERS: &[&str] = &["haiku", "sonnet", "opus"];

/// The author of an OpenRouter-style id `author/slug`; `None` for a bare id.
pub fn author(id: &str) -> Option<String> {
    id.split_once('/')
        .map(|(author, _)| author)
        .filter(|author| !author.is_empty())
        .map(str::to_owned)
}

/// The family of the model `id`, as shown in the lists: its name, any product words before the
/// version, and the version (`gpt-6.1-terra` is "GPT 6.1", `gpt-image-1.5` is "GPT image 1.5").
///
/// - The `author/` prefix and a `:tag` suffix are dropped, and the rest split on `-` and `.`.
/// - The name is the first token's leading letters (`llama3` is "Llama"); a token of one letter
///   and digits (`o3`, `r1`) is the name whole.
/// - Words before the version are kept (`gpt-realtime-2` is "GPT realtime 2"), except Claude's
///   tiers and "latest": `claude-haiku-5-5` is "Claude 5.5", so a version's tiers share a family.
/// - The version is the first run of numbers of at most two digits, joined with ".". Digits glued
///   to the first token start it (`qwen3-235b` is 3); `4o` and `v4` count as written. A word after
///   it ends it, and so does a longer number (a date: `claude-haiku-4-5-20251001` is 4.5) or any
///   other token starting with a digit (a size: `gpt-oss-20b` is "GPT oss", with no version).
///
/// Known misses, which only put a model in a narrower or odder family: a product word that is
/// really a tier (`gemini-flash-1.5` is apart from `gemini-2.5-flash`; only Claude's are known);
/// a version of more than two digits; a name that isn't the first word.
pub fn family(id: &str) -> String {
    let slug = id.rsplit('/').next().unwrap_or(id);
    let slug = slug.split(':').next().unwrap_or(slug).to_ascii_lowercase();
    let mut tokens = slug.split(['-', '.']).filter(|token| !token.is_empty());
    let Some(first) = tokens.next() else {
        return id.to_owned();
    };
    let letters = first.bytes().take_while(u8::is_ascii_lowercase).count();
    let (name, glued) = first.split_at(letters);
    if name.is_empty() {
        return id.to_owned();
    }
    if name.len() == 1 && !glued.is_empty() && glued.bytes().all(|b| b.is_ascii_digit()) {
        return first.to_owned();
    }

    let mut words: Vec<&str> = Vec::new();
    let mut version: Vec<&str> = Vec::new();
    let glued_first = (!glued.is_empty()).then_some(glued);
    for (i, token) in glued_first.into_iter().chain(tokens).enumerate() {
        if is_number(token) || (version.is_empty() && is_written_version(token)) {
            version.push(token);
        } else if !version.is_empty()
            || (i == 0 && glued_first.is_some())
            || !token.starts_with(|c: char| c.is_ascii_lowercase())
        {
            break;
        } else if !TIERS.contains(&token) && token != "latest" {
            words.push(token);
        }
    }

    let name = match BRANDS.iter().find(|(brand, _)| *brand == name) {
        Some((_, shown)) => (*shown).to_owned(),
        None => capitalized(name),
    };
    let version = version.join(".");
    std::iter::once(name.as_str())
        .chain(words)
        .chain((!version.is_empty()).then_some(version.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One or two digits, and not a zero-padded date part like `08`.
fn is_number(token: &str) -> bool {
    (1..=2).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_digit())
        && !(token.len() == 2 && token.starts_with('0'))
}

/// `4o`, `4v` or `v4`. Other letters after digits are sizes (`70b`).
fn is_written_version(token: &str) -> bool {
    match token.strip_prefix('v') {
        Some(digits) => is_number(digits),
        None => token.strip_suffix(['o', 'v']).is_some_and(is_number),
    }
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_author_is_what_precedes_the_first_slash() {
        assert_eq!(
            author("anthropic/claude-haiku-5.5").as_deref(),
            Some("anthropic")
        );
        assert_eq!(author("x-ai/grok-4").as_deref(), Some("x-ai"));
        assert_eq!(author("claude-haiku-5-5"), None);
        assert_eq!(author("/odd"), None);
    }

    #[test]
    fn families_are_a_name_and_the_version_the_id_starts_with() {
        for (id, family_of_id) in [
            // OpenRouter's ids.
            ("anthropic/claude-haiku-5.5", "Claude 5.5"),
            ("anthropic/claude-3.5-sonnet", "Claude 3.5"),
            ("anthropic/claude-3.7-sonnet:thinking", "Claude 3.7"),
            ("anthropic/claude-opus-4.1", "Claude 4.1"),
            ("openai/gpt-6.1-terra", "GPT 6.1"),
            ("openai/gpt-6-luna", "GPT 6"),
            ("openai/gpt-4o-2024-08-06", "GPT 4o"),
            ("openai/gpt-4o-mini", "GPT 4o"),
            ("openai/o3-mini", "o3"),
            ("google/gemini-3.5-pro", "Gemini 3.5"),
            ("google/gemini-2.0-flash-001", "Gemini 2.0"),
            ("meta-llama/llama-3.2-3b-instruct", "Llama 3.2"),
            ("qwen/qwen3-235b-a22b", "Qwen 3"),
            ("qwen/qwen-2.5-72b-instruct", "Qwen 2.5"),
            ("x-ai/grok-4", "Grok 4"),
            ("deepseek/deepseek-chat-v3.1", "DeepSeek chat v3.1"),
            ("deepseek/deepseek-r1-0528", "DeepSeek r1"),
            ("openai/gpt-oss-120b:free", "GPT oss"),
            ("mistralai/mistral-large-2411", "Mistral large"),
            ("mistralai/mistral-7b-instruct-v0.3", "Mistral"),
            ("mistralai/mixtral-8x7b-instruct", "Mixtral"),
            ("cohere/command-r-plus-08-2024", "Command r plus"),
            ("meta-llama/llama-guard-3-8b", "Llama guard 3"),
            ("x-ai/grok-code-fast-1", "Grok code fast 1"),
            ("~anthropic/claude-haiku-latest", "Claude"),
            // Direct providers' ids.
            ("claude-haiku-5-5", "Claude 5.5"),
            ("claude-haiku-4-5-20251001", "Claude 4.5"),
            ("claude-opus-4-20250514", "Claude 4"),
            ("claude-3-5-sonnet-20241022", "Claude 3.5"),
            ("gpt-5.4-nano-2026-03-17", "GPT 5.4"),
            ("gpt-6.1-terra", "GPT 6.1"),
            ("llama3.2:3b", "Llama 3.2"),
            ("gpt-oss:20b", "GPT oss"),
            ("gpt-realtime-2.1", "GPT realtime 2.1"),
            ("gpt-image-1.5", "GPT image 1.5"),
            ("gpt-realtime-2025-08-28", "GPT realtime"),
            ("gpt-4o-mini-transcribe-2025-03-20", "GPT 4o"),
            ("chat-latest", "Chat"),
            ("hf.co/org/qwen3-8b:Q4_K_M", "Qwen 3"),
            ("text-embedding-3-small", "Text embedding 3"),
        ] {
            assert_eq!(family(id), family_of_id, "{id}");
        }
    }

    #[test]
    fn an_id_with_no_name_is_its_own_family() {
        for id in ["123", "123-abc", "-", "x/42"] {
            assert!(!family(id).is_empty(), "{id}");
        }
        assert_eq!(family("123"), "123");
    }

    #[test]
    fn models_of_one_family_share_it_whatever_their_variant_or_date() {
        let members = [
            "gpt-5.4",
            "gpt-5.4-mini",
            "gpt-5.4-nano-2026-03-17",
            "openai/gpt-5.4-pro",
        ];
        assert!(members.iter().all(|id| family(id) == "GPT 5.4"));
        assert_ne!(family("gpt-5"), family("gpt-5.4"));
    }
}
