//! Server-side telemetry initialization and Langfuse v4 OTLP export.
//!
//! When `LANGFUSE_PUBLIC_KEY` and `LANGFUSE_SECRET_KEY` are set, this module
//! initializes the OTLP exporter and exports spans to Langfuse. Otherwise,
//! it falls back to standard `tracing_subscriber::fmt()` output.

use std::env;

use hyperinfer_client::{
    init_langfuse_telemetry_with_fmt, normalize_langfuse_otlp_endpoint, set_gen_ai_attributes,
    set_gen_ai_response, set_gen_ai_response_model, set_gen_ai_usage,
    set_langfuse_observation_context, set_langfuse_redacted_io, shutdown_telemetry,
    LangfuseObservationContext,
};
use tracing_subscriber::EnvFilter;

/// Configuration parsed from Langfuse environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LangfuseEnvConfig {
    pub public_key: String,
    pub secret_key: String,
    pub host: Option<String>,
}

/// Parse Langfuse configuration from provided values.
///
/// Returns `Some` only if both `public_key` and `secret_key` are non-empty
/// after trimming. `host` is `Some` only if non-empty after trimming.
pub fn langfuse_env_config_from_vars(
    public_key: Option<String>,
    secret_key: Option<String>,
    host: Option<String>,
) -> Option<LangfuseEnvConfig> {
    let pk = public_key?.trim().to_string();
    let sk = secret_key?.trim().to_string();
    if pk.is_empty() || sk.is_empty() {
        return None;
    }
    let h = host.map(|h| h.trim().to_string()).filter(|h| !h.is_empty());
    Some(LangfuseEnvConfig {
        public_key: pk,
        secret_key: sk,
        host: h,
    })
}

/// Load Langfuse configuration from environment variables.
pub fn load_langfuse_env_config() -> Option<LangfuseEnvConfig> {
    langfuse_env_config_from_vars(
        env::var("LANGFUSE_PUBLIC_KEY").ok(),
        env::var("LANGFUSE_SECRET_KEY").ok(),
        env::var("LANGFUSE_HOST").ok(),
    )
}

/// Initialize server tracing.
///
/// If Langfuse credentials are present, initializes OTLP export to Langfuse.
/// Otherwise, initializes standard fmt tracing.
///
/// Returns `true` if OTLP export is enabled (caller should call
/// `shutdown_server_tracing()` on exit), `false` otherwise.
pub fn init_server_tracing() -> bool {
    if let Some(cfg) = load_langfuse_env_config() {
        match init_langfuse_telemetry_with_fmt(
            &cfg.public_key,
            &cfg.secret_key,
            cfg.host.as_deref(),
        ) {
            Ok(()) => {
                tracing::info!(
                    endpoint = %normalize_langfuse_otlp_endpoint(cfg.host.as_deref()),
                    "Langfuse v4 OTLP tracing enabled"
                );
                return true;
            }
            Err(e) => {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(
                        EnvFilter::try_from_default_env()
                            .unwrap_or_else(|_| EnvFilter::new("info")),
                    )
                    .try_init();
                tracing::warn!("Failed to initialize Langfuse v4 OTLP tracing: {e}");
                return false;
            }
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();
    false
}

/// Shut down server tracing (flush OTLP exporter).
pub fn shutdown_server_tracing() {
    shutdown_telemetry();
}

/// Attributes for recording a proxy span.
pub struct ProxySpanAttributes<'a> {
    pub provider: &'a str,
    pub request_model: &'a str,
    pub response_model: Option<&'a str>,
    pub operation: &'a str,
    pub team_id: &'a str,
    pub api_key_id: &'a str,
    pub deployment_id: &'a str,
    pub is_fallback: bool,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub response_id: Option<&'a str>,
    pub finish_reason: Option<&'a str>,
    pub input_preview: Option<&'a str>,
    pub output_preview: Option<&'a str>,
}

/// Record proxy span attributes on an existing span.
///
/// This sets GenAI semantic convention attributes, Langfuse observation
/// context, and optionally redacted input/output previews.
pub fn record_proxy_span_attributes(
    span: &tracing::Span,
    attrs: &ProxySpanAttributes<'_>,
    redactor: Option<&hyperinfer_core::RedactionPlugin>,
) {
    set_gen_ai_attributes(span, attrs.provider, attrs.request_model, attrs.operation);
    set_gen_ai_usage(span, attrs.input_tokens, attrs.output_tokens);

    if attrs.response_id.is_some() || attrs.finish_reason.is_some() {
        set_gen_ai_response(
            span,
            attrs.response_id.unwrap_or(""),
            attrs.finish_reason.unwrap_or("unknown"),
        );
    }

    if let Some(m) = attrs.response_model {
        set_gen_ai_response_model(span, m);
    }

    set_langfuse_observation_context(
        span,
        &LangfuseObservationContext {
            observation_type: Some("generation".to_string()),
            team_id: Some(attrs.team_id.to_string()),
            api_key_id: Some(attrs.api_key_id.to_string()),
            deployment_id: Some(attrs.deployment_id.to_string()),
            cache_hit: Some(false),
            is_fallback: Some(attrs.is_fallback),
            ..Default::default()
        },
    );

    if attrs.input_preview.is_some() || attrs.output_preview.is_some() {
        set_langfuse_redacted_io(span, attrs.input_preview, attrs.output_preview, redactor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn langfuse_env_config_from_vars_missing_keys() {
        assert!(langfuse_env_config_from_vars(None, Some("sk".into()), None).is_none());
        assert!(langfuse_env_config_from_vars(Some("pk".into()), None, None).is_none());
        assert!(langfuse_env_config_from_vars(None, None, None).is_none());
    }

    #[test]
    fn langfuse_env_config_from_vars_empty_or_whitespace() {
        assert!(langfuse_env_config_from_vars(Some("".into()), Some("sk".into()), None).is_none());
        assert!(langfuse_env_config_from_vars(Some("pk".into()), Some("".into()), None).is_none());
        assert!(
            langfuse_env_config_from_vars(Some("  ".into()), Some("sk".into()), None).is_none()
        );
        assert!(
            langfuse_env_config_from_vars(Some("pk".into()), Some("  ".into()), None).is_none()
        );
    }

    #[test]
    fn langfuse_env_config_from_vars_valid_without_host() {
        let cfg = langfuse_env_config_from_vars(Some("pk".into()), Some("sk".into()), None)
            .expect("should parse");
        assert_eq!(cfg.public_key, "pk");
        assert_eq!(cfg.secret_key, "sk");
        assert!(cfg.host.is_none());
    }

    #[test]
    fn langfuse_env_config_from_vars_valid_with_host() {
        let cfg = langfuse_env_config_from_vars(
            Some("pk".into()),
            Some("sk".into()),
            Some("https://custom.langfuse.com".into()),
        )
        .expect("should parse");
        assert_eq!(cfg.public_key, "pk");
        assert_eq!(cfg.secret_key, "sk");
        assert_eq!(cfg.host, Some("https://custom.langfuse.com".into()));
    }

    #[test]
    fn langfuse_env_config_from_vars_trims_values() {
        let cfg = langfuse_env_config_from_vars(
            Some("  pk  ".into()),
            Some("  sk  ".into()),
            Some("  https://host.com  ".into()),
        )
        .expect("should parse");
        assert_eq!(cfg.public_key, "pk");
        assert_eq!(cfg.secret_key, "sk");
        assert_eq!(cfg.host, Some("https://host.com".into()));
    }

    #[test]
    fn langfuse_env_config_from_vars_empty_host_becomes_none() {
        let cfg =
            langfuse_env_config_from_vars(Some("pk".into()), Some("sk".into()), Some("  ".into()))
                .expect("should parse");
        assert!(cfg.host.is_none());
    }

    #[test]
    fn record_proxy_span_attributes_no_panic_without_redactor() {
        let span = tracing::info_span!("test.span");
        let attrs = ProxySpanAttributes {
            provider: "openai",
            request_model: "gpt-4",
            response_model: Some("gpt-4"),
            operation: "chat",
            team_id: "team-1",
            api_key_id: "key-1",
            deployment_id: "dep-1",
            is_fallback: false,
            input_tokens: 10,
            output_tokens: 20,
            response_id: Some("resp-1"),
            finish_reason: Some("stop"),
            input_preview: Some("Hello"),
            output_preview: Some("Hi there"),
        };
        record_proxy_span_attributes(&span, &attrs, None);
    }

    #[test]
    fn record_proxy_span_attributes_no_panic_with_redactor() {
        let span = tracing::info_span!("test.span");
        let redactor = hyperinfer_core::RedactionPlugin::with_defaults();
        let attrs = ProxySpanAttributes {
            provider: "openai",
            request_model: "gpt-4",
            response_model: Some("gpt-4"),
            operation: "chat",
            team_id: "team-1",
            api_key_id: "key-1",
            deployment_id: "dep-1",
            is_fallback: false,
            input_tokens: 10,
            output_tokens: 20,
            response_id: Some("resp-1"),
            finish_reason: Some("stop"),
            input_preview: Some("Hello"),
            output_preview: Some("Hi there"),
        };
        record_proxy_span_attributes(&span, &attrs, Some(&redactor));
    }

    #[test]
    fn record_proxy_span_attributes_minimal() {
        let span = tracing::info_span!("test.span");
        let attrs = ProxySpanAttributes {
            provider: "openai",
            request_model: "gpt-4",
            response_model: None,
            operation: "chat",
            team_id: "team-1",
            api_key_id: "key-1",
            deployment_id: "dep-1",
            is_fallback: false,
            input_tokens: 0,
            output_tokens: 0,
            response_id: None,
            finish_reason: None,
            input_preview: None,
            output_preview: None,
        };
        record_proxy_span_attributes(&span, &attrs, None);
    }
}
