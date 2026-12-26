use std::sync::Arc;

use chrono::{DateTime, SubsecRound, Utc};
use serde_json::json;
use tracing::{error, instrument};

use crate::domain::authentication::value_objects::Identity;
use crate::domain::certificate::{
    CreateTrustAnchorInput, MAX_TRUST_ANCHORS_PER_REALM, RevocationSettings, TrustAnchor,
    TrustAnchorChange, TrustAnchorReference, TrustAnchorRepository, TrustAnchorService,
    UnknownRevocationStatus, UpdateTrustAnchorInput, parse_ca_certificate_pem,
};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::generate_uuid_v7;
use crate::domain::common::policies::ensure_policy;
use crate::domain::realm::entities::RealmScope;
use crate::domain::realm::ports::{RealmPolicy, RealmRepository};
use crate::domain::seawatch::{
    EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType,
};

const MAX_NAME_LEN: usize = 255;
const TRUST_ANCHOR_TARGET: &str = "trust_anchor";

fn stored_now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

fn validated_name(name: &str) -> Result<&str, CoreError> {
    let name = name.trim();
    let length = name.chars().count();
    if length == 0 || length > MAX_NAME_LEN {
        return Err(CoreError::InvalidCertificate(format!(
            "the name must be between 1 and {MAX_NAME_LEN} characters"
        )));
    }
    Ok(name)
}

fn validated_revocation(revocation: &RevocationSettings) -> Result<(), CoreError> {
    revocation
        .validate()
        .map_err(|error| CoreError::InvalidCertificate(error.to_string()))
}

#[derive(Clone, Debug)]
pub struct TrustAnchorServiceImpl<T, P, RR, SE>
where
    T: TrustAnchorRepository,
    P: RealmPolicy,
    RR: RealmRepository,
    SE: SecurityEventRepository,
{
    trust_anchor_repository: Arc<T>,
    policy: Arc<P>,
    realm_repository: Arc<RR>,
    security_event_repository: Arc<SE>,
}

impl<T, P, RR, SE> TrustAnchorServiceImpl<T, P, RR, SE>
where
    T: TrustAnchorRepository,
    P: RealmPolicy,
    RR: RealmRepository,
    SE: SecurityEventRepository,
{
    pub fn new(
        trust_anchor_repository: Arc<T>,
        policy: Arc<P>,
        realm_repository: Arc<RR>,
        security_event_repository: Arc<SE>,
    ) -> Self {
        Self {
            trust_anchor_repository,
            policy,
            realm_repository,
            security_event_repository,
        }
    }

    async fn record(
        &self,
        identity: &Identity,
        event_type: SecurityEventType,
        anchor: &TrustAnchor,
    ) {
        let revocation = anchor.revocation.without_queries();
        let recorded = self
            .security_event_repository
            .store_event(
                SecurityEvent::new(
                    anchor.realm_id,
                    event_type,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target(TRUST_ANCHOR_TARGET.to_string(), anchor.id, None)
                .with_details(json!({
                    "name": anchor.name,
                    "subject": anchor.subject,
                    "thumbprint": anchor.thumbprint,
                    "crl_url": revocation.crl_url,
                    "ocsp_url": revocation.ocsp_url,
                    "accept_unknown_revocation_status":
                        revocation.unknown_status == UnknownRevocationStatus::Accept,
                })),
            )
            .await;

        if let Err(error) = recorded {
            error!(trust_anchor.id = %anchor.id, %error, "could not record a trust anchor event");
        }
    }

    /// The query string of a revocation address may hold a key: only a caller who
    /// can change it reads it.
    async fn as_seen_by(
        &self,
        identity: &Identity,
        scope: &RealmScope,
        mut anchors: Vec<TrustAnchor>,
    ) -> Result<Vec<TrustAnchor>, CoreError> {
        if !self
            .policy
            .can_update_realm(identity, scope.realm())
            .await?
        {
            for anchor in &mut anchors {
                anchor.revocation = anchor.revocation.without_queries();
            }
        }
        Ok(anchors)
    }
}

impl<T, P, RR, SE> TrustAnchorService for TrustAnchorServiceImpl<T, P, RR, SE>
where
    T: TrustAnchorRepository,
    P: RealmPolicy,
    RR: RealmRepository,
    SE: SecurityEventRepository,
{
    #[instrument(skip(self, identity, input), fields(realm.name = %input.realm_name))]
    async fn create_trust_anchor(
        &self,
        identity: Identity,
        input: CreateTrustAnchorInput,
    ) -> Result<TrustAnchor, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "insufficient permissions to manage trust anchors",
        )?;
        let name = validated_name(&input.name)?;
        validated_revocation(&input.revocation)?;
        let certificate = parse_ca_certificate_pem(&input.certificate_pem)
            .map_err(|error| CoreError::InvalidCertificate(error.to_string()))?;
        let now = stored_now();
        if certificate.not_after <= now {
            return Err(CoreError::InvalidCertificate(
                "the certificate authority has expired".to_string(),
            ));
        }
        let anchor = TrustAnchor {
            id: generate_uuid_v7(),
            realm_id: scope.id(),
            name: name.to_string(),
            certificate_der: certificate.der,
            thumbprint: certificate.thumbprint,
            subject: certificate.subject,
            not_before: certificate.not_before,
            not_after: certificate.not_after,
            created_at: now,
            updated_at: now,
            revocation: input.revocation,
        };
        self.trust_anchor_repository
            .create(&anchor, MAX_TRUST_ANCHORS_PER_REALM)
            .await?;
        self.record(&identity, SecurityEventType::TrustAnchorCreated, &anchor)
            .await;
        Ok(anchor)
    }

    #[instrument(skip(self, identity), fields(realm.name = %realm_name))]
    async fn list_trust_anchors(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> Result<Vec<TrustAnchor>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        ensure_policy(
            self.policy.can_view_realm(&identity, scope.realm()).await,
            "insufficient permissions to view trust anchors",
        )?;
        let anchors = self.trust_anchor_repository.list(scope.id()).await?;
        self.as_seen_by(&identity, &scope, anchors).await
    }

    #[instrument(
        skip(self, identity),
        fields(realm.name = %reference.realm_name, trust_anchor.id = %reference.id)
    )]
    async fn get_trust_anchor(
        &self,
        identity: Identity,
        reference: TrustAnchorReference,
    ) -> Result<TrustAnchor, CoreError> {
        let scope =
            RealmScope::resolve(self.realm_repository.as_ref(), &reference.realm_name).await?;
        ensure_policy(
            self.policy.can_view_realm(&identity, scope.realm()).await,
            "insufficient permissions to view trust anchors",
        )?;
        let anchor = self
            .trust_anchor_repository
            .get(scope.id(), reference.id)
            .await?
            .ok_or(CoreError::NotFound)?;
        self.as_seen_by(&identity, &scope, vec![anchor])
            .await?
            .pop()
            .ok_or(CoreError::NotFound)
    }

    #[instrument(
        skip(self, identity),
        fields(realm.name = %reference.realm_name, trust_anchor.id = %reference.id)
    )]
    async fn delete_trust_anchor(
        &self,
        identity: Identity,
        reference: TrustAnchorReference,
    ) -> Result<(), CoreError> {
        let scope =
            RealmScope::resolve(self.realm_repository.as_ref(), &reference.realm_name).await?;
        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "insufficient permissions to manage trust anchors",
        )?;
        let anchor = self
            .trust_anchor_repository
            .get(scope.id(), reference.id)
            .await?
            .ok_or(CoreError::NotFound)?;
        self.trust_anchor_repository
            .delete(scope.id(), anchor.id)
            .await?;
        self.record(&identity, SecurityEventType::TrustAnchorDeleted, &anchor)
            .await;
        Ok(())
    }

    #[instrument(
        skip(self, identity, input),
        fields(realm.name = %input.reference.realm_name, trust_anchor.id = %input.reference.id)
    )]
    async fn update_trust_anchor(
        &self,
        identity: Identity,
        input: UpdateTrustAnchorInput,
    ) -> Result<TrustAnchor, CoreError> {
        let scope =
            RealmScope::resolve(self.realm_repository.as_ref(), &input.reference.realm_name)
                .await?;
        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "insufficient permissions to manage trust anchors",
        )?;
        let name = validated_name(&input.name)?.to_string();
        let named = input.revocation.clone();
        validated_revocation(&named.applied_to(RevocationSettings::default()))?;

        let anchor = self
            .trust_anchor_repository
            .update(TrustAnchorChange {
                realm_id: scope.id(),
                id: input.reference.id,
                name,
                revocation: input.revocation,
                updated_at: stored_now(),
            })
            .await?;
        self.record(&identity, SecurityEventType::TrustAnchorUpdated, &anchor)
            .await;
        Ok(anchor)
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;

    use super::*;
    use crate::domain::certificate::RevocationChange;
    use crate::domain::certificate::trust_anchor::MockTrustAnchorRepository;
    use crate::domain::client::ports::MockClientRepository;
    use crate::domain::common::policies::FerriskeyPolicy;
    use crate::domain::common::services::tests::{
        create_test_realm_with_name, create_test_user_identity_with_realm,
    };
    use crate::domain::realm::entities::{Realm, RealmId};
    use crate::domain::realm::ports::MockRealmRepository;
    use crate::domain::role::entities::Role;
    use crate::domain::role::entities::permission::Permissions;
    use crate::domain::seawatch::ports::MockSecurityEventRepository;
    use crate::domain::user::ports::{MockUserRepository, MockUserRoleRepository};
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    use uuid::Uuid;

    type TestService = TrustAnchorServiceImpl<
        MockTrustAnchorRepository,
        FerriskeyPolicy<MockUserRepository, MockClientRepository, MockUserRoleRepository>,
        MockRealmRepository,
        MockSecurityEventRepository,
    >;

    fn params_of(is_ca: IsCa) -> CertificateParams {
        let mut params = CertificateParams::new(Vec::new()).expect("params");
        params.is_ca = is_ca;
        params
    }

    fn self_signed(params: CertificateParams) -> String {
        let key = KeyPair::generate().expect("key");
        params.self_signed(&key).expect("certificate").pem()
    }

    fn pem_of(is_ca: IsCa) -> String {
        self_signed(params_of(is_ca))
    }

    fn ca_pem_valid(from: i32, until: i32) -> String {
        let mut params = params_of(IsCa::Ca(BasicConstraints::Unconstrained));
        params.not_before = rcgen::date_time_ymd(from, 1, 1);
        params.not_after = rcgen::date_time_ymd(until, 1, 1);
        self_signed(params)
    }

    fn ca_pem() -> String {
        pem_of(IsCa::Ca(BasicConstraints::Unconstrained))
    }

    fn leaf_pem() -> String {
        pem_of(IsCa::NoCa)
    }

    fn fixture() -> (Realm, Identity) {
        let mut realm = create_test_realm_with_name("test-realm");
        realm.id = RealmId::from(Uuid::new_v4());
        let identity = create_test_user_identity_with_realm(&realm);
        (realm, identity)
    }

    fn service(
        realm: &Realm,
        caller: Vec<String>,
        anchors: MockTrustAnchorRepository,
    ) -> TestService {
        service_recording(realm, caller, anchors, MockSecurityEventRepository::new())
    }

    fn recording(
        event_type: SecurityEventType,
        anchor_id: Option<Uuid>,
    ) -> MockSecurityEventRepository {
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .withf(move |event| {
                event.event_type == event_type
                    && event.target_type.as_deref() == Some(TRUST_ANCHOR_TARGET)
                    && event.target_id.is_some()
                    && anchor_id.is_none_or(|id| event.target_id == Some(id))
            })
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        events
    }

    fn service_recording(
        realm: &Realm,
        caller: Vec<String>,
        anchors: MockTrustAnchorRepository,
        events: MockSecurityEventRepository,
    ) -> TestService {
        let mut realm_repository = MockRealmRepository::new();
        let found = realm.clone();
        realm_repository.expect_get_by_name().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        let caller_roles = vec![Role {
            id: Uuid::new_v4(),
            name: "r".to_string(),
            description: None,
            permissions: caller,
            realm_id: realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }];
        let mut user_roles = MockUserRoleRepository::new();
        user_roles.expect_get_user_roles().returning(move |_| {
            let roles = caller_roles.clone();
            Box::pin(async move { Ok(roles) })
        });
        let policy = FerriskeyPolicy::new(
            Arc::new(MockUserRepository::new()),
            Arc::new(MockClientRepository::new()),
            Arc::new(user_roles),
        );
        TrustAnchorServiceImpl::new(
            Arc::new(anchors),
            Arc::new(policy),
            Arc::new(realm_repository),
            Arc::new(events),
        )
    }

    fn manager() -> Vec<String> {
        vec![Permissions::ManageRealm.name()]
    }

    fn viewer() -> Vec<String> {
        vec![Permissions::ViewRealm.name()]
    }

    fn nobody() -> Vec<String> {
        Vec::new()
    }

    fn input(name: &str, certificate_pem: String) -> CreateTrustAnchorInput {
        CreateTrustAnchorInput {
            realm_name: "test-realm".to_string(),
            name: name.to_string(),
            certificate_pem,
            revocation: RevocationSettings::default(),
        }
    }

    fn reference(id: Uuid) -> TrustAnchorReference {
        TrustAnchorReference {
            realm_name: "test-realm".to_string(),
            id,
        }
    }

    fn untouched() -> MockTrustAnchorRepository {
        let mut anchors = MockTrustAnchorRepository::new();
        anchors.expect_create().never();
        anchors.expect_list().never();
        anchors.expect_get().never();
        anchors.expect_delete().never();
        anchors
    }

    fn stored(realm: &Realm) -> TrustAnchor {
        let certificate = parse_ca_certificate_pem(&ca_pem()).expect("ca");
        TrustAnchor {
            id: Uuid::new_v4(),
            realm_id: realm.id,
            name: "anchor".to_string(),
            certificate_der: certificate.der,
            thumbprint: certificate.thumbprint,
            subject: certificate.subject,
            not_before: certificate.not_before,
            not_after: certificate.not_after,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            revocation: RevocationSettings::default(),
        }
    }

    fn crl_only(url: &str) -> RevocationSettings {
        RevocationSettings {
            crl_url: Some(url.to_string()),
            ..RevocationSettings::default()
        }
    }

    fn update_input(id: Uuid, name: &str, revocation: RevocationChange) -> UpdateTrustAnchorInput {
        UpdateTrustAnchorInput {
            reference: reference(id),
            name: name.to_string(),
            revocation,
        }
    }

    #[tokio::test]
    async fn create_is_forbidden_without_manage_realm() {
        let (realm, identity) = fixture();
        let service = service(&realm, viewer(), untouched());

        let result = service
            .create_trust_anchor(identity, input("a", ca_pem()))
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn delete_is_forbidden_without_manage_realm() {
        let (realm, identity) = fixture();
        let service = service(&realm, viewer(), untouched());

        let result = service
            .delete_trust_anchor(identity, reference(Uuid::new_v4()))
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_is_forbidden_without_view_realm() {
        let (realm, identity) = fixture();
        let service = service(&realm, nobody(), untouched());

        let result = service
            .list_trust_anchors(identity, "test-realm".to_string())
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn get_is_forbidden_without_view_realm() {
        let (realm, identity) = fixture();
        let service = service(&realm, nobody(), untouched());

        let result = service
            .get_trust_anchor(identity, reference(Uuid::new_v4()))
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_a_certificate_that_is_not_a_ca() {
        let (realm, identity) = fixture();
        let service = service(&realm, manager(), untouched());

        let result = service
            .create_trust_anchor(identity, input("a", leaf_pem()))
            .await;

        assert!(
            matches!(result, Err(CoreError::InvalidCertificate(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_an_expired_authority() {
        let (realm, identity) = fixture();
        let service = service(&realm, manager(), untouched());

        let result = service
            .create_trust_anchor(identity, input("a", ca_pem_valid(2020, 2021)))
            .await;

        assert!(
            matches!(&result, Err(CoreError::InvalidCertificate(reason)) if reason.contains("expired")),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_accepts_an_authority_that_is_not_valid_yet() {
        let (realm, identity) = fixture();
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_create()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let service = service_recording(
            &realm,
            manager(),
            anchors,
            recording(SecurityEventType::TrustAnchorCreated, None),
        );

        let result = service
            .create_trust_anchor(identity, input("a", ca_pem_valid(2090, 2091)))
            .await;

        assert!(result.is_ok(), "got {result:?}");
    }

    #[tokio::test]
    async fn create_past_the_limit_is_refused_and_leaves_no_event() {
        let (realm, identity) = fixture();
        let mut anchors = MockTrustAnchorRepository::new();
        anchors.expect_create().returning(|_, limit| {
            Box::pin(async move { Err(CoreError::TrustAnchorLimitReached(limit)) })
        });
        let service = service(&realm, manager(), anchors);

        let result = service
            .create_trust_anchor(identity, input("a", ca_pem()))
            .await;

        assert!(
            matches!(result, Err(CoreError::TrustAnchorLimitReached(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_unreadable_pem() {
        let (realm, identity) = fixture();
        let service = service(&realm, manager(), untouched());

        let result = service
            .create_trust_anchor(identity, input("a", "not a pem".to_string()))
            .await;

        assert!(
            matches!(result, Err(CoreError::InvalidCertificate(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_an_empty_or_blank_name() {
        let (realm, identity) = fixture();
        let service = service(&realm, manager(), untouched());

        let empty = service
            .create_trust_anchor(identity.clone(), input("", ca_pem()))
            .await;
        let blank = service
            .create_trust_anchor(identity, input("   ", ca_pem()))
            .await;

        assert!(matches!(empty, Err(CoreError::InvalidCertificate(_))));
        assert!(matches!(blank, Err(CoreError::InvalidCertificate(_))));
    }

    #[tokio::test]
    async fn create_refuses_a_name_that_is_too_long() {
        let (realm, identity) = fixture();
        let service = service(&realm, manager(), untouched());

        let result = service
            .create_trust_anchor(identity, input(&"a".repeat(256), ca_pem()))
            .await;

        assert!(matches!(result, Err(CoreError::InvalidCertificate(_))));
    }

    #[tokio::test]
    async fn create_stores_the_anchor_in_the_realm_of_the_request() {
        let (realm, identity) = fixture();
        let realm_id = realm.id;
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_create()
            .withf(move |anchor, limit| {
                anchor.realm_id == realm_id
                    && anchor.name == "my ca"
                    && *limit == MAX_TRUST_ANCHORS_PER_REALM
            })
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let service = service_recording(
            &realm,
            manager(),
            anchors,
            recording(SecurityEventType::TrustAnchorCreated, None),
        );

        let created = service
            .create_trust_anchor(identity, input("  my ca  ", ca_pem()))
            .await
            .expect("created");

        assert_eq!(created.realm_id, realm.id);
        assert_eq!(created.name, "my ca");
    }

    #[tokio::test]
    async fn list_asks_for_the_realm_of_the_request() {
        let (realm, identity) = fixture();
        let realm_id = realm.id;
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_list()
            .withf(move |id| *id == realm_id)
            .times(1)
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        let service = service(&realm, viewer(), anchors);

        let listed = service
            .list_trust_anchors(identity, "test-realm".to_string())
            .await
            .expect("listed");

        assert!(listed.is_empty());
    }

    #[tokio::test]
    async fn get_of_an_unknown_id_is_not_found() {
        let (realm, identity) = fixture();
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_get()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        let service = service(&realm, viewer(), anchors);

        let result = service
            .get_trust_anchor(identity, reference(Uuid::new_v4()))
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)), "got {result:?}");
    }

    #[tokio::test]
    async fn get_asks_for_the_realm_of_the_request() {
        let (realm, identity) = fixture();
        let realm_id = realm.id;
        let anchor = stored(&realm);
        let id = anchor.id;
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_get()
            .withf(move |realm, wanted| *realm == realm_id && *wanted == id)
            .times(1)
            .returning(move |_, _| {
                let anchor = anchor.clone();
                Box::pin(async move { Ok(Some(anchor)) })
            });
        let service = service(&realm, viewer(), anchors);

        let found = service
            .get_trust_anchor(identity, reference(id))
            .await
            .expect("found");

        assert_eq!(found.id, id);
    }

    #[tokio::test]
    async fn delete_asks_for_the_realm_of_the_request() {
        let (realm, identity) = fixture();
        let realm_id = realm.id;
        let anchor = stored(&realm);
        let id = anchor.id;
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_get()
            .withf(move |realm, wanted| *realm == realm_id && *wanted == id)
            .times(1)
            .returning(move |_, _| {
                let anchor = anchor.clone();
                Box::pin(async move { Ok(Some(anchor)) })
            });
        anchors
            .expect_delete()
            .withf(move |realm, wanted| *realm == realm_id && *wanted == id)
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let service = service_recording(
            &realm,
            manager(),
            anchors,
            recording(SecurityEventType::TrustAnchorDeleted, Some(id)),
        );

        let result = service.delete_trust_anchor(identity, reference(id)).await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn delete_of_an_unknown_id_is_not_found_and_leaves_no_event() {
        let (realm, identity) = fixture();
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_get()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        anchors.expect_delete().never();
        let service = service(&realm, manager(), anchors);

        let result = service
            .delete_trust_anchor(identity, reference(Uuid::new_v4()))
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)), "got {result:?}");
    }

    #[tokio::test]
    async fn update_is_forbidden_without_manage_realm() {
        let (realm, identity) = fixture();
        let service = service(&realm, viewer(), untouched());

        let result = service
            .update_trust_anchor(
                identity,
                update_input(Uuid::new_v4(), "a", RevocationChange::default()),
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn update_of_an_unknown_id_is_not_found_and_records_nothing() {
        let (realm, identity) = fixture();
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_update()
            .returning(|_| Box::pin(async { Err(CoreError::NotFound) }));
        let service = service(&realm, manager(), anchors);

        let result = service
            .update_trust_anchor(
                identity,
                update_input(Uuid::new_v4(), "a", RevocationChange::default()),
            )
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)), "got {result:?}");
    }

    #[tokio::test]
    async fn invalid_sources_are_refused_on_create() {
        let (realm, identity) = fixture();
        let service = service(&realm, manager(), untouched());

        let mut crl = input("a", ca_pem());
        crl.revocation = crl_only("ftp://pki.example/ca.crl");
        let mut ocsp = input("a", ca_pem());
        ocsp.revocation.ocsp_url = Some("not a url".to_string());

        let crl = service.create_trust_anchor(identity.clone(), crl).await;
        let ocsp = service.create_trust_anchor(identity, ocsp).await;

        assert!(
            matches!(crl, Err(CoreError::InvalidCertificate(_))),
            "got {crl:?}"
        );
        assert!(
            matches!(ocsp, Err(CoreError::InvalidCertificate(_))),
            "got {ocsp:?}"
        );
    }

    #[tokio::test]
    async fn invalid_sources_are_refused_on_update() {
        let (realm, identity) = fixture();
        let id = stored(&realm).id;
        let mut anchors = MockTrustAnchorRepository::new();
        anchors.expect_update().never();
        let service = service(&realm, manager(), anchors);
        let crl = RevocationChange {
            crl_url: Some(Some("nope".to_string())),
            ..RevocationChange::default()
        };
        let ocsp = RevocationChange {
            ocsp_url: Some(Some("http://user:pw@ocsp.example".to_string())),
            ..RevocationChange::default()
        };

        let crl = service
            .update_trust_anchor(identity.clone(), update_input(id, "a", crl))
            .await;
        let ocsp = service
            .update_trust_anchor(identity, update_input(id, "a", ocsp))
            .await;

        assert!(
            matches!(crl, Err(CoreError::InvalidCertificate(_))),
            "got {crl:?}"
        );
        assert!(
            matches!(ocsp, Err(CoreError::InvalidCertificate(_))),
            "got {ocsp:?}"
        );
    }

    #[tokio::test]
    async fn update_changes_only_the_name_and_the_settings() {
        let (realm, identity) = fixture();
        let realm_id = realm.id;
        let original = stored(&realm);
        let id = original.id;
        let found = original.clone();
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_update()
            .withf(move |change| change.realm_id == realm_id && change.id == id)
            .times(1)
            .returning(move |change| applying(change, &found));
        let service = service_recording(
            &realm,
            manager(),
            anchors,
            recording(SecurityEventType::TrustAnchorUpdated, Some(id)),
        );
        let revocation = RevocationSettings {
            crl_url: Some("http://pki.example/ca.crl".to_string()),
            ocsp_url: None,
            unknown_status: UnknownRevocationStatus::Accept,
        };

        let updated = service
            .update_trust_anchor(
                identity,
                update_input(
                    id,
                    "  renamed ",
                    RevocationChange {
                        crl_url: Some(revocation.crl_url.clone()),
                        ocsp_url: Some(None),
                        unknown_status: Some(revocation.unknown_status),
                    },
                ),
            )
            .await
            .expect("updated");

        assert_eq!(updated.name, "renamed");
        assert_eq!(updated.revocation, revocation);
        assert!(updated.updated_at > original.updated_at);
        assert_eq!(updated.id, original.id);
        assert_eq!(updated.certificate_der, original.certificate_der);
        assert_eq!(updated.thumbprint, original.thumbprint);
        assert_eq!(updated.subject, original.subject);
        assert_eq!(updated.not_before, original.not_before);
        assert_eq!(updated.not_after, original.not_after);
        assert_eq!(updated.created_at, original.created_at);
    }

    const CRL_WITH_A_KEY: &str = "https://pki.example/ca.crl?key=secret";
    const CRL_WITHOUT_ITS_KEY: &str = "https://pki.example/ca.crl";

    fn applying(
        change: TrustAnchorChange,
        stored: &TrustAnchor,
    ) -> Pin<Box<dyn Future<Output = Result<TrustAnchor, CoreError>> + Send>> {
        let anchor = TrustAnchor {
            name: change.name,
            revocation: change.revocation.applied_to(stored.revocation.clone()),
            updated_at: change.updated_at,
            ..stored.clone()
        };
        Box::pin(async move { Ok(anchor) })
    }

    fn finding(anchor: &TrustAnchor) -> MockTrustAnchorRepository {
        let mut anchors = MockTrustAnchorRepository::new();
        let (listed, found, changed) = (anchor.clone(), anchor.clone(), anchor.clone());
        anchors.expect_list().returning(move |_| {
            let listed = listed.clone();
            Box::pin(async move { Ok(vec![listed]) })
        });
        anchors.expect_get().returning(move |_, _| {
            let found = found.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        anchors
            .expect_update()
            .returning(move |change| applying(change, &changed));
        anchors
            .expect_delete()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        anchors
            .expect_create()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        anchors
    }

    #[test]
    fn issue_2196_a_change_keeps_what_it_does_not_name() {
        let current = RevocationSettings {
            crl_url: Some(CRL_WITH_A_KEY.to_string()),
            ocsp_url: Some("https://ocsp.example/".to_string()),
            unknown_status: UnknownRevocationStatus::Accept,
        };

        assert_eq!(
            RevocationChange::default().applied_to(current.clone()),
            current
        );
        assert_eq!(
            RevocationChange {
                crl_url: Some(None),
                unknown_status: Some(UnknownRevocationStatus::Refuse),
                ..RevocationChange::default()
            }
            .applied_to(current.clone()),
            RevocationSettings {
                crl_url: None,
                unknown_status: UnknownRevocationStatus::Refuse,
                ..current
            }
        );
    }

    #[tokio::test]
    async fn issue_2196_only_a_manager_reads_the_query_of_a_revocation_address() {
        let (realm, identity) = fixture();
        let mut anchor = stored(&realm);
        anchor.revocation = crl_only(CRL_WITH_A_KEY);

        for (caller, expected) in [(manager(), CRL_WITH_A_KEY), (viewer(), CRL_WITHOUT_ITS_KEY)] {
            let service = service(&realm, caller, finding(&anchor));

            let mut seen = service
                .list_trust_anchors(identity.clone(), realm.name.clone())
                .await
                .expect("listed");
            seen.push(
                service
                    .get_trust_anchor(identity.clone(), reference(anchor.id))
                    .await
                    .expect("read"),
            );

            assert_eq!(seen.len(), 2);
            for seen in seen {
                assert_eq!(seen.revocation.crl_url.as_deref(), Some(expected));
            }
        }
    }

    #[tokio::test]
    async fn issue_2196_an_event_leaves_out_the_query_of_a_revocation_address() {
        let (realm, identity) = fixture();
        let mut anchor = stored(&realm);
        anchor.revocation = crl_only(CRL_WITH_A_KEY);
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .withf(|event| {
                event
                    .details
                    .as_ref()
                    .is_some_and(|details| details["crl_url"] == CRL_WITHOUT_ITS_KEY)
            })
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        let service = service_recording(&realm, manager(), finding(&anchor), events);

        let updated = service
            .update_trust_anchor(
                identity,
                update_input(anchor.id, "renamed", RevocationChange::default()),
            )
            .await
            .expect("updated");

        assert_eq!(updated.revocation.crl_url.as_deref(), Some(CRL_WITH_A_KEY));
    }

    #[tokio::test]
    async fn issue_2196_a_write_succeeds_when_its_event_cannot_be_stored() {
        let (realm, identity) = fixture();
        let anchor = stored(&realm);
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .times(3)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        let service = service_recording(&realm, manager(), finding(&anchor), events);

        let created = service
            .create_trust_anchor(identity.clone(), input("a", ca_pem()))
            .await;
        let updated = service
            .update_trust_anchor(
                identity.clone(),
                update_input(anchor.id, "b", RevocationChange::default()),
            )
            .await;
        let deleted = service
            .delete_trust_anchor(identity, reference(anchor.id))
            .await;

        assert!(created.is_ok(), "{created:?}");
        assert!(updated.is_ok(), "{updated:?}");
        assert!(deleted.is_ok(), "{deleted:?}");
    }
}
