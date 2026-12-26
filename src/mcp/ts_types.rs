//! JSON Schema to TypeScript, for the tool signatures code mode shows to a model.
//!
//! The output is documentation, not something a compiler reads: anything the converter does not
//! understand becomes `unknown`.

use serde_json::Value;

const MAX_DEPTH: usize = 6;
const MAX_DOC_CHARS: usize = 160;

/// One-line text that is safe inside a `/* */` comment
fn doc(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(MAX_DOC_CHARS).collect();
    if out.len() < flat.len() {
        out.push('…');
    }
    out.replace("*/", "* /")
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn join(types: Vec<String>, sep: &str) -> String {
    let mut seen: Vec<String> = Vec::new();
    for t in types {
        if !seen.contains(&t) {
            seen.push(t);
        }
    }
    if seen.is_empty() {
        "unknown".into()
    } else {
        seen.join(sep)
    }
}

fn object_type(schema: &Value, root: &Value, depth: usize) -> String {
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = schema["properties"].as_object().filter(|p| !p.is_empty()) else {
        return match &schema["additionalProperties"] {
            extra @ Value::Object(_) => {
                format!("Record<string, {}>", to_type(extra, root, depth + 1))
            }
            Value::Bool(false) => "{}".into(),
            _ => "Record<string, unknown>".into(),
        };
    };
    let fields: Vec<String> = props
        .iter()
        .map(|(name, prop)| {
            let key = if is_ident(name) {
                name.clone()
            } else {
                Value::from(name.as_str()).to_string()
            };
            let optional = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            let note = prop["description"]
                .as_str()
                .filter(|d| !d.trim().is_empty())
                .map(|d| format!("/* {} */ ", doc(d)))
                .unwrap_or_default();
            format!("{note}{key}{optional}: {}", to_type(prop, root, depth + 1))
        })
        .collect();
    format!("{{ {} }}", fields.join("; "))
}

fn to_type(schema: &Value, root: &Value, depth: usize) -> String {
    if depth > MAX_DEPTH || !schema.is_object() {
        return "unknown".into();
    }
    if let Some(target) = schema["$ref"].as_str() {
        return target
            .strip_prefix('#')
            .and_then(|p| root.pointer(p))
            .map_or_else(|| "unknown".into(), |s| to_type(s, root, depth + 1));
    }
    if let Some(value) = schema.get("const") {
        return value.to_string();
    }
    if let Some(values) = schema["enum"].as_array() {
        return join(values.iter().map(Value::to_string).collect(), " | ");
    }
    for (key, sep) in [("anyOf", " | "), ("oneOf", " | "), ("allOf", " & ")] {
        if let Some(options) = schema[key].as_array() {
            return join(
                options
                    .iter()
                    .map(|s| to_type(s, root, depth + 1))
                    .collect(),
                sep,
            );
        }
    }
    let named = |t: &str| match t {
        "string" | "boolean" | "null" => t.to_string(),
        "number" | "integer" => "number".into(),
        "array" => format!("Array<{}>", to_type(&schema["items"], root, depth + 1)),
        "object" => object_type(schema, root, depth),
        _ => "unknown".into(),
    };
    match &schema["type"] {
        Value::String(t) => named(t),
        Value::Array(types) => join(
            types.iter().filter_map(Value::as_str).map(named).collect(),
            " | ",
        ),
        _ if schema["properties"].is_object() => object_type(schema, root, depth),
        _ => "unknown".into(),
    }
}

/// Declaration of one tool as a method of the `codemode` object
pub fn tool_signature(
    name: &str,
    description: Option<&str>,
    input: &Value,
    output: Option<&Value>,
) -> String {
    let method = if is_ident(name) {
        format!("codemode.{name}")
    } else {
        format!("codemode[{}]", Value::from(name))
    };
    let has_args = input["properties"]
        .as_object()
        .is_some_and(|p| !p.is_empty())
        || !input["properties"].is_object() && input["type"] != "object";
    let optional = if input["required"].as_array().is_none_or(Vec::is_empty) {
        "?"
    } else {
        ""
    };
    let args = if has_args {
        format!("args{optional}: {}", to_type(input, input, 0))
    } else {
        String::new()
    };
    let returns = output.map_or_else(|| "unknown".into(), |o| to_type(o, o, 0));
    let comment = description
        .filter(|d| !d.trim().is_empty())
        .map(|d| {
            let flat = d.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = flat.chars().take(600).collect();
            format!("/** {} */\n", short.replace("*/", "* /"))
        })
        .unwrap_or_default();
    format!("{comment}{method}({args}): Promise<{returns}>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn signature_covers_common_schema_shapes() {
        let input = json!({
            "type": "object",
            "required": ["q"],
            "properties": {
                "q": { "type": "string", "description": "Search */ text" },
                "sort": { "enum": ["asc", "desc"] },
                "per-page": { "type": ["integer", "null"] },
                "who": { "$ref": "#/$defs/User" },
                "tags": { "type": "array", "items": { "anyOf": [{"type": "string"}, {"type": "number"}] } }
            },
            "$defs": { "User": { "type": "object", "properties": { "id": { "type": "integer" } } } }
        });
        let output = json!({ "type": "object", "additionalProperties": { "type": "boolean" } });
        let ts = tool_signature("gh__search", Some("Find\nissues"), &input, Some(&output));
        assert!(ts.starts_with("/** Find issues */\ncodemode.gh__search(args: { "));
        assert!(ts.contains("/* Search * / text */ q: string"), "{ts}");
        assert!(ts.contains(r#"sort?: "asc" | "desc""#));
        assert!(ts.contains(r#""per-page"?: number | null"#));
        assert!(ts.contains("who?: { id?: number }"));
        assert!(ts.contains("tags?: Array<string | number>"));
        assert!(ts.ends_with("Promise<Record<string, boolean>>"));
    }

    #[test]
    fn odd_schemas_fall_back_to_unknown() {
        assert_eq!(
            tool_signature("a-b", None, &json!({"type": "object"}), None),
            r#"codemode["a-b"](): Promise<unknown>"#
        );
        // A schema that refers to itself must end
        let looped = json!({
            "type": "object",
            "properties": { "next": { "$ref": "#" } }
        });
        assert!(tool_signature("t", None, &looped, None).contains("unknown"));
        assert_eq!(
            to_type(&json!({"$ref": "https://x/y"}), &json!({}), 0),
            "unknown"
        );
        assert_eq!(to_type(&json!(true), &json!({}), 0), "unknown");
    }
}
