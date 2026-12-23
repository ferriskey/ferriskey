use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration, Utc};
use ferriskey_domain::authentication::assurance::{
    AuthenticationFactor, FactorUse, LevelOfAssurance,
};
use ferriskey_domain::authentication::entities::AuthProtocol;
use ferriskey_domain::client::entities::{
    Client, ClientConfig, ClientType, redirect_uri::RedirectUri,
};
use ferriskey_domain::credential::entities::{Credential, CredentialData, CredentialType};
use ferriskey_domain::crypto::HashResult;
use ferriskey_domain::realm::scope::Unscoped;
use ferriskey_domain::realm::{Realm, RealmSetting};
use ferriskey_security::crypto::ports::MockHasherRepository;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use uuid::Uuid;

use super::*;
use crate::domain::authentication::ports::{MockSsoSessionPort, OpenedSsoSession};
use crate::domain::client::ports::{MockClientRepository, MockRedirectUriRepository};
use crate::domain::common::services::tests::{
    create_test_realm_with_name, create_test_user_identity_with_realm,
    create_test_user_with_params_and_realm,
};
use crate::domain::credential::ports::MockCredentialRepository;
use crate::domain::password_policy::repository::MockPasswordPolicyRepository;
use crate::domain::realm::ports::MockRealmRepository;
use crate::domain::seawatch::entities::{ActorType, SecurityEvent, SecurityEventType};
use crate::domain::seawatch::ports::MockSecurityEventRepository;
use crate::domain::session::ports::MockTokenRevocationPort;
use crate::domain::trident::entities::{ActionToken, TotpSecret};
use crate::domain::trident::login_mail::{LoginMailKind, QueuedLoginMail, is_pending_token_hash};
use crate::domain::trident::ports::{
    MockActionTokenRepository, MockLoginMailOutbox, MockOtpEnrollmentRepository,
    MockPasswordResetTokenRepository, OtpEnrollment,
};
use crate::domain::user::entities::User;
use crate::domain::user::ports::{
    MockUserRepository, MockUserRequiredActionRepository, UserPolicy,
};

type HmacSha1 = Hmac<Sha1>;

fn current_totp_code(secret: &TotpSecret) -> String {
    let secret_bytes = secret.to_bytes().expect("valid base32 secret");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before UNIX_EPOCH")
        .as_secs();
    let counter = now / 30;
    let mut mac = HmacSha1::new_from_slice(&secret_bytes).expect("hmac key");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let code = ((digest[offset] as u32 & 0x7f) << 24)
        | ((digest[offset + 1] as u32) << 16)
        | ((digest[offset + 2] as u32) << 8)
        | (digest[offset + 3] as u32);
    format!("{:06}", code % 1_000_000)
}

#[derive(Clone)]
struct StubUserPolicy {
    allow_update: bool,
    allow_manage: bool,
}

impl StubUserPolicy {
    fn allow_all() -> Self {
        Self {
            allow_update: true,
            allow_manage: true,
        }
    }
}

impl UserPolicy for StubUserPolicy {
    async fn can_create_user(&self, _: &Identity, _: &Realm) -> Result<bool, CoreError> {
        Ok(self.allow_update)
    }
    async fn can_view_user(&self, _: &Identity, _: &Realm) -> Result<bool, CoreError> {
        Ok(true)
    }
    async fn can_update_user(&self, _: &Identity, _: &Realm) -> Result<bool, CoreError> {
        Ok(self.allow_update)
    }
    async fn can_delete_user(&self, _: &Identity, _: &Realm) -> Result<bool, CoreError> {
        Ok(self.allow_update)
    }
    async fn can_view_user_permissions(
        &self,
        _: &Identity,
        _: &Realm,
        _: Uuid,
    ) -> Result<bool, CoreError> {
        Ok(true)
    }
    async fn can_manage_user(&self, _: &Identity, _: &Realm, _: &User) -> Result<bool, CoreError> {
        Ok(self.allow_manage)
    }
}

type TestService = ExecuteActionsServiceImpl<
    MockRealmRepository,
    MockUserRepository,
    MockClientRepository,
    MockRedirectUriRepository,
    MockActionTokenRepository,
    MockLoginMailOutbox,
    MockCredentialRepository,
    MockHasherRepository,
    MockUserRequiredActionRepository,
    MockPasswordPolicyRepository,
    MockPasswordResetTokenRepository,
    MockOtpEnrollmentRepository,
    MockTokenRevocationPort,
    MockSsoSessionPort,
    MockSecurityEventRepository,
    StubUserPolicy,
>;

struct Harness {
    realm_repo: MockRealmRepository,
    user_repo: MockUserRepository,
    client_repo: MockClientRepository,
    redirect_uri_repo: MockRedirectUriRepository,
    action_token_repo: MockActionTokenRepository,
    outbox: MockLoginMailOutbox,
    credential_repo: MockCredentialRepository,
    hasher: MockHasherRepository,
    required_action_repo: MockUserRequiredActionRepository,
    password_policy_repo: MockPasswordPolicyRepository,
    password_reset_token_repo: MockPasswordResetTokenRepository,
    otp_enrollment_repo: MockOtpEnrollmentRepository,
    token_revocation: MockTokenRevocationPort,
    sso_session: MockSsoSessionPort,
    security_events: MockSecurityEventRepository,
    policy: StubUserPolicy,
}

impl Harness {
    fn new() -> Self {
        Self {
            realm_repo: MockRealmRepository::new(),
            user_repo: MockUserRepository::new(),
            client_repo: MockClientRepository::new(),
            redirect_uri_repo: MockRedirectUriRepository::new(),
            action_token_repo: MockActionTokenRepository::new(),
            outbox: MockLoginMailOutbox::new(),
            credential_repo: MockCredentialRepository::new(),
            hasher: MockHasherRepository::new(),
            required_action_repo: MockUserRequiredActionRepository::new(),
            password_policy_repo: MockPasswordPolicyRepository::new(),
            password_reset_token_repo: MockPasswordResetTokenRepository::new(),
            otp_enrollment_repo: MockOtpEnrollmentRepository::new(),
            token_revocation: MockTokenRevocationPort::new(),
            sso_session: MockSsoSessionPort::new(),
            security_events: MockSecurityEventRepository::new(),
            policy: StubUserPolicy::allow_all(),
        }
    }

    fn build(self) -> TestService {
        ExecuteActionsServiceImpl::new(
            Arc::new(self.realm_repo),
            Arc::new(self.user_repo),
            Arc::new(self.client_repo),
            Arc::new(self.redirect_uri_repo),
            Arc::new(self.action_token_repo),
            Arc::new(self.outbox),
            Arc::new(self.credential_repo),
            Arc::new(self.hasher),
            Arc::new(self.required_action_repo),
            Arc::new(self.password_policy_repo),
            Arc::new(self.password_reset_token_repo),
            Arc::new(self.otp_enrollment_repo),
            Arc::new(self.token_revocation),
            Arc::new(self.sso_session),
            Arc::new(self.security_events),
            Arc::new(self.policy),
        )
    }
}

fn realm_with_settings(forgot_password_enabled: bool) -> ferriskey_domain::realm::Realm {
    let mut realm = create_test_realm_with_name("acme");
    let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
    settings.forgot_password_enabled = forgot_password_enabled;
    settings.action_token_max_lifespan_seconds = 43_200;
    settings.action_token_default_lifespan_seconds = 3_600;
    realm.settings = Some(settings);
    realm
}

fn test_client(realm_id: ferriskey_domain::realm::RealmId, client_id: &str) -> Client {
    Client::new(ClientConfig {
        realm_id,
        name: client_id.to_string(),
        client_id: client_id.to_string(),
        secret: None,
        enabled: true,
        protocol: AuthProtocol::OpenIdConnect,
        public_client: true,
        service_account_enabled: false,
        client_type: ClientType::Public,
        direct_access_grants_enabled: None,
        oauth_device_code_grant_enabled: None,
        token_exchange_enabled: None,
        access_token_lifetime: None,
        refresh_token_lifetime: None,
        id_token_lifetime: None,
        temporary_token_lifetime: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn make_action_token(
    user_id: Uuid,
    realm_id: ferriskey_domain::realm::RealmId,
    token_id: Uuid,
    actions: Vec<RequiredAction>,
    client_id: Option<Uuid>,
    redirect_uri: Option<String>,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> ActionToken {
    ActionToken {
        id: Uuid::now_v7(),
        user_id,
        realm_id: realm_id.into(),
        email: "alice@example.com".to_string(),
        token_id,
        token_hash: "$argon2id$hashed".to_string(),
        actions: actions.clone(),
        remaining_actions: actions,
        client_id,
        redirect_uri,
        execution_token_hash: None,
        webauthn_challenge: None,
        webauthn_challenge_issued_at: None,
        created_at,
        expires_at,
        consumed_at: None,
        completed_at: None,
    }
}

fn make_active_token(
    user_id: Uuid,
    realm_id: ferriskey_domain::realm::RealmId,
    token_id: Uuid,
    actions: Vec<RequiredAction>,
    client_id: Option<Uuid>,
    redirect_uri: Option<String>,
) -> ActionToken {
    let now = Utc::now();
    let mut tok = make_action_token(
        user_id,
        realm_id,
        token_id,
        actions,
        client_id,
        redirect_uri,
        now - Duration::minutes(2),
        now + Duration::hours(1),
    );
    tok.consumed_at = Some(now - Duration::minutes(1));
    tok.execution_token_hash = Some("$argon2id$exec".to_string());
    tok
}

#[tokio::test]
async fn send_requires_manage_users_and_target_privilege_bound() {
    let realm = realm_with_settings(false);
    let admin = create_test_user_identity_with_realm(&realm);
    let target = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );

    // Caller lacks ManageUsers -> 403 Forbidden
    {
        let mut h = Harness::new();
        h.policy.allow_update = false;
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let err = h
            .build()
            .send_execute_actions_email(
                admin.clone(),
                SendExecuteActionsEmailInput {
                    realm_name: "acme".to_string(),
                    user_id: target.id,
                    actions: vec![RequiredAction::UpdatePassword],
                    client_id: None,
                    redirect_uri: None,
                    lifespan_seconds: None,
                    base_url: "https://auth.example.com".to_string(),
                    user_agent: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Forbidden(_)));
    }

    // Caller cannot manage target user (privilege escalation bound) -> 403 Forbidden
    {
        let mut h = Harness::new();
        h.policy.allow_manage = false;
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        let target_clone = target.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = target_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let err = h
            .build()
            .send_execute_actions_email(
                admin,
                SendExecuteActionsEmailInput {
                    realm_name: "acme".to_string(),
                    user_id: target.id,
                    actions: vec![RequiredAction::UpdatePassword],
                    client_id: None,
                    redirect_uri: None,
                    lifespan_seconds: None,
                    base_url: "https://auth.example.com".to_string(),
                    user_agent: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Forbidden(_)));
    }
}

#[tokio::test]
async fn send_works_even_when_forgot_password_disabled_invalidates_previous_and_logs_admin_event() {
    let realm = realm_with_settings(false);
    let admin = create_test_user_identity_with_realm(&realm);
    let admin_id = admin.id();
    let target = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let client = test_client(realm.id, "portal");
    let redirect = RedirectUri {
        id: Uuid::now_v7(),
        client_id: client.id,
        value: "https://portal.example.com/welcome".to_string(),
        enabled: true,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    let events: Arc<Mutex<Vec<SecurityEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_events = Arc::clone(&events);
    let queued_mails: Arc<Mutex<Vec<QueuedLoginMail>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_mails = Arc::clone(&queued_mails);

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    let target_clone = target.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = target_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    let client_clone = client.clone();
    h.client_repo
        .expect_get_by_client_id()
        .returning(move |_, _| {
            let c = client_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(c)) })
        });
    let redirect_clone = redirect.clone();
    h.redirect_uri_repo
        .expect_get_enabled_by_client_id()
        .returning(move |_| {
            let r = redirect_clone.clone();
            Box::pin(async move { Ok(vec![r]) })
        });
    h.outbox
        .expect_enqueue_action_email()
        .times(1)
        .withf(move |tok, _| {
            tok.user_id == target.id
                && tok.actions == vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp]
                && tok.redirect_uri.as_deref() == Some("https://portal.example.com/welcome")
                && tok.client_id == Some(client.id)
                && is_pending_token_hash(&tok.token_hash)
        })
        .returning(move |_, mail| {
            recorded_mails.lock().unwrap().push(mail.clone());
            Box::pin(async { Ok(()) })
        });
    h.security_events
        .expect_store_event()
        .times(1)
        .returning(move |event| {
            recorded_events.lock().unwrap().push(event);
            Box::pin(async { Ok(()) })
        });

    let service = h.build();
    service
        .send_execute_actions_email(
            admin,
            SendExecuteActionsEmailInput {
                realm_name: "acme".to_string(),
                user_id: target.id,
                actions: vec![
                    RequiredAction::UpdatePassword,
                    RequiredAction::ConfigureOtp,
                    RequiredAction::UpdatePassword,
                ],
                client_id: Some("portal".to_string()),
                redirect_uri: Some("https://portal.example.com/welcome".to_string()),
                lifespan_seconds: Some(7_200),
                base_url: "https://auth.example.com".to_string(),
                user_agent: None,
            },
        )
        .await
        .expect("send succeeds");

    let mails = queued_mails.lock().unwrap();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].kind, LoginMailKind::RequiredActions);
    assert_eq!(
        mails[0].actions,
        vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp]
    );

    let evs = events.lock().unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(
        evs[0].event_type,
        SecurityEventType::RequiredActionsEmailSent
    );
    assert_eq!(evs[0].actor_id, Some(admin_id));
    assert_eq!(evs[0].actor_type, Some(ActorType::Admin));
    assert_eq!(evs[0].target_id, Some(target.id));
}

#[tokio::test]
async fn send_returns_conflict_for_disabled_user_or_user_without_email() {
    let realm = realm_with_settings(false);
    let admin = create_test_user_identity_with_realm(&realm);

    // Disabled user -> 409 UserDisabledForActionEmail
    {
        let target = create_test_user_with_params_and_realm(
            &realm,
            "disabled",
            "disabled@example.com".to_string(),
            false,
        );
        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        let target_clone = target.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = target_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let err = h
            .build()
            .send_execute_actions_email(
                admin.clone(),
                SendExecuteActionsEmailInput {
                    realm_name: "acme".to_string(),
                    user_id: target.id,
                    actions: vec![RequiredAction::UpdatePassword],
                    client_id: None,
                    redirect_uri: None,
                    lifespan_seconds: None,
                    base_url: "https://auth.example.com".to_string(),
                    user_agent: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::UserDisabledForActionEmail));
    }

    // User with no email -> 409 UserHasNoEmail
    {
        let mut target =
            create_test_user_with_params_and_realm(&realm, "noemail", "".to_string(), true);
        target.email = None;
        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        let target_clone = target.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = target_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let err = h
            .build()
            .send_execute_actions_email(
                admin,
                SendExecuteActionsEmailInput {
                    realm_name: "acme".to_string(),
                    user_id: target.id,
                    actions: vec![RequiredAction::UpdatePassword],
                    client_id: None,
                    redirect_uri: None,
                    lifespan_seconds: None,
                    base_url: "https://auth.example.com".to_string(),
                    user_agent: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::UserHasNoEmail));
    }
}

#[tokio::test]
async fn send_rejects_unregistered_redirect_uri_and_lifespan_above_max() {
    let realm = realm_with_settings(false);
    let admin = create_test_user_identity_with_realm(&realm);
    let target = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let client = test_client(realm.id, "portal");
    let registered = RedirectUri {
        id: Uuid::now_v7(),
        client_id: client.id,
        value: "https://portal.example.com/welcome".to_string(),
        enabled: true,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    // Invalid redirect URI -> CoreError::InvalidRedirectUri (400)
    {
        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        let target_clone = target.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = target_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });
        let client_clone = client.clone();
        h.client_repo
            .expect_get_by_client_id()
            .returning(move |_, _| {
                let c = client_clone.clone();
                Box::pin(async move { Ok(Unscoped::new(c)) })
            });
        let reg_clone = registered.clone();
        h.redirect_uri_repo
            .expect_get_enabled_by_client_id()
            .returning(move |_| {
                let r = reg_clone.clone();
                Box::pin(async move { Ok(vec![r]) })
            });

        let err = h
            .build()
            .send_execute_actions_email(
                admin.clone(),
                SendExecuteActionsEmailInput {
                    realm_name: "acme".to_string(),
                    user_id: target.id,
                    actions: vec![RequiredAction::UpdatePassword],
                    client_id: Some("portal".to_string()),
                    redirect_uri: Some("https://evil.example.com/phish".to_string()),
                    lifespan_seconds: None,
                    base_url: "https://auth.example.com".to_string(),
                    user_agent: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidRedirectUri));
    }

    // Lifespan above realm max -> InvalidActionEmailRequest (400)
    {
        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        let target_clone = target.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = target_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let err = h
            .build()
            .send_execute_actions_email(
                admin,
                SendExecuteActionsEmailInput {
                    realm_name: "acme".to_string(),
                    user_id: target.id,
                    actions: vec![RequiredAction::UpdatePassword],
                    client_id: None,
                    redirect_uri: None,
                    lifespan_seconds: Some(100_000),
                    base_url: "https://auth.example.com".to_string(),
                    user_agent: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));
    }
}

#[tokio::test]
async fn start_skips_already_satisfied_actions_and_opens_low_acr_email_link_sso_session() {
    let realm = realm_with_settings(false);
    let mut user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    user.email_verified = true;

    let token_id = Uuid::now_v7();
    let created_at = Utc::now() - Duration::minutes(5);
    let action_token = make_action_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::VerifyEmail, RequiredAction::ConfigureOtp],
        None,
        None,
        created_at,
        Utc::now() + Duration::hours(1),
    );

    let otp_cred = Credential {
        id: Uuid::now_v7(),
        salt: None,
        credential_type: CredentialType::Otp,
        user_id: user.id,
        user_label: Some("Phone".to_string()),
        secret_data: "SECRET".to_string(),
        credential_data: CredentialData::Hash {
            hash_iterations: 0,
            algorithm: "HmacSha256".to_string(),
        },
        webauthn_credential_id: None,
        temporary: false,
        created_at,
        updated_at: created_at,
    };

    let captured_factors: Arc<Mutex<Vec<FactorUse>>> = Arc::new(Mutex::new(Vec::new()));
    let factors_slot = Arc::clone(&captured_factors);
    let events: Arc<Mutex<Vec<SecurityEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_slot = Arc::clone(&events);

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    let tok_clone = action_token.clone();
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = tok_clone.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.action_token_repo
        .expect_consume_link()
        .times(1)
        .returning(|_, _, _, _| Box::pin(async { Ok(true) }));
    h.credential_repo
        .expect_get_credentials_by_user_id()
        .returning(move |_| {
            let c = otp_cred.clone();
            Box::pin(async move { Ok(vec![c]) })
        });
    h.required_action_repo
        .expect_get_required_actions()
        .returning(|_| Box::pin(async { Ok(vec![]) }));
    h.action_token_repo
        .expect_complete_execution()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(move |_, _, client_id, factors| {
            assert_eq!(client_id, None);
            *factors_slot.lock().unwrap() = factors;
            Box::pin(async {
                Ok(OpenedSsoSession {
                    session_id: Uuid::now_v7(),
                    max_age_secs: Some(3600),
                    cookie: "sso-cookie-value".to_string(),
                })
            })
        });
    h.security_events
        .expect_store_event()
        .times(1)
        .returning(move |event| {
            events_slot.lock().unwrap().push(event);
            Box::pin(async { Ok(()) })
        });

    let progress = h
        .build()
        .start_execute_actions(StartExecuteActionsInput {
            realm_name: "acme".to_string(),
            token_id,
            token: "raw-token".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect("completed");

    match progress {
        ExecuteActionsProgress::Completed { redirect_url, .. } => {
            assert_eq!(redirect_url, "https://auth.example.com/realms/acme/account");
        }
        ExecuteActionsProgress::Pending { .. } => panic!("expected immediate completion"),
    }

    let factors = captured_factors.lock().unwrap();
    assert_eq!(factors.len(), 1);
    assert_eq!(factors[0].factor, AuthenticationFactor::EmailLink);
    assert_eq!(
        LevelOfAssurance::of(&factors),
        Some(LevelOfAssurance::EmailLink)
    );
    assert_eq!(LevelOfAssurance::of(&factors).unwrap().acr(), "0");

    let evs = events.lock().unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(
        evs[0].event_type,
        SecurityEventType::RequiredActionsCompleted
    );
    assert_eq!(evs[0].actor_id, Some(user.id));
    assert_eq!(evs[0].actor_type, Some(ActorType::User));
}

#[tokio::test]
async fn reusing_consumed_or_expired_link_fails_and_mutates_nothing() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );

    for (consumed, expired) in [(true, false), (false, true)] {
        let token_id = Uuid::now_v7();
        let now = Utc::now();
        let mut action_token = make_action_token(
            user.id,
            realm.id,
            token_id,
            vec![RequiredAction::UpdatePassword],
            None,
            None,
            now - Duration::hours(2),
            if expired {
                now - Duration::minutes(1)
            } else {
                now + Duration::hours(1)
            },
        );
        if consumed {
            action_token.consumed_at = Some(now - Duration::minutes(5));
        }

        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        h.action_token_repo
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = action_token.clone();
                Box::pin(async move { Ok(Some(t)) })
            });
        // Must NOT mutate anything!
        h.action_token_repo.expect_consume_link().never();
        h.action_token_repo.expect_complete_execution().never();
        h.user_repo.expect_reconcile_email().never();
        h.user_repo.expect_update_user().never();
        h.sso_session.expect_open_for_action_link().never();

        let err = h
            .build()
            .start_execute_actions(StartExecuteActionsInput {
                realm_name: "acme".to_string(),
                token_id,
                token: "raw-token".to_string(),
                webapp_base_url: "https://auth.example.com".to_string(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::ActionTokenExpired));
    }
}

#[tokio::test]
async fn multi_action_execution_runs_in_order_clears_reset_tokens_and_redirects_without_code() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let client = test_client(realm.id, "portal");
    let registered = RedirectUri {
        id: Uuid::now_v7(),
        client_id: client.id,
        value: "https://portal.example.com/welcome".to_string(),
        enabled: true,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::UpdatePassword],
        Some(client.id),
        Some("https://portal.example.com/welcome".to_string()),
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.hasher.expect_hash_password().returning(|_| {
        Box::pin(async {
            Ok(HashResult {
                hash: "hashed-pw".to_string(),
                salt: "salt".to_string(),
                hash_iterations: 3,
                algorithm: "argon2id".to_string(),
            })
        })
    });
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.password_policy_repo
        .expect_find_by_realm_id()
        .returning(|_| Box::pin(async { Ok(None) }));
    h.credential_repo
        .expect_set_password_credential()
        .times(1)
        .returning(|_, _, temporary| {
            assert!(temporary);
            Box::pin(async { Ok(()) })
        });
    h.credential_repo
        .expect_update_password_credential()
        .times(1)
        .returning(|_, expected, _, temporary| {
            assert_eq!(expected, "hashed-pw");
            assert!(!temporary);
            Box::pin(async { Ok(()) })
        });
    let user_id = user.id;
    h.password_reset_token_repo
        .expect_delete_all_by_user_id()
        .times(1)
        .withf(move |uid| *uid == user_id)
        .returning(|_| Box::pin(async { Ok(()) }));
    h.required_action_repo
        .expect_remove_required_action()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.token_revocation
        .expect_revoke_all_user_access()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.action_token_repo
        .expect_complete_execution()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let client_clone = client.clone();
    h.client_repo.expect_get_by_id().returning(move |_, _| {
        let c = client_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(c)) })
    });
    let reg_clone = registered.clone();
    h.redirect_uri_repo
        .expect_get_enabled_by_client_id()
        .returning(move |_| {
            let r = reg_clone.clone();
            Box::pin(async move { Ok(vec![r]) })
        });
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(move |_, _, cid, factors| {
            assert_eq!(cid, Some(client.id));
            assert_eq!(factors.len(), 1);
            assert_eq!(factors[0].factor, AuthenticationFactor::EmailLink);
            Box::pin(async {
                Ok(OpenedSsoSession {
                    session_id: Uuid::now_v7(),
                    max_age_secs: Some(3600),
                    cookie: "sso-cookie".to_string(),
                })
            })
        });
    h.security_events
        .expect_store_event()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));

    let progress = h
        .build()
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect("password update completes flow");

    match progress {
        ExecuteActionsProgress::Completed { redirect_url, .. } => {
            assert_eq!(redirect_url, "https://portal.example.com/welcome");
            assert!(!redirect_url.contains("code="));
        }
        ExecuteActionsProgress::Pending { .. } => panic!("expected completion"),
    }
}

#[tokio::test]
async fn verify_otp_replaces_existing_otp_credential_with_canonical_format() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::ConfigureOtp],
        None,
        None,
    );

    let secret = TotpSecret::from_base32("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP");
    let valid_code = current_totp_code(&secret);
    let enrollment_id = Uuid::now_v7();
    let enrollment = OtpEnrollment {
        id: enrollment_id,
        user_id: user.id,
        secret: secret.base32_encoded().to_string(),
        expires_at: Utc::now() + Duration::minutes(5),
        created_at: Utc::now(),
    };
    let saved_data: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let saved_data_slot = Arc::clone(&saved_data);

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.otp_enrollment_repo
        .expect_get_live_enrollment()
        .times(1)
        .returning(move |_, _| {
            let e = enrollment.clone();
            Box::pin(async move { Ok(Some(e)) })
        });
    h.otp_enrollment_repo
        .expect_consume_enrollment_by_id()
        .times(1)
        .withf(move |id, _| *id == enrollment_id)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.credential_repo
        .expect_replace_otp_credential()
        .times(1)
        .returning(move |user_id, secret_data, label, data| {
            *saved_data_slot.lock().unwrap() = Some(data);
            Box::pin(async move {
                Ok(Credential {
                    id: Uuid::now_v7(),
                    salt: None,
                    credential_type: CredentialType::Otp,
                    user_id,
                    user_label: label,
                    secret_data,
                    credential_data: CredentialData::Hash {
                        hash_iterations: 0,
                        algorithm: "HmacSha256".to_string(),
                    },
                    webauthn_credential_id: None,
                    temporary: false,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                })
            })
        });
    h.required_action_repo
        .expect_remove_required_action()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.action_token_repo
        .expect_complete_execution()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(|_, _, _, _| {
            Box::pin(async {
                Ok(OpenedSsoSession {
                    session_id: Uuid::now_v7(),
                    max_age_secs: Some(3600),
                    cookie: "sso-cookie".to_string(),
                })
            })
        });
    h.security_events
        .expect_store_event()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));

    let progress = h
        .build()
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            code: valid_code,
            label: "New Phone".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect("re-enrollment succeeds");

    assert!(matches!(progress, ExecuteActionsProgress::Completed { .. }));
    assert_eq!(
        *saved_data.lock().unwrap(),
        Some(serde_json::json!({
            "subType": "totp",
            "digits": 6,
            "counter": 0,
            "period": 30,
            "algorithm": "HmacSha256",
        }))
    );
}

#[tokio::test]
async fn verify_otp_wrong_code_returns_401_and_allows_retry_without_burning_enrollment() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::ConfigureOtp],
        None,
        None,
    );

    let secret = TotpSecret::from_base32("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP");
    let valid_code = current_totp_code(&secret);
    let wrong_code = if valid_code == "000000" {
        "999999".to_string()
    } else {
        "000000".to_string()
    };
    let enrollment_id = Uuid::now_v7();
    let enrollment = OtpEnrollment {
        id: enrollment_id,
        user_id: user.id,
        secret: secret.base32_encoded().to_string(),
        expires_at: Utc::now() + Duration::minutes(5),
        created_at: Utc::now(),
    };

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    // Both attempts inspect the live enrollment; only the second (valid) attempt consumes it.
    h.otp_enrollment_repo
        .expect_get_live_enrollment()
        .times(2)
        .returning(move |_, _| {
            let e = enrollment.clone();
            Box::pin(async move { Ok(Some(e)) })
        });
    h.otp_enrollment_repo
        .expect_consume_enrollment_by_id()
        .times(1)
        .withf(move |id, _| *id == enrollment_id)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.credential_repo
        .expect_replace_otp_credential()
        .times(1)
        .returning(|user_id, secret_data, label, _| {
            Box::pin(async move {
                Ok(Credential {
                    id: Uuid::now_v7(),
                    salt: None,
                    credential_type: CredentialType::Otp,
                    user_id,
                    user_label: label,
                    secret_data,
                    credential_data: CredentialData::Hash {
                        hash_iterations: 0,
                        algorithm: "HmacSha256".to_string(),
                    },
                    webauthn_credential_id: None,
                    temporary: false,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                })
            })
        });
    h.required_action_repo
        .expect_remove_required_action()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.action_token_repo
        .expect_complete_execution()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(|_, _, _, _| {
            Box::pin(async {
                Ok(OpenedSsoSession {
                    session_id: Uuid::now_v7(),
                    max_age_secs: Some(3600),
                    cookie: "sso-cookie".to_string(),
                })
            })
        });
    h.security_events
        .expect_store_event()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));

    let service = h.build();

    let err = service
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            code: wrong_code,
            label: "Phone".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));

    let progress = service
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            code: valid_code,
            label: "Phone".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect("retry with valid code succeeds");
    assert!(matches!(progress, ExecuteActionsProgress::Completed { .. }));
}

#[tokio::test]
async fn verify_otp_missing_enrollment_returns_invalid_action_email_request() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::ConfigureOtp],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.otp_enrollment_repo
        .expect_get_live_enrollment()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(None) }));

    let err = h
        .build()
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            code: "123456".to_string(),
            label: "Phone".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));
}

#[tokio::test]
async fn advance_after_step_rejects_concurrent_cas_conflict() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.hasher.expect_hash_password().returning(|_| {
        Box::pin(async {
            Ok(HashResult {
                hash: "hashed-pw".to_string(),
                salt: "salt".to_string(),
                hash_iterations: 3,
                algorithm: "argon2id".to_string(),
            })
        })
    });
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.password_policy_repo
        .expect_find_by_realm_id()
        .returning(|_| Box::pin(async { Ok(None) }));
    h.credential_repo
        .expect_set_password_credential()
        .times(1)
        .returning(|_, _, temporary| {
            assert!(temporary);
            Box::pin(async { Ok(()) })
        });
    h.credential_repo
        .expect_update_password_credential()
        .times(1)
        .returning(|_, _, _, temporary| {
            assert!(!temporary);
            Box::pin(async { Ok(()) })
        });
    h.password_reset_token_repo
        .expect_delete_all_by_user_id()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    h.required_action_repo
        .expect_remove_required_action()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.token_revocation
        .expect_revoke_all_user_access()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    // Simulate a concurrent step submission winning the CAS update first.
    h.action_token_repo
        .expect_update_remaining_actions()
        .times(1)
        .withf(|_, expected, next| {
            expected == [RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp]
                && next == [RequiredAction::ConfigureOtp]
        })
        .returning(|_, _, _| Box::pin(async { Ok(false) }));

    let err = h
        .build()
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::ActionTokenExpired));
}

#[tokio::test]
async fn webauthn_create_fails_when_challenge_already_consumed() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::ConfigurePasskey],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.action_token_repo
        .expect_consume_webauthn_challenge()
        .times(1)
        .returning(|_| Box::pin(async { Ok(None) }));

    let dummy_credential: RegisterPublicKeyCredential = serde_json::from_value(serde_json::json!({
        "id": "cred-id",
        "rawId": "Y3JlZC1pZA",
        "response": {
            "attestationObject": "o2NmbXRkbm9uZWdhdHRTdG10oGhhdXRoRGF0YVk",
            "clientDataJSON": "eyJ0eXBlIjoid2ViYXV0aG4uY3JlYXRlIn0"
        },
        "type": "public-key"
    }))
    .expect("valid webauthn json");

    let err = h
        .build()
        .execute_action_webauthn_create(ExecuteActionWebAuthnCreateInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            rp_info: WebAuthnRpInfo {
                rp_id: "example.com".to_string(),
                allowed_origin: "https://example.com".to_string(),
            },
            credential: dummy_credential,
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::WebAuthnMissingChallenge));
}

#[tokio::test]
async fn update_password_fails_without_advancing_when_token_revocation_fails() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::UpdatePassword],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.hasher.expect_hash_password().returning(|_| {
        Box::pin(async {
            Ok(HashResult {
                hash: "hashed-pw".to_string(),
                salt: "salt".to_string(),
                hash_iterations: 3,
                algorithm: "argon2id".to_string(),
            })
        })
    });
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.password_policy_repo
        .expect_find_by_realm_id()
        .returning(|_| Box::pin(async { Ok(None) }));
    // Written as temporary=true first...
    h.credential_repo
        .expect_set_password_credential()
        .times(1)
        .returning(|_, _, temporary| {
            assert!(temporary);
            Box::pin(async { Ok(()) })
        });
    // ...then revocation fails, so we must NOT settle the password, clear actions,
    // or advance/complete the execute-actions flow.
    h.token_revocation
        .expect_revoke_all_user_access()
        .times(1)
        .returning(|_, _| Box::pin(async { Err(CoreError::InternalServerError) }));
    h.credential_repo
        .expect_update_password_credential()
        .never();
    h.password_reset_token_repo
        .expect_delete_all_by_user_id()
        .never();
    h.required_action_repo
        .expect_remove_required_action()
        .never();
    h.action_token_repo
        .expect_update_remaining_actions()
        .never();
    h.action_token_repo.expect_complete_execution().never();
    h.sso_session.expect_open_for_action_link().never();

    let err = h
        .build()
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InternalServerError));
}

#[tokio::test]
async fn verify_otp_rejects_overlong_label_before_mutating_enrollment_or_credentials() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::ConfigureOtp],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    // Must reject before inspecting/consuming enrollment or touching credentials.
    h.otp_enrollment_repo.expect_get_live_enrollment().never();
    h.otp_enrollment_repo
        .expect_consume_enrollment_by_id()
        .never();
    h.credential_repo.expect_replace_otp_credential().never();

    let err = h
        .build()
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            code: "123456".to_string(),
            label: "x".repeat(256),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));
}

#[tokio::test]
async fn start_defers_verify_email_behind_update_password_and_completes_it_in_order() {
    let realm = realm_with_settings(false);
    let mut user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    user.email_verified = false;
    let token_id = Uuid::now_v7();
    let now = Utc::now();

    // Phase 1: `start` with `[UpdatePassword, VerifyEmail]` must NOT verify email yet.
    {
        let action_token = make_action_token(
            user.id,
            realm.id,
            token_id,
            vec![RequiredAction::UpdatePassword, RequiredAction::VerifyEmail],
            None,
            None,
            now - Duration::minutes(2),
            now + Duration::hours(1),
        );

        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        h.action_token_repo
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = action_token.clone();
                Box::pin(async move { Ok(Some(t)) })
            });
        h.hasher
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(true) }));
        h.hasher.expect_hash_magic_token().returning(|_| {
            Box::pin(async {
                Ok(HashResult {
                    hash: "$argon2id$exec".to_string(),
                    salt: "salt".to_string(),
                    hash_iterations: 3,
                    algorithm: "argon2id".to_string(),
                })
            })
        });
        let user_clone = user.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });
        h.credential_repo
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(vec![]) }));
        h.required_action_repo
            .expect_get_required_actions()
            .returning(|_| {
                Box::pin(async {
                    Ok(vec![
                        RequiredAction::UpdatePassword,
                        RequiredAction::VerifyEmail,
                    ])
                })
            });
        h.action_token_repo
            .expect_consume_link()
            .times(1)
            .withf(|_, _, remaining, exec_hash| {
                remaining == [RequiredAction::UpdatePassword, RequiredAction::VerifyEmail]
                    && exec_hash.is_some()
            })
            .returning(|_, _, _, _| Box::pin(async { Ok(true) }));
        // Crucial: email must NOT be verified during `start` while UpdatePassword is ahead of it!
        h.user_repo.expect_reconcile_email().never();
        h.user_repo.expect_update_user().never();

        let progress = h
            .build()
            .start_execute_actions(StartExecuteActionsInput {
                realm_name: "acme".to_string(),
                token_id,
                token: "raw-token".to_string(),
                webapp_base_url: "https://auth.example.com".to_string(),
            })
            .await
            .expect("start succeeds");

        match progress {
            ExecuteActionsProgress::Pending {
                current_action,
                remaining_actions,
                completed_actions,
                ..
            } => {
                assert_eq!(current_action, RequiredAction::UpdatePassword);
                assert_eq!(
                    remaining_actions,
                    vec![RequiredAction::UpdatePassword, RequiredAction::VerifyEmail]
                );
                assert!(completed_actions.is_empty());
            }
            ExecuteActionsProgress::Completed { .. } => panic!("expected pending"),
        }
    }

    // Phase 2: completing UpdatePassword now reaches VerifyEmail in order,
    // marks email_verified = true, removes VerifyEmail, and completes the flow.
    {
        let active_token = make_active_token(
            user.id,
            realm.id,
            token_id,
            vec![RequiredAction::UpdatePassword, RequiredAction::VerifyEmail],
            None,
            None,
        );

        let mut h = Harness::new();
        let realm_clone = realm.clone();
        h.realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        h.action_token_repo
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = active_token.clone();
                Box::pin(async move { Ok(Some(t)) })
            });
        h.hasher
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(true) }));
        h.hasher.expect_hash_password().returning(|_| {
            Box::pin(async {
                Ok(HashResult {
                    hash: "hashed-pw".to_string(),
                    salt: "salt".to_string(),
                    hash_iterations: 3,
                    algorithm: "argon2id".to_string(),
                })
            })
        });
        let user_clone = user.clone();
        h.user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });
        h.password_policy_repo
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));
        h.credential_repo
            .expect_set_password_credential()
            .times(1)
            .returning(|_, _, temporary| {
                assert!(temporary);
                Box::pin(async { Ok(()) })
            });
        h.token_revocation
            .expect_revoke_all_user_access()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        h.password_reset_token_repo
            .expect_delete_all_by_user_id()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        h.required_action_repo
            .expect_remove_required_action()
            .times(2)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        h.credential_repo
            .expect_update_password_credential()
            .times(1)
            .returning(|_, _, _, temporary| {
                assert!(!temporary);
                Box::pin(async { Ok(()) })
            });
        h.action_token_repo
            .expect_complete_execution()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(true) }));
        let mut verified_user = user.clone();
        verified_user.email_verified = true;
        h.user_repo
            .expect_reconcile_email()
            .times(1)
            .withf(|_, plan| {
                matches!(
                    plan,
                    crate::domain::user::value_objects::EmailReconciliation::VerifyEnabledMatching { email }
                        if email == "alice@example.com"
                )
            })
            .returning(move |_, _| {
                let u = verified_user.clone();
                Box::pin(async move { Ok(u) })
            });
        h.sso_session
            .expect_open_for_action_link()
            .times(1)
            .returning(|_, _, _, _| {
                Box::pin(async {
                    Ok(OpenedSsoSession {
                        session_id: Uuid::now_v7(),
                        max_age_secs: Some(3600),
                        cookie: "sso-cookie".to_string(),
                    })
                })
            });
        // UserEmailVerified + RequiredActionsCompleted
        h.security_events
            .expect_store_event()
            .times(2)
            .returning(|_| Box::pin(async { Ok(()) }));

        let progress = h
            .build()
            .execute_action_update_password(ExecuteActionUpdatePasswordInput {
                realm_name: "acme".to_string(),
                token_id,
                execution_token: "exec-tok".to_string(),
                new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
                webapp_base_url: "https://auth.example.com".to_string(),
            })
            .await
            .expect("password + verify_email completes flow");

        assert!(matches!(progress, ExecuteActionsProgress::Completed { .. }));
    }
}

#[tokio::test]
async fn start_clears_stale_verify_email_required_action_when_email_already_verified() {
    let realm = realm_with_settings(false);
    let mut user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    user.email_verified = true;

    let token_id = Uuid::now_v7();
    let now = Utc::now();
    let action_token = make_action_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::VerifyEmail],
        None,
        None,
        now - Duration::minutes(2),
        now + Duration::hours(1),
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = action_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.credential_repo
        .expect_get_credentials_by_user_id()
        .returning(|_| Box::pin(async { Ok(vec![]) }));
    // Email is already verified, but stale VerifyEmail required action is still attached.
    h.required_action_repo
        .expect_get_required_actions()
        .returning(|_| Box::pin(async { Ok(vec![RequiredAction::VerifyEmail]) }));
    h.action_token_repo
        .expect_consume_link()
        .times(1)
        .returning(|_, _, _, _| Box::pin(async { Ok(true) }));
    // Should not rewrite the user row when already verified, but MUST remove the stale action.
    h.user_repo.expect_reconcile_email().never();
    h.user_repo.expect_update_user().never();
    let user_id = user.id;
    h.required_action_repo
        .expect_remove_required_action()
        .times(1)
        .withf(move |uid, action| *uid == user_id && *action == RequiredAction::VerifyEmail)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.action_token_repo
        .expect_complete_execution()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(|_, _, _, _| {
            Box::pin(async {
                Ok(OpenedSsoSession {
                    session_id: Uuid::now_v7(),
                    max_age_secs: Some(3600),
                    cookie: "sso-cookie".to_string(),
                })
            })
        });
    h.security_events
        .expect_store_event()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));

    let progress = h
        .build()
        .start_execute_actions(StartExecuteActionsInput {
            realm_name: "acme".to_string(),
            token_id,
            token: "raw-token".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect("completes and clears stale required action");

    assert!(matches!(progress, ExecuteActionsProgress::Completed { .. }));
}

#[tokio::test]
async fn advance_after_step_does_not_complete_token_when_verify_email_update_fails() {
    let realm = realm_with_settings(false);
    let mut user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    user.email_verified = false;

    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::UpdatePassword, RequiredAction::VerifyEmail],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.hasher.expect_hash_password().returning(|_| {
        Box::pin(async {
            Ok(HashResult {
                hash: "hashed-pw".to_string(),
                salt: "salt".to_string(),
                hash_iterations: 3,
                algorithm: "argon2id".to_string(),
            })
        })
    });
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.password_policy_repo
        .expect_find_by_realm_id()
        .returning(|_| Box::pin(async { Ok(None) }));
    h.credential_repo
        .expect_set_password_credential()
        .times(1)
        .returning(|_, _, _| Box::pin(async { Ok(()) }));
    h.token_revocation
        .expect_revoke_all_user_access()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.password_reset_token_repo
        .expect_delete_all_by_user_id()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    h.required_action_repo
        .expect_remove_required_action()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.credential_repo
        .expect_update_password_credential()
        .times(1)
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    h.user_repo
        .expect_reconcile_email()
        .times(1)
        .returning(|_, _| Box::pin(async { Err(CoreError::InternalServerError) }));
    // Must NOT mark the action token completed or advance remaining_actions when update_user fails.
    h.action_token_repo.expect_complete_execution().never();
    h.action_token_repo
        .expect_update_remaining_actions()
        .never();

    let err = h
        .build()
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect_err("transient update_user failure must bubble before completing action token");

    assert!(matches!(err, CoreError::InternalServerError));
}

#[tokio::test]
async fn verify_otp_rejects_nul_byte_in_label_before_mutating_credentials() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );

    let token_id = Uuid::now_v7();
    let action_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::ConfigureOtp],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = action_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.otp_enrollment_repo.expect_get_live_enrollment().never();
    h.credential_repo.expect_delete_by_id().never();

    let err = h
        .build()
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            code: "123456".to_string(),
            label: "bad\0label".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect_err("label containing NUL byte must be rejected");

    assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));
}

#[tokio::test]
async fn sso_session_failure_leaves_action_token_uncompleted_for_retry() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );

    let token_id = Uuid::now_v7();
    let action_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::UpdatePassword],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = action_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    h.hasher.expect_hash_password().returning(|_| {
        Box::pin(async {
            Ok(HashResult {
                hash: "hashed-pw".to_string(),
                salt: "salt".to_string(),
                hash_iterations: 3,
                algorithm: "argon2id".to_string(),
            })
        })
    });
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.password_policy_repo
        .expect_find_by_realm_id()
        .returning(|_| Box::pin(async { Ok(None) }));
    h.credential_repo
        .expect_set_password_credential()
        .times(1)
        .returning(|_, _, _| Box::pin(async { Ok(()) }));
    h.required_action_repo
        .expect_remove_required_action()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.token_revocation
        .expect_revoke_all_user_access()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    h.password_reset_token_repo
        .expect_delete_all_by_user_id()
        .returning(|_| Box::pin(async { Ok(()) }));
    h.credential_repo
        .expect_update_password_credential()
        .times(1)
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(|_, _, _, _| Box::pin(async { Err(CoreError::InternalServerError) }));
    // Must NOT mark the action token completed when SSO session creation fails.
    h.action_token_repo.expect_complete_execution().never();
    h.security_events.expect_store_event().never();

    let err = h
        .build()
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect_err("SSO session failure must bubble before completing action token");

    assert!(matches!(err, CoreError::InternalServerError));
}

#[tokio::test]
async fn send_rejects_update_password_for_federated_user() {
    let realm = realm_with_settings(false);
    let admin = create_test_user_identity_with_realm(&realm);
    let mut target = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    target.federation_provider_id = Some(Uuid::now_v7());

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    let target_clone = target.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = target_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.action_token_repo.expect_create().never();
    h.outbox.expect_enqueue().never();
    h.outbox.expect_enqueue_action_email().never();

    let err = h
        .build()
        .send_execute_actions_email(
            admin,
            SendExecuteActionsEmailInput {
                realm_name: "acme".to_string(),
                user_id: target.id,
                actions: vec![RequiredAction::UpdatePassword],
                client_id: None,
                redirect_uri: None,
                lifespan_seconds: None,
                base_url: "https://auth.example.com".to_string(),
                user_agent: None,
            },
        )
        .await
        .expect_err("federated user must not receive update_password action email");

    assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));
}

#[tokio::test]
async fn execute_action_update_password_rejects_federated_user() {
    let realm = realm_with_settings(false);
    let mut user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    user.federation_provider_id = Some(Uuid::now_v7());

    let token_id = Uuid::now_v7();
    let active_token = make_active_token(
        user.id,
        realm.id,
        token_id,
        vec![RequiredAction::UpdatePassword],
        None,
        None,
    );

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = active_token.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.credential_repo.expect_set_password_credential().never();
    h.credential_repo
        .expect_update_password_credential()
        .never();

    let err = h
        .build()
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: "acme".to_string(),
            token_id,
            execution_token: "exec-tok".to_string(),
            new_password: "Correct-Horse-Battery-Staple-99!".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect_err("federated user must not update local password via execute-actions");

    assert!(matches!(err, CoreError::InvalidActionEmailRequest(_)));
}

#[tokio::test]
async fn complete_action_flow_revokes_opened_session_when_finalization_fails() {
    let realm = realm_with_settings(false);
    let user = create_test_user_with_params_and_realm(
        &realm,
        "alice",
        "alice@example.com".to_string(),
        true,
    );
    let token_id = Uuid::now_v7();
    let created_at = Utc::now() - Duration::seconds(5);
    let action_token = ActionToken {
        id: Uuid::now_v7(),
        user_id: user.id,
        realm_id: realm.id.into(),
        email: "alice@example.com".to_string(),
        token_id,
        token_hash: "hashed-link-token".to_string(),
        actions: vec![RequiredAction::VerifyEmail],
        remaining_actions: vec![RequiredAction::VerifyEmail],
        client_id: None,
        redirect_uri: None,
        execution_token_hash: None,
        webauthn_challenge: None,
        webauthn_challenge_issued_at: None,
        created_at,
        expires_at: Utc::now() + Duration::hours(1),
        consumed_at: None,
        completed_at: None,
    };
    let opened_session_id = Uuid::now_v7();

    let mut h = Harness::new();
    let realm_clone = realm.clone();
    h.realm_repo.expect_get_by_name().returning(move |_| {
        let r = realm_clone.clone();
        Box::pin(async move { Ok(Some(r)) })
    });
    let tok_clone = action_token.clone();
    h.action_token_repo
        .expect_get_by_token_id()
        .returning(move |_| {
            let t = tok_clone.clone();
            Box::pin(async move { Ok(Some(t)) })
        });
    h.hasher
        .expect_verify_magic_token()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    let user_clone = user.clone();
    h.user_repo.expect_get_by_id().returning(move |_| {
        let u = user_clone.clone();
        Box::pin(async move { Ok(Unscoped::new(u)) })
    });
    h.credential_repo
        .expect_get_credentials_by_user_id()
        .returning(|_| Box::pin(async { Ok(vec![]) }));
    h.required_action_repo
        .expect_get_required_actions()
        .returning(|_| Box::pin(async { Ok(vec![]) }));
    h.action_token_repo
        .expect_consume_link()
        .times(1)
        .returning(|_, _, _, _| Box::pin(async { Ok(true) }));
    h.sso_session
        .expect_open_for_action_link()
        .times(1)
        .returning(move |_, _, _, _| {
            Box::pin(async move {
                Ok(OpenedSsoSession {
                    session_id: opened_session_id,
                    max_age_secs: Some(3600),
                    cookie: "sso-cookie-value".to_string(),
                })
            })
        });
    h.action_token_repo
        .expect_complete_execution()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(false) }));
    h.sso_session
        .expect_revoke_opened_session()
        .times(1)
        .withf(move |_, sid| *sid == opened_session_id)
        .returning(|_, _| Box::pin(async { Ok(()) }));

    let err = h
        .build()
        .start_execute_actions(StartExecuteActionsInput {
            realm_name: "acme".to_string(),
            token_id,
            token: "raw-token".to_string(),
            webapp_base_url: "https://auth.example.com".to_string(),
        })
        .await
        .expect_err("concurrent completion must return ActionTokenExpired");

    assert!(matches!(err, CoreError::ActionTokenExpired));
}
