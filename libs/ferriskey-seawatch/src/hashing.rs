//! Tamper-evident hash chaining for SeaWatch audit events.
//!
//! # Preimage format
//!
//! ```text
//! {id}|{realm_id}|{actor_id}|{actor_type}|{event_type}|{status}|
//! {target_type}|{target_id}|{resource}|{timestamp}|{trace_id}|
//! {ip_address}|{user_agent}|{details}[|{client_id}]
//! ```
//!
//! Fields use their `Display` representation. Optional fields that are `None`
//! are encoded as the literal string `NONE`. The `details` JSON value is
//! serialised with [`serde_json::to_string`] (compact) after sorting object
//! keys recursively, so the hash does not depend on key order (`serde_json`'s
//! `preserve_order` feature, or JSONB reordering keys on read).
//!
//! When `client_id` is `Some`, `|{client_id}` is appended after `{details}`.
//! Omitting the suffix when `client_id` is `None` keeps hashes of existing
//! pre-migration rows identical while remaining unambiguous because neither
//! `NONE` nor compact JSON can end with `|{uuid}`.
//!
//! The 32-byte `prev_hash` is appended as raw bytes after the UTF-8 encoded
//! preimage text, with no separator.
//!
//! The genesis event uses `prev_hash = [0u8; 32]`.
//!
//! # Chain scope
//!
//! Chains are per-realm. Events from different realms form independent chains.

use chrono::SubsecRound;
use sha2::{Digest, Sha256};

use super::entities::SecurityEvent;

/// 32 zero bytes used as the genesis `prev_hash`.
pub const GENESIS_PREV_HASH: [u8; 32] = [0u8; 32];

/// Compute `SHA-256(canonical_preimage(event) || prev_hash_bytes)`.
///
/// This is a **pure** function — no I/O, trivially unit-testable.
pub fn compute_event_hash(event: &SecurityEvent, prev_hash: &[u8; 32]) -> [u8; 32] {
    let preimage = canonical_preimage(event);
    let mut hasher = Sha256::new();
    hasher.update(preimage.as_bytes());
    hasher.update(prev_hash);
    hasher.finalize().into()
}

/// Result of a chain verification pass.
#[derive(Debug, PartialEq)]
pub enum VerifyResult {
    /// All events verify correctly.
    Ok,
    /// A hash mismatch was detected at the given 0-based index.
    Tampered { index: usize },
    /// The `prev_hash` link is broken at the given index (deletion / reorder).
    BrokenLink { index: usize },
}

/// Verify a slice of [`SecurityEvent`]s that form a contiguous per-realm chain.
///
/// Events must be ordered by insertion order (ascending). The first event's
/// `prev_hash` must be [`GENESIS_PREV_HASH`] or the caller-supplied `expected_genesis`.
///
/// Returns [`VerifyResult::Ok`] when all hashes are consistent.
pub fn verify_chain(events: &[SecurityEvent]) -> VerifyResult {
    verify_chain_from(events, &GENESIS_PREV_HASH)
}

/// Like [`verify_chain`] but allows supplying a custom genesis hash (useful for
/// verifying sub-chains that start after a known anchor).
pub fn verify_chain_from(events: &[SecurityEvent], genesis: &[u8; 32]) -> VerifyResult {
    ChainVerifier::from_anchor(*genesis).verify(events)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainVerifier {
    expected_prev: [u8; 32],
    verified: usize,
}

impl Default for ChainVerifier {
    fn default() -> Self {
        Self::from_anchor(GENESIS_PREV_HASH)
    }
}

impl ChainVerifier {
    pub fn from_anchor(prev_hash: [u8; 32]) -> Self {
        Self {
            expected_prev: prev_hash,
            verified: 0,
        }
    }

    pub fn verify(&mut self, events: &[SecurityEvent]) -> VerifyResult {
        for event in events {
            let index = self.verified;
            let (Some(stored_prev), Some(stored_hash)) = (event.prev_hash, event.event_hash) else {
                return VerifyResult::Tampered { index };
            };

            if stored_prev != self.expected_prev {
                return VerifyResult::BrokenLink { index };
            }

            if compute_event_hash(event, &stored_prev) != stored_hash {
                return VerifyResult::Tampered { index };
            }

            self.expected_prev = stored_hash;
            self.verified += 1;
        }

        VerifyResult::Ok
    }
}

/// Export a chain as JSONL (one JSON object per line).
///
/// Each line includes all event fields plus `event_hash` and `prev_hash` as
/// lowercase hex strings. This provides a minimal WORM-style append-only export.
pub fn export_chain_jsonl(events: &[SecurityEvent]) -> String {
    use serde_json::json;

    let lines: Vec<String> = events
        .iter()
        .map(|e| {
            let id: uuid::Uuid = e.id.0;
            let realm_id: uuid::Uuid = e.realm_id.into();
            let obj = json!({
                "id": id,
                "realm_id": realm_id,
                "actor_id": e.actor_id,
                "actor_type": e.actor_type.as_ref().map(|t| t.to_string()),
                "event_type": e.event_type.to_string(),
                "status": e.status.to_string(),
                "target_type": e.target_type,
                "target_id": e.target_id,
                "client_id": e.client_id,
                "resource": e.resource,
                "timestamp": e.timestamp.to_rfc3339(),
                "trace_id": e.trace_id,
                "ip_address": e.ip_address,
                "user_agent": e.user_agent,
                "details": e.details,
                "prev_hash": e.prev_hash.map(hex::encode),
                "event_hash": e.event_hash.map(hex::encode),
            });
            serde_json::to_string(&obj).unwrap_or_default()
        })
        .collect();
    lines.join("\n")
}

pub fn canonical_preimage(event: &SecurityEvent) -> String {
    let id: uuid::Uuid = event.id.0;
    let id = id.to_string();
    let realm_uuid: uuid::Uuid = event.realm_id.into();
    let realm_id = realm_uuid.to_string();
    let actor_id = opt_str(event.actor_id.map(|u| u.to_string()));
    let actor_type = opt_str(event.actor_type.as_ref().map(|t| t.to_string()));
    let event_type = event.event_type.to_string();
    let status = event.status.to_string();
    let target_type = opt_str(event.target_type.clone());
    let target_id = opt_str(event.target_id.map(|u| u.to_string()));
    let resource = opt_str(event.resource.clone());
    let timestamp = event
        .timestamp
        .trunc_subsecs(6)
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let trace_id = opt_str(event.trace_id.clone());
    let ip_address = opt_str(event.ip_address.clone());
    let user_agent = opt_str(event.user_agent.clone());
    let details = opt_str(
        event
            .details
            .as_ref()
            .and_then(|v| serde_json::to_string(&with_sorted_keys(v)).ok()),
    );

    let mut preimage = format!(
        "{id}|{realm_id}|{actor_id}|{actor_type}|{event_type}|{status}|\
         {target_type}|{target_id}|{resource}|{timestamp}|{trace_id}|\
         {ip_address}|{user_agent}|{details}"
    );
    if let Some(client_id) = event.client_id {
        preimage.push('|');
        preimage.push_str(&client_id.to_string());
    }
    preimage
}

fn with_sorted_keys(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;

    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), with_sorted_keys(&map[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(with_sorted_keys).collect()),
        other => other.clone(),
    }
}

fn opt_str(v: Option<String>) -> String {
    v.unwrap_or_else(|| "NONE".to_string())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use uuid::Uuid;

    use crate::entities::{EventStatus, SecurityEvent, SecurityEventId, SecurityEventType};
    use ferriskey_domain::realm::RealmId;

    use super::*;

    fn make_event(realm_id: RealmId) -> SecurityEvent {
        SecurityEvent {
            id: SecurityEventId::new(),
            realm_id,
            actor_id: Some(Uuid::new_v4()),
            actor_type: None,
            event_type: SecurityEventType::LoginSuccess,
            status: EventStatus::Success,
            target_type: None,
            target_id: None,
            client_id: None,
            resource: None,
            timestamp: Utc::now(),
            trace_id: None,
            ip_address: None,
            user_agent: None,
            details: None,
            event_hash: None,
            prev_hash: None,
        }
    }

    fn chain_events(count: usize) -> Vec<SecurityEvent> {
        let realm_id = RealmId::new(Uuid::new_v4());
        let mut prev = GENESIS_PREV_HASH;
        let mut events = Vec::with_capacity(count);
        for _ in 0..count {
            let mut e = make_event(realm_id);
            let hash = compute_event_hash(&e, &prev);
            e.prev_hash = Some(prev);
            e.event_hash = Some(hash);
            prev = hash;
            events.push(e);
        }
        events
    }

    #[test]
    fn chain_of_n_events_verifies_ok() {
        let events = chain_events(5);
        assert_eq!(verify_chain(&events), VerifyResult::Ok);
    }

    #[test]
    fn empty_chain_verifies_ok() {
        assert_eq!(verify_chain(&[]), VerifyResult::Ok);
    }

    #[test]
    fn single_genesis_event_verifies_ok() {
        let events = chain_events(1);
        assert_eq!(verify_chain(&events), VerifyResult::Ok);
    }

    #[test]
    fn genesis_hash_is_deterministic() {
        let realm_id = RealmId::new(Uuid::new_v4());
        let mut e = make_event(realm_id);
        // Fix timestamp so the preimage is stable across calls.
        e.timestamp = chrono::DateTime::from_timestamp_nanos(1_000_000_000);
        let h1 = compute_event_hash(&e, &GENESIS_PREV_HASH);
        let h2 = compute_event_hash(&e, &GENESIS_PREV_HASH);
        assert_eq!(h1, h2);
    }

    #[test]
    fn mutating_event_field_breaks_chain_at_that_index() {
        let mut events = chain_events(4);
        // Tamper: change the event_type on index 1 without recomputing hashes.
        events[1].event_type = SecurityEventType::LoginFailure;
        assert_eq!(verify_chain(&events), VerifyResult::Tampered { index: 1 });
    }

    #[test]
    fn removing_event_breaks_link() {
        let mut events = chain_events(4);
        // Remove event at index 1; event[1] (old index 2) now has a prev_hash
        // pointing to old event[1] which is gone.
        events.remove(1);
        assert_eq!(verify_chain(&events), VerifyResult::BrokenLink { index: 1 });
    }

    #[test]
    fn reordering_events_breaks_chain() {
        let mut events = chain_events(3);
        events.swap(0, 1);
        // Event[0] (originally index 1) has prev_hash = event[0]'s hash, but
        // expected genesis prev is [0u8;32].
        assert!(verify_chain(&events) != VerifyResult::Ok);
    }

    #[test]
    fn missing_event_hash_is_detected_as_tamper() {
        let mut events = chain_events(3);
        events[1].event_hash = None;
        assert_eq!(verify_chain(&events), VerifyResult::Tampered { index: 1 });
    }

    #[test]
    fn a_chain_fed_in_pages_verifies_ok() {
        let events = chain_events(5);
        let mut verifier = ChainVerifier::default();
        for page in events.chunks(2) {
            assert_eq!(verifier.verify(page), VerifyResult::Ok);
        }
    }

    #[test]
    fn a_tampered_event_is_reported_at_its_global_index() {
        let mut events = chain_events(5);
        events[3].event_type = SecurityEventType::LoginFailure;
        let mut verifier = ChainVerifier::default();
        let results: Vec<_> = events.chunks(2).map(|p| verifier.verify(p)).collect();
        assert_eq!(results[0], VerifyResult::Ok);
        assert_eq!(results[1], VerifyResult::Tampered { index: 3 });
    }

    #[test]
    fn an_event_removed_at_a_page_boundary_breaks_the_link_at_its_global_index() {
        let mut events = chain_events(6);
        events.remove(2);
        let mut verifier = ChainVerifier::default();
        let results: Vec<_> = events.chunks(2).map(|p| verifier.verify(p)).collect();
        assert_eq!(results[0], VerifyResult::Ok);
        assert_eq!(results[1], VerifyResult::BrokenLink { index: 2 });
    }

    #[test]
    fn an_anchored_verifier_continues_from_the_given_hash() {
        let events = chain_events(4);
        let anchor = events[1].event_hash.unwrap();
        let mut verifier = ChainVerifier::from_anchor(anchor);
        assert_eq!(verifier.verify(&events[2..]), VerifyResult::Ok);
    }

    #[test]
    fn export_jsonl_produces_one_line_per_event() {
        let events = chain_events(3);
        let output = export_chain_jsonl(&events);
        assert_eq!(output.lines().count(), 3);
        // Each line must be valid JSON containing event_hash.
        for line in output.lines() {
            let v: serde_json::Value = serde_json::from_str(line).expect("valid JSON");
            assert!(v.get("event_hash").is_some());
            assert!(v.get("prev_hash").is_some());
        }
    }

    #[test]
    fn the_timestamp_is_hashed_at_the_precision_postgres_keeps() {
        use chrono::Timelike;

        let realm_id = RealmId::new(Uuid::new_v4());
        let mut written = make_event(realm_id);
        written.timestamp = written.timestamp.with_nanosecond(123_456_789).unwrap();
        let mut read_back = written.clone();
        read_back.timestamp = written.timestamp.with_nanosecond(123_456_000).unwrap();

        assert_eq!(
            compute_event_hash(&written, &GENESIS_PREV_HASH),
            compute_event_hash(&read_back, &GENESIS_PREV_HASH)
        );
    }

    #[test]
    fn details_hash_the_same_whatever_their_key_order() {
        let realm_id = RealmId::new(Uuid::new_v4());
        let mut written = make_event(realm_id);
        written.details = serde_json::from_str(r#"{"b":1,"a":{"d":1,"c":2}}"#).ok();
        let mut read_back = written.clone();
        read_back.details = serde_json::from_str(r#"{"a":{"c":2,"d":1},"b":1}"#).ok();

        assert!(canonical_preimage(&written).ends_with(r#"|{"a":{"c":2,"d":1},"b":1}"#));
        assert_eq!(
            compute_event_hash(&written, &GENESIS_PREV_HASH),
            compute_event_hash(&read_back, &GENESIS_PREV_HASH)
        );
    }

    #[test]
    fn mutating_client_id_breaks_chain_verification() {
        let client_a = Uuid::new_v4();
        let client_b = Uuid::new_v4();

        // Adding a client_id to an event hashed without one is detected as tamper.
        let mut events = chain_events(2);
        events[1].client_id = Some(client_a);
        assert_eq!(verify_chain(&events), VerifyResult::Tampered { index: 1 });

        // Chain with client_id set verifies ok, and clearing or changing it is detected.
        let realm_id = RealmId::new(Uuid::new_v4());
        let mut e = make_event(realm_id).with_client(client_a);
        let hash = compute_event_hash(&e, &GENESIS_PREV_HASH);
        e.prev_hash = Some(GENESIS_PREV_HASH);
        e.event_hash = Some(hash);
        assert_eq!(verify_chain(std::slice::from_ref(&e)), VerifyResult::Ok);

        let mut cleared = e.clone();
        cleared.client_id = None;
        assert_eq!(
            verify_chain(std::slice::from_ref(&cleared)),
            VerifyResult::Tampered { index: 0 }
        );

        let mut swapped = e.clone();
        swapped.client_id = Some(client_b);
        assert_eq!(
            verify_chain(std::slice::from_ref(&swapped)),
            VerifyResult::Tampered { index: 0 }
        );

        let exported = export_chain_jsonl(std::slice::from_ref(&e));
        let v: serde_json::Value = serde_json::from_str(&exported).expect("valid JSON");
        assert_eq!(v["client_id"].as_str(), Some(client_a.to_string().as_str()));
    }
}
