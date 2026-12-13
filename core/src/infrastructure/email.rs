use std::time::Duration;

use ferriskey_mail::{
    adapters::smtp::SmtpEmailSender,
    entities::{EmailAddress, EmailFrom, EmailMessage, EmailSubject, SmtpEncryption},
    ports::EmailSender,
};

use crate::domain::{
    common::{email::EmailPort, entities::app_errors::CoreError},
    realm::entities::SmtpConfig,
};

const SEND_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct SmtpEmailPort {
    send_deadline: Duration,
}

impl Default for SmtpEmailPort {
    fn default() -> Self {
        Self {
            send_deadline: SEND_DEADLINE,
        }
    }
}

impl SmtpEmailPort {
    pub fn new() -> Self {
        Self::default()
    }
}

impl EmailPort for SmtpEmailPort {
    async fn send_email(
        &self,
        config: &SmtpConfig,
        to_email: &str,
        subject: &str,
        body: &str,
        html_body: Option<String>,
    ) -> Result<(), CoreError> {
        let encryption = match &config.encryption {
            crate::domain::realm::entities::SmtpEncryption::Tls => SmtpEncryption::Tls,
            crate::domain::realm::entities::SmtpEncryption::StartTls => SmtpEncryption::StartTls,
            crate::domain::realm::entities::SmtpEncryption::None => SmtpEncryption::None,
        };

        let sender = SmtpEmailSender::with_config(
            &config.host,
            config.port,
            &config.username,
            &config.password,
            &encryption,
        )
        .map_err(|e| CoreError::External(format!("Failed to create SMTP sender: {e}")))?;

        let from_email = EmailAddress::new(config.from_email.clone())
            .map_err(|e| CoreError::External(format!("Invalid from email: {e}")))?;
        let from = EmailFrom::new(config.from_name.clone(), from_email)
            .map_err(|e| CoreError::External(format!("Invalid from: {e}")))?;
        let to = EmailAddress::new(to_email.to_string())
            .map_err(|e| CoreError::External(format!("Invalid to email: {e}")))?;
        let email_subject = EmailSubject::new(subject.to_string())
            .map_err(|e| CoreError::External(format!("Invalid subject: {e}")))?;

        let message = EmailMessage::new(from, vec![to], email_subject, body.to_string(), html_body)
            .map_err(|e| CoreError::External(format!("Failed to build email: {e}")))?;

        tokio::time::timeout(self.send_deadline, sender.send(message))
            .await
            .map_err(|_| {
                CoreError::External(format!(
                    "Failed to send email: timed out after {} seconds",
                    self.send_deadline.as_secs()
                ))
            })?
            .map_err(|e| CoreError::External(format!("Failed to send email: {e}")))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use uuid::Uuid;

    use super::*;
    use crate::domain::realm::entities::SmtpEncryption as RealmEncryption;

    async fn silent_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        port
    }

    fn config(port: u16) -> SmtpConfig {
        SmtpConfig {
            id: Uuid::new_v4(),
            realm_id: Uuid::new_v4(),
            host: "127.0.0.1".to_string(),
            port,
            username: "u".to_string(),
            password: "p".to_string(),
            from_email: "from@example.com".to_string(),
            from_name: "From".to_string(),
            encryption: RealmEncryption::None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn a_server_that_never_greets_fails_the_send_at_the_deadline() {
        let port = silent_server().await;
        let adapter = SmtpEmailPort {
            send_deadline: Duration::from_millis(200),
        };

        let sent = tokio::time::timeout(
            Duration::from_secs(5),
            adapter.send_email(&config(port), "to@example.com", "subject", "body", None),
        )
        .await
        .expect("the adapter gives up on its own");

        assert!(
            matches!(&sent, Err(CoreError::External(reason)) if reason.contains("timed out")),
            "{sent:?}"
        );
    }
}
