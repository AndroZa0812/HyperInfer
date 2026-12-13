/// Shared reserved-header logic for all providers.
///
/// reqwest's `RequestBuilder::header()` appends rather than replaces, so if a
/// caller passes an extra header that the provider also sets (e.g. `Authorization`
/// or `x-api-key`), the upstream receives duplicate headers. We drop any
/// caller-supplied header that the provider sets itself.
///
/// This module defines the universal set of headers that should never be
/// forwarded as "extra" headers, regardless of provider. Each provider adds
/// its own provider-specific reserved headers on top of this.
///
/// Returns true if the given header name is universally reserved and should
/// not be forwarded as an extra header to any provider.
///
/// This includes:
/// - Authentication headers (Authorization, Proxy-Authorization)
/// - Content headers (Content-Type, Content-Length)
/// - Transfer headers (Transfer-Encoding, Connection)
/// - Host header
/// - Cookie headers
/// - Accept headers (provider sets these)
/// - User-Agent (provider sets this)
pub fn is_universally_reserved_header(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "content-type"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "host"
            | "cookie"
            | "set-cookie"
            | "accept"
            | "accept-encoding"
            | "user-agent"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_universally_reserved_headers() {
        assert!(is_universally_reserved_header("Authorization"));
        assert!(is_universally_reserved_header("authorization"));
        assert!(is_universally_reserved_header("HOST"));
        assert!(is_universally_reserved_header("Content-Type"));
        assert!(is_universally_reserved_header("content-length"));
        assert!(is_universally_reserved_header("Transfer-Encoding"));
        assert!(is_universally_reserved_header("Connection"));
        assert!(is_universally_reserved_header("Cookie"));
        assert!(is_universally_reserved_header("Set-Cookie"));
        assert!(is_universally_reserved_header("Accept"));
        assert!(is_universally_reserved_header("Accept-Encoding"));
        assert!(is_universally_reserved_header("User-Agent"));
        assert!(is_universally_reserved_header("Proxy-Authorization"));
    }

    #[test]
    fn test_non_reserved_headers() {
        assert!(!is_universally_reserved_header("x-custom"));
        assert!(!is_universally_reserved_header("X-Request-Id"));
        assert!(!is_universally_reserved_header("anthropic-beta"));
        assert!(!is_universally_reserved_header("x-goog-api-version"));
    }
}
