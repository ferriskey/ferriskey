use std::sync::Arc;

use ferriskey_abyss::identity_provider::IdentityProviderId;
use ferriskey_abyss::identity_provider::mapper::{
    AppliedPlan, EffectOutcome, IdentityProviderMapper, IdentityProviderMapperRepository,
    MapperGrant, MappingPlan,
};
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::realm::RealmId;
use uuid::Uuid;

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
    ) -> Result<IdentityProviderMapper, CoreError> {
        self.inner.update(mapper).await
    }

    async fn delete(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> Result<(), CoreError> {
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
            self.state.changed();
        }
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use ferriskey_abyss::identity_provider::mapper::ports::MockIdentityProviderMapperRepository;
    use ferriskey_abyss::identity_provider::mapper::{
        AppliedEffect, MapperSkip, MapperTarget, MappingEffect,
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
}
