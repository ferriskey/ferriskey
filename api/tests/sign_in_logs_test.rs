/// The value of `FERRISKEY_SESSION` is the only proof that a browser started a
/// sign-in, so no log may carry it.
///
/// Run with:
///   cargo test -p ferriskey-api --test sign_in_logs_test -- --include-ignored
mod common;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum_extra::extract::cookie::Cookie;
use common::{ADMIN_PASSWORD, ADMIN_USERNAME, CALLBACK, ClientSpec, app, rt};
use serde_json::json;
use tracing_subscriber::fmt::MakeWriter;

const LOG_MACROS: [&str; 5] = ["error!(", "warn!(", "info!(", "debug!(", "trace!("];
const SIGN_IN_IDS: [&str; 4] = [
    "auth_session.id",
    "auth_session_id",
    "session_code",
    "result.session.id",
];

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("logs")).into_owned()
    }
}

impl Write for Logs {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Logs {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

fn logs() -> &'static Logs {
    static LOGS: OnceLock<Logs> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Logs::default();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(logs.clone())
            .init();
        logs
    })
}

#[test]
#[ignore = "requires PostgreSQL, run: cargo test -p ferriskey-api --test sign_in_logs_test -- --include-ignored"]
fn ghsa_rvr2_4w2p_2f84_a_sign_in_does_not_leave_its_id_in_the_logs() {
    let logs = logs();
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let client = app.client(ClientSpec::public()).await;

        let started = server
            .get(&app.oidc("auth"))
            .add_cookie(Cookie::new("FERRISKEY_SSO", "a-session-long-gone"))
            .add_query_param("response_type", "code")
            .add_query_param("client_id", &client.client_id)
            .add_query_param("redirect_uri", CALLBACK)
            .add_query_param("scope", "openid")
            .await;
        assert_eq!(started.status_code(), 302, "{}", started.text());
        let sign_in = started.cookie("FERRISKEY_SESSION");

        let finished = server
            .post(&app.path("/login-actions/authenticate"))
            .add_cookie(sign_in.clone())
            .add_query_param("client_id", &client.client_id)
            .json(&json!({ "username": ADMIN_USERNAME, "password": ADMIN_PASSWORD }))
            .await;
        assert_eq!(finished.status_code(), 200, "{}", finished.text());

        let logs = logs.text();
        assert!(
            logs.contains("SSO session refused, falling back to the login page"),
            "the refusal was not logged"
        );
        let leaks: Vec<&str> = logs
            .lines()
            .filter(|line| line.contains(sign_in.value()))
            .collect();
        assert!(leaks.is_empty(), "{leaks:#?}");
    });
}

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn arguments(source: &str) -> &str {
    let mut depth = 1;
    let end = source.find(|character| {
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        depth == 0
    });
    &source[..end.unwrap_or(source.len())]
}

#[test]
fn ghsa_rvr2_4w2p_2f84_no_log_names_the_id_of_a_sign_in() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root");
    let mut files = Vec::new();
    for directory in ["api/src", "core/src", "libs"] {
        rust_files(&root.join(directory), &mut files);
    }
    let mut logs = 0;
    let mut leaks = Vec::new();

    for file in files {
        let source = fs::read_to_string(&file).expect("read source");
        for log_macro in LOG_MACROS {
            for (start, _) in source.match_indices(log_macro) {
                let arguments = arguments(&source[start + log_macro.len()..]);
                logs += 1;
                if SIGN_IN_IDS.iter().any(|id| arguments.contains(id)) {
                    let line = source[..start].lines().count();
                    leaks.push(format!("{}:{line}", file.display()));
                }
            }
        }
    }

    assert!(logs > 100, "only {logs} logs were found");
    assert!(leaks.is_empty(), "{leaks:#?}");
}
