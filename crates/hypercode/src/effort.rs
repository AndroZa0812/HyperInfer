use hyperinfer_core::ReasoningEffort;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffortProviderFamily {
    Anthropic,
    OpenAi,
    Gemini,
    SelfHosted,
}

fn classify_family(model: &str, provider: Option<&str>) -> EffortProviderFamily {
    use EffortProviderFamily::*;
    if let Some(p) = provider.map(|p| p.trim().to_ascii_lowercase()) {
        if matches!(p.as_str(), "anthropic" | "claude") {
            return Anthropic;
        }
        if p == "openai" {
            return OpenAi;
        }
        if matches!(p.as_str(), "gemini" | "google" | "antigravity") {
            return Gemini;
        }
        if matches!(
            p.as_str(),
            "local"
                | "self-hosted"
                | "self_hosted"
                | "ollama"
                | "lmstudio"
                | "vllm"
                | "llamacpp"
                | "llama.cpp"
        ) {
            return SelfHosted;
        }
    }
    let m = model.to_ascii_lowercase();
    if m.starts_with("anthropic/") || m.contains("claude") {
        Anthropic
    } else if ["openai/", "gpt-", "o1", "o3", "o4", "codex"]
        .iter()
        .any(|p| m.starts_with(p))
    {
        OpenAi
    } else if ["gemini/", "google/", "antigravity/", "gemini"]
        .iter()
        .any(|p| m.starts_with(p))
    {
        Gemini
    } else {
        SelfHosted
    }
}

pub fn is_self_hosted_model(model: &str, provider: Option<&str>) -> bool {
    matches!(
        classify_family(model, provider),
        EffortProviderFamily::SelfHosted
    )
}

pub fn supported_effort_levels_for_model(
    model: &str,
    provider: Option<&str>,
) -> &'static [ReasoningEffort] {
    use EffortProviderFamily::*;
    use ReasoningEffort::*;
    match classify_family(model, provider) {
        Anthropic => &[Low, Medium, High, XHigh, Max],
        OpenAi => &[Low, Medium, High, XHigh],
        Gemini => &[Minimal, Low, Medium, High],
        SelfHosted => &[Low, Medium, High, Max],
    }
}

pub fn resolve_self_hosted_quotas(effort: ReasoningEffort) -> (Option<u32>, Option<u32>) {
    use ReasoningEffort::*;
    match effort {
        Minimal => (Some(512), Some(4096)),
        Low => (Some(1024), Some(8192)),
        Medium => (Some(4096), Some(16384)),
        High => (Some(8192), Some(32768)),
        XHigh => (Some(16384), Some(49152)),
        Max => (None, None),
    }
}

pub fn is_effort_supported(model: &str, provider: Option<&str>, effort: ReasoningEffort) -> bool {
    supported_effort_levels_for_model(model, provider).contains(&effort)
}

pub fn format_supported_levels(model: &str, provider: Option<&str>) -> String {
    supported_effort_levels_for_model(model, provider)
        .iter()
        .map(|e| e.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ReasoningEffort::*;
    #[test]
    fn families_by_model() {
        assert_eq!(
            supported_effort_levels_for_model("claude-sonnet-4", None),
            &[Low, Medium, High, XHigh, Max]
        );
        assert_eq!(
            supported_effort_levels_for_model("gpt-5", None),
            &[Low, Medium, High, XHigh]
        );
        assert_eq!(
            supported_effort_levels_for_model("gemini-2.5-pro", None),
            &[Minimal, Low, Medium, High]
        );
        assert_eq!(
            supported_effort_levels_for_model("llama3.1:8b", None),
            &[Low, Medium, High, Max]
        );
        assert_eq!(
            supported_effort_levels_for_model("anthropic/claude-x", None),
            &[Low, Medium, High, XHigh, Max]
        );
        assert_eq!(
            supported_effort_levels_for_model("openai/gpt-4o", None),
            &[Low, Medium, High, XHigh]
        );
        assert_eq!(
            supported_effort_levels_for_model("google/gemini-2.0", None),
            &[Minimal, Low, Medium, High]
        );
    }
    #[test]
    fn provider_override_wins() {
        assert_eq!(
            supported_effort_levels_for_model("gpt-5", Some(" Anthropic ")),
            &[Low, Medium, High, XHigh, Max]
        );
        assert_eq!(
            supported_effort_levels_for_model("claude-x", Some("openai")),
            &[Low, Medium, High, XHigh]
        );
        assert_eq!(
            supported_effort_levels_for_model("gpt-5", Some("gemini")),
            &[Minimal, Low, Medium, High]
        );
        assert_eq!(
            supported_effort_levels_for_model("gpt-5", Some("ollama")),
            &[Low, Medium, High, Max]
        );
        assert!(is_self_hosted_model("gpt-5", Some("vllm")));
        assert!(!is_self_hosted_model("gpt-5", Some("openai")));
        assert!(is_self_hosted_model("unknown-model", None));
        assert!(!is_self_hosted_model("claude-x", None));
    }
    #[test]
    fn quotas_and_support() {
        assert_eq!(resolve_self_hosted_quotas(Minimal), (Some(512), Some(4096)));
        assert_eq!(resolve_self_hosted_quotas(Low), (Some(1024), Some(8192)));
        assert_eq!(
            resolve_self_hosted_quotas(Medium),
            (Some(4096), Some(16384))
        );
        assert_eq!(resolve_self_hosted_quotas(High), (Some(8192), Some(32768)));
        assert_eq!(
            resolve_self_hosted_quotas(XHigh),
            (Some(16384), Some(49152))
        );
        assert_eq!(resolve_self_hosted_quotas(Max), (None, None));
        assert!(is_effort_supported("claude-x", None, Max));
        assert!(!is_effort_supported("gpt-5", None, Max));
        assert!(is_effort_supported("gemini-2.5", None, Minimal));
        assert_eq!(
            format_supported_levels("gpt-5", None),
            "low, medium, high, xhigh"
        );
    }
}
