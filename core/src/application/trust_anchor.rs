use crate::domain::{
    authentication::value_objects::Identity,
    certificate::{
        CreateTrustAnchorInput, TrustAnchor, TrustAnchorReference, TrustAnchorService,
        UpdateTrustAnchorInput,
    },
    common::entities::app_errors::CoreError,
};

use super::ApplicationService;

impl TrustAnchorService for ApplicationService {
    async fn create_trust_anchor(
        &self,
        identity: Identity,
        input: CreateTrustAnchorInput,
    ) -> Result<TrustAnchor, CoreError> {
        self.trust_anchor_service
            .create_trust_anchor(identity, input)
            .await
    }

    async fn list_trust_anchors(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> Result<Vec<TrustAnchor>, CoreError> {
        self.trust_anchor_service
            .list_trust_anchors(identity, realm_name)
            .await
    }

    async fn get_trust_anchor(
        &self,
        identity: Identity,
        reference: TrustAnchorReference,
    ) -> Result<TrustAnchor, CoreError> {
        self.trust_anchor_service
            .get_trust_anchor(identity, reference)
            .await
    }

    async fn delete_trust_anchor(
        &self,
        identity: Identity,
        reference: TrustAnchorReference,
    ) -> Result<(), CoreError> {
        self.trust_anchor_service
            .delete_trust_anchor(identity, reference)
            .await
    }

    async fn update_trust_anchor(
        &self,
        identity: Identity,
        input: UpdateTrustAnchorInput,
    ) -> Result<TrustAnchor, CoreError> {
        self.trust_anchor_service
            .update_trust_anchor(identity, input)
            .await
    }
}
