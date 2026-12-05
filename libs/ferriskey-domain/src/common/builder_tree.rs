use serde_json::{Map, Value};

use crate::common::app_errors::CoreError;

const MAX_NODE_ID_LENGTH: usize = 64;
const BREAKPOINTS: &[&str] = &["sm", "md", "lg", "xl"];

const STYLE_PROPS: &[&str] = &[
    "align",
    "alignContent",
    "alignItems",
    "autoFlow",
    "backgroundColor",
    "borderColor",
    "borderRadius",
    "bottom",
    "boxShadow",
    "color",
    "columnGap",
    "direction",
    "display",
    "flexGrow",
    "fontSize",
    "fontWeight",
    "gap",
    "gridDirection",
    "height",
    "justifyContent",
    "justifyItems",
    "left",
    "lineHeight",
    "margin",
    "maxHeight",
    "maxWidth",
    "minHeight",
    "minWidth",
    "order",
    "overflow",
    "padding",
    "position",
    "right",
    "rowGap",
    "templateColumns",
    "templateRows",
    "textAlign",
    "textDecoration",
    "thickness",
    "top",
    "width",
    "wrap",
    "zIndex",
];

/// The portal writes a node's id and its style props into a stylesheet as
/// text. A tree is refused when one of them could leave its selector or its
/// declaration. The portal applies the same rule when it renders
/// (`front/src/lib/builder-portal/breakpoint-css.ts`).
pub fn ensure_stylesheet_safe(tree: &Value) -> Result<(), CoreError> {
    match tree {
        Value::Array(nodes) => nodes
            .iter()
            .enumerate()
            .try_for_each(|(index, node)| ensure_node_safe(node, &format!("tree[{index}]"))),
        node => ensure_node_safe(node, "tree"),
    }
}

fn ensure_node_safe(node: &Value, path: &str) -> Result<(), CoreError> {
    let Value::Object(node) = node else {
        return Ok(());
    };

    if let Some(id) = node.get("id")
        && !id.as_str().is_some_and(is_safe_node_id)
    {
        return Err(unsafe_style(format!(
            "{path}.id must be 1 to {MAX_NODE_ID_LENGTH} letters, digits, '-' or '_'"
        )));
    }

    if let Some(Value::Object(props)) = node.get("props") {
        ensure_props_safe(props, &format!("{path}.props"))?;
    }

    if let Some(Value::Object(breakpoints)) = node.get("breakpoints") {
        for breakpoint in BREAKPOINTS {
            if let Some(Value::Object(overrides)) = breakpoints.get(*breakpoint) {
                ensure_props_safe(overrides, &format!("{path}.breakpoints.{breakpoint}"))?;
            }
        }
    }

    if let Some(Value::Array(children)) = node.get("children") {
        for (index, child) in children.iter().enumerate() {
            ensure_node_safe(child, &format!("{path}.children[{index}]"))?;
        }
    }

    Ok(())
}

fn ensure_props_safe(props: &Map<String, Value>, path: &str) -> Result<(), CoreError> {
    STYLE_PROPS
        .iter()
        .filter_map(|name| props.get(*name).map(|value| (name, value)))
        .find(|(_, value)| !is_safe_style_value(value))
        .map_or(Ok(()), |(name, _)| {
            Err(unsafe_style(format!(
                "{path}.{name} is not a plain CSS value"
            )))
        })
}

fn unsafe_style(detail: String) -> CoreError {
    CoreError::PortalTreeUnsafeStyle(detail)
}

fn is_safe_node_id(id: &str) -> bool {
    (1..=MAX_NODE_ID_LENGTH).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn is_safe_style_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Number(_) => true,
        Value::String(text) => is_safe_css_text(text),
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => false,
    }
}

fn is_safe_css_text(text: &str) -> bool {
    let plain = text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b" #%(),.+*/_-".contains(&byte));
    if !plain || text.contains("/*") {
        return false;
    }

    let mut depth = 0_i32;
    for byte in text.bytes() {
        match byte {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ADVISORY_PAYLOAD: &str =
        "red } } button { background: #f00 !important } @media all { x { color: red";

    fn refusal(tree: Value) -> String {
        match ensure_stylesheet_safe(&tree) {
            Err(CoreError::PortalTreeUnsafeStyle(detail)) => detail,
            other => panic!("expected an unsafe style refusal, got {other:?}"),
        }
    }

    #[test]
    fn ghsa_6764_7226_gjxj_a_breakpoint_override_that_closes_its_rule_is_refused() {
        let tree = json!([{
            "id": "t1",
            "type": "text",
            "props": {},
            "breakpoints": { "md": { "color": ADVISORY_PAYLOAD } },
            "children": []
        }]);

        assert_eq!(
            refusal(tree),
            "tree[0].breakpoints.md.color is not a plain CSS value"
        );
    }

    #[test]
    fn ghsa_6764_7226_gjxj_a_base_prop_that_closes_its_rule_is_refused() {
        let tree = json!([{
            "id": "g1",
            "type": "div",
            "props": { "templateColumns": "1fr } body { display: none" },
            "breakpoints": { "md": { "display": "grid" } },
            "children": []
        }]);

        assert_eq!(
            refusal(tree),
            "tree[0].props.templateColumns is not a plain CSS value"
        );
    }

    #[test]
    fn ghsa_6764_7226_gjxj_a_node_id_that_leaves_its_selector_is_refused() {
        for id in [
            json!("t1\"], body { display: none } [x=\""),
            json!("a b"),
            json!(""),
            json!("x".repeat(65)),
            json!(7),
            json!(null),
        ] {
            let tree = json!([{ "id": id, "type": "text", "children": [] }]);

            assert_eq!(
                refusal(tree),
                "tree[0].id must be 1 to 64 letters, digits, '-' or '_'",
                "{id}"
            );
        }
    }

    #[test]
    fn a_nested_node_is_reported_by_its_path() {
        let tree = json!([
            { "id": "a", "type": "container", "children": [
                { "id": "b", "type": "card", "children": [
                    { "id": "c", "type": "text", "props": { "color": "red; top: 0" } }
                ]}
            ]}
        ]);

        assert_eq!(
            refusal(tree),
            "tree[0].children[0].children[0].props.color is not a plain CSS value"
        );
    }

    #[test]
    fn a_style_prop_that_is_not_text_or_a_number_is_refused() {
        for value in [json!(["red } x {"]), json!({ "a": 1 }), json!(true)] {
            let tree = json!([{ "id": "a", "type": "text", "props": { "color": value } }]);

            assert_eq!(
                refusal(tree),
                "tree[0].props.color is not a plain CSS value",
                "{value}"
            );
        }
    }

    #[test]
    fn values_the_builder_produces_are_accepted() {
        for value in [
            json!("red"),
            json!("#635dff"),
            json!("rgba(0,0,0,0.15)"),
            json!("hsl(210 40% 98% / 0.5)"),
            json!("var(--fk-color-body-text, #111827)"),
            json!("var(--fk-border-input, 1px) solid rgba(0,0,0,0.15)"),
            json!("calc(100vh - 2rem)"),
            json!("min(100%, 420px)"),
            json!("repeat(2, minmax(0, 1fr))"),
            json!("flex-start"),
            json!("1.5"),
            json!(""),
            json!(600),
            json!(-1),
            json!(null),
        ] {
            let tree = json!([{
                "id": "node-1764412345678-12",
                "type": "div",
                "props": { "padding": value },
                "breakpoints": { "xl": { "padding": value } },
                "children": []
            }]);

            assert!(ensure_stylesheet_safe(&tree).is_ok(), "{value}");
        }
    }

    #[test]
    fn values_that_could_end_a_declaration_are_refused() {
        for value in [
            "red; background: blue",
            "red }",
            "red {",
            "red !important",
            "url(\"https://example.test/x\")",
            "url('x')",
            "red /* open",
            "calc(1px",
            "red)",
            "a\nb",
            "red\\",
            "</style>",
            "@import x",
        ] {
            assert!(!is_safe_css_text(value), "{value}");
        }
    }

    #[test]
    fn text_content_keeps_its_punctuation() {
        let tree = json!([{
            "id": "sign-in-card",
            "type": "text",
            "props": { "text": "Welcome {name}; sign in <here>", "label": "a \"b\"" },
            "breakpoints": { "md": { "text": "Wide: {name}" } },
            "children": []
        }]);

        assert!(ensure_stylesheet_safe(&tree).is_ok());
    }

    #[test]
    fn a_tree_without_nodes_is_accepted() {
        for tree in [
            json!([]),
            json!(null),
            json!({ "children": [] }),
            json!([3, "x"]),
        ] {
            assert!(ensure_stylesheet_safe(&tree).is_ok(), "{tree}");
        }
    }
}
