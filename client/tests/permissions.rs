use ferriskey_client::models::{Permissions, UserPermissionsResponse};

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
