use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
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
    fn spec_2098_3_an_unknown_algorithm_is_named_in_the_error() {
        for unknown in ["RSA256", "rs256", "HS256", "none", ""] {
            let error = unknown.parse::<SigningAlgorithm>().expect_err("unknown");

            assert!(matches!(error, SecurityError::UnsupportedAlgorithm(name) if name == unknown));
        }
    }
}
