use std::fmt;
use std::str::FromStr;

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};

use super::error::IdpMapperError;

const MAX_PATTERN_LEN: usize = 1024;
const REGEX_SIZE_LIMIT: usize = 256 * 1024;
const TOKEN_OWNED_CLAIMS: [&str; 6] = ["sub", "iss", "aud", "exp", "iat", "nonce"];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClaimPath(Vec<String>);

impl ClaimPath {
    pub fn segments(&self) -> &[String] {
        &self.0
    }
}

impl FromStr for ClaimPath {
    type Err = IdpMapperError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('.') => current.push('.'),
                    Some('\\') => current.push('\\'),
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => return Err(IdpMapperError::InvalidClaimPath),
                },
                '.' => {
                    if current.is_empty() {
                        return Err(IdpMapperError::InvalidClaimPath);
                    }
                    segments.push(std::mem::take(&mut current));
                }
                other => current.push(other),
            }
        }
        if current.is_empty() {
            return Err(IdpMapperError::InvalidClaimPath);
        }
        segments.push(current);
        Ok(Self(segments))
    }
}

impl fmt::Display for ClaimPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(".")?;
            }
            for c in segment.chars() {
                match c {
                    '.' => f.write_str("\\.")?,
                    '\\' => f.write_str("\\\\")?,
                    other => write!(f, "{other}")?,
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct BoundedRegex {
    pattern: String,
    compiled: Regex,
}

impl BoundedRegex {
    pub fn new(pattern: &str) -> Result<Self, IdpMapperError> {
        if pattern.is_empty() || pattern.len() > MAX_PATTERN_LEN {
            return Err(IdpMapperError::InvalidRegex);
        }
        let build = |source: &str| {
            RegexBuilder::new(source)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|_| IdpMapperError::InvalidRegex)
        };
        build(pattern)?;
        let compiled = build(&format!(r"\A(?:{pattern})\z"))?;
        Ok(Self {
            pattern: pattern.to_string(),
            compiled,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    pub fn is_match(&self, value: &str) -> bool {
        self.compiled.is_match(value)
    }
}

impl PartialEq for BoundedRegex {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern
    }
}

impl Eq for BoundedRegex {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimMatch {
    Equals(String),
    Contains(String),
    Regex(BoundedRegex),
}

impl ClaimMatch {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Equals(_) => "equals",
            Self::Contains(_) => "contains",
            Self::Regex(_) => "regex",
        }
    }

    pub fn operand(&self) -> &str {
        match self {
            Self::Equals(value) | Self::Contains(value) => value,
            Self::Regex(regex) => regex.as_str(),
        }
    }

    pub fn from_parts(kind: &str, value: &str) -> Result<Self, IdpMapperError> {
        match kind {
            "equals" => Ok(Self::Equals(value.to_string())),
            "contains" => Ok(Self::Contains(value.to_string())),
            "regex" => BoundedRegex::new(value).map(Self::Regex),
            other => Err(IdpMapperError::InvalidConfig(format!(
                "unknown match kind `{other}`"
            ))),
        }
    }

    pub fn matches(&self, claim: &Value) -> bool {
        match self {
            Self::Equals(expected) => scalar_text(claim).is_some_and(|text| text == *expected),
            Self::Contains(expected) => match claim {
                Value::Array(items) => items
                    .iter()
                    .any(|item| scalar_text(item).is_some_and(|text| text == *expected)),
                Value::String(text) => text.contains(expected.as_str()),
                _ => false,
            },
            Self::Regex(regex) => scalar_text(claim).is_some_and(|text| regex.is_match(&text)),
        }
    }
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimCondition {
    pub claim: ClaimPath,
    pub matches: ClaimMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conditions(Vec<ClaimCondition>);

impl Conditions {
    pub fn as_slice(&self) -> &[ClaimCondition] {
        &self.0
    }

    pub fn all_match(&self, claims: &UpstreamClaims) -> bool {
        self.0.iter().all(|condition| {
            claims
                .get(&condition.claim)
                .is_some_and(|value| condition.matches.matches(value))
        })
    }
}

impl TryFrom<Vec<ClaimCondition>> for Conditions {
    type Error = IdpMapperError;

    fn try_from(value: Vec<ClaimCondition>) -> Result<Self, Self::Error> {
        if value.is_empty() {
            Err(IdpMapperError::EmptyConditions)
        } else {
            Ok(Self(value))
        }
    }
}

#[derive(Clone, Default)]
pub struct UpstreamClaims(Map<String, Value>);

impl UpstreamClaims {
    pub fn new(claims: Map<String, Value>) -> Self {
        Self(claims)
    }

    #[must_use]
    pub fn overlaid_with(self, userinfo: Self) -> Self {
        self.overlaid_with_email_verified_claim(userinfo, "email_verified")
    }

    #[must_use]
    pub fn overlaid_with_email_verified_claim(
        mut self,
        userinfo: Self,
        email_verified_claim: &str,
    ) -> Self {
        fn non_empty_email(map: &Map<String, Value>) -> Option<&str> {
            map.get("email")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        }
        let userinfo_email = non_empty_email(&userinfo.0);
        let token_email = non_empty_email(&self.0);

        let same_email = match (token_email, userinfo_email) {
            (_, None) => true,
            (Some(ours), Some(theirs)) => ours.eq_ignore_ascii_case(theirs),
            (None, Some(_)) => false,
        };
        if !same_email {
            if !userinfo.0.contains_key("email_verified") {
                self.0.remove("email_verified");
            }
            if email_verified_claim != "email_verified"
                && !TOKEN_OWNED_CLAIMS.contains(&email_verified_claim)
                && !userinfo.0.contains_key(email_verified_claim)
            {
                self.0.remove(email_verified_claim);
            }
        }
        let userinfo_asserts_email = userinfo_email.is_some();
        for (name, value) in userinfo.0 {
            if TOKEN_OWNED_CLAIMS.contains(&name.as_str()) {
                continue;
            }
            // Do not overwrite a valid token email with a blank/null UserInfo
            // email, and do not attach a UserInfo verification claim to an
            // email that UserInfo did not assert.
            if !userinfo_asserts_email
                && (name == "email" || name == "email_verified" || name == email_verified_claim)
            {
                continue;
            }
            self.0.insert(name, value);
        }
        self
    }

    pub fn get(&self, path: &ClaimPath) -> Option<&Value> {
        let (first, rest) = path.segments().split_first()?;
        let mut current = self.0.get(first)?;
        for segment in rest {
            current = current.as_object()?.get(segment)?;
        }
        Some(current)
    }
}

impl From<Map<String, Value>> for UpstreamClaims {
    fn from(claims: Map<String, Value>) -> Self {
        Self(claims)
    }
}

impl fmt::Debug for UpstreamClaims {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamClaims")
            .field("keys", &self.0.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn path(raw: &str) -> ClaimPath {
        raw.parse::<ClaimPath>().expect("valid path")
    }

    fn claims(value: Value) -> UpstreamClaims {
        match value {
            Value::Object(map) => UpstreamClaims::new(map),
            _ => Map::new().into(),
        }
    }

    #[test]
    fn parses_nested_paths() {
        assert_eq!(
            path("realm_access.roles").segments(),
            ["realm_access", "roles"]
        );
    }

    #[test]
    fn escaped_dot_stays_in_one_segment() {
        let parsed = path(r"http://schemas\.example\.com/role");
        assert_eq!(parsed.segments(), ["http://schemas.example.com/role"]);
    }

    #[test]
    fn rejects_empty_segments_and_dangling_escape() {
        for raw in ["", ".", "a.", ".a", "a..b", "a\\"] {
            assert_eq!(
                raw.parse::<ClaimPath>(),
                Err(IdpMapperError::InvalidClaimPath),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn display_round_trips() {
        for raw in ["a", "a.b.c", r"x\.y.z", r"a\\.b", r"http://s\.e\.com/r"] {
            let parsed = path(raw);
            assert_eq!(path(&parsed.to_string()), parsed, "{raw}");
        }
    }

    #[test]
    fn regex_is_anchored_and_bounded() {
        let regex = BoundedRegex::new("a.c|d").expect("compiles");
        assert!(regex.is_match("abc"));
        assert!(regex.is_match("d"));
        assert!(!regex.is_match("xabc"));
        assert!(!regex.is_match("abcx"));
        assert!(!regex.is_match("dd"));

        assert_eq!(
            BoundedRegex::new("(").err(),
            Some(IdpMapperError::InvalidRegex)
        );
    }

    #[test]
    fn regex_that_only_compiles_once_wrapped_is_rejected() {
        assert_eq!(
            BoundedRegex::new("a)|(?:b").err(),
            Some(IdpMapperError::InvalidRegex)
        );
    }

    #[test]
    fn regex_rejects_long_empty_and_huge_patterns() {
        assert!(BoundedRegex::new(&"a".repeat(1024)).is_ok());
        assert_eq!(
            BoundedRegex::new(&"a".repeat(1025)).err(),
            Some(IdpMapperError::InvalidRegex)
        );
        assert_eq!(
            BoundedRegex::new("").err(),
            Some(IdpMapperError::InvalidRegex)
        );
        assert_eq!(
            BoundedRegex::new(r"(\w{100}){100}").err(),
            Some(IdpMapperError::InvalidRegex)
        );
    }

    #[test]
    fn conditions_must_not_be_empty() {
        assert_eq!(
            Conditions::try_from(Vec::new()),
            Err(IdpMapperError::EmptyConditions)
        );
    }

    #[test]
    fn get_walks_nested_objects() {
        let upstream = claims(json!({
            "realm_access": {"roles": ["a"]},
            "http://s.example.com/role": "x",
            "flat": 1
        }));
        assert_eq!(
            upstream.get(&path("realm_access.roles")),
            Some(&json!(["a"]))
        );
        assert_eq!(
            upstream.get(&path(r"http://s\.example\.com/role")),
            Some(&json!("x"))
        );
        assert_eq!(upstream.get(&path("flat.deeper")), None);
        assert_eq!(upstream.get(&path("missing")), None);
    }

    #[test]
    fn match_semantics() {
        let equals = ClaimMatch::Equals("x".to_string());
        assert!(equals.matches(&json!("x")));
        assert!(!equals.matches(&json!(["x"])));
        assert!(ClaimMatch::Equals("1".to_string()).matches(&json!(1)));
        assert!(ClaimMatch::Equals("true".to_string()).matches(&json!(true)));

        let contains = ClaimMatch::Contains("x".to_string());
        assert!(contains.matches(&json!(["a", "x"])));
        assert!(!contains.matches(&json!(["a", "xy"])));
        assert!(contains.matches(&json!("abxcd")));
        assert!(!contains.matches(&json!({"x": 1})));

        let regex = ClaimMatch::Regex(BoundedRegex::new("a+").expect("compiles"));
        assert!(regex.matches(&json!("aaa")));
        assert!(!regex.matches(&json!("aab")));
        assert!(!regex.matches(&json!(null)));
    }

    #[test]
    fn debug_prints_keys_only() {
        let upstream = claims(json!({"email": "secret@example.com", "n": {"deep": "hidden"}}));
        let printed = format!("{upstream:?}");
        assert!(printed.contains("email"));
        assert!(!printed.contains("secret"));
        assert!(!printed.contains("hidden"));
    }

    #[test]
    fn userinfo_overrides_token_claims_except_the_token_owned_ones() {
        let token = claims(json!({
            "sub": "token-sub", "iss": "token-iss", "aud": "token-aud",
            "exp": 1, "iat": 2, "nonce": "n", "name": "from token", "kept": "yes"
        }));
        let userinfo = claims(json!({
            "sub": "other", "iss": "other", "aud": "other", "exp": 9, "iat": 9,
            "nonce": "other", "name": "from userinfo", "groups": ["a"]
        }));

        let merged = token.overlaid_with(userinfo);

        let read = |raw: &str| merged.get(&path(raw)).cloned();
        assert_eq!(read("sub"), Some(json!("token-sub")));
        assert_eq!(read("iss"), Some(json!("token-iss")));
        assert_eq!(read("aud"), Some(json!("token-aud")));
        assert_eq!(read("exp"), Some(json!(1)));
        assert_eq!(read("iat"), Some(json!(2)));
        assert_eq!(read("nonce"), Some(json!("n")));
        assert_eq!(read("name"), Some(json!("from userinfo")));
        assert_eq!(read("kept"), Some(json!("yes")));
        assert_eq!(read("groups"), Some(json!(["a"])));
    }

    #[test]
    fn userinfo_cannot_add_token_owned_claims_the_token_lacks() {
        let merged = claims(json!({"sub": "s"})).overlaid_with(claims(json!({"iss": "x"})));
        assert_eq!(merged.get(&path("iss")), None);
    }

    #[test]
    fn token_email_verification_never_carries_over_to_another_email() {
        let token = || claims(json!({"email": "a@corp.test", "email_verified": true}));

        let changed = token().overlaid_with(claims(json!({"email": "b@corp.test"})));
        assert_eq!(changed.get(&path("email")), Some(&json!("b@corp.test")));
        assert_eq!(changed.get(&path("email_verified")), None);

        let same = token().overlaid_with(claims(json!({"email": "A@corp.test"})));
        assert_eq!(same.get(&path("email_verified")), Some(&json!(true)));

        let absent = token().overlaid_with(claims(json!({"name": "n"})));
        assert_eq!(absent.get(&path("email_verified")), Some(&json!(true)));
    }

    #[test]
    fn userinfo_verification_claim_without_email_does_not_overlay_token_email() {
        let token = claims(json!({"email": "a@corp.test"}));
        let userinfo = claims(json!({"xms_edov": true, "email_verified": true, "name": "Alice"}));

        let merged = token.overlaid_with_email_verified_claim(userinfo, "xms_edov");
        assert_eq!(merged.get(&path("email")), Some(&json!("a@corp.test")));
        assert_eq!(merged.get(&path("name")), Some(&json!("Alice")));
        assert_eq!(merged.get(&path("xms_edov")), None);
        assert_eq!(merged.get(&path("email_verified")), None);
    }
}
