use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use utoipa::ToSchema;

use super::entities::SecurityEvent;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuditPiiMode {
    #[default]
    Off,
    Mask,
    Pseudonymise,
}

impl AuditPiiMode {
    pub fn as_str(&self) -> &str {
        match self {
            AuditPiiMode::Off => "off",
            AuditPiiMode::Mask => "mask",
            AuditPiiMode::Pseudonymise => "pseudonymise",
        }
    }
}

impl std::str::FromStr for AuditPiiMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "off" => Ok(AuditPiiMode::Off),
            "mask" => Ok(AuditPiiMode::Mask),
            "pseudonymise" => Ok(AuditPiiMode::Pseudonymise),
            _ => Err("seawatch_pii_mode must be one of 'off', 'mask', or 'pseudonymise'"),
        }
    }
}

#[derive(Clone)]
pub struct PiiConfig {
    pub mode: AuditPiiMode,
    pub pseudo_key: Option<String>,
}

impl std::fmt::Debug for PiiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PiiConfig")
            .field("mode", &self.mode)
            .field(
                "pseudo_key",
                &self.pseudo_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Default for PiiConfig {
    fn default() -> Self {
        Self {
            mode: AuditPiiMode::Off,
            pseudo_key: None,
        }
    }
}

pub fn apply_to_event(
    mut event: SecurityEvent,
    cfg: &PiiConfig,
) -> Result<SecurityEvent, &'static str> {
    match cfg.mode {
        AuditPiiMode::Off => Ok(event),
        AuditPiiMode::Mask => {
            event.ip_address = event.ip_address.map(|ip| mask_ip(&ip));
            event.user_agent = event.user_agent.map(|ua| mask_user_agent(&ua));
            Ok(event)
        }
        AuditPiiMode::Pseudonymise => {
            let key = cfg
                .pseudo_key
                .as_deref()
                .filter(|k| !k.trim().is_empty())
                .ok_or("pseudonymise mode requires a non-empty key")?;
            event.ip_address = event.ip_address.map(|ip| pseudonymise(&ip, key));
            event.user_agent = event.user_agent.map(|ua| pseudonymise(&ua, key));
            Ok(event)
        }
    }
}

pub fn mask_ip(ip: &str) -> String {
    if ip.contains(':') {
        mask_ipv6(ip)
    } else {
        mask_ipv4(ip)
    }
}

fn mask_ipv4(ip: &str) -> String {
    let parts: Vec<&str> = ip.splitn(4, '.').collect();
    if parts.len() == 4 {
        format!("{}.{}.0.0", parts[0], parts[1])
    } else {
        "0.0.0.0".to_string()
    }
}

fn mask_ipv6(ip: &str) -> String {
    match ip.parse::<std::net::Ipv6Addr>() {
        Ok(addr) => {
            let s = addr.segments();
            std::net::Ipv6Addr::new(s[0], s[1], s[2], 0, 0, 0, 0, 0).to_string()
        }
        Err(_) => "::".to_string(),
    }
}

pub fn mask_email(email: &str) -> String {
    let mut parts = email.splitn(2, '@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");

    let masked_local = if local.is_empty() {
        "***".to_string()
    } else {
        let first = &local[..local.len().min(1)];
        format!("{}***", first)
    };

    let masked_domain = if domain.is_empty() {
        "***".to_string()
    } else {
        let first = &domain[..domain.len().min(1)];
        format!("{}***", first)
    };

    format!("{}@{}", masked_local, masked_domain)
}

pub fn mask_user_agent(ua: &str) -> String {
    match ua.trim().split_once('/') {
        Some((product, _)) => {
            let product = product.trim();
            if !product.is_empty()
                && product
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                product.to_string()
            } else {
                "unknown".to_string()
            }
        }
        None => "unknown".to_string(),
    }
}

pub fn pseudonymise(value: &str, key: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key.as_bytes())
        .unwrap_or_else(|_| HmacSha256::new_from_slice(b"fallback").expect("valid key"));
    mac.update(value.as_bytes());
    let result = mac.finalize().into_bytes();
    hex::encode(&result[..8])
}

const UNKNOWN_IDENTIFIER_DOMAIN: &[u8] = b"ferriskey:seawatch:unknown_identifier:v1:";

/// Compute a keyed HMAC-SHA256 digest of a typed login identifier that did not
/// match any account.
///
/// The identifier is trimmed and lowercased before hashing so spacing and case
/// variants (`" Alice@Example.COM "` and `"alice@example.com"`) group together
/// in audit logs without ever storing the raw identifier. A fixed domain
/// separation prefix prevents collisions with IP/User-Agent pseudonyms computed
/// under the same key.
pub fn hash_unknown_identifier(identifier: &str, key: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let normalized = identifier.trim().to_lowercase();
    let mut mac = match HmacSha256::new_from_slice(key.as_bytes()) {
        Ok(mac) => mac,
        Err(_) => unreachable!("HMAC-SHA256 accepts keys of any length"),
    };
    mac.update(UNKNOWN_IDENTIFIER_DOMAIN);
    mac.update(normalized.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pseudonymise_matches_an_independent_hmac_sha256_implementation() {
        assert_eq!(
            pseudonymise("alice@example.com", "pii-key"),
            "ce6f36661d418606"
        );
    }
    use crate::entities::{EventStatus, SecurityEvent, SecurityEventType};
    use ferriskey_domain::realm::RealmId;
    use uuid::Uuid;

    fn make_event() -> SecurityEvent {
        SecurityEvent::new(
            RealmId::from(Uuid::new_v4()),
            SecurityEventType::LoginSuccess,
            EventStatus::Success,
            Uuid::new_v4(),
        )
        .with_context(
            Some("192.168.1.42".to_string()),
            Some("Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/128.0".to_string()),
            None,
        )
    }

    #[test]
    fn test_off_mode_unchanged() {
        let event = make_event();
        let orig_ip = event.ip_address.clone();
        let orig_ua = event.user_agent.clone();
        let cfg = PiiConfig::default();
        let out = apply_to_event(event, &cfg).expect("off mode succeeds");
        assert_eq!(out.ip_address, orig_ip);
        assert_eq!(out.user_agent, orig_ua);
    }

    #[test]
    fn test_invalid_pii_mode_is_rejected() {
        assert_eq!("off".parse::<AuditPiiMode>(), Ok(AuditPiiMode::Off));
        assert_eq!("mask".parse::<AuditPiiMode>(), Ok(AuditPiiMode::Mask));
        assert_eq!(
            "pseudonymise".parse::<AuditPiiMode>(),
            Ok(AuditPiiMode::Pseudonymise)
        );
        assert!("pseudonymize".parse::<AuditPiiMode>().is_err());
        assert!("".parse::<AuditPiiMode>().is_err());
    }

    #[test]
    fn test_mask_ipv4() {
        assert_eq!(mask_ip("192.168.1.42"), "192.168.0.0");
        assert_eq!(mask_ip("10.0.0.1"), "10.0.0.0");
    }

    #[test]
    fn test_mask_ipv6() {
        assert_eq!(
            mask_ip("2001:0db8:85a3:0000:0000:8a2e:0370:7334"),
            "2001:db8:85a3::"
        );
        assert_eq!(mask_ip("2001:db8::1"), "2001:db8::");
        assert_eq!(mask_ip("::1"), "::");
        assert_eq!(mask_ip("not:an:ipv6"), "::");
    }

    #[test]
    fn test_mask_email() {
        assert_eq!(mask_email("alice@example.com"), "a***@e***");
        assert_eq!(mask_email("bob@foo.org"), "b***@f***");
    }

    #[test]
    fn test_mask_user_agent_family_only() {
        assert_eq!(mask_user_agent("Mozilla/5.0 ..."), "Mozilla");
        assert_eq!(mask_user_agent("curl/7.88.1"), "curl");
        assert_eq!(mask_user_agent("Go-http-client/2.0"), "Go-http-client");
        assert_eq!(mask_user_agent("custom-unstructured-string"), "unknown");
        assert_eq!(mask_user_agent("alice@example.com/1.0"), "unknown");
        assert_eq!(mask_user_agent("bad agent/1.0"), "unknown");
    }

    #[test]
    fn test_mask_mode_applies_to_event() {
        let event = make_event();
        let cfg = PiiConfig {
            mode: AuditPiiMode::Mask,
            pseudo_key: None,
        };
        let out = apply_to_event(event, &cfg).expect("mask mode succeeds");
        assert_eq!(out.ip_address.as_deref(), Some("192.168.0.0"));
        assert_eq!(out.user_agent.as_deref(), Some("Mozilla"));
    }

    #[test]
    fn test_pseudonymise_deterministic() {
        let token1 = pseudonymise("192.168.1.42", "secret-key");
        let token2 = pseudonymise("192.168.1.42", "secret-key");
        assert_eq!(token1, token2);
        assert_eq!(token1.len(), 16);
    }

    #[test]
    fn test_pseudonymise_different_inputs_differ() {
        let t1 = pseudonymise("192.168.1.1", "key");
        let t2 = pseudonymise("192.168.1.2", "key");
        assert_ne!(t1, t2);
    }

    #[test]
    fn test_pseudonymise_key_isolation() {
        let t1 = pseudonymise("192.168.1.1", "realm-a-key");
        let t2 = pseudonymise("192.168.1.1", "realm-b-key");
        assert_ne!(t1, t2);
    }

    #[test]
    fn test_pseudonymise_mode_applies_to_event() {
        let event = make_event();
        let key = "test-key";
        let cfg = PiiConfig {
            mode: AuditPiiMode::Pseudonymise,
            pseudo_key: Some(key.to_string()),
        };
        let out = apply_to_event(event.clone(), &cfg).expect("pseudonymise with key succeeds");

        let expected_ip = pseudonymise("192.168.1.42", key);
        assert_eq!(out.ip_address.as_deref(), Some(expected_ip.as_str()));

        let expected_ua = pseudonymise(
            "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/128.0",
            key,
        );
        assert_eq!(out.user_agent.as_deref(), Some(expected_ua.as_str()));
    }

    #[test]
    fn test_pseudonymise_mode_rejects_missing_or_blank_key() {
        for pseudo_key in [None, Some(String::new()), Some("   ".to_string())] {
            let cfg = PiiConfig {
                mode: AuditPiiMode::Pseudonymise,
                pseudo_key,
            };
            assert!(apply_to_event(make_event(), &cfg).is_err());
        }
    }

    #[test]
    fn test_pseudonymise_not_raw() {
        let value = "192.168.1.42";
        let token = pseudonymise(value, "some-key");
        assert_ne!(token, value);
        assert!(!token.contains('.'));
    }

    #[test]
    fn hash_unknown_identifier_groups_trimmed_and_lowercased_variants() {
        let key = "realm-audit-key";
        let baseline = hash_unknown_identifier("alice@example.com", key);
        assert_eq!(baseline.len(), 64);
        assert_eq!(
            hash_unknown_identifier("  Alice@Example.COM \t\n", key),
            baseline
        );
        assert_eq!(hash_unknown_identifier("ALICE@EXAMPLE.COM", key), baseline);
        assert!(!baseline.contains("alice"));
    }

    #[test]
    fn hash_unknown_identifier_separates_identifiers_keys_and_ip_pseudonyms() {
        let key = "shared-key";
        let a = hash_unknown_identifier("alice@example.com", key);
        let b = hash_unknown_identifier("bob@example.com", key);
        let other_key = hash_unknown_identifier("alice@example.com", "other-key");
        let ip_pseudo = pseudonymise("alice@example.com", key);

        assert_ne!(a, b);
        assert_ne!(a, other_key);
        assert!(!a.starts_with(&ip_pseudo));
    }
}
