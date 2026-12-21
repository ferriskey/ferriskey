use thiserror::Error;

use ferriskey_domain::common::app_errors::CoreError;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdpMapperError {
    #[error("invalid claim path")]
    InvalidClaimPath,
    #[error("invalid regular expression")]
    InvalidRegex,
    #[error("at least one condition is required")]
    EmptyConditions,
    #[error("the target does not belong to the realm of the identity provider")]
    TargetNotInRealm,
    #[error("unknown mapper type")]
    UnknownType,
    #[error("a mapper with this name already exists on the identity provider")]
    DuplicateName,
    #[error("mapper not found")]
    NotFound,
    #[error("invalid mapper configuration: {0}")]
    InvalidConfig(String),
}

impl From<IdpMapperError> for CoreError {
    fn from(error: IdpMapperError) -> Self {
        match error {
            IdpMapperError::NotFound => CoreError::NotFound,
            IdpMapperError::DuplicateName => CoreError::AlreadyExists,
            other => CoreError::InvalidProviderConfiguration(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapperSkip {
    TargetDeleted,
    ClaimShape,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_to_core_errors() {
        assert!(matches!(
            CoreError::from(IdpMapperError::NotFound),
            CoreError::NotFound
        ));
        assert!(matches!(
            CoreError::from(IdpMapperError::DuplicateName),
            CoreError::AlreadyExists
        ));
        for error in [
            IdpMapperError::InvalidClaimPath,
            IdpMapperError::InvalidRegex,
            IdpMapperError::EmptyConditions,
            IdpMapperError::TargetNotInRealm,
            IdpMapperError::UnknownType,
            IdpMapperError::InvalidConfig("x".to_string()),
        ] {
            assert!(matches!(
                CoreError::from(error),
                CoreError::InvalidProviderConfiguration(_)
            ));
        }
    }
}
