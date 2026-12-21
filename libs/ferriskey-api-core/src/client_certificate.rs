use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::{Extensions, HeaderMap};
use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::{DecodePaddingMode, Engine};
use ferriskey_core::domain::certificate::{ClientCertificate, parse_client_certificate};
use ferriskey_core::domain::client::entities::auth_method::TokenEndpointAuthMethod;
use thiserror::Error;
use url::Url;

use crate::api_entities::api_error::ApiError;
use crate::app_state::AppState;
use crate::args::{Args, ClientCertificateArgs, ServerArgs, TlsClientAuth};

const IPV4_BITS: u8 = 32;
const IPV6_BITS: u8 = 128;
const PEM_BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const PEM_END: &str = "-----END CERTIFICATE-----";
const MAX_CERTIFICATE_HEADER_LENGTH: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedNetwork {
    network: IpAddr,
    prefix_length: u8,
}

const WIDE_IPV4_PREFIX: u8 = 16;
const WIDE_IPV6_PREFIX: u8 = 48;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InvalidTrustedNetwork {
    #[error("`{0}` is not an IP address or a CIDR network")]
    NotANetwork(String),
    #[error("`{0}` matches every address: a trusted proxy network cannot have a zero prefix")]
    CatchAll(String),
}

fn address_bits(address: IpAddr) -> (u128, u8) {
    match address {
        IpAddr::V4(address) => (u128::from(u32::from(address)), IPV4_BITS),
        IpAddr::V6(address) => (u128::from(address), IPV6_BITS),
    }
}

fn network_part(bits: u128, host_bits: u8) -> u128 {
    bits.checked_shr(u32::from(host_bits)).unwrap_or(0)
}

impl TrustedNetwork {
    pub fn is_wide(&self) -> bool {
        let limit = match self.network {
            IpAddr::V4(_) => WIDE_IPV4_PREFIX,
            IpAddr::V6(_) => WIDE_IPV6_PREFIX,
        };

        self.prefix_length < limit
    }

    pub fn contains(&self, address: IpAddr) -> bool {
        let (network, width) = address_bits(self.network);
        let (address, address_width) = address_bits(address.to_canonical());
        let host_bits = width - self.prefix_length;

        width == address_width
            && network_part(network, host_bits) == network_part(address, host_bits)
    }
}

impl fmt::Display for TrustedNetwork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.network, self.prefix_length)
    }
}

impl FromStr for TrustedNetwork {
    type Err = InvalidTrustedNetwork;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidTrustedNetwork::NotANetwork(value.to_string());
        let (address, prefix_length) = match value.split_once('/') {
            Some((address, prefix_length)) => (address, Some(prefix_length)),
            None => (value, None),
        };

        let written = address.parse::<IpAddr>().map_err(|_| invalid())?;
        let (bits, width) = address_bits(written);
        let prefix_length = match prefix_length {
            Some(prefix_length) => prefix_length.parse::<u8>().map_err(|_| invalid())?,
            None => width,
        };

        if prefix_length > width {
            return Err(invalid());
        }

        let host_bits = width - prefix_length;
        let aligned = network_part(bits, host_bits)
            .checked_shl(u32::from(host_bits))
            .unwrap_or(0)
            == bits;
        if !aligned {
            return Err(invalid());
        }

        let network = written.to_canonical();
        let (_, canonical_width) = address_bits(network);
        let prefix_length = prefix_length
            .checked_sub(width - canonical_width)
            .ok_or_else(invalid)?;

        if prefix_length == 0 {
            return Err(InvalidTrustedNetwork::CatchAll(value.to_string()));
        }

        Ok(Self {
            network,
            prefix_length,
        })
    }
}

fn pem_body(text: &str) -> Option<String> {
    let body = text.trim().strip_prefix(PEM_BEGIN)?.strip_suffix(PEM_END)?;

    (!body.contains(PEM_BEGIN)).then(|| {
        body.chars()
            .filter(|character| !character.is_ascii_whitespace())
            .collect()
    })
}

const BYTE_SEQUENCE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

fn certificate_bytes(value: &str) -> Option<Vec<u8>> {
    let value = value.trim();

    if let Some(encoded) = value
        .strip_prefix(':')
        .and_then(|rest| rest.strip_suffix(':'))
    {
        return BYTE_SEQUENCE.decode(encoded).ok();
    }

    let text = urlencoding::decode(value).ok()?;
    STANDARD.decode(pem_body(&text)?).ok()
}

pub fn peer_address(extensions: &Extensions) -> Option<SocketAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| *address)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsPeerCertificate(pub Option<Vec<u8>>);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CertificateSource {
    #[default]
    Handshake,
    ForwardedHeader,
}

pub fn presented_certificate(
    headers: &HeaderMap,
    extensions: &Extensions,
    server: &ServerArgs,
) -> Option<ClientCertificate> {
    let source = extensions
        .get::<CertificateSource>()
        .copied()
        .unwrap_or_default();

    match source {
        CertificateSource::ForwardedHeader => {
            forwarded_certificate(headers, trusted_proxy(extensions, server)?)
        }
        CertificateSource::Handshake => handshake_certificate(extensions, server.tls_client_auth),
    }
}

fn trusted_proxy<'a>(
    extensions: &Extensions,
    server: &'a ServerArgs,
) -> Option<&'a ClientCertificateArgs> {
    let peer = peer_address(extensions)?;

    server
        .client_certificate
        .as_ref()
        .filter(|proxy| proxy.trusts(peer.ip()))
}

fn handshake_certificate(
    extensions: &Extensions,
    client_auth: TlsClientAuth,
) -> Option<ClientCertificate> {
    if !client_auth.asks_for_a_certificate() {
        return None;
    }

    let TlsPeerCertificate(der) = extensions.get::<TlsPeerCertificate>()?;
    let certificate = parse_client_certificate(der.as_deref()?).ok();
    if certificate.is_none() {
        tracing::warn!("unreadable client certificate from the TLS handshake ignored");
    }

    certificate
}

fn forwarded_certificate(
    headers: &HeaderMap,
    settings: &ClientCertificateArgs,
) -> Option<ClientCertificate> {
    let mut values = headers.get_all(&settings.header).iter();
    let value = values.next()?;
    if values.next().is_some() {
        tracing::warn!(header = %settings.header, "repeated client certificate header ignored");
        return None;
    }

    if value.len() > MAX_CERTIFICATE_HEADER_LENGTH {
        tracing::debug!(header = %settings.header, "oversized client certificate header ignored");
        return None;
    }

    let certificate = value
        .to_str()
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| {
            certificate_bytes(value).and_then(|der| parse_client_certificate(&der).ok())
        })?;

    if certificate.is_none() {
        tracing::warn!(header = %settings.header, "unreadable client certificate header ignored");
    }

    certificate
}

fn is_origin(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.path(), "" | "/")
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

fn check_tls_client_auth(server: &ServerArgs) -> Result<(), String> {
    let asks = server.tls_client_auth.asks_for_a_certificate();

    if asks && server.tls.is_none() {
        return Err(
            "SERVER_TLS_CLIENT_AUTH requires SERVER_TLS_CERT and SERVER_TLS_KEY: a certificate is asked for during a TLS handshake"
                .to_string(),
        );
    }

    match server.mtls_port {
        Some(_) if !asks => Err(
            "SERVER_MTLS_PORT requires SERVER_TLS_CLIENT_AUTH: the port would ask for no certificate"
                .to_string(),
        ),
        Some(port) if port == server.port => {
            Err("SERVER_MTLS_PORT must differ from SERVER_PORT".to_string())
        }
        _ => Ok(()),
    }
}

fn check_client_certificate_port(server: &ServerArgs) -> Result<(), String> {
    let Some(settings) = &server.client_certificate else {
        return Ok(());
    };

    if settings.port == server.port {
        Err("SERVER_CLIENT_CERT_PORT must differ from SERVER_PORT".to_string())
    } else if server.mtls_port == Some(settings.port) {
        Err("SERVER_CLIENT_CERT_PORT must differ from SERVER_MTLS_PORT".to_string())
    } else {
        Ok(())
    }
}

fn warn_about_wide_trusted_proxies(client_certificate: &ClientCertificateArgs) {
    for network in client_certificate
        .trusted_proxies
        .iter()
        .filter(|network| network.is_wide())
    {
        tracing::warn!(
            network = %network,
            "SERVER_CLIENT_CERT_TRUSTED_PROXIES holds a very wide network: any host in it can put a certificate in the header"
        );
    }
}

pub fn check_client_certificate_settings(args: &Args) -> Result<(), String> {
    check_tls_client_auth(&args.server)?;
    check_client_certificate_port(&args.server)?;

    if let Some(client_certificate) = &args.server.client_certificate {
        warn_about_wide_trusted_proxies(client_certificate);
    }

    let Some(mtls_public_url) = args.server.mtls_public_url.as_deref().map(str::trim) else {
        return Ok(());
    };

    if !is_origin(mtls_public_url) {
        return Err(format!(
            "SERVER_MTLS_PUBLIC_URL: `{mtls_public_url}` is not an https origin (https://host[:port])"
        ));
    }

    if !args.server.client_certificates_enabled() {
        return Err(
            "SERVER_MTLS_PUBLIC_URL requires SERVER_CLIENT_CERT_HEADER or SERVER_TLS_CLIENT_AUTH: no certificate is read without one of them"
                .to_string(),
        );
    }

    let public_url_is_set = args
        .server
        .public_url
        .as_deref()
        .is_some_and(|public_url| !public_url.trim().is_empty());

    if public_url_is_set {
        Ok(())
    } else {
        Err(
            "SERVER_MTLS_PUBLIC_URL requires SERVER_PUBLIC_URL: the issuer would otherwise follow the Host of the mTLS endpoints"
                .to_string(),
        )
    }
}

pub fn check_certificate_method(
    server: &ServerArgs,
    method: Option<TokenEndpointAuthMethod>,
) -> Result<(), ApiError> {
    let unavailable = method.is_some_and(TokenEndpointAuthMethod::requires_certificate)
        && !server.client_certificates_enabled();

    if unavailable {
        Err(ApiError::validation_error(
            "token_endpoint_auth_method",
            "client_certificates_disabled",
            "Client certificate handling is not enabled on this server.",
        ))
    } else {
        Ok(())
    }
}

pub fn check_certificate_bound_tokens(
    server: &ServerArgs,
    bound: Option<bool>,
) -> Result<(), ApiError> {
    if bound == Some(true) && !server.client_certificates_enabled() {
        Err(ApiError::validation_error(
            "tls_client_certificate_bound_access_tokens",
            "client_certificates_disabled",
            "Client certificate handling is not enabled on this server.",
        ))
    } else {
        Ok(())
    }
}

const CERTIFICATE_RULE_FIELDS: [&str; 2] = [
    "require_client_certificate_authentication",
    "require_certificate_bound_access_tokens",
];

pub fn check_certificate_rules(
    server: &ServerArgs,
    rules: [Option<bool>; 2],
) -> Result<(), ApiError> {
    if server.client_certificates_enabled() {
        return Ok(());
    }
    match rules
        .iter()
        .zip(CERTIFICATE_RULE_FIELDS)
        .find(|(rule, _)| **rule == Some(true))
    {
        Some((_, field)) => Err(ApiError::validation_error(
            field,
            "client_certificates_disabled",
            "Client certificate handling is not enabled on this server.",
        )),
        None => Ok(()),
    }
}

pub struct PresentedCertificate(pub Option<ClientCertificate>);

impl FromRequestParts<AppState> for PresentedCertificate {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(presented_certificate(
            &parts.headers,
            &parts.extensions,
            &state.args.server,
        )))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    const LEAF_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBuTCCAV+gAwIBAgIUWEEBSTX82bU1inkxBRvGWHWSHCYwCgYIKoZIzj0EAwIw
MTELMAkGA1UEBhMCRlIxEDAOBgNVBAoMB0V4YW1wbGUxEDAOBgNVBAMMB2JpbGxp
bmcwIBcNMjYxMjA5MjMyMzQzWhgPMjEyNjExMTUyMzIzNDNaMDExCzAJBgNVBAYT
AkZSMRAwDgYDVQQKDAdFeGFtcGxlMRAwDgYDVQQDDAdiaWxsaW5nMFkwEwYHKoZI
zj0CAQYIKoZIzj0DAQcDQgAEEIahEelG8NlvdB0h38aqHKkEAADL5yz+0Td6eNyl
R1kUVg+b7YxPTqgH5wWPsYxevqf6unspR6GGKtq2omN6T6NTMFEwHQYDVR0OBBYE
FGvymV45Y5R62PzT7GOtCPT1NBVEMB8GA1UdIwQYMBaAFGvymV45Y5R62PzT7GOt
CPT1NBVEMA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSAAwRQIgX2VmVYpw
Y1y+5Vabj8jnzJk6OI355wpoENRFkJ1qDQQCIQDZ9Odz64deTzTX0cTshfXCKGI9
AEXbKGdk6NaU/6gUaA==
-----END CERTIFICATE-----
";

    const LEAF_THUMBPRINT: &str = "t33NY0JSMaWdES7r4fsInanS0D8kc7VOzS27H3IJXAg";
    const PROXY: &str = "10.0.0.7:41000";
    const STRANGER: &str = "203.0.113.9:41000";
    const CLIENT_CERT_PORT: u16 = 3334;

    fn network(value: &str) -> TrustedNetwork {
        value.parse().expect("trusted network")
    }

    fn settings() -> ClientCertificateArgs {
        ClientCertificateArgs {
            header: HeaderName::from_static("client-cert"),
            trusted_proxies: vec![network("10.0.0.0/8")],
            port: CLIENT_CERT_PORT,
        }
    }

    fn leaf_base64() -> String {
        LEAF_PEM
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect()
    }

    fn rfc9440() -> String {
        format!(":{}:", leaf_base64())
    }

    fn escaped_pem() -> String {
        urlencoding::encode(LEAF_PEM).into_owned()
    }

    fn headers(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(
                "client-cert",
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        headers
    }

    fn reached_from(address: &str) -> Extensions {
        let address: SocketAddr = address.parse().expect("socket address");
        let mut extensions = Extensions::new();
        extensions.insert(ConnectInfo(address));
        extensions
    }

    fn over_tls(address: &str, certificate: Option<Vec<u8>>) -> Extensions {
        let mut extensions = reached_from(address);
        extensions.insert(TlsPeerCertificate(certificate));
        extensions
    }

    fn on_the_forwarded_certificate_port(mut extensions: Extensions) -> Extensions {
        extensions.insert(CertificateSource::ForwardedHeader);
        extensions
    }

    fn forwarded_from(address: &str) -> Extensions {
        on_the_forwarded_certificate_port(reached_from(address))
    }

    fn behind_a_proxy() -> ServerArgs {
        ServerArgs {
            client_certificate: Some(settings()),
            ..ServerArgs::default()
        }
    }

    fn terminating_tls(client_auth: TlsClientAuth) -> ServerArgs {
        ServerArgs {
            tls_client_auth: client_auth,
            ..ServerArgs::default()
        }
    }

    fn leaf_der() -> Vec<u8> {
        STANDARD.decode(leaf_base64()).expect("leaf der")
    }

    fn thumbprint_of(certificate: Option<ClientCertificate>) -> Option<String> {
        certificate.map(|certificate| certificate.thumbprint().as_str().to_string())
    }

    #[test]
    fn addresses_and_networks_are_read() {
        for value in [
            "10.0.0.0/8",
            "192.168.1.7",
            "fd00::/8",
            "::1",
            "128.0.0.0/1",
        ] {
            assert!(value.parse::<TrustedNetwork>().is_ok(), "{value}");
        }
    }

    #[test]
    fn a_certificate_header_over_the_cap_is_not_read() {
        let padded = |length: usize| format!("{}{}", " ".repeat(length), escaped_pem());
        let read = |value: &str| {
            presented_certificate(
                &headers(&[value]),
                &forwarded_from(PROXY),
                &behind_a_proxy(),
            )
        };

        assert!(read(&padded(1024)).is_some());
        assert!(read(&padded(MAX_CERTIFICATE_HEADER_LENGTH)).is_none());
    }

    #[test]
    fn anything_else_is_refused() {
        for value in [
            "",
            "proxy.internal",
            "10.0.0.0/",
            "10.0.0.0/33",
            "fd00::/129",
            "10.1.2.3/8",
            "fd00::1/8",
            "::ffff:10.0.0.7/129",
            "::ffff:10.1.2.3/104",
            "::ffff:10.0.0.0/8",
        ] {
            assert_eq!(
                value.parse::<TrustedNetwork>(),
                Err(InvalidTrustedNetwork::NotANetwork(value.to_string())),
                "{value}"
            );
        }
    }

    #[test]
    fn a_catch_all_network_is_refused() {
        for value in ["0.0.0.0/0", "::/0", "::ffff:0.0.0.0/96", "0.0.0.0/00"] {
            assert_eq!(
                value.parse::<TrustedNetwork>(),
                Err(InvalidTrustedNetwork::CatchAll(value.to_string())),
                "{value}"
            );
        }
    }

    #[test]
    fn a_network_wider_than_a_sixteen_or_a_forty_eight_is_wide() {
        let cases = [
            ("10.0.0.0/8", true),
            ("10.0.0.0/15", true),
            ("10.1.0.0/16", false),
            ("10.1.2.0/24", false),
            ("192.168.1.7", false),
            ("fd00::/8", true),
            ("fd00::/47", true),
            ("fd00:1:2::/48", false),
            ("::1", false),
            ("::ffff:10.0.0.0/104", true),
            ("::ffff:10.1.0.0/112", false),
        ];

        for (value, wide) in cases {
            assert_eq!(network(value).is_wide(), wide, "{value}");
        }
    }

    #[test]
    fn a_network_contains_its_addresses_only() {
        let cases = [
            ("10.0.0.0/8", "10.200.3.4", true),
            ("10.0.0.0/8", "11.0.0.1", false),
            ("192.168.1.7", "192.168.1.7", true),
            ("192.168.1.7", "192.168.1.8", false),
            ("fd00::/8", "fd12:3456::1", true),
            ("fd00::/8", "fe80::1", false),
            ("10.0.0.0/8", "::ffff:10.1.2.3", true),
            ("::ffff:10.0.0.7", "10.0.0.7", true),
            ("::ffff:10.0.0.7/128", "10.0.0.7", true),
            ("::ffff:10.0.0.7/128", "10.0.0.8", false),
            ("::ffff:10.0.0.0/104", "10.200.3.4", true),
            ("::ffff:10.0.0.0/104", "11.0.0.1", false),
        ];

        for (trusted, address, expected) in cases {
            let address: IpAddr = address.parse().expect("address");
            assert_eq!(
                network(trusted).contains(address),
                expected,
                "{trusted} contains {address}"
            );
        }
    }

    #[test]
    fn spec_2127_4_a_trusted_proxy_forwards_the_certificate_in_either_encoding() {
        for value in [rfc9440(), escaped_pem()] {
            let certificate = presented_certificate(
                &headers(&[&value]),
                &forwarded_from(PROXY),
                &behind_a_proxy(),
            );

            assert_eq!(
                thumbprint_of(certificate).as_deref(),
                Some(LEAF_THUMBPRINT),
                "{value}"
            );
        }
    }

    #[test]
    fn a_byte_sequence_without_its_padding_is_read() {
        let padded = leaf_base64();
        let unpadded = padded.trim_end_matches('=');
        assert_ne!(padded, unpadded);
        let value = format!(":{unpadded}:");

        let certificate = presented_certificate(
            &headers(&[&value]),
            &forwarded_from(PROXY),
            &behind_a_proxy(),
        );

        assert_eq!(thumbprint_of(certificate).as_deref(), Some(LEAF_THUMBPRINT));
    }

    #[test]
    fn spec_2127_5_a_header_from_another_peer_is_ignored() {
        let headers = headers(&[&rfc9440()]);

        assert_eq!(
            presented_certificate(&headers, &forwarded_from(STRANGER), &behind_a_proxy()),
            None
        );
        assert_eq!(
            presented_certificate(
                &headers,
                &on_the_forwarded_certificate_port(Extensions::new()),
                &behind_a_proxy()
            ),
            None
        );
    }

    #[test]
    fn spec_2190_2_the_header_is_read_on_the_forwarded_certificate_port_only() {
        let headers = headers(&[&rfc9440()]);
        let server = behind_a_proxy();
        let mut on_a_handshake_port = reached_from(PROXY);
        on_a_handshake_port.insert(CertificateSource::Handshake);

        assert_eq!(
            presented_certificate(&headers, &reached_from(PROXY), &server),
            None
        );
        assert_eq!(
            presented_certificate(&headers, &on_a_handshake_port, &server),
            None
        );
        assert_eq!(
            thumbprint_of(presented_certificate(
                &headers,
                &forwarded_from(PROXY),
                &server
            ))
            .as_deref(),
            Some(LEAF_THUMBPRINT)
        );
    }

    #[test]
    fn spec_2134_1_a_certificate_from_the_handshake_is_read() {
        for client_auth in [TlsClientAuth::Request, TlsClientAuth::Required] {
            let server = terminating_tls(client_auth);

            assert_eq!(
                thumbprint_of(presented_certificate(
                    &HeaderMap::new(),
                    &over_tls(STRANGER, Some(leaf_der())),
                    &server,
                ))
                .as_deref(),
                Some(LEAF_THUMBPRINT)
            );
            assert_eq!(
                presented_certificate(&HeaderMap::new(), &over_tls(STRANGER, None), &server),
                None
            );
            assert_eq!(
                presented_certificate(
                    &HeaderMap::new(),
                    &over_tls(STRANGER, Some(b"not a certificate".to_vec())),
                    &server,
                ),
                None
            );
        }
    }

    #[test]
    fn a_handshake_certificate_is_ignored_while_tls_client_auth_is_off() {
        assert_eq!(
            presented_certificate(
                &HeaderMap::new(),
                &over_tls(STRANGER, Some(leaf_der())),
                &terminating_tls(TlsClientAuth::None),
            ),
            None
        );
    }

    #[test]
    fn a_header_is_never_read_from_a_direct_tls_peer() {
        let server = ServerArgs {
            client_certificate: Some(settings()),
            ..terminating_tls(TlsClientAuth::Request)
        };

        assert_eq!(
            presented_certificate(&headers(&[&rfc9440()]), &over_tls(STRANGER, None), &server),
            None
        );
    }

    #[test]
    fn the_forwarded_certificate_port_reads_the_header_and_never_a_handshake_certificate() {
        let server = ServerArgs {
            client_certificate: Some(settings()),
            ..terminating_tls(TlsClientAuth::Request)
        };

        assert_eq!(
            presented_certificate(
                &HeaderMap::new(),
                &on_the_forwarded_certificate_port(over_tls(PROXY, Some(leaf_der()))),
                &server
            ),
            None
        );
        assert_eq!(
            thumbprint_of(presented_certificate(
                &headers(&[&rfc9440()]),
                &on_the_forwarded_certificate_port(over_tls(PROXY, None)),
                &server
            ))
            .as_deref(),
            Some(LEAF_THUMBPRINT)
        );
    }

    #[test]
    fn spec_2190_3_a_peer_in_the_trusted_range_is_read_through_its_handshake_on_another_port() {
        let server = ServerArgs {
            client_certificate: Some(settings()),
            ..terminating_tls(TlsClientAuth::Request)
        };

        assert_eq!(
            thumbprint_of(presented_certificate(
                &HeaderMap::new(),
                &over_tls(PROXY, Some(leaf_der())),
                &server
            ))
            .as_deref(),
            Some(LEAF_THUMBPRINT)
        );
        assert_eq!(
            presented_certificate(&headers(&[&rfc9440()]), &over_tls(PROXY, None), &server),
            None
        );
    }

    #[test]
    fn spec_2127_5_a_repeated_empty_or_unreadable_header_gives_no_certificate() {
        let twice = [rfc9440(), rfc9440()];
        let two_blocks = urlencoding::encode(&format!("{LEAF_PEM}{LEAF_PEM}")).into_owned();
        let cases: [Vec<&str>; 6] = [
            vec![],
            vec![""],
            vec![&twice[0], &twice[1]],
            vec![":bm90IGEgY2VydGlmaWNhdGU=:"],
            vec!["not a certificate"],
            vec![&two_blocks],
        ];

        for values in cases {
            assert_eq!(
                presented_certificate(&headers(&values), &forwarded_from(PROXY), &behind_a_proxy()),
                None,
                "{values:?}"
            );
        }
    }

    fn args(mtls: Option<&str>, public: Option<&str>, certificates: bool) -> Args {
        let mut args = Args::default();
        args.server.mtls_public_url = mtls.map(str::to_string);
        args.server.public_url = public.map(str::to_string);
        args.server.client_certificate = certificates.then(settings);
        args
    }

    #[test]
    fn spec_2127_3_the_mtls_host_needs_certificates_and_a_fixed_issuer() {
        let mtls = Some("https://mtls.auth.example");
        let public = Some("https://auth.example");

        assert!(check_client_certificate_settings(&args(None, None, false)).is_ok());
        assert!(check_client_certificate_settings(&args(None, None, true)).is_ok());
        assert!(check_client_certificate_settings(&args(mtls, public, true)).is_ok());
        assert!(check_client_certificate_settings(&args(mtls, public, false)).is_err());
        assert!(check_client_certificate_settings(&args(mtls, None, true)).is_err());
        assert!(check_client_certificate_settings(&args(mtls, Some(" "), true)).is_err());
    }

    fn tls_files() -> crate::args::ServerTlsArgs {
        crate::args::ServerTlsArgs {
            cert: "server.pem".into(),
            key: "server.key".into(),
        }
    }

    #[test]
    fn spec_2134_4_tls_client_auth_needs_a_tls_certificate() {
        for client_auth in [TlsClientAuth::Request, TlsClientAuth::Required] {
            let mut args = Args::default();
            args.server.tls_client_auth = client_auth;
            assert!(check_client_certificate_settings(&args).is_err());

            args.server.tls = Some(tls_files());
            assert!(check_client_certificate_settings(&args).is_ok());
        }

        let mut plain = Args::default();
        plain.server.tls = Some(tls_files());
        assert!(check_client_certificate_settings(&plain).is_ok());
    }

    #[test]
    fn the_mtls_port_needs_tls_client_auth_and_its_own_number() {
        let mut args = Args::default();
        args.server.tls = Some(tls_files());
        args.server.mtls_port = Some(8443);
        assert!(check_client_certificate_settings(&args).is_err());

        args.server.tls_client_auth = TlsClientAuth::Request;
        assert!(check_client_certificate_settings(&args).is_ok());

        args.server.mtls_port = Some(args.server.port);
        assert!(check_client_certificate_settings(&args).is_err());
    }

    #[test]
    fn spec_2190_1_the_forwarded_certificate_port_needs_its_own_number() {
        let mut args = args(None, None, true);
        assert!(check_client_certificate_settings(&args).is_ok());

        args.server.port = CLIENT_CERT_PORT;
        assert!(check_client_certificate_settings(&args).is_err());

        args.server.port = 3333;
        args.server.tls = Some(tls_files());
        args.server.tls_client_auth = TlsClientAuth::Request;
        args.server.mtls_port = Some(CLIENT_CERT_PORT);
        assert!(check_client_certificate_settings(&args).is_err());

        args.server.mtls_port = Some(8443);
        assert!(check_client_certificate_settings(&args).is_ok());
    }

    #[test]
    fn the_mtls_host_is_published_for_direct_tls_too() {
        let mut args = args(
            Some("https://auth.example:8443"),
            Some("https://auth.example"),
            false,
        );
        args.server.tls = Some(tls_files());
        args.server.tls_client_auth = TlsClientAuth::Request;

        assert!(check_client_certificate_settings(&args).is_ok());
    }

    #[test]
    fn the_mtls_host_is_an_origin() {
        let public = Some("https://auth.example");

        for accepted in [
            "https://mtls.auth.example",
            "https://mtls.auth.example:8443/",
            " https://mtls.auth.example/ ",
        ] {
            assert!(
                check_client_certificate_settings(&args(Some(accepted), public, true)).is_ok(),
                "{accepted}"
            );
        }
        for refused in [
            "mtls.auth.example",
            "ftp://mtls.auth.example",
            "https://mtls.auth.example/realms",
            "https://mtls.auth.example?x=1",
            "https://user@mtls.auth.example",
            "http://mtls.auth.example",
            "https://mtls.auth.example/ /",
            " ",
        ] {
            assert!(
                check_client_certificate_settings(&args(Some(refused), public, true)).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn spec_2128_4_a_certificate_method_is_refused_while_certificates_are_off() {
        let off = Args::default().server;
        let on = args(None, None, true).server;
        let certificate_method = Some(TokenEndpointAuthMethod::SelfSignedTlsClientAuth);

        assert!(check_certificate_method(&off, certificate_method).is_err());
        assert!(check_certificate_method(&on, certificate_method).is_ok());
        for server in [&off, &on] {
            assert!(check_certificate_method(server, None).is_ok());
            assert!(
                check_certificate_method(server, Some(TokenEndpointAuthMethod::PrivateKeyJwt))
                    .is_ok()
            );
        }
    }

    #[test]
    fn bound_tokens_cannot_be_asked_for_while_certificates_are_off() {
        let off = Args::default().server;
        let on = args(None, None, true).server;

        assert!(check_certificate_bound_tokens(&off, Some(true)).is_err());
        assert!(check_certificate_bound_tokens(&on, Some(true)).is_ok());
        for server in [&off, &on] {
            assert!(check_certificate_bound_tokens(server, Some(false)).is_ok());
            assert!(check_certificate_bound_tokens(server, None).is_ok());
        }
    }

    #[test]
    fn certificate_rules_need_certificate_handling() {
        let off = Args::default().server;
        let on = args(None, None, true).server;

        for rules in [
            [Some(true), None],
            [None, Some(true)],
            [Some(true), Some(true)],
        ] {
            assert!(check_certificate_rules(&off, rules).is_err());
            assert!(check_certificate_rules(&on, rules).is_ok());
        }
        for rules in [
            [None, None],
            [Some(false), Some(false)],
            [Some(false), None],
        ] {
            assert!(check_certificate_rules(&off, rules).is_ok());
            assert!(check_certificate_rules(&on, rules).is_ok());
        }
    }

    #[test]
    fn without_the_setting_the_header_is_never_read() {
        for extensions in [reached_from(PROXY), forwarded_from(PROXY)] {
            assert_eq!(
                presented_certificate(&headers(&[&rfc9440()]), &extensions, &ServerArgs::default()),
                None
            );
        }
    }
}
