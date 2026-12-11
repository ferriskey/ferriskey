use std::sync::Arc;

use ferriskey_abyss::identity_provider::IdentityProviderId;
use ferriskey_abyss::identity_provider::mapper::{
    AppliedPlan, EffectOutcome, IdentityProviderMapper, IdentityProviderMapperRepository,
    MapperGrant, MapperSnapshot, MapperTarget, MappingPlan,
};
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::realm::RealmId;
use uuid::Uuid;

use super::change::Change;
use super::state::TokenState;

#[derive(Debug, Clone)]
pub struct InvalidatingIdentityProviderMapperRepository<R> {
    inner: Arc<R>,
    state: Arc<TokenState>,
}

impl<R> InvalidatingIdentityProviderMapperRepository<R> {
    pub fn new(inner: Arc<R>, state: Arc<TokenState>) -> Self {
        Self { inner, state }
    }
}

impl<R: IdentityProviderMapperRepository> IdentityProviderMapperRepository
    for InvalidatingIdentityProviderMapperRepository<R>
{
    async fn create(
        &self,
        mapper: &IdentityProviderMapper,
    ) -> Result<IdentityProviderMapper, CoreError> {
        self.inner.create(mapper).await
    }

    async fn get(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> Result<Option<IdentityProviderMapper>, CoreError> {
        self.inner.get(provider_id, mapper_id).await
    }

    async fn update(
        &self,
        mapper: &IdentityProviderMapper,
        revoke_all_but: Option<Vec<MapperTarget>>,
    ) -> Result<IdentityProviderMapper, CoreError> {
        let revoking = revoke_all_but.is_some();
        let updated = self.inner.update(mapper, revoke_all_but).await?;
        if revoking {
            self.state.changed(Change::Subjects).await;
        }
        Ok(updated)
    }

    async fn delete(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> Result<MapperSnapshot, CoreError> {
        self.inner.delete(provider_id, mapper_id).await
    }

    async fn list_by_provider(
        &self,
        provider_id: IdentityProviderId,
    ) -> Result<Vec<IdentityProviderMapper>, CoreError> {
        self.inner.list_by_provider(provider_id).await
    }

    async fn list_owned(
        &self,
        provider_id: IdentityProviderId,
        user_id: Uuid,
    ) -> Result<Vec<MapperGrant>, CoreError> {
        self.inner.list_owned(provider_id, user_id).await
    }

    async fn apply_plan(
        &self,
        user_id: Uuid,
        realm_id: RealmId,
        plan: &MappingPlan,
    ) -> Result<AppliedPlan, CoreError> {
        let applied = self.inner.apply_plan(user_id, realm_id, plan).await?;
        let wrote = applied
            .effects
            .iter()
            .any(|effect| effect.outcome == EffectOutcome::Applied);
        if wrote {
            self.state.changed(Change::Subjects).await;
        }
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use ferriskey_abyss::identity_provider::mapper::ports::MockIdentityProviderMapperRepository;
    use ferriskey_abyss::identity_provider::mapper::{
        AppliedEffect, IdpMapperConfig, IdpMapperSyncMode, MapperSkip, MappingEffect,
    };

    use super::super::test_support::synced_state;
    use super::*;

    fn returning(outcome: EffectOutcome) -> MockIdentityProviderMapperRepository {
        let mut inner = MockIdentityProviderMapperRepository::new();
        inner.expect_apply_plan().returning(move |_, _, _| {
            let applied = AppliedPlan {
                effects: vec![AppliedEffect {
                    effect: MappingEffect::Grant {
                        mapper_id: Uuid::nil(),
                        target: MapperTarget::Role(Uuid::nil()),
                    },
                    outcome: outcome.clone(),
                }],
            };
            Box::pin(async move { Ok(applied) })
        });
        inner
    }

    async fn generation_after(outcome: EffectOutcome) -> u64 {
        let state = synced_state();
        let repository = InvalidatingIdentityProviderMapperRepository::new(
            Arc::new(returning(outcome)),
            state.clone(),
        );
        repository
            .apply_plan(
                Uuid::nil(),
                RealmId::new(Uuid::nil()),
                &MappingPlan::default(),
            )
            .await
            .expect("applied");
        state.generation()
    }

    #[tokio::test]
    async fn an_applied_plan_invalidates_cached_token_state() {
        assert_eq!(generation_after(EffectOutcome::Applied).await, 1);
    }

    #[tokio::test]
    async fn a_plan_that_wrote_nothing_keeps_the_cache() {
        assert_eq!(generation_after(EffectOutcome::AlreadyPresent).await, 0);
        assert_eq!(
            generation_after(EffectOutcome::Skipped(MapperSkip::TargetDeleted)).await,
            0
        );
    }

    async fn generation_after_update(revoke_all_but: Option<Vec<MapperTarget>>) -> u64 {
        let mut inner = MockIdentityProviderMapperRepository::new();
        inner.expect_update().returning(|mapper, _| {
            let mapper = mapper.clone();
            Box::pin(async move { Ok(mapper) })
        });
        let state = synced_state();
        let repository =
            InvalidatingIdentityProviderMapperRepository::new(Arc::new(inner), state.clone());
        let now = Utc::now();
        let mapper = IdentityProviderMapper {
            id: Uuid::nil(),
            identity_provider_id: IdentityProviderId::new(Uuid::nil()),
            realm_id: RealmId::new(Uuid::nil()),
            name: "m".to_string(),
            sync_mode: IdpMapperSyncMode::Force,
            config: IdpMapperConfig::HardcodedRole {
                role_id: Uuid::nil(),
            },
            created_at: now,
            updated_at: now,
        };
        repository
            .update(&mapper, revoke_all_but)
            .await
            .expect("updated");
        state.generation()
    }

    #[tokio::test]
    async fn an_update_that_revokes_invalidates_cached_token_state() {
        assert_eq!(
            generation_after_update(Some(vec![MapperTarget::Role(Uuid::nil())])).await,
            1
        );
    }

    #[tokio::test]
    async fn an_update_that_revokes_nothing_keeps_the_cache() {
        assert_eq!(generation_after_update(None).await, 0);
    }
}
