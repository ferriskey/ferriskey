use uuid::Uuid;

pub(super) const MOST_TARGETED_CHANGES: usize = 64;
const LONGEST_TOKEN_HASH: usize = 96;
const SEPARATOR: char = ';';
const EVERYTHING: &str = "all";
const SUBJECTS: &str = "subjects";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Token(String),
    Session(Uuid),
    UserSessions(Uuid),
    User(Uuid),
    Subjects,
    Everything,
}

impl Change {
    fn encode(&self) -> Option<String> {
        match self {
            Self::Token(hash) if is_announceable(hash) => Some(format!("t:{hash}")),
            Self::Token(_) | Self::Everything => None,
            Self::Session(id) => Some(format!("s:{id}")),
            Self::UserSessions(id) => Some(format!("us:{id}")),
            Self::User(id) => Some(format!("u:{id}")),
            Self::Subjects => Some(SUBJECTS.to_owned()),
        }
    }

    fn decode(text: &str) -> Option<Self> {
        if text == SUBJECTS {
            return Some(Self::Subjects);
        }

        let (kind, value) = text.split_once(':')?;
        match kind {
            "t" if is_announceable(value) => Some(Self::Token(value.to_owned())),
            "s" => value.parse().ok().map(Self::Session),
            "us" => value.parse().ok().map(Self::UserSessions),
            "u" => value.parse().ok().map(Self::User),
            _ => None,
        }
    }
}

fn is_announceable(hash: &str) -> bool {
    !hash.is_empty()
        && hash.len() <= LONGEST_TOKEN_HASH
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub(super) fn encode(changes: &[Change]) -> String {
    if changes.len() > MOST_TARGETED_CHANGES {
        return EVERYTHING.to_owned();
    }

    let encoded: Option<Vec<String>> = changes.iter().map(Change::encode).collect();
    match encoded {
        Some(encoded) if !encoded.is_empty() => encoded.join(&SEPARATOR.to_string()),
        _ => EVERYTHING.to_owned(),
    }
}

pub(super) fn widened(changes: Vec<Change>) -> Vec<Change> {
    if changes.len() > MOST_TARGETED_CHANGES || changes.contains(&Change::Everything) {
        return vec![Change::Everything];
    }

    changes
}

pub(super) fn decode(text: &str) -> Vec<Change> {
    if text.split(SEPARATOR).count() > MOST_TARGETED_CHANGES {
        return vec![Change::Everything];
    }

    let decoded: Option<Vec<Change>> = text.split(SEPARATOR).map(Change::decode).collect();

    match decoded {
        Some(changes) if !changes.is_empty() => changes,
        _ => vec![Change::Everything],
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{Change, MOST_TARGETED_CHANGES, decode, encode};

    #[test]
    fn every_targeted_change_survives_the_wire() {
        let changes = vec![
            Change::Token("4f2a9c_e-1".to_owned()),
            Change::Session(Uuid::new_v4()),
            Change::UserSessions(Uuid::new_v4()),
            Change::User(Uuid::new_v4()),
            Change::Subjects,
        ];

        assert_eq!(decode(&encode(&changes)), changes);
    }

    #[test]
    fn everything_is_announced_as_everything() {
        let changes = [Change::Session(Uuid::new_v4()), Change::Everything];

        assert_eq!(decode(&encode(&changes)), vec![Change::Everything]);
    }

    #[test]
    fn a_token_hash_that_could_break_the_announcement_widens_to_everything() {
        for hash in ["a/b", "a;b", "a|b", "", "a b"] {
            assert_eq!(
                decode(&encode(&[Change::Token(hash.to_owned())])),
                vec![Change::Everything],
                "{hash:?}"
            );
        }
    }

    #[test]
    fn too_many_changes_widen_to_everything() {
        let changes: Vec<_> = (0..=MOST_TARGETED_CHANGES)
            .map(|_| Change::Session(Uuid::new_v4()))
            .collect();

        assert_eq!(decode(&encode(&changes)), vec![Change::Everything]);
    }

    #[test]
    fn spec_2027_11_the_largest_announcement_fits_in_a_notify_payload() {
        const NOTIFY_PAYLOAD_LIMIT: usize = 8000;
        const LONGEST_ORIGIN: usize = 36 + 1 + 63;
        let changes: Vec<_> = (0..MOST_TARGETED_CHANGES)
            .map(|_| Change::Token("f".repeat(super::LONGEST_TOKEN_HASH)))
            .collect();

        let encoded = encode(&changes);

        assert_eq!(decode(&encoded), changes);
        assert!(
            encoded.len() + 1 + LONGEST_ORIGIN < NOTIFY_PAYLOAD_LIMIT,
            "{}",
            encoded.len()
        );
    }

    #[test]
    fn spec_2027_11_a_token_hash_over_the_limit_widens_to_everything() {
        let hash = "f".repeat(super::LONGEST_TOKEN_HASH + 1);

        assert_eq!(
            decode(&encode(&[Change::Token(hash)])),
            vec![Change::Everything]
        );
    }

    #[test]
    fn spec_2027_11_too_many_incoming_changes_widen_to_everything() {
        let text = (0..=MOST_TARGETED_CHANGES)
            .map(|_| format!("s:{}", Uuid::new_v4()))
            .collect::<Vec<_>>()
            .join(";");

        assert_eq!(decode(&text), vec![Change::Everything]);
    }

    #[test]
    fn anything_unreadable_empties_everything() {
        let session = Uuid::new_v4();
        for text in [
            "",
            "all",
            "s:not-a-uuid",
            "x:1",
            &format!("s:{session};later-kind:1"),
        ] {
            assert_eq!(decode(text), vec![Change::Everything], "{text:?}");
        }
    }
}
