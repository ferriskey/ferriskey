use std::collections::BTreeMap;

use serde_json::Value;

use crate::domain::common::entities::app_errors::CoreError;

use super::super::mapper_engine::{
    MapperContext, MapperOutput, TokenType, claim_name_is_acceptable, resolve_claim_name,
    set_claim_at_segments, should_apply_to_token,
};

pub const CLIENT_ID_PLACEHOLDER: &str = "${client_id}";
const DEFAULT_CLAIM_NAME: &str = "resource_access.${client_id}.roles";

/// The client whose roles are mapped, or `None` when the mapper covers every client.
pub fn client_role_filter(config: &Value) -> Option<&str> {
    config
        .get("client.id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

/// Segments of the claim that receives the roles of `client_id`. The placeholder is replaced after
/// the split, so a client id that contains dots stays in one segment. Without a `client_id`, the
/// placeholder is left in place.
pub fn client_role_claim_path(config: &Value, client_id: Option<&str>) -> Option<Vec<String>> {
    let claim_name = match resolve_claim_name(config, DEFAULT_CLAIM_NAME) {
        "" => DEFAULT_CLAIM_NAME,
        name => name,
    };
    if !claim_name_is_acceptable(claim_name) {
        return None;
    }

    Some(
        claim_name
            .split('.')
            .map(|segment| match client_id {
                Some(client_id) => segment.replace(CLIENT_ID_PLACEHOLDER, client_id),
                None => segment.to_string(),
            })
            .collect(),
    )
}

/// Maps client-scoped roles assigned to a user to a token claim.
/// Similar to Keycloak's `oidc-usermodel-client-role-mapper`.
///
/// Expected config:
/// ```json
/// {
///   "client.id": "backend",
///   "claim.name": "resource_access.${client_id}.roles",
///   "access.token.claim": "true",
///   "id.token.claim": "false"
/// }
/// ```
///
/// When `client.id` is empty or absent, roles from **all** clients are included. Clients that end
/// up in the same claim, because its name has no `${client_id}`, have their roles merged.
///
/// `claim.name` defaults to `resource_access.${client_id}.roles`:
/// ```json
/// {
///   "resource_access": {
///     "backend": { "roles": ["role1", "role2"] }
///   }
/// }
/// ```
#[derive(Debug)]
pub struct UserClientRoleMapper;

impl UserClientRoleMapper {
    pub fn execute(
        &self,
        config: &Value,
        context: &MapperContext,
        token_type: TokenType,
    ) -> Result<MapperOutput, CoreError> {
        if !should_apply_to_token(config, token_type) {
            return Ok(MapperOutput::default());
        }

        let filter = client_role_filter(config);
        let clients: BTreeMap<&String, &Vec<String>> = context
            .client_roles
            .iter()
            .filter(|(client_id, _)| filter.is_none_or(|filter| filter == client_id.as_str()))
            .collect();

        let mut roles_by_path: BTreeMap<Vec<String>, Vec<&str>> = BTreeMap::new();
        for (client_id, roles) in clients {
            let Some(path) = client_role_claim_path(config, Some(client_id)) else {
                tracing::warn!("A mapper claim name outside the accepted shape was not emitted");
                return Ok(MapperOutput::default());
            };
            let merged = roles_by_path.entry(path).or_default();
            for role in roles {
                if !merged.contains(&role.as_str()) {
                    merged.push(role);
                }
            }
        }

        let mut output = MapperOutput::default();
        for (path, roles) in roles_by_path {
            let segments: Vec<&str> = path.iter().map(String::as_str).collect();
            set_claim_at_segments(&mut output.claims, &segments, Value::from(roles));
        }

        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    use crate::domain::realm::entities::RealmId;

    fn test_context() -> MapperContext {
        let mut client_roles = HashMap::new();
        client_roles.insert(
            "backend".to_string(),
            vec!["role1".to_string(), "role2".to_string()],
        );
        client_roles.insert("frontend".to_string(), vec!["viewer".to_string()]);

        MapperContext {
            user_id: Uuid::new_v4(),
            username: "test".to_string(),
            email: "test@test.com".to_string(),
            email_verified: true,
            firstname: "Test".to_string(),
            lastname: "User".to_string(),
            realm_roles: vec![],
            client_roles,
            client_id: "backend".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "test-realm".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        }
    }

    #[test]
    fn test_injects_all_client_roles_when_no_filter() {
        let mapper = UserClientRoleMapper;
        let config = json!({
            "access.token.claim": "true",
        });

        let result = mapper
            .execute(&config, &test_context(), TokenType::AccessToken)
            .unwrap();

        let resource_access = result.claims.get("resource_access").unwrap();
        assert_eq!(
            resource_access["backend"]["roles"],
            json!(["role1", "role2"])
        );
        assert_eq!(resource_access["frontend"]["roles"], json!(["viewer"]));
    }

    #[test]
    fn test_filters_to_specific_client() {
        let mapper = UserClientRoleMapper;
        let config = json!({
            "client.id": "backend",
            "access.token.claim": "true",
        });

        let result = mapper
            .execute(&config, &test_context(), TokenType::AccessToken)
            .unwrap();

        let resource_access = result.claims.get("resource_access").unwrap();
        assert_eq!(
            resource_access["backend"]["roles"],
            json!(["role1", "role2"])
        );
        // frontend must not appear
        assert!(resource_access.get("frontend").is_none());
    }

    #[test]
    fn test_empty_when_no_client_roles() {
        let mapper = UserClientRoleMapper;
        let config = json!({ "access.token.claim": "true" });

        let mut context = test_context();
        context.client_roles = HashMap::new();

        let result = mapper
            .execute(&config, &context, TokenType::AccessToken)
            .unwrap();

        assert!(result.claims.is_empty());
    }

    #[test]
    fn test_empty_when_filter_matches_no_client() {
        let mapper = UserClientRoleMapper;
        let config = json!({
            "client.id": "unknown-client",
            "access.token.claim": "true",
        });

        let result = mapper
            .execute(&config, &test_context(), TokenType::AccessToken)
            .unwrap();

        assert!(result.claims.is_empty());
    }

    #[test]
    fn test_skips_when_token_type_disabled() {
        let mapper = UserClientRoleMapper;
        let config = json!({
            "access.token.claim": "false",
        });

        let result = mapper
            .execute(&config, &test_context(), TokenType::AccessToken)
            .unwrap();

        assert!(result.claims.is_empty());
    }

    #[test]
    fn test_applies_to_id_token_when_enabled() {
        let mapper = UserClientRoleMapper;
        let config = json!({
            "id.token.claim": "true",
            "access.token.claim": "false",
        });

        let result = mapper
            .execute(&config, &test_context(), TokenType::IdToken)
            .unwrap();

        assert!(result.claims.contains_key("resource_access"));
    }

    fn claims_for(config: Value, context: &MapperContext) -> Value {
        let result = UserClientRoleMapper
            .execute(&config, context, TokenType::AccessToken)
            .unwrap();
        json!(result.claims)
    }

    #[test]
    fn the_roles_go_to_the_configured_claim() {
        for (claim_name, expected) in [
            ("groups", json!({ "groups": ["role1", "role2"] })),
            (
                "custom.roles",
                json!({ "custom": { "roles": ["role1", "role2"] } }),
            ),
            (
                "apps.${client_id}",
                json!({ "apps": { "backend": ["role1", "role2"] } }),
            ),
        ] {
            let config = json!({ "client.id": "backend", "claim.name": claim_name });

            assert_eq!(claims_for(config, &test_context()), expected);
        }
    }

    #[test]
    fn an_empty_claim_name_keeps_the_default_claim() {
        let config = json!({ "client.id": "backend", "claim.name": "" });

        assert_eq!(
            claims_for(config, &test_context()),
            json!({ "resource_access": { "backend": { "roles": ["role1", "role2"] } } })
        );
    }

    #[test]
    fn a_client_id_with_dots_stays_one_key() {
        let mut context = test_context();
        context.client_roles = HashMap::from([("svc.beta".to_string(), vec!["write".to_string()])]);

        for config in [
            json!({}),
            json!({ "claim.name": "resource_access.${client_id}.roles" }),
        ] {
            assert_eq!(
                claims_for(config, &context),
                json!({ "resource_access": { "svc.beta": { "roles": ["write"] } } })
            );
        }
    }

    #[test]
    fn the_roles_of_all_clients_are_merged_in_a_shared_claim() {
        let mut context = test_context();
        context.client_roles.insert(
            "frontend".to_string(),
            vec!["viewer".to_string(), "role1".to_string()],
        );

        assert_eq!(
            claims_for(json!({ "claim.name": "groups" }), &context),
            json!({ "groups": ["role1", "role2", "viewer"] })
        );
    }
}
