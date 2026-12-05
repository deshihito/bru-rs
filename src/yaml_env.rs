//! Loading OpenCollection YAML environment files — the format of
//! workspace global environments (`<workspace>/environments/<name>.yml`),
//! which the original CLI loads for `--global-env` via
//! bruno-filestore's yml `parseEnvironment` + `loadEnvironmentFromFile`
//! (with `extends` inheritance resolved against sibling files).
//!
//! Format (see bruno-filestore parseEnvironment tests):
//! ```yaml
//! name: production
//! extends: base            # optional
//! variables:
//!   - name: host
//!     value: example.com
//!   - name: retries
//!     value: { type: number, data: "3" }
//!   - secret: true
//!     name: api_key
//!   - name: off
//!     value: x
//!     disabled: true
//! ```
//! Enabled entries only; secret variables enter with the string
//! "null", consistent with how the published CLI 1.16.0 resolves
//! environment-file secrets at interpolation time (docs/SPEC.md
//! §9.1; the published CLI has no global environments, so consistency
//! with its env-file behaviour is the spec here). Typed values are
//! coerced the way the original coerces them (number/boolean parsed,
//! object/array data parsed as JSON) and then stringified for the
//! CLI's string variable maps.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

fn scalar_to_string(v: &serde_yaml::Value) -> String {
    match v {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Number(n) => n.to_string(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        serde_yaml::Value::Null => String::new(),
        other => serde_yaml::to_string(other)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
    }
}

fn variable_value(v: &serde_yaml::Value) -> String {
    // Typed value form: { type: number|boolean|object|..., data: "..." }
    if let serde_yaml::Value::Mapping(m) = v {
        let ty = m
            .get(serde_yaml::Value::String("type".into()))
            .and_then(|t| t.as_str())
            .unwrap_or("");
        if let Some(data) = m.get(serde_yaml::Value::String("data".into())) {
            let data_str = scalar_to_string(data);
            return match ty {
                "number" => data_str
                    .parse::<f64>()
                    .map(|n| {
                        if n.fract() == 0.0 && n.abs() < 1e15 {
                            format!("{}", n as i64)
                        } else {
                            format!("{n}")
                        }
                    })
                    .unwrap_or(data_str),
                "boolean" => match data_str.as_str() {
                    "true" => "true".to_string(),
                    "false" => "false".to_string(),
                    _ => data_str,
                },
                _ => data_str,
            };
        }
    }
    scalar_to_string(v)
}

/// Parse one yml environment file into (variables, extends-name).
pub fn parse_yaml_env(content: &str) -> Result<(HashMap<String, String>, Option<String>), String> {
    let doc: serde_yaml::Value =
        serde_yaml::from_str(content).map_err(|e| e.to_string())?;
    let map = doc
        .as_mapping()
        .ok_or_else(|| "environment file is not a YAML mapping".to_string())?;
    let extends = map
        .get(serde_yaml::Value::String("extends".into()))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut vars = HashMap::new();
    if let Some(list) = map
        .get(serde_yaml::Value::String("variables".into()))
        .and_then(|v| v.as_sequence())
    {
        for entry in list {
            let Some(entry) = entry.as_mapping() else { continue };
            let get = |k: &str| entry.get(serde_yaml::Value::String(k.into()));
            let Some(name) = get("name").and_then(|v| v.as_str()) else { continue };
            if get("disabled").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            if get("secret").and_then(|v| v.as_bool()).unwrap_or(false) {
                vars.insert(name.to_string(), "null".to_string());
                continue;
            }
            let value = get("value").map(variable_value).unwrap_or_default();
            vars.insert(name.to_string(), value);
        }
    }
    Ok((vars, extends))
}

/// Load a global environment by name from a workspace environments
/// directory, resolving the `extends` chain (inherited variables
/// first, the child's own variables win). Missing parents and cycles
/// print the original's warnings and keep the variables reached so
/// far (loadEnvironmentFromFile in bruno-cli/src/utils/environment.js).
pub fn load_global_env(dir: &Path, name: &str) -> Result<HashMap<String, String>, String> {
    let mut chain: Vec<(String, HashMap<String, String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current = Some(name.to_string());
    while let Some(env_name) = current {
        if !seen.insert(env_name.clone()) {
            let cycle: Vec<String> = chain.iter().map(|(n, _)| n.clone()).collect();
            eprintln!(
                "{}",
                crate::color::yellow(&format!(
                    "Circular environment inheritance: {}",
                    cycle.join(" → ")
                ))
            );
            break;
        }
        let path: PathBuf = dir.join(format!("{env_name}.yml"));
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => {
                if chain.is_empty() {
                    return Err(format!("could not read {}", path.display()));
                }
                eprintln!(
                    "{}",
                    crate::color::yellow(&format!(
                        "Referenced parent environment not found: {env_name}"
                    ))
                );
                break;
            }
        };
        let (vars, extends) = parse_yaml_env(&content)?;
        chain.push((env_name, vars));
        current = extends;
    }
    // inherited (deepest ancestor) first, child last so it wins
    let mut out = HashMap::new();
    for (_, vars) in chain.iter().rev() {
        for (k, v) in vars {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yml_env_variables() {
        let (vars, extends) = parse_yaml_env(
            "name: prod\nvariables:\n  - name: host\n    value: example.com\n  - name: retries\n    value: { type: number, data: \"3\" }\n  - secret: true\n    name: api_key\n  - name: off\n    value: x\n    disabled: true\n",
        )
        .unwrap();
        assert_eq!(vars.get("host").map(|s| s.as_str()), Some("example.com"));
        assert_eq!(vars.get("retries").map(|s| s.as_str()), Some("3"));
        assert_eq!(vars.get("api_key").map(|s| s.as_str()), Some("null"));
        assert!(!vars.contains_key("off"));
        assert_eq!(extends, None);
    }
}
