use thiserror::Error;
use tracing::error;

use crate::authentication::entities::AuthProtocol;
use crate::client::entities::Client;
use crate::client::entities::auth_method::TokenEndpointAuthMethod;
use crate::client::value_objects::UpdateClientRequest;
use crate::common::app_errors::CoreError;
use crate::realm::RealmSetting;
use crate::realm::scope::RealmScope;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CertificateRules {
    pub certificate_authentication: bool,
    pub bound_access_tokens: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CertificateRuleViolation {
    #[error("this realm requires confidential clients to authenticate with a certificate")]
    AuthenticationMethod,
    #[error("this realm requires confidential clients to receive certificate-bound access tokens")]
    UnboundAccessTokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertificateUse {
    pub public_client: bool,
    pub protocol: AuthProtocol,
    pub method: TokenEndpointAuthMethod,
    pub bound_access_tokens: bool,
}

impl From<&Client> for CertificateUse {
    fn from(client: &Client) -> Self {
        Self {
            public_client: client.public_client,
            protocol: client.protocol,
            method: client.token_endpoint_auth_method,
            bound_access_tokens: client.tls_client_certificate_bound_access_tokens,
        }
    }
}

impl CertificateRules {
    pub fn check(self, client: CertificateUse) -> Result<(), CertificateRuleViolation> {
        if client.public_client || client.protocol != AuthProtocol::OpenIdConnect {
            return Ok(());
        }
        if self.certificate_authentication && !client.method.requires_certificate() {
            return Err(CertificateRuleViolation::AuthenticationMethod);
        }
        if self.bound_access_tokens && !client.bound_access_tokens {
            return Err(CertificateRuleViolation::UnboundAccessTokens);
        }

        Ok(())
    }
}

impl CertificateRules {
    pub fn changed_by(self, update: &UpdateClientRequest, client: &Client) -> Self {
        Self {
            certificate_authentication: self.certificate_authentication
                && update
                    .token_endpoint_auth_method
                    .is_some_and(|method| method != client.token_endpoint_auth_method),
            bound_access_tokens: self.bound_access_tokens
                && update
                    .tls_client_certificate_bound_access_tokens
                    .is_some_and(|bound| {
                        bound != client.tls_client_certificate_bound_access_tokens
                    }),
        }
    }

    pub fn on_authentication(self) -> Self {
        Self {
            bound_access_tokens: false,
            ..self
        }
    }

    pub fn named_at_creation(self, method: Option<TokenEndpointAuthMethod>) -> Self {
        Self {
            certificate_authentication: self.certificate_authentication && method.is_some(),
            bound_access_tokens: false,
        }
    }
}

impl CertificateUse {
    pub fn after(update: &UpdateClientRequest, client: &Client) -> Self {
        Self {
            public_client: client.public_client,
            protocol: client.protocol,
            method: update
                .token_endpoint_auth_method
                .unwrap_or(client.token_endpoint_auth_method),
            bound_access_tokens: update
                .tls_client_certificate_bound_access_tokens
                .unwrap_or(client.tls_client_certificate_bound_access_tokens),
        }
    }
}

impl TryFrom<&RealmScope> for CertificateRules {
    type Error = CoreError;

    fn try_from(scope: &RealmScope) -> Result<Self, CoreError> {
        let Some(settings) = scope.settings() else {
            error!(realm_name = %scope.name(), "the certificate rules of a realm were asked for without its settings");
            return Err(CoreError::InternalServerError);
        };
        Ok(Self::from(settings))
    }
}

impl From<&RealmSetting> for CertificateRules {
    fn from(settings: &RealmSetting) -> Self {
        Self {
            certificate_authentication: settings.require_client_certificate_authentication,
            bound_access_tokens: settings.require_certificate_bound_access_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::entities::{ClientConfig, ClientType};
    use crate::realm::{Realm, RealmId};

    const BOTH: CertificateRules = CertificateRules {
        certificate_authentication: true,
        bound_access_tokens: true,
    };

    fn confidential(method: TokenEndpointAuthMethod, bound_access_tokens: bool) -> CertificateUse {
        CertificateUse {
            public_client: false,
            protocol: AuthProtocol::OpenIdConnect,
            method,
            bound_access_tokens,
        }
    }

    #[test]
    fn spec_2133_1_the_first_rule_refuses_a_secret_or_assertion_method() {
        let rule = CertificateRules {
            certificate_authentication: true,
            bound_access_tokens: false,
        };

        for method in TokenEndpointAuthMethod::ALL {
            if method.is_public() {
                continue;
            }
            let expected = if method.requires_certificate() {
                Ok(())
            } else {
                Err(CertificateRuleViolation::AuthenticationMethod)
            };

            assert_eq!(
                rule.check(confidential(method, false)),
                expected,
                "{method}"
            );
        }
    }

    #[test]
    fn spec_2133_2_the_second_rule_refuses_unbound_access_tokens() {
        let rule = CertificateRules {
            certificate_authentication: false,
            bound_access_tokens: true,
        };
        let secret = TokenEndpointAuthMethod::ClientSecretBasic;

        assert_eq!(
            rule.check(confidential(secret, false)),
            Err(CertificateRuleViolation::UnboundAccessTokens)
        );
        assert_eq!(rule.check(confidential(secret, true)), Ok(()));
    }

    #[test]
    fn only_the_first_rule_is_read_where_no_token_is_asked_for() {
        let rules = BOTH.on_authentication();

        assert_eq!(
            rules.check(confidential(TokenEndpointAuthMethod::TlsClientAuth, false)),
            Ok(())
        );
        assert_eq!(
            rules.check(confidential(
                TokenEndpointAuthMethod::ClientSecretBasic,
                true
            )),
            Err(CertificateRuleViolation::AuthenticationMethod)
        );
    }

    #[test]
    fn both_rules_are_met_by_a_certificate_method_with_bound_tokens() {
        let certificate = TokenEndpointAuthMethod::TlsClientAuth;

        assert_eq!(BOTH.check(confidential(certificate, true)), Ok(()));
        assert_eq!(
            BOTH.check(confidential(certificate, false)),
            Err(CertificateRuleViolation::UnboundAccessTokens)
        );
        assert_eq!(
            BOTH.check(confidential(TokenEndpointAuthMethod::PrivateKeyJwt, true)),
            Err(CertificateRuleViolation::AuthenticationMethod)
        );
    }

    fn update(fields: serde_json::Value) -> UpdateClientRequest {
        serde_json::from_value(fields).expect("update")
    }

    fn service(method: TokenEndpointAuthMethod, bound_access_tokens: bool) -> Client {
        let mut client = Client::new(ClientConfig {
            realm_id: RealmId::default(),
            name: "service".to_string(),
            client_id: "service".to_string(),
            secret: None,
            enabled: true,
            protocol: AuthProtocol::OpenIdConnect,
            public_client: false,
            service_account_enabled: true,
            client_type: ClientType::Confidential,
            direct_access_grants_enabled: None,
            oauth_device_code_grant_enabled: None,
            token_exchange_enabled: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
        });
        client.token_endpoint_auth_method = method;
        client.tls_client_certificate_bound_access_tokens = bound_access_tokens;
        client
    }

    #[test]
    fn an_update_answers_only_to_the_rules_of_the_settings_it_changes() {
        let client = service(TokenEndpointAuthMethod::TlsClientAuth, true);
        let renaming = update(serde_json::json!({ "name": "renamed" }));
        let changing_the_method =
            update(serde_json::json!({ "token_endpoint_auth_method": "client_secret_basic" }));
        let changing_the_binding =
            update(serde_json::json!({ "tls_client_certificate_bound_access_tokens": false }));

        assert_eq!(
            BOTH.changed_by(&renaming, &client),
            CertificateRules::default()
        );
        assert_eq!(
            BOTH.changed_by(&changing_the_method, &client),
            CertificateRules {
                certificate_authentication: true,
                bound_access_tokens: false,
            }
        );
        assert_eq!(
            BOTH.changed_by(&changing_the_binding, &client),
            CertificateRules {
                certificate_authentication: false,
                bound_access_tokens: true,
            }
        );
    }

    #[test]
    fn an_update_that_names_a_setting_without_changing_it_answers_to_no_rule() {
        let client = service(TokenEndpointAuthMethod::PrivateKeyJwt, false);
        let replacing_the_keys = update(serde_json::json!({
            "token_endpoint_auth_method": "private_key_jwt",
            "tls_client_certificate_bound_access_tokens": false,
            "jwks_uri": "https://client.example/jwks.json",
        }));

        assert_eq!(
            BOTH.changed_by(&replacing_the_keys, &client),
            CertificateRules::default()
        );
    }

    #[test]
    fn a_creation_answers_to_the_first_rule_only_when_it_names_a_method() {
        assert_eq!(BOTH.named_at_creation(None), CertificateRules::default());
        assert_eq!(
            BOTH.named_at_creation(Some(TokenEndpointAuthMethod::ClientSecretBasic)),
            CertificateRules {
                certificate_authentication: true,
                bound_access_tokens: false,
            }
        );
        assert_eq!(
            CertificateRules::default()
                .named_at_creation(Some(TokenEndpointAuthMethod::ClientSecretBasic)),
            CertificateRules::default()
        );
    }

    #[test]
    fn issue_2196_a_scope_without_settings_has_no_rules_to_read() {
        let mut realm = Realm::new("acme".to_string());
        let without = RealmScope::from_realm(realm.clone());
        let mut settings = RealmSetting::new(realm.id, None);
        settings.require_client_certificate_authentication = true;
        realm.settings = Some(settings);

        assert!(CertificateRules::try_from(&without).is_err());
        assert_eq!(
            CertificateRules::try_from(&RealmScope::from_realm(realm)).ok(),
            Some(CertificateRules {
                certificate_authentication: true,
                bound_access_tokens: false,
            })
        );
    }

    #[test]
    fn a_client_of_another_protocol_is_not_affected() {
        let saml = CertificateUse {
            protocol: AuthProtocol::Saml,
            ..confidential(TokenEndpointAuthMethod::ClientSecretBasic, false)
        };

        assert_eq!(BOTH.check(saml), Ok(()));
    }

    #[test]
    fn the_use_after_an_update_keeps_what_the_update_leaves_alone() {
        let client = service(TokenEndpointAuthMethod::TlsClientAuth, true);

        let unbinding =
            update(serde_json::json!({ "tls_client_certificate_bound_access_tokens": false }));

        assert_eq!(
            CertificateUse::after(&unbinding, &client),
            confidential(TokenEndpointAuthMethod::TlsClientAuth, false)
        );
        assert_eq!(
            CertificateUse::after(&update(serde_json::json!({})), &client),
            CertificateUse::from(&client)
        );
    }

    #[test]
    fn spec_2133_3_public_clients_are_not_affected() {
        let public = CertificateUse {
            public_client: true,
            ..confidential(TokenEndpointAuthMethod::None, false)
        };

        assert_eq!(BOTH.check(public), Ok(()));
    }

    #[test]
    fn no_rule_refuses_nothing() {
        for method in TokenEndpointAuthMethod::ALL {
            assert_eq!(
                CertificateRules::default().check(confidential(method, false)),
                Ok(())
            );
        }
    }
}
