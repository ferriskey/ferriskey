mod common;

use std::time::Duration;

use common::{TestApp, app, rt};
use serde_json::json;
use uuid::Uuid;

const PASSWORD: &str = "Str0ng!P@ssword#2024";
const PLACEHOLDER_HASH: &str = "placeholder-hash-of-a-token-nobody-kept";
const DEADLINE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

async fn enable_magic_link(app: &TestApp) {
    sqlx::query("UPDATE realm_settings SET magic_link_enabled = TRUE WHERE realm_id = $1")
        .bind(app.realm_id)
        .execute(&app.pool)
        .await
        .expect("enable magic link");
}

async fn queued_for(app: &TestApp, user_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM login_mail_outbox WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(&app.pool)
        .await
        .expect("count queued mails")
}

async fn wait_until_consumed(app: &TestApp, user_id: Uuid) {
    let started = tokio::time::Instant::now();
    while queued_for(app, user_id).await > 0 {
        assert!(
            started.elapsed() < DEADLINE,
            "the outbox still holds a mail for the user after {DEADLINE:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

async fn not_sent_error_codes(app: &TestApp, user_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT details->>'error_code' FROM security_events \
         WHERE realm_id = $1 AND event_type = 'email_not_sent' AND details->>'user_id' = $2",
    )
    .bind(app.realm_id)
    .bind(user_id.to_string())
    .fetch_all(&app.pool)
    .await
    .expect("read security events")
}

#[tokio::test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_mail_outbox_test -- --ignored"]
async fn a_requested_magic_link_mail_leaves_the_outbox_once_it_is_dealt_with() {
    tokio::task::spawn_blocking(|| {
        rt().block_on(async {
            let app = app();
            enable_magic_link(app).await;
            let server = app.server();
            let user = app.user(&server, PASSWORD).await;
            let user_id = Uuid::parse_str(&user.id).expect("user id");

            let response = server
                .post(&app.path("/login-actions/send-magic-link"))
                .json(&json!({ "email": format!("{}@ferriskey.test", user.username) }))
                .await;
            assert_eq!(response.status_code(), 200, "{}", response.text());

            wait_until_consumed(app, user_id).await;

            let started = tokio::time::Instant::now();
            let mut codes = not_sent_error_codes(app, user_id).await;
            while codes.is_empty() && started.elapsed() < DEADLINE {
                tokio::time::sleep(POLL).await;
                codes = not_sent_error_codes(app, user_id).await;
            }
            assert_eq!(codes.len(), 1, "{codes:?}");
            assert!(
                codes[0] == "TEMPLATE_NOT_CONFIGURED" || codes[0] == "SMTP_NOT_CONFIGURED",
                "{codes:?}"
            );
        });
    })
    .await
    .expect("outbox scenario");
}

#[tokio::test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_mail_outbox_test -- --ignored"]
async fn a_mail_left_by_another_instance_is_picked_up_and_given_a_fresh_token() {
    tokio::task::spawn_blocking(|| {
        rt().block_on(async {
            let app = app();
            enable_magic_link(app).await;
            let server = app.server();
            let user = app.user(&server, PASSWORD).await;
            let user_id = Uuid::parse_str(&user.id).expect("user id");
            let token_id = Uuid::new_v4();

            sqlx::query(
                "INSERT INTO magic_links (id, user_id, realm_id, token_id, token, created_at, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, NOW(), NOW() + INTERVAL '15 minutes')",
            )
            .bind(Uuid::new_v4())
            .bind(user_id)
            .bind(app.realm_id)
            .bind(token_id)
            .bind(PLACEHOLDER_HASH)
            .execute(&app.pool)
            .await
            .expect("insert magic link");
            sqlx::query(
                "INSERT INTO login_mail_outbox \
                 (id, realm_id, user_id, email, kind, token_id, base_url, user_agent, requested_at, expires_at, attempt_count, next_attempt_at) \
                 VALUES ($1, $2, $3, $4, 'magic_link', $5, 'https://auth.test', NULL, NOW(), NOW() + INTERVAL '15 minutes', 1, NOW())",
            )
            .bind(Uuid::new_v4())
            .bind(app.realm_id)
            .bind(user_id)
            .bind(format!("{}@ferriskey.test", user.username))
            .bind(token_id)
            .execute(&app.pool)
            .await
            .expect("insert outbox row");

            wait_until_consumed(app, user_id).await;

            let stored: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT token_id, token FROM magic_links WHERE user_id = $1")
                    .bind(user_id)
                    .fetch_all(&app.pool)
                    .await
                    .expect("read magic links");
            assert_eq!(stored.len(), 1, "{stored:?}");
            assert_ne!(stored[0].0, token_id);
            assert_ne!(stored[0].1, PLACEHOLDER_HASH);
        });
    })
    .await
    .expect("outbox scenario");
}
