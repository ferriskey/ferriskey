use serde_json::{Map, Value};

use crate::common::app_errors::CoreError;

const MAX_LOGO_BYTES: usize = 131_072;
const MAX_LOGO_ALT_CHARS: usize = 120;
const MAX_HEADING_CHARS: usize = 120;
const MAX_ITEMS: usize = 6;
const MAX_ITEM_CHARS: usize = 160;
const MAX_LINKS: usize = 4;
const MAX_LINK_LABEL_CHARS: usize = 40;
const MAX_LINK_URL_CHARS: usize = 2048;
const LOGO_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/svg+xml"];
const PLACEMENTS: &[&str] = &["start", "end", "top"];
const BRAND_PANEL_TYPE: &str = "brand_panel";

pub fn ensure_brand_panels_valid(tree: &Value) -> Result<(), CoreError> {
    match tree {
        Value::Array(nodes) => nodes
            .iter()
            .enumerate()
            .try_for_each(|(index, node)| ensure_node_valid(node, &format!("tree[{index}]"))),
        node => ensure_node_valid(node, "tree"),
    }
}

fn ensure_node_valid(node: &Value, path: &str) -> Result<(), CoreError> {
    let Value::Object(node) = node else {
        return Ok(());
    };

    if node.get("type").and_then(Value::as_str) == Some(BRAND_PANEL_TYPE)
        && let Some(Value::Object(props)) = node.get("props")
    {
        ensure_props_valid(props, &format!("{path}.props"))?;
    }

    match node.get("children") {
        Some(Value::Array(children)) => {
            children.iter().enumerate().try_for_each(|(index, child)| {
                ensure_node_valid(child, &format!("{path}.children[{index}]"))
            })
        }
        Some(Value::Object(children)) => children.iter().try_for_each(|(key, child)| {
            ensure_node_valid(child, &format!("{path}.children.{key}"))
        }),
        _ => Ok(()),
    }
}

fn ensure_props_valid(props: &Map<String, Value>, path: &str) -> Result<(), CoreError> {
    let has_logo = ensure_logo_valid(props.get("logo"), &format!("{path}.logo"))?;
    ensure_logo_alt_valid(props.get("logoAlt"), has_logo, &format!("{path}.logoAlt"))?;
    ensure_heading_valid(props.get("heading"), &format!("{path}.heading"))?;
    ensure_items_valid(props.get("items"), &format!("{path}.items"))?;
    ensure_links_valid(props.get("links"), &format!("{path}.links"))?;
    ensure_placement_valid(props.get("placement"), &format!("{path}.placement"))
}

fn ensure_logo_valid(value: Option<&Value>, path: &str) -> Result<bool, CoreError> {
    match value {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(logo)) if logo.is_empty() => Ok(false),
        Some(Value::String(logo)) => {
            if logo.len() > MAX_LOGO_BYTES {
                return Err(invalid(format!(
                    "{path} must be at most {MAX_LOGO_BYTES} bytes"
                )));
            }
            if is_base64_image_data_uri(logo) {
                Ok(true)
            } else {
                Err(invalid(format!(
                    "{path} must be a base64 data URI of a png, jpeg, webp or svg image"
                )))
            }
        }
        Some(_) => Err(invalid(format!("{path} must be a string"))),
    }
}

fn ensure_logo_alt_valid(
    value: Option<&Value>,
    has_logo: bool,
    path: &str,
) -> Result<(), CoreError> {
    match value {
        None | Some(Value::Null) if !has_logo => Ok(()),
        None | Some(Value::Null) => Err(invalid(format!("{path} is required when a logo is set"))),
        Some(Value::String(alt)) if has_logo => {
            if (1..=MAX_LOGO_ALT_CHARS).contains(&alt.trim().chars().count()) {
                Ok(())
            } else {
                Err(invalid(format!(
                    "{path} must be 1 to {MAX_LOGO_ALT_CHARS} characters"
                )))
            }
        }
        Some(Value::String(alt)) => {
            if alt.chars().count() <= MAX_LOGO_ALT_CHARS {
                Ok(())
            } else {
                Err(invalid(format!(
                    "{path} must be at most {MAX_LOGO_ALT_CHARS} characters"
                )))
            }
        }
        Some(_) => Err(invalid(format!("{path} must be a string"))),
    }
}

fn ensure_heading_valid(value: Option<&Value>, path: &str) -> Result<(), CoreError> {
    match value {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(heading)) => {
            if heading.chars().count() <= MAX_HEADING_CHARS {
                Ok(())
            } else {
                Err(invalid(format!(
                    "{path} must be at most {MAX_HEADING_CHARS} characters"
                )))
            }
        }
        Some(_) => Err(invalid(format!("{path} must be a string"))),
    }
}

fn ensure_items_valid(value: Option<&Value>, path: &str) -> Result<(), CoreError> {
    match value {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Array(items)) => {
            if items.len() > MAX_ITEMS {
                return Err(invalid(format!(
                    "{path} must have at most {MAX_ITEMS} entries"
                )));
            }
            items.iter().enumerate().try_for_each(|(index, item)| {
                let path = format!("{path}[{index}]");
                match item {
                    Value::String(text) if text.chars().count() <= MAX_ITEM_CHARS => Ok(()),
                    Value::String(_) => Err(invalid(format!(
                        "{path} must be at most {MAX_ITEM_CHARS} characters"
                    ))),
                    _ => Err(invalid(format!("{path} must be a string"))),
                }
            })
        }
        Some(_) => Err(invalid(format!("{path} must be an array"))),
    }
}

fn ensure_links_valid(value: Option<&Value>, path: &str) -> Result<(), CoreError> {
    match value {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Array(links)) => {
            if links.len() > MAX_LINKS {
                return Err(invalid(format!(
                    "{path} must have at most {MAX_LINKS} entries"
                )));
            }
            links
                .iter()
                .enumerate()
                .try_for_each(|(index, link)| ensure_link_valid(link, &format!("{path}[{index}]")))
        }
        Some(_) => Err(invalid(format!("{path} must be an array"))),
    }
}

fn ensure_link_valid(link: &Value, path: &str) -> Result<(), CoreError> {
    let Value::Object(link) = link else {
        return Err(invalid(format!("{path} must be an object")));
    };

    let label_path = format!("{path}.label");
    match link.get("label") {
        None | Some(Value::Null) => {}
        Some(Value::String(label)) if label.chars().count() <= MAX_LINK_LABEL_CHARS => {}
        Some(Value::String(_)) => {
            return Err(invalid(format!(
                "{label_path} must be at most {MAX_LINK_LABEL_CHARS} characters"
            )));
        }
        Some(_) => return Err(invalid(format!("{label_path} must be a string"))),
    }

    let url_path = format!("{path}.url");
    match link.get("url") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(url)) if url.is_empty() || is_safe_link_url(url) => Ok(()),
        Some(Value::String(_)) => Err(invalid(format!(
            "{url_path} must be an https URL or a path starting with '/'"
        ))),
        Some(_) => Err(invalid(format!("{url_path} must be a string"))),
    }
}

fn ensure_placement_valid(value: Option<&Value>, path: &str) -> Result<(), CoreError> {
    match value {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(placement)) if PLACEMENTS.contains(&placement.as_str()) => Ok(()),
        Some(_) => Err(invalid(format!(
            "{path} must be one of {}",
            PLACEMENTS.join(", ")
        ))),
    }
}

fn invalid(detail: String) -> CoreError {
    CoreError::PortalTreeInvalidBlock(detail)
}

fn is_base64_image_data_uri(text: &str) -> bool {
    let Some((mime, payload)) = text
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
    else {
        return false;
    };

    let body = payload.trim_end_matches('=');
    LOGO_MIME_TYPES.contains(&mime)
        && payload.len() - body.len() <= 2
        && !body.is_empty()
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

fn is_safe_link_url(url: &str) -> bool {
    if url.chars().count() > MAX_LINK_URL_CHARS
        || url
            .chars()
            .any(|c| c.is_ascii_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }

    url.strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty())
        || (url.starts_with('/') && !url.starts_with("//"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const PNG: &str = "data:image/png;base64,iVBORw0KGgo=";

    fn panel(props: Value) -> Value {
        json!([{ "id": "p1", "type": "brand_panel", "props": props, "children": [] }])
    }

    fn refusal(tree: Value) -> String {
        match ensure_brand_panels_valid(&tree) {
            Err(CoreError::PortalTreeInvalidBlock(detail)) => detail,
            other => panic!("expected an invalid block refusal, got {other:?}"),
        }
    }

    fn refusal_at(props: Value, path: &str) {
        let detail = refusal(panel(props.clone()));
        assert!(
            detail.starts_with(&format!("tree[0].props.{path} ")),
            "{props}: {detail}"
        );
    }

    #[test]
    fn a_fully_populated_panel_is_accepted() {
        let tree = panel(json!({
            "logo": PNG,
            "logoAlt": "Acme",
            "heading": "Welcome",
            "items": ["Fast", "Secure"],
            "links": [
                { "label": "Docs", "url": "https://acme.test/docs" },
                { "label": "Help", "url": "/help" }
            ],
            "placement": "start",
            "order": 2
        }));

        assert!(ensure_brand_panels_valid(&tree).is_ok());
    }

    #[test]
    fn a_panel_without_props_is_accepted() {
        for tree in [
            json!([{ "id": "p", "type": "brand_panel" }]),
            json!([{ "id": "p", "type": "brand_panel", "props": null }]),
            json!([{ "id": "p", "type": "brand_panel", "props": "x" }]),
            panel(json!({})),
        ] {
            assert!(ensure_brand_panels_valid(&tree).is_ok(), "{tree}");
        }
    }

    #[test]
    fn a_tree_without_a_panel_is_accepted() {
        for tree in [
            json!([]),
            json!(null),
            json!([3, "x"]),
            json!([{ "id": "t", "type": "text", "props": { "logo": "http://x" } }]),
        ] {
            assert!(ensure_brand_panels_valid(&tree).is_ok(), "{tree}");
        }
    }

    #[test]
    fn a_nested_panel_is_reported_by_its_path() {
        let tree = json!([
            { "id": "a", "type": "div", "children": [
                { "id": "b", "type": "grid", "children": [
                    { "id": "c", "type": "div", "children": [
                        { "id": "d", "type": "brand_panel", "props": { "placement": "left" } }
                    ]}
                ]}
            ]}
        ]);

        assert_eq!(
            refusal(tree),
            "tree[0].children[0].children[0].children[0].props.placement must be one of start, end, top"
        );
    }

    #[test]
    fn a_panel_under_a_non_container_node_is_still_validated() {
        let tree = json!([
            { "id": "a", "type": "text", "children": [
                { "id": "x", "type": "div" },
                { "id": "b", "type": "brand_panel", "props": { "heading": "h".repeat(121) } }
            ]}
        ]);

        assert!(refusal(tree).starts_with("tree[0].children[1].props.heading "));
    }

    #[test]
    fn a_panel_under_object_children_is_still_validated() {
        let tree = json!([
            { "id": "a", "type": "div", "children": {
                "slot": { "id": "b", "type": "brand_panel", "props": { "placement": "left" } }
            }}
        ]);

        assert!(refusal(tree).starts_with("tree[0].children.slot.props.placement "));
    }

    #[test]
    fn a_root_node_that_is_not_an_array_is_validated() {
        let tree = json!({ "id": "b", "type": "brand_panel", "props": { "placement": "left" } });

        assert!(refusal(tree).starts_with("tree.props.placement "));
    }

    #[test]
    fn unknown_props_are_ignored() {
        let tree = panel(json!({ "order": 3, "color": "red", "whatever": [1, 2] }));

        assert!(ensure_brand_panels_valid(&tree).is_ok());
    }

    #[test]
    fn no_logo_is_an_absent_null_or_empty_value() {
        for logo in [json!(null), json!("")] {
            assert!(
                ensure_brand_panels_valid(&panel(json!({ "logo": logo }))).is_ok(),
                "{logo}"
            );
        }
    }

    #[test]
    fn every_listed_image_type_is_accepted_as_a_logo() {
        for mime in LOGO_MIME_TYPES {
            let logo = format!("data:{mime};base64,QUJD");
            let tree = panel(json!({ "logo": logo, "logoAlt": "x" }));

            assert!(ensure_brand_panels_valid(&tree).is_ok(), "{mime}");
        }
    }

    #[test]
    fn a_logo_must_be_a_base64_image_data_uri() {
        for logo in [
            "https://acme.test/logo.png",
            "http://acme.test/logo.png",
            "data:image/gif;base64,QUJD",
            "data:image/bmp;base64,QUJD",
            "data:text/html;base64,QUJD",
            "data:image/png;charset=utf-8;base64,QUJD",
            "data:image/png;base64,",
            "data:image/png;base64,====",
            "data:image/png;base64,QU JD",
            "data:image/png;base64,QUJD===",
            "data:image/png;base64,QU=JD",
            "data:image/png;base64,QU-JD",
            "data:image/png,QUJD",
            "image/png;base64,QUJD",
        ] {
            refusal_at(json!({ "logo": logo, "logoAlt": "x" }), "logo");
        }
    }

    #[test]
    fn a_logo_over_the_byte_cap_is_refused() {
        let prefix = "data:image/png;base64,";
        let at_cap = format!("{prefix}{}", "A".repeat(MAX_LOGO_BYTES - prefix.len()));
        let over = format!("{at_cap}A");

        assert!(
            ensure_brand_panels_valid(&panel(json!({ "logo": at_cap, "logoAlt": "x" }))).is_ok()
        );
        refusal_at(json!({ "logo": over, "logoAlt": "x" }), "logo");
    }

    #[test]
    fn a_logo_needs_an_alt_text() {
        refusal_at(json!({ "logo": PNG }), "logoAlt");
        refusal_at(json!({ "logo": PNG, "logoAlt": null }), "logoAlt");
    }

    #[test]
    fn a_logo_alt_must_not_be_blank_or_too_long() {
        for alt in ["", "   ", "a".repeat(121).as_str()] {
            refusal_at(json!({ "logo": PNG, "logoAlt": alt }), "logoAlt");
        }
        let longest = "a".repeat(120);
        assert!(
            ensure_brand_panels_valid(&panel(json!({ "logo": PNG, "logoAlt": longest }))).is_ok()
        );
    }

    #[test]
    fn a_logo_alt_without_a_logo_is_only_capped() {
        assert!(ensure_brand_panels_valid(&panel(json!({ "logoAlt": "" }))).is_ok());
        assert!(ensure_brand_panels_valid(&panel(json!({ "logoAlt": "a".repeat(120) }))).is_ok());
        refusal_at(json!({ "logoAlt": "a".repeat(121) }), "logoAlt");
        refusal_at(json!({ "logoAlt": 3 }), "logoAlt");
    }

    #[test]
    fn a_heading_is_capped_in_characters() {
        let longest = "é".repeat(120);
        assert!(ensure_brand_panels_valid(&panel(json!({ "heading": longest }))).is_ok());
        refusal_at(json!({ "heading": "é".repeat(121) }), "heading");
    }

    #[test]
    fn at_most_six_items_are_accepted() {
        let six = vec!["a"; 6];
        assert!(ensure_brand_panels_valid(&panel(json!({ "items": six }))).is_ok());
        refusal_at(json!({ "items": vec!["a"; 7] }), "items");
    }

    #[test]
    fn an_item_must_be_a_string_within_the_cap() {
        assert!(ensure_brand_panels_valid(&panel(json!({ "items": ["ok", "  ", ""] }))).is_ok());

        let detail = refusal(panel(json!({ "items": ["ok", 3] })));
        assert!(detail.starts_with("tree[0].props.items[1] "), "{detail}");

        let detail = refusal(panel(json!({ "items": ["x".repeat(161)] })));
        assert!(detail.starts_with("tree[0].props.items[0] "), "{detail}");

        assert!(ensure_brand_panels_valid(&panel(json!({ "items": ["x".repeat(160)] }))).is_ok());
    }

    #[test]
    fn at_most_four_links_are_accepted() {
        let link = json!({ "label": "a", "url": "/a" });
        assert!(
            ensure_brand_panels_valid(&panel(json!({ "links": vec![link.clone(); 4] }))).is_ok()
        );
        refusal_at(json!({ "links": vec![link; 5] }), "links");
    }

    #[test]
    fn a_link_row_left_blank_is_accepted() {
        for link in [
            json!({}),
            json!({ "url": "/a" }),
            json!({ "label": "a" }),
            json!({ "label": "", "url": "" }),
            json!({ "label": "  ", "url": "/a" }),
        ] {
            let tree = panel(json!({ "links": [link.clone()] }));
            assert!(ensure_brand_panels_valid(&tree).is_ok(), "{link}");
        }
    }

    #[test]
    fn a_link_label_must_be_a_string_within_the_cap() {
        for link in [
            json!({ "label": "x".repeat(41), "url": "/a" }),
            json!({ "label": 3, "url": "/a" }),
        ] {
            let detail = refusal(panel(json!({ "links": [link.clone()] })));
            assert!(
                detail.starts_with("tree[0].props.links[0].label "),
                "{link}: {detail}"
            );
        }
    }

    #[test]
    fn a_link_url_must_be_an_https_url_or_a_local_path() {
        for url in [
            "http://acme.test",
            "javascript:alert(1)",
            "data:text/html,x",
            "//acme.test",
            "https://",
            "https://acme.test/a b",
            "https://acme.test/a\tb",
            "https://acme.test/a\nb",
            "https://acme.test/a\\b",
            "/a\\b",
            "/a\u{7f}b",
            "acme.test",
            " /a",
        ] {
            let tree = panel(json!({ "links": [
                { "label": "ok", "url": "/ok" },
                { "label": "a", "url": url }
            ] }));
            let detail = refusal(tree);
            assert!(
                detail.starts_with("tree[0].props.links[1].url "),
                "{url}: {detail}"
            );
        }
    }

    #[test]
    fn a_link_url_is_capped_in_characters() {
        let longest = format!("/{}", "a".repeat(MAX_LINK_URL_CHARS - 1));
        let over = format!("{longest}a");
        let link = |url: &str| panel(json!({ "links": [{ "label": "a", "url": url }] }));

        assert!(ensure_brand_panels_valid(&link(&longest)).is_ok());
        assert!(refusal(link(&over)).starts_with("tree[0].props.links[0].url "));
    }

    #[test]
    fn a_link_must_be_an_object_with_a_string_url() {
        let detail = refusal(panel(json!({ "links": ["/a"] })));
        assert!(detail.starts_with("tree[0].props.links[0] "), "{detail}");

        let detail = refusal(panel(json!({ "links": [{ "label": "a", "url": 3 }] })));
        assert!(
            detail.starts_with("tree[0].props.links[0].url "),
            "{detail}"
        );
    }

    #[test]
    fn a_placement_is_start_end_or_top() {
        for placement in PLACEMENTS {
            assert!(
                ensure_brand_panels_valid(&panel(json!({ "placement": placement }))).is_ok(),
                "{placement}"
            );
        }
        for placement in [json!("left"), json!("Start"), json!(""), json!(1)] {
            refusal_at(json!({ "placement": placement }), "placement");
        }
    }

    #[test]
    fn a_known_prop_of_the_wrong_json_type_is_refused() {
        for (name, value) in [
            ("logo", json!(3)),
            ("logo", json!(["x"])),
            ("logoAlt", json!(true)),
            ("heading", json!(3)),
            ("heading", json!({})),
            ("items", json!("a")),
            ("items", json!({})),
            ("links", json!("a")),
            ("links", json!(3)),
            ("placement", json!(true)),
        ] {
            refusal_at(json!({ name: value }), name);
        }
    }
}
