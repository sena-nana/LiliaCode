use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Typed Programmatic Tool Calling (PTC) program executed in-process by `lilia-plugin-ptc`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PtcProgram {
    pub steps: Vec<PtcStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_calls: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

/// Single tool invocation inside a [`PtcStep::Parallel`] batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PtcCallSpec {
    pub id: String,
    pub tool: String,
    #[serde(default = "default_empty_object")]
    pub input: Value,
}

/// Typed step in a [`PtcProgram`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PtcStep {
    /// Invoke one tool with optional `{{steps.<id>}}` / `{{steps.<id>./json/pointer}}` substitution.
    Call {
        id: String,
        tool: String,
        #[serde(default = "default_empty_object")]
        input: Value,
    },
    /// Invoke a bounded batch of independent tool calls.
    Parallel { id: String, calls: Vec<PtcCallSpec> },
    /// Map an array from a prior step through a tool call using `{{item}}` substitution.
    Map {
        id: String,
        from_step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pointer: Option<String>,
        tool: String,
        #[serde(default = "default_empty_object")]
        input_template: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_items: Option<usize>,
    },
    /// Filter an array from a prior step using `contains` and/or `equals` predicates.
    Filter {
        id: String,
        from_step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pointer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<Value>,
    },
    /// Project selected object fields and/or cap item count from a prior step.
    Project {
        id: String,
        from_step: String,
        #[serde(default)]
        fields: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
}

impl PtcStep {
    /// Returns the unique step identifier.
    pub fn id(&self) -> &str {
        match self {
            Self::Call { id, .. }
            | Self::Parallel { id, .. }
            | Self::Map { id, .. }
            | Self::Filter { id, .. }
            | Self::Project { id, .. } => id,
        }
    }
}

fn default_empty_object() -> Value {
    Value::Object(Map::new())
}

/// Resolves `{{steps.<id>}}`, `{{steps.<id>./json/pointer}}`, and `{{item}}` placeholders
/// recursively inside `template`.
pub(crate) fn substitute_template(
    template: &Value,
    step_outputs: &BTreeMap<String, Value>,
    call_outputs: &BTreeMap<String, Value>,
    item: Option<&Value>,
) -> Result<Value, String> {
    match template {
        Value::String(raw) => substitute_string(raw, step_outputs, call_outputs, item),
        Value::Array(elements) => {
            let mut resolved = Vec::with_capacity(elements.len());
            for element in elements {
                resolved.push(substitute_template(
                    element,
                    step_outputs,
                    call_outputs,
                    item,
                )?);
            }
            Ok(Value::Array(resolved))
        }
        Value::Object(entries) => {
            let mut resolved = Map::with_capacity(entries.len());
            for (key, value) in entries {
                resolved.insert(
                    key.clone(),
                    substitute_template(value, step_outputs, call_outputs, item)?,
                );
            }
            Ok(Value::Object(resolved))
        }
        other => Ok(other.clone()),
    }
}

fn substitute_string(
    raw: &str,
    step_outputs: &BTreeMap<String, Value>,
    call_outputs: &BTreeMap<String, Value>,
    item: Option<&Value>,
) -> Result<Value, String> {
    if let Some(expr) = strip_exact_placeholder(raw) {
        return resolve_expression(expr.trim(), step_outputs, call_outputs, item);
    }

    if !raw.contains("{{") {
        return Ok(Value::String(raw.to_owned()));
    }

    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            return Err(format!("unclosed template placeholder in `{raw}`"));
        };
        let expr = after_open[..end].trim();
        let resolved = resolve_expression(expr, step_outputs, call_outputs, item)?;
        out.push_str(&value_to_inline_text(&resolved)?);
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    Ok(Value::String(out))
}

fn strip_exact_placeholder(raw: &str) -> Option<&str> {
    let inner = raw.strip_prefix("{{")?.strip_suffix("}}")?;
    // Ensure there are no intermediate `}}` closing another placeholder.
    if inner.contains("}}") {
        None
    } else {
        Some(inner)
    }
}

fn resolve_expression(
    expr: &str,
    step_outputs: &BTreeMap<String, Value>,
    call_outputs: &BTreeMap<String, Value>,
    item: Option<&Value>,
) -> Result<Value, String> {
    if expr == "item" {
        return item
            .cloned()
            .ok_or_else(|| "`{{item}}` is only valid inside a map step".to_owned());
    }
    if let Some(subpath) = expr.strip_prefix("item.") {
        let item_val =
            item.ok_or_else(|| "`{{item}}` is only valid inside a map step".to_owned())?;
        return resolve_subpath(item_val, subpath, expr);
    }
    if let Some(subpath) = expr.strip_prefix("item/") {
        let item_val =
            item.ok_or_else(|| "`{{item}}` is only valid inside a map step".to_owned())?;
        let pointer = format!("/{subpath}");
        return item_val
            .pointer(&pointer)
            .cloned()
            .ok_or_else(|| format!("template pointer `{pointer}` not found in `{{{{{expr}}}}}`"));
    }

    let Some(step_expr) = expr.strip_prefix("steps.") else {
        return Err(format!("unsupported template expression `{{{{{expr}}}}}`"));
    };
    if step_expr.is_empty() {
        return Err("template expression `{{steps.}}` is missing step id".to_owned());
    }

    if let Some(value) = lookup_step_value(step_expr, step_outputs, call_outputs) {
        return Ok(value.clone());
    }

    if let Some((step_id, pointer_tail)) = step_expr.split_once("./") {
        let base = lookup_step_value(step_id, step_outputs, call_outputs)
            .ok_or_else(|| format!("unknown step `{step_id}` in `{{{{{expr}}}}}`"))?;
        let pointer = format!("/{pointer_tail}");
        return base
            .pointer(&pointer)
            .cloned()
            .ok_or_else(|| format!("template pointer `{pointer}` not found in step `{step_id}`"));
    }

    if let Some((step_id, pointer_tail)) = step_expr.split_once('/') {
        let base = lookup_step_value(step_id, step_outputs, call_outputs)
            .ok_or_else(|| format!("unknown step `{step_id}` in `{{{{{expr}}}}}`"))?;
        let pointer = format!("/{pointer_tail}");
        return base
            .pointer(&pointer)
            .cloned()
            .ok_or_else(|| format!("template pointer `{pointer}` not found in step `{step_id}`"));
    }

    if let Some((step_id, dot_tail)) = step_expr.split_once('.') {
        let base = lookup_step_value(step_id, step_outputs, call_outputs)
            .ok_or_else(|| format!("unknown step `{step_id}` in `{{{{{expr}}}}}`"))?;
        return resolve_subpath(base, dot_tail, expr);
    }

    Err(format!("unknown step `{step_expr}` in `{{{{{expr}}}}}`"))
}

pub(crate) fn lookup_step_value<'a>(
    id: &str,
    step_outputs: &'a BTreeMap<String, Value>,
    call_outputs: &'a BTreeMap<String, Value>,
) -> Option<&'a Value> {
    step_outputs.get(id).or_else(|| call_outputs.get(id))
}

pub(crate) fn resolve_subpath(base: &Value, subpath: &str, expr: &str) -> Result<Value, String> {
    if subpath.starts_with('/') {
        return base
            .pointer(subpath)
            .cloned()
            .ok_or_else(|| format!("template pointer `{subpath}` not found in `{{{{{expr}}}}}`"));
    }
    let mut current = base;
    for segment in subpath.split('.') {
        if segment.is_empty() {
            return Err(format!("empty path segment in `{{{{{expr}}}}}`"));
        }
        match current {
            Value::Object(map) => {
                current = map
                    .get(segment)
                    .ok_or_else(|| format!("field `{segment}` not found in `{{{{{expr}}}}}`"))?;
            }
            Value::Array(items) => {
                let index = segment
                    .parse::<usize>()
                    .map_err(|_| format!("expected array index `{segment}` in `{{{{{expr}}}}}`"))?;
                current = items.get(index).ok_or_else(|| {
                    format!("array index `{index}` out of bounds in `{{{{{expr}}}}}`")
                })?;
            }
            _ => {
                return Err(format!(
                    "cannot traverse field `{segment}` on non-container in `{{{{{expr}}}}}`"
                ));
            }
        }
    }
    Ok(current.clone())
}

fn value_to_inline_text(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Ok("null".to_owned()),
        Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(value).map_err(|err| err.to_string())
        }
    }
}
