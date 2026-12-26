use thiserror::Error;

const SHORT_NAMES: [(&str, &str); 15] = [
    ("CN", "2.5.4.3"),
    ("SN", "2.5.4.4"),
    ("SERIALNUMBER", "2.5.4.5"),
    ("C", "2.5.4.6"),
    ("L", "2.5.4.7"),
    ("ST", "2.5.4.8"),
    ("STREET", "2.5.4.9"),
    ("O", "2.5.4.10"),
    ("OU", "2.5.4.11"),
    ("T", "2.5.4.12"),
    ("GN", "2.5.4.42"),
    ("DC", "0.9.2342.19200300.100.1.25"),
    ("UID", "0.9.2342.19200300.100.1.1"),
    ("EMAILADDRESS", EMAIL_ADDRESS),
    ("E", EMAIL_ADDRESS),
];
const EMAIL_ADDRESS: &str = "1.2.840.113549.1.9.1";

const OID_PREFIX: &str = "OID.";
const ESCAPED_ANYWHERE: [char; 8] = [',', '+', '"', '\\', '<', '>', ';', '='];
const ESCAPE: char = '\\';
const QUOTE: char = '"';
const HEXADECIMAL_VALUE: char = '#';

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttributeValue {
    Text(String),
    Encoded(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeTypeAndValue {
    oid: String,
    value: AttributeValue,
}

impl AttributeTypeAndValue {
    pub fn new(oid: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            oid: oid.into(),
            value: AttributeValue::Text(value.into()),
        }
    }

    pub fn encoded(oid: impl Into<String>, der: impl Into<Vec<u8>>) -> Self {
        Self {
            oid: oid.into(),
            value: AttributeValue::Encoded(der.into()),
        }
    }

    fn written(&self) -> String {
        match &self.value {
            AttributeValue::Text(text) => escaped(text),
            AttributeValue::Encoded(der) => {
                der.iter()
                    .fold(String::from(HEXADECIMAL_VALUE), |mut written, byte| {
                        written.push_str(&format!("{byte:02X}"));
                        written
                    })
            }
        }
    }

    fn compared(&self) -> Option<(&str, String)> {
        match &self.value {
            AttributeValue::Text(text) => Some((self.oid.as_str(), comparable(&self.oid, text))),
            AttributeValue::Encoded(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DistinguishedName {
    relative_names: Vec<Vec<AttributeTypeAndValue>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InvalidDistinguishedName {
    #[error("a distinguished name has at least one attribute")]
    Empty,
    #[error("`{0}` is not a known attribute type or a dotted object identifier")]
    UnknownAttributeType(String),
    #[error("an attribute is written type=value")]
    MissingValue,
    #[error("a backslash is followed by a special character or two hexadecimal digits")]
    BadEscape,
    #[error("hexadecimal attribute values are not supported")]
    HexadecimalValue,
}

impl DistinguishedName {
    pub fn from_encoding_order(relative_names: Vec<Vec<AttributeTypeAndValue>>) -> Self {
        Self { relative_names }
    }

    pub fn parse_rfc4514(text: &str) -> Result<Self, InvalidDistinguishedName> {
        if text.trim().is_empty() {
            return Err(InvalidDistinguishedName::Empty);
        }

        let mut relative_names = split_unescaped(text, &[',', ';'])
            .into_iter()
            .map(|relative_name| {
                split_unescaped(relative_name, &['+'])
                    .into_iter()
                    .map(parse_attribute)
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        relative_names.reverse();

        Ok(Self { relative_names })
    }

    pub fn to_rfc4514(&self) -> String {
        self.written_with(",")
    }

    pub fn written_with(&self, separator: &str) -> String {
        self.relative_names
            .iter()
            .rev()
            .map(|relative_name| {
                relative_name
                    .iter()
                    .map(|attribute| {
                        format!("{}={}", type_name(&attribute.oid), attribute.written())
                    })
                    .collect::<Vec<_>>()
                    .join("+")
            })
            .collect::<Vec<_>>()
            .join(separator)
    }

    pub fn matches(&self, other: &Self) -> bool {
        self.relative_names.len() == other.relative_names.len()
            && self
                .relative_names
                .iter()
                .zip(&other.relative_names)
                .all(|(ours, theirs)| {
                    comparable_attributes(ours)
                        .zip(comparable_attributes(theirs))
                        .is_some_and(|(ours, theirs)| ours == theirs)
                })
    }
}

/// The named attributes compare without case (RFC 4519), an address as a mailbox
/// does, and a type this module does not know exactly.
fn comparable(oid: &str, text: &str) -> String {
    if oid == EMAIL_ADDRESS {
        return match text.rsplit_once('@') {
            Some((local, domain)) => format!("{local}@{}", domain.to_ascii_lowercase()),
            None => text.to_string(),
        };
    }
    if type_name(oid) == oid {
        return text.to_string();
    }

    let words: Vec<&str> = text.split(' ').filter(|word| !word.is_empty()).collect();
    lowercase(&words.join(" "))
}

/// A character outside ASCII never becomes an ASCII one: the Kelvin sign is not a
/// `k`.
fn lowercase(text: &str) -> String {
    let mut written = String::with_capacity(text.len());
    for character in text.chars() {
        let lower = character.to_lowercase();
        if !character.is_ascii() && lower.clone().any(|lower| lower.is_ascii()) {
            written.push(character);
        } else {
            written.extend(lower);
        }
    }
    written
}

fn comparable_attributes(relative_name: &[AttributeTypeAndValue]) -> Option<Vec<(&str, String)>> {
    let mut attributes = relative_name
        .iter()
        .map(AttributeTypeAndValue::compared)
        .collect::<Option<Vec<_>>>()?;
    attributes.sort();
    Some(attributes)
}

fn split_unescaped<'a>(text: &'a str, separators: &[char]) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    let mut quoted = false;

    for (index, character) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if character == ESCAPE {
            escaped = true;
        } else if character == QUOTE {
            quoted = !quoted;
        } else if !quoted && separators.contains(&character) {
            parts.push(&text[start..index]);
            start = index + character.len_utf8();
        }
    }
    parts.push(&text[start..]);
    parts
}

fn parse_attribute(text: &str) -> Result<AttributeTypeAndValue, InvalidDistinguishedName> {
    let (attribute_type, value) = text
        .split_once('=')
        .ok_or(InvalidDistinguishedName::MissingValue)?;

    Ok(AttributeTypeAndValue::new(
        object_identifier(attribute_type.trim())?,
        unescaped(value)?,
    ))
}

fn object_identifier(attribute_type: &str) -> Result<String, InvalidDistinguishedName> {
    let upper = attribute_type.to_ascii_uppercase();
    let dotted = upper.strip_prefix(OID_PREFIX).unwrap_or(&upper);
    let is_dotted = dotted.contains('.')
        && dotted
            .split('.')
            .all(|arc| !arc.is_empty() && arc.bytes().all(|byte| byte.is_ascii_digit()));

    if is_dotted {
        return Ok(dotted.to_string());
    }

    SHORT_NAMES
        .iter()
        .find(|(name, _)| *name == upper)
        .map(|(_, oid)| (*oid).to_string())
        .ok_or_else(|| InvalidDistinguishedName::UnknownAttributeType(attribute_type.to_string()))
}

fn type_name(oid: &str) -> &str {
    SHORT_NAMES
        .iter()
        .find(|(_, known)| *known == oid)
        .map_or(oid, |(name, _)| name)
}

fn without_outer_spaces(value: &str) -> &str {
    let value = value.trim_start_matches(' ');
    let mut end = value.len();

    while value[..end].ends_with(' ') {
        let escapes = value[..end - 1]
            .chars()
            .rev()
            .take_while(|character| *character == ESCAPE)
            .count();
        if escapes % 2 == 1 {
            break;
        }
        end -= 1;
    }

    &value[..end]
}

fn unescaped(value: &str) -> Result<String, InvalidDistinguishedName> {
    let value = without_outer_spaces(value);

    if value.starts_with(HEXADECIMAL_VALUE) {
        return Err(InvalidDistinguishedName::HexadecimalValue);
    }

    let value = value
        .strip_prefix(QUOTE)
        .and_then(|rest| rest.strip_suffix(QUOTE))
        .unwrap_or(value);

    let mut bytes = Vec::with_capacity(value.len());
    let mut characters = value.chars();

    while let Some(character) = characters.next() {
        if character != ESCAPE {
            bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }

        let first = characters
            .next()
            .ok_or(InvalidDistinguishedName::BadEscape)?;
        if ESCAPED_ANYWHERE.contains(&first) || first == ' ' || first == '#' {
            bytes.push(first as u8);
            continue;
        }

        let second = characters
            .next()
            .ok_or(InvalidDistinguishedName::BadEscape)?;
        let byte = first
            .to_digit(16)
            .zip(second.to_digit(16))
            .and_then(|(high, low)| u8::try_from(high * 16 + low).ok())
            .ok_or(InvalidDistinguishedName::BadEscape)?;
        bytes.push(byte);
    }

    String::from_utf8(bytes).map_err(|_| InvalidDistinguishedName::BadEscape)
}

fn escaped(value: &str) -> String {
    let last = value.chars().count().saturating_sub(1);
    let mut written = String::with_capacity(value.len());

    for (position, character) in value.chars().enumerate() {
        let at_an_edge = (position == 0 && (character == ' ' || character == '#'))
            || (position == last && character == ' ');

        if character == '\0' {
            written.push_str("\\00");
        } else if at_an_edge || ESCAPED_ANYWHERE.contains(&character) {
            written.push(ESCAPE);
            written.push(character);
        } else {
            written.push(character);
        }
    }

    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> DistinguishedName {
        DistinguishedName::parse_rfc4514(text).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    fn billing() -> DistinguishedName {
        DistinguishedName::from_encoding_order(vec![
            vec![AttributeTypeAndValue::new("2.5.4.6", "FR")],
            vec![AttributeTypeAndValue::new("2.5.4.10", "Example")],
            vec![AttributeTypeAndValue::new("2.5.4.3", "billing")],
        ])
    }

    #[test]
    fn a_name_is_written_most_specific_attribute_first() {
        assert_eq!(billing().to_rfc4514(), "CN=billing,O=Example,C=FR");
    }

    #[test]
    fn a_written_name_reads_back_to_the_same_name() {
        assert_eq!(name("CN=billing,O=Example,C=FR"), billing());
        assert_eq!(name(&billing().to_rfc4514()), billing());
    }

    #[test]
    fn spaces_around_separators_and_letter_case_do_not_change_a_name() {
        for written in [
            "CN=billing, O=Example, C=FR",
            "cn=Billing,o=EXAMPLE,c=fr",
            " CN = billing , O = Example , C = FR ",
            "2.5.4.3=billing,2.5.4.10=Example,2.5.4.6=FR",
            "OID.2.5.4.3=billing,O=Example,C=FR",
        ] {
            assert!(name(written).matches(&billing()), "{written}");
        }
    }

    #[test]
    fn inner_spaces_are_compared_once() {
        let certified =
            DistinguishedName::from_encoding_order(vec![vec![AttributeTypeAndValue::new(
                "2.5.4.10",
                "Example  Corp",
            )]]);

        assert!(name("O=Example Corp").matches(&certified));
        assert!(!name("O=ExampleCorp").matches(&certified));
    }

    #[test]
    fn issue_2196_letters_that_only_look_alike_do_not_match() {
        for (registered, certified) in [
            ("CN=k", "CN=\u{212a}"),
            ("CN=i", "CN=\u{130}"),
            ("CN=billing team", "CN=billing\u{a0}team"),
            ("CN=billing team", "CN=billing\u{2003}team"),
        ] {
            assert!(!name(registered).matches(&name(certified)), "{certified}");
        }
        assert!(name("CN=FACTURATION ÉTÉ").matches(&name("CN=facturation été")));
    }

    #[test]
    fn issue_2196_an_address_is_compared_as_a_mailbox() {
        let registered = name("E=bob@example.com,O=Example");

        assert!(registered.matches(&name("emailAddress=bob@EXAMPLE.com,O=example")));
        assert!(!registered.matches(&name("E=Bob@example.com,O=Example")));
        assert!(!registered.matches(&name("E=bob@example.org,O=Example")));
    }

    #[test]
    fn issue_2196_an_attribute_of_another_type_is_compared_exactly() {
        let registered = name("1.2.3.4=Serial 7,O=Example");

        assert!(registered.matches(&name("1.2.3.4=Serial 7,O=EXAMPLE")));
        for other in ["1.2.3.4=serial 7,O=Example", "1.2.3.4=Serial  7,O=Example"] {
            assert!(!registered.matches(&name(other)), "{other}");
        }
    }

    #[test]
    fn spec_2129_3_another_name_does_not_match() {
        for written in [
            "CN=billing-2,O=Example,C=FR",
            "CN=billing,O=Example",
            "CN=billing,O=Example,C=FR,DC=test",
            "C=FR,O=Example,CN=billing",
            "CN=billing,OU=Example,C=FR",
            "CN=billing+OU=pay,O=Example,C=FR",
        ] {
            assert!(!name(written).matches(&billing()), "{written}");
        }
    }

    #[test]
    fn special_characters_are_escaped_when_written_and_restored_when_read() {
        let acme = DistinguishedName::from_encoding_order(vec![
            vec![AttributeTypeAndValue::new("2.5.4.10", "Acme, Inc.")],
            vec![AttributeTypeAndValue::new("2.5.4.3", " a+b=c ")],
        ]);
        let written = acme.to_rfc4514();

        assert_eq!(written, r"CN=\ a\+b\=c\ ,O=Acme\, Inc.");
        assert_eq!(name(&written), acme);
        assert_eq!(name(r"O=Acme\2C Inc."), name(r"O=Acme\, Inc."));
        assert_eq!(name(r#"O="Acme, Inc.""#), name(r"O=Acme\, Inc."));
    }

    #[test]
    fn a_relative_name_with_several_attributes_ignores_their_order() {
        let certified = DistinguishedName::from_encoding_order(vec![vec![
            AttributeTypeAndValue::new("2.5.4.11", "pay"),
            AttributeTypeAndValue::new("2.5.4.3", "billing"),
        ]]);

        assert!(name("CN=billing+OU=pay").matches(&certified));
        assert!(name("OU=pay+CN=billing").matches(&certified));
        assert!(!name("CN=billing").matches(&certified));
    }

    #[test]
    fn an_unknown_type_is_written_as_its_object_identifier() {
        let certified =
            DistinguishedName::from_encoding_order(vec![vec![AttributeTypeAndValue::new(
                "1.3.6.1.4.1.99999.1",
                "x",
            )]]);

        assert_eq!(certified.to_rfc4514(), "1.3.6.1.4.1.99999.1=x");
        assert!(name("1.3.6.1.4.1.99999.1=x").matches(&certified));
    }

    #[test]
    fn a_value_that_could_not_be_read_matches_no_name() {
        let encoded =
            DistinguishedName::from_encoding_order(vec![vec![AttributeTypeAndValue::encoded(
                "2.5.4.3",
                [0x03, 0x02, 0x00, 0x23],
            )]]);
        let literal_hash = DistinguishedName::parse_rfc4514("CN=\\#").expect("name");
        let same_text =
            DistinguishedName::from_encoding_order(vec![vec![AttributeTypeAndValue::new(
                "2.5.4.3",
                "#03020023",
            )]]);

        assert_eq!(encoded.to_rfc4514(), "CN=#03020023");
        assert_eq!(same_text.to_rfc4514(), "CN=\\#03020023");
        assert!(!literal_hash.matches(&encoded));
        assert!(!encoded.matches(&literal_hash));
        assert!(!same_text.matches(&encoded));
        assert!(!encoded.matches(&encoded.clone()));
        assert!(DistinguishedName::parse_rfc4514(&encoded.to_rfc4514()).is_err());
    }

    #[test]
    fn text_that_is_not_a_name_is_refused() {
        let cases = [
            ("", InvalidDistinguishedName::Empty),
            ("  ", InvalidDistinguishedName::Empty),
            ("billing", InvalidDistinguishedName::MissingValue),
            ("CN=billing,", InvalidDistinguishedName::MissingValue),
            (
                "NICKNAME=billing",
                InvalidDistinguishedName::UnknownAttributeType("NICKNAME".to_string()),
            ),
            (r"CN=bil\ling", InvalidDistinguishedName::BadEscape),
            ("CN=billing\\", InvalidDistinguishedName::BadEscape),
            (
                "CN=#0C0762696C6C696E67",
                InvalidDistinguishedName::HexadecimalValue,
            ),
        ];

        for (written, expected) in cases {
            assert_eq!(
                DistinguishedName::parse_rfc4514(written),
                Err(expected),
                "{written:?}"
            );
        }
    }
}
