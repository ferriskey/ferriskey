use std::collections::HashSet;

use ferriskey_client::models::{Permissions, UserPermissionsResponse};

const WIRE_NAMES: [&str; 31] = [
    "create_client",
    "manage_authorization",
    "manage_clients",
    "manage_events",
    "manage_identity_providers",
    "manage_realm",
    "manage_users",
    "manage_roles",
    "query_clients",
    "query_groups",
    "query_realms",
    "query_users",
    "view_authorization",
    "view_clients",
    "view_events",
    "view_identity_providers",
    "view_realm",
    "view_users",
    "view_roles",
    "manage_webhooks",
    "query_webhooks",
    "view_webhooks",
    "manage_client_scopes",
    "query_client_scopes",
    "view_client_scopes",
    "manage_email_templates",
    "view_email_templates",
    "manage_organizations",
    "view_organizations",
    "evaluate_authorization",
    "delete_users",
];

#[test]
fn every_server_permission_deserializes_and_round_trips() {
    for name in WIRE_NAMES {
        let parsed: Permissions = serde_json::from_str(&format!("\"{name}\""))
            .unwrap_or_else(|e| panic!("{name} must deserialize: {e}"));

        assert_eq!(parsed.to_string(), name);
        assert_eq!(
            serde_json::to_string(&parsed).expect("serialize"),
            format!("\"{name}\"")
        );
    }
}

#[test]
fn the_permissions_of_a_user_holding_every_permission_deserialize() {
    let body = serde_json::json!({ "data": &WIRE_NAMES[..] });

    let parsed: UserPermissionsResponse =
        serde_json::from_value(body).expect("a returned permission list");

    let distinct: HashSet<Permissions> = parsed.data.iter().copied().collect();
    assert_eq!(distinct.len(), WIRE_NAMES.len());
}

#[test]
fn the_delete_users_permission_deserializes_and_round_trips() {
    let parsed: Permissions =
        serde_json::from_str("\"delete_users\"").expect("a permission the server returns");

    assert_eq!(parsed, Permissions::DeleteUsers);
    assert_eq!(parsed.to_string(), "delete_users");
    assert_eq!(
        serde_json::to_string(&parsed).expect("serialize"),
        "\"delete_users\""
    );
}

#[test]
fn the_permissions_of_a_delete_only_user_deserialize() {
    let body = serde_json::json!({ "data": ["view_users", "delete_users"] });

    let parsed: UserPermissionsResponse =
        serde_json::from_value(body).expect("a returned permission list");

    assert_eq!(
        parsed.data,
        vec![Permissions::ViewUsers, Permissions::DeleteUsers]
    );
}
