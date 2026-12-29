//! The `Policy` trait and `ensure_policy` live in the kernel crate
//! `ferriskey-domain`; `FerriskeyPolicy`, the engine implementing them, lives in
//! `ferriskey-authz`. Re-exported here so existing
//! `crate::domain::common::policies::{FerriskeyPolicy, Policy, ensure_policy}`
//! call sites keep compiling.
use uuid::Uuid;

use crate::domain::{
    authentication::value_objects::Identity, common::entities::app_errors::CoreError,
    realm::entities::Realm, role::ports::RolePolicy,
};

pub use ferriskey_authz::FerriskeyPolicy;
pub use ferriskey_domain::common::policies::{Policy, ensure_policy};

pub(crate) async fn ensure_can_change_client_role<P: RolePolicy>(
    policy: &P,
    identity: &Identity,
    realm: &Realm,
    client_id: Option<Uuid>,
) -> Result<(), CoreError> {
    if policy
        .can_change_client_role(identity, realm, client_id)
        .await?
    {
        return Ok(());
    }

    Err(CoreError::Forbidden(
        "only an administrator of the master realm can change or assign a role of a realm management client"
            .to_string(),
    ))
}
