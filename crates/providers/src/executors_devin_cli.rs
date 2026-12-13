#![forbid(unsafe_code)]

use serde_json::{Map, Value};

const MCP_TOOL_PREFIX: &str = "mcp_";

/// A JSON-RPC request line for the Devin ACP stdio bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcRequest {
    pub method: String,
    pub params: String,
    /// JS `id !== undefined`; a JSON `null` counts as present.
    pub id: Option<String>,
}

impl RpcRequest {
    /// Build from request-body JSON, preserving V8 `JSON.stringify` shape.
    pub fn new(method: &Value, params: &Value, id: Option<&Value>) -> Result<Self, String> {
        Ok(Self {
            method: stringify(method)?,
            params: stringify(params)?,
            id: id.filter(|v| !is_undef(v)).map(stringify).transpose()?,
        })
    }

    /// The newline-terminated ACP request line.
    pub fn to_line(&self) -> String {
        let mut out = format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":{},\"params\":{}",
            self.method, self.params
        );
        if let Some(id) = &self.id {
            out.push_str(",\"id\":");
            out.push_str(id);
        }
        out.push_str("}\n");
        out
    }
}

/// `rpc` (`devin-cli.js:68`) over plain request-body JSON.
pub fn rpc(method: &Value, params: &Value, id: Option<&Value>) -> Result<String, String> {
    RpcRequest::new(method, params, id).map(|r| r.to_line())
}

/// `toMcpToolName` (`devin-cli.js:119`) over plain JSON; `None` is JS
/// `undefined`, modeled as a receiver TypeError.
pub fn to_mcp_tool_name(name: Option<&Value>) -> Result<String, String> {
    let s = require_string(name, "name", "startsWith")?;
    if s.starts_with(MCP_TOOL_PREFIX) {
        Ok(s.to_string())
    } else {
        Ok(format!("{MCP_TOOL_PREFIX}{s}"))
    }
}

/// `fromMcpToolName` (`devin-cli.js:122`) over plain JSON.
pub fn from_mcp_tool_name(name: Option<&Value>) -> Result<String, String> {
    let s = require_string(name, "name", "startsWith")?;
    Ok(s.strip_prefix(MCP_TOOL_PREFIX).unwrap_or(s).to_string())
}

/// The tool ids discovered while walking assistant messages, in insertion
/// order; a repeated id replaces its name (JS `Map.set`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ToolIdIndex(Vec<(Value, String)>);

impl ToolIdIndex {
    pub fn set(&mut self, id: &Value, name: &str) -> Result<(), String> {
        let mcp = to_mcp_tool_name(Some(&Value::String(name.to_string())))?;
        if let Some(entry) = self.0.iter_mut().find(|(key, _)| same_key(key, id)) {
            entry.1 = mcp;
        } else {
            self.0.push((id.clone(), mcp));
        }
        Ok(())
    }

    pub fn get(&self, id: &Value) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| same_key(key, id))
            .map(|(_, name)| name.as_str())
    }
}

/// Tool results keyed by MCP tool name — the JS `results` plain object.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClientToolResults(Map<String, Value>);

impl ClientToolResults {
    pub fn insert(&mut self, name: &str, content: Value) {
        self.0.insert(name.to_string(), content);
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }
}

/// `extractClientToolResults` (`devin-cli.js:152`) over plain JSON messages.
pub fn extract_client_tool_results(messages: &Value) -> Result<ClientToolResults, String> {
    let mut ids = ToolIdIndex::default();
    let mut results = ClientToolResults::default();
    for m in iterate(messages, "messages")? {
        if matches!(m, Value::Null) {
            continue; // m?.role
        }
        let role = prop(&m, "role");
        if strict_eq(role, "assistant") {
            if let Some(Value::Array(calls)) = prop(&m, "tool_calls") {
                for tc in calls {
                    if matches!(tc, Value::Null) {
                        continue; // tc?.function?.name || tc?.name
                    }
                    let name = first_truthy(&[
                        prop(tc, "function").and_then(|f| prop(f, "name")),
                        prop(tc, "name"),
                    ]);
                    if let (Some(id), Some(name)) = (first_truthy(&[prop(tc, "id")]), name)
                        && let Some(name) = name.as_str()
                    {
                        ids.set(id, name)?;
                    }
                }
            }
            if let Some(Value::Array(content)) = prop(&m, "content") {
                for block in content {
                    if strict_eq(prop(block, "type"), "tool_use")
                        && let (Some(id), Some(name)) = (
                            first_truthy(&[prop(block, "id")]),
                            first_truthy(&[prop(block, "name")]),
                        )
                        && let Some(name) = name.as_str()
                    {
                        ids.set(id, name)?;
                    }
                }
            }
        }
        if strict_eq(role, "tool")
            && let Some(id) = first_truthy(&[prop(&m, "tool_call_id")])
            && let Some(name) = ids.get(id)
        {
            results.insert(name, content_string_or_json(prop(&m, "content"))?);
        }
        if strict_eq(role, "user")
            && let Some(Value::Array(content)) = prop(&m, "content")
        {
            for block in content {
                if strict_eq(prop(block, "type"), "tool_result")
                    && let Some(id) = first_truthy(&[prop(block, "tool_use_id")])
                    && let Some(name) = ids.get(id)
                {
                    results.insert(name, content_string_or_json(prop(block, "content"))?);
                }
            }
        }
    }
    Ok(results)
}

/// `[System]` / `[Assistant]` / `[Tool]` / `[User]` prompt section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSection {
    pub label: &'static str,
    pub text: String,
}

impl PromptSection {
    pub fn render(&self) -> String {
        format!("[{}]\n{}", self.label, self.text)
    }
}

/// `buildPromptText` (`devin-cli.js:252`) over plain JSON messages.
pub fn build_prompt_text(messages: &Value) -> Result<String, String> {
    let mut sections = Vec::new();
    for m in iterate(messages, "messages")? {
        prop_or_type_error(&m, "role")?;
        let role = first_truthy(&[prop(&m, "role")])
            .map(js_string)
            .unwrap_or_else(|| "user".to_string());
        let mut text = message_text(&m, &role)?;
        if text.trim().is_empty() {
            continue;
        }
        let label = match role.as_str() {
            "system" => "System",
            "assistant" => "Assistant",
            "tool" => "Tool",
            _ => "User",
        };
        sections.push(PromptSection {
            label,
            text: std::mem::take(&mut text),
        });
    }
    let joined = sections
        .iter()
        .map(PromptSection::render)
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(if joined.is_empty() {
        "(empty)".to_string()
    } else {
        joined
    })
}

/// `extractResultText` (`devin-cli.js:752`) — first string of
/// `content` / `text` / `message.content`, else the joined assistant
/// contents of `messages`, else `""`.
pub fn extract_result_text(result: Option<&Value>) -> Result<String, String> {
    let result = match result {
        Some(v @ Value::Object(_)) => v,
        Some(Value::Null) => {
            return Err("Cannot read properties of null (reading 'content')".into());
        }
        None => return Err("Cannot read properties of undefined (reading 'content')".into()),
        Some(primitive) => primitive, // JS boxes primitives; property reads yield undefined
    };
    for key in ["content", "text"] {
        if let Some(v) = prop(result, key)
            && let Value::String(s) = v
        {
            return Ok(s.clone());
        }
    }
    if let Some(msg) = prop(result, "message")
        && !is_falsy(msg)
        && let Some(Value::String(s)) = prop(msg, "content")
    {
        return Ok(s.clone());
    }
    if let Some(Value::Array(msgs)) = prop(result, "messages") {
        let mut parts = Vec::new();
        for m in msgs {
            prop_or_type_error(m, "role")?;
            if strict_eq(prop(m, "role"), "assistant") {
                let content = first_truthy(&[prop(m, "content")])
                    .map(js_string)
                    .unwrap_or_default();
                parts.push(content);
            }
        }
        return Ok(parts.join("\n"));
    }
    Ok(String::new())
}

// ─── Plain-JSON semantics (the JS-semantics scaffold stays in `port.rs`) ───

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None, // JS primitives box; no own property of interest
    }
}

fn prop_or_type_error<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match v {
        Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
        v => Ok(prop(v, key)),
    }
}

fn is_undef(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

fn is_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64().is_none_or(|n| n == 0.0 || n.is_nan()),
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

fn require_string<'a>(v: Option<&'a Value>, name: &str, method: &str) -> Result<&'a str, String> {
    match v {
        None => Err(format!(
            "Cannot read properties of undefined (reading '{method}')"
        )),
        Some(Value::Null) => Err(format!(
            "Cannot read properties of null (reading '{method}')"
        )),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(format!("{name}.{method} is not a function")),
    }
}

fn strict_eq(v: Option<&Value>, s: &str) -> bool {
    v.and_then(Value::as_str) == Some(s)
}

fn first_truthy<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().flatten().copied().find(|v| !is_falsy(v))
}

fn same_key(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        _ => false,
    }
}

fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn content_string_or_json(content: Option<&Value>) -> Result<Value, String> {
    match content {
        Some(Value::String(s)) => Ok(Value::String(s.clone())),
        other => Ok(Value::String(stringify(
            other
                .filter(|v| !matches!(v, Value::Null))
                .unwrap_or(&Value::String(String::new())),
        )?)),
    }
}

fn iterate(v: &Value, label: &str) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(items) => Ok(items.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        _ => Err(format!("{label} is not iterable")),
    }
}

/// V8 `JSON.stringify` over plain JSON, with insertion order from
/// `preserve_order` and exact number/string escaping.
fn stringify(v: &Value) -> Result<String, String> {
    match v {
        Value::Array(items) => Ok(format!(
            "[{}]",
            items
                .iter()
                .map(stringify)
                .collect::<Result<Vec<_>, _>>()?
                .join(",")
        )),
        Value::Object(o) => Ok(format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| Ok(format!("{}:{}", quote(k), stringify(v)?)))
                .collect::<Result<Vec<_>, String>>()?
                .join(",")
        )),
        Value::String(s) => Ok(quote(s)),
        Value::Null => Ok("null".into()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(js_values::js::number_to_string(
            n.as_f64().unwrap_or(f64::NAN),
        )),
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{09}' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < '\u{20}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn message_text(m: &Value, role: &str) -> Result<String, String> {
    let mut text = String::new();
    match prop(m, "content") {
        Some(Value::String(s)) => text.push_str(s),
        Some(Value::Array(parts)) => {
            for p in parts {
                if matches!(p, Value::Null) || !matches!(p, Value::Object(_)) {
                    continue;
                }
                if strict_eq(prop(p, "type"), "text") {
                    text.push_str(
                        &first_truthy(&[prop(p, "text")])
                            .map(js_string)
                            .unwrap_or_default(),
                    );
                } else if strict_eq(prop(p, "type"), "tool_use") {
                    let name = prop(p, "name")
                        .map(js_string)
                        .unwrap_or_else(|| "undefined".into());
                    let id = prop(p, "id")
                        .map(js_string)
                        .unwrap_or_else(|| "undefined".into());
                    let input = stringify(
                        prop(p, "input")
                            .filter(|v| !matches!(v, Value::Null))
                            .unwrap_or(&Value::Object(Map::new())),
                    )?;
                    text.push_str(&format!("\n[Tool call {name} id={id}]\n{input}\n"));
                } else if strict_eq(prop(p, "type"), "tool_result") {
                    let c = content_string_or_json(prop(p, "content"))?;
                    let c = c
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| js_string(&c));
                    let id = prop(p, "tool_use_id")
                        .map(js_string)
                        .unwrap_or_else(|| "undefined".into());
                    text.push_str(&format!("\n[Tool result id={id}]\n{c}\n"));
                }
            }
        }
        _ => {}
    }
    if role == "assistant"
        && let Some(Value::Array(calls)) = prop(m, "tool_calls")
        && !calls.is_empty()
    {
        let mut parts = Vec::new();
        for tc in calls {
            prop_or_type_error(tc, "function")?;
            let name = first_truthy(&[
                prop(tc, "function").and_then(|f| prop(f, "name")),
                prop(tc, "name"),
            ])
            .map(js_string)
            .unwrap_or_else(|| "tool".into());
            let empty = Value::Object(Map::new());
            let args = first_truthy(&[
                prop(tc, "function").and_then(|f| prop(f, "arguments")),
                prop(tc, "arguments"),
            ])
            .unwrap_or(&empty);
            let arg_str = match args {
                Value::String(s) => s.clone(),
                other => stringify(other)?,
            };
            let id = prop(tc, "id")
                .map(js_string)
                .unwrap_or_else(|| "undefined".into());
            parts.push(format!("[Tool call {name} id={id}]\n{arg_str}"));
        }
        let mut segments = Vec::new();
        if !text.is_empty() {
            segments.push(std::mem::take(&mut text));
        }
        segments.extend(parts);
        text = segments.join("\n\n");
    }
    if role == "tool" {
        let c = match prop(m, "content") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => stringify(other)?,
            None => stringify(&Value::String(String::new()))?,
        };
        let id = first_truthy(&[prop(m, "tool_call_id")])
            .map(js_string)
            .unwrap_or_default();
        text = format!("[Tool result id={id}]\n{c}");
    }
    Ok(text)
}

// ---- ported engine section ----
use js_values::js::{
    is_undef as is_undef_engine, js_is_string, js_iterate, js_stringify, js_to_string,
    js_to_string_opt, js_trim, js_truthy, nullish, prop as prop_engine,
    same_key as same_key_engine, strict_eq_str, string_text,
};
use serde_json::json;

fn results_set(results: &mut serde_json::Map<String, Value>, key: &str, val: Value) {
    results.insert(key.to_string(), val);
}

// ─── Ports ──────────────────────────────────────────────────────────────────

/// Port of `rpc` (`devin-cli.js:68`).
pub fn rpc_value(
    method: serde_json::Value,
    params: serde_json::Value,
    id: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // { jsonrpc: "2.0", method, params } — undefined-valued keys are dropped
    // by JSON.stringify; `id` is only added when !== undefined.
    let mut out = String::from("{\"jsonrpc\":\"2.0\"");
    if let Some(s) = js_stringify(&method)? {
        out.push_str(",\"method\":");
        out.push_str(&s);
    }
    if let Some(s) = js_stringify(&params)? {
        out.push_str(",\"params\":");
        out.push_str(&s);
    }
    if !is_undef_engine(&id)
        && let Some(s) = js_stringify(&id)?
    {
        out.push_str(",\"id\":");
        out.push_str(&s);
    }
    out.push_str("}\n");
    Ok(Value::String(out))
}

/// Port of `toMcpToolName` (`devin-cli.js:119`).
pub fn to_mcp_tool_name_value(name: serde_json::Value) -> Result<serde_json::Value, String> {
    const PREFIX: &str = "mcp_";
    if name.is_null() {
        return Err("Cannot read properties of null (reading 'startsWith')".into());
    }
    if is_undef_engine(&name) {
        return Err("Cannot read properties of undefined (reading 'startsWith')".into());
    }
    let Some(units) = (if js_is_string(&name) {
        js_values::js::string_units(&name)
    } else {
        None
    }) else {
        return Err("name.startsWith is not a function".into());
    };
    let prefix_units = js_values::utf16::units(PREFIX);
    if units.starts_with(&prefix_units) {
        return Ok(name);
    }
    let mut joined = prefix_units;
    joined.extend_from_slice(&units);
    Ok(js_values::js::utf16_string(&joined))
}

/// Port of `fromMcpToolName` (`devin-cli.js:122`).
pub fn from_mcp_tool_name_value(name: serde_json::Value) -> Result<serde_json::Value, String> {
    const PREFIX: &str = "mcp_";
    if name.is_null() {
        return Err("Cannot read properties of null (reading 'startsWith')".into());
    }
    if is_undef_engine(&name) {
        return Err("Cannot read properties of undefined (reading 'startsWith')".into());
    }
    let Some(units) = (if js_is_string(&name) {
        js_values::js::string_units(&name)
    } else {
        None
    }) else {
        return Err("name.startsWith is not a function".into());
    };
    let prefix_units = js_values::utf16::units(PREFIX);
    if units.starts_with(&prefix_units) {
        return Ok(js_values::js::utf16_string(&units[prefix_units.len()..]));
    }
    Ok(name)
}

/// `mcpName` result-object insert: `results[mcpName] = v` on a plain object.
/// Port of `extractClientToolResults` (`devin-cli.js:152`).
pub fn extract_client_tool_results_value(
    messages: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let items = js_iterate(&messages)?;
    // idToMcpName: JS Map, insertion order, SameValueZero keys.
    let mut id_to_mcp: Vec<(Value, Value)> = Vec::new();
    let mut results = Map::new();

    for m in &items {
        // m?.role — primitives box, null/undefined throw.
        if matches!(m, Value::Null) || is_undef_engine(m) {
            // `m?.` optional chaining: null/undefined short-circuit, no throw.
            continue;
        }
        let role = prop_engine(m, "role");
        let is_assistant = strict_eq_str(role, "assistant");
        let is_tool = strict_eq_str(role, "tool");
        let is_user = strict_eq_str(role, "user");

        if is_assistant {
            if let Some(Value::Array(tool_calls)) = prop_engine(m, "tool_calls") {
                for tc in tool_calls {
                    if matches!(tc, Value::Null) || is_undef_engine(tc) {
                        continue; // tc?.function?.name — optional chain
                    }
                    // tc?.function?.name || tc?.name
                    let fname = prop_engine(tc, "function").and_then(|f| prop_engine(f, "name"));
                    let tname = prop_engine(tc, "name");
                    let name = match fname {
                        Some(v) if js_truthy(v) => v,
                        _ => match tname {
                            Some(v) if js_truthy(v) => v,
                            _ => continue,
                        },
                    };
                    let id = prop_engine(tc, "id");
                    if let Some(idv) = id
                        && js_truthy(idv)
                    {
                        // toMcpToolName(name) may throw — propagate.
                        let mcp = to_mcp_tool_name_value(name.clone())?;
                        // Map.set — replace existing key.
                        if let Some(existing) =
                            id_to_mcp.iter_mut().find(|(k, _)| same_key_engine(k, idv))
                        {
                            existing.1 = mcp;
                        } else {
                            id_to_mcp.push((idv.clone(), mcp));
                        }
                    }
                }
            }
            // Claude-style tool_use blocks in content
            if let Some(Value::Array(content)) = prop_engine(m, "content") {
                for b in content {
                    if matches!(b, Value::Null) || is_undef_engine(b) {
                        continue;
                    }
                    if strict_eq_str(prop_engine(b, "type"), "tool_use") {
                        let bid = prop_engine(b, "id");
                        let bname = prop_engine(b, "name");
                        if let (Some(idv), Some(namev)) = (bid, bname)
                            && js_truthy(idv)
                            && js_truthy(namev)
                        {
                            let mcp = to_mcp_tool_name_value(namev.clone())?;
                            if let Some(existing) =
                                id_to_mcp.iter_mut().find(|(k, _)| same_key_engine(k, idv))
                            {
                                existing.1 = mcp;
                            } else {
                                id_to_mcp.push((idv.clone(), mcp));
                            }
                        }
                    }
                }
            }
        }
        if is_tool
            && let Some(tcid) = prop_engine(m, "tool_call_id")
            && js_truthy(tcid)
            && let Some((_, mcp)) = id_to_mcp.iter().find(|(k, _)| same_key_engine(k, tcid))
            && let Some(key) = string_text(mcp)
        {
            let val = content_string_or_json(prop_engine(m, "content"))?;
            results_set(&mut results, &key, val);
        }
        if is_user && let Some(Value::Array(content)) = prop_engine(m, "content") {
            for b in content {
                if matches!(b, Value::Null) || is_undef_engine(b) {
                    continue;
                }
                if strict_eq_str(prop_engine(b, "type"), "tool_result")
                    && let Some(tuid) = prop_engine(b, "tool_use_id")
                    && js_truthy(tuid)
                    && let Some((_, mcp)) = id_to_mcp.iter().find(|(k, _)| same_key_engine(k, tuid))
                    && let Some(key) = string_text(mcp)
                {
                    let val = content_string_or_json(prop_engine(b, "content"))?;
                    results_set(&mut results, &key, val);
                }
            }
        }
    }
    Ok(Value::Object(results))
}

/// Port of `buildPromptText` (`devin-cli.js:252`).
pub fn build_prompt_text_value(messages: serde_json::Value) -> Result<serde_json::Value, String> {
    let items = js_iterate(&messages)?;
    let mut lines: Vec<String> = Vec::new();

    for m in &items {
        // m.role — null/undefined m throws (for..of can yield them).
        if matches!(m, Value::Null) || is_undef_engine(m) {
            return Err(format!(
                "Cannot read properties of {} (reading 'role')",
                if matches!(m, Value::Null) {
                    "null"
                } else {
                    "undefined"
                }
            ));
        }
        let role_raw = prop_engine(m, "role");
        let role = match role_raw {
            Some(v) if js_truthy(v) => js_to_string(v),
            _ => "user".to_string(),
        };
        let role: &str = &role;

        let mut text = String::new();
        let content = prop_engine(m, "content");
        if let Some(c) = content {
            if js_is_string(c) {
                text = string_text(c).unwrap_or_default();
            } else if let Value::Array(parts) = c {
                for p in parts {
                    if matches!(p, Value::Null) || is_undef_engine(p) {
                        continue;
                    }
                    if !matches!(p, Value::Object(_)) {
                        continue; // typeof p !== "object" (arrays ARE objects)
                    }
                    if strict_eq_str(prop_engine(p, "type"), "text") {
                        let t = prop_engine(p, "text");
                        let s = match t {
                            Some(v) if js_truthy(v) => js_to_string(v),
                            _ => String::new(),
                        };
                        text.push_str(&s);
                    } else if strict_eq_str(prop_engine(p, "type"), "tool_use") {
                        let name = js_to_string_opt(prop_engine(p, "name"));
                        let id = js_to_string_opt(prop_engine(p, "id"));
                        let input = js_stringify(nullish(prop_engine(p, "input"), &json!({})))?
                            .unwrap_or_else(|| "null".into());
                        text.push_str(&format!("\n[Tool call {} id={}]\n{}\n", name, id, input));
                    } else if strict_eq_str(prop_engine(p, "type"), "tool_result") {
                        let cval = prop_engine(p, "content");
                        let c = content_string_or_json(cval)?;
                        let c = match c {
                            Value::String(s) => s,
                            other => js_to_string(&other),
                        };
                        let tuid = js_to_string_opt(prop_engine(p, "tool_use_id"));
                        text.push_str(&format!("\n[Tool result id={}]\n{}\n", tuid, c));
                    }
                }
            }
        }

        // OpenAI tool_calls on assistant messages
        if role == "assistant"
            && let Some(Value::Array(tool_calls)) = prop_engine(m, "tool_calls")
            && !tool_calls.is_empty()
        {
            let mut parts: Vec<String> = Vec::new();
            for tc in tool_calls {
                // `tc.function?.name` — tc itself is NOT optional-chained:
                // null/undefined tc throws reading 'function'.
                if matches!(tc, Value::Null) || is_undef_engine(tc) {
                    return Err(format!(
                        "Cannot read properties of {} (reading 'function')",
                        if matches!(tc, Value::Null) {
                            "null"
                        } else {
                            "undefined"
                        }
                    ));
                }
                // tc.function?.name || tc.name || "tool"
                let name = {
                    let f = prop_engine(tc, "function");
                    let fn_name = f.and_then(|fv| prop_engine(fv, "name"));
                    let t_name = prop_engine(tc, "name");
                    let v = match fn_name {
                        Some(v) if js_truthy(v) => Some(v),
                        _ => match t_name {
                            Some(v) if js_truthy(v) => Some(v),
                            _ => None,
                        },
                    };
                    v.map(js_to_string).unwrap_or_else(|| "tool".to_string())
                };
                // tc.function?.arguments ?? tc.arguments ?? {}
                let args = {
                    let f = prop_engine(tc, "function");
                    let fargs = f.and_then(|fv| prop_engine(fv, "arguments"));
                    let targs = prop_engine(tc, "arguments");
                    match fargs {
                        Some(v) if !matches!(v, Value::Null) && !is_undef_engine(v) => v,
                        _ => match targs {
                            Some(v) if !matches!(v, Value::Null) && !is_undef_engine(v) => v,
                            _ => &json!({}),
                        },
                    }
                };
                let arg_str = if js_is_string(args) {
                    string_text(args).unwrap_or_default()
                } else {
                    js_stringify(args)?.unwrap_or_else(|| "null".into())
                };
                let id = js_to_string_opt(prop_engine(tc, "id"));
                parts.push(format!("[Tool call {} id={}]\n{}", name, id, arg_str));
            }
            // [text, ...parts].filter(Boolean).join("\n\n")
            let mut segs: Vec<String> = Vec::new();
            if !text.is_empty() {
                segs.push(std::mem::take(&mut text));
            }
            segs.extend(parts);
            text = segs.join("\n\n");
        }

        // OpenAI role=tool messages
        if role == "tool" {
            let cval = prop_engine(m, "content");
            let c = match cval {
                Some(cv) if js_is_string(cv) => string_text(cv).unwrap_or_default(),
                Some(cv) => js_stringify(cv)?.unwrap_or_else(|| "null".into()),
                None => {
                    js_stringify(&Value::String(String::new()))?.unwrap_or_else(|| "null".into())
                }
            };
            let tcid = match prop_engine(m, "tool_call_id") {
                Some(v) if js_truthy(v) => js_to_string(v),
                _ => String::new(),
            };
            text = format!("[Tool result id={}]\n{}", tcid, c);
        }

        if js_trim(&text).is_empty() {
            continue;
        }
        if role == "system" {
            lines.push(format!("[System]\n{}", text));
        } else if role == "assistant" {
            lines.push(format!("[Assistant]\n{}", text));
        } else if role == "tool" {
            lines.push(format!("[Tool]\n{}", text));
        } else {
            lines.push(format!("[User]\n{}", text));
        }
    }

    let joined = lines.join("\n\n");
    Ok(Value::String(if joined.is_empty() {
        "(empty)".to_string()
    } else {
        joined
    }))
}

/// Port of `extractResultText` (`devin-cli.js:828`).
pub fn extract_result_text_value(result: serde_json::Value) -> Result<serde_json::Value, String> {
    if matches!(result, Value::Null) || is_undef_engine(&result) {
        return Err(format!(
            "Cannot read properties of {} (reading 'content')",
            if matches!(result, Value::Null) {
                "null"
            } else {
                "undefined"
            }
        ));
    }
    // typeof result.content === "string"
    if let Some(c) = prop_engine(&result, "content")
        && js_is_string(c)
    {
        return Ok(c.clone());
    }
    if let Some(t) = prop_engine(&result, "text")
        && js_is_string(t)
    {
        return Ok(t.clone());
    }
    // const msg = result.message; msg && typeof msg.content === "string"
    if let Some(msg) = prop_engine(&result, "message")
        && js_truthy(msg)
        && let Some(mc) = prop_engine(msg, "content")
        && js_is_string(mc)
    {
        return Ok(mc.clone());
    }
    if let Some(Value::Array(msgs)) = prop_engine(&result, "messages") {
        let mut parts: Vec<String> = Vec::new();
        for m in msgs {
            if matches!(m, Value::Null) || is_undef_engine(m) {
                return Err(format!(
                    "Cannot read properties of {} (reading 'role')",
                    if matches!(m, Value::Null) {
                        "null"
                    } else {
                        "undefined"
                    }
                ));
            }
            if strict_eq_str(prop_engine(m, "role"), "assistant") {
                let content = prop_engine(m, "content");
                let s = match content {
                    Some(v) if js_truthy(v) => js_to_string(v),
                    _ => String::new(),
                };
                parts.push(s);
            }
        }
        return Ok(Value::String(parts.join("\n")));
    }
    Ok(Value::String(String::new()))
}
