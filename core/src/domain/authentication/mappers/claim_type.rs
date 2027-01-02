use serde_json::Value;

const JSON_TYPE_KEY: &str = "jsonType.label";
/// Key the console wrote up to v0.13. Mappers saved with it are still in the database.
const LEGACY_JSON_TYPE_KEY: &str = "claim.value.type";

/// Converts a claim value to the JSON type selected in the mapper config.
///
/// Only strings are converted. A string that is not a valid integer or JSON document stays a
/// string, and a boolean is `true` only for `"true"`.
pub fn cast_claim_value(value: Value, config: &Value) -> Value {
    let Value::String(text) = &value else {
        return value;
    };
    let json_type = config
        .get(JSON_TYPE_KEY)
        .or_else(|| config.get(LEGACY_JSON_TYPE_KEY))
        .and_then(|v| v.as_str())
        .unwrap_or("String");

    match json_type {
        "boolean" | "Boolean" => Value::Bool(text == "true"),
        "int" | "Integer" | "long" | "Long" => {
            text.parse::<i64>().map(Value::from).unwrap_or(value)
        }
        "JSON" => serde_json::from_str(text).unwrap_or(value),
        _ => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_string_is_converted_to_the_selected_type_under_both_keys() {
        for (json_type, text, expected) in [
            ("String", "5", json!("5")),
            ("int", "5", json!(5)),
            ("long", "-5", json!(-5)),
            ("int", "five", json!("five")),
            ("boolean", "true", json!(true)),
            ("boolean", "false", json!(false)),
            ("boolean", "no", json!(false)),
            ("JSON", r#"{"cpu":2}"#, json!({ "cpu": 2 })),
            ("JSON", "{cpu", json!("{cpu")),
        ] {
            for key in [JSON_TYPE_KEY, LEGACY_JSON_TYPE_KEY] {
                assert_eq!(
                    cast_claim_value(json!(text), &json!({ key: json_type })),
                    expected,
                    "{text} as {json_type} with {key}"
                );
            }
        }
    }

    #[test]
    fn the_current_key_wins_over_the_legacy_one() {
        let config = json!({ JSON_TYPE_KEY: "int", LEGACY_JSON_TYPE_KEY: "String" });

        assert_eq!(cast_claim_value(json!("5"), &config), json!(5));
    }

    #[test]
    fn a_value_that_is_not_a_string_is_left_as_it_is() {
        assert_eq!(
            cast_claim_value(json!(true), &json!({ JSON_TYPE_KEY: "String" })),
            json!(true)
        );
    }
}
