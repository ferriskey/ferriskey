//! Domain entities for OAuth 2.0 Token Exchange (RFC 8693).

use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

/// Token type identifiers defined by RFC 8693 §3, serialized as their URNs.
///
/// Only `access_token` is accepted as a subject or actor token
/// ([`TokenType::ensure_supported`]). `refresh_token` is additionally accepted
/// as `requested_token_type` when the authorizing policy opts in via
/// `allow_refresh_token` ([`TokenType::ensure_requested_supported`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum TokenType {
    #[serde(rename = "urn:ietf:params:oauth:token-type:access_token")]
    AccessToken,

    #[serde(rename = "urn:ietf:params:oauth:token-type:refresh_token")]
    RefreshToken,

    #[serde(rename = "urn:ietf:params:oauth:token-type:id_token")]
    IdToken,

    #[serde(rename = "urn:ietf:params:oauth:token-type:jwt")]
    Jwt,
}

impl TokenType {
    /// Parses an RFC 8693 token-type URN.
    ///
    /// Unknown URNs map to `unsupported_token_type` (RFC 8693 §2.2.2), not to
    /// a generic parse error, so the token endpoint can forward the code
    /// verbatim.
    pub fn from_urn(urn: &str) -> Result<Self, TokenExchangeError> {
        match urn {
            "urn:ietf:params:oauth:token-type:access_token" => Ok(Self::AccessToken),
            "urn:ietf:params:oauth:token-type:refresh_token" => Ok(Self::RefreshToken),
            "urn:ietf:params:oauth:token-type:id_token" => Ok(Self::IdToken),
            "urn:ietf:params:oauth:token-type:jwt" => Ok(Self::Jwt),
            _ => Err(TokenExchangeError::UnsupportedTokenType),
        }
    }

    /// Returns the token type if it is supported as a subject or actor token.
    ///
    /// Only `access_token` is accepted as input; other parsed URNs fail with
    /// `unsupported_token_type`.
    pub fn ensure_supported(self) -> Result<Self, TokenExchangeError> {
        match self {
            Self::AccessToken => Ok(self),
            Self::RefreshToken | Self::IdToken | Self::Jwt => {
                Err(TokenExchangeError::UnsupportedTokenType)
            }
        }
    }

    /// Returns the token type if it is supported as `requested_token_type`.
    ///
    /// `access_token` is always supported; `refresh_token` is accepted here
    /// and gated on the target policy's `allow_refresh_token` flag.
    pub fn ensure_requested_supported(self) -> Result<Self, TokenExchangeError> {
        match self {
            Self::AccessToken | Self::RefreshToken => Ok(self),
            Self::IdToken | Self::Jwt => Err(TokenExchangeError::UnsupportedTokenType),
        }
    }
}

/// Errors surfaced by the token exchange grant (RFC 8693).
///
/// The `Display` strings intentionally match the `error` codes defined by
/// RFC 8693 §2.2.2 so the HTTP layer can forward them verbatim in the token
/// endpoint response (same convention as `DeviceFlowError`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TokenExchangeError {
    /// The requested or supplied token type is valid but not supported by
    /// this authorization server (RFC 8693 §2.2.2 `unsupported_token_type`).
    #[error("unsupported_token_type")]
    UnsupportedTokenType,

    /// The subject token is missing, malformed, expired, revoked or not an
    /// access token (RFC 8693 §2.2.2 `invalid_request`).
    #[error("invalid_request")]
    InvalidRequest,

    /// The client is unknown, public, or failed to authenticate
    /// (RFC 6749 §5.2 `invalid_client`).
    #[error("invalid_client")]
    InvalidClient,

    /// The client authenticated but may not exchange this token: the grant is
    /// off for it, it is not a party of the subject token, or its delegation
    /// policy refuses the exchange (RFC 6749 §5.2 `unauthorized_client`).
    #[error("unauthorized_client")]
    UnauthorizedClient,

    /// The requested scope is wider than the subject token or the policy
    /// ceiling allows (RFC 6749 §5.2 `invalid_scope`).
    #[error("invalid_scope")]
    InvalidScope,

    /// The requested audience or resource is unknown or not allowed for this
    /// client (RFC 8693 §2.2.2 `invalid_target`).
    #[error("invalid_target")]
    InvalidTarget,

    /// An infrastructure failure while serving the exchange
    /// (RFC 6749 §5.2 `server_error`). The detail is for logs only.
    #[error("server_error")]
    ServerError(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCESS_TOKEN_URN: &str = "urn:ietf:params:oauth:token-type:access_token";
    const REFRESH_TOKEN_URN: &str = "urn:ietf:params:oauth:token-type:refresh_token";
    const ID_TOKEN_URN: &str = "urn:ietf:params:oauth:token-type:id_token";
    const JWT_URN: &str = "urn:ietf:params:oauth:token-type:jwt";

    #[test]
    fn token_type_serde_round_trips_rfc8693_urns() {
        for (token_type, urn) in [
            (TokenType::AccessToken, ACCESS_TOKEN_URN),
            (TokenType::RefreshToken, REFRESH_TOKEN_URN),
            (TokenType::IdToken, ID_TOKEN_URN),
            (TokenType::Jwt, JWT_URN),
        ] {
            let json = format!("\"{urn}\"");
            let parsed: TokenType = serde_json::from_str(&json)
                .expect("RFC 8693 URN should deserialize into TokenType");
            assert_eq!(parsed, token_type);
            let serialized =
                serde_json::to_string(&token_type).expect("TokenType should serialize");
            assert_eq!(serialized, json);
        }
    }

    #[test]
    fn from_urn_parses_known_urns() {
        assert_eq!(
            TokenType::from_urn(ACCESS_TOKEN_URN),
            Ok(TokenType::AccessToken)
        );
        assert_eq!(
            TokenType::from_urn(REFRESH_TOKEN_URN),
            Ok(TokenType::RefreshToken)
        );
        assert_eq!(TokenType::from_urn(ID_TOKEN_URN), Ok(TokenType::IdToken));
        assert_eq!(TokenType::from_urn(JWT_URN), Ok(TokenType::Jwt));
    }

    #[test]
    fn from_urn_unknown_maps_to_unsupported_token_type() {
        assert_eq!(
            TokenType::from_urn("urn:ietf:params:oauth:token-type:saml2"),
            Err(TokenExchangeError::UnsupportedTokenType)
        );
    }

    #[test]
    fn ensure_supported_accepts_only_access_token() {
        assert_eq!(
            TokenType::AccessToken.ensure_supported(),
            Ok(TokenType::AccessToken)
        );
        assert_eq!(
            TokenType::RefreshToken.ensure_supported(),
            Err(TokenExchangeError::UnsupportedTokenType)
        );
        assert_eq!(
            TokenType::IdToken.ensure_supported(),
            Err(TokenExchangeError::UnsupportedTokenType)
        );
        assert_eq!(
            TokenType::Jwt.ensure_supported(),
            Err(TokenExchangeError::UnsupportedTokenType)
        );
    }

    #[test]
    fn ensure_requested_supported_accepts_access_and_refresh_tokens() {
        assert_eq!(
            TokenType::AccessToken.ensure_requested_supported(),
            Ok(TokenType::AccessToken)
        );
        assert_eq!(
            TokenType::RefreshToken.ensure_requested_supported(),
            Ok(TokenType::RefreshToken)
        );
        assert_eq!(
            TokenType::IdToken.ensure_requested_supported(),
            Err(TokenExchangeError::UnsupportedTokenType)
        );
        assert_eq!(
            TokenType::Jwt.ensure_requested_supported(),
            Err(TokenExchangeError::UnsupportedTokenType)
        );
    }

    #[test]
    fn errors_display_their_oauth_error_code() {
        for (error, code) in [
            (
                TokenExchangeError::UnsupportedTokenType,
                "unsupported_token_type",
            ),
            (TokenExchangeError::InvalidRequest, "invalid_request"),
            (TokenExchangeError::InvalidClient, "invalid_client"),
            (
                TokenExchangeError::UnauthorizedClient,
                "unauthorized_client",
            ),
            (TokenExchangeError::InvalidScope, "invalid_scope"),
            (TokenExchangeError::InvalidTarget, "invalid_target"),
            (
                TokenExchangeError::ServerError("db down".to_string()),
                "server_error",
            ),
        ] {
            assert_eq!(error.to_string(), code);
        }
    }
}
