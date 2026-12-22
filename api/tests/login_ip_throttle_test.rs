mod common;

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::OnceLock;
use std::time::Duration;

use common::{ClientSpec, TestApp, authorize, boot_server_with_args, rt};
use ferriskey_api::args::ServerArgs;
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Correct-Horse-Battery-Staple-99!";
const OTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
const THROTTLE_THRESHOLD: u32 = 3;

fn guaranteed_wrong_otp_code(secret_b32: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    use sha1::Sha1;
    use std::collections::BTreeSet;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
        / 30;
    let secret = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, secret_b32)
        .expect("base32 secret");

    let accepted: BTreeSet<String> = (now.saturating_sub(2)..=now + 2)
        .map(|counter| {
            let mut mac = Hmac::<Sha1>::new_from_slice(&secret).expect("hmac key");
            mac.update(&counter.to_be_bytes());
            let digest = mac.finalize().into_bytes();
            let offset = (digest[19] & 0x0f) as usize;
            let code = ((u32::from(digest[offset]) & 0x7f) << 24)
                | (u32::from(digest[offset + 1]) << 16)
                | (u32::from(digest[offset + 2]) << 8)
                | u32::from(digest[offset + 3]);
            format!("{:06}", code % 1_000_000)
        })
        .collect();

    (0..1_000_000u32)
        .map(|code| format!("{code:06}"))
        .find(|code| !accepted.contains(code))
        .expect("at least one 6-digit code is outside the TOTP acceptance window")
}

static FAST_FORWARDED_APP: OnceLock<TestApp> = OnceLock::new();
static UNTRUSTED_PROXY_APP: OnceLock<TestApp> = OnceLock::new();

fn fast_forwarded_app() -> &'static TestApp {
    FAST_FORWARDED_APP.get_or_init(|| {
        boot_server_with_args(ServerArgs {
            trust_forwarded_for: true,
            login_throttle_threshold: NonZeroU32::new(THROTTLE_THRESHOLD).expect("non-zero"),
            login_throttle_base_delay_seconds: NonZeroU64::new(1).expect("non-zero"),
            login_throttle_max_delay_seconds: NonZeroU64::new(4).expect("non-zero"),
            login_throttle_window_seconds: NonZeroU64::new(60).expect("non-zero"),
            ..ServerArgs::default()
        })
    })
}

fn untrusted_proxy_app() -> &'static TestApp {
    UNTRUSTED_PROXY_APP.get_or_init(|| {
        boot_server_with_args(ServerArgs {
            trust_forwarded_for: false,
            login_throttle_threshold: NonZeroU32::new(THROTTLE_THRESHOLD).expect("non-zero"),
            login_throttle_base_delay_seconds: NonZeroU64::new(30).expect("non-zero"),
            login_throttle_max_delay_seconds: NonZeroU64::new(120).expect("non-zero"),
            login_throttle_window_seconds: NonZeroU64::new(60).expect("non-zero"),
            ..ServerArgs::default()
        })
    })
}

async fn password_grant_from_forwarded_ip(
    server: &axum_test::TestServer,
    app: &TestApp,
    forwarded_ip: &str,
    client_id: &str,
    username: &str,
    password: &str,
) -> axum_test::TestResponse {
    server
        .post(&app.oidc("token"))
        .add_header("x-forwarded-for", forwarded_ip)
        .form(&[
            ("grant_type", "password"),
            ("client_id", client_id),
            ("username", username),
            ("password", password),
            ("scope", "openid"),
        ])
        .await
}

fn retry_after(response: &axum_test::TestResponse) -> u32 {
    response
        .header("retry-after")
        .to_str()
        .expect("numeric Retry-After header")
        .parse()
        .expect("parse Retry-After as u32")
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn single_ip_spraying_unknown_usernames_gets_progressively_throttled() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public().with_direct_access()).await;
        let attacker_ip = "198.51.100.10";

        let mut first_failure_body: Option<Value> = None;
        for idx in 0..THROTTLE_THRESHOLD {
            let unknown = format!("unknown-{idx}-{}", Uuid::new_v4().simple());
            let response = password_grant_from_forwarded_ip(
                &server,
                app,
                attacker_ip,
                &client.client_id,
                &unknown,
                "WrongPass!",
            )
            .await;

            assert_eq!(
                response.status_code(),
                400,
                "attempt {idx}: {}",
                response.text()
            );
            let body: Value = response.json();
            assert_eq!(body["error"], "invalid_grant");
            if let Some(prev) = &first_failure_body {
                assert_eq!(&body, prev, "unknown-user errors must stay uniform");
            } else {
                first_failure_body = Some(body);
            }
        }

        // Immediately past threshold: rejected with 429 and base Retry-After (1s).
        let throttled_1 = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            "another-unknown",
            "WrongPass!",
        )
        .await;
        assert_eq!(throttled_1.status_code(), 429, "{}", throttled_1.text());
        assert_eq!(
            throttled_1.json::<Value>()["error"],
            "temporarily_unavailable"
        );
        assert_eq!(retry_after(&throttled_1), 1);

        // Wait past the 1s cooldown; the next failed probe doubles cooldown to 2s.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let probe_1 = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            "probe-unknown-1",
            "WrongPass!",
        )
        .await;
        assert_eq!(probe_1.status_code(), 400, "{}", probe_1.text());

        let throttled_2 = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            "probe-unknown-2",
            "WrongPass!",
        )
        .await;
        assert_eq!(throttled_2.status_code(), 429, "{}", throttled_2.text());
        let retry_2 = retry_after(&throttled_2);
        assert!(
            retry_2 == 2,
            "expected progressive Retry-After to double to 2s, got {retry_2}"
        );

        // Wait past the 2s cooldown; the next failed probe doubles cooldown to 4s (max).
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let probe_2 = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            "probe-unknown-3",
            "WrongPass!",
        )
        .await;
        assert_eq!(probe_2.status_code(), 400, "{}", probe_2.text());

        let throttled_3 = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            "probe-unknown-4",
            "WrongPass!",
        )
        .await;
        assert_eq!(throttled_3.status_code(), 429, "{}", throttled_3.text());
        let retry_3 = retry_after(&throttled_3);
        assert!(
            (3..=4).contains(&retry_3),
            "expected progressive Retry-After to escalate toward 4s, got {retry_3}"
        );

        // Audit signal: SeaWatch records an actor-less LoginFailure with ip_throttled
        // details, leaking no username existence.
        let audit_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_events
             WHERE realm_id = $1
               AND event_type = 'login_failure'
               AND actor_id IS NULL
               AND ip_address = $2
               AND details->>'reason' = 'ip_throttled'",
        )
        .bind(app.realm_id)
        .bind(attacker_ip)
        .fetch_one(&app.pool)
        .await
        .expect("query security_events");
        assert!(
            audit_count >= 1,
            "expected at least one ip_throttled security event for {attacker_ip}"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn single_ip_spraying_known_and_unknown_usernames_via_browser_login_is_throttled() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public()).await;
        let known_user = app.user(&server, PASSWORD).await;
        let attacker_ip = "198.51.100.20";
        let owner_ip = "198.51.100.21";

        let authorized = authorize(&server, app, &client.client_id, &[]).await;
        assert_eq!(authorized.status_code(), 302, "{}", authorized.text());
        let session = authorized.cookie("FERRISKEY_SESSION");

        let unknown_1 = format!("ghost-1-{}", Uuid::new_v4().simple());
        let unknown_2 = format!("ghost-2-{}", Uuid::new_v4().simple());

        // Mix unknown and known usernames from the same IP; external responses must match.
        let mut responses = Vec::new();
        for username in [&unknown_1, &known_user.username, &unknown_2] {
            let resp = server
                .post(&app.path("/login-actions/authenticate"))
                .add_header("x-forwarded-for", attacker_ip)
                .add_cookie(session.clone())
                .add_query_param("client_id", &client.client_id)
                .json(&json!({ "username": username, "password": "WrongPassword!" }))
                .await;
            assert_eq!(resp.status_code(), 401, "{}", resp.text());
            responses.push(resp.json::<Value>());
        }
        assert_eq!(
            responses[0], responses[1],
            "browser login must return identical errors for unknown and known usernames"
        );
        assert_eq!(responses[1], responses[2]);

        // Next attempt from attacker IP is throttled with 429 + Retry-After before password check.
        let throttled = server
            .post(&app.path("/login-actions/authenticate"))
            .add_header("x-forwarded-for", attacker_ip)
            .add_cookie(session)
            .add_query_param("client_id", &client.client_id)
            .json(&json!({ "username": known_user.username, "password": PASSWORD }))
            .await;
        assert_eq!(throttled.status_code(), 429, "{}", throttled.text());
        assert!(retry_after(&throttled) >= 1);
        let throttled_body: Value = throttled.json();
        assert_eq!(throttled_body["code"], "E_TOO_MANY_REQUESTS");
        assert_eq!(throttled_body["reason"], "too_many_requests");

        // Legitimate owner signing in from a different IP succeeds immediately.
        let owner_auth = authorize(&server, app, &client.client_id, &[]).await;
        let owner_session = owner_auth.cookie("FERRISKEY_SESSION");
        let owner_login = server
            .post(&app.path("/login-actions/authenticate"))
            .add_header("x-forwarded-for", owner_ip)
            .add_cookie(owner_session)
            .add_query_param("client_id", &client.client_id)
            .json(&json!({ "username": known_user.username, "password": PASSWORD }))
            .await;
        assert_eq!(owner_login.status_code(), 200, "{}", owner_login.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn attacker_ip_cannot_lock_out_legitimate_owner_on_another_ip() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public().with_direct_access()).await;
        let victim = app.user(&server, PASSWORD).await;
        let burst_victim = app.user(&server, PASSWORD).await;

        let attacker_ip = "198.51.100.30";
        let burst_attacker_ip = "198.51.100.31";
        let owner_ip = "198.51.100.32";

        // Default realm lockout_threshold is 10; attacker sends 15 sequential bad attempts.
        for attempt in 0..15 {
            let resp = password_grant_from_forwarded_ip(
                &server,
                app,
                attacker_ip,
                &client.client_id,
                &victim.username,
                "WrongPass!",
            )
            .await;
            if attempt < THROTTLE_THRESHOLD {
                assert_eq!(resp.status_code(), 400, "attempt {attempt}: {}", resp.text());
            } else {
                assert_eq!(resp.status_code(), 429, "attempt {attempt}: {}", resp.text());
            }
        }

        // Even after waiting out the cooldown and sending another failed probe from the same
        // attacker IP, victim's lockout counter must NOT keep incrementing.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let post_cooldown_probe = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            &victim.username,
            "WrongPass!",
        )
        .await;
        assert_eq!(
            post_cooldown_probe.status_code(),
            400,
            "{}",
            post_cooldown_probe.text()
        );

        let (victim_failures, victim_locked): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&victim.id)
        .fetch_one(&app.pool)
        .await
        .expect("read victim lockout state");
        let expected_per_ip_cap = THROTTLE_THRESHOLD as i32;
        assert_eq!(
            victim_failures, expected_per_ip_cap,
            "single source IP must never exceed its persistent per-IP lockout cap"
        );
        assert!(!victim_locked, "single attacker IP must not lock out victim");

        // Owner signing in from another IP succeeds immediately.
        let owner_resp = password_grant_from_forwarded_ip(
            &server,
            app,
            owner_ip,
            &client.client_id,
            &victim.username,
            PASSWORD,
        )
        .await;
        assert_eq!(owner_resp.status_code(), 200, "{}", owner_resp.text());
        assert!(owner_resp.json::<Value>()["access_token"].is_string());

        // Concurrent burst from one attacker IP against a second victim must
        // reject excess attempts atomically with 429 before credential checks
        // and never exceed the per-IP lockout cap.
        let mut join_set = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let server = app.server();
            let client_id = client.client_id.clone();
            let username = burst_victim.username.clone();
            join_set.spawn(async move {
                password_grant_from_forwarded_ip(
                    &server,
                    app,
                    burst_attacker_ip,
                    &client_id,
                    &username,
                    "WrongPass!",
                )
                .await
                .status_code()
            });
        }
        let mut burst_statuses = Vec::new();
        while let Some(res) = join_set.join_next().await {
            burst_statuses.push(res.expect("burst task"));
        }
        assert!(
            burst_statuses.iter().all(|s| *s == 400 || *s == 429),
            "every burst failure must return 400 or 429, got {burst_statuses:?}"
        );
        let throttled_count = burst_statuses.iter().filter(|&&s| s == 429).count();
        let failed_count = burst_statuses.iter().filter(|&&s| s == 400).count();
        assert!(
            throttled_count >= 1,
            "atomic in-flight reservation must reject concurrent burst excess with 429, got {burst_statuses:?}"
        );
        assert!(
            failed_count <= THROTTLE_THRESHOLD as usize,
            "at most threshold attempts may reach credential verification in an initial burst, got {burst_statuses:?}"
        );

        let (burst_failures, burst_locked): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&burst_victim.id)
        .fetch_one(&app.pool)
        .await
        .expect("read burst victim lockout state");
        assert!(
            burst_failures <= expected_per_ip_cap,
            "concurrent burst from one IP incremented victim counter to {burst_failures}, expected <= {expected_per_ip_cap}"
        );
        assert!(
            !burst_locked,
            "concurrent burst from one attacker IP must not lock out victim"
        );

        let burst_owner_resp = password_grant_from_forwarded_ip(
            &server,
            app,
            owner_ip,
            &client.client_id,
            &burst_victim.username,
            PASSWORD,
        )
        .await;
        assert_eq!(
            burst_owner_resp.status_code(),
            200,
            "{}",
            burst_owner_resp.text()
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn untrusted_proxy_ignores_spoofed_x_forwarded_for_headers() {
    let app = untrusted_proxy_app();
    rt().block_on(async {
        let admin_server = app.server();
        let client = app.client(ClientSpec::public().with_direct_access()).await;
        let user = app.user(&admin_server, PASSWORD).await;

        // Attacker connects from one real TCP peer while rotating spoofed X-Forwarded-For headers.
        let attacker_server = app.main_port_reached_from("198.51.100.40:51234");
        for attempt in 0..THROTTLE_THRESHOLD {
            let spoofed = format!("203.0.113.{}", attempt + 1);
            let resp = password_grant_from_forwarded_ip(
                &attacker_server,
                app,
                &spoofed,
                &client.client_id,
                &user.username,
                "WrongPass!",
            )
            .await;
            assert_eq!(
                resp.status_code(),
                400,
                "attempt {attempt}: {}",
                resp.text()
            );
        }

        // Next request with yet another spoofed X-Forwarded-For is still throttled by peer IP.
        let throttled = password_grant_from_forwarded_ip(
            &attacker_server,
            app,
            "203.0.113.250",
            &client.client_id,
            &user.username,
            PASSWORD,
        )
        .await;
        assert_eq!(throttled.status_code(), 429, "{}", throttled.text());
        assert!(retry_after(&throttled) >= 1);

        // A different real TCP peer is unaffected.
        let legitimate_server = app.main_port_reached_from("198.51.100.41:51235");
        let ok = password_grant_from_forwarded_ip(
            &legitimate_server,
            app,
            "203.0.113.250",
            &client.client_id,
            &user.username,
            PASSWORD,
        )
        .await;
        assert_eq!(ok.status_code(), 200, "{}", ok.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn trusted_proxy_isolates_clients_by_x_forwarded_for() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let admin_server = app.server();
        let client = app.client(ClientSpec::public().with_direct_access()).await;
        let user = app.user(&admin_server, PASSWORD).await;

        // Both callers arrive from the same trusted proxy TCP peer.
        let proxy_server = app.main_port_reached_from("10.0.0.10:40000");
        let bad_client_ip = "198.51.100.50";
        let good_client_ip = "198.51.100.51";

        for attempt in 0..THROTTLE_THRESHOLD {
            let resp = password_grant_from_forwarded_ip(
                &proxy_server,
                app,
                bad_client_ip,
                &client.client_id,
                &user.username,
                "WrongPass!",
            )
            .await;
            assert_eq!(
                resp.status_code(),
                400,
                "attempt {attempt}: {}",
                resp.text()
            );
        }

        let throttled = password_grant_from_forwarded_ip(
            &proxy_server,
            app,
            bad_client_ip,
            &client.client_id,
            &user.username,
            PASSWORD,
        )
        .await;
        assert_eq!(throttled.status_code(), 429, "{}", throttled.text());

        let good_resp = password_grant_from_forwarded_ip(
            &proxy_server,
            app,
            good_client_ip,
            &client.client_id,
            &user.username,
            PASSWORD,
        )
        .await;
        assert_eq!(good_resp.status_code(), 200, "{}", good_resp.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn otp_challenge_failures_throttle_source_ip_without_locking_victim() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public()).await;
        let user = app.user(&server, PASSWORD).await;
        let attacker_ip = "198.51.100.60";

        sqlx::query(
            "INSERT INTO credentials (id, credential_type, user_id, secret_data, credential_data, user_label)
             VALUES ($1, 'otp', $2::uuid, $3, '{}'::jsonb, 'test-authenticator')",
        )
        .bind(Uuid::new_v4())
        .bind(&user.id)
        .bind(OTP_SECRET)
        .execute(&app.pool)
        .await
        .expect("insert otp credential");

        let authorized = authorize(&server, app, &client.client_id, &[]).await;
        let session = authorized.cookie("FERRISKEY_SESSION").value().to_string();
        let login = server
            .post(&app.path("/login-actions/authenticate"))
            .add_header("x-forwarded-for", attacker_ip)
            .add_cookie(authorized.cookie("FERRISKEY_SESSION"))
            .add_query_param("client_id", &client.client_id)
            .json(&json!({ "username": user.username, "password": PASSWORD }))
            .await;
        assert_eq!(login.status_code(), 200, "{}", login.text());
        assert_eq!(login.json::<Value>()["status"], "RequiresOtpChallenge");
        let step = login.cookie("FERRISKEY_LOGIN_ACTION").value().to_string();
        let cookie_header = format!("FERRISKEY_LOGIN_ACTION={step}; FERRISKEY_SESSION={session}");

        let wrong_otp = guaranteed_wrong_otp_code(OTP_SECRET);
        for attempt in 0..THROTTLE_THRESHOLD {
            let challenge = server
                .post(&app.path("/login-actions/challenge-otp"))
                .add_header("x-forwarded-for", attacker_ip)
                .add_header("Cookie", cookie_header.as_str())
                .json(&json!({ "code": wrong_otp }))
                .await;
            assert_eq!(
                challenge.status_code(),
                400,
                "attempt {attempt}: {}",
                challenge.text()
            );
        }

        let throttled = server
            .post(&app.path("/login-actions/challenge-otp"))
            .add_header("x-forwarded-for", attacker_ip)
            .add_header("Cookie", cookie_header.as_str())
            .json(&json!({ "code": "000000" }))
            .await;
        assert_eq!(throttled.status_code(), 429, "{}", throttled.text());
        assert!(retry_after(&throttled) >= 1);
        assert_eq!(throttled.json::<Value>()["code"], "E_TOO_MANY_REQUESTS");

        let (failures, locked): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&user.id)
        .fetch_one(&app.pool)
        .await
        .expect("read otp victim lockout state");
        assert_eq!(failures, THROTTLE_THRESHOLD as i32);
        assert!(!locked, "throttled OTP attacker IP must not lock out victim");
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn single_ip_cannot_lock_account_across_restarts_replicas_or_low_lockout_thresholds() {
    rt().block_on(async {
        let server_args = || ServerArgs {
            trust_forwarded_for: true,
            login_throttle_threshold: NonZeroU32::new(5).expect("non-zero"),
            login_throttle_base_delay_seconds: NonZeroU64::new(30).expect("non-zero"),
            login_throttle_max_delay_seconds: NonZeroU64::new(120).expect("non-zero"),
            login_throttle_window_seconds: NonZeroU64::new(900).expect("non-zero"),
            ..ServerArgs::default()
        };

        // Case 1: realm lockout_threshold == ip_throttle_threshold (5 == 5).
        // Even across two independent replicas (or process restart / expired
        // 900s IP window), a single IP can contribute at most 4 increments and
        // never lock out the owner, while a 2nd distinct IP triggers the lock.
        let replica_a = boot_server_with_args(server_args());
        let replica_b = replica_a.sibling_with_server(server_args()).await;
        sqlx::query("UPDATE realm_settings SET lockout_threshold = 5 WHERE realm_id = $1")
            .bind(replica_a.realm_id)
            .execute(&replica_a.pool)
            .await
            .expect("set lockout_threshold = 5");

        let server_a = replica_a.server();
        let server_b = replica_b.server();
        let client = replica_a
            .client(ClientSpec::public().with_direct_access())
            .await;
        let victim = replica_a.user(&server_a, PASSWORD).await;

        let attacker_ip = "198.51.100.70";
        let second_attacker_ip = "198.51.100.71";
        let owner_ip = "198.51.100.72";

        // 5 failures on replica A + 5 failures on replica B (fresh in-memory throttle).
        for (label, server, app) in [
            ("replica_a", &server_a, &replica_a),
            ("replica_b", &server_b, &replica_b),
        ] {
            for attempt in 0..5 {
                let resp = password_grant_from_forwarded_ip(
                    server,
                    app,
                    attacker_ip,
                    &client.client_id,
                    &victim.username,
                    "WrongPass!",
                )
                .await;
                assert_eq!(
                    resp.status_code(),
                    400,
                    "{label} attempt {attempt}: {}",
                    resp.text()
                );
            }
            let throttled = password_grant_from_forwarded_ip(
                server,
                app,
                attacker_ip,
                &client.client_id,
                &victim.username,
                "WrongPass!",
            )
            .await;
            assert_eq!(throttled.status_code(), 429, "{label}: {}", throttled.text());
        }

        let (failures, locked): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&victim.id)
        .fetch_one(&replica_a.pool)
        .await
        .expect("read lockout state");
        assert_eq!(
            failures, 4,
            "single IP across replicas must be capped at 4 (< lockout_threshold 5)"
        );
        assert!(
            !locked,
            "single IP across replicas must not lock account when lockout_threshold == ip_threshold"
        );

        // Second distinct IP fails once -> 4 + 1 == 5 -> locks account!
        let second_ip_fail = password_grant_from_forwarded_ip(
            &server_a,
            &replica_a,
            second_attacker_ip,
            &client.client_id,
            &victim.username,
            "WrongPass!",
        )
        .await;
        assert_eq!(second_ip_fail.status_code(), 400);

        let locked_after_two_ips: bool = sqlx::query_scalar(
            "SELECT locked_until IS NOT NULL AND locked_until > NOW() FROM users WHERE id = $1::uuid",
        )
        .bind(&victim.id)
        .fetch_one(&replica_a.pool)
        .await
        .expect("read lock after 2 IPs");
        assert!(
            locked_after_two_ips,
            "failures from 2 distinct IPs must reach lockout_threshold and lock the account"
        );

        // Case 2: realm lockout_threshold == 1.
        // Single IP contributes 0 and never locks out the owner (even across
        // replicas); a 2nd distinct IP triggers the lock.
        let low_app_a = boot_server_with_args(server_args());
        let low_app_b = low_app_a.sibling_with_server(server_args()).await;
        sqlx::query("UPDATE realm_settings SET lockout_threshold = 1 WHERE realm_id = $1")
            .bind(low_app_a.realm_id)
            .execute(&low_app_a.pool)
            .await
            .expect("set lockout_threshold = 1");

        let low_server_a = low_app_a.server();
        let low_server_b = low_app_b.server();
        let low_client = low_app_a
            .client(ClientSpec::public().with_direct_access())
            .await;
        let low_victim = low_app_a.user(&low_server_a, PASSWORD).await;

        for (server, app) in [(&low_server_a, &low_app_a), (&low_server_b, &low_app_b)] {
            for _ in 0..5 {
                let resp = password_grant_from_forwarded_ip(
                    server,
                    app,
                    attacker_ip,
                    &low_client.client_id,
                    &low_victim.username,
                    "WrongPass!",
                )
                .await;
                assert_eq!(resp.status_code(), 400, "{}", resp.text());
            }
        }

        let (low_failures, low_locked): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&low_victim.id)
        .fetch_one(&low_app_a.pool)
        .await
        .expect("read lockout_threshold=1 state");
        assert_eq!(
            low_failures, 1,
            "single IP failure records at most 1 attempt without locking when lockout_threshold = 1"
        );
        assert!(
            !low_locked,
            "single IP must not lock account even when lockout_threshold = 1"
        );

        // Owner from a clean IP signs in cleanly (also clearing stale source rows).
        let owner_login = password_grant_from_forwarded_ip(
            &low_server_a,
            &low_app_a,
            owner_ip,
            &low_client.client_id,
            &low_victim.username,
            PASSWORD,
        )
        .await;
        assert_eq!(owner_login.status_code(), 200, "{}", owner_login.text());

        // Now the 1st new IP alone must NOT lock the account (proving the
        // owner's successful login cleared the stale source-IP record), and
        // only the 2nd distinct IP triggers the lock.
        let fail_1 = password_grant_from_forwarded_ip(
            &low_server_a,
            &low_app_a,
            "198.51.100.80",
            &low_client.client_id,
            &low_victim.username,
            "WrongPass!",
        )
        .await;
        assert_eq!(fail_1.status_code(), 400);

        let locked_after_first_new_ip: bool = sqlx::query_scalar(
            "SELECT locked_until IS NOT NULL AND locked_until > NOW() FROM users WHERE id = $1::uuid",
        )
        .bind(&low_victim.id)
        .fetch_one(&low_app_a.pool)
        .await
        .expect("read lockout_threshold=1 state after 1st new IP");
        assert!(
            !locked_after_first_new_ip,
            "owner login must clear prior source IPs so 1st new IP alone cannot lock account"
        );

        let fail_2 = password_grant_from_forwarded_ip(
            &low_server_a,
            &low_app_a,
            "198.51.100.81",
            &low_client.client_id,
            &low_victim.username,
            "WrongPass!",
        )
        .await;
        assert_eq!(fail_2.status_code(), 400);

        let low_locked_after_two_ips: bool = sqlx::query_scalar(
            "SELECT locked_until IS NOT NULL AND locked_until > NOW() FROM users WHERE id = $1::uuid",
        )
        .bind(&low_victim.id)
        .fetch_one(&low_app_a.pool)
        .await
        .expect("read lockout_threshold=1 lock after 2 IPs");
        assert!(
            low_locked_after_two_ips,
            "2nd distinct IP must trigger lock when lockout_threshold = 1"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn alternating_valid_login_does_not_reset_ip_throttle() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public().with_direct_access()).await;
        let attacker_account = app.user(&server, PASSWORD).await;
        let victim = app.user(&server, PASSWORD).await;
        let attacker_ip = "198.51.100.95";

        for attempt in 0..THROTTLE_THRESHOLD {
            let failed = password_grant_from_forwarded_ip(
                &server,
                app,
                attacker_ip,
                &client.client_id,
                &victim.username,
                "WrongPass!",
            )
            .await;
            assert_eq!(
                failed.status_code(),
                400,
                "failure {attempt}: {}",
                failed.text()
            );

            // Before threshold is reached, interleave a legitimate sign-in on
            // the attacker's own account: this must NOT clear the IP's failure count.
            if attempt + 1 < THROTTLE_THRESHOLD {
                let valid = password_grant_from_forwarded_ip(
                    &server,
                    app,
                    attacker_ip,
                    &client.client_id,
                    &attacker_account.username,
                    PASSWORD,
                )
                .await;
                assert_eq!(
                    valid.status_code(),
                    200,
                    "interleaved valid login {attempt}: {}",
                    valid.text()
                );
            }
        }

        let throttled = password_grant_from_forwarded_ip(
            &server,
            app,
            attacker_ip,
            &client.client_id,
            &victim.username,
            "WrongPass!",
        )
        .await;
        assert_eq!(
            throttled.status_code(),
            429,
            "interleaved valid logins must not reset per-IP failure counter: {}",
            throttled.text()
        );
        assert!(retry_after(&throttled) >= 1);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn default_thresholds_prevent_single_ip_lockout_and_allow_two_ip_lockout() {
    rt().block_on(async {
        // Default thresholds: ip_threshold = 5, realm lockout_threshold = 10.
        let default_args = || ServerArgs {
            trust_forwarded_for: true,
            ..ServerArgs::default()
        };

        let replica_a = boot_server_with_args(default_args());
        let replica_b = replica_a.sibling_with_server(default_args()).await;
        let server_a = replica_a.server();
        let server_b = replica_b.server();
        let client = replica_a
            .client(ClientSpec::public().with_direct_access())
            .await;
        let victim = replica_a.user(&server_a, PASSWORD).await;

        let attacker_ip_1 = "198.51.100.110";
        let attacker_ip_2 = "198.51.100.111";

        // Attacker IP #1 fails 5 times on replica A and 5 more times on replica B
        // (equivalent to window expiry or multi-replica routing).
        for (label, server, app) in [
            ("replica_a", &server_a, &replica_a),
            ("replica_b", &server_b, &replica_b),
        ] {
            for attempt in 0..5 {
                let resp = password_grant_from_forwarded_ip(
                    server,
                    app,
                    attacker_ip_1,
                    &client.client_id,
                    &victim.username,
                    "WrongPass!",
                )
                .await;
                assert_eq!(
                    resp.status_code(),
                    400,
                    "{label} attempt {attempt}: {}",
                    resp.text()
                );
            }
            let throttled = password_grant_from_forwarded_ip(
                server,
                app,
                attacker_ip_1,
                &client.client_id,
                &victim.username,
                "WrongPass!",
            )
            .await;
            assert_eq!(throttled.status_code(), 429, "{label}: {}", throttled.text());
        }

        let (failures_after_one_ip, locked_after_one_ip): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&victim.id)
        .fetch_one(&replica_a.pool)
        .await
        .expect("read lockout state after 1 IP");
        assert_eq!(
            failures_after_one_ip, 5,
            "single IP at default thresholds must be capped at 5 (< lockout_threshold 10)"
        );
        assert!(
            !locked_after_one_ip,
            "single IP must never lock account at default thresholds"
        );

        // Attacker IP #2 fails 5 times -> 5 + 5 == 10 -> triggers account lockout.
        for attempt in 0..5 {
            let resp = password_grant_from_forwarded_ip(
                &server_a,
                &replica_a,
                attacker_ip_2,
                &client.client_id,
                &victim.username,
                "WrongPass!",
            )
            .await;
            assert_eq!(
                resp.status_code(),
                400,
                "ip2 attempt {attempt}: {}",
                resp.text()
            );
        }

        let locked_after_two_ips: bool = sqlx::query_scalar(
            "SELECT locked_until IS NOT NULL AND locked_until > NOW() FROM users WHERE id = $1::uuid",
        )
        .bind(&victim.id)
        .fetch_one(&replica_a.pool)
        .await
        .expect("read lockout state after 2 IPs");
        assert!(
            locked_after_two_ips,
            "2 distinct IPs must reach default lockout_threshold (5 + 5 = 10) and lock account"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_ip_throttle_test -- --ignored"]
fn technical_hasher_error_does_not_throttle_ip_or_increment_lockout() {
    let app = fast_forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public().with_direct_access()).await;
        let broken_user = app.user(&server, PASSWORD).await;
        let healthy_user = app.user(&server, PASSWORD).await;
        let source_ip = "198.51.100.120";

        // Corrupt the stored password hash so Argon2 verification fails with a
        // technical hashing error rather than a wrong-password mismatch.
        sqlx::query(
            "UPDATE credentials SET secret_data = 'not-a-valid-phc-hash' \
             WHERE user_id = $1::uuid AND credential_type = 'password'",
        )
        .bind(&broken_user.id)
        .execute(&app.pool)
        .await
        .expect("corrupt password hash");

        for attempt in 0..(THROTTLE_THRESHOLD + 2) {
            let resp = password_grant_from_forwarded_ip(
                &server,
                app,
                source_ip,
                &client.client_id,
                &broken_user.username,
                PASSWORD,
            )
            .await;
            assert_eq!(
                resp.status_code(),
                500,
                "technical hasher error attempt {attempt} must return 500, not 400/429: {}",
                resp.text()
            );
        }

        let (failures, locked): (i32, bool) = sqlx::query_as(
            "SELECT failed_login_attempts, locked_until IS NOT NULL AND locked_until > NOW()
             FROM users WHERE id = $1::uuid",
        )
        .bind(&broken_user.id)
        .fetch_one(&app.pool)
        .await
        .expect("read broken user lockout state");
        assert_eq!(failures, 0);
        assert!(!locked);

        // The same IP is still unthrottled and can sign in to a healthy account.
        let healthy_resp = password_grant_from_forwarded_ip(
            &server,
            app,
            source_ip,
            &client.client_id,
            &healthy_user.username,
            PASSWORD,
        )
        .await;
        assert_eq!(healthy_resp.status_code(), 200, "{}", healthy_resp.text());
    });
}
