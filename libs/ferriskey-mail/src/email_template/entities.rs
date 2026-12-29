use std::collections::HashMap;
use std::fmt::Display;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::pagination::DateRange;
use ferriskey_domain::realm::RealmId;
use ferriskey_domain::realm::scope::RealmOwned;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailType {
    ResetPassword,
    MagicLink,
    EmailVerification,
    RequiredActions,
}

impl Display for EmailType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EmailType::ResetPassword => write!(f, "reset_password"),
            EmailType::MagicLink => write!(f, "magic_link"),
            EmailType::EmailVerification => write!(f, "email_verification"),
            EmailType::RequiredActions => write!(f, "required_actions"),
        }
    }
}

impl TryFrom<String> for EmailType {
    type Error = CoreError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "reset_password" => Ok(EmailType::ResetPassword),
            "magic_link" => Ok(EmailType::MagicLink),
            "email_verification" => Ok(EmailType::EmailVerification),
            "required_actions" => Ok(EmailType::RequiredActions),
            _ => Err(CoreError::InvalidEmailTemplateStructure(format!(
                "unknown email type: {value}"
            ))),
        }
    }
}

impl EmailType {
    pub fn available_variables(&self) -> Vec<TemplateVariable> {
        let mut vars = vec![
            TemplateVariable {
                name: "user.first_name".to_string(),
                description: "User's first name".to_string(),
            },
            TemplateVariable {
                name: "user.last_name".to_string(),
                description: "User's last name".to_string(),
            },
            TemplateVariable {
                name: "user.email".to_string(),
                description: "User's email address".to_string(),
            },
            TemplateVariable {
                name: "expiration".to_string(),
                description: "Expiration time".to_string(),
            },
            TemplateVariable {
                name: "requested_at".to_string(),
                description: "Date and time the email was requested (UTC, RFC 3339)".to_string(),
            },
            TemplateVariable {
                name: "user_agent".to_string(),
                description: "User agent of the request that triggered the email".to_string(),
            },
        ];

        match self {
            EmailType::ResetPassword => {
                vars.push(TemplateVariable {
                    name: "reset_link".to_string(),
                    description: "Password reset link".to_string(),
                });
            }
            EmailType::MagicLink => {
                vars.push(TemplateVariable {
                    name: "magic_link".to_string(),
                    description: "Magic link URL".to_string(),
                });
            }
            EmailType::EmailVerification => {
                vars.push(TemplateVariable {
                    name: "verification_link".to_string(),
                    description: "Email verification link".to_string(),
                });
            }
            EmailType::RequiredActions => {
                vars.push(TemplateVariable {
                    name: "action_link".to_string(),
                    description: "Account setup / required actions link".to_string(),
                });
                vars.push(TemplateVariable {
                    name: "actions".to_string(),
                    description: "List of required actions to complete".to_string(),
                });
                vars.push(TemplateVariable {
                    name: "user.name".to_string(),
                    description: "User's display name".to_string(),
                });
            }
        }

        vars
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TemplateVariable {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EmailTemplate {
    pub id: Uuid,
    pub realm_id: Uuid,
    pub name: String,
    pub email_type: EmailType,
    pub structure: serde_json::Value,
    pub mjml: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RealmOwned for EmailTemplate {
    fn realm_id(&self) -> RealmId {
        RealmId::new(self.realm_id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmailTemplateFilter {
    pub search: Option<String>,
    pub name: Option<String>,
    pub email_type: Option<EmailType>,
    pub created: DateRange,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailTemplateSortField {
    Name,
    EmailType,
    #[default]
    CreatedAt,
    UpdatedAt,
}

/// Stands in for a `User-Agent` the triggering request did not carry, so a
/// template reading "requested from {{user_agent}}" never renders a gap.
pub const UNKNOWN_USER_AGENT: &str = "unknown";

/// Adds the variables describing the request that triggered an email: when it
/// was made and from what client. Every email type exposes them, so a
/// security-sensitive notice can let its recipient spot a request they never
/// made.
pub fn insert_request_variables(
    variables: &mut HashMap<String, String>,
    requested_at: DateTime<Utc>,
    user_agent: Option<&str>,
) {
    variables.insert(
        "requested_at".to_string(),
        requested_at.to_rfc3339_opts(SecondsFormat::Secs, true),
    );
    variables.insert(
        "user_agent".to_string(),
        user_agent
            .map(str::trim)
            .filter(|agent| !agent.is_empty())
            .unwrap_or(UNKNOWN_USER_AGENT)
            .to_string(),
    );
}

/// Interpolates template variables into HTML content.
/// All variable values are HTML-escaped before substitution.
pub fn interpolate_variables(html: &str, variables: &HashMap<String, String>) -> String {
    let mut result = html.to_string();
    for (key, value) in variables {
        let escaped = html_escape(value);
        result = result.replace(&format!("{{{{{key}}}}}"), &escaped);
    }
    result
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_email_type_display() {
        assert_eq!(EmailType::ResetPassword.to_string(), "reset_password");
        assert_eq!(EmailType::MagicLink.to_string(), "magic_link");
        assert_eq!(
            EmailType::EmailVerification.to_string(),
            "email_verification"
        );
        assert_eq!(EmailType::RequiredActions.to_string(), "required_actions");
    }

    #[test]
    fn test_email_type_try_from() {
        assert_eq!(
            EmailType::try_from("reset_password".to_string()).unwrap(),
            EmailType::ResetPassword
        );
        assert_eq!(
            EmailType::try_from("required_actions".to_string()).unwrap(),
            EmailType::RequiredActions
        );
        assert!(EmailType::try_from("invalid".to_string()).is_err());
    }

    #[test]
    fn test_interpolate_variables() {
        let html = "<p>Hello {{user.first_name}}, click <a href=\"{{reset_link}}\">here</a></p>";
        let mut vars = HashMap::new();
        vars.insert("user.first_name".to_string(), "John".to_string());
        vars.insert(
            "reset_link".to_string(),
            "https://example.com/reset?token=abc".to_string(),
        );

        let result = interpolate_variables(html, &vars);
        assert_eq!(
            result,
            "<p>Hello John, click <a href=\"https://example.com/reset?token=abc\">here</a></p>"
        );
    }

    #[test]
    fn test_interpolate_variables_escapes_html() {
        let html = "<p>{{user.first_name}}</p>";
        let mut vars = HashMap::new();
        vars.insert(
            "user.first_name".to_string(),
            "<script>alert('xss')</script>".to_string(),
        );

        let result = interpolate_variables(html, &vars);
        assert!(result.contains("&lt;script&gt;"));
        assert!(!result.contains("<script>"));
    }

    #[test]
    fn every_email_type_exposes_the_request_origin_variables() {
        for email_type in [
            EmailType::ResetPassword,
            EmailType::MagicLink,
            EmailType::EmailVerification,
            EmailType::RequiredActions,
        ] {
            let vars = email_type.available_variables();

            assert!(
                vars.iter().any(|v| v.name == "requested_at"),
                "{email_type} is missing requested_at"
            );
            assert!(
                vars.iter().any(|v| v.name == "user_agent"),
                "{email_type} is missing user_agent"
            );
        }
    }

    #[test]
    fn request_variables_render_the_time_as_rfc_3339_without_subsecond_noise() {
        let requested_at = DateTime::parse_from_rfc3339("2026-10-17T12:34:56.789Z")
            .expect("a valid timestamp")
            .with_timezone(&Utc);
        let mut variables = HashMap::new();

        insert_request_variables(&mut variables, requested_at, Some("Mozilla/5.0"));

        assert_eq!(
            variables.get("requested_at").map(String::as_str),
            Some("2026-10-17T12:34:56Z")
        );
        assert_eq!(
            variables.get("user_agent").map(String::as_str),
            Some("Mozilla/5.0")
        );
    }

    #[test]
    fn a_missing_or_blank_user_agent_falls_back_to_unknown() {
        for absent in [None, Some(""), Some("   ")] {
            let mut variables = HashMap::new();

            insert_request_variables(&mut variables, Utc::now(), absent);

            assert_eq!(
                variables.get("user_agent").map(String::as_str),
                Some(UNKNOWN_USER_AGENT)
            );
        }
    }

    #[test]
    fn a_user_agent_is_escaped_when_interpolated() {
        let mut variables = HashMap::new();
        insert_request_variables(
            &mut variables,
            Utc::now(),
            Some("<img src=x onerror=alert(1)>"),
        );

        let result = interpolate_variables("<p>{{user_agent}}</p>", &variables);

        assert!(result.contains("&lt;img src=x onerror=alert(1)&gt;"));
        assert!(!result.contains("<img"));
    }

    #[test]
    fn test_available_variables_per_type() {
        let vars = EmailType::ResetPassword.available_variables();
        assert!(vars.iter().any(|v| v.name == "reset_link"));
        assert!(vars.iter().any(|v| v.name == "user.first_name"));

        let vars = EmailType::MagicLink.available_variables();
        assert!(vars.iter().any(|v| v.name == "magic_link"));

        let vars = EmailType::EmailVerification.available_variables();
        assert!(vars.iter().any(|v| v.name == "verification_link"));

        let vars = EmailType::RequiredActions.available_variables();
        assert!(vars.iter().any(|v| v.name == "action_link"));
        assert!(vars.iter().any(|v| v.name == "actions"));
        assert!(vars.iter().any(|v| v.name == "user.name"));
        assert!(vars.iter().any(|v| v.name == "expiration"));
    }
}
