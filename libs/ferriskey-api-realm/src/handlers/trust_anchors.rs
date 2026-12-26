use axum::{
    Extension,
    extract::{Path, State},
};
use ferriskey_api_core::api_entities::{
    api_error::{ApiError, ApiErrorBody, ApiErrorResponse, ValidateJson, ValidationErrorResponse},
    response::Response,
};
use ferriskey_api_core::app_state::AppState;
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::certificate::{
    CreateTrustAnchorInput, RevocationChange, RevocationSettings, TrustAnchor,
    TrustAnchorReference, TrustAnchorService, UnknownRevocationStatus, UpdateTrustAnchorInput,
    certificate_pem,
};
use ferriskey_core::domain::common::entities::app_errors::CoreError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::validators::{CreateTrustAnchorValidator, UpdateTrustAnchorValidator};

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct TrustAnchorResponse {
    pub id: Uuid,
    pub name: String,
    pub certificate_pem: String,
    pub thumbprint: String,
    pub subject: String,
    #[schema(format = DateTime)]
    pub not_before: String,
    #[schema(format = DateTime)]
    pub not_after: String,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub updated_at: String,
    pub crl_url: Option<String>,
    pub ocsp_url: Option<String>,
    pub accept_unknown_revocation_status: bool,
}

fn unknown_status(accept: bool) -> UnknownRevocationStatus {
    match accept {
        true => UnknownRevocationStatus::Accept,
        false => UnknownRevocationStatus::Refuse,
    }
}

fn conflict_on_duplicate(error: CoreError) -> ApiError {
    match error {
        CoreError::AlreadyExists => ApiError::Conflict(ApiErrorBody::new(
            "A trust anchor with this name or certificate already exists in the realm",
            "already_exists",
        )),
        other => ApiError::from(other),
    }
}

impl From<TrustAnchor> for TrustAnchorResponse {
    fn from(anchor: TrustAnchor) -> Self {
        Self {
            id: anchor.id,
            name: anchor.name,
            certificate_pem: certificate_pem(&anchor.certificate_der),
            thumbprint: anchor.thumbprint.as_str().to_string(),
            subject: anchor.subject,
            not_before: anchor.not_before.to_rfc3339(),
            not_after: anchor.not_after.to_rfc3339(),
            created_at: anchor.created_at.to_rfc3339(),
            updated_at: anchor.updated_at.to_rfc3339(),
            crl_url: anchor.revocation.crl_url,
            ocsp_url: anchor.revocation.ocsp_url,
            accept_unknown_revocation_status: anchor.revocation.unknown_status
                == UnknownRevocationStatus::Accept,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct TrustAnchorsResponse {
    pub data: Vec<TrustAnchorResponse>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct DeleteTrustAnchorResponse {
    pub count: u32,
}

#[utoipa::path(
    get,
    path = "/{realm_name}/trust-anchors",
    tag = "realm",
    summary = "List the trust anchors of a realm",
    description = "Lists the CA certificates the realm trusts to issue client certificates, oldest first. The query string of a revocation address is left out for a caller who cannot manage the realm.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    responses(
        (status = 200, description = "Trust anchors", body = TrustAnchorsResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Realm not found", body = ApiErrorResponse),
    ),
)]
pub async fn list_trust_anchors(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Response<TrustAnchorsResponse>, ApiError> {
    let anchors = state
        .service
        .list_trust_anchors(identity, realm_name)
        .await?;

    Ok(Response::OK(TrustAnchorsResponse {
        data: anchors.into_iter().map(Into::into).collect(),
    }))
}

#[utoipa::path(
    post,
    path = "/{realm_name}/trust-anchors",
    tag = "realm",
    summary = "Register a trust anchor",
    description = "Registers a CA certificate (PEM) the realm trusts to issue client certificates. Only a certificate authority that has not expired is accepted. The name and the certificate are unique per realm, and a realm holds at most 50 trust anchors.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    request_body = CreateTrustAnchorValidator,
    responses(
        (status = 201, description = "Trust anchor created", body = TrustAnchorResponse),
        (status = 400, description = "Invalid name or certificate, expired certificate, or not a certificate authority", body = ApiErrorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Realm not found", body = ApiErrorResponse),
        (status = 409, description = "Name or certificate already registered in the realm, or limit of trust anchors reached", body = ApiErrorResponse),
        (status = 422, description = "The name or the certificate is empty or too long", body = ValidationErrorResponse),
    ),
)]
pub async fn create_trust_anchor(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    ValidateJson(payload): ValidateJson<CreateTrustAnchorValidator>,
) -> Result<Response<TrustAnchorResponse>, ApiError> {
    let anchor = state
        .service
        .create_trust_anchor(
            identity,
            CreateTrustAnchorInput {
                realm_name,
                name: payload.name,
                certificate_pem: payload.certificate_pem,
                revocation: RevocationSettings {
                    crl_url: payload.crl_url,
                    ocsp_url: payload.ocsp_url,
                    unknown_status: unknown_status(payload.accept_unknown_revocation_status),
                },
            },
        )
        .await
        .map_err(conflict_on_duplicate)?;

    Ok(Response::Created(anchor.into()))
}

#[utoipa::path(
    get,
    path = "/{realm_name}/trust-anchors/{id}",
    tag = "realm",
    summary = "Get a trust anchor",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("id" = Uuid, Path, description = "Trust anchor id"),
    ),
    responses(
        (status = 200, description = "Trust anchor", body = TrustAnchorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Trust anchor or realm not found", body = ApiErrorResponse),
    ),
)]
pub async fn get_trust_anchor(
    Path((realm_name, id)): Path<(String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Response<TrustAnchorResponse>, ApiError> {
    let anchor = state
        .service
        .get_trust_anchor(identity, TrustAnchorReference { realm_name, id })
        .await?;

    Ok(Response::OK(anchor.into()))
}

#[utoipa::path(
    delete,
    path = "/{realm_name}/trust-anchors/{id}",
    tag = "realm",
    summary = "Delete a trust anchor",
    description = "Removes a CA certificate from the realm. Client certificates it issued stop being accepted.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("id" = Uuid, Path, description = "Trust anchor id"),
    ),
    responses(
        (status = 200, description = "Trust anchor deleted", body = DeleteTrustAnchorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Trust anchor or realm not found", body = ApiErrorResponse),
    ),
)]
pub async fn delete_trust_anchor(
    Path((realm_name, id)): Path<(String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Response<DeleteTrustAnchorResponse>, ApiError> {
    state
        .service
        .delete_trust_anchor(identity, TrustAnchorReference { realm_name, id })
        .await?;

    Ok(Response::OK(DeleteTrustAnchorResponse { count: 1 }))
}

#[utoipa::path(
    put,
    path = "/{realm_name}/trust-anchors/{id}",
    tag = "realm",
    summary = "Update a trust anchor",
    description = "Renames a trust anchor and changes its revocation settings. The certificate cannot be changed. A missing setting keeps its value; a null crl_url or ocsp_url removes that source, and without any source revocation is not checked. When the status cannot be read the certificate is refused unless accept_unknown_revocation_status is true.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("id" = Uuid, Path, description = "Trust anchor id"),
    ),
    request_body = UpdateTrustAnchorValidator,
    responses(
        (status = 200, description = "Trust anchor updated", body = TrustAnchorResponse),
        (status = 400, description = "Invalid name or revocation source", body = ApiErrorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Trust anchor or realm not found", body = ApiErrorResponse),
        (status = 409, description = "Name already used by another trust anchor of the realm", body = ApiErrorResponse),
        (status = 422, description = "The name or a revocation address is empty or too long", body = ValidationErrorResponse),
    ),
)]
pub async fn update_trust_anchor(
    Path((realm_name, id)): Path<(String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    ValidateJson(payload): ValidateJson<UpdateTrustAnchorValidator>,
) -> Result<Response<TrustAnchorResponse>, ApiError> {
    let anchor = state
        .service
        .update_trust_anchor(
            identity,
            UpdateTrustAnchorInput {
                reference: TrustAnchorReference { realm_name, id },
                name: payload.name,
                revocation: RevocationChange {
                    crl_url: payload.crl_url,
                    ocsp_url: payload.ocsp_url,
                    unknown_status: payload.accept_unknown_revocation_status.map(unknown_status),
                },
            },
        )
        .await
        .map_err(conflict_on_duplicate)?;

    Ok(Response::OK(anchor.into()))
}
