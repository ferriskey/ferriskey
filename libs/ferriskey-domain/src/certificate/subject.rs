use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;

use regex::{Regex, RegexBuilder};
use regex_syntax::ast::parse::Parser;
use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;
use url::Url;
use utoipa::ToSchema;

use super::{ClientCertificate, DistinguishedName};

const MAX_PATTERN_CHARS: usize = 512;
const COMPILED_PATTERN_BYTES: usize = 1 << 20;
const NAME_SEPARATORS: [&str; 2] = [",", ", "];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    try_from = "UncheckedCertificateSubject"
)]
pub enum CertificateSubject {
    SubjectDn(String),
    #[schema(value_type = String)]
    SubjectDnPattern(SubjectPattern),
    SanDns(String),
    SanUri(String),
    SanIp(String),
    SanEmail(String),
}

/// A regular expression over the whole distinguished name, compiled once for all
/// the copies of the subject that holds it.
#[derive(Debug, Clone)]
pub struct SubjectPattern {
    written: String,
    whole_name: Regex,
}

impl SubjectPattern {
    fn matches(&self, name: &DistinguishedName) -> bool {
        NAME_SEPARATORS
            .iter()
            .any(|separator| self.whole_name.is_match(&name.written_with(separator)))
    }
}

impl PartialEq for SubjectPattern {
    fn eq(&self, other: &Self) -> bool {
        self.written == other.written
    }
}

impl Eq for SubjectPattern {}

impl PartialOrd for SubjectPattern {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SubjectPattern {
    fn cmp(&self, other: &Self) -> Ordering {
        self.written.cmp(&other.written)
    }
}

impl Hash for SubjectPattern {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.written.hash(state);
    }
}

impl Serialize for SubjectPattern {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.written.serialize(serializer)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum UncheckedCertificateSubject {
    SubjectDn(String),
    SubjectDnPattern(String),
    SanDns(String),
    SanUri(String),
    SanIp(String),
    SanEmail(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InvalidCertificateSubject {
    #[error("the subject is not a distinguished name: {0}")]
    DistinguishedName(String),
    #[error("the DNS name is empty or contains spaces")]
    DnsName,
    #[error("the URI is not absolute")]
    Uri,
    #[error("the IP address is not an IPv4 or IPv6 address")]
    IpAddress,
    #[error("the email address is not written local@domain")]
    Email,
    #[error("the pattern is not a regular expression of at most 512 characters")]
    Pattern,
    #[error("`{0}` is not a kind of certificate subject")]
    UnknownKind(String),
}

impl CertificateSubject {
    pub const KINDS: [&'static str; 6] = [
        "subject_dn",
        "subject_dn_pattern",
        "san_dns",
        "san_uri",
        "san_ip",
        "san_email",
    ];

    pub fn kind(&self) -> &'static str {
        match self {
            Self::SubjectDn(_) => "subject_dn",
            Self::SubjectDnPattern(_) => "subject_dn_pattern",
            Self::SanDns(_) => "san_dns",
            Self::SanUri(_) => "san_uri",
            Self::SanIp(_) => "san_ip",
            Self::SanEmail(_) => "san_email",
        }
    }

    pub fn value(&self) -> String {
        match self {
            Self::SubjectDnPattern(pattern) => pattern.written.clone(),
            Self::SubjectDn(value)
            | Self::SanDns(value)
            | Self::SanUri(value)
            | Self::SanIp(value)
            | Self::SanEmail(value) => value.clone(),
        }
    }

    pub fn from_kind_and_value(kind: &str, value: &str) -> Result<Self, InvalidCertificateSubject> {
        let value = value.to_string();
        let unchecked = match kind {
            "subject_dn" => UncheckedCertificateSubject::SubjectDn(value),
            "subject_dn_pattern" => UncheckedCertificateSubject::SubjectDnPattern(value),
            "san_dns" => UncheckedCertificateSubject::SanDns(value),
            "san_uri" => UncheckedCertificateSubject::SanUri(value),
            "san_ip" => UncheckedCertificateSubject::SanIp(value),
            "san_email" => UncheckedCertificateSubject::SanEmail(value),
            other => return Err(InvalidCertificateSubject::UnknownKind(other.to_string())),
        };

        Self::try_from(unchecked)
    }

    pub fn matches(&self, certificate: &ClientCertificate) -> bool {
        let names = certificate.alternative_names();

        match self {
            Self::SubjectDn(expected) => DistinguishedName::parse_rfc4514(expected)
                .is_ok_and(|expected| expected.matches(certificate.subject())),
            Self::SubjectDnPattern(pattern) => pattern.matches(certificate.subject()),
            Self::SanDns(expected) => names
                .dns
                .iter()
                .any(|name| name.eq_ignore_ascii_case(expected)),
            Self::SanUri(expected) => names.uri.iter().any(|uri| uri == expected),
            Self::SanIp(expected) => expected
                .parse::<IpAddr>()
                .is_ok_and(|expected| names.ip.contains(&expected)),
            Self::SanEmail(expected) => names
                .email
                .iter()
                .any(|email| same_mailbox(email, expected)),
        }
    }
}

fn whole_name_pattern(pattern: &str) -> Option<Regex> {
    let usable = !pattern.trim().is_empty() && pattern.chars().count() <= MAX_PATTERN_CHARS;
    if !usable {
        return None;
    }
    let written = Parser::new().parse_with_comments(pattern).ok()?;
    let ends_in_a_comment = written
        .comments
        .iter()
        .any(|comment| comment.span.end.offset == pattern.len());
    let closing = match ends_in_a_comment {
        true => "\n)$",
        false => ")$",
    };

    RegexBuilder::new(&format!("^(?:{pattern}{closing}"))
        .size_limit(COMPILED_PATTERN_BYTES)
        .build()
        .ok()
}

const MAILBOX_SEPARATOR: char = '@';
const QUOTE: char = '"';
const QUOTED_PAIR: char = '\\';

fn same_mailbox(presented: &str, expected: &str) -> bool {
    presented
        .rsplit_once(MAILBOX_SEPARATOR)
        .zip(expected.rsplit_once(MAILBOX_SEPARATOR))
        .is_some_and(|((local, domain), (expected_local, expected_domain))| {
            local == expected_local && domain.eq_ignore_ascii_case(expected_domain)
        })
}

fn is_printable(character: char) -> bool {
    character == ' ' || character.is_ascii_graphic()
}

fn is_quoted_local_part(local: &str) -> bool {
    let Some(content) = local
        .strip_prefix(QUOTE)
        .and_then(|rest| rest.strip_suffix(QUOTE))
    else {
        return false;
    };
    let mut characters = content.chars();

    while let Some(character) = characters.next() {
        let allowed = match character {
            QUOTED_PAIR => characters.next().is_some_and(is_printable),
            QUOTE => false,
            other => is_printable(other),
        };
        if !allowed {
            return false;
        }
    }

    true
}

fn is_plain_local_part(local: &str) -> bool {
    !local.is_empty()
        && !local.contains(char::is_whitespace)
        && !local.contains([MAILBOX_SEPARATOR, QUOTE])
}

fn is_email(value: &str) -> bool {
    value
        .rsplit_once(MAILBOX_SEPARATOR)
        .is_some_and(|(local, domain)| {
            !domain.is_empty()
                && !domain.contains(char::is_whitespace)
                && (is_plain_local_part(local) || is_quoted_local_part(local))
        })
}

impl TryFrom<UncheckedCertificateSubject> for CertificateSubject {
    type Error = InvalidCertificateSubject;

    fn try_from(unchecked: UncheckedCertificateSubject) -> Result<Self, Self::Error> {
        match unchecked {
            UncheckedCertificateSubject::SubjectDn(value) => {
                DistinguishedName::parse_rfc4514(&value)
                    .map(|name| Self::SubjectDn(name.to_rfc4514()))
                    .map_err(|error| {
                        InvalidCertificateSubject::DistinguishedName(error.to_string())
                    })
            }
            UncheckedCertificateSubject::SubjectDnPattern(pattern) => whole_name_pattern(&pattern)
                .map(|whole_name| {
                    Self::SubjectDnPattern(SubjectPattern {
                        written: pattern,
                        whole_name,
                    })
                })
                .ok_or(InvalidCertificateSubject::Pattern),
            UncheckedCertificateSubject::SanDns(value) => {
                let name = value.trim().to_ascii_lowercase();
                let usable = !name.is_empty()
                    && !name.contains(char::is_whitespace)
                    && name.parse::<IpAddr>().is_err();
                usable
                    .then_some(Self::SanDns(name))
                    .ok_or(InvalidCertificateSubject::DnsName)
            }
            UncheckedCertificateSubject::SanUri(value) => Url::parse(&value)
                .map(|_| Self::SanUri(value))
                .map_err(|_| InvalidCertificateSubject::Uri),
            UncheckedCertificateSubject::SanIp(value) => value
                .trim()
                .parse::<IpAddr>()
                .map(|address| Self::SanIp(address.to_string()))
                .map_err(|_| InvalidCertificateSubject::IpAddress),
            UncheckedCertificateSubject::SanEmail(value) => {
                let email = value.trim().to_string();
                is_email(&email)
                    .then_some(Self::SanEmail(email))
                    .ok_or(InvalidCertificateSubject::Email)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::certificate::{
        AttributeTypeAndValue, CertificateIdentity, CertificatePublicKey, CertificateThumbprint,
        SubjectAlternativeNames,
    };

    fn subject(kind: &str, value: &str) -> CertificateSubject {
        CertificateSubject::from_kind_and_value(kind, value)
            .unwrap_or_else(|error| panic!("{kind} {value}: {error}"))
    }

    fn billing_certificate() -> ClientCertificate {
        ClientCertificate::new(
            vec![0x30],
            CertificateThumbprint::try_from(
                "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU".to_string(),
            )
            .expect("thumbprint"),
            CertificateIdentity {
                subject: DistinguishedName::from_encoding_order(vec![
                    vec![AttributeTypeAndValue::new("2.5.4.6", "FR")],
                    vec![AttributeTypeAndValue::new("2.5.4.3", "billing")],
                ]),
                alternative_names: SubjectAlternativeNames {
                    dns: vec!["billing.example.com".to_string()],
                    uri: vec!["spiffe://example.com/billing".to_string()],
                    ip: vec![
                        "10.1.2.3".parse().expect("ip"),
                        "fd00::7".parse().expect("ip"),
                    ],
                    email: vec!["billing@Example.com".to_string()],
                },
                public_key: CertificatePublicKey::Unsupported,
            },
        )
    }

    fn certificate_for(email: &str) -> ClientCertificate {
        ClientCertificate::new(
            vec![0x30],
            CertificateThumbprint::try_from(
                "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU".to_string(),
            )
            .expect("thumbprint"),
            CertificateIdentity {
                subject: DistinguishedName::default(),
                alternative_names: SubjectAlternativeNames {
                    email: vec![email.to_string()],
                    ..SubjectAlternativeNames::default()
                },
                public_key: CertificatePublicKey::Unsupported,
            },
        )
    }

    #[test]
    fn an_email_matches_its_mailbox_exactly_and_its_domain_in_any_case() {
        let registered = subject("san_email", "billing@example.com");

        assert!(registered.matches(&certificate_for("billing@example.com")));
        assert!(registered.matches(&certificate_for("billing@EXAMPLE.com")));
        assert!(!registered.matches(&certificate_for("Billing@example.com")));
        assert!(!registered.matches(&certificate_for("billing@example.org")));
    }

    #[test]
    fn a_quoted_mailbox_may_hold_spaces_and_an_at_sign() {
        for email in [
            "\"billing team\"@example.com",
            "\"billing@team\"@example.com",
            "\"billing \\\" team\"@example.com",
            "billing@[192.0.2.7]",
        ] {
            assert!(
                subject("san_email", email).matches(&certificate_for(email)),
                "{email}"
            );
        }

        for email in [
            "billing team@example.com",
            "\"billing team@example.com",
            "\"billing \" team\"@example.com",
            "\"billing\nteam\"@example.com",
            "billing@team@example.com",
            "\"\"@",
        ] {
            assert_eq!(
                CertificateSubject::from_kind_and_value("san_email", email),
                Err(InvalidCertificateSubject::Email),
                "{email:?}"
            );
        }
    }

    #[test]
    fn spec_2129_1_each_kind_of_subject_matches_its_certificate_field() {
        let certificate = billing_certificate();

        for (kind, value) in [
            ("subject_dn", "CN=billing,C=FR"),
            ("subject_dn", "cn=Billing, c=fr"),
            ("san_dns", "billing.example.com"),
            ("san_dns", "Billing.Example.COM"),
            ("san_uri", "spiffe://example.com/billing"),
            ("san_ip", "10.1.2.3"),
            ("san_ip", "fd00:0:0:0:0:0:0:7"),
            ("san_email", "billing@example.com"),
        ] {
            assert!(subject(kind, value).matches(&certificate), "{kind} {value}");
        }
    }

    #[test]
    fn spec_2129_3_another_subject_does_not_match() {
        let certificate = billing_certificate();

        for (kind, value) in [
            ("subject_dn", "CN=billing"),
            ("subject_dn", "CN=billing-2,C=FR"),
            ("san_dns", "example.com"),
            ("san_dns", "billing.example.com.evil.test"),
            ("san_uri", "spiffe://example.com/billing/2"),
            ("san_uri", "SPIFFE://EXAMPLE.COM/BILLING"),
            ("san_ip", "10.1.2.4"),
            ("san_email", "billing@example.org"),
            ("san_dns", "10.1.2.3"),
            ("san_email", "billing.example.com"),
        ] {
            assert!(
                CertificateSubject::from_kind_and_value(kind, value)
                    .is_ok_and(|subject| !subject.matches(&certificate))
                    || CertificateSubject::from_kind_and_value(kind, value).is_err(),
                "{kind} {value}"
            );
        }
    }

    #[test]
    fn spec_2131_1_a_pattern_is_accepted_when_it_matches_the_whole_name() {
        let certificate = billing_certificate();

        for pattern in [
            "CN=billing,C=FR",
            "CN=billing, C=FR",
            "CN=bill.*,C=FR",
            "CN=[a-z]+, C=(FR|DE)",
            ".*",
        ] {
            assert!(
                subject("subject_dn_pattern", pattern).matches(&certificate),
                "{pattern}"
            );
        }
    }

    #[test]
    fn spec_2131_2_a_pattern_that_covers_only_part_of_the_name_is_refused() {
        let certificate = billing_certificate();

        for pattern in [
            "CN=bill",
            "CN=billing",
            "C=FR",
            "billing",
            "CN=billing,C=F",
            "CN=billing-2,C=FR",
        ] {
            assert!(
                !subject("subject_dn_pattern", pattern).matches(&certificate),
                "{pattern}"
            );
        }

        let other = subject("subject_dn_pattern", "CN=app");
        assert!(!other.matches(&billing_certificate()));
    }

    #[test]
    fn an_alternation_cannot_escape_the_whole_name_rule() {
        let certificate = billing_certificate();

        assert!(!subject("subject_dn_pattern", "CN=bill|X").matches(&certificate));
        assert!(!subject("subject_dn_pattern", "X|C=FR").matches(&certificate));
        assert!(subject("subject_dn_pattern", "X|CN=billing,C=FR").matches(&certificate));
    }

    #[test]
    fn a_pattern_that_ends_in_a_comment_still_covers_the_whole_name() {
        let certificate = billing_certificate();

        for pattern in [
            "(?x)CN=billing,C=FR # the billing service",
            "(?x) CN=billing , C=FR # the billing service\n",
            "(?x)CN=bill.* # every billing service",
        ] {
            assert!(
                subject("subject_dn_pattern", pattern).matches(&certificate),
                "{pattern}"
            );
        }
        for pattern in ["(?x)CN=billing # no country", "(?x)C=FR # no name"] {
            assert!(
                !subject("subject_dn_pattern", pattern).matches(&certificate),
                "{pattern}"
            );
        }
    }

    #[test]
    fn spec_2131_3_an_invalid_pattern_is_refused() {
        let too_long = "a".repeat(513);

        for pattern in [
            "",
            "   ",
            "CN=(billing",
            "CN=[a-",
            "(?<n>",
            "CN=bill)|(X",
            too_long.as_str(),
        ] {
            assert_eq!(
                CertificateSubject::from_kind_and_value("subject_dn_pattern", pattern),
                Err(InvalidCertificateSubject::Pattern),
                "{pattern:?}"
            );
        }
    }

    #[test]
    fn a_distinguished_name_is_kept_in_one_spelling() {
        assert_eq!(
            subject("subject_dn", " cn = billing , C=FR "),
            CertificateSubject::SubjectDn("CN=billing,C=FR".to_string())
        );
        assert_eq!(
            subject("san_dns", "Billing.Example.COM").value(),
            "billing.example.com"
        );
        assert_eq!(subject("san_ip", "fd00:0:0:0:0:0:0:7").value(), "fd00::7");
    }

    #[test]
    fn spec_2129_4_a_value_that_does_not_fit_its_kind_is_refused() {
        let cases = [
            ("subject_dn", "billing"),
            ("subject_dn", ""),
            ("san_dns", ""),
            ("san_dns", "billing example"),
            ("san_uri", "billing"),
            ("san_ip", "10.1.2"),
            ("san_email", "billing"),
            ("san_email", "@example.com"),
            ("common_name", "billing"),
        ];

        for (kind, value) in cases {
            assert!(
                CertificateSubject::from_kind_and_value(kind, value).is_err(),
                "{kind} {value:?}"
            );
        }
    }

    #[test]
    fn a_subject_is_a_kind_and_a_value_in_json() {
        let written = json!({ "kind": "san_ip", "value": "10.1.2.3" });
        let read: CertificateSubject = serde_json::from_value(written.clone()).expect("read");

        assert_eq!(read, CertificateSubject::SanIp("10.1.2.3".to_string()));
        assert_eq!(serde_json::to_value(&read).expect("write"), written);
        assert_eq!(read.kind(), "san_ip");
        assert!(
            serde_json::from_value::<CertificateSubject>(
                json!({ "kind": "subject_dn", "value": "billing" })
            )
            .is_err()
        );
        for kind in CertificateSubject::KINDS {
            assert!(
                serde_json::from_value::<CertificateSubject>(json!({ "kind": kind, "value": "" }))
                    .is_err(),
                "{kind}"
            );
        }
    }
}
