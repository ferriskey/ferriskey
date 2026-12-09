use axum::http::HeaderValue;
use axum_cookie::CookieManager;
use uuid::Uuid;

use ferriskey_api_core::api_entities::api_error::ApiError;

pub const BROKER_COOKIE: &str = "FERRISKEY_BROKER";

const MAX_AGE_SECS: i64 = 600;

pub fn initiated_session(cookie: &CookieManager) -> Option<Uuid> {
    cookie
        .get(BROKER_COOKIE)
        .and_then(|cookie| Uuid::parse_str(cookie.value()).ok())
}

pub fn set(
    broker_session_id: Uuid,
    root_path: &str,
    realm_name: &str,
    is_secure: bool,
) -> Result<HeaderValue, ApiError> {
    let secure = if is_secure { "; Secure" } else { "" };

    HeaderValue::from_str(&format!(
        "{BROKER_COOKIE}={broker_session_id}; Path={}; Max-Age={MAX_AGE_SECS}; HttpOnly; SameSite=Lax{secure}",
        cookie_path(root_path, realm_name)
    ))
    .map_err(|_| ApiError::InternalServerError("Invalid cookie header".into()))
}

fn cookie_path(root_path: &str, realm_name: &str) -> String {
    format!("{root_path}/realms/{realm_name}/broker")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: HeaderValue) -> String {
        value.to_str().expect("cookie is ascii").to_string()
    }

    #[test]
    fn the_cookie_names_the_login_and_reaches_only_the_broker_routes_of_its_realm() {
        let session_id = Uuid::new_v4();

        let cookie = text(set(session_id, "/api", "master", false).expect("cookie"));

        assert_eq!(
            cookie,
            format!(
                "FERRISKEY_BROKER={session_id}; Path=/api/realms/master/broker; Max-Age=600; HttpOnly; SameSite=Lax"
            )
        );
    }

    #[test]
    fn the_cookie_is_secure_over_https() {
        let cookie = text(set(Uuid::new_v4(), "", "master", true).expect("cookie"));

        assert!(cookie.ends_with("; Secure"), "{cookie}");
    }
}
