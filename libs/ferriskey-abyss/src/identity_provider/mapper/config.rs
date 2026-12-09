use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::claims::{ClaimCondition, ClaimMatch, ClaimPath, Conditions};
use super::error::IdpMapperError;

const MAX_ATTRIBUTE_LEN: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdpMapperSyncMode {
    Import,
    Force,
}

impl IdpMapperSyncMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Force => "force",
        }
    }
}

impl TryFrom<&str> for IdpMapperSyncMode {
    type Error = IdpMapperError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "import" => Ok(Self::Import),
            "force" => Ok(Self::Force),
            other => Err(IdpMapperError::InvalidConfig(format!(
                "unknown sync mode `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserProperty {
    FirstName,
    LastName,
}

impl UserProperty {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FirstName => "firstname",
            Self::LastName => "lastname",
        }
    }
}

impl TryFrom<&str> for UserProperty {
    type Error = IdpMapperError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "firstname" => Ok(Self::FirstName),
            "lastname" => Ok(Self::LastName),
            other => Err(IdpMapperError::InvalidConfig(format!(
                "unknown property `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdpMapperConfig {
    ClaimToRole {
        conditions: Conditions,
        role_id: Uuid,
    },
    HardcodedRole {
        role_id: Uuid,
    },
    ClaimToAttribute {
        claim: ClaimPath,
        attribute: String,
    },
    ClaimToGroup {
        conditions: Conditions,
        organization_id: Uuid,
        group_id: Uuid,
    },
    ClaimToProperty {
        claim: ClaimPath,
        property: UserProperty,
    },
}

pub const MAPPER_TYPES: [&str; 5] = [
    "claim-to-role",
    "hardcoded-role",
    "claim-to-attribute",
    "claim-to-group",
    "claim-to-property",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConditionWire {
    claim: String,
    #[serde(rename = "match")]
    kind: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimToRoleWire {
    conditions: Vec<ConditionWire>,
    role_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HardcodedRoleWire {
    role_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimToAttributeWire {
    claim: String,
    attribute: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimToGroupWire {
    conditions: Vec<ConditionWire>,
    organization_id: Uuid,
    group_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimToPropertyWire {
    claim: String,
    property: String,
}

fn parse<T: serde::de::DeserializeOwned>(config: &Value) -> Result<T, IdpMapperError> {
    T::deserialize(config).map_err(|error| IdpMapperError::InvalidConfig(error.to_string()))
}

fn conditions(wire: Vec<ConditionWire>) -> Result<Conditions, IdpMapperError> {
    wire.into_iter()
        .map(|condition| {
            Ok(ClaimCondition {
                claim: ClaimPath::try_from(condition.claim.as_str())?,
                matches: ClaimMatch::from_parts(&condition.kind, &condition.value)?,
            })
        })
        .collect::<Result<Vec<_>, IdpMapperError>>()
        .and_then(Conditions::try_from)
}

fn conditions_json(conditions: &Conditions) -> Value {
    Value::Array(
        conditions
            .as_slice()
            .iter()
            .map(|condition| {
                json!({
                    "claim": condition.claim.to_string(),
                    "match": condition.matches.kind(),
                    "value": condition.matches.operand(),
                })
            })
            .collect(),
    )
}

fn reject_nul(text: &str, field: &str) -> Result<(), IdpMapperError> {
    if text.contains('\0') {
        return Err(IdpMapperError::InvalidConfig(format!(
            "{field} must not contain a NUL character"
        )));
    }
    Ok(())
}

pub fn validate_attribute_name(attribute: &str) -> Result<(), IdpMapperError> {
    if attribute.is_empty() || attribute.chars().count() > MAX_ATTRIBUTE_LEN {
        return Err(IdpMapperError::InvalidConfig(
            "attribute must be 1 to 255 characters".to_string(),
        ));
    }
    reject_nul(attribute, "attribute")
}

fn validate_claim_path(claim: &ClaimPath) -> Result<(), IdpMapperError> {
    claim
        .segments()
        .iter()
        .try_for_each(|segment| reject_nul(segment, "claim"))
}

fn validate_conditions(conditions: &Conditions) -> Result<(), IdpMapperError> {
    conditions.as_slice().iter().try_for_each(|condition| {
        validate_claim_path(&condition.claim)?;
        reject_nul(condition.matches.operand(), "condition value")
    })
}

impl IdpMapperConfig {
    pub fn validate(&self) -> Result<(), IdpMapperError> {
        match self {
            Self::ClaimToRole { conditions, .. } | Self::ClaimToGroup { conditions, .. } => {
                validate_conditions(conditions)
            }
            Self::HardcodedRole { .. } => Ok(()),
            Self::ClaimToAttribute { claim, attribute } => {
                validate_claim_path(claim)?;
                validate_attribute_name(attribute)
            }
            Self::ClaimToProperty { claim, .. } => validate_claim_path(claim),
        }
    }

    pub fn from_wire(mapper_type: &str, config: &Value) -> Result<Self, IdpMapperError> {
        match mapper_type {
            "claim-to-role" => {
                let wire: ClaimToRoleWire = parse(config)?;
                Ok(Self::ClaimToRole {
                    conditions: conditions(wire.conditions)?,
                    role_id: wire.role_id,
                })
            }
            "hardcoded-role" => {
                let wire: HardcodedRoleWire = parse(config)?;
                Ok(Self::HardcodedRole {
                    role_id: wire.role_id,
                })
            }
            "claim-to-attribute" => {
                let wire: ClaimToAttributeWire = parse(config)?;
                validate_attribute_name(&wire.attribute)?;
                Ok(Self::ClaimToAttribute {
                    claim: ClaimPath::try_from(wire.claim.as_str())?,
                    attribute: wire.attribute,
                })
            }
            "claim-to-group" => {
                let wire: ClaimToGroupWire = parse(config)?;
                Ok(Self::ClaimToGroup {
                    conditions: conditions(wire.conditions)?,
                    organization_id: wire.organization_id,
                    group_id: wire.group_id,
                })
            }
            "claim-to-property" => {
                let wire: ClaimToPropertyWire = parse(config)?;
                Ok(Self::ClaimToProperty {
                    claim: ClaimPath::try_from(wire.claim.as_str())?,
                    property: UserProperty::try_from(wire.property.as_str())?,
                })
            }
            _ => Err(IdpMapperError::UnknownType),
        }
    }

    pub fn to_wire(&self) -> (&'static str, Value) {
        match self {
            Self::ClaimToRole {
                conditions,
                role_id,
            } => (
                "claim-to-role",
                json!({"conditions": conditions_json(conditions), "role_id": role_id}),
            ),
            Self::HardcodedRole { role_id } => ("hardcoded-role", json!({"role_id": role_id})),
            Self::ClaimToAttribute { claim, attribute } => (
                "claim-to-attribute",
                json!({"claim": claim.to_string(), "attribute": attribute}),
            ),
            Self::ClaimToGroup {
                conditions,
                organization_id,
                group_id,
            } => (
                "claim-to-group",
                json!({
                    "conditions": conditions_json(conditions),
                    "organization_id": organization_id,
                    "group_id": group_id,
                }),
            ),
            Self::ClaimToProperty { claim, property } => (
                "claim-to-property",
                json!({"claim": claim.to_string(), "property": property.as_str()}),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role_id() -> Uuid {
        Uuid::from_u128(7)
    }

    fn samples() -> Vec<(&'static str, Value)> {
        vec![
            (
                "claim-to-role",
                json!({
                    "conditions": [
                        {"claim": "groups", "match": "contains", "value": "data-admins"},
                        {"claim": "realm_access.roles", "match": "regex", "value": "a.*"},
                        {"claim": r"http://s\.e\.com/r", "match": "equals", "value": "x"}
                    ],
                    "role_id": role_id()
                }),
            ),
            ("hardcoded-role", json!({"role_id": role_id()})),
            (
                "claim-to-attribute",
                json!({"claim": "department", "attribute": "department"}),
            ),
            (
                "claim-to-group",
                json!({
                    "conditions": [{"claim": "groups", "match": "contains", "value": "g"}],
                    "organization_id": Uuid::from_u128(8),
                    "group_id": Uuid::from_u128(9)
                }),
            ),
            (
                "claim-to-property",
                json!({"claim": "given_name", "property": "firstname"}),
            ),
        ]
    }

    #[test]
    fn wire_round_trips_for_every_type() {
        for (mapper_type, config) in samples() {
            let parsed = IdpMapperConfig::from_wire(mapper_type, &config).expect("parses");
            let (written_type, written) = parsed.to_wire();
            assert_eq!(written_type, mapper_type);
            assert_eq!(written, config, "{mapper_type}");
            assert_eq!(
                IdpMapperConfig::from_wire(written_type, &written).expect("reparses"),
                parsed
            );
        }
        assert_eq!(samples().len(), MAPPER_TYPES.len());
    }

    #[test]
    fn rejects_unknown_type() {
        assert_eq!(
            IdpMapperConfig::from_wire("nope", &json!({})),
            Err(IdpMapperError::UnknownType)
        );
    }

    #[test]
    fn rejects_bad_regex() {
        let config = json!({
            "conditions": [{"claim": "g", "match": "regex", "value": "("}],
            "role_id": role_id()
        });
        assert_eq!(
            IdpMapperConfig::from_wire("claim-to-role", &config),
            Err(IdpMapperError::InvalidRegex)
        );
    }

    #[test]
    fn rejects_missing_field_unknown_field_and_bad_values() {
        let cases = [
            ("hardcoded-role", json!({})),
            ("hardcoded-role", json!({"role_id": "not-a-uuid"})),
            ("hardcoded-role", json!({"role_id": role_id(), "extra": 1})),
            ("claim-to-attribute", json!({"claim": "a"})),
            (
                "claim-to-property",
                json!({"claim": "a", "property": "email"}),
            ),
            (
                "claim-to-role",
                json!({"conditions": [{"claim": "g", "match": "like", "value": "x"}], "role_id": role_id()}),
            ),
        ];
        for (mapper_type, config) in cases {
            assert!(
                matches!(
                    IdpMapperConfig::from_wire(mapper_type, &config),
                    Err(IdpMapperError::InvalidConfig(_))
                ),
                "{mapper_type} {config}"
            );
        }
    }

    #[test]
    fn rejects_empty_conditions_empty_claim_and_bad_attribute() {
        assert_eq!(
            IdpMapperConfig::from_wire(
                "claim-to-role",
                &json!({"conditions": [], "role_id": role_id()})
            ),
            Err(IdpMapperError::EmptyConditions)
        );
        assert_eq!(
            IdpMapperConfig::from_wire(
                "claim-to-property",
                &json!({"claim": "", "property": "lastname"})
            ),
            Err(IdpMapperError::InvalidClaimPath)
        );
        for attribute in [String::new(), "a".repeat(256)] {
            assert!(matches!(
                IdpMapperConfig::from_wire(
                    "claim-to-attribute",
                    &json!({"claim": "a", "attribute": attribute})
                ),
                Err(IdpMapperError::InvalidConfig(_))
            ));
        }
        assert!(
            IdpMapperConfig::from_wire(
                "claim-to-attribute",
                &json!({"claim": "a", "attribute": "a".repeat(255)})
            )
            .is_ok()
        );
    }

    fn path(raw: &str) -> ClaimPath {
        ClaimPath::try_from(raw).expect("path")
    }

    fn one_condition(claim: &str, value: &str) -> Conditions {
        Conditions::try_from(vec![ClaimCondition {
            claim: path(claim),
            matches: ClaimMatch::Equals(value.to_string()),
        }])
        .expect("conditions")
    }

    #[test]
    fn validate_rejects_a_nul_character_in_every_stored_string() {
        let rejected = [
            IdpMapperConfig::ClaimToRole {
                conditions: one_condition("a\0", "x"),
                role_id: role_id(),
            },
            IdpMapperConfig::ClaimToRole {
                conditions: one_condition("a", "x\0"),
                role_id: role_id(),
            },
            IdpMapperConfig::ClaimToGroup {
                conditions: one_condition("a.b\0", "x"),
                organization_id: Uuid::from_u128(8),
                group_id: Uuid::from_u128(9),
            },
            IdpMapperConfig::ClaimToGroup {
                conditions: one_condition("a", "\0"),
                organization_id: Uuid::from_u128(8),
                group_id: Uuid::from_u128(9),
            },
            IdpMapperConfig::ClaimToAttribute {
                claim: path("a\0"),
                attribute: "a".to_string(),
            },
            IdpMapperConfig::ClaimToAttribute {
                claim: path("a"),
                attribute: "a\0".to_string(),
            },
            IdpMapperConfig::ClaimToProperty {
                claim: path("a\0"),
                property: UserProperty::LastName,
            },
        ];

        for config in rejected {
            assert!(
                matches!(config.validate(), Err(IdpMapperError::InvalidConfig(_))),
                "{config:?}"
            );
        }
    }

    #[test]
    fn validate_accepts_every_sample() {
        for (mapper_type, config) in samples() {
            let parsed = IdpMapperConfig::from_wire(mapper_type, &config).expect("parses");
            assert_eq!(parsed.validate(), Ok(()), "{mapper_type}");
        }
    }

    #[test]
    fn sync_mode_wire_values() {
        assert_eq!(
            IdpMapperSyncMode::try_from("import"),
            Ok(IdpMapperSyncMode::Import)
        );
        assert_eq!(
            IdpMapperSyncMode::try_from("force"),
            Ok(IdpMapperSyncMode::Force)
        );
        assert!(IdpMapperSyncMode::try_from("x").is_err());
        assert_eq!(IdpMapperSyncMode::Force.as_str(), "force");
    }
}
