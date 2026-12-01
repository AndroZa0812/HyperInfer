use super::*;
use crate::types::{ChatMessage, MessageRole};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn spawn_mock_http_server(
    response: String,
    delay: Option<Duration>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = tokio::io::BufStream::new(stream);
        let mut buf = [0u8; 8192];
        let mut total = 0;
        loop {
            match stream.read(&mut buf[total..]).await {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        // Parse Content-Length from headers
        let header_str = String::from_utf8_lossy(&buf[..total]);
        let content_length = header_str
            .lines()
            .find(|l| l.to_lowercase().starts_with("content-length:"))
            .and_then(|l| {
                l.split(':')
                    .nth(1)
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        // Only read remaining body bytes not already in buf
        let header_end = buf[..total]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(total);
        let already_read = total - header_end;
        let remaining = content_length.saturating_sub(already_read);
        if remaining > 0 {
            let mut body_buf = vec![0u8; remaining];
            stream.read_exact(&mut body_buf).await.unwrap();
        }
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let full_response = format!("{}Connection: close\r\n\r\n", response);
        stream.write_all(full_response.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        stream.shutdown().await.unwrap();
    });

    (addr, handle)
}

#[tokio::test]
async fn test_naive_tokenizer_prompt() {
    let tokenizer = NaiveTokenizer;
    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "Hello world".to_string(),
    };
    let result = tokenizer.count_tokens(&input).await.unwrap();
    assert_eq!(result.source, TokenizerSource::Naive);
    assert_eq!(result.count, 3);
}

#[tokio::test]
async fn test_naive_tokenizer_empty() {
    let tokenizer = NaiveTokenizer;
    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "".to_string(),
    };
    let result = tokenizer.count_tokens(&input).await.unwrap();
    assert_eq!(result.count, 0);
}

#[tokio::test]
async fn test_naive_tokenizer_messages() {
    let tokenizer = NaiveTokenizer;
    let input = TokenCountInput::Messages {
        model: "test".to_string(),
        messages: vec![
            ChatMessage {
                role: MessageRole::User,
                content: "Hi".to_string(),
                content_parts: None,
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Assistant,
                content: "Hello!".to_string(),
                content_parts: None,
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ],
    };
    let result = tokenizer.count_tokens(&input).await.unwrap();
    assert_eq!(result.count, 11);
}

#[tokio::test]
async fn test_openai_tokenizer_prompt() {
    let tokenizer = OpenAiTokenizer;
    let input = TokenCountInput::Prompt {
        model: "gpt-4".to_string(),
        text: "Hello world".to_string(),
    };
    let result = tokenizer.count_tokens(&input).await.unwrap();
    assert_eq!(result.source, TokenizerSource::OpenAi);
    assert!(result.count > 0);
}

#[tokio::test]
async fn test_openai_tokenizer_cjk() {
    let tokenizer = OpenAiTokenizer;
    let input = TokenCountInput::Prompt {
        model: "gpt-4".to_string(),
        text: "你好世界".to_string(),
    };
    let result = tokenizer.count_tokens(&input).await.unwrap();
    assert_eq!(result.count, 4);
}

#[tokio::test]
async fn test_openai_tokenizer_messages() {
    let tokenizer = OpenAiTokenizer;
    let input = TokenCountInput::Messages {
        model: "gpt-4".to_string(),
        messages: vec![ChatMessage {
            role: MessageRole::User,
            content: "Hello".to_string(),
            content_parts: None,
            name: None,
            tool_calls: None,
            tool_call_id: None,
        }],
    };
    let result = tokenizer.count_tokens(&input).await.unwrap();
    assert_eq!(result.count, 8);
}

#[test]
fn test_tokenizer_config_from_metadata() {
    let metadata = serde_json::json!({
        "tokenizer": {
            "kind": "provider",
            "endpoint": "http://localhost:8000",
            "protocol": "vllm",
            "timeout_ms": 2000,
            "enabled": true
        }
    });
    let config = TokenizerConfig::from_metadata(Some(&metadata));
    assert_eq!(config.kind, TokenizerSource::Provider);
    assert_eq!(config.endpoint, Some("http://localhost:8000".to_string()));
    assert_eq!(config.protocol, TokenizerProtocol::Vllm);
    assert_eq!(config.timeout_ms, 2000);
    assert!(config.enabled);
}

#[test]
fn test_tokenizer_config_default() {
    let config = TokenizerConfig::from_metadata(None);
    assert_eq!(config.kind, TokenizerSource::OpenAi);
    assert_eq!(config.endpoint, None);
    assert_eq!(config.protocol, TokenizerProtocol::Auto);
    assert_eq!(config.timeout_ms, 1500);
    assert!(!config.enabled);
}

#[test]
fn test_resolve_tokenize_url_vllm() {
    let url = ProviderTokenizer::resolve_tokenize_url(
        "http://localhost:8000/v1",
        TokenizerProtocol::Vllm,
        "test-model",
    );
    assert_eq!(url, "http://localhost:8000/tokenize");
}

#[test]
fn test_resolve_tokenize_url_llamacpp() {
    let url = ProviderTokenizer::resolve_tokenize_url(
        "http://localhost:8080",
        TokenizerProtocol::LlamaCpp,
        "test-model",
    );
    assert_eq!(url, "http://localhost:8080/tokenize");
}

#[test]
fn test_resolve_tokenize_url_anthropic() {
    let url = ProviderTokenizer::resolve_tokenize_url(
        "https://api.anthropic.com",
        TokenizerProtocol::Anthropic,
        "claude-3",
    );
    assert_eq!(url, "https://api.anthropic.com/v1/messages/count_tokens");
}

#[test]
fn test_resolve_tokenize_url_gemini() {
    let url = ProviderTokenizer::resolve_tokenize_url(
        "https://generativelanguage.googleapis.com",
        TokenizerProtocol::Gemini,
        "gemini-1.5-pro",
    );
    assert_eq!(
        url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-1.5-pro:countTokens"
    );
}

#[tokio::test]
async fn test_fallback_naive_config() {
    let config = TokenizerConfig {
        kind: TokenizerSource::Naive,
        endpoint: None,
        protocol: TokenizerProtocol::Auto,
        timeout_ms: 1500,
        enabled: false,
    };

    let fallback = FallbackTokenizer::new(config, None);

    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "Hello world".to_string(),
    };

    let result = fallback.count_tokens(&input).await;
    assert_eq!(result.source, TokenizerSource::Naive);
    assert_eq!(result.count, 3);
}

#[tokio::test]
async fn test_fallback_vllm_provider_and_cache() {
    let body = r#"{"count":42,"tokens":[1,2,3],"max_model_len":32768}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );

    let (addr, handle) = spawn_mock_http_server(response, None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let config = TokenizerConfig {
        kind: TokenizerSource::Provider,
        endpoint: Some(format!("http://{}", addr)),
        protocol: TokenizerProtocol::Vllm,
        timeout_ms: 1500,
        enabled: true,
    };

    let provider = ProviderTokenizer::new(
        format!("http://{}", addr),
        TokenizerProtocol::Vllm,
        None,
        Duration::from_millis(1500),
    );
    let fallback = FallbackTokenizer::new(config, Some(provider));

    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "Hello world".to_string(),
    };

    let result1 = fallback.count_tokens(&input).await;
    assert_eq!(result1.source, TokenizerSource::Provider);
    assert_eq!(result1.count, 42);
    assert_eq!(result1.max_model_len, Some(32768));
    assert!(!result1.cached);

    let result2 = fallback.count_tokens(&input).await;
    assert_eq!(result2.source, TokenizerSource::Provider);
    assert_eq!(result2.count, 42);
    assert!(result2.cached);
    handle.await.unwrap();
}

#[tokio::test]
async fn test_fallback_llamacpp_provider() {
    let body = r#"{"tokens":[10,20,30,40,50]}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );

    let (addr, handle) = spawn_mock_http_server(response, None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let config = TokenizerConfig {
        kind: TokenizerSource::Provider,
        endpoint: Some(format!("http://{}", addr)),
        protocol: TokenizerProtocol::LlamaCpp,
        timeout_ms: 1500,
        enabled: true,
    };

    let provider = ProviderTokenizer::new(
        format!("http://{}", addr),
        TokenizerProtocol::LlamaCpp,
        None,
        Duration::from_millis(1500),
    );
    let fallback = FallbackTokenizer::new(config, Some(provider));

    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "Hello world".to_string(),
    };

    let result = fallback.count_tokens(&input).await;
    assert_eq!(result.source, TokenizerSource::Provider);
    assert_eq!(result.count, 5);
    handle.await.unwrap();
}

#[tokio::test]
async fn test_fallback_provider_error_degrades_to_openai() {
    let response = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n";

    let (addr, handle) = spawn_mock_http_server(response.to_string(), None).await;

    let config = TokenizerConfig {
        kind: TokenizerSource::Provider,
        endpoint: Some(format!("http://{}", addr)),
        protocol: TokenizerProtocol::Vllm,
        timeout_ms: 1500,
        enabled: true,
    };

    let provider = ProviderTokenizer::new(
        format!("http://{}", addr),
        TokenizerProtocol::Vllm,
        None,
        Duration::from_millis(1500),
    );
    let fallback = FallbackTokenizer::new(config, Some(provider));

    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "Hello world".to_string(),
    };

    let result = fallback.count_tokens(&input).await;
    assert_eq!(result.source, TokenizerSource::OpenAi);
    assert!(result.count > 0);
    handle.await.unwrap();
}

#[tokio::test]
async fn test_fallback_provider_timeout_degrades_to_openai() {
    let response = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n";

    let (addr, handle) =
        spawn_mock_http_server(response.to_string(), Some(Duration::from_millis(300))).await;

    let config = TokenizerConfig {
        kind: TokenizerSource::Provider,
        endpoint: Some(format!("http://{}", addr)),
        protocol: TokenizerProtocol::Vllm,
        timeout_ms: 80,
        enabled: true,
    };

    let provider = ProviderTokenizer::new(
        format!("http://{}", addr),
        TokenizerProtocol::Vllm,
        None,
        Duration::from_millis(80),
    );
    let fallback = FallbackTokenizer::new(config, Some(provider));

    let input = TokenCountInput::Prompt {
        model: "test".to_string(),
        text: "Hello world".to_string(),
    };

    let result = fallback.count_tokens(&input).await;
    assert_eq!(result.source, TokenizerSource::OpenAi);
    assert!(result.count > 0);
    handle.await.unwrap();
}

#[tokio::test]
async fn test_fallback_cache_key_no_collision_different_roles() {
    let config = TokenizerConfig {
        kind: TokenizerSource::Naive,
        endpoint: None,
        protocol: TokenizerProtocol::Auto,
        timeout_ms: 1500,
        enabled: false,
    };

    let fallback = FallbackTokenizer::new(config, None);

    // Two inputs with identical concatenated text but different role assignments
    let input1 = TokenCountInput::Messages {
        model: "test".to_string(),
        messages: vec![
            ChatMessage {
                role: MessageRole::User,
                content: "Hello".to_string(),
                content_parts: None,
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Assistant,
                content: "World".to_string(),
                content_parts: None,
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ],
    };

    let input2 = TokenCountInput::Messages {
        model: "test".to_string(),
        messages: vec![
            ChatMessage {
                role: MessageRole::Assistant,
                content: "Hello".to_string(),
                content_parts: None,
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::User,
                content: "World".to_string(),
                content_parts: None,
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ],
    };

    // First call populates cache
    let result1 = fallback.count_tokens(&input1).await;
    assert!(!result1.cached);

    // Second call with different roles should NOT hit cache
    let result2 = fallback.count_tokens(&input2).await;
    assert!(!result2.cached);

    // Third call with same roles as first should hit cache
    let result3 = fallback.count_tokens(&input1).await;
    assert!(result3.cached);
}
