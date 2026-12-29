use crate::domain::certificate::CertificateSubject;
use chrono::{TimeZone, Utc};

use crate::{
    domain::authentication::entities::AuthProtocol,
    domain::client::entities::{
        Client, ClientRegistrationSource, ClientType, MaintenanceSessionStrategy,
        PreviousClientSecret,
        auth_method::{ClientJwks, TokenEndpointAuthMethod},
    },
    entity::clients::Model,
};

impl From<Model> for Client {
    fn from(model: crate::entity::clients::Model) -> Self {
        let created_at = Utc.from_utc_datetime(&model.created_at);
        let updated_at = Utc.from_utc_datetime(&model.updated_at);

        let protocol = model
            .protocol
            .parse::<AuthProtocol>()
            .unwrap_or_else(|reason| {
                tracing::warn!(
                    client_id = %model.client_id,
                    %reason,
                    "reading a client whose stored protocol is unknown, falling back to openid-connect"
                );

                AuthProtocol::OpenIdConnect
            });

        let token_endpoint_auth_method = model
            .token_endpoint_auth_method
            .parse::<TokenEndpointAuthMethod>()
            .unwrap_or_else(|reason| {
                tracing::warn!(
                    client_id = %model.client_id,
                    %reason,
                    "reading a client whose stored auth method is unknown, falling back to its default"
                );

                TokenEndpointAuthMethod::default_for(model.public_client)
            });

        let certificate_subject = model
            .certificate_subject_kind
            .as_deref()
            .zip(model.certificate_subject_value.as_deref())
            .and_then(|(kind, value)| {
                CertificateSubject::from_kind_and_value(kind, value)
                    .inspect_err(|reason| {
                        tracing::warn!(
                            client_id = %model.client_id,
                            %reason,
                            "reading a client whose stored certificate subject is unusable"
                        );
                    })
                    .ok()
            });

        Client {
            id: model.id,
            realm_id: model.realm_id.into(),
            name: model.name,
            client_id: model.client_id,
            secret: model.secret.map(maskass::Masked::new),
            previous_secret: model
                .previous_secret
                .zip(model.previous_secret_expires_at)
                .map(|(secret, expires_at)| PreviousClientSecret {
                    secret: maskass::Masked::new(secret),
                    expires_at: Utc.from_utc_datetime(&expires_at),
                }),
            enabled: model.enabled,
            protocol,
            public_client: model.public_client,
            service_account_enabled: model.service_account_enabled,
            direct_access_grants_enabled: model.direct_access_grants_enabled.unwrap_or(false),
            oauth_device_code_grant_enabled: model.oauth_device_code_grant_enabled.unwrap_or(false),
            require_pkce: model.require_pkce.unwrap_or(false),
            require_pushed_authorization_requests: model.require_pushed_authorization_requests,
            token_exchange_enabled: model.token_exchange_enabled,
            client_type: model
                .client_type
                .parse::<ClientType>()
                .unwrap_or(ClientType::Confidential),
            redirect_uris: None,
            access_token_lifetime: model.access_token_lifetime_secs.map(|v| v as i64),
            refresh_token_lifetime: model.refresh_token_lifetime_secs.map(|v| v as i64),
            id_token_lifetime: model.id_token_lifetime_secs.map(|v| v as i64),
            temporary_token_lifetime: model.temporary_token_lifetime_secs.map(|v| v as i64),
            sso_session_idle_timeout: model.sso_session_idle_timeout_secs.map(i64::from),
            sso_session_max_lifespan: model.sso_session_max_lifespan_secs.map(i64::from),
            offline_session_idle_timeout: model.offline_session_idle_timeout_secs.map(i64::from),
            offline_session_max_lifespan: model.offline_session_max_lifespan_secs.map(i64::from),
            maintenance_enabled: model.maintenance_enabled.unwrap_or(false),
            maintenance_reason: model.maintenance_reason,
            maintenance_session_strategy: model
                .maintenance_session_strategy
                .and_then(|s| s.parse::<MaintenanceSessionStrategy>().ok())
                .unwrap_or_default(),
            created_at,
            updated_at,
            backchannel_logout_uri: model.backchannel_logout_uri,
            backchannel_logout_session_required: model.backchannel_logout_session_required,
            consent_required: model.consent_required,
            registration_source: model
                .registration_source
                .parse::<ClientRegistrationSource>()
                .unwrap_or_default(),
            token_endpoint_auth_method,
            jwks: model.jwks.map(ClientJwks),
            jwks_uri: model.jwks_uri,
            certificate_subject,
            tls_client_certificate_bound_access_tokens: model
                .tls_client_certificate_bound_access_tokens,
        }
    }
}
