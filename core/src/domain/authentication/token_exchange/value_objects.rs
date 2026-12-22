//! DTOs for the token exchange grant use cases (RFC 8693).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::domain::authentication::token_exchange::entities::TokenType;
use crate::domain::realm::entities::RealmScope;

/// Everything the exchange needs: the realm the token endpoint was called on,
/// the credentials the client presented, and the RFC 8693 request itself.
#[derive(Debug, Clone)]
pub struct TokenExchangeParams {
    pub realm: RealmScope,
    pub client_id: String,
    pub client_credential: crate::domain::authentication::client_authentication::ClientCredential,
    pub client_certificate: Option<crate::domain::certificate::ClientCertificate>,
    pub input: TokenExchangeInput,
}

/// Input for the token endpoint with
/// `grant_type=urn:ietf:params:oauth:grant-type:token-exchange`
/// (RFC 8693 §2.1).
///
/// The token-type fields carry the raw URNs as received; the service parses
/// them with [`TokenType::from_urn`] so an unknown URN surfaces as
/// `unsupported_token_type` rather than a deserialization error.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TokenExchangeInput {
    /// The token being exchanged.
    pub subject_token: String,
    /// Token-type URN of `subject_token`.
    pub subject_token_type: String,
    /// Requested type for the issued token. Defaults to
    /// `urn:ietf:params:oauth:token-type:access_token` when absent; also
    /// accepts `urn:ietf:params:oauth:token-type:refresh_token` when the
    /// authorizing policy sets `allow_refresh_token = true`.
    pub requested_token_type: Option<String>,
    /// Target audience for the issued token.
    pub audience: Option<String>,
    /// Target resource URI for the issued token.
    pub resource: Option<String>,
    /// Requested scope; must be a subset of the subject token's scope.
    pub scope: Option<String>,
    /// Token of the party acting on behalf of the subject (delegation).
    #[serde(default)]
    pub actor_token: Option<String>,
    /// Token-type URN of `actor_token`; required with it, forbidden without.
    #[serde(default)]
    pub actor_token_type: Option<String>,
    #[serde(skip)]
    pub ip_address: Option<String>,
    #[serde(skip)]
    pub user_agent: Option<String>,
}

/// Output of a successful token exchange (RFC 8693 §2.2.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TokenExchangeOutput {
    pub access_token: String,
    /// Token-type URN of the issued token.
    pub issued_token_type: TokenType,
    /// `Bearer`, per RFC 8693 §2.2.1 for access tokens.
    pub token_type: String,
    /// Issued token lifetime, in seconds.
    #[schema(example = 300)]
    pub expires_in: i64,
    /// Scope of the issued token; omitted when identical to the subject
    /// token's scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Refresh token issued when requested and allowed by the policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Lifetime of the issued refresh token, in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = 3600)]
    pub refresh_expires_in: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_serializes_issued_token_type_as_urn_and_omits_absent_scope() {
        let output = TokenExchangeOutput {
            access_token: "new-token".to_string(),
            issued_token_type: TokenType::AccessToken,
            token_type: "Bearer".to_string(),
            expires_in: 300,
            scope: None,
            refresh_token: None,
            refresh_expires_in: None,
        };

        let json = serde_json::to_value(&output).expect("output should serialize");
        assert_eq!(
            json["issued_token_type"],
            "urn:ietf:params:oauth:token-type:access_token"
        );
        assert_eq!(json["token_type"], "Bearer");
        assert_eq!(json["expires_in"], 300);
        assert!(
            json.get("scope").is_none(),
            "absent scope should be omitted from the RFC 8693 response"
        );
        assert!(
            json.get("refresh_token").is_none(),
            "absent refresh_token should be omitted from the RFC 8693 response"
        );
        assert!(
            json.get("refresh_expires_in").is_none(),
            "absent refresh_expires_in should be omitted from the RFC 8693 response"
        );
    }

    #[test]
    fn output_serializes_present_scope_and_refresh_token() {
        let output = TokenExchangeOutput {
            access_token: "new-token".to_string(),
            issued_token_type: TokenType::RefreshToken,
            token_type: "Bearer".to_string(),
            expires_in: 300,
            scope: Some("openid profile".to_string()),
            refresh_token: Some("fkr_refresh".to_string()),
            refresh_expires_in: Some(3600),
        };

        let json = serde_json::to_value(&output).expect("output should serialize");
        assert_eq!(
            json["issued_token_type"],
            "urn:ietf:params:oauth:token-type:refresh_token"
        );
        assert_eq!(json["scope"], "openid profile");
        assert_eq!(json["refresh_token"], "fkr_refresh");
        assert_eq!(json["refresh_expires_in"], 3600);
    }

    #[test]
    fn input_deserializes_request_body_and_carries_raw_token_type_urn() {
        let input: TokenExchangeInput = serde_json::from_str(
            r#"{"subject_token":"subj","subject_token_type":"urn:example:custom-token-type"}"#,
        )
        .expect("input should deserialize from a token-exchange request body");

        assert_eq!(input.subject_token, "subj");
        // The raw URN is carried verbatim; parsing happens in the service so an
        // unknown token type surfaces as `unsupported_token_type`, not a
        // deserialization error.
        assert_eq!(input.subject_token_type, "urn:example:custom-token-type");
        // Absent optional fields deserialize to `None`.
        assert!(input.requested_token_type.is_none());
        assert!(input.audience.is_none());
    }
}
