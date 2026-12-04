//! Declarative assertion evaluation.
//!
//! Source: ref-bruno/packages/bruno-js/src/runtime/assert-runtime.js
//! (operators, RHS literal typing in evaluateJsTemplateLiteral /
//! evaluateRhsOperand, chai-based comparison semantics) and
//! ref-bruno/packages/bruno-js/src/utils.js (createResponseParser).
//!
//! The original evaluates LHS/RHS with a JS engine. This implementation
//! covers the path-expression subset (`res.status`, `res.body.a.b[0]`,
//! `res.headers.x`, `$res...`, bare variable names, trailing `.toString()`);
//! anything else fails the assertion with an explanatory error, which is
//! the v1 boundary of the JS wall (see docs/SPEC.md section 7).

use crate::interp::{value_to_string, VarContext};
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct AssertionResult {
    pub uid: String,
    pub lhs_expr: String,
    pub rhs_expr: String,
    pub rhs_operand: String,
    pub operator: String,
    pub status: String, // pass | fail
    pub error: Option<String>,
}

impl AssertionResult {
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("uid".into(), json!(self.uid));
        obj.insert("lhsExpr".into(), json!(self.lhs_expr));
        obj.insert("rhsExpr".into(), json!(self.rhs_expr));
        obj.insert("rhsOperand".into(), json!(self.rhs_operand));
        obj.insert("operator".into(), json!(self.operator));
        obj.insert("status".into(), json!(self.status));
        if let Some(e) = &self.error {
            obj.insert("error".into(), json!(e));
        }
        Value::Object(obj)
    }
}

/// A JS-ish value: None represents `undefined` (distinct from JSON null).
pub type JsValue = Option<Value>;

pub struct ResponseInfo {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>, // names lowercased
    pub body: Value,
    pub response_time_ms: u64,
}

pub struct RequestInfo {
    pub method: String,
    pub url: String,
}

const OPERATORS: [&str; 28] = [
    "eq", "neq", "gt", "gte", "lt", "lte", "in", "notIn", "contains", "notContains", "length",
    "matches", "notMatches", "startsWith", "endsWith", "between", "isEmpty", "isNotEmpty",
    "isNull", "isUndefined", "isDefined", "isTruthy", "isFalsy", "isJson", "isNumber", "isString",
    "isBoolean", "isArray",
];

const UNARY: [&str; 12] = [
    "isEmpty", "isNotEmpty", "isNull", "isUndefined", "isDefined", "isTruthy", "isFalsy", "isJson",
    "isNumber", "isString", "isBoolean", "isArray",
];

/// parseAssertionOperator from assert-runtime.js
pub fn parse_operator(rhs: &str) -> (String, String) {
    let trimmed = rhs.trim();
    if trimmed.is_empty() {
        return ("eq".to_string(), rhs.to_string());
    }
    let mut parts = trimmed.splitn(2, ' ');
    let first = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").to_string();
    // note: original splits on single space then joins the rest with ' ',
    // which is equivalent to splitn(2) here for the operand value
    if UNARY.contains(&first) {
        return (first.to_string(), String::new());
    }
    if OPERATORS.contains(&first) {
        return (first.to_string(), rest.trim_start().to_string());
    }
    ("eq".to_string(), trimmed.to_string())
}

/// evaluateJsTemplateLiteral from bruno-js/src/utils.js:
/// true/false/null/undefined literals, quoted strings, numbers, otherwise
/// the (interpolated) string itself.
pub fn parse_rhs_literal(s: &str, ctx: &VarContext) -> JsValue {
    let interpolated = ctx.interpolate(s);
    let t = interpolated.trim();
    match t {
        "true" => return Some(json!(true)),
        "false" => return Some(json!(false)),
        "null" => return Some(Value::Null),
        "undefined" => return None,
        _ => {}
    }
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        return Some(json!(t[1..t.len() - 1].to_string()));
    }
    if let Some(n) = parse_js_number(t) {
        return Some(n);
    }
    Some(json!(t.to_string()))
}

fn parse_js_number(t: &str) -> Option<Value> {
    if t.is_empty() {
        return None;
    }
    // JS Number(): the whole string must be numeric
    let n: f64 = t.parse().ok()?;
    if !n.is_finite() {
        return None;
    }
    if n > 9_007_199_254_740_991.0 {
        return None; // original keeps oversized numbers as strings
    }
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Some(json!(n as i64))
    } else {
        serde_json::Number::from_f64(n).map(Value::Number)
    }
}

/// Parse a property path after the root: `.a.b[0]["c"]` segments.
fn parse_path(expr: &str) -> Result<Vec<String>, String> {
    let mut segs = Vec::new();
    let bytes = expr.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                    i += 1;
                }
                let seg = &expr[start..i];
                if seg.is_empty() {
                    return Err(format!("invalid path: {expr}"));
                }
                segs.push(seg.to_string());
            }
            b'[' => {
                i += 1;
                if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let q = bytes[i];
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != q {
                        i += 1;
                    }
                    segs.push(expr[start..i].to_string());
                    i += 1; // closing quote
                    if i < bytes.len() && bytes[i] == b']' {
                        i += 1;
                    }
                } else {
                    let start = i;
                    while i < bytes.len() && bytes[i] != b']' {
                        i += 1;
                    }
                    segs.push(expr[start..i].trim().to_string());
                    i += 1; // ']'
                }
            }
            _ => return Err(format!("unsupported expression syntax: {expr}")),
        }
    }
    Ok(segs)
}

fn walk_path(mut cur: JsValue, segs: &[String]) -> JsValue {
    for seg in segs {
        let v = cur?;
        cur = match &v {
            Value::Object(map) => map.get(seg).cloned(),
            Value::Array(arr) => seg
                .parse::<usize>()
                .ok()
                .and_then(|idx| arr.get(idx).cloned()),
            _ => None,
        };
    }
    cur
}

/// Evaluate an LHS expression within the supported subset.
pub fn eval_lhs(expr: &str, req: &RequestInfo, res: &ResponseInfo, ctx: &VarContext) -> Result<JsValue, String> {
    let expr = expr.trim();
    let (expr, to_string) = match expr.strip_suffix(".toString()") {
        Some(stripped) => (stripped, true),
        None => (expr, false),
    };
    let result = eval_lhs_inner(expr, req, res, ctx)?;
    if to_string {
        return Ok(match result {
            None => None,
            Some(v) => Some(json!(js_display(&v))),
        });
    }
    Ok(result)
}

fn eval_lhs_inner(expr: &str, req: &RequestInfo, res: &ResponseInfo, ctx: &VarContext) -> Result<JsValue, String> {
    // $res.* is the legacy/query form of res.*
    let expr = expr.strip_prefix('$').unwrap_or(expr);

    if expr == "res.status" {
        return Ok(Some(json!(res.status)));
    }
    if expr == "res.statusText" {
        return Ok(Some(json!(res.status_text.clone())));
    }
    if expr == "res.responseTime" {
        return Ok(Some(json!(res.response_time_ms)));
    }
    if expr == "res.body" {
        return Ok(Some(res.body.clone()));
    }
    if let Some(rest) = expr.strip_prefix("res.body") {
        let segs = parse_path(rest)?;
        return Ok(walk_path(Some(res.body.clone()), &segs));
    }
    if expr == "res.headers" {
        let mut map = serde_json::Map::new();
        for (k, v) in &res.headers {
            map.insert(k.clone(), json!(v));
        }
        return Ok(Some(Value::Object(map)));
    }
    if let Some(rest) = expr.strip_prefix("res.headers") {
        let segs = parse_path(rest)?;
        if segs.len() == 1 {
            let name = segs[0].to_lowercase();
            let found = res
                .headers
                .iter()
                .rev()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| json!(v.clone()));
            return Ok(found);
        }
        return Err(format!("unsupported expression: {expr}"));
    }
    if expr == "req.method" {
        return Ok(Some(json!(req.method.clone())));
    }
    if expr == "req.url" {
        return Ok(Some(json!(req.url.clone())));
    }
    if expr.starts_with("res.") || expr.starts_with("req.") {
        return Err(format!("unsupported expression: {expr}"));
    }
    // Bare variable name
    if !expr.is_empty()
        && expr
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
        && !expr.contains("()")
    {
        return Ok(ctx.resolve(expr).map(|s| json!(s)));
    }
    Err(format!("unsupported expression (requires JS): {expr}"))
}

/// Display a value the way chai's inspect roughly would, for error messages.
pub fn js_display(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{s}'"),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

fn js_deep_equal(a: &JsValue, b: &JsValue) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => value_equal(x, y),
        _ => false,
    }
}

fn value_equal(x: &Value, y: &Value) -> bool {
    match (x, y) {
        (Value::Number(a), Value::Number(b)) => {
            a.as_f64() == b.as_f64()
        }
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Null, Value::Null) => true,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(u, v)| value_equal(u, v))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(k, v)| b.get(k).map(|w| value_equal(v, w)).unwrap_or(false))
        }
        _ => false,
    }
}

fn as_f64(v: &JsValue) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

fn compare(op: &str, lhs: &JsValue, rhs: &JsValue, rhs_list: &[JsValue]) -> Result<(), String> {
    let fail = |msg: String| Err(msg);
    match op {
        "eq" => {
            if js_deep_equal(lhs, rhs) {
                Ok(())
            } else {
                fail(format!(
                    "expected {} to equal {}",
                    lhs.as_ref().map(js_display).unwrap_or_else(|| "undefined".into()),
                    rhs.as_ref().map(js_display).unwrap_or_else(|| "undefined".into())
                ))
            }
        }
        "neq" => {
            if !js_deep_equal(lhs, rhs) {
                Ok(())
            } else {
                fail(format!(
                    "expected {} to not equal {}",
                    lhs.as_ref().map(js_display).unwrap_or_else(|| "undefined".into()),
                    rhs.as_ref().map(js_display).unwrap_or_else(|| "undefined".into())
                ))
            }
        }
        "gt" | "gte" | "lt" | "lte" => {
            let (Some(a), Some(b)) = (as_f64(lhs), as_f64(rhs)) else {
                // string comparison fallback (chai compares strings too)
                if let (Some(Value::String(a)), Some(Value::String(b))) = (lhs, rhs) {
                    let ok = match op {
                        "gt" => a > b,
                        "gte" => a >= b,
                        "lt" => a < b,
                        _ => a <= b,
                    };
                    return if ok {
                        Ok(())
                    } else {
                        fail(format!("expected '{a}' to be {op} '{b}'"))
                    };
                }
                return fail(format!(
                    "expected {} to be comparable with {}",
                    lhs.as_ref().map(js_display).unwrap_or_else(|| "undefined".into()),
                    rhs.as_ref().map(js_display).unwrap_or_else(|| "undefined".into())
                ));
            };
            let ok = match op {
                "gt" => a > b,
                "gte" => a >= b,
                "lt" => a < b,
                _ => a <= b,
            };
            if ok {
                Ok(())
            } else {
                fail(format!("expected {a} to be {op} {b}"))
            }
        }
        "in" => {
            if rhs_list.iter().any(|c| js_deep_equal(lhs, c)) {
                Ok(())
            } else {
                fail("expected value to be one of the given values".into())
            }
        }
        "notIn" => {
            if rhs_list.iter().all(|c| !js_deep_equal(lhs, c)) {
                Ok(())
            } else {
                fail("expected value to not be one of the given values".into())
            }
        }
        "contains" => {
            let ok = match (lhs, rhs) {
                (Some(Value::String(a)), Some(Value::String(b))) => a.contains(b.as_str()),
                (Some(Value::Array(a)), r) => a.iter().any(|u| js_deep_equal(&Some(u.clone()), r)),
                (Some(Value::Object(o)), Some(Value::String(k))) => o.contains_key(k),
                _ => false,
            };
            if ok {
                Ok(())
            } else {
                fail("expected value to include the given value".into())
            }
        }
        "notContains" => {
            let ok = match (lhs, rhs) {
                (Some(Value::String(a)), Some(Value::String(b))) => !a.contains(b.as_str()),
                (Some(Value::Array(a)), r) => !a.iter().any(|u| js_deep_equal(&Some(u.clone()), r)),
                (Some(Value::Object(o)), Some(Value::String(k))) => !o.contains_key(k),
                _ => false,
            };
            if ok {
                Ok(())
            } else {
                fail("expected value to not include the given value".into())
            }
        }
        "length" => {
            let len = match lhs {
                Some(Value::String(s)) => Some(s.chars().count() as f64),
                Some(Value::Array(a)) => Some(a.len() as f64),
                Some(Value::Object(o)) => Some(o.len() as f64),
                _ => None,
            };
            match (len, as_f64(rhs)) {
                (Some(l), Some(r)) if l == r => Ok(()),
                _ => fail(format!("expected length {len:?} to equal {:?}", as_f64(rhs))),
            }
        }
        "matches" | "notMatches" => {
            let (Some(Value::String(a)), Some(Value::String(p))) = (lhs, rhs) else {
                return fail("matches requires a string value and pattern".into());
            };
            let re = regex::Regex::new(p).map_err(|e| format!("invalid regex: {e}"))?;
            let found = re.is_match(a);
            if found == (op == "matches") {
                Ok(())
            } else {
                fail(format!("expected '{a}' to match {p}"))
            }
        }
        "startsWith" | "endsWith" => {
            let (Some(Value::String(a)), Some(Value::String(b))) = (lhs, rhs) else {
                return fail("startsWith/endsWith require string values".into());
            };
            let ok = if op == "startsWith" {
                a.starts_with(b.as_str())
            } else {
                a.ends_with(b.as_str())
            };
            if ok {
                Ok(())
            } else {
                fail(format!("expected '{a}' to {op} '{b}'"))
            }
        }
        "between" => {
            let (Some(a), Some(lo), Some(hi)) = (as_f64(lhs), rhs_list.first().and_then(as_f64_ref), rhs_list.get(1).and_then(as_f64_ref)) else {
                return fail("between requires numeric values".into());
            };
            if a >= lo && a <= hi {
                Ok(())
            } else {
                fail(format!("expected {a} to be within {lo}..{hi}"))
            }
        }
        "isEmpty" => {
            let empty = match lhs {
                Some(Value::String(s)) => s.is_empty(),
                Some(Value::Array(a)) => a.is_empty(),
                Some(Value::Object(o)) => o.is_empty(),
                _ => false,
            };
            if empty {
                Ok(())
            } else {
                fail("expected value to be empty".into())
            }
        }
        "isNotEmpty" => {
            let empty = match lhs {
                Some(Value::String(s)) => s.is_empty(),
                Some(Value::Array(a)) => a.is_empty(),
                Some(Value::Object(o)) => o.is_empty(),
                _ => false,
            };
            if !empty {
                Ok(())
            } else {
                fail("expected value to not be empty".into())
            }
        }
        "isNull" => {
            if matches!(lhs, Some(Value::Null)) {
                Ok(())
            } else {
                fail("expected value to be null".into())
            }
        }
        "isUndefined" => {
            if lhs.is_none() {
                Ok(())
            } else {
                fail("expected value to be undefined".into())
            }
        }
        "isDefined" => {
            if lhs.is_some() {
                Ok(())
            } else {
                fail("expected value to be defined".into())
            }
        }
        "isTruthy" => {
            // chai `.true`: strictly === true (original quirk, see SPEC)
            if matches!(lhs, Some(Value::Bool(true))) {
                Ok(())
            } else {
                fail("expected value to be true".into())
            }
        }
        "isFalsy" => {
            if matches!(lhs, Some(Value::Bool(false))) {
                Ok(())
            } else {
                fail("expected value to be false".into())
            }
        }
        "isJson" => {
            if matches!(lhs, Some(Value::Object(_)) | Some(Value::Array(_))) {
                Ok(())
            } else {
                fail("expected value to be JSON".into())
            }
        }
        "isNumber" => {
            if matches!(lhs, Some(Value::Number(_))) {
                Ok(())
            } else {
                fail("expected value to be a number".into())
            }
        }
        "isString" => {
            if matches!(lhs, Some(Value::String(_))) {
                Ok(())
            } else {
                fail("expected value to be a string".into())
            }
        }
        "isBoolean" => {
            if matches!(lhs, Some(Value::Bool(_))) {
                Ok(())
            } else {
                fail("expected value to be a boolean".into())
            }
        }
        "isArray" => {
            if matches!(lhs, Some(Value::Array(_))) {
                Ok(())
            } else {
                fail("expected value to be an array".into())
            }
        }
        _ => fail(format!("unknown operator: {op}")),
    }
}

fn as_f64_ref(v: &JsValue) -> Option<f64> {
    as_f64(v)
}

/// Evaluate all enabled assertions; mirrors AssertRuntime.runAssertions.
pub fn run_assertions(
    assertions: &[crate::bru::Pair],
    req: &RequestInfo,
    res: &ResponseInfo,
    ctx: &VarContext,
    mut uid_gen: impl FnMut() -> String,
) -> Vec<AssertionResult> {
    let mut results = Vec::new();
    for a in assertions.iter().filter(|a| a.enabled) {
        let lhs_expr = a.name.clone();
        let rhs_expr = a.value_str().to_string();
        let (operator, rhs_operand) = parse_operator(&rhs_expr);

        let outcome: Result<(), String> = (|| {
            let lhs = eval_lhs(&lhs_expr, req, res, ctx)?;
            if UNARY.contains(&operator.as_str()) {
                return compare(&operator, &lhs, &None, &[]);
            }
            if operator == "in" || operator == "notIn" {
                let raw = rhs_operand.trim();
                let raw = if raw.starts_with('[') && raw.ends_with(']') {
                    &raw[1..raw.len() - 1]
                } else {
                    raw
                };
                let list: Vec<JsValue> = raw
                    .split(',')
                    .map(|v| parse_rhs_literal(v.trim(), ctx))
                    .collect();
                return compare(&operator, &lhs, &None, &list);
            }
            if operator == "between" {
                let list: Vec<JsValue> = rhs_operand
                    .split(',')
                    .map(|v| parse_rhs_literal(v.trim(), ctx))
                    .collect();
                return compare(&operator, &lhs, &None, &list);
            }
            let rhs = parse_rhs_literal(&rhs_operand, ctx);
            compare(&operator, &lhs, &rhs, &[])
        })();

        match outcome {
            Ok(()) => results.push(AssertionResult {
                uid: uid_gen(),
                lhs_expr,
                rhs_expr,
                rhs_operand,
                operator,
                status: "pass".to_string(),
                error: None,
            }),
            Err(e) => results.push(AssertionResult {
                uid: uid_gen(),
                lhs_expr,
                rhs_expr,
                rhs_operand,
                operator,
                status: "fail".to_string(),
                error: Some(e),
            }),
        }
    }
    results
}

/// Evaluate a post-response var expression (subset: same LHS evaluator).
pub fn eval_var_expr(expr: &str, req: &RequestInfo, res: &ResponseInfo, ctx: &VarContext) -> Result<JsValue, String> {
    eval_lhs(expr, req, res, ctx)
}

pub fn jsvalue_to_value(v: JsValue) -> Value {
    v.unwrap_or(Value::Null)
}

pub fn display_for_var(v: &Value) -> String {
    value_to_string(v)
}
