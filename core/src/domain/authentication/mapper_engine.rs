use std::collections::{HashMap, HashSet};

use ferriskey_aegis::entities::ProtocolMapper;
use ferriskey_organization::OrganizationId;
use serde_json::Value;
use uuid::Uuid;

use crate::domain::{
    common::entities::app_errors::CoreError, jwt::entities::JwtClaim, realm::entities::RealmId,
};

use super::mappers::{
    audience_mapper::AudienceMapper,
    full_name_mapper::FullNameMapper,
    group_membership_mapper::GroupMembershipMapper,
    hardcoded_claim_mapper::HardcodedClaimMapper,
    org_detail_mapper::OrgDetailMapper,
    org_membership_mapper::OrgMembershipMapper,
    user_attribute_mapper::UserAttributeMapper,
    user_client_role_mapper::{
        CLIENT_ID_PLACEHOLDER, UserClientRoleMapper, client_role_claim_path, client_role_filter,
    },
    user_organization_role_mapper::UserOrganizationRoleMapper,
    user_property_mapper::UserPropertyMapper,
    user_realm_role_mapper::UserRealmRoleMapper,
};

/// Organization membership data available to protocol mappers.
/// Attributes are pre-loaded so mappers don't need repository access.
#[derive(Debug, Clone)]
pub struct ContextOrganization {
    pub id: OrganizationId,
    pub name: String,
    pub alias: String,
    pub domain: Option<String>,
    /// Flat key-value attributes defined on the organization.
    pub attributes: HashMap<String, String>,
    /// Realm-role names scoped to this organization (member-direct + group-inherited).
    /// Powers `organizations.<alias>.roles`.
    pub roles: Vec<String>,
    /// Client-role names scoped to this organization, keyed by the client's string `client_id`.
    /// Powers `organizations.<alias>.clients.<client_id>.roles`.
    pub client_roles: HashMap<String, Vec<String>>,
}

/// A group the user effectively belongs to (directly or via a descendant), with its full path.
#[derive(Debug, Clone)]
pub struct ContextGroup {
    pub id: Uuid,
    /// Organization the group is scoped to. Lets the mapper prefix paths with the org alias
    /// (resolved from `MapperContext::organizations`) to disambiguate multi-org tokens.
    pub organization_id: Uuid,
    pub name: String,
    /// Full path from the root, e.g. `/engineering/backend`.
    pub path: String,
    /// `true` when the user is a *direct* member; `false` when this group is present only as an
    /// ancestor of a direct membership. Lets the group-membership mapper emit direct-only.
    pub direct: bool,
}

/// All user/client/realm data that protocol mappers may need.
/// Assembled once before mapper execution and passed by reference.
#[derive(Debug, Clone)]
pub struct MapperContext {
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub email_verified: bool,
    pub firstname: String,
    pub lastname: String,
    pub realm_roles: Vec<String>,
    /// Client roles keyed by the client's string `client_id` (e.g. `"backend"`).
    /// Populated from user role assignments that are scoped to a specific client.
    pub client_roles: HashMap<String, Vec<String>>,
    pub client_id: String,
    pub client_uuid: Uuid,
    pub realm_name: String,
    pub realm_id: RealmId,
    pub user_attributes: HashMap<String, Value>,
    /// Organizations the user belongs to, with their attributes pre-loaded.
    pub organizations: Vec<ContextOrganization>,
    /// Groups the user effectively belongs to (recursive), with full paths.
    pub groups: Vec<ContextGroup>,
}

/// Which token the mapper should apply to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClaimSources {
    pub organizations: bool,
    pub user_attributes: bool,
}

impl ClaimSources {
    pub fn needed_by(mappers: &[ProtocolMapper]) -> Self {
        let mut sources = Self::default();
        for mapper in mappers {
            match mapper.mapper_type.as_str() {
                "oidc-organization-membership-mapper"
                | "oidc-organization-detail-mapper"
                | "oidc-organization-role-mapper" => sources.organizations = true,
                "oidc-usermodel-attribute-mapper" => sources.user_attributes = true,
                _ => {}
            }
        }
        sources
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenType {
    AccessToken,
    IdToken,
    Introspection,
}

/// The result of mapper execution. Separates flat claims from audience additions
/// since `aud` is a typed Vec<String> on JwtClaim and needs special handling.
#[derive(Debug, Clone, Default)]
pub struct MapperOutput {
    pub claims: HashMap<String, Value>,
    pub additional_audiences: Vec<String>,
}

/// Static dispatch enum for protocol mapper executors.
/// All mapper types are known at compile time, so no dynamic dispatch is needed.
#[derive(Debug)]
enum MapperExecutor {
    UserProperty(UserPropertyMapper),
    FullName(FullNameMapper),
    HardcodedClaim(HardcodedClaimMapper),
    Audience(AudienceMapper),
    UserAttribute(UserAttributeMapper),
    UserClientRole(UserClientRoleMapper),
    UserRealmRole(UserRealmRoleMapper),
    OrgMembership(OrgMembershipMapper),
    OrgDetail(OrgDetailMapper),
    GroupMembership(GroupMembershipMapper),
    UserOrganizationRole(UserOrganizationRoleMapper),
}

impl MapperExecutor {
    fn execute(
        &self,
        config: &Value,
        context: &MapperContext,
        token_type: TokenType,
    ) -> Result<MapperOutput, CoreError> {
        match self {
            Self::UserProperty(m) => m.execute(config, context, token_type),
            Self::FullName(m) => m.execute(config, context, token_type),
            Self::HardcodedClaim(m) => m.execute(config, context, token_type),
            Self::Audience(m) => m.execute(config, context, token_type),
            Self::UserAttribute(m) => m.execute(config, context, token_type),
            Self::UserClientRole(m) => m.execute(config, context, token_type),
            Self::UserRealmRole(m) => m.execute(config, context, token_type),
            Self::OrgMembership(m) => m.execute(config, context, token_type),
            Self::OrgDetail(m) => m.execute(config, context, token_type),
            Self::GroupMembership(m) => m.execute(config, context, token_type),
            Self::UserOrganizationRole(m) => m.execute(config, context, token_type),
        }
    }
}

/// Registry-based engine that dispatches protocol mappers to their executor.
#[derive(Debug)]
pub struct MapperEngine {
    executors: HashMap<String, MapperExecutor>,
}

impl MapperEngine {
    pub fn new() -> Self {
        let mut executors = HashMap::new();
        executors.insert(
            "oidc-usermodel-property-mapper".to_string(),
            MapperExecutor::UserProperty(UserPropertyMapper),
        );
        executors.insert(
            "oidc-full-name-mapper".to_string(),
            MapperExecutor::FullName(FullNameMapper),
        );
        executors.insert(
            "oidc-hardcoded-claim-mapper".to_string(),
            MapperExecutor::HardcodedClaim(HardcodedClaimMapper),
        );
        executors.insert(
            "oidc-audience-mapper".to_string(),
            MapperExecutor::Audience(AudienceMapper),
        );
        executors.insert(
            "oidc-usermodel-attribute-mapper".to_string(),
            MapperExecutor::UserAttribute(UserAttributeMapper),
        );
        executors.insert(
            "oidc-usermodel-realm-role-mapper".to_string(),
            MapperExecutor::UserRealmRole(UserRealmRoleMapper),
        );
        executors.insert(
            "oidc-usermodel-client-role-mapper".to_string(),
            MapperExecutor::UserClientRole(UserClientRoleMapper),
        );
        executors.insert(
            "oidc-organization-membership-mapper".to_string(),
            MapperExecutor::OrgMembership(OrgMembershipMapper),
        );
        executors.insert(
            "oidc-organization-detail-mapper".to_string(),
            MapperExecutor::OrgDetail(OrgDetailMapper),
        );
        executors.insert(
            "oidc-group-membership-mapper".to_string(),
            MapperExecutor::GroupMembership(GroupMembershipMapper),
        );
        executors.insert(
            "oidc-organization-role-mapper".to_string(),
            MapperExecutor::UserOrganizationRole(UserOrganizationRoleMapper),
        );
        Self { executors }
    }

    /// Apply all mappers and produce merged claims + audience additions.
    pub fn apply_mappers(
        &self,
        protocol_mappers: &[ProtocolMapper],
        context: &MapperContext,
        token_type: TokenType,
    ) -> Result<MapperOutput, CoreError> {
        let mut result = MapperOutput::default();

        for mapper in protocol_mappers {
            if let Some(executor) = self.executors.get(&mapper.mapper_type) {
                let output = executor.execute(&mapper.config, context, token_type)?;
                deep_merge(&mut result.claims, output.claims);
                result
                    .additional_audiences
                    .extend(output.additional_audiences);
            } else {
                tracing::warn!(
                    mapper_type = %mapper.mapper_type,
                    mapper_name = %mapper.name,
                    "Unknown mapper type, skipping"
                );
            }
        }

        // Filter out reserved claim names to prevent serde flatten conflicts
        for reserved in RESERVED_CLAIMS {
            result.claims.remove(*reserved);
        }

        Ok(result)
    }
}

impl Default for MapperEngine {
    fn default() -> Self {
        Self::new()
    }
}

const RESERVED_CLAIMS: &[&str] = &[
    "sub",
    "iat",
    "jti",
    "iss",
    "typ",
    "azp",
    "aud",
    "scope",
    "exp",
    "client_id",
    "cnf",
];

/// Resolve the claim name from config, checking `claim.name` first then `token.claim.name`
/// as a legacy fallback (some frontends stored mappers under `token.claim.name`).
pub fn resolve_claim_name<'a>(config: &'a Value, fallback: &'a str) -> &'a str {
    config
        .get("claim.name")
        .or_else(|| config.get("token.claim.name"))
        .and_then(|v| v.as_str())
        .unwrap_or(fallback)
}

fn parse_bool_flag(config: &Value, key: &str) -> Option<bool> {
    config.get(key).and_then(|v| match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => Some(s == "true"),
        _ => None,
    })
}

/// Check if a mapper should apply to the given token type based on its config.
///
/// For `TokenType::Introspection`, `introspection.token.claim` takes precedence;
/// when unset, it falls back to `access.token.claim`, and defaults to `true`.
pub fn should_apply_to_token(config: &Value, token_type: TokenType) -> bool {
    match token_type {
        TokenType::AccessToken => parse_bool_flag(config, "access.token.claim").unwrap_or(true),
        TokenType::IdToken => parse_bool_flag(config, "id.token.claim").unwrap_or(true),
        TokenType::Introspection => parse_bool_flag(config, "introspection.token.claim")
            .or_else(|| parse_bool_flag(config, "access.token.claim"))
            .unwrap_or(true),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MapperClaimTarget {
    ClaimPath(String),
    Audience(String),
    ClientRole(Vec<String>),
    OrgMembership(String),
    OrgRoles(String),
}

fn mapper_target(mapper: &ProtocolMapper) -> Option<MapperClaimTarget> {
    let config = &mapper.config;
    match mapper.mapper_type.as_str() {
        "oidc-usermodel-property-mapper" => {
            let user_attribute = config
                .get("user.attribute")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let claim_name = resolve_claim_name(config, user_attribute);
            (!claim_name.is_empty()).then(|| MapperClaimTarget::ClaimPath(claim_name.to_string()))
        }
        "oidc-full-name-mapper" => Some(MapperClaimTarget::ClaimPath("name".to_string())),
        "oidc-hardcoded-claim-mapper" => {
            let claim_name = resolve_claim_name(config, "");
            (!claim_name.is_empty()).then(|| MapperClaimTarget::ClaimPath(claim_name.to_string()))
        }
        "oidc-audience-mapper" => {
            let audience = config
                .get("included.client.audience")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            (!audience.is_empty()).then(|| MapperClaimTarget::Audience(audience.to_string()))
        }
        "oidc-usermodel-attribute-mapper" => {
            let user_attribute = config
                .get("user.attribute")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let claim_name = resolve_claim_name(config, user_attribute);
            (!claim_name.is_empty() && !user_attribute.is_empty())
                .then(|| MapperClaimTarget::ClaimPath(claim_name.to_string()))
        }
        "oidc-usermodel-realm-role-mapper" => {
            let claim_name = resolve_claim_name(config, "realm_access.roles");
            (!claim_name.is_empty()).then(|| MapperClaimTarget::ClaimPath(claim_name.to_string()))
        }
        "oidc-usermodel-client-role-mapper" => {
            client_role_claim_path(config, client_role_filter(config))
                .map(MapperClaimTarget::ClientRole)
        }
        "oidc-organization-membership-mapper" => {
            let claim_name = config
                .get("claim.name")
                .and_then(|v| v.as_str())
                .unwrap_or("organizations");
            (!claim_name.is_empty())
                .then(|| MapperClaimTarget::OrgMembership(claim_name.to_string()))
        }
        "oidc-organization-detail-mapper" => {
            let claim_name = config
                .get("claim.name")
                .and_then(|v| v.as_str())
                .unwrap_or("organization");
            (!claim_name.is_empty()).then(|| MapperClaimTarget::ClaimPath(claim_name.to_string()))
        }
        "oidc-group-membership-mapper" => {
            let claim_name = config
                .get("claim.name")
                .and_then(|v| v.as_str())
                .unwrap_or("groups");
            (!claim_name.is_empty()).then(|| MapperClaimTarget::ClaimPath(claim_name.to_string()))
        }
        "oidc-organization-role-mapper" => {
            let claim_name = config
                .get("claim.name")
                .and_then(|v| v.as_str())
                .unwrap_or("organizations");
            (!claim_name.is_empty()).then(|| MapperClaimTarget::OrgRoles(claim_name.to_string()))
        }
        _ => None,
    }
}

/// Remove claims emitted into an access token by mappers that disable
/// introspection (`introspection.token.claim = "false"`).
///
/// Mappers disabled for access tokens as well are skipped since they did not
/// populate the access token. Conflicts are resolved with deny-wins: if any
/// active access-token mapper targeting a claim disables introspection, that
/// claim is stripped from the introspection response so an overwritten value
/// cannot leak.
pub fn filter_claims_for_introspection(protocol_mappers: &[ProtocolMapper], claims: &mut JwtClaim) {
    let mut excluded = HashSet::new();
    let mut included = HashSet::new();

    for mapper in protocol_mappers {
        if !should_apply_to_token(&mapper.config, TokenType::AccessToken) {
            continue;
        }
        let Some(target) = mapper_target(mapper) else {
            continue;
        };
        if should_apply_to_token(&mapper.config, TokenType::Introspection) {
            included.insert(target);
        } else {
            excluded.insert(target);
        }
    }

    if excluded.is_empty() {
        return;
    }

    for target in &excluded {
        match target {
            MapperClaimTarget::ClaimPath(path) => {
                remove_claim_at_path(claims, path);
            }
            MapperClaimTarget::Audience(aud) => {
                // Preserve index 0, which holds the token's primary grant, RFC 8707
                // resource, or token-exchange audience; `oidc-audience-mapper` only
                // appends additional audiences after it.
                let mut index = 1;
                while index < claims.aud.len() {
                    if claims.aud[index] == *aud {
                        claims.aud.remove(index);
                    } else {
                        index += 1;
                    }
                }
            }
            MapperClaimTarget::ClientRole(path) => {
                remove_client_roles(claims, path);
            }
            MapperClaimTarget::OrgMembership(path) => {
                let roles_target = MapperClaimTarget::OrgRoles(path.clone());
                if included.contains(&roles_target) && !excluded.contains(&roles_target) {
                    strip_org_subfields_at_path(
                        claims,
                        path,
                        &["id", "name", "alias", "domain", "attributes"],
                    );
                } else {
                    remove_claim_at_path(claims, path);
                }
            }
            MapperClaimTarget::OrgRoles(path) => {
                let membership_target = MapperClaimTarget::OrgMembership(path.clone());
                if included.contains(&membership_target) && !excluded.contains(&membership_target) {
                    strip_org_subfields_at_path(claims, path, &["roles", "clients"]);
                } else {
                    remove_claim_at_path(claims, path);
                }
            }
        }
    }
}

/// A segment that still holds `${client_id}` belongs to a mapper that covers every client, so it
/// matches any client id.
fn remove_client_roles(claims: &mut JwtClaim, path: &[String]) {
    let Some((root, rest)) = path.split_first() else {
        return;
    };

    if rest.is_empty() {
        match root.as_str() {
            "preferred_username" => claims.preferred_username = None,
            "email" => claims.email = None,
            _ => {}
        }
    }

    claims
        .additional_claims
        .retain(|key, value| !segment_matches(root, key) || !remove_matching(value, rest));
}

/// Returns whether `value` has to be removed from its parent.
fn remove_matching(value: &mut Value, path: &[String]) -> bool {
    let Some((segment, rest)) = path.split_first() else {
        return true;
    };
    let Value::Object(object) = value else {
        return false;
    };

    object.retain(|key, child| !segment_matches(segment, key) || !remove_matching(child, rest));
    object.is_empty()
}

fn segment_matches(segment: &str, key: &str) -> bool {
    match (
        segment.split_once(CLIENT_ID_PLACEHOLDER),
        segment.rsplit_once(CLIENT_ID_PLACEHOLDER),
    ) {
        (Some((prefix, _)), Some((_, suffix))) => key
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.ends_with(suffix)),
        _ => segment == key,
    }
}

fn remove_claim_at_path(claims: &mut JwtClaim, path: &str) {
    if !claim_name_is_acceptable(path) {
        return;
    }

    if path == "preferred_username" {
        claims.preferred_username = None;
        claims.additional_claims.remove("preferred_username");
        return;
    }

    if path == "email" {
        claims.email = None;
        claims.additional_claims.remove("email");
        return;
    }

    let parts: Vec<&str> = path.split('.').collect();
    if parts.len() == 1 {
        claims.additional_claims.remove(parts[0]);
        return;
    }

    let root = parts[0];
    let remove_root = match claims.additional_claims.get_mut(root) {
        Some(Value::Object(obj)) => remove_nested_key(obj, &parts[1..]) && obj.is_empty(),
        _ => false,
    };
    if remove_root {
        claims.additional_claims.remove(root);
    }
}

fn remove_nested_key(obj: &mut serde_json::Map<String, Value>, parts: &[&str]) -> bool {
    if parts.len() == 1 {
        return obj.remove(parts[0]).is_some();
    }
    let Some(child) = obj.get_mut(parts[0]) else {
        return false;
    };
    let remove_child = match child {
        Value::Object(child_obj) => {
            remove_nested_key(child_obj, &parts[1..]) && child_obj.is_empty()
        }
        _ => false,
    };
    if remove_child {
        obj.remove(parts[0]);
        true
    } else {
        false
    }
}

fn get_object_at_path_mut<'a>(
    claims: &'a mut HashMap<String, Value>,
    path: &str,
) -> Option<&'a mut serde_json::Map<String, Value>> {
    let mut parts = path.split('.');
    let root = parts.next()?;
    let mut current = claims.get_mut(root)?;
    for segment in parts {
        current = current.as_object_mut()?.get_mut(segment)?;
    }
    current.as_object_mut()
}

fn strip_org_subfields_at_path(claims: &mut JwtClaim, path: &str, subfields: &[&str]) {
    let empty = {
        let Some(orgs) = get_object_at_path_mut(&mut claims.additional_claims, path) else {
            return;
        };
        for entry in orgs.values_mut() {
            if let Value::Object(org_obj) = entry {
                for field in subfields {
                    org_obj.remove(*field);
                }
            }
        }
        orgs.retain(|_, v| !matches!(v, Value::Object(obj) if obj.is_empty()));
        orgs.is_empty()
    };
    if empty {
        remove_claim_at_path(claims, path);
    }
}

/// Set a claim value at a dot-notation path, creating intermediate objects as needed.
/// e.g., "realm_access.roles" with value ["admin"] produces {"realm_access": {"roles": ["admin"]}}
pub const MAX_CLAIM_PATH_SEGMENTS: usize = 8;
pub const MAX_CLAIM_NAME_CHARS: usize = 255;

pub fn claim_name_is_acceptable(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_CLAIM_NAME_CHARS
        && name.split('.').count() <= MAX_CLAIM_PATH_SEGMENTS
        && name.split('.').all(|segment| !segment.is_empty())
}

pub fn set_claim_at_path(claims: &mut HashMap<String, Value>, path: &str, value: Value) {
    if !claim_name_is_acceptable(path) {
        tracing::warn!("A mapper claim name outside the accepted shape was not emitted");
        return;
    }

    let parts: Vec<&str> = path.split('.').collect();
    set_claim_at_segments(claims, &parts, value);
}

/// Same as [`set_claim_at_path`], for a path whose segments may themselves contain dots.
pub fn set_claim_at_segments(claims: &mut HashMap<String, Value>, parts: &[&str], value: Value) {
    if parts.is_empty() {
        return;
    }

    if parts.len() == 1 {
        claims.insert(parts[0].to_string(), value);
        return;
    }

    // Build nested JSON object from the inside out
    let nested = build_nested_value(&parts[1..], value);

    let root = parts[0].to_string();
    match claims.get_mut(&root) {
        Some(Value::Object(existing_obj)) => {
            if let Value::Object(new_obj) = &nested {
                merge_json_objects(existing_obj, new_obj);
            }
        }
        _ => {
            claims.insert(root, nested);
        }
    }
}

/// Recursively build a nested JSON object from path parts.
fn build_nested_value(parts: &[&str], value: Value) -> Value {
    if parts.len() == 1 {
        let mut map = serde_json::Map::new();
        map.insert(parts[0].to_string(), value);
        Value::Object(map)
    } else {
        let mut map = serde_json::Map::new();
        map.insert(parts[0].to_string(), build_nested_value(&parts[1..], value));
        Value::Object(map)
    }
}

/// Recursively merge source JSON object into target.
fn merge_json_objects(
    target: &mut serde_json::Map<String, Value>,
    source: &serde_json::Map<String, Value>,
) {
    for (key, source_val) in source {
        match target.get_mut(key) {
            Some(Value::Object(target_inner)) => {
                if let Value::Object(source_inner) = source_val {
                    merge_json_objects(target_inner, source_inner);
                } else {
                    target.insert(key.clone(), source_val.clone());
                }
            }
            _ => {
                target.insert(key.clone(), source_val.clone());
            }
        }
    }
}

/// Deep merge source into target. For conflicting object keys, merge recursively.
/// For conflicting non-object keys, source overwrites target.
pub fn deep_merge(target: &mut HashMap<String, Value>, source: HashMap<String, Value>) {
    for (key, source_val) in source {
        match target.get_mut(&key) {
            Some(Value::Object(target_obj)) => {
                if let Value::Object(source_obj) = source_val {
                    for (k, v) in source_obj {
                        match target_obj.get_mut(&k) {
                            Some(Value::Object(inner_target)) => {
                                if let Value::Object(inner_source) = v {
                                    for (ik, iv) in inner_source {
                                        inner_target.insert(ik, iv);
                                    }
                                } else {
                                    target_obj.insert(k, v);
                                }
                            }
                            _ => {
                                target_obj.insert(k, v);
                            }
                        }
                    }
                } else {
                    target.insert(key, source_val);
                }
            }
            _ => {
                target.insert(key, source_val);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_should_apply_to_token_with_bool() {
        let config = json!({
            "access.token.claim": true,
            "id.token.claim": false,
        });

        assert!(should_apply_to_token(&config, TokenType::AccessToken));
        assert!(!should_apply_to_token(&config, TokenType::IdToken));
    }

    #[test]
    fn test_should_apply_to_token_with_string() {
        let config = json!({
            "access.token.claim": "true",
            "id.token.claim": "false",
        });

        assert!(should_apply_to_token(&config, TokenType::AccessToken));
        assert!(!should_apply_to_token(&config, TokenType::IdToken));
    }

    #[test]
    fn test_should_apply_defaults_to_true() {
        let config = json!({});
        assert!(should_apply_to_token(&config, TokenType::AccessToken));
        assert!(should_apply_to_token(&config, TokenType::IdToken));
    }

    #[test]
    fn test_set_claim_simple_path() {
        let mut claims = HashMap::new();
        set_claim_at_path(&mut claims, "preferred_username", json!("john"));
        assert_eq!(claims.get("preferred_username"), Some(&json!("john")));
    }

    #[test]
    fn a_path_deeper_than_the_limit_leaves_the_claims_untouched() {
        let mut claims = HashMap::new();
        let path = ["a"; 200_000].join(".");

        set_claim_at_path(&mut claims, &path, json!("deep"));

        assert!(claims.is_empty());
    }

    #[test]
    fn a_path_at_the_limit_is_still_written() {
        let mut claims = HashMap::new();
        let path = ["a"; MAX_CLAIM_PATH_SEGMENTS].join(".");

        set_claim_at_path(&mut claims, &path, json!("deep"));

        assert_eq!(claims.len(), 1);
    }

    #[test]
    fn claim_names_are_checked_for_length_and_depth() {
        assert!(claim_name_is_acceptable("realm_access.roles"));
        assert!(claim_name_is_acceptable(
            &["a"; MAX_CLAIM_PATH_SEGMENTS].join(".")
        ));
        assert!(!claim_name_is_acceptable(
            &["a"; MAX_CLAIM_PATH_SEGMENTS + 1].join(".")
        ));
        assert!(!claim_name_is_acceptable(
            &"a".repeat(MAX_CLAIM_NAME_CHARS + 1)
        ));
        assert!(!claim_name_is_acceptable(""));
        assert!(!claim_name_is_acceptable("a..b"));
    }

    #[test]
    fn test_set_claim_nested_path() {
        let mut claims = HashMap::new();
        set_claim_at_path(&mut claims, "realm_access.roles", json!(["admin", "user"]));
        assert_eq!(
            claims.get("realm_access"),
            Some(&json!({"roles": ["admin", "user"]}))
        );
    }

    #[test]
    fn test_deep_merge_objects() {
        let mut target = HashMap::new();
        target.insert("realm_access".to_string(), json!({"roles": ["admin"]}));

        let mut source = HashMap::new();
        source.insert("new_claim".to_string(), json!("value"));

        deep_merge(&mut target, source);

        assert_eq!(
            target.get("realm_access"),
            Some(&json!({"roles": ["admin"]}))
        );
        assert_eq!(target.get("new_claim"), Some(&json!("value")));
    }

    #[test]
    fn test_reserved_claims_are_filtered() {
        let engine = MapperEngine::new();
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "test".to_string(),
            email: "test@test.com".to_string(),
            email_verified: true,
            firstname: "Test".to_string(),
            lastname: "User".to_string(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };

        // Empty mappers should produce empty output
        let result = engine
            .apply_mappers(&[], &context, TokenType::AccessToken)
            .unwrap();
        assert!(result.claims.is_empty());
        assert!(result.additional_audiences.is_empty());
    }

    #[test]
    fn a_mapper_cannot_write_the_certificate_confirmation() {
        use ferriskey_aegis::entities::ProtocolMapper;

        let engine = MapperEngine::new();
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "test".to_string(),
            email: "test@test.com".to_string(),
            email_verified: true,
            firstname: "Test".to_string(),
            lastname: "User".to_string(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };
        let hardcoded = |claim: &str| ProtocolMapper {
            id: Uuid::new_v4(),
            client_scope_id: Uuid::new_v4(),
            name: format!("hardcoded-{claim}"),
            mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
            config: json!({
                "claim.name": claim,
                "claim.value": "forged",
                "access.token.claim": "true",
            }),
            created_at: chrono::Utc::now(),
        };

        let result = engine
            .apply_mappers(
                &[hardcoded("cnf"), hardcoded("tenant")],
                &context,
                TokenType::AccessToken,
            )
            .unwrap();

        assert_eq!(result.claims.get("cnf"), None);
        assert_eq!(result.claims.get("tenant"), Some(&json!("forged")));
    }

    #[test]
    fn test_user_realm_role_mapper_integration() {
        use ferriskey_aegis::entities::ProtocolMapper;

        let engine = MapperEngine::new();
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "test".to_string(),
            email: "test@test.com".to_string(),
            email_verified: true,
            firstname: "Test".to_string(),
            lastname: "User".to_string(),
            realm_roles: vec!["admin".to_string(), "user".to_string()],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };

        let mapper = ProtocolMapper {
            id: Uuid::new_v4(),
            client_scope_id: Uuid::new_v4(),
            name: "realm-roles-mapper".to_string(),
            mapper_type: "oidc-usermodel-realm-role-mapper".to_string(),
            config: json!({
                "claim.name": "realm_access.roles",
                "access.token.claim": "true",
            }),
            created_at: chrono::Utc::now(),
        };

        let result = engine
            .apply_mappers(&[mapper], &context, TokenType::AccessToken)
            .unwrap();

        assert_eq!(
            result.claims.get("realm_access"),
            Some(&json!({"roles": ["admin", "user"]}))
        );
        assert!(result.additional_audiences.is_empty());
    }

    #[test]
    fn test_full_name_mapper_integration() {
        use ferriskey_aegis::entities::ProtocolMapper;

        let engine = MapperEngine::new();
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "test".to_string(),
            email: "test@test.com".to_string(),
            email_verified: true,
            firstname: "Test".to_string(),
            lastname: "User".to_string(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };

        let mapper = ProtocolMapper {
            id: Uuid::new_v4(),
            client_scope_id: Uuid::new_v4(),
            name: "full name".to_string(),
            mapper_type: "oidc-full-name-mapper".to_string(),
            config: json!({
                "access.token.claim": "true",
                "id.token.claim": "true",
            }),
            created_at: chrono::Utc::now(),
        };

        for token_type in [TokenType::AccessToken, TokenType::IdToken] {
            let result = engine
                .apply_mappers(std::slice::from_ref(&mapper), &context, token_type)
                .unwrap();

            assert_eq!(result.claims.get("name"), Some(&json!("Test User")));
        }
    }

    #[test]
    fn test_context_organization_with_no_orgs() {
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "test".to_string(),
            email: "test@test.com".to_string(),
            email_verified: true,
            firstname: "Test".to_string(),
            lastname: "User".to_string(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };

        assert!(context.organizations.is_empty());
    }

    #[test]
    fn test_context_organization_fields_accessible() {
        use ferriskey_organization::OrganizationId;

        let org_id = OrganizationId::new(Uuid::new_v4());
        let mut attributes = HashMap::new();
        attributes.insert("department".to_string(), "engineering".to_string());
        attributes.insert("tier".to_string(), "enterprise".to_string());

        let org = ContextOrganization {
            id: org_id,
            name: "Acme Corp".to_string(),
            alias: "acme".to_string(),
            domain: Some("acme.com".to_string()),
            attributes,
            roles: Vec::new(),
            client_roles: HashMap::new(),
        };

        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "alice".to_string(),
            email: "alice@acme.com".to_string(),
            email_verified: true,
            firstname: "Alice".to_string(),
            lastname: "Smith".to_string(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![org],
            groups: vec![],
        };

        assert_eq!(context.organizations.len(), 1);
        let o = &context.organizations[0];
        assert_eq!(o.id, org_id);
        assert_eq!(o.name, "Acme Corp");
        assert_eq!(o.alias, "acme");
        assert_eq!(o.domain.as_deref(), Some("acme.com"));
        assert_eq!(
            o.attributes.get("department").map(String::as_str),
            Some("engineering")
        );
        assert_eq!(
            o.attributes.get("tier").map(String::as_str),
            Some("enterprise")
        );
    }

    #[test]
    fn test_context_supports_multiple_organizations() {
        use ferriskey_organization::OrganizationId;

        let orgs = vec![
            ContextOrganization {
                id: OrganizationId::new(Uuid::new_v4()),
                name: "Org A".to_string(),
                alias: "org-a".to_string(),
                domain: None,
                attributes: HashMap::new(),
                roles: Vec::new(),
                client_roles: HashMap::new(),
            },
            ContextOrganization {
                id: OrganizationId::new(Uuid::new_v4()),
                name: "Org B".to_string(),
                alias: "org-b".to_string(),
                domain: Some("orgb.io".to_string()),
                attributes: HashMap::new(),
                roles: Vec::new(),
                client_roles: HashMap::new(),
            },
        ];

        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "bob".to_string(),
            email: "bob@example.com".to_string(),
            email_verified: false,
            firstname: "Bob".to_string(),
            lastname: "Jones".to_string(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "my-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: orgs,
            groups: vec![],
        };

        assert_eq!(context.organizations.len(), 2);
        assert_eq!(context.organizations[0].alias, "org-a");
        assert_eq!(context.organizations[1].alias, "org-b");
        assert!(context.organizations[1].domain.is_some());
    }

    fn mapper_of_type(mapper_type: &str) -> ProtocolMapper {
        ProtocolMapper {
            id: Uuid::new_v4(),
            client_scope_id: Uuid::new_v4(),
            name: mapper_type.to_string(),
            mapper_type: mapper_type.to_string(),
            config: serde_json::json!({}),
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn property_and_role_mappers_need_neither_organizations_nor_attributes() {
        let sources = ClaimSources::needed_by(&[
            mapper_of_type("oidc-usermodel-property-mapper"),
            mapper_of_type("oidc-usermodel-realm-role-mapper"),
            mapper_of_type("oidc-group-membership-mapper"),
        ]);

        assert_eq!(sources, ClaimSources::default());
    }

    #[test]
    fn organization_and_attribute_mappers_ask_for_their_sources() {
        assert!(
            ClaimSources::needed_by(&[mapper_of_type("oidc-organization-role-mapper")])
                .organizations
        );
        assert!(
            ClaimSources::needed_by(&[mapper_of_type("oidc-organization-detail-mapper")])
                .organizations
        );
        let both = ClaimSources::needed_by(&[
            mapper_of_type("oidc-organization-membership-mapper"),
            mapper_of_type("oidc-usermodel-attribute-mapper"),
        ]);
        assert!(both.organizations && both.user_attributes);
        assert!(!ClaimSources::needed_by(&[]).user_attributes);
    }

    fn mapper_with_config(mapper_type: &str, config: Value) -> ProtocolMapper {
        ProtocolMapper {
            id: Uuid::new_v4(),
            client_scope_id: Uuid::new_v4(),
            name: mapper_type.to_string(),
            mapper_type: mapper_type.to_string(),
            config,
            created_at: chrono::Utc::now(),
        }
    }

    fn sample_access_claims() -> JwtClaim {
        use crate::domain::jwt::entities::ClaimsTyp;

        JwtClaim::new(
            Uuid::new_v4(),
            "service-account-billing".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec!["acme-realm".to_string(), "account".to_string()],
            ClaimsTyp::Bearer,
            "billing-client".to_string(),
            Some("billing@example.com".to_string()),
            Some("openid profile email".to_string()),
            300,
        )
    }

    #[test]
    fn introspection_claim_defaults_to_access_token_claim_when_unset() {
        assert!(should_apply_to_token(&json!({}), TokenType::Introspection));
        assert!(should_apply_to_token(
            &json!({ "access.token.claim": "true" }),
            TokenType::Introspection
        ));
        assert!(!should_apply_to_token(
            &json!({ "access.token.claim": "false" }),
            TokenType::Introspection
        ));
        assert!(should_apply_to_token(
            &json!({ "access.token.claim": true }),
            TokenType::Introspection
        ));
        assert!(!should_apply_to_token(
            &json!({ "access.token.claim": false }),
            TokenType::Introspection
        ));
    }

    #[test]
    fn introspection_claim_overrides_access_token_claim_when_explicitly_set() {
        let excluded = json!({
            "access.token.claim": "true",
            "introspection.token.claim": "false",
        });
        assert!(should_apply_to_token(&excluded, TokenType::AccessToken));
        assert!(!should_apply_to_token(&excluded, TokenType::Introspection));

        let included = json!({
            "access.token.claim": "false",
            "introspection.token.claim": "true",
        });
        assert!(!should_apply_to_token(&included, TokenType::AccessToken));
        assert!(should_apply_to_token(&included, TokenType::Introspection));
    }

    #[test]
    fn filter_claims_for_introspection_preserves_primary_grant_audience() {
        let mut claims = sample_access_claims();
        claims.aud = vec!["billing-api".to_string(), "extra-excluded-api".to_string()];

        let mappers = vec![
            mapper_with_config(
                "oidc-audience-mapper",
                json!({
                    "included.client.audience": "billing-api",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-audience-mapper",
                json!({
                    "included.client.audience": "extra-excluded-api",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
        ];

        filter_claims_for_introspection(&mappers, &mut claims);
        assert_eq!(claims.aud, vec!["billing-api".to_string()]);
    }

    #[test]
    fn filter_claims_for_introspection_excludes_disabled_mappers_and_keeps_others() {
        let mut claims = sample_access_claims();
        claims.aud.push("internal-only-api".to_string());
        claims
            .additional_claims
            .insert("tenant".to_string(), json!("acme"));
        claims
            .additional_claims
            .insert("secret_hint".to_string(), json!("keep-out-of-introspect"));
        claims.additional_claims.insert(
            "realm_access".to_string(),
            json!({ "roles": ["admin", "writer"] }),
        );
        claims.additional_claims.insert(
            "custom".to_string(),
            json!({ "visible": "yes", "hidden": "no" }),
        );
        claims.additional_claims.insert(
            "resource_access".to_string(),
            json!({
                "svc.alpha": { "roles": ["read"] },
                "svc.beta": { "roles": ["write"] }
            }),
        );

        let mappers = vec![
            mapper_with_config(
                "oidc-hardcoded-claim-mapper",
                json!({
                    "claim.name": "tenant",
                    "claim.value": "acme",
                    "access.token.claim": "true",
                }),
            ),
            mapper_with_config(
                "oidc-hardcoded-claim-mapper",
                json!({
                    "claim.name": "secret_hint",
                    "claim.value": "keep-out-of-introspect",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-hardcoded-claim-mapper",
                json!({
                    "claim.name": "custom.hidden",
                    "claim.value": "no",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-usermodel-realm-role-mapper",
                json!({
                    "claim.name": "realm_access.roles",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-usermodel-property-mapper",
                json!({
                    "user.attribute": "email",
                    "claim.name": "email",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-audience-mapper",
                json!({
                    "included.client.audience": "internal-only-api",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-usermodel-client-role-mapper",
                json!({
                    "client.id": "svc.beta",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
        ];

        filter_claims_for_introspection(&mappers, &mut claims);

        assert_eq!(claims.additional_claims.get("tenant"), Some(&json!("acme")));
        assert!(!claims.additional_claims.contains_key("secret_hint"));
        assert!(!claims.additional_claims.contains_key("realm_access"));
        assert_eq!(
            claims.additional_claims.get("custom"),
            Some(&json!({ "visible": "yes" }))
        );
        assert_eq!(
            claims.additional_claims.get("resource_access"),
            Some(&json!({ "svc.alpha": { "roles": ["read"] } }))
        );
        assert_eq!(
            claims.preferred_username.as_deref(),
            Some("service-account-billing")
        );
        assert_eq!(claims.email, None);
        assert_eq!(claims.aud, vec!["acme-realm", "account"]);
    }

    #[test]
    fn filter_claims_for_introspection_ignores_id_token_only_mappers() {
        let mut claims = sample_access_claims();
        claims
            .additional_claims
            .insert("from_access".to_string(), json!("kept"));

        let mappers = vec![
            // Disabled for access token (ID-token-only) -> must not strip `from_access`.
            mapper_with_config(
                "oidc-hardcoded-claim-mapper",
                json!({
                    "claim.name": "from_access",
                    "claim.value": "id-only",
                    "access.token.claim": "false",
                    "id.token.claim": "true",
                }),
            ),
        ];

        filter_claims_for_introspection(&mappers, &mut claims);

        assert_eq!(
            claims.additional_claims.get("from_access"),
            Some(&json!("kept"))
        );
    }

    #[test]
    fn filter_claims_for_introspection_applies_deny_wins_on_conflicting_mappers() {
        let engine = MapperEngine::new();
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "alice".to_string(),
            email: "alice@example.com".to_string(),
            email_verified: true,
            firstname: String::new(),
            lastname: String::new(),
            realm_roles: vec![],
            client_roles: HashMap::new(),
            client_id: "billing-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "acme".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };

        let public_mapper = mapper_with_config(
            "oidc-hardcoded-claim-mapper",
            json!({
                "claim.name": "tenant",
                "claim.value": "public",
                "access.token.claim": "true",
                "introspection.token.claim": "true",
            }),
        );
        let confidential_mapper = mapper_with_config(
            "oidc-hardcoded-claim-mapper",
            json!({
                "claim.name": "tenant",
                "claim.value": "confidential",
                "access.token.claim": "true",
                "introspection.token.claim": "false",
            }),
        );

        // Included mapper runs first, excluded mapper overwrites JWT with "confidential".
        let mappers = vec![public_mapper.clone(), confidential_mapper.clone()];
        let access_output = engine
            .apply_mappers(&mappers, &context, TokenType::AccessToken)
            .expect("apply access mappers");
        let mut claims = sample_access_claims();
        claims.additional_claims = access_output.claims;
        assert_eq!(
            claims.additional_claims.get("tenant"),
            Some(&json!("confidential"))
        );

        filter_claims_for_introspection(&mappers, &mut claims);
        assert!(
            !claims.additional_claims.contains_key("tenant"),
            "deny-wins must prevent confidential value from leaking on introspection"
        );

        // Reverse order must also exclude the conflicting claim.
        let reversed = vec![confidential_mapper, public_mapper];
        let mut reversed_claims = sample_access_claims();
        reversed_claims
            .additional_claims
            .insert("tenant".to_string(), json!("public"));
        filter_claims_for_introspection(&reversed, &mut reversed_claims);
        assert!(!reversed_claims.additional_claims.contains_key("tenant"));
    }

    #[test]
    fn filter_claims_for_introspection_surgically_removes_client_roles_only() {
        let mut claims = sample_access_claims();
        claims.additional_claims.insert(
            "resource_access".to_string(),
            json!({
                "svc.beta": {
                    "roles": ["write"],
                    "permissions": ["approve"]
                },
                "svc.gamma": {
                    "roles": ["read"]
                }
            }),
        );

        let mappers = vec![
            mapper_with_config(
                "oidc-usermodel-client-role-mapper",
                json!({
                    "client.id": "svc.beta",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
            mapper_with_config(
                "oidc-usermodel-client-role-mapper",
                json!({
                    "client.id": "svc.gamma",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
        ];

        filter_claims_for_introspection(&mappers, &mut claims);

        // svc.beta keeps its sibling key; svc.gamma had only roles and is pruned.
        assert_eq!(
            claims.additional_claims.get("resource_access"),
            Some(&json!({
                "svc.beta": { "permissions": ["approve"] }
            }))
        );

        // When no sibling keys remain, resource_access itself is pruned.
        let mut only_roles = sample_access_claims();
        only_roles.additional_claims.insert(
            "resource_access".to_string(),
            json!({
                "svc.gamma": { "roles": ["read"] }
            }),
        );
        filter_claims_for_introspection(&mappers, &mut only_roles);
        assert!(!only_roles.additional_claims.contains_key("resource_access"));
    }

    #[test]
    fn client_roles_under_a_custom_claim_are_hidden_from_introspection() {
        for (config, claim, kept) in [
            (
                json!({ "client.id": "svc.beta", "claim.name": "groups" }),
                json!({ "groups": ["write"], "tenant": "acme" }),
                json!({ "tenant": "acme" }),
            ),
            (
                json!({ "client.id": "svc.beta", "claim.name": "apps.${client_id}.roles" }),
                json!({ "apps": { "svc.beta": { "roles": ["write"] }, "svc.alpha": { "roles": ["read"] } } }),
                json!({ "apps": { "svc.alpha": { "roles": ["read"] } } }),
            ),
            (
                json!({ "claim.name": "apps.app-${client_id}.roles" }),
                json!({ "apps": { "app-svc.beta": { "roles": ["write"] }, "label": { "roles": ["read"] } } }),
                json!({ "apps": { "label": { "roles": ["read"] } } }),
            ),
        ] {
            let mut config = config;
            config["introspection.token.claim"] = json!("false");
            let mappers = vec![mapper_with_config(
                "oidc-usermodel-client-role-mapper",
                config.clone(),
            )];
            let mut claims = sample_access_claims();
            claims.additional_claims =
                serde_json::from_value(claim).expect("the claims are an object");

            filter_claims_for_introspection(&mappers, &mut claims);

            assert_eq!(json!(claims.additional_claims), kept, "{config}");
        }
    }

    #[test]
    fn filter_claims_for_introspection_handles_org_membership_and_roles_independently() {
        let mut claims = sample_access_claims();
        claims.additional_claims.insert(
            "organizations".to_string(),
            json!({
                "acme": {
                    "id": "11111111-1111-1111-1111-111111111111",
                    "name": "Acme",
                    "alias": "acme",
                    "roles": ["org-admin"],
                    "clients": { "api": { "roles": ["writer"] } }
                }
            }),
        );

        let mappers = vec![
            mapper_with_config(
                "oidc-organization-membership-mapper",
                json!({
                    "access.token.claim": "true",
                    "introspection.token.claim": "true",
                }),
            ),
            mapper_with_config(
                "oidc-organization-role-mapper",
                json!({
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
            ),
        ];

        filter_claims_for_introspection(&mappers, &mut claims);

        assert_eq!(
            claims.additional_claims.get("organizations"),
            Some(&json!({
                "acme": {
                    "id": "11111111-1111-1111-1111-111111111111",
                    "name": "Acme",
                    "alias": "acme"
                }
            }))
        );
    }
}
