use hyperinfer_core::types::{Config, Provider};
use tracing::warn;

pub struct Router {
    model_aliases: std::collections::HashMap<String, (String, Option<Provider>)>,
    default_provider: Option<Provider>,
}

impl Router {
    pub fn new(_rules: Vec<hyperinfer_core::types::RoutingRule>) -> Self {
        Self {
            model_aliases: std::collections::HashMap::new(),
            default_provider: None,
        }
    }

    pub fn with_aliases(mut self, aliases: std::collections::HashMap<String, String>) -> Self {
        self.model_aliases = aliases
            .into_iter()
            .filter_map(|(alias, target)| match Self::parse_target_model(&target) {
                Ok((model, provider)) => Some((alias, (model, provider))),
                Err(err) => {
                    warn!("Invalid alias '{}': {}", alias, err);
                    None
                }
            })
            .collect();
        self
    }

    pub fn with_default_provider(mut self, provider: Option<Provider>) -> Self {
        self.default_provider = provider;
        self
    }

    fn parse_target_model(target: &str) -> Result<(String, Option<Provider>), String> {
        if target.trim().is_empty() {
            return Err("Empty target model string".to_string());
        }
        if let Some(slash_pos) = target.find('/') {
            let provider_str = &target[..slash_pos];
            let model_str = &target[slash_pos + 1..];
            if model_str.trim().is_empty() {
                return Err("Empty model name after '/'".to_string());
            }
            let provider = Provider::parse(provider_str)?;
            Ok((model_str.to_string(), Some(provider)))
        } else {
            Ok((target.to_string(), None))
        }
    }

    fn infer_provider(model: &str) -> Option<Provider> {
        if model.starts_with("gpt-") || model.starts_with("o1-") || model.starts_with("o3-") {
            Some(Provider::OpenAI)
        } else if model.starts_with("claude-") {
            Some(Provider::Anthropic)
        } else if model.starts_with("gemini-") {
            Some(Provider::Gemini)
        } else {
            None
        }
    }

    fn resolve_provider(&self, explicit: Option<Provider>, model: &str) -> Option<Provider> {
        if let Some(provider) = explicit {
            return Some(provider);
        }
        Self::infer_provider(model).or(self.default_provider.clone())
    }

    pub fn resolve(&self, model: &str, config: &Config) -> Option<(String, Provider)> {
        // FIRST: check model aliases
        if let Some((target_model, explicit_provider)) = self.model_aliases.get(model) {
            let provider = self.resolve_provider(explicit_provider.clone(), target_model)?;
            return Some((target_model.clone(), provider));
        }

        // SECOND: explicit provider prefix (e.g., "llama/my-model" or "custom/org/model")
        if model.contains('/') && !model.starts_with('/') {
            let (target_model, explicit_provider) = Self::parse_target_model(model).ok()?;
            let explicit_provider = explicit_provider?;
            match &explicit_provider {
                Provider::OpenAI
                | Provider::Anthropic
                | Provider::Gemini
                | Provider::Antigravity
                | Provider::Other => {
                    return Some((target_model, explicit_provider));
                }
                Provider::Custom(name) => {
                    if config.api_keys.contains_key(name.as_str())
                        || self.default_provider.as_ref() == Some(&explicit_provider)
                    {
                        return Some((target_model, explicit_provider));
                    }
                    // Slash-containing model ID like "org/model" intended for default_provider
                    if let Some(default_provider) = self.default_provider.clone() {
                        return Some((model.to_string(), default_provider));
                    }
                    return None;
                }
            }
        }

        // THIRD: no '/' - use inference or default
        let provider = self.resolve_provider(None, model)?;
        Some((model.to_string(), provider))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn create_test_config() -> Config {
        Config {
            api_keys: HashMap::new(),
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        }
    }

    #[test]
    fn test_router_new() {
        let router = Router::new(vec![]);
        assert_eq!(router.model_aliases.len(), 0);
        assert_eq!(router.default_provider, None);
    }

    #[test]
    fn test_router_with_default_provider() {
        let router = Router::new(vec![]).with_default_provider(Some(Provider::OpenAI));
        assert_eq!(router.default_provider, Some(Provider::OpenAI));
    }

    #[test]
    fn test_parse_target_model_with_provider() {
        let result = Router::parse_target_model("openai/gpt-4").unwrap();
        assert_eq!(result.0, "gpt-4");
        assert_eq!(result.1, Some(Provider::OpenAI));

        let result = Router::parse_target_model("anthropic/claude-3").unwrap();
        assert_eq!(result.0, "claude-3");
        assert_eq!(result.1, Some(Provider::Anthropic));
    }

    #[test]
    fn test_parse_target_model_without_provider() {
        let result = Router::parse_target_model("gpt-4").unwrap();
        assert_eq!(result.0, "gpt-4");
        assert_eq!(result.1, None);
    }

    #[test]
    fn test_parse_target_model_custom_provider() {
        let result = Router::parse_target_model("llama/model").unwrap();
        assert_eq!(result.0, "model");
        assert_eq!(result.1, Some(Provider::Custom("llama".to_string())));
    }

    #[test]
    fn test_parse_target_model_empty_provider() {
        let result = Router::parse_target_model("/model");
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .contains("Provider name cannot be empty"));
    }

    #[test]
    fn test_infer_provider_gpt() {
        assert_eq!(Router::infer_provider("gpt-4"), Some(Provider::OpenAI));
        assert_eq!(
            Router::infer_provider("gpt-3.5-turbo"),
            Some(Provider::OpenAI)
        );
    }

    #[test]
    fn test_infer_provider_o1() {
        assert_eq!(Router::infer_provider("o1-preview"), Some(Provider::OpenAI));
        assert_eq!(Router::infer_provider("o1-mini"), Some(Provider::OpenAI));
    }

    #[test]
    fn test_infer_provider_o3() {
        assert_eq!(Router::infer_provider("o3-mini"), Some(Provider::OpenAI));
    }

    #[test]
    fn test_infer_provider_claude() {
        assert_eq!(
            Router::infer_provider("claude-3-opus"),
            Some(Provider::Anthropic)
        );
        assert_eq!(
            Router::infer_provider("claude-2"),
            Some(Provider::Anthropic)
        );
    }

    #[test]
    fn test_infer_provider_unknown() {
        assert_eq!(Router::infer_provider("unknown-model"), None);
        assert_eq!(Router::infer_provider("llama-2"), None);
    }

    #[test]
    fn test_with_aliases_valid() {
        let mut aliases = HashMap::new();
        aliases.insert("my-gpt".to_string(), "openai/gpt-4".to_string());
        aliases.insert("my-claude".to_string(), "anthropic/claude-3".to_string());

        let router = Router::new(vec![]).with_aliases(aliases);
        assert_eq!(router.model_aliases.len(), 2);
    }

    #[test]
    fn test_with_aliases_custom_provider_valid() {
        let mut aliases = HashMap::new();
        aliases.insert("valid".to_string(), "openai/gpt-4".to_string());
        aliases.insert("custom".to_string(), "llama/model".to_string());

        let router = Router::new(vec![]).with_aliases(aliases);
        assert_eq!(router.model_aliases.len(), 2);
        assert!(router.model_aliases.contains_key("valid"));
        assert!(router.model_aliases.contains_key("custom"));
    }

    #[test]
    fn test_resolve_with_alias() {
        let mut aliases = HashMap::new();
        aliases.insert("my-model".to_string(), "openai/gpt-4".to_string());

        let router = Router::new(vec![]).with_aliases(aliases);
        let config = create_test_config();

        let result = router.resolve("my-model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "gpt-4");
        assert_eq!(provider, Provider::OpenAI);
    }

    #[test]
    fn test_resolve_with_inference() {
        let router = Router::new(vec![]);
        let config = create_test_config();

        let result = router.resolve("gpt-4", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "gpt-4");
        assert_eq!(provider, Provider::OpenAI);

        let result = router.resolve("claude-3", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "claude-3");
        assert_eq!(provider, Provider::Anthropic);
    }

    #[test]
    fn test_resolve_with_default_provider() {
        let router = Router::new(vec![]).with_default_provider(Some(Provider::OpenAI));
        let config = create_test_config();

        let result = router.resolve("unknown-model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "unknown-model");
        assert_eq!(provider, Provider::OpenAI);
    }

    #[test]
    fn test_resolve_no_match() {
        let router = Router::new(vec![]);
        let config = create_test_config();

        let result = router.resolve("unknown-model", &config);
        assert!(result.is_none());
    }

    #[test]
    fn test_resolve_alias_without_explicit_provider() {
        let mut aliases = HashMap::new();
        aliases.insert("my-gpt".to_string(), "gpt-4".to_string());

        let router = Router::new(vec![]).with_aliases(aliases);
        let config = create_test_config();

        let result = router.resolve("my-gpt", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "gpt-4");
        assert_eq!(provider, Provider::OpenAI);
    }

    #[test]
    fn test_resolve_alias_with_default_provider() {
        let mut aliases = HashMap::new();
        aliases.insert("my-model".to_string(), "custom-model".to_string());

        let router = Router::new(vec![])
            .with_aliases(aliases)
            .with_default_provider(Some(Provider::Anthropic));
        let config = create_test_config();

        let result = router.resolve("my-model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "custom-model");
        assert_eq!(provider, Provider::Anthropic);
    }

    #[test]
    fn test_resolve_custom_provider_explicit() {
        let mut api_keys = HashMap::new();
        api_keys.insert("llama".to_string(), "key-llama".to_string());
        let config = Config {
            api_keys,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        };

        let router = Router::new(vec![]);
        let result = router.resolve("llama/my-model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "my-model");
        assert_eq!(provider, Provider::Custom("llama".to_string()));
    }

    #[test]
    fn test_resolve_custom_provider_case_sensitive() {
        let mut api_keys = HashMap::new();
        api_keys.insert("llama".to_string(), "key-llama".to_string());
        let config = Config {
            api_keys,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        };

        let router = Router::new(vec![]);
        // Custom provider names are case-sensitive for api_keys lookup
        let result = router.resolve("llama/my-model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "my-model");
        assert_eq!(provider, Provider::Custom("llama".to_string()));

        // "LLAMA" (uppercase) should NOT match "llama" in api_keys
        let result = router.resolve("LLAMA/my-model", &config);
        assert!(result.is_none());

        // But "MyLlama" works if registered in api_keys
        let mut api_keys2 = HashMap::new();
        api_keys2.insert("MyLlama".to_string(), "key-myllama".to_string());
        let config2 = Config {
            api_keys: api_keys2,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        };
        let result = router.resolve("MyLlama/my-model", &config2);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "my-model");
        assert_eq!(provider, Provider::Custom("MyLlama".to_string()));
    }

    #[test]
    fn test_resolve_custom_provider_default() {
        let mut api_keys = HashMap::new();
        api_keys.insert("llama".to_string(), "key-llama".to_string());
        let config = Config {
            api_keys,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: Some(Provider::Custom("llama".to_string())),
        };

        let router =
            Router::new(vec![]).with_default_provider(Some(Provider::Custom("llama".to_string())));
        let result = router.resolve("my-model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "my-model");
        assert_eq!(provider, Provider::Custom("llama".to_string()));
    }

    #[test]
    fn test_resolve_custom_provider_not_in_api_keys() {
        let config = Config {
            api_keys: HashMap::new(),
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        };

        let router = Router::new(vec![]);
        let result = router.resolve("unknown/my-model", &config);
        assert!(result.is_none());
    }

    #[test]
    fn test_resolve_custom_provider_alias() {
        let mut api_keys = HashMap::new();
        api_keys.insert("llama".to_string(), "key-llama".to_string());
        let config = Config {
            api_keys,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        };

        let mut aliases = HashMap::new();
        aliases.insert("my-llama".to_string(), "llama/my-model".to_string());
        let router = Router::new(vec![]).with_aliases(aliases);
        let result = router.resolve("my-llama", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "my-model");
        assert_eq!(provider, Provider::Custom("llama".to_string()));
    }

    #[test]
    fn test_resolve_priority_explicit_over_inference() {
        let mut aliases = HashMap::new();
        // Map a gpt-like name to anthropic explicitly
        aliases.insert("gpt-custom".to_string(), "anthropic/claude-3".to_string());

        let router = Router::new(vec![]).with_aliases(aliases);
        let config = create_test_config();

        let result = router.resolve("gpt-custom", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "claude-3");
        assert_eq!(provider, Provider::Anthropic);
    }

    #[test]
    fn test_parse_target_model_custom() {
        let (model, provider) = Router::parse_target_model("custom/org/model").unwrap();
        assert_eq!(model, "org/model");
        assert_eq!(provider, Some(Provider::Custom("custom".to_string())));
    }

    #[test]
    fn test_parse_target_model_empty_model() {
        assert!(Router::parse_target_model("llama/").is_err());
    }

    #[test]
    fn test_parse_target_model_empty_string() {
        assert!(Router::parse_target_model("").is_err());
    }

    #[test]
    fn test_resolve_custom_provider_with_api_key() {
        let mut api_keys = HashMap::new();
        api_keys.insert("custom".to_string(), "key-custom".to_string());
        let config = Config {
            api_keys,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        };

        let router = Router::new(vec![]);
        let result = router.resolve("custom/org/model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "org/model");
        assert_eq!(provider, Provider::Custom("custom".to_string()));
    }

    #[test]
    fn test_resolve_slash_model_with_default_custom_provider() {
        let mut api_keys = HashMap::new();
        api_keys.insert("vllm".to_string(), "key-vllm".to_string());
        let config = Config {
            api_keys,
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: Some(Provider::Custom("vllm".to_string())),
        };

        let router =
            Router::new(vec![]).with_default_provider(Some(Provider::Custom("vllm".to_string())));
        let result = router.resolve("org/model", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "org/model");
        assert_eq!(provider, Provider::Custom("vllm".to_string()));
    }

    #[test]
    fn test_resolve_empty_model_after_slash() {
        let config = create_test_config();
        let router = Router::new(vec![]);
        let result = router.resolve("llama/", &config);
        assert!(result.is_none());
    }

    #[test]
    fn test_resolve_empty_provider_before_slash() {
        let config = create_test_config();
        let router = Router::new(vec![]);
        let result = router.resolve("/model", &config);
        assert!(result.is_none());
    }

    #[test]
    fn test_resolve_leading_slash_model_path() {
        let config = Config {
            api_keys: HashMap::new(),
            routing_rules: vec![],
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: Some(Provider::Other),
        };
        let router = Router::new(vec![]).with_default_provider(Some(Provider::Other));
        let result = router.resolve("/mnt/models/qwen.gguf", &config);
        assert!(result.is_some());
        let (model, provider) = result.unwrap();
        assert_eq!(model, "/mnt/models/qwen.gguf");
        assert_eq!(provider, Provider::Other);
    }
}
