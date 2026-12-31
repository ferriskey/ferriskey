use std::fmt;
use std::str::FromStr;

use aws_lc_rs::digest::{SHA256, SHA512, digest};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use tracing::error;
use utoipa::ToSchema;

use crate::SecurityError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum SigningAlgorithm {
    #[serde(rename = "RS256")]
    Rs256,
    #[serde(rename = "PS256")]
    Ps256,
    #[serde(rename = "ES256")]
    Es256,
    #[serde(rename = "EdDSA")]
    EdDsa,
}

impl SigningAlgorithm {
    pub const ALL: [Self; 4] = [Self::Rs256, Self::Ps256, Self::Es256, Self::EdDsa];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Ps256 => "PS256",
            Self::Es256 => "ES256",
            Self::EdDsa => "EdDSA",
        }
    }

    /// The algorithm a realm signs its tokens with, from its stored setting. A
    /// value this version does not know signs with RS256, which every client
    /// supports, instead of stopping the realm.
    pub fn of_realm(stored: Option<&str>) -> Self {
        let Some(stored) = stored else {
            return Self::Rs256;
        };

        stored.parse().unwrap_or_else(|_| {
            error!(
                algorithm = stored,
                "a realm has an unknown default signing algorithm: signing with RS256"
            );
            Self::Rs256
        })
    }

    /// The `at_hash` of an access token in an ID token signed with this
    /// algorithm: the left half of the hash the algorithm itself uses.
    pub fn at_hash(self, access_token: &str) -> String {
        let hash = match self {
            Self::Rs256 | Self::Ps256 | Self::Es256 => &SHA256,
            Self::EdDsa => &SHA512,
        };
        let digest = digest(hash, access_token.as_bytes());
        let (left, _) = digest.as_ref().split_at(hash.output_len() / 2);

        BASE64_URL_SAFE_NO_PAD.encode(left)
    }
}

impl fmt::Display for SigningAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SigningAlgorithm {
    type Err = SecurityError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|algorithm| algorithm.as_str() == value)
            .ok_or_else(|| SecurityError::UnsupportedAlgorithm(value.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stored_name_is_the_published_name() {
        for algorithm in SigningAlgorithm::ALL {
            assert_eq!(
                algorithm
                    .as_str()
                    .parse::<SigningAlgorithm>()
                    .expect("known"),
                algorithm
            );
            assert_eq!(
                serde_json::to_value(algorithm).expect("json"),
                algorithm.as_str()
            );
        }
    }

    #[test]
    fn spec_2099_6_at_hash_is_the_left_half_of_the_hash_of_the_algorithm() {
        for algorithm in SigningAlgorithm::ALL {
            let expected = match algorithm {
                SigningAlgorithm::EdDsa => "3a81oZNherrMQXNJriBBMRLm-k6JqX6iCp7u5ktV05o",
                _ => "ungWv48Bz-pBQUDeXa4iIw",
            };

            assert_eq!(algorithm.at_hash("abc"), expected, "{algorithm}");
        }
    }

    #[test]
    fn spec_2100_3_a_realm_without_a_known_algorithm_signs_with_rs256() {
        assert_eq!(SigningAlgorithm::of_realm(None), SigningAlgorithm::Rs256);
        assert_eq!(
            SigningAlgorithm::of_realm(Some("RSA256")),
            SigningAlgorithm::Rs256
        );
        assert_eq!(
            SigningAlgorithm::of_realm(Some("ES256")),
            SigningAlgorithm::Es256
        );
    }

    #[test]
    fn spec_2098_3_an_unknown_algorithm_is_named_in_the_error() {
        for unknown in ["RSA256", "rs256", "HS256", "none", ""] {
            let error = unknown.parse::<SigningAlgorithm>().expect_err("unknown");

            assert!(matches!(error, SecurityError::UnsupportedAlgorithm(name) if name == unknown));
        }
    }
}
