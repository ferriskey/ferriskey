use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::HeaderMap;
use ferriskey_core::domain::authentication::ports::SessionOrigin;

use crate::app_state::AppState;

const MAX_USER_AGENT_BYTES: usize = 512;
const MAX_TRACE_ID_BYTES: usize = 255;

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }

    let mut cut = max_bytes;
    while cut > 0 && !raw.is_char_boundary(cut) {
        cut -= 1;
    }

    raw[..cut].to_string()
}

fn is_hex(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_all_zero(value: &str) -> bool {
    value.bytes().all(|b| b == b'0')
}

/// Extract the 32-hex trace-id from a valid W3C `traceparent` header
/// (`{version:2}-{trace-id:32}-{parent-id:16}-{flags:2}`).
fn parse_traceparent(raw: &str) -> Option<String> {
    let mut parts = raw.trim().split('-');
    let version = parts.next()?;
    let trace_id = parts.next()?;
    let parent_id = parts.next()?;
    let flags = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    if version.len() != 2 || !is_hex(version) || version.eq_ignore_ascii_case("ff") {
        return None;
    }
    if trace_id.len() != 32 || !is_hex(trace_id) || is_all_zero(trace_id) {
        return None;
    }
    if parent_id.len() != 16 || !is_hex(parent_id) || is_all_zero(parent_id) {
        return None;
    }
    if flags.len() != 2 || !is_hex(flags) {
        return None;
    }

    Some(trace_id.to_ascii_lowercase())
}

fn is_valid_opaque_trace_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn trace_id(headers: &HeaderMap) -> Option<String> {
    if let Some(trace_id) = headers
        .get("traceparent")
        .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
        .and_then(parse_traceparent)
    {
        return Some(trace_id);
    }

    for header_name in ["x-trace-id", "x-request-id"] {
        if let Some(raw) = headers
            .get(header_name)
            .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
            .map(str::trim)
            .filter(|value| is_valid_opaque_trace_id(value))
        {
            return Some(truncate_utf8(raw, MAX_TRACE_ID_BYTES));
        }
    }

    None
}

fn forwarded_address(value: &str) -> Option<IpAddr> {
    value
        .parse::<IpAddr>()
        .ok()
        .or_else(|| value.parse::<SocketAddr>().ok().map(|addr| addr.ip()))
}

pub fn client_ip(
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    trust_forwarded_for: bool,
) -> Option<String> {
    if trust_forwarded_for {
        let forwarded = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .and_then(forwarded_address);

        if let Some(forwarded) = forwarded {
            return Some(forwarded.to_string());
        }
    }

    peer.map(|addr| addr.ip().to_string())
}

pub fn user_agent(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("user-agent")?;
    let raw = std::str::from_utf8(raw.as_bytes()).ok()?;

    Some(truncate_utf8(raw, MAX_USER_AGENT_BYTES))
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct RequestContext {
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub trace_id: Option<String>,
}

impl std::fmt::Debug for RequestContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestContext")
            .field(
                "ip_address",
                &self.ip_address.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "user_agent",
                &self.user_agent.as_ref().map(|_| "[redacted]"),
            )
            .field("trace_id", &self.trace_id.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl RequestContext {
    pub fn session_origin(&self) -> SessionOrigin {
        SessionOrigin {
            user_agent: self.user_agent.clone(),
            ip_address: self.ip_address.clone(),
            trace_id: self.trace_id.clone(),
        }
    }
}

impl From<RequestContext> for SessionOrigin {
    fn from(context: RequestContext) -> Self {
        Self {
            user_agent: context.user_agent,
            ip_address: context.ip_address,
            trace_id: context.trace_id,
        }
    }
}

impl From<&RequestContext> for SessionOrigin {
    fn from(context: &RequestContext) -> Self {
        context.session_origin()
    }
}

impl FromRequestParts<AppState> for RequestContext {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| *addr);

        Ok(RequestContext {
            ip_address: client_ip(&parts.headers, peer, state.args.server.trust_forwarded_for),
            user_agent: user_agent(&parts.headers),
            trace_id: trace_id(&parts.headers),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{client_ip, trace_id, user_agent};
    use axum::http::{HeaderMap, HeaderValue};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn peer(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port)
    }

    fn headers_with(name: &'static str, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            name,
            HeaderValue::from_str(value).expect("a valid header value"),
        );
        headers
    }

    #[test]
    fn the_forwarded_header_is_ignored_when_the_flag_is_off_and_the_peer_is_used_instead() {
        let headers = headers_with("x-forwarded-for", "203.0.113.5");

        let result = client_ip(&headers, Some(peer([198, 51, 100, 7], 51820)), false);

        assert_eq!(result, Some("198.51.100.7".to_string()));
    }

    #[test]
    fn the_leftmost_entry_of_a_multi_hop_forwarded_header_wins_when_the_flag_is_on() {
        let headers = headers_with(
            "x-forwarded-for",
            "203.0.113.5, 70.41.3.18, 150.172.238.178",
        );

        let result = client_ip(&headers, Some(peer([10, 0, 0, 1], 8080)), true);

        assert_eq!(result, Some("203.0.113.5".to_string()));
    }

    #[test]
    fn the_peer_is_used_when_the_flag_is_on_but_the_header_is_absent() {
        let headers = HeaderMap::new();

        let result = client_ip(&headers, Some(peer([198, 51, 100, 9], 443)), true);

        assert_eq!(result, Some("198.51.100.9".to_string()));
    }

    #[test]
    fn a_forwarded_value_that_is_not_an_address_falls_back_to_the_peer() {
        for forwarded in [
            "unknown",
            "not-an-ip, 203.0.113.5",
            "999.1.1.1",
            "203.0.113.5 evil",
        ] {
            let headers = headers_with("x-forwarded-for", forwarded);

            let result = client_ip(&headers, Some(peer([198, 51, 100, 7], 51820)), true);

            assert_eq!(result, Some("198.51.100.7".to_string()), "{forwarded}");
        }
    }

    #[test]
    fn an_invalid_forwarded_value_without_a_peer_yields_none() {
        let headers = headers_with("x-forwarded-for", "unknown");

        assert_eq!(client_ip(&headers, None, true), None);
    }

    #[test]
    fn a_forwarded_address_carrying_a_port_keeps_only_the_address() {
        let headers = headers_with("x-forwarded-for", "203.0.113.5:4711, 70.41.3.18");
        let result = client_ip(&headers, Some(peer([10, 0, 0, 1], 8080)), true);
        assert_eq!(result, Some("203.0.113.5".to_string()));

        let headers = headers_with("x-forwarded-for", "[2001:db8::1]:443");
        let result = client_ip(&headers, Some(peer([10, 0, 0, 1], 8080)), true);
        assert_eq!(result, Some("2001:db8::1".to_string()));
    }

    #[test]
    fn an_ipv6_forwarded_address_is_accepted() {
        let headers = headers_with("x-forwarded-for", "2001:db8::1");

        let result = client_ip(&headers, Some(peer([10, 0, 0, 1], 8080)), true);

        assert_eq!(result, Some("2001:db8::1".to_string()));
    }

    #[test]
    fn no_peer_and_no_header_yields_none() {
        let headers = HeaderMap::new();

        let result = client_ip(&headers, None, true);

        assert_eq!(result, None);
    }

    #[test]
    fn the_peer_address_never_carries_its_port() {
        let headers = HeaderMap::new();

        let result = client_ip(&headers, Some(peer([93, 184, 216, 34], 51820)), false);

        assert_eq!(result, Some("93.184.216.34".to_string()));
        assert!(!result.expect("an ip address").contains(':'));
    }

    #[test]
    fn a_user_agent_longer_than_the_cap_is_truncated() {
        let long_agent = "a".repeat(600);
        let headers = headers_with("user-agent", &long_agent);

        let result = user_agent(&headers).expect("a truncated user agent");

        assert_eq!(result.len(), 512);
        assert_eq!(result, "a".repeat(512));
    }

    #[test]
    fn truncation_lands_on_a_char_boundary_instead_of_splitting_a_multi_byte_character() {
        let mut long_agent = "a".repeat(511);
        long_agent.push('é');
        long_agent.push_str(&"b".repeat(100));
        let headers = headers_with("user-agent", &long_agent);

        let result = user_agent(&headers).expect("a truncated user agent");

        assert_eq!(result, "a".repeat(511));
        assert!(result.len() < 512);
    }

    #[test]
    fn an_absent_user_agent_yields_none() {
        let headers = HeaderMap::new();

        assert_eq!(user_agent(&headers), None);
    }

    #[test]
    fn traceparent_trace_id_is_extracted_in_lowercase() {
        let headers = headers_with(
            "traceparent",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
        );

        assert_eq!(
            trace_id(&headers),
            Some("4bf92f3577b34da6a3ce929d0e0e4736".to_string())
        );
    }

    #[test]
    fn traceparent_takes_precedence_over_x_trace_id_and_x_request_id() {
        let mut headers = headers_with(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        );
        headers.insert("x-trace-id", HeaderValue::from_static("trace-abc"));
        headers.insert("x-request-id", HeaderValue::from_static("req-xyz"));

        assert_eq!(
            trace_id(&headers),
            Some("4bf92f3577b34da6a3ce929d0e0e4736".to_string())
        );
    }

    #[test]
    fn invalid_traceparent_falls_back_to_x_trace_id_then_x_request_id() {
        let mut headers = headers_with(
            "traceparent",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        );
        headers.insert("x-trace-id", HeaderValue::from_static("  trace-123  "));
        headers.insert("x-request-id", HeaderValue::from_static("req-456"));

        assert_eq!(trace_id(&headers), Some("trace-123".to_string()));

        headers.remove("x-trace-id");
        assert_eq!(trace_id(&headers), Some("req-456".to_string()));
    }

    #[test]
    fn blank_trace_headers_yield_none_and_oversized_values_are_capped_at_255_bytes() {
        let headers = headers_with("x-request-id", "   ");
        assert_eq!(trace_id(&headers), None);

        let long_id = "t".repeat(300);
        let headers = headers_with("x-request-id", &long_id);
        let result = trace_id(&headers).expect("truncated trace id");
        assert_eq!(result.len(), 255);
    }

    #[test]
    fn non_opaque_fallback_trace_headers_are_rejected_and_debug_redacts_trace_id() {
        for rejected in [
            "alice@example.com",
            "trace with spaces",
            "trace/with/slash",
            "req:123",
        ] {
            let headers = headers_with("x-trace-id", rejected);
            assert_eq!(trace_id(&headers), None, "{rejected}");
        }

        let mut headers = headers_with("x-trace-id", "alice@example.com");
        headers.insert("x-request-id", HeaderValue::from_static("req_123.abc-9"));
        assert_eq!(trace_id(&headers), Some("req_123.abc-9".to_string()));

        let ctx = super::RequestContext {
            ip_address: Some("192.0.2.1".to_string()),
            user_agent: Some("curl/8.0".to_string()),
            trace_id: Some("req_secret_token".to_string()),
        };
        let rendered = format!("{ctx:?}");
        assert!(!rendered.contains("req_secret_token"));
        assert!(!rendered.contains("192.0.2.1"));
    }
}
