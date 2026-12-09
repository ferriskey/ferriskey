use std::collections::{HashMap, HashSet};

use serde_json::Value;
use uuid::Uuid;

use super::claims::UpstreamClaims;
use super::config::{IdpMapperConfig, IdpMapperSyncMode};
use super::entities::{
    FirstContact, IdentityProviderMapper, MapperGrant, MapperTarget, MappingEffect, MappingPlan,
};

pub fn plan_mappers(
    mappers: &[IdentityProviderMapper],
    claims: &UpstreamClaims,
    contact: FirstContact,
    owned: &[MapperGrant],
) -> MappingPlan {
    let grants = owned;
    let owned: HashSet<(Uuid, &MapperTarget)> = grants
        .iter()
        .map(|grant| (grant.mapper_id, &grant.target))
        .collect();

    let mut ordered: Vec<&IdentityProviderMapper> = mappers.iter().collect();
    ordered.sort_by_key(|mapper| (mapper.created_at, mapper.id));

    let mut effects = Vec::new();
    for mapper in ordered {
        let active = match mapper.sync_mode {
            IdpMapperSyncMode::Force => true,
            IdpMapperSyncMode::Import => contact == FirstContact::Yes,
        };
        if !active {
            continue;
        }
        let force = mapper.sync_mode == IdpMapperSyncMode::Force;
        plan_one(mapper, claims, force, &owned, &mut effects);
        if force {
            revoke_retargeted(mapper, grants, &mut effects);
        }
    }

    MappingPlan {
        effects: reconcile(effects),
    }
}

fn plan_one(
    mapper: &IdentityProviderMapper,
    claims: &UpstreamClaims,
    force: bool,
    owned: &HashSet<(Uuid, &MapperTarget)>,
    effects: &mut Vec<MappingEffect>,
) {
    let mapper_id = mapper.id;
    match &mapper.config {
        IdpMapperConfig::ClaimToRole {
            conditions,
            role_id,
        } => membership(
            mapper_id,
            MapperTarget::Role(*role_id),
            conditions.all_match(claims),
            force,
            owned,
            effects,
        ),
        IdpMapperConfig::HardcodedRole { role_id } => membership(
            mapper_id,
            MapperTarget::Role(*role_id),
            true,
            force,
            owned,
            effects,
        ),
        IdpMapperConfig::ClaimToGroup {
            conditions,
            organization_id,
            group_id,
        } => membership(
            mapper_id,
            MapperTarget::Group {
                organization_id: *organization_id,
                group_id: *group_id,
            },
            conditions.all_match(claims),
            force,
            owned,
            effects,
        ),
        IdpMapperConfig::ClaimToAttribute { claim, attribute } => {
            let target = MapperTarget::Attribute(attribute.clone());
            match claims.get(claim).and_then(claim_text) {
                Some(value) => effects.push(MappingEffect::Set {
                    mapper_id,
                    target,
                    value,
                }),
                None => {
                    if force && owned.contains(&(mapper_id, &target)) {
                        effects.push(MappingEffect::Revoke { mapper_id, target });
                    }
                }
            }
        }
        IdpMapperConfig::ClaimToProperty { claim, property } => {
            if let Some(value) = claims.get(claim).and_then(claim_text) {
                effects.push(MappingEffect::Set {
                    mapper_id,
                    target: MapperTarget::Property(*property),
                    value,
                });
            }
        }
    }
}

pub fn targets_kept_on_update(
    updated: &IdentityProviderMapper,
    siblings: &[IdentityProviderMapper],
) -> Option<Vec<MapperTarget>> {
    if updated.sync_mode != IdpMapperSyncMode::Force {
        return None;
    }
    let mut kept: Vec<MapperTarget> = current_target(&updated.config).into_iter().collect();
    for sibling in siblings.iter().filter(|sibling| sibling.id != updated.id) {
        if let Some(target) = current_target(&sibling.config)
            && !kept.contains(&target)
        {
            kept.push(target);
        }
    }
    Some(kept)
}

fn current_target(config: &IdpMapperConfig) -> Option<MapperTarget> {
    match config {
        IdpMapperConfig::ClaimToRole { role_id, .. }
        | IdpMapperConfig::HardcodedRole { role_id } => Some(MapperTarget::Role(*role_id)),
        IdpMapperConfig::ClaimToGroup {
            organization_id,
            group_id,
            ..
        } => Some(MapperTarget::Group {
            organization_id: *organization_id,
            group_id: *group_id,
        }),
        IdpMapperConfig::ClaimToAttribute { attribute, .. } => {
            Some(MapperTarget::Attribute(attribute.clone()))
        }
        IdpMapperConfig::ClaimToProperty { .. } => None,
    }
}

fn revoke_retargeted(
    mapper: &IdentityProviderMapper,
    grants: &[MapperGrant],
    effects: &mut Vec<MappingEffect>,
) {
    let current = current_target(&mapper.config);
    for grant in grants {
        let retargeted = grant.mapper_id == mapper.id
            && current.as_ref() != Some(&grant.target)
            && !matches!(grant.target, MapperTarget::Property(_));
        if retargeted {
            effects.push(MappingEffect::Revoke {
                mapper_id: mapper.id,
                target: grant.target.clone(),
            });
        }
    }
}

fn membership(
    mapper_id: Uuid,
    target: MapperTarget,
    matched: bool,
    force: bool,
    owned: &HashSet<(Uuid, &MapperTarget)>,
    effects: &mut Vec<MappingEffect>,
) {
    if matched {
        effects.push(MappingEffect::Grant { mapper_id, target });
    } else if force && owned.contains(&(mapper_id, &target)) {
        effects.push(MappingEffect::Revoke { mapper_id, target });
    }
}

fn claim_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Array(_) | Value::Object(_) => Some(value.to_string()),
    }
}

fn reconcile(effects: Vec<MappingEffect>) -> Vec<MappingEffect> {
    let granted: HashSet<MapperTarget> = effects
        .iter()
        .filter_map(|effect| match effect {
            MappingEffect::Grant { target, .. } => Some(target.clone()),
            _ => None,
        })
        .collect();

    let mut last_set: HashMap<&MapperTarget, usize> = HashMap::new();
    for (index, effect) in effects.iter().enumerate() {
        if let MappingEffect::Set { target, .. } = effect {
            last_set.insert(target, index);
        }
    }

    let keep: Vec<bool> = effects
        .iter()
        .enumerate()
        .map(|(index, effect)| match effect {
            MappingEffect::Grant { .. } => true,
            MappingEffect::Set { target, .. } => last_set.get(target) == Some(&index),
            MappingEffect::Revoke { target, .. } => {
                !granted.contains(target) && !last_set.contains_key(target)
            }
        })
        .collect();

    effects
        .into_iter()
        .zip(keep)
        .filter_map(|(effect, keep)| keep.then_some(effect))
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone, Utc};
    use serde_json::{Map, json};

    use super::*;
    use crate::identity_provider::entities::IdentityProviderId;
    use crate::identity_provider::mapper::claims::{
        ClaimCondition, ClaimMatch, ClaimPath, Conditions,
    };
    use crate::identity_provider::mapper::config::UserProperty;
    use ferriskey_domain::realm::RealmId;

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + seconds, 0)
            .single()
            .expect("valid timestamp")
    }

    fn path(raw: &str) -> ClaimPath {
        ClaimPath::try_from(raw).expect("valid path")
    }

    fn contains(claim: &str, value: &str) -> Conditions {
        Conditions::try_from(vec![ClaimCondition {
            claim: path(claim),
            matches: ClaimMatch::Contains(value.to_string()),
        }])
        .expect("non-empty")
    }

    fn mapper(
        n: u128,
        sync_mode: IdpMapperSyncMode,
        config: IdpMapperConfig,
    ) -> IdentityProviderMapper {
        IdentityProviderMapper {
            id: Uuid::from_u128(n),
            identity_provider_id: IdentityProviderId::new(Uuid::from_u128(1000)),
            realm_id: RealmId::new(Uuid::from_u128(2000)),
            name: format!("m{n}"),
            sync_mode,
            config,
            created_at: at(n as i64),
            updated_at: at(n as i64),
        }
    }

    fn admin() -> Uuid {
        Uuid::from_u128(500)
    }

    fn admin_mapper(n: u128, mode: IdpMapperSyncMode) -> IdentityProviderMapper {
        mapper(
            n,
            mode,
            IdpMapperConfig::ClaimToRole {
                conditions: contains("groups", "data-admins"),
                role_id: admin(),
            },
        )
    }

    fn claims(value: serde_json::Value) -> UpstreamClaims {
        match value {
            serde_json::Value::Object(map) => UpstreamClaims::new(map),
            _ => UpstreamClaims::new(Map::new()),
        }
    }

    fn grant(mapper_id: u128) -> MappingEffect {
        MappingEffect::Grant {
            mapper_id: Uuid::from_u128(mapper_id),
            target: MapperTarget::Role(admin()),
        }
    }

    fn revoke(mapper_id: u128) -> MappingEffect {
        MappingEffect::Revoke {
            mapper_id: Uuid::from_u128(mapper_id),
            target: MapperTarget::Role(admin()),
        }
    }

    fn owned_admin(mapper_id: u128) -> MapperGrant {
        MapperGrant {
            mapper_id: Uuid::from_u128(mapper_id),
            target: MapperTarget::Role(admin()),
        }
    }

    #[test]
    fn spec_1_claim_to_role_at_first_contact() {
        let plan = plan_mappers(
            &[admin_mapper(1, IdpMapperSyncMode::Import)],
            &claims(json!({"groups": ["a", "data-admins"]})),
            FirstContact::Yes,
            &[],
        );
        assert_eq!(plan.effects, vec![grant(1)]);
    }

    #[test]
    fn spec_2_force_revokes_its_own_grant() {
        let plan = plan_mappers(
            &[admin_mapper(1, IdpMapperSyncMode::Force)],
            &claims(json!({"groups": ["a"]})),
            FirstContact::No,
            &[owned_admin(1)],
        );
        assert_eq!(plan.effects, vec![revoke(1)]);
    }

    #[test]
    fn force_mapper_with_a_new_target_revokes_the_previous_one() {
        let editor = Uuid::from_u128(501);
        let retargeted = mapper(
            1,
            IdpMapperSyncMode::Force,
            IdpMapperConfig::ClaimToRole {
                conditions: contains("groups", "data-admins"),
                role_id: editor,
            },
        );
        let plan = plan_mappers(
            &[retargeted],
            &claims(json!({"groups": ["data-admins"]})),
            FirstContact::No,
            &[owned_admin(1)],
        );
        assert_eq!(
            plan.effects,
            vec![
                MappingEffect::Grant {
                    mapper_id: Uuid::from_u128(1),
                    target: MapperTarget::Role(editor),
                },
                revoke(1),
            ]
        );
    }

    #[test]
    fn import_mapper_with_a_new_target_keeps_the_previous_one() {
        let retargeted = mapper(
            1,
            IdpMapperSyncMode::Import,
            IdpMapperConfig::HardcodedRole {
                role_id: Uuid::from_u128(501),
            },
        );
        let plan = plan_mappers(
            &[retargeted],
            &claims(json!({})),
            FirstContact::No,
            &[owned_admin(1)],
        );
        assert!(plan.effects.is_empty());
    }

    #[test]
    fn an_updated_import_mapper_revokes_nothing() {
        let updated = admin_mapper(1, IdpMapperSyncMode::Import);
        assert_eq!(targets_kept_on_update(&updated, &[]), None);
    }

    #[test]
    fn an_updated_force_mapper_keeps_its_target_and_those_of_its_siblings() {
        let editor = Uuid::from_u128(501);
        let updated = mapper(
            1,
            IdpMapperSyncMode::Force,
            IdpMapperConfig::HardcodedRole { role_id: editor },
        );
        let stale_self = admin_mapper(1, IdpMapperSyncMode::Force);
        let sibling = admin_mapper(2, IdpMapperSyncMode::Import);
        let same_target = mapper(
            3,
            IdpMapperSyncMode::Force,
            IdpMapperConfig::HardcodedRole { role_id: editor },
        );

        assert_eq!(
            targets_kept_on_update(&updated, &[stale_self, sibling, same_target]),
            Some(vec![
                MapperTarget::Role(editor),
                MapperTarget::Role(admin())
            ])
        );
    }

    #[test]
    fn an_updated_force_property_mapper_keeps_only_its_siblings_targets() {
        let updated = property_mapper(1, "given_name", UserProperty::FirstName);
        assert_eq!(targets_kept_on_update(&updated, &[]), Some(Vec::new()));
    }

    #[test]
    fn spec_3_force_keeps_a_manual_grant() {
        let plan = plan_mappers(
            &[admin_mapper(1, IdpMapperSyncMode::Force)],
            &claims(json!({"groups": ["a"]})),
            FirstContact::Yes,
            &[],
        );
        assert!(plan.is_empty(), "{plan:?}");
    }

    #[test]
    fn spec_4_import_runs_once() {
        let matching = claims(json!({"groups": ["data-admins"]}));
        let mappers = [admin_mapper(1, IdpMapperSyncMode::Import)];
        assert!(plan_mappers(&mappers, &matching, FirstContact::No, &[]).is_empty());
        assert_eq!(
            plan_mappers(&mappers, &matching, FirstContact::Yes, &[]).effects,
            vec![grant(1)]
        );
    }

    #[test]
    fn import_never_revokes() {
        let plan = plan_mappers(
            &[admin_mapper(1, IdpMapperSyncMode::Import)],
            &claims(json!({"groups": []})),
            FirstContact::Yes,
            &[owned_admin(1)],
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn spec_7_nested_and_escaped_paths_both_match() {
        let nested = mapper(
            1,
            IdpMapperSyncMode::Import,
            IdpMapperConfig::ClaimToRole {
                conditions: contains("realm_access.roles", "r1"),
                role_id: Uuid::from_u128(11),
            },
        );
        let escaped = mapper(
            2,
            IdpMapperSyncMode::Import,
            IdpMapperConfig::ClaimToRole {
                conditions: contains(r"http://schemas\.example\.com/role", "r2"),
                role_id: Uuid::from_u128(12),
            },
        );
        let plan = plan_mappers(
            &[nested, escaped],
            &claims(json!({
                "realm_access": {"roles": ["r1"]},
                "http://schemas.example.com/role": ["r2"]
            })),
            FirstContact::Yes,
            &[],
        );
        assert_eq!(plan.effects.len(), 2);
    }

    fn group_mapper(mode: IdpMapperSyncMode) -> IdentityProviderMapper {
        mapper(
            1,
            mode,
            IdpMapperConfig::ClaimToGroup {
                conditions: contains("groups", "g"),
                organization_id: Uuid::from_u128(30),
                group_id: Uuid::from_u128(31),
            },
        )
    }

    fn group_target() -> MapperTarget {
        MapperTarget::Group {
            organization_id: Uuid::from_u128(30),
            group_id: Uuid::from_u128(31),
        }
    }

    #[test]
    fn spec_9_force_leaves_the_group_only() {
        let plan = plan_mappers(
            &[group_mapper(IdpMapperSyncMode::Force)],
            &claims(json!({"groups": []})),
            FirstContact::No,
            &[MapperGrant {
                mapper_id: Uuid::from_u128(1),
                target: group_target(),
            }],
        );
        assert_eq!(
            plan.effects,
            vec![MappingEffect::Revoke {
                mapper_id: Uuid::from_u128(1),
                target: group_target()
            }]
        );
        let granted = plan_mappers(
            &[group_mapper(IdpMapperSyncMode::Force)],
            &claims(json!({"groups": ["g"]})),
            FirstContact::No,
            &[],
        );
        assert_eq!(
            granted.effects,
            vec![MappingEffect::Grant {
                mapper_id: Uuid::from_u128(1),
                target: group_target()
            }]
        );
    }

    fn property_mapper(n: u128, claim: &str, property: UserProperty) -> IdentityProviderMapper {
        mapper(
            n,
            IdpMapperSyncMode::Force,
            IdpMapperConfig::ClaimToProperty {
                claim: path(claim),
                property,
            },
        )
    }

    #[test]
    fn spec_10_property_set_follows_the_claim_and_never_revokes() {
        let mappers = [property_mapper(1, "given_name", UserProperty::FirstName)];
        let first = plan_mappers(
            &mappers,
            &claims(json!({"given_name": "Ada"})),
            FirstContact::No,
            &[],
        );
        let second = plan_mappers(
            &mappers,
            &claims(json!({"given_name": "Grace"})),
            FirstContact::No,
            &[],
        );
        let set = |value: &str| MappingEffect::Set {
            mapper_id: Uuid::from_u128(1),
            target: MapperTarget::Property(UserProperty::FirstName),
            value: value.to_string(),
        };
        assert_eq!(first.effects, vec![set("Ada")]);
        assert_eq!(second.effects, vec![set("Grace")]);
        assert!(plan_mappers(&mappers, &claims(json!({})), FirstContact::No, &[]).is_empty());
    }

    fn attribute_mapper(n: u128, claim: &str, attribute: &str) -> IdentityProviderMapper {
        mapper(
            n,
            IdpMapperSyncMode::Force,
            IdpMapperConfig::ClaimToAttribute {
                claim: path(claim),
                attribute: attribute.to_string(),
            },
        )
    }

    #[test]
    fn attribute_values_are_converted_to_text() {
        let mappers = [
            attribute_mapper(1, "s", "a_s"),
            attribute_mapper(2, "n", "a_n"),
            attribute_mapper(3, "b", "a_b"),
            attribute_mapper(4, "l", "a_l"),
            attribute_mapper(5, "o", "a_o"),
        ];
        let plan = plan_mappers(
            &mappers,
            &claims(json!({"s": "x", "n": 3, "b": true, "l": ["a", 1], "o": {"k": 1}})),
            FirstContact::No,
            &[],
        );
        let values: Vec<&str> = plan
            .effects
            .iter()
            .filter_map(|effect| match effect {
                MappingEffect::Set { value, .. } => Some(value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(values, ["x", "3", "true", r#"["a",1]"#, r#"{"k":1}"#]);
    }

    #[test]
    fn force_attribute_with_missing_claim_revokes_only_when_owned() {
        let mappers = [attribute_mapper(1, "department", "department")];
        let owned = [MapperGrant {
            mapper_id: Uuid::from_u128(1),
            target: MapperTarget::Attribute("department".to_string()),
        }];
        let revoked = plan_mappers(&mappers, &claims(json!({})), FirstContact::No, &owned);
        assert_eq!(
            revoked.effects,
            vec![MappingEffect::Revoke {
                mapper_id: Uuid::from_u128(1),
                target: MapperTarget::Attribute("department".to_string())
            }]
        );
        assert!(plan_mappers(&mappers, &claims(json!({})), FirstContact::No, &[]).is_empty());
    }

    #[test]
    fn last_write_wins_per_attribute_in_created_order() {
        let late = attribute_mapper(2, "b", "dept");
        let early = attribute_mapper(1, "a", "dept");
        let plan = plan_mappers(
            &[late, early],
            &claims(json!({"a": "first", "b": "second"})),
            FirstContact::No,
            &[],
        );
        assert_eq!(
            plan.effects,
            vec![MappingEffect::Set {
                mapper_id: Uuid::from_u128(2),
                target: MapperTarget::Attribute("dept".to_string()),
                value: "second".to_string()
            }]
        );
    }

    #[test]
    fn a_target_granted_by_one_mapper_is_not_revoked_by_another() {
        let matching = admin_mapper(1, IdpMapperSyncMode::Force);
        let stale = mapper(
            2,
            IdpMapperSyncMode::Force,
            IdpMapperConfig::ClaimToRole {
                conditions: contains("other", "zzz"),
                role_id: admin(),
            },
        );
        let plan = plan_mappers(
            &[matching, stale],
            &claims(json!({"groups": ["data-admins"], "other": []})),
            FirstContact::No,
            &[owned_admin(2)],
        );
        assert_eq!(plan.effects, vec![grant(1)]);
    }

    #[test]
    fn hardcoded_role_always_matches() {
        let hardcoded = mapper(
            1,
            IdpMapperSyncMode::Import,
            IdpMapperConfig::HardcodedRole { role_id: admin() },
        );
        let plan = plan_mappers(&[hardcoded], &claims(json!({})), FirstContact::Yes, &[]);
        assert_eq!(plan.effects, vec![grant(1)]);
    }

    #[test]
    fn missing_claim_condition_is_false() {
        let plan = plan_mappers(
            &[admin_mapper(1, IdpMapperSyncMode::Import)],
            &claims(json!({})),
            FirstContact::Yes,
            &[],
        );
        assert!(plan.is_empty());
    }

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, bound: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % bound
        }
    }

    fn random_mapper(rng: &mut Lcg, n: u128) -> IdentityProviderMapper {
        let mode = if rng.next(2) == 0 {
            IdpMapperSyncMode::Import
        } else {
            IdpMapperSyncMode::Force
        };
        let role = Uuid::from_u128(100 + u128::from(rng.next(2)));
        let config = match rng.next(5) {
            0 => IdpMapperConfig::ClaimToRole {
                conditions: contains("groups", "x"),
                role_id: role,
            },
            1 => IdpMapperConfig::HardcodedRole { role_id: role },
            2 => IdpMapperConfig::ClaimToGroup {
                conditions: contains("groups", "x"),
                organization_id: Uuid::from_u128(30),
                group_id: Uuid::from_u128(31 + u128::from(rng.next(2))),
            },
            3 => IdpMapperConfig::ClaimToAttribute {
                claim: path("dept"),
                attribute: format!("attr{}", rng.next(2)),
            },
            _ => IdpMapperConfig::ClaimToProperty {
                claim: path("name"),
                property: UserProperty::FirstName,
            },
        };
        mapper(n, mode, config)
    }

    fn possible_targets(mapper: &IdentityProviderMapper) -> Vec<MapperTarget> {
        match &mapper.config {
            IdpMapperConfig::ClaimToRole { role_id, .. }
            | IdpMapperConfig::HardcodedRole { role_id } => vec![MapperTarget::Role(*role_id)],
            IdpMapperConfig::ClaimToGroup {
                organization_id,
                group_id,
                ..
            } => vec![MapperTarget::Group {
                organization_id: *organization_id,
                group_id: *group_id,
            }],
            IdpMapperConfig::ClaimToAttribute { attribute, .. } => {
                vec![MapperTarget::Attribute(attribute.clone())]
            }
            IdpMapperConfig::ClaimToProperty { property, .. } => {
                vec![MapperTarget::Property(*property)]
            }
        }
    }

    #[test]
    fn revoke_is_only_emitted_for_an_owned_target_of_a_force_mapper() {
        let mut rng = Lcg(0x5eed);
        for case in 0..5000u32 {
            let count = 1 + rng.next(5) as u128;
            let mappers: Vec<_> = (1..=count).map(|n| random_mapper(&mut rng, n)).collect();
            let mut owned = Vec::new();
            for mapper in &mappers {
                for target in possible_targets(mapper) {
                    if rng.next(2) == 0 {
                        owned.push(MapperGrant {
                            mapper_id: mapper.id,
                            target,
                        });
                    }
                }
            }
            let mut upstream = Map::new();
            if rng.next(2) == 0 {
                upstream.insert("groups".to_string(), json!(["x"]));
            }
            if rng.next(2) == 0 {
                upstream.insert("dept".to_string(), json!("d"));
            }
            if rng.next(2) == 0 {
                upstream.insert("name".to_string(), json!("n"));
            }
            let contact = if rng.next(2) == 0 {
                FirstContact::Yes
            } else {
                FirstContact::No
            };

            let plan = plan_mappers(&mappers, &UpstreamClaims::new(upstream), contact, &owned);

            for effect in &plan.effects {
                let source = mappers
                    .iter()
                    .find(|mapper| mapper.id == effect.mapper_id())
                    .expect("effect comes from a known mapper");
                if matches!(source.sync_mode, IdpMapperSyncMode::Import) {
                    assert_eq!(contact, FirstContact::Yes, "case {case}: {effect:?}");
                }
                if let MappingEffect::Revoke { mapper_id, target } = effect {
                    assert_eq!(source.sync_mode, IdpMapperSyncMode::Force, "case {case}");
                    assert!(
                        owned.contains(&MapperGrant {
                            mapper_id: *mapper_id,
                            target: target.clone()
                        }),
                        "case {case}: revoke of a target the mapper does not own: {effect:?}"
                    );
                    assert!(!matches!(target, MapperTarget::Property(_)));
                    assert!(
                        !plan.effects.iter().any(|other| matches!(
                            other,
                            MappingEffect::Grant { target: t, .. } | MappingEffect::Set { target: t, .. } if t == target
                        )),
                        "case {case}: revoked and written in one plan"
                    );
                }
            }
        }
    }
}
