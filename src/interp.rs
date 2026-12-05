//! `{{var}}` interpolation.
//!
//! Source: ref-bruno/packages/bruno-cli/src/runner/interpolate-vars.js
//! (precedence) and ref-bruno/packages/bruno-common/src/interpolate
//! (unresolved variables are left in place).

use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct VarContext {
    /// runtime variables (set by post-response vars); typed values
    pub runtime: HashMap<String, Value>,
    /// request variables (vars:pre-request), raw string values
    pub request_vars: HashMap<String, String>,
    /// folder variables (vars:pre-request merged from folder roots)
    pub folder_vars: HashMap<String, String>,
    /// environment variables
    pub env_vars: HashMap<String, String>,
    /// global environment variables (workspace --global-env); the
    /// lowest-priority scope in the original's interpolate-vars.js
    /// merge order ({...globalEnv, ...collectionVars, ...envVars, ...})
    pub global_env_vars: HashMap<String, String>,
    /// name of the loaded global environment, if any
    pub global_env_name: Option<String>,
    /// collection variables (vars:pre-request of collection.bru)
    pub collection_vars: HashMap<String, String>,
    /// process env (real env + collection .env file)
    pub process_env: HashMap<String, String>,
}

pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

impl VarContext {
    /// Resolve one variable name (without braces). `process.env.X` reads the
    /// process environment map. Returns None when unresolved.
    pub fn resolve(&self, name: &str) -> Option<String> {
        self.resolve_depth(name, 0)
    }

    fn resolve_depth(&self, name: &str, depth: usize) -> Option<String> {
        if depth > 10 {
            return None;
        }
        if let Some(rest) = name.strip_prefix("process.env.") {
            return self.process_env.get(rest).cloned();
        }
        if let Some(v) = self.runtime.get(name) {
            return Some(value_to_string(v));
        }
        for map in [
            &self.request_vars,
            &self.folder_vars,
            &self.env_vars,
            &self.collection_vars,
            &self.global_env_vars,
        ] {
            if let Some(raw) = map.get(name) {
                // values may themselves contain {{...}}
                return Some(self.interpolate_depth(raw, depth + 1));
            }
        }
        None
    }

    pub fn interpolate(&self, s: &str) -> String {
        self.interpolate_depth(s, 0)
    }

    fn interpolate_depth(&self, s: &str, depth: usize) -> String {
        if !s.contains("{{") {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out.push_str(&rest[start..]);
                return out;
            };
            let expr = after[..end].trim();
            match self.resolve_depth(expr, depth) {
                Some(v) => out.push_str(&v),
                None => {
                    out.push_str("{{");
                    out.push_str(&after[..end]);
                    out.push_str("}}");
                }
            }
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        out
    }
}

/// Interpolate all values of a JSON value (used for JSON request bodies
/// after parsing).
pub fn interpolate_json(v: &Value, ctx: &VarContext) -> Value {
    match v {
        Value::String(s) => Value::String(ctx.interpolate(s)),
        Value::Array(items) => Value::Array(items.iter().map(|i| interpolate_json(i, ctx)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, val)| (ctx.interpolate(k), interpolate_json(val, ctx)))
                .collect(),
        ),
        other => other.clone(),
    }
}
