//! Request preparation and execution.
//!
//! Source: ref-bruno/packages/bruno-cli/src/runner/prepare-request.js
//! (inheritance merge, auth, body construction) and
//! ref-bruno/packages/bruno-cli/src/runner/run-single-request.js
//! (execution flow, console output, result shape).

use crate::assert::{
    eval_var_expr, jsvalue_to_value, run_assertions, AssertionResult, RequestInfo, ResponseInfo,
};
use crate::auth_ext::{awsv4, digest, edgegrid, ntlm, oauth1, oauth2, wsse};
use crate::bru::{Pair, RequestItem, RootData};
use crate::collection::Collection;
use crate::interp::{interpolate_json, value_to_string, VarContext};
use crate::jsrt::{
    run_script_with_sender, ScriptKind, ScriptRequest, ScriptResponse, ScriptScopes,
    ScriptTestResult, SendOutcome,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// HTTP version mode (bruno-common/src/http-version.ts HttpVersionMode).
/// CLI `--http-version` / `--http2` wins; otherwise the collection's
/// bruno.json `http.version`; otherwise http1 (resolveHttpVersion in
/// bruno-requests/src/utils/http2/resolve-http-version.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HttpVersionMode {
    #[default]
    Http1,
    Http2,
    Auto,
}

impl HttpVersionMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "http1" => Some(Self::Http1),
            "http2" => Some(Self::Http2),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// One entry of `clientCertificates.certs` (bruno.json or the JSON file
/// given to `--client-cert-config`).
#[derive(Debug, Clone, Default)]
pub struct ClientCertConfig {
    pub domain: String,
    pub cert_type: String, // cert | pfx
    pub disabled: bool,
    pub cert_file_path: Option<String>,
    pub key_file_path: Option<String>,
    pub pfx_file_path: Option<String>,
    pub passphrase: Option<String>,
}

impl ClientCertConfig {
    pub fn from_json(v: &Value) -> Option<Self> {
        let domain = v.get("domain")?.as_str()?.to_string();
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|x| x.to_string());
        Some(Self {
            domain,
            cert_type: s("type").unwrap_or_else(|| "cert".to_string()),
            disabled: v.get("disabled").and_then(|x| x.as_bool()).unwrap_or(false),
            cert_file_path: s("certFilePath"),
            key_file_path: s("keyFilePath"),
            pfx_file_path: s("pfxFilePath"),
            passphrase: s("passphrase"),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct GlobalOptions {
    pub insecure: bool,
    pub cacert: Option<PathBuf>,
    pub ignore_truststore: bool,
    pub disable_cookies: bool,
    pub noproxy: bool,
    pub verbose: bool,
    /// CLI --http-version / --http2 (None = fall back to bruno.json).
    pub http_version: Option<HttpVersionMode>,
    /// Certs from --client-cert-config, appended after bruno.json certs
    /// (run.js pushes them onto brunoConfig.clientCertificates.certs).
    pub client_certs: Vec<ClientCertConfig>,
}

/// System proxy from environment variables, mirroring
/// SystemProxyResolver.getEnvironmentVariables (bruno-requests/src/
/// network/system-proxy/index.ts): http_proxy || HTTP_PROXY || all_proxy
/// || ALL_PROXY (same chain for https), no_proxy || NO_PROXY. OS-level
/// detection (gsettings / scutil / registry) is out of scope.
#[derive(Debug, Clone, Default)]
pub struct SystemProxy {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub no_proxy: Option<String>,
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("://") {
        Some(raw.to_string())
    } else {
        Some(format!("http://{raw}"))
    }
}

pub fn system_proxy_from_env() -> SystemProxy {
    let pick = |keys: &[&str]| keys.iter().find_map(|k| std::env::var(k).ok());
    SystemProxy {
        http_proxy: pick(&["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"])
            .and_then(|v| normalize_proxy_url(&v)),
        https_proxy: pick(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"])
            .and_then(|v| normalize_proxy_url(&v)),
        no_proxy: pick(&["no_proxy", "NO_PROXY"]).filter(|v| !v.trim().is_empty()),
    }
}

/// proxy-from-env bypass check, copied by the original into
/// bruno-cli/src/utils/proxy-util.js (shouldUseProxy).
fn should_use_proxy(url: &reqwest::Url, bypass: &str) -> bool {
    if bypass.trim() == "*" {
        return false;
    }
    if bypass.trim().is_empty() {
        return true;
    }
    let hostname = match url.host_str() {
        Some(h) => h.to_string(),
        None => return false,
    };
    let default_port = match url.scheme() {
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        "ftp" => 21,
        _ => 0,
    };
    let port = url.port().unwrap_or(default_port);
    for entry in bypass.split(|c| c == ',' || c == ';' || c == ' ' || c == '\t' || c == '\n') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (entry_host, entry_port) = match entry.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                (h, p.parse::<u16>().unwrap_or(0))
            }
            _ => (entry, 0),
        };
        if entry_port != 0 && entry_port != port {
            continue;
        }
        let entry_host = entry_host.strip_prefix('*').unwrap_or(entry_host);
        if entry_host.starts_with('.') || !entry.starts_with(['.', '*']) {
            // original: no leading wildcard char -> exact match only;
            // leading '.'/'*' -> suffix match
            if entry.starts_with(['.', '*']) {
                if hostname.ends_with(entry_host) {
                    return false;
                }
            } else if hostname == entry_host {
                return false;
            }
        }
    }
    true
}

/// Parsed collection proxy (bruno.json `proxy`), after transformProxyConfig
/// (bruno-requests/src/utils/proxy-util.ts): old format {enabled, protocol,
/// hostname, port, auth{enabled,username,password}, bypassProxy} and new
/// format {disabled, inherit, config:{...}} are both normalized here.
#[derive(Debug, Clone, Default)]
struct CollectionProxy {
    disabled: bool,
    inherit: bool,
    protocol: String,
    hostname: String,
    port: Option<serde_json::Value>,
    auth_disabled: bool,
    auth_username: String,
    auth_password: String,
    bypass_proxy: String,
}

fn parse_collection_proxy(cfg: &Value) -> CollectionProxy {
    let mut out = CollectionProxy {
        inherit: true,
        protocol: "http".to_string(),
        ..Default::default()
    };
    let Some(obj) = cfg.as_object() else { return out };
    let fill = |out: &mut CollectionProxy, c: &Map<String, Value>| {
        if let Some(p) = c.get("protocol").and_then(|v| v.as_str()) {
            out.protocol = p.to_string();
        }
        if let Some(h) = c.get("hostname").and_then(|v| v.as_str()) {
            out.hostname = h.to_string();
        }
        out.port = c.get("port").cloned().filter(|v| !v.is_null());
        if let Some(auth) = c.get("auth").and_then(|v| v.as_object()) {
            out.auth_disabled = auth.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false)
                || auth.get("enabled").and_then(|v| v.as_bool()).map(|e| !e).unwrap_or(false);
            out.auth_username = auth.get("username").and_then(|v| v.as_str()).unwrap_or("").to_string();
            out.auth_password = auth.get("password").and_then(|v| v.as_str()).unwrap_or("").to_string();
        }
        if let Some(b) = c.get("bypassProxy").and_then(|v| v.as_str()) {
            out.bypass_proxy = b.to_string();
        }
    };
    if obj.contains_key("enabled") {
        // old format
        fill(&mut out, obj);
        match obj.get("enabled") {
            Some(Value::Bool(true)) => {
                out.disabled = false;
                out.inherit = false;
            }
            Some(Value::Bool(false)) => {
                out.disabled = true;
                out.inherit = false;
            }
            Some(Value::String(s)) if s == "global" => {
                out.disabled = false;
                out.inherit = true;
            }
            _ => {}
        }
    } else if obj.contains_key("config") || obj.contains_key("inherit") || obj.contains_key("disabled") {
        // new format
        out.disabled = obj.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
        out.inherit = obj.get("inherit").and_then(|v| v.as_bool()).unwrap_or(true);
        if let Some(c) = obj.get("config").and_then(|v| v.as_object()) {
            fill(&mut out, c);
        }
    }
    out
}

/// Percent-encode one component like JS encodeURIComponent.
fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~'
            | b'*' | b'\'' | b'(' | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// settings.encodeUrl: bruno-common encodeUrl — path segments are
/// decode-then-encodeURIComponent per segment; query names/values are
/// encodeURIComponent'd content-blind (pre-encoded input double-encodes);
/// `#` is treated as data, not a fragment delimiter.
pub fn encode_url(url: &str) -> String {
    let (origin_and_path, query) = match url.find('?') {
        Some(idx) => (&url[..idx], Some(&url[idx + 1..])),
        None => (url, None),
    };
    // preserve scheme + authority verbatim
    let (origin, path) = match origin_and_path.find("://") {
        Some(idx) => {
            let after = &origin_and_path[idx + 3..];
            match after.find('/') {
                Some(slash) => (
                    origin_and_path[..idx + 3 + slash].to_string(),
                    after[slash..].to_string(),
                ),
                None => (origin_and_path.to_string(), String::new()),
            }
        }
        None => (String::new(), origin_and_path.to_string()),
    };
    let encoded_path = path
        .split('/')
        .map(|seg| encode_uri_component(&percent_decode(seg)))
        .collect::<Vec<_>>()
        .join("/");
    let mut result = format!("{origin}{encoded_path}");
    if let Some(query) = query {
        let rebuilt: Vec<String> = query
            .split('&')
            .filter_map(|pair| {
                if pair.is_empty() {
                    return None;
                }
                match pair.split_once('=') {
                    Some((name, value)) => {
                        if name.is_empty() {
                            None
                        } else {
                            Some(format!(
                                "{}={}",
                                encode_uri_component(name),
                                encode_uri_component(value)
                            ))
                        }
                    }
                    None => Some(encode_uri_component(pair)),
                }
            })
            .collect();
        result = format!("{result}?{}", rebuilt.join("&"));
    }
    result
}

fn has_explicit_scheme(url: &str) -> bool {
    // getExplicitScheme: scheme followed by "://" (localhost:8080 is not one)
    match url.find("://") {
        Some(idx) => {
            let scheme = &url[..idx];
            !scheme.is_empty()
                && scheme
                    .chars()
                    .enumerate()
                    .all(|(i, c)| {
                        if i == 0 {
                            c.is_ascii_alphabetic()
                        } else {
                            c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
                        }
                    })
        }
        None => false,
    }
}

/// One JS `test()` outcome, in the shape the original puts into
/// `testResults` / `preRequestTestResults` / `postResponseTestResults`.
#[derive(Debug, Clone)]
pub struct TestResultEntry {
    pub description: String,
    pub status: String, // pass | fail
    pub error: Option<String>,
}

impl TestResultEntry {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("description".into(), json!(self.description));
        m.insert("status".into(), json!(self.status));
        m.insert(
            "error".into(),
            self.error.clone().map(Value::from).unwrap_or(Value::Null),
        );
        Value::Object(m)
    }
}

fn script_tests_to_entries(tests: &[ScriptTestResult]) -> Vec<TestResultEntry> {
    tests
        .iter()
        .map(|t| TestResultEntry {
            description: t.name.clone(),
            status: t.status.clone(),
            error: t.error.clone(),
        })
        .collect()
}

#[derive(Debug)]
pub struct RunResult {
    pub test_filename: String,
    pub req_method: Option<String>,
    pub req_url: Option<String>,
    pub req_headers: Option<Map<String, Value>>,
    pub req_data: Option<Value>,
    pub resp_status: Value,
    pub resp_status_text: Option<String>,
    pub resp_http_version: Option<String>,
    pub resp_headers: Option<Map<String, Value>>,
    pub resp_data: Value,
    pub resp_url: Option<String>,
    pub response_time: u64,
    pub size: usize,
    pub error: Option<String>,
    pub status: String, // pass | error | skipped
    pub assertion_results: Vec<AssertionResult>,
    pub test_results: Vec<TestResultEntry>,
    pub pre_request_test_results: Vec<TestResultEntry>,
    pub post_response_test_results: Vec<TestResultEntry>,
    /// `bru.runner.setNextRequest(name|null)` signal for the run loop:
    /// outer None = not called, inner None = stop after this request.
    pub next_request: Option<Option<String>>,
    /// `bru.runner.stopExecution()` signal for the run loop.
    pub stop_execution: bool,
    pub run_duration: f64,
    pub suitename: String,
    pub name: String,
    pub path: String,
    pub skipped: bool,
    pub skip_reason: Option<String>,
    pub reduced_response: bool, // skipped results carry a smaller response object
}

impl RunResult {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        let mut test = Map::new();
        test.insert("filename".into(), json!(self.test_filename));
        obj.insert("test".into(), Value::Object(test));

        let mut req = Map::new();
        req.insert("method".into(), self.req_method.clone().map(Value::from).unwrap_or(Value::Null));
        req.insert("url".into(), self.req_url.clone().map(Value::from).unwrap_or(Value::Null));
        req.insert(
            "headers".into(),
            self.req_headers.clone().map(Value::Object).unwrap_or(Value::Null),
        );
        req.insert("data".into(), self.req_data.clone().unwrap_or(Value::Null));
        obj.insert("request".into(), Value::Object(req));

        let mut res = Map::new();
        res.insert("status".into(), self.resp_status.clone());
        res.insert(
            "statusText".into(),
            self.resp_status_text.clone().map(Value::from).unwrap_or(Value::Null),
        );
        if !self.reduced_response {
            res.insert(
                "httpVersion".into(),
                self.resp_http_version.clone().map(Value::from).unwrap_or(Value::Null),
            );
            res.insert(
                "headers".into(),
                self.resp_headers.clone().map(Value::Object).unwrap_or(Value::Null),
            );
        }
        res.insert("data".into(), self.resp_data.clone());
        if !self.reduced_response {
            res.insert(
                "url".into(),
                self.resp_url.clone().map(Value::from).unwrap_or(Value::Null),
            );
        }
        res.insert("responseTime".into(), json!(self.response_time));
        if !self.reduced_response {
            res.insert("duration".into(), json!(self.response_time));
            res.insert("size".into(), json!(self.size));
        }
        obj.insert("response".into(), Value::Object(res));

        if !self.reduced_response || self.error.is_some() {
            obj.insert(
                "error".into(),
                self.error.clone().map(Value::from).unwrap_or(Value::Null),
            );
        }
        obj.insert("status".into(), json!(self.status));
        if self.skipped {
            obj.insert("skipped".into(), json!(true));
            if let Some(r) = &self.skip_reason {
                obj.insert("skipReason".into(), json!(r));
            }
        }
        obj.insert(
            "assertionResults".into(),
            Value::Array(self.assertion_results.iter().map(|a| a.to_json()).collect()),
        );
        obj.insert(
            "testResults".into(),
            Value::Array(self.test_results.iter().map(|t| t.to_json()).collect()),
        );
        obj.insert(
            "preRequestTestResults".into(),
            Value::Array(
                self.pre_request_test_results
                    .iter()
                    .map(|t| t.to_json())
                    .collect(),
            ),
        );
        obj.insert(
            "postResponseTestResults".into(),
            Value::Array(
                self.post_response_test_results
                    .iter()
                    .map(|t| t.to_json())
                    .collect(),
            ),
        );
        if let Some(next) = &self.next_request {
            obj.insert(
                "nextRequestName".into(),
                next.clone().map(Value::from).unwrap_or(Value::Null),
            );
        }
        obj.insert("runDuration".into(), json!(self.run_duration));
        obj.insert("suitename".into(), json!(self.suitename));
        obj.insert("name".into(), json!(self.name));
        obj.insert("path".into(), json!(self.path));
        Value::Object(obj)
    }
}

pub fn strip_extension(p: &str) -> String {
    match p.rfind('.') {
        Some(idx) if idx > 0 => p[..idx].to_string(),
        _ => p.to_string(),
    }
}

pub fn rel_path(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p.to_string_lossy().replace('\\', "/"))
}

fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(CHARS[(n >> 18) as usize & 63] as char);
        out.push(CHARS[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { CHARS[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { CHARS[n as usize & 63] as char } else { '=' });
    }
    out
}

fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Merge header lists outer→inner→request. Later entries override earlier
/// ones by exact name; a disabled entry removes the header unless a later
/// enabled entry re-adds it. Returns (name, value) of enabled headers in
/// first-insertion order (JS Map semantics).
fn merge_headers(layers: &[&Vec<Pair>]) -> Vec<(String, String)> {
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Option<String>> = HashMap::new();
    for layer in layers {
        for p in layer.iter() {
            if p.name.is_empty() {
                continue;
            }
            if !map.contains_key(&p.name) {
                order.push(p.name.clone());
            }
            if p.enabled {
                map.insert(p.name.clone(), Some(p.value_str().to_string()));
            } else {
                map.insert(p.name.clone(), None);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|name| map.get(&name).cloned().flatten().map(|v| (name, v)))
        .collect()
}

fn pairs_to_string_map(pairs: &[Pair]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for p in pairs.iter().filter(|p| p.enabled) {
        map.insert(p.name.clone(), p.value_str().to_string());
    }
    map
}

fn str_map_to_value_map(m: &HashMap<String, String>) -> Map<String, Value> {
    m.iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect()
}

/// Build the JS scope snapshot for one script run from the current
/// variable context (mirrors the scope objects bruno-js constructs).
fn scopes_from_ctx(ctx: &VarContext, collection_name: &str) -> ScriptScopes {
    let mut collection_vars = str_map_to_value_map(&ctx.collection_vars);
    collection_vars.insert(
        "__name__".to_string(),
        Value::String(collection_name.to_string()),
    );
    let mut global_env_vars = str_map_to_value_map(&ctx.global_env_vars);
    if let Some(name) = &ctx.global_env_name {
        global_env_vars.insert("__name__".to_string(), Value::String(name.clone()));
    }
    ScriptScopes {
        runtime_vars: ctx.runtime.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        env_vars: str_map_to_value_map(&ctx.env_vars),
        global_env_vars,
        collection_vars,
        folder_vars: str_map_to_value_map(&ctx.folder_vars),
        request_vars: str_map_to_value_map(&ctx.request_vars),
        process_env: str_map_to_value_map(&ctx.process_env),
    }
}

fn value_map_to_str_map(m: &Map<String, Value>) -> HashMap<String, String> {
    m.iter()
        .map(|(k, v)| (k.clone(), value_to_string(v)))
        .collect()
}

/// Apply a script outcome's scopes back onto the variable context.
/// Runtime vars keep their JSON types; the string-valued scopes are
/// stringified (the original keeps them as JS values in memory, but the
/// .bru-side layers are string maps in this implementation).
fn apply_scopes(ctx: &mut VarContext, scopes: &ScriptScopes) {
    ctx.runtime = scopes
        .runtime_vars
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    ctx.env_vars = value_map_to_str_map(&scopes.env_vars);
    let mut genv = value_map_to_str_map(&scopes.global_env_vars);
    genv.remove("__name__");
    ctx.global_env_vars = genv;
    let mut coll = value_map_to_str_map(&scopes.collection_vars);
    coll.remove("__name__");
    ctx.collection_vars = coll;
    ctx.folder_vars = value_map_to_str_map(&scopes.folder_vars);
    ctx.request_vars = value_map_to_str_map(&scopes.request_vars);
}

/// Join script segments the way mergeScripts + wrapAndJoinScripts do in
/// the original: each segment runs in its own async closure, so a
/// top-level `return` only ends that segment.
fn wrap_segments(segments: &[&str]) -> String {
    segments
        .iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("await (async () => {{\n{s}\n}})();"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Print JS test results like the published CLI 1.16.0's
/// run-single-request.js: no section header — a pass is a green
/// check plus a dim message, a failure is a red cross plus a red
/// message and a red error line. (The ref source tree prints a
/// dim title line; the published CLI does not, and the published
/// CLI is the oracle for console output.)
fn print_test_results(_title: &str, results: &[TestResultEntry]) {
    if results.is_empty() {
        return;
    }
    for r in results {
        if r.status == "pass" {
            println!(
                "{}{}",
                crate::color::green("   ✓ "),
                crate::color::dim(&r.description)
            );
        } else {
            println!(
                "{}{}",
                crate::color::red("   ✕ "),
                crate::color::red(&r.description)
            );
            if let Some(e) = &r.error {
                println!("{}", crate::color::red(&format!("      {e}")));
            }
        }
    }
}

/// Print a request error the way run-single-request.js does:
/// the path in red, the parenthesised message dim.
fn print_error_line(rel: &str, msg: &str) {
    println!(
        "{}{}",
        crate::color::red(&strip_extension(rel)),
        crate::color::dim(&format!(" ({msg})"))
    );
}

/// Strip JS comments from a JSON text (the `decomment` package used by
/// prepare-request.js for JSON bodies and GraphQL variables): `//` and
/// `/* */` comments outside string literals are removed.
fn decomment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => {
                in_str = true;
                out.push('"');
                i += 1;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            _ => {
                // copy one UTF-8 char
                let len = utf8_len(b);
                out.push_str(&input[i..(i + len).min(input.len())]);
                i += len;
            }
        }
    }
    out
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

/// `URLSearchParams.set` semantics: replace all pairs with this name
/// (keeping the first occurrence's position) or append when absent.
fn set_query_param(url: &mut reqwest::Url, name: &str, value: &str) {
    let existing: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut rebuilt: Vec<(String, String)> = Vec::new();
    let mut placed = false;
    for (k, v) in existing {
        if k == name {
            if !placed {
                rebuilt.push((name.to_string(), value.to_string()));
                placed = true;
            }
        } else {
            rebuilt.push((k, v));
        }
    }
    if !placed {
        rebuilt.push((name.to_string(), value.to_string()));
    }
    let mut qp = url.query_pairs_mut();
    qp.clear();
    for (k, v) in &rebuilt {
        qp.append_pair(k, v);
    }
}

/// Segment-wise path parameter substitution, ported from
/// interpolate-vars.js: a whole `:name` segment is replaced only when a
/// matching enabled path param has a non-empty value; otherwise the
/// segment is left untouched. OData-style segments (`Entity('key')`,
/// `Entity(Key=:name)`) get in-segment replacement under the same rule.
fn substitute_path_params(url: &str, params: &[crate::bru::ParamPair], ctx: &VarContext) -> String {
    let path_params: Vec<(String, String)> = params
        .iter()
        .filter(|p| p.enabled)
        .map(|p| (ctx.interpolate(&p.name), ctx.interpolate(&p.value)))
        .collect();
    if path_params.is_empty() {
        return url.to_string();
    }
    let resolvable = |name: &str| -> Option<&str> {
        path_params
            .iter()
            .find(|(n, v)| n == name && !v.is_empty())
            .map(|(_, v)| v.as_str())
    };
    // Split off scheme+authority and query.
    let (head, rest) = match url.find("://") {
        Some(idx) => {
            let after = &url[idx + 3..];
            match after.find('/') {
                Some(s) => (url[..idx + 3 + s].to_string(), &after[s..]),
                None => return url.to_string(),
            }
        }
        None => (String::new(), url),
    };
    let (path, query) = match rest.find('?') {
        Some(idx) => (&rest[..idx], Some(&rest[idx..])),
        None => (rest, None),
    };
    let odata_re = regex::Regex::new(r"^[A-Za-z0-9_.-]+\([^)]*\)$").unwrap();
    let inner_re = regex::Regex::new(r":([a-zA-Z_]\w*)").unwrap();
    let segments: Vec<String> = path
        .split('/')
        .map(|seg| {
            if let Some(name) = seg.strip_prefix(':') {
                if !name.is_empty() {
                    return match resolvable(name) {
                        Some(v) => v.to_string(),
                        None => seg.to_string(),
                    };
                }
            }
            if odata_re.is_match(seg) {
                let replaced = inner_re.replace_all(seg, |caps: &regex::Captures| {
                    let raw = caps.get(1).unwrap().as_str();
                    let name = raw.trim_matches(|c| matches!(c, '\'' | ')' | '"' | '`' | '('));
                    match resolvable(name) {
                        Some(v) => v.to_string(),
                        None => caps.get(0).unwrap().as_str().to_string(),
                    }
                });
                return replaced.into_owned();
            }
            seg.to_string()
        })
        .collect();
    format!("{}{}{}", head, segments.join("/"), query.unwrap_or(""))
}

/// Build the OAuth1 config from the `auth:oauth1` block (snake_case
/// keys in the .bru file; camelCase accepted as a fallback).
fn oauth1_config(auth: &crate::bru::AuthConfig, ctx: &VarContext) -> oauth1::OAuth1Config {
    let raw = auth.raw.get("oauth1");
    let get = |snake: &str, camel: &str| -> Option<String> {
        raw.and_then(|m| m.get(snake).or_else(|| m.get(camel)))
            .map(|v| ctx.interpolate(v))
            .filter(|s| !s.is_empty())
    };
    oauth1::OAuth1Config {
        consumer_key: get("consumer_key", "consumerKey").unwrap_or_default(),
        consumer_secret: get("consumer_secret", "consumerSecret").unwrap_or_default(),
        access_token: get("access_token", "accessToken"),
        token_secret: get("token_secret", "accessTokenSecret"),
        callback_url: get("callback_url", "callbackUrl"),
        verifier: get("verifier", "verifier"),
        signature_method: get("signature_method", "signatureMethod").unwrap_or_default(),
        private_key: get("private_key", "privateKey"),
        timestamp: get("timestamp", "timestamp"),
        nonce: get("nonce", "nonce"),
        version: get("version", "version"),
        realm: get("realm", "realm"),
        placement: get("placement", "placement"),
        include_body_hash: raw
            .and_then(|m| m.get("include_body_hash"))
            .map(|v| v == "true")
            .unwrap_or(false),
    }
}

/// Build the AWSv4 config from the `auth:awsv4` block (camelCase keys
/// in the .bru file; snake_case accepted as a fallback).
fn awsv4_config(auth: &crate::bru::AuthConfig, ctx: &VarContext) -> awsv4::AwsV4Config {
    let raw = auth.raw.get("awsv4");
    let get = |camel: &str, snake: &str| -> Option<String> {
        raw.and_then(|m| m.get(camel).or_else(|| m.get(snake)))
            .map(|v| ctx.interpolate(v))
            .filter(|s| !s.is_empty())
    };
    awsv4::AwsV4Config {
        access_key_id: get("accessKeyId", "access_key_id").unwrap_or_default(),
        secret_access_key: get("secretAccessKey", "secret_access_key").unwrap_or_default(),
        session_token: get("sessionToken", "session_token"),
        service: get("service", "service").unwrap_or_default(),
        region: get("region", "region").unwrap_or_default(),
        profile_name: get("profileName", "profile_name"),
    }
}

/// Build the EdgeGrid config from the `auth:akamai-edgegrid` block
/// (camelCase keys in the .bru file).
fn edgegrid_config(auth: &crate::bru::AuthConfig, ctx: &VarContext) -> edgegrid::EdgeGridConfig {
    let raw = auth.raw.get("akamai-edgegrid");
    let get = |camel: &str, snake: &str| -> Option<String> {
        raw.and_then(|m| m.get(camel).or_else(|| m.get(snake)))
            .map(|v| ctx.interpolate(v))
            .filter(|s| !s.is_empty())
    };
    edgegrid::EdgeGridConfig {
        access_token: get("accessToken", "access_token").unwrap_or_default(),
        client_token: get("clientToken", "client_token").unwrap_or_default(),
        client_secret: get("clientSecret", "client_secret").unwrap_or_default(),
        // (fields above are plain Strings in auth_ext)
        base_url: get("baseURL", "base_url"),
        nonce: get("nonce", "nonce"),
        timestamp: get("timestamp", "timestamp"),
        headers_to_sign: get("headersToSign", "headers_to_sign"),
        max_body_size: raw
            .and_then(|m| m.get("maxBodySize"))
            .and_then(|v| v.parse::<usize>().ok()),
    }
}

/// HMAC-MD5 (for the NTLM MIC), built from the md-5 crate via hmac.
fn hmac_md5(key: &[u8], data: &[u8]) -> [u8; 16] {
    use hmac::{Hmac, Mac};
    let mut mac =
        <Hmac<md5::Md5> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    let out = mac.finalize().into_bytes();
    let mut result = [0u8; 16];
    result.copy_from_slice(&out);
    result
}

pub struct Executor<'a> {
    pub collection: &'a Collection,
    pub base_ctx: VarContext,
    pub options: GlobalOptions,
    pub uid_counter: u64,
    /// Shared cookie jar for the whole run (the original keeps one
    /// module-level tough-cookie jar for the CLI process; see
    /// bruno-requests/src/cookies/index.ts). None when --disable-cookies.
    /// The Cookie header order is the order cookies were set in; that
    /// determinism comes from cookie_store's `preserve_order` feature,
    /// enabled via the cookie_store dependency in Cargo.toml.
    cookie_jar: Option<std::sync::Arc<reqwest::cookie::Jar>>,
    system_proxy: SystemProxy,
    /// Built clients cached by their transport configuration signature.
    clients: HashMap<String, reqwest::blocking::Client>,
    /// OAuth2 token cache for the whole run, keyed like the original's
    /// tokenStore (credentials id + token endpoint + client + grant):
    /// a fetched token is reused until it expires.
    oauth2_cache: HashMap<String, oauth2::TokenResponse>,
}

impl<'a> Executor<'a> {
    pub fn new(collection: &'a Collection, base_ctx: VarContext, options: GlobalOptions) -> Self {
        let cookie_jar = if options.disable_cookies {
            None
        } else {
            Some(std::sync::Arc::new(reqwest::cookie::Jar::default()))
        };
        Self {
            collection,
            base_ctx,
            options,
            uid_counter: 0,
            cookie_jar,
            system_proxy: system_proxy_from_env(),
            clients: HashMap::new(),
            oauth2_cache: HashMap::new(),
        }
    }

    /// All client cert entries in match order: bruno.json certs first,
    /// then --client-cert-config certs (run.js appends them).
    fn all_client_certs(&self) -> Vec<ClientCertConfig> {
        let mut out: Vec<ClientCertConfig> = self
            .collection
            .bruno_config
            .get("clientCertificates")
            .and_then(|c| c.get("certs"))
            .and_then(|c| c.as_array())
            .map(|arr| arr.iter().filter_map(ClientCertConfig::from_json).collect())
            .unwrap_or_default();
        out.extend(self.options.client_certs.iter().cloned());
        out
    }

    /// Index of the first enabled cert whose domain matches the URL.
    /// Matching uses the original's regex: `^https://` + domain with
    /// `.` escaped and `*` -> `.*` (getCACertHostRegex in run-single-request.js),
    /// so only https URLs can match.
    fn matching_cert(&self, certs: &[ClientCertConfig], url: &str, ctx: &VarContext) -> Option<usize> {
        for (i, cert) in certs.iter().enumerate() {
            if cert.disabled {
                continue;
            }
            let domain = ctx.interpolate(&cert.domain);
            if domain.is_empty() {
                continue;
            }
            let pattern = format!(
                "^https://{}",
                domain.replace('.', "\\.").replace('*', ".*")
            );
            if let Ok(re) = regex::Regex::new(&pattern) {
                if re.is_match(url) {
                    return Some(i);
                }
            }
        }
        None
    }

    /// Build a reqwest Identity for a cert entry (files are resolved
    /// relative to the collection root, as in the original). Errors are
    /// logged and yield None, mirroring the original which logs
    /// "Error reading cert/key file" and continues without the cert.
    fn build_identity(&self, cert: &ClientCertConfig, ctx: &VarContext) -> Option<reqwest::Identity> {
        let resolve = |p: &str| -> PathBuf {
            let p = ctx.interpolate(p);
            let path = PathBuf::from(&p);
            if path.is_absolute() {
                path
            } else {
                self.collection.root_path.join(path)
            }
        };
        let passphrase = cert
            .passphrase
            .as_deref()
            .map(|p| ctx.interpolate(p))
            .unwrap_or_default();
        if cert.cert_type == "pfx" {
            // reqwest's rustls backend has no PKCS#12 identity parser
            // (Identity::from_pkcs12_der is native-tls only), so the pfx
            // is converted to PEM with the openssl CLI when available.
            // The passphrase is passed via the environment, not argv.
            let pfx_path = cert.pfx_file_path.as_deref()?;
            let pfx_path = resolve(pfx_path);
            let out = std::process::Command::new("openssl")
                .args(["pkcs12", "-in"])
                .arg(&pfx_path)
                .args(["-nodes", "-passin", "env:BRU_RS_PFX_PASSPHRASE"])
                .env("BRU_RS_PFX_PASSPHRASE", &passphrase)
                .output();
            match out {
                Ok(o) if o.status.success() => {
                    match reqwest::Identity::from_pem(&o.stdout) {
                        Ok(id) => Some(id),
                        Err(e) => {
                            eprintln!("Error reading pfx file: {e}");
                            None
                        }
                    }
                }
                Ok(o) => {
                    eprintln!(
                        "Error reading pfx file: openssl pkcs12 failed: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    );
                    None
                }
                Err(e) => {
                    eprintln!("Error reading pfx file: could not run openssl: {e}");
                    None
                }
            }
        } else {
            let cert_path = cert.cert_file_path.as_deref()?;
            let key_path = cert.key_file_path.as_deref()?;
            let cert_pem = std::fs::read(resolve(cert_path));
            let key_pem = std::fs::read(resolve(key_path));
            match (cert_pem, key_pem) {
                (Ok(mut c), Ok(k)) => {
                    c.extend_from_slice(&k);
                    match reqwest::Identity::from_pem(&c) {
                        Ok(id) => Some(id),
                        Err(e) => {
                            eprintln!("Error reading cert/key file: {e}");
                            None
                        }
                    }
                }
                (Err(e), _) | (_, Err(e)) => {
                    eprintln!("Error reading cert/key file: {e}");
                    None
                }
            }
        }
    }

    /// Effective HTTP version mode: CLI option, else bruno.json
    /// `http.version`, else http1.
    fn http_version_mode(&self) -> HttpVersionMode {
        if let Some(m) = self.options.http_version {
            return m;
        }
        self.collection
            .bruno_config
            .get("http")
            .and_then(|h| h.get("version"))
            .and_then(|v| v.as_str())
            .and_then(HttpVersionMode::parse)
            .unwrap_or(HttpVersionMode::Http1)
    }

    /// Resolve the proxy URL for a request URL, following the original's
    /// mode logic (run-single-request.js): --noproxy or a disabled
    /// collection proxy turns proxying off; a non-inheriting collection
    /// proxy is used directly (subject to its bypassProxy); otherwise the
    /// system proxy (env vars) applies, subject to no_proxy.
    fn resolve_proxy(&self, url: &reqwest::Url) -> Option<String> {
        if self.options.noproxy {
            return None;
        }
        let coll = parse_collection_proxy(
            self.collection
                .bruno_config
                .get("proxy")
                .unwrap_or(&Value::Null),
        );
        if coll.disabled {
            return None;
        }
        if !coll.inherit {
            if !should_use_proxy(url, &coll.bypass_proxy) {
                return None;
            }
            let port = match &coll.port {
                Some(Value::Number(n)) => format!(":{n}"),
                Some(Value::String(s)) if !s.is_empty() => format!(":{s}"),
                _ => String::new(),
            };
            let auth = if !coll.auth_disabled && !coll.auth_username.is_empty() {
                format!(
                    "{}:{}@",
                    encode_uri_component(&coll.auth_username),
                    encode_uri_component(&coll.auth_password)
                )
            } else {
                String::new()
            };
            return Some(format!("{}://{}{}{}", coll.protocol, auth, coll.hostname, port));
        }
        let sys = match url.scheme() {
            "https" => &self.system_proxy.https_proxy,
            _ => &self.system_proxy.http_proxy,
        };
        let proxy = sys.as_ref()?;
        if let Some(no_proxy) = &self.system_proxy.no_proxy {
            if !should_use_proxy(url, no_proxy) {
                return None;
            }
        }
        Some(proxy.clone())
    }

    /// Get or build the client for one request's transport configuration.
    #[allow(clippy::too_many_arguments)]
    fn client_for(
        &mut self,
        url: &reqwest::Url,
        url_str: &str,
        ctx: &VarContext,
        follow: bool,
        max_redirects: usize,
        timeout_ms: Option<i64>,
    ) -> Result<reqwest::blocking::Client, String> {
        let certs = self.all_client_certs();
        let cert_idx = self.matching_cert(&certs, url_str, ctx);
        let proxy = self.resolve_proxy(url);
        let mode = self.http_version_mode();
        let key = format!(
            "{follow}|{max_redirects}|{timeout_ms:?}|{}|{:?}|{}|{mode:?}|{cert_idx:?}|{proxy:?}",
            self.options.insecure, self.options.cacert, self.options.ignore_truststore
        );
        if let Some(c) = self.clients.get(&key) {
            return Ok(c.clone());
        }
        let mut builder = reqwest::blocking::Client::builder();
        if self.options.insecure {
            builder = builder.danger_accept_invalid_certs(true);
        }
        if let Some(cacert) = &self.options.cacert {
            match std::fs::read(cacert) {
                Ok(pem) => match reqwest::Certificate::from_pem(&pem) {
                    Ok(cert) => {
                        builder = builder.add_root_certificate(cert);
                        if self.options.ignore_truststore {
                            // --ignore-truststore: use the custom CA
                            // exclusively (getCACertificates with
                            // shouldKeepDefaultCerts=false)
                            builder = builder.tls_built_in_root_certs(false);
                        }
                    }
                    Err(e) => eprintln!("[bru-rs] warning: could not load --cacert: {e}"),
                },
                Err(e) => eprintln!("[bru-rs] warning: could not read --cacert: {e}"),
            }
        }
        builder = builder.redirect(if !follow {
            reqwest::redirect::Policy::none()
        } else {
            reqwest::redirect::Policy::limited(max_redirects)
        });
        if let Some(t) = timeout_ms {
            if t > 0 {
                builder = builder.timeout(std::time::Duration::from_millis(t as u64));
            }
        }
        match mode {
            HttpVersionMode::Http1 => builder = builder.http1_only(),
            // Forced HTTP/2: the original uses a dedicated http2 transport
            // (h2c prior knowledge on cleartext, direct h2 on https).
            // reqwest's prior-knowledge mode is the equivalent: no ALPN
            // negotiation, HTTP/2 from the first byte.
            HttpVersionMode::Http2 => builder = builder.http2_prior_knowledge(),
            // Auto: reqwest negotiates h2 vs http/1.1 via ALPN on https
            // and uses http/1.1 on cleartext, like the original's probe.
            HttpVersionMode::Auto => {}
        }
        if let Some(jar) = &self.cookie_jar {
            builder = builder.cookie_provider(jar.clone());
        }
        // reqwest auto-detects env proxies by default; the original only
        // uses the proxies resolved above, so disable auto-detection and
        // install the resolved proxy (if any) explicitly.
        builder = builder.no_proxy();
        if let Some(proxy_url) = &proxy {
            let parsed = if url.scheme() == "https" {
                reqwest::Proxy::https(proxy_url)
            } else {
                reqwest::Proxy::http(proxy_url)
            };
            match parsed {
                Ok(p) => builder = builder.proxy(p),
                Err(e) => eprintln!("[bru-rs] warning: invalid proxy {proxy_url}: {e}"),
            }
        }
        if let Some(idx) = cert_idx {
            if let Some(identity) = self.build_identity(&certs[idx], ctx) {
                builder = builder.identity(identity);
            }
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        self.clients.insert(key, client.clone());
        Ok(client)
    }
}

impl<'a> Executor<'a> {
    /// Perform one `bru.sendRequest()` call from a script, the way
    /// bruno-requests' createSendRequest does: a fresh client with
    /// the collection's proxy / TLS / client-certificate settings,
    /// but NO cookie jar (sendRequest traffic bypasses the shared
    /// jar in the original too) and no variable interpolation (the
    /// script is responsible for calling bru.interpolate first).
    /// Non-2xx responses are failures, matching Axios' default
    /// validateStatus.
    pub fn send_script_request(&self, config: &Value) -> SendOutcome {
        let fail = |message: String, status: Option<u16>, response: Option<Value>| {
            let mut payload = Map::new();
            payload.insert("message".into(), json!(message));
            if let Some(s) = status {
                payload.insert("status".into(), json!(s));
            }
            if let Some(r) = response {
                payload.insert("response".into(), r);
            }
            SendOutcome { ok: false, payload: Value::Object(payload) }
        };
        let url_raw = config.get("url").and_then(|v| v.as_str()).unwrap_or("");
        if url_raw.is_empty() {
            return fail("bru.sendRequest: url is required".to_string(), None, None);
        }
        let mut url = match reqwest::Url::parse(url_raw) {
            Ok(u) => u,
            Err(e) => return fail(format!("Invalid URL: {e}"), None, None),
        };
        if let Some(params) = config.get("params").and_then(|v| v.as_object()) {
            let mut qp = url.query_pairs_mut();
            for (k, v) in params {
                let val = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                qp.append_pair(k, &val);
            }
        }
        let method_raw = config
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("GET")
            .to_uppercase();
        let method = match reqwest::Method::from_bytes(method_raw.as_bytes()) {
            Ok(m) => m,
            Err(_) => return fail(format!("Invalid method: {method_raw}"), None, None),
        };

        // Client: same transport options as client_for, minus the jar.
        let mut builder = reqwest::blocking::Client::builder();
        if self.options.insecure {
            builder = builder.danger_accept_invalid_certs(true);
        }
        if let Some(cacert) = &self.options.cacert {
            if let Ok(pem) = std::fs::read(cacert) {
                if let Ok(cert) = reqwest::Certificate::from_pem(&pem) {
                    builder = builder.add_root_certificate(cert);
                    if self.options.ignore_truststore {
                        builder = builder.tls_built_in_root_certs(false);
                    }
                }
            }
        }
        if let Some(t) = config.get("timeout").and_then(|v| v.as_f64()) {
            if t > 0.0 {
                builder = builder.timeout(std::time::Duration::from_millis(t as u64));
            }
        }
        builder = builder.no_proxy();
        if let Some(proxy_url) = self.resolve_proxy(&url) {
            let parsed = if url.scheme() == "https" {
                reqwest::Proxy::https(&proxy_url)
            } else {
                reqwest::Proxy::http(&proxy_url)
            };
            if let Ok(p) = parsed {
                builder = builder.proxy(p);
            }
        }
        // Client certificates matched against the target URL, using
        // an empty variable context (script-time values are already
        // interpolated by the script itself where needed).
        let empty_ctx = VarContext::default();
        let certs = self.all_client_certs();
        if let Some(idx) = self.matching_cert(&certs, url_raw, &empty_ctx) {
            if let Some(identity) = self.build_identity(&certs[idx], &empty_ctx) {
                builder = builder.identity(identity);
            }
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(e) => return fail(e.to_string(), None, None),
        };

        let mut req = client.request(method, url);
        let mut has_content_type = false;
        if let Some(headers) = config.get("headers").and_then(|v| v.as_object()) {
            for (k, v) in headers {
                let val = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if k.eq_ignore_ascii_case("content-type") {
                    has_content_type = true;
                }
                req = req.header(k.clone(), val);
            }
        }
        if let Some(data) = config.get("data") {
            if !data.is_null() {
                match data {
                    Value::String(s) => {
                        req = req.body(s.clone());
                    }
                    other => {
                        if !has_content_type {
                            req = req.header("Content-Type", "application/json");
                        }
                        req = req.body(other.to_string());
                    }
                }
            }
        }

        let started = Instant::now();
        let resp = match req.send() {
            Ok(r) => r,
            Err(e) => return fail(e.to_string(), None, None),
        };
        let elapsed = started.elapsed().as_millis() as u64;
        let status = resp.status().as_u16();
        let status_text = resp
            .status()
            .canonical_reason()
            .unwrap_or("")
            .to_string();
        let mut headers_map = Map::new();
        let mut content_type = String::new();
        for (name, value) in resp.headers().iter() {
            let v = value.to_str().unwrap_or("").to_string();
            if name.as_str().eq_ignore_ascii_case("content-type") {
                content_type = v.clone();
            }
            headers_map.insert(name.as_str().to_string(), json!(v));
        }
        let text = resp.text().unwrap_or_default();
        let data: Value = if content_type.contains("json") {
            serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!(text))
        } else {
            json!(text)
        };
        let mut response_obj = Map::new();
        response_obj.insert("status".into(), json!(status));
        response_obj.insert("statusText".into(), json!(status_text));
        response_obj.insert("headers".into(), Value::Object(headers_map));
        response_obj.insert("data".into(), data);
        response_obj.insert("responseTime".into(), json!(elapsed));
        let response = Value::Object(response_obj);
        if (200..=299).contains(&status) {
            SendOutcome { ok: true, payload: response }
        } else {
            fail(
                format!("Request failed with status code {status}"),
                Some(status),
                Some(response),
            )
        }
    }

    fn next_uid(&mut self) -> String {
        self.uid_counter += 1;
        // nanoid-shaped placeholder id (21 chars)
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ (self.uid_counter.wrapping_mul(0x9E3779B97F4A7C15));
        const ALPHABET: &[u8] = b"_-0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let mut x = seed | 1;
        let mut s = String::with_capacity(21);
        for _ in 0..21 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            s.push(ALPHABET[(x % 64) as usize] as char);
        }
        s
    }

    /// Fetch (or reuse from the run-wide cache) the OAuth2 token for a
    /// request and decide its placement, following run-single-request.js:
    /// header placement formats `{tokenHeaderPrefix} {token}` (trimmed),
    /// url placement sets the `tokenQueryKey` query parameter.
    /// Returns (authorization header value, query pair).
    fn oauth2_token_for(
        &mut self,
        auth: &crate::bru::AuthConfig,
        ctx: &VarContext,
    ) -> Result<Option<(Option<String>, Option<(String, String)>)>, String> {
        let raw = auth.raw.get("oauth2").cloned().unwrap_or_default();
        let get = |k: &str| -> Option<String> {
            raw.get(k)
                .map(|v| ctx.interpolate(v))
                .filter(|s| !s.is_empty())
        };
        // prepare-request.js copies an oauth2 block onto the request
        // only for client_credentials and password grants. For
        // authorization_code and implicit the CLI sets nothing: no
        // browser is opened, no URL is printed, no error is raised —
        // the request simply runs without an OAuth2 token. Match
        // that exactly.
        match get("grant_type").as_deref() {
            Some("client_credentials") | Some("password") => {}
            _ => return Ok(None),
        }
        let auto_fetch = get("auto_fetch_token").as_deref() != Some("false");
        let auto_refresh = get("auto_refresh_token").as_deref() == Some("true");
        let cfg = oauth2::OAuth2Config {
            grant_type: get("grant_type").unwrap_or_default(),
            access_token_url: get("access_token_url").unwrap_or_default(),
            refresh_token_url: get("refresh_token_url"),
            authorization_url: get("authorization_url"),
            callback_url: get("callback_url"),
            client_id: get("client_id"),
            client_secret: get("client_secret"),
            username: get("username"),
            password: get("password"),
            scope: get("scope"),
            state: get("state"),
            pkce: get("pkce").as_deref() == Some("true"),
            credentials_placement: get("credentials_placement"),
            credentials_id: get("credentials_id"),
            token_source: get("token_source"),
            code: get("code"),
            code_verifier: get("code_verifier"),
            refresh_token: get("refresh_token"),
            additional_params: auth
                .oauth2_additional_params
                .iter()
                .filter(|p| p.enabled)
                .map(|p| oauth2::AdditionalParameter {
                    name: ctx.interpolate(&p.name),
                    value: ctx.interpolate(&p.value),
                    enabled: true,
                    send_in: p.send_in.clone(),
                })
                .collect(),
        };
        let cache_key = format!(
            "{}|{}|{}|{}|{}",
            cfg.credentials_id.as_deref().unwrap_or("credentials"),
            cfg.access_token_url,
            cfg.client_id.as_deref().unwrap_or(""),
            cfg.grant_type,
            cfg.username.as_deref().unwrap_or("")
        );
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let client = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(self.options.insecure)
            .build()
            .map_err(|e| e.to_string())?;
        let cached = self.oauth2_cache.get(&cache_key).cloned();
        let token_resp = match cached {
            Some(t) if !t.is_expired(now_ms) => t,
            Some(t) => {
                // Expired cached credential. The CLI itself never
                // reads autoRefreshToken: it deletes the credential
                // and refetches via the original grant (or, with
                // autoFetchToken=false, returns the expired token).
                // The refresh_token grant below follows the desktop
                // app's refreshOauth2Token, which is the semantics
                // the auto_refresh_token flag promises in the .bru
                // schema: only when the flag is set and a refresh
                // token is stored; on failure the stored credential
                // is dropped and the full grant re-runs.
                let refreshed = if auto_refresh {
                    t.refresh_token.as_ref().and_then(|rt| {
                        let mut rcfg = cfg.clone();
                        rcfg.grant_type = "refresh_token".to_string();
                        rcfg.refresh_token = Some(rt.clone());
                        oauth2::fetch_oauth2_token(&rcfg, &client).ok()
                    })
                } else {
                    None
                };
                match refreshed {
                    Some(nt) => {
                        self.oauth2_cache.insert(cache_key.clone(), nt.clone());
                        nt
                    }
                    None if auto_fetch => {
                        let nt = oauth2::fetch_oauth2_token(&cfg, &client)?;
                        self.oauth2_cache.insert(cache_key.clone(), nt.clone());
                        nt
                    }
                    None => t, // auto_fetch=false: expired token used as-is
                }
            }
            None => {
                if !auto_fetch {
                    // No stored credential and autoFetchToken=false:
                    // the CLI returns null — no token is applied.
                    return Ok(None);
                }
                let t = oauth2::fetch_oauth2_token(&cfg, &client)?;
                self.oauth2_cache.insert(cache_key, t.clone());
                t
            }
        };
        let token = token_resp
            .token(cfg.token_source.as_deref())
            .ok_or("OAuth2 token response did not include a token")?
            .to_string();
        if get("token_placement").as_deref() == Some("url") {
            let key = get("token_query_key").unwrap_or_else(|| "access_token".to_string());
            Ok(Some((None, Some((key, token)))))
        } else {
            let prefix = get("token_header_prefix").unwrap_or_default();
            let header_value = format!("{prefix} {token}").trim().to_string();
            Ok(Some((Some(header_value), None)))
        }
    }

    /// Drive the NTLM handshake after an initial 401 response.
    /// Returns the final response when the handshake produced one.
    fn ntlm_handshake<F>(
        &self,
        send: &F,
        user: &str,
        password: &str,
        domain: &str,
        first_response: Option<&reqwest::blocking::Response>,
    ) -> Result<Option<reqwest::blocking::Response>, String>
    where
        F: Fn(Option<&str>) -> Result<reqwest::blocking::Response, reqwest::Error>,
    {
        let extract_token = |resp: &reqwest::blocking::Response| -> Option<Vec<u8>> {
            for v in resp.headers().get_all("www-authenticate").iter() {
                let Ok(v) = v.to_str() else { continue };
                let v = v.trim();
                if let Some(rest) = v.get(4..).filter(|_| v[..4].eq_ignore_ascii_case("NTLM")) {
                    let token = rest.trim();
                    if !token.is_empty() {
                        if let Ok(bytes) = crate::auth_ext::b64_decode(token) {
                            return Some(bytes);
                        }
                    }
                }
            }
            None
        };
        let is_type2 = |b: &[u8]| b.len() > 12 && &b[0..8] == b"NTLMSSP\0" && u32::from_le_bytes([b[8], b[9], b[10], b[11]]) == 2;

        let mut type1_bytes: Vec<u8> = Vec::new();
        let type2_bytes = match first_response.and_then(extract_token) {
            Some(bytes) if is_type2(&bytes) => bytes,
            _ => {
                type1_bytes = ntlm::build_type1(domain, "");
                let type1_header = ntlm::authorization_value(&type1_bytes);
                let resp = send(Some(&type1_header)).map_err(|e| e.to_string())?;
                if resp.status().as_u16() != 401 {
                    return Ok(Some(resp));
                }
                match extract_token(&resp) {
                    Some(bytes) if is_type2(&bytes) => bytes,
                    _ => return Ok(Some(resp)),
                }
            }
        };
        let challenge = ntlm::parse_type2(&type2_bytes)?;
        let mut client_challenge = [0u8; 8];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            use std::io::Read;
            let _ = f.read_exact(&mut client_challenge);
        } else {
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            client_challenge = seed.to_le_bytes();
        }
        let timestamp = challenge
            .target_info_timestamp()
            .unwrap_or_else(ntlm::filetime_now);
        let server_challenge: [u8; 8] = challenge
            .server_challenge
            .as_slice()
            .try_into()
            .map_err(|_| "invalid Type2 server challenge length".to_string())?;
        let v2 = ntlm::compute_ntlmv2(
            password,
            user,
            domain,
            &server_challenge,
            &client_challenge,
            timestamp,
            &challenge.target_info,
        );
        let mut type3 = ntlm::build_type3(&ntlm::Type3Params {
            user,
            password,
            domain,
            workstation: "",
            challenge: &challenge,
            client_challenge,
            timestamp_filetime: Some(timestamp),
            exported_session_key: None,
        })?;
        // MIC over the transcript, placed at offset 72 when a version
        // field was negotiated (auth_ext leaves it zeroed for us).
        if challenge.flags & ntlm::NEGOTIATE_VERSION != 0 && type3.len() >= 88 {
            let mut transcript = Vec::new();
            transcript.extend_from_slice(&type1_bytes);
            transcript.extend_from_slice(&type2_bytes);
            transcript.extend_from_slice(&type3);
            let mic = hmac_md5(&v2.session_base_key, &transcript);
            type3[72..88].copy_from_slice(&mic);
        }
        let type3_header = ntlm::authorization_value(&type3);
        let resp = send(Some(&type3_header)).map_err(|e| e.to_string())?;
        Ok(Some(resp))
    }

    pub fn execute(&mut self, item: &RequestItem) -> RunResult {
        let started = Instant::now();
        let rel = rel_path(&self.collection.root_path, &item.pathname);
        let suitename = strip_extension(&item.pathname.to_string_lossy());
        let mut result = RunResult {
            test_filename: rel.clone(),
            req_method: None,
            req_url: None,
            req_headers: None,
            req_data: None,
            resp_status: json!("error"),
            resp_status_text: None,
            resp_http_version: None,
            resp_headers: None,
            resp_data: Value::Null,
            resp_url: None,
            response_time: 0,
            size: 0,
            error: None,
            status: "error".to_string(),
            assertion_results: Vec::new(),
            test_results: Vec::new(),
            pre_request_test_results: Vec::new(),
            post_response_test_results: Vec::new(),
            next_request: None,
            stop_execution: false,
            run_duration: 0.0,
            suitename,
            name: item.name.clone(),
            path: rel.clone(),
            skipped: false,
            skip_reason: None,
            reduced_response: false,
        };

        // Inheritance: tree path roots (collection root first)
        let roots = crate::collection::tree_path(self.collection, &item.pathname);
        let root_refs: Vec<Option<&RootData>> = roots.clone();

        // Files with a `params:path` / `params:query` block never
        // execute in the published CLI 1.16.0: its bundled
        // @usebruno/lang 0.12.0 grammar cannot parse them, the CLI's
        // bruToJson wrapper turns the parse failure into a rejected
        // promise, and run-single-request then fails the request with
        // exactly this message. Reproduced by design (docs/SPEC.md
        // §9.1); the request counts as failed and the run exits 1.
        if item.params_rejected {
            let msg = "Cannot read properties of undefined (reading 'headers')".to_string();
            print_error_line(&rel, &msg);
            result.error = Some(msg);
            result.run_duration = started.elapsed().as_secs_f64();
            return result;
        }

        // Combined scripts (mergeScripts in prepare-request.js): the
        // pre-request chain is always collection → folders → request.
        // Post-response and tests follow bruno.json `scripts.flow`:
        // "sequential" keeps that order, the default "sandwich" runs
        // request → folders (inner first) → collection.
        let script_flow = self
            .collection
            .bruno_config
            .get("scripts")
            .and_then(|s| s.get("flow"))
            .and_then(|v| v.as_str())
            .unwrap_or("sandwich")
            .to_string();
        let outer_first = |pick: &dyn Fn(&RootData) -> Option<&str>,
                           own: Option<&str>|
         -> Vec<String> {
            let mut segs: Vec<String> = Vec::new();
            for r in root_refs.iter().flatten() {
                if let Some(s) = pick(r) {
                    if !s.trim().is_empty() {
                        segs.push(s.to_string());
                    }
                }
            }
            if let Some(s) = own {
                if !s.trim().is_empty() {
                    segs.push(s.to_string());
                }
            }
            segs
        };
        let sandwich = |pick: &dyn Fn(&RootData) -> Option<&str>, own: Option<&str>| -> Vec<String> {
            if script_flow == "sequential" {
                return outer_first(pick, own);
            }
            let mut segs: Vec<String> = Vec::new();
            if let Some(s) = own {
                if !s.trim().is_empty() {
                    segs.push(s.to_string());
                }
            }
            let mut inherited: Vec<String> = Vec::new();
            for r in root_refs.iter().flatten() {
                if let Some(s) = pick(r) {
                    if !s.trim().is_empty() {
                        inherited.push(s.to_string());
                    }
                }
            }
            inherited.reverse();
            segs.extend(inherited);
            segs
        };
        let pre_script = wrap_segments(
            &outer_first(&|r: &RootData| r.script_req.as_deref(), item.request.script_req.as_deref())
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>(),
        );
        let post_script = wrap_segments(
            &sandwich(&|r: &RootData| r.script_res.as_deref(), item.request.script_res.as_deref())
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>(),
        );
        let tests_script = wrap_segments(
            &sandwich(&|r: &RootData| r.tests.as_deref(), item.request.tests.as_deref())
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>(),
        );

        // Variable layers
        let mut ctx = self.base_ctx.clone();
        if let Some(coll_root) = root_refs.first().copied().flatten() {
            ctx.collection_vars = pairs_to_string_map(&coll_root.vars_req);
        }
        let mut folder_vars: HashMap<String, String> = HashMap::new();
        for r in root_refs.iter().skip(1).flatten() {
            for (k, v) in pairs_to_string_map(&r.vars_req) {
                folder_vars.insert(k, v);
            }
        }
        ctx.folder_vars = folder_vars;
        ctx.request_vars = pairs_to_string_map(&item.request.vars_req);

        // Merge headers
        let mut header_layers: Vec<&Vec<Pair>> = Vec::new();
        for r in root_refs.iter().flatten() {
            header_layers.push(&r.headers);
        }
        header_layers.push(&item.request.headers);
        let merged_headers = merge_headers(&header_layers);

        // Effective auth
        let mut auth = item.request.auth.clone();
        if auth.mode == "inherit" {
            auth.mode = "none".to_string();
            for r in root_refs.iter().rev().flatten() {
                if !r.auth.mode.is_empty() && r.auth.mode != "none" && r.auth.mode != "inherit" {
                    auth = r.auth.clone();
                    break;
                }
            }
        }

        // ---- Pre-request script -------------------------------------
        // Runs on the prepared (merged, not yet interpolated) request,
        // as in run-single-request.js: script first, interpolation after.
        let body = &item.request.body;
        let effective_mode: &str = if item.req_type == "graphql-request"
            && body.graphql_query.is_some()
            && (body.mode.is_empty() || body.mode == "none")
        {
            "graphql"
        } else {
            body.mode.as_str()
        };
        let mut raw_method = item.request.method.clone();
        let mut raw_url = item.request.url.clone();
        let mut raw_headers: Vec<(String, String)> = merged_headers.clone();
        // Body override from the pre-request script: outer Some = the
        // script returned a changed request, inner None = body cleared.
        let mut body_override: Option<Option<Value>> = None;
        if !pre_script.is_empty() {
            let initial_body: Option<Value> = match effective_mode {
                "json" => {
                    let raw = body.json.clone().unwrap_or_default();
                    if raw.trim().is_empty() {
                        None
                    } else {
                        Some(
                            serde_json::from_str::<Value>(&decomment(&raw))
                                .unwrap_or_else(|_| json!(raw)),
                        )
                    }
                }
                "text" => body.text.as_deref().map(|t| json!(t)),
                "xml" => body.xml.as_deref().map(|t| json!(t)),
                "sparql" => body.sparql.as_deref().map(|t| json!(t)),
                "formUrlEncoded" => Some(Value::Object(
                    body.form_url_encoded
                        .iter()
                        .filter(|p| p.enabled)
                        .map(|p| (p.name.clone(), json!(p.value_str())))
                        .collect(),
                )),
                "graphql" => Some(json!({
                    "query": body.graphql_query.clone().unwrap_or_default(),
                    "variables": body.graphql_vars.clone().unwrap_or_else(|| "{}".to_string()),
                })),
                _ => None,
            };
            let sreq = ScriptRequest {
                method: raw_method.clone(),
                url: raw_url.clone(),
                headers: raw_headers.clone(),
                body: initial_body,
            };
            let scopes = scopes_from_ctx(&ctx, &self.collection.name);
            match run_script_with_sender(ScriptKind::PreRequest, &pre_script, scopes, Some(&sreq), None, Some(&|cfg: &Value| self.send_script_request(cfg))) {
                Ok(out) => {
                    for line in &out.console_output {
                        println!("{line}");
                    }
                    apply_scopes(&mut ctx, &out.scopes);
                    self.base_ctx.runtime.clone_from(&ctx.runtime);
                    self.base_ctx.env_vars.clone_from(&ctx.env_vars);
                    self.base_ctx.global_env_vars.clone_from(&ctx.global_env_vars);
                    result.pre_request_test_results = script_tests_to_entries(&out.test_results);
                    if out.next_request.is_some() {
                        result.next_request = out.next_request.clone();
                    }
                    if out.stop_execution {
                        result.stop_execution = true;
                    }
                    if let Some(new_req) = &out.request {
                        raw_method = new_req.method.clone();
                        raw_url = new_req.url.clone();
                        raw_headers = new_req.headers.clone();
                        body_override = Some(new_req.body.clone());
                    }
                    if out.skip_request {
                        // bru.runner.skipRequest(): the request is not
                        // sent; the result is the original's skipped
                        // shape with the pre-request test results kept.
                        result.status = "skipped".to_string();
                        result.skipped = true;
                        result.resp_status = json!("skipped");
                        result.resp_status_text =
                            Some("request skipped via pre-request script".to_string());
                        result.req_method = Some(raw_method.clone());
                        result.req_url = Some(raw_url.clone());
                        result.run_duration = started.elapsed().as_secs_f64();
                        print_test_results(
                            "Pre-Request Tests",
                            &result.pre_request_test_results,
                        );
                        return result;
                    }
                }
                Err(e) => {
                    // Pre-request script errors are request errors in
                    // the original (early return, status 'error').
                    eprintln!("{}", crate::color::red(&format!("[{rel}] Pre-request script error:")));
                    eprintln!("{e}");
                    print_error_line(&rel, &e);
                    result.error = Some(e);
                    result.run_duration = started.elapsed().as_secs_f64();
                    return result;
                }
            }
        }

        // URL: interpolate, substitute path params, append query params
        let mut url_str = ctx.interpolate(&raw_url);
        url_str = substitute_path_params(
            &url_str,
            &item
                .request
                .params
                .iter()
                .filter(|p| p.kind == "path")
                .cloned()
                .collect::<Vec<_>>(),
            &ctx,
        );
        // run-single-request.js: prepend http:// when no explicit scheme,
        // then apply settings.encodeUrl.
        if !has_explicit_scheme(&url_str) {
            url_str = format!("http://{url_str}");
        }
        if item.request.settings.encode_url {
            url_str = encode_url(&url_str);
        }
        let mut url = match reqwest::Url::parse(&url_str) {
            Ok(u) => u,
            Err(e) => {
                let msg = format!("Invalid URL: {e}");
                print_error_line(&rel, &msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                return result;
            }
        };
        {
            // Only touch the query when there is something to add:
            // Url::query_pairs_mut() on a query-less URL leaves a
            // trailing "?" in the serialized URL, which the original
            // never produces (visible in report request URLs and in
            // the JUnit classname).
            let apikey_query = auth.mode == "apikey"
                && auth
                    .apikey
                    .as_ref()
                    .map(|(_, _, placement)| placement == "queryparams")
                    .unwrap_or(false);
            // `query {}` block pairs are parsed and interpolated but
            // never applied to the URL: the published CLI 1.16.0's
            // prepare-request has no code that applies them (only
            // `params:query` pairs would be applied, and files using
            // those are rejected before execution — see §9.1). This
            // reproduces the original bug by design.
            let has_query_params = item
                .request
                .params
                .iter()
                .any(|p| p.enabled && p.kind == "query" && !p.query_block);
            if has_query_params || apikey_query {
                let mut qp = url.query_pairs_mut();
                for p in item
                    .request
                    .params
                    .iter()
                    .filter(|p| p.enabled && p.kind == "query" && !p.query_block)
                {
                    qp.append_pair(&ctx.interpolate(&p.name), &ctx.interpolate(&p.value));
                }
                if apikey_query {
                    if let Some((k, v, _)) = &auth.apikey {
                        // prepare-request.js uses searchParams.set:
                        // an existing pair with the same name is replaced
                        let (k, v) = (ctx.interpolate(k), ctx.interpolate(v));
                        drop(qp);
                        set_query_param(&mut url, &k, &v);
                    }
                }
            }
        }

        // Headers (interpolated; raw_headers already reflects any
        // pre-request script rewrite)
        let mut headers: Vec<(String, String)> = raw_headers
            .iter()
            .map(|(n, v)| (ctx.interpolate(n), ctx.interpolate(v)))
            .collect();
        let has_content_type = headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"));
        let set_header = |headers: &mut Vec<(String, String)>, name: &str, value: String| {
            if let Some(h) = headers.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                h.1 = value;
            } else {
                headers.push((name.to_string(), value));
            }
        };

        // Body construction (body / effective_mode were computed before
        // the pre-request script phase above).
        let mut req_data: Option<Value> = None;
        let mut multipart_form: Option<reqwest::blocking::multipart::Form> = None;
        let mut body_bytes: Option<Vec<u8>> = None;
        let mut body_form: Option<Vec<(String, String)>> = None;
        let mut default_content_type: Option<&str> = None;

        match effective_mode {
            "json" => {
                // prepare-request.js: the JSON body is decommented, and
                // an empty (or comment-only) body sends neither a body
                // nor a Content-Type.
                let raw = body.json.clone().unwrap_or_default();
                let text = ctx.interpolate(&decomment(&raw));
                if !text.trim().is_empty() {
                    req_data = Some(
                        serde_json::from_str::<Value>(&text)
                            .map(|v| interpolate_json(&v, &ctx))
                            .unwrap_or_else(|_| json!(text)),
                    );
                    body_bytes = Some(text.into_bytes());
                    default_content_type = Some("application/json");
                }
            }
            "text" => {
                let text = ctx.interpolate(body.text.as_deref().unwrap_or(""));
                req_data = Some(json!(text));
                body_bytes = Some(text.into_bytes());
                default_content_type = Some("text/plain");
            }
            "xml" => {
                let text = ctx.interpolate(body.xml.as_deref().unwrap_or(""));
                req_data = Some(json!(text));
                body_bytes = Some(text.into_bytes());
                default_content_type = Some("application/xml");
            }
            "sparql" => {
                let text = ctx.interpolate(body.sparql.as_deref().unwrap_or(""));
                req_data = Some(json!(text));
                body_bytes = Some(text.into_bytes());
                default_content_type = Some("application/sparql-query");
            }
            "formUrlEncoded" => {
                let pairs: Vec<(String, String)> = body
                    .form_url_encoded
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| (ctx.interpolate(&p.name), ctx.interpolate(p.value_str())))
                    .collect();
                let encoded = pairs
                    .iter()
                    .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
                    .collect::<Vec<_>>()
                    .join("&");
                req_data = Some(json!(encoded));
                body_form = Some(pairs);
                default_content_type = Some("application/x-www-form-urlencoded");
            }
            "multipartForm" => {
                let mut form = reqwest::blocking::multipart::Form::new();
                for p in body.multipart.iter().filter(|p| p.enabled) {
                    let name = ctx.interpolate(&p.name);
                    if p.is_file {
                        for fpath in p.value.split('|') {
                            let fpath = ctx.interpolate(fpath.trim());
                            let full = self.collection.root_path.join(&fpath);
                            match std::fs::read(&full) {
                                Ok(bytes) => {
                                    let fname = Path::new(&fpath)
                                        .file_name()
                                        .map(|f| f.to_string_lossy().to_string())
                                        .unwrap_or_else(|| "file".to_string());
                                    let mut part = reqwest::blocking::multipart::Part::bytes(bytes.clone())
                                        .file_name(fname.clone());
                                    if !p.content_type.is_empty() {
                                        // mime_str consumes the part; on an invalid
                                        // mime string fall back to the part without it
                                        part = match part.mime_str(&p.content_type) {
                                            Ok(m) => m,
                                            Err(_) => reqwest::blocking::multipart::Part::bytes(bytes)
                                                .file_name(fname),
                                        };
                                    }
                                    form = form.part(name.clone(), part);
                                }
                                Err(e) => {
                                    let msg = format!("Could not read file {fpath}: {e}");
                                    print_error_line(&rel, &msg);
                                    result.error = Some(msg);
                                    result.run_duration = started.elapsed().as_secs_f64();
                                    return result;
                                }
                            }
                        }
                    } else {
                        // text part; createFormData passes contentType through
                        // when the part carries an @contentType(...) note
                        let text_value = ctx.interpolate(&p.value);
                        let mut part =
                            reqwest::blocking::multipart::Part::text(text_value.clone());
                        if !p.content_type.is_empty() {
                            part = match part.mime_str(&p.content_type) {
                                Ok(m) => m,
                                Err(_) => {
                                    reqwest::blocking::multipart::Part::text(text_value)
                                }
                            };
                        }
                        form = form.part(name, part);
                    }
                }
                multipart_form = Some(form);
                default_content_type = Some("multipart/form-data");
            }
            "file" => {
                if let Some(fp) = body.file.iter().find(|f| f.selected) {
                    let fpath = ctx.interpolate(&fp.file_path);
                    let full = self.collection.root_path.join(&fpath);
                    match std::fs::read(&full) {
                        Ok(bytes) => {
                            body_bytes = Some(bytes);
                            default_content_type = Some(if fp.content_type.is_empty() {
                                "application/octet-stream"
                            } else {
                                // leak is acceptable for process lifetime
                                Box::leak(fp.content_type.clone().into_boxed_str()) as &str
                            });
                        }
                        Err(e) => {
                            let msg = format!("Could not read file {fpath}: {e}");
                            print_error_line(&rel, &msg);
                            result.error = Some(msg);
                            result.run_duration = started.elapsed().as_secs_f64();
                            return result;
                        }
                    }
                }
            }
            "graphql" => {
                // prepare-request.js builds {query, variables} with
                // variables defaulting to '{}'; run-single-request.js then
                // JSON-parses the interpolated variables and throws on
                // invalid JSON ("Failed to parse GraphQL variables").
                let query = ctx.interpolate(body.graphql_query.as_deref().unwrap_or(""));
                let mut obj = Map::new();
                obj.insert("query".into(), json!(query));
                let vars_text = ctx.interpolate(&decomment(
                    body.graphql_vars.as_deref().unwrap_or("{}"),
                ));
                let vars_text = if vars_text.trim().is_empty() { "{}".to_string() } else { vars_text };
                match serde_json::from_str::<Value>(&vars_text) {
                    Ok(v) => {
                        obj.insert("variables".into(), v);
                    }
                    Err(e) => {
                        let msg = format!("Failed to parse GraphQL variables: {e}");
                        print_error_line(&rel, &msg);
                        result.error = Some(msg);
                        result.run_duration = started.elapsed().as_secs_f64();
                        return result;
                    }
                }
                let value = Value::Object(obj);
                req_data = Some(value.clone());
                body_bytes = Some(value.to_string().into_bytes());
                default_content_type = Some("application/json");
            }
            _ => {}
        }

        // Pre-request script body override (req.setBody(...)).
        if let Some(override_body) = &body_override {
            multipart_form = None;
            match override_body {
                None => {
                    body_bytes = None;
                    body_form = None;
                    req_data = None;
                }
                Some(Value::String(s)) => {
                    let s = ctx.interpolate(s);
                    req_data = Some(json!(s));
                    body_form = None;
                    body_bytes = Some(s.into_bytes());
                }
                Some(v) => {
                    if effective_mode == "formUrlEncoded" {
                        if let Value::Object(obj) = v {
                            let pairs: Vec<(String, String)> = obj
                                .iter()
                                .map(|(k, val)| (k.clone(), value_to_string(val)))
                                .collect();
                            let encoded = pairs
                                .iter()
                                .map(|(k, val)| {
                                    format!("{}={}", form_encode(k), form_encode(val))
                                })
                                .collect::<Vec<_>>()
                                .join("&");
                            req_data = Some(json!(encoded));
                            body_form = Some(pairs);
                            body_bytes = None;
                        }
                    } else {
                        req_data = Some(v.clone());
                        body_form = None;
                        body_bytes =
                            Some(serde_json::to_string(v).unwrap_or_default().into_bytes());
                        if default_content_type.is_none() {
                            default_content_type = Some("application/json");
                        }
                    }
                }
            }
        }

        if !has_content_type {
            if let Some(ct) = default_content_type {
                if effective_mode != "multipartForm" {
                    headers.push(("content-type".to_string(), ct.to_string()));
                }
            }
        }
        // body:file with an explicit @contentType: prepare-request.js sets
        // the content-type header from the file entry unconditionally.
        if effective_mode == "file" {
            if let Some(fp) = body.file.iter().find(|f| f.selected) {
                if !fp.content_type.is_empty() {
                    let ct = fp.content_type.clone();
                    set_header(&mut headers, "content-type", ct);
                }
            }
        }

        // Auth dispatch. Failures in oauth1/oauth2/edgegrid setup are
        // request errors in the original (the request is not sent).
        let mut ntlm_creds: Option<(String, String, String)> = None;
        let mut digest_creds: Option<(String, String)> = None;
        match auth.mode.as_str() {
            "basic" => {
                if let Some((u, p)) = &auth.basic {
                    let cred = format!("{}:{}", ctx.interpolate(u), ctx.interpolate(p));
                    set_header(
                        &mut headers,
                        "Authorization",
                        format!("Basic {}", base64_encode(cred.as_bytes())),
                    );
                }
            }
            "bearer" => {
                if let Some(t) = &auth.bearer_token {
                    set_header(&mut headers, "Authorization", format!("Bearer {}", ctx.interpolate(t)));
                }
            }
            "apikey" => {
                if let Some((k, v, placement)) = &auth.apikey {
                    if placement == "header" {
                        set_header(&mut headers, &ctx.interpolate(k), ctx.interpolate(v));
                    }
                }
            }
            "wsse" => {
                if let Some((u, p)) = &auth.wsse {
                    set_header(
                        &mut headers,
                        "X-WSSE",
                        wsse::wsse_header_now(&ctx.interpolate(u), &ctx.interpolate(p)),
                    );
                }
            }
            "digest" => {
                // prepare-request.js only attaches digestConfig; the
                // challenge/response itself happens after a 401 (see the
                // digest retry below). Missing fields disable it upstream
                // with a warning.
                if let Some((u, p)) = &auth.digest {
                    let (u, p) = (ctx.interpolate(u), ctx.interpolate(p));
                    if u.trim().is_empty() || p.trim().is_empty() {
                        eprintln!(
                            "[bru-rs] warning: Required Digest Auth fields (username/password) are not present: {rel}"
                        );
                    } else {
                        digest_creds = Some((u, p));
                    }
                }
            }
            "awsv4" => {
                let cfg = awsv4::resolve_credentials(&awsv4_config(&auth, &ctx));
                if cfg.access_key_id.trim().is_empty() || cfg.secret_access_key.trim().is_empty() {
                    // awsv4auth-helper: no interceptor is installed and
                    // the request goes out unsigned.
                    eprintln!("[bru-rs] warning: Required Auth Fields are not present: {rel}");
                } else {
                    let body_for_sign: Vec<u8> = if let Some(b) = &body_bytes {
                        b.clone()
                    } else if let Some(pairs) = &body_form {
                        pairs
                            .iter()
                            .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
                            .collect::<Vec<_>>()
                            .join("&")
                            .into_bytes()
                    } else {
                        Vec::new()
                    };
                    match awsv4::sign_request(
                        &cfg,
                        &raw_method,
                        &url.to_string(),
                        &headers,
                        &body_for_sign,
                        &awsv4::amz_date_now(),
                    ) {
                        Ok(parts) => {
                            for (k, v) in &parts.added_headers {
                                set_header(&mut headers, k, v.clone());
                            }
                            set_header(&mut headers, "Authorization", parts.authorization.clone());
                        }
                        Err(e) => {
                            print_error_line(&rel, &e);
                            result.error = Some(e);
                            result.run_duration = started.elapsed().as_secs_f64();
                            return result;
                        }
                    }
                }
            }
            "ntlm" => {
                if let Some((u, p, d)) = &auth.ntlm {
                    ntlm_creds = Some((
                        ctx.interpolate(u),
                        ctx.interpolate(p),
                        ctx.interpolate(d),
                    ));
                }
            }
            "oauth1" => {
                let cfg = oauth1_config(&auth, &ctx);
                let form_params: Vec<(String, String)> = if effective_mode == "formUrlEncoded" {
                    body_form.clone().unwrap_or_default()
                } else {
                    Vec::new()
                };
                let body_text = body_bytes
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                match oauth1::authorize(
                    &cfg,
                    &raw_method,
                    &url.to_string(),
                    &form_params,
                    Some(&body_text),
                    None,
                    None,
                ) {
                    Ok(data) => {
                        match cfg.placement.as_deref().unwrap_or("header") {
                            "query" => {
                                for (k, v) in &data.params {
                                    set_query_param(&mut url, k, v);
                                }
                            }
                            "body" => {
                                let mut pairs = body_form.clone().unwrap_or_default();
                                for (k, v) in &data.params {
                                    if let Some(existing) =
                                        pairs.iter_mut().find(|(n, _)| n == k)
                                    {
                                        existing.1 = v.clone();
                                    } else {
                                        pairs.push((k.clone(), v.clone()));
                                    }
                                }
                                let encoded = pairs
                                    .iter()
                                    .map(|(k, v)| {
                                        format!("{}={}", form_encode(k), form_encode(v))
                                    })
                                    .collect::<Vec<_>>()
                                    .join("&");
                                req_data = Some(json!(encoded));
                                body_form = Some(pairs);
                                body_bytes = None;
                                if effective_mode != "formUrlEncoded" {
                                    set_header(
                                        &mut headers,
                                        "Content-Type",
                                        "application/x-www-form-urlencoded".to_string(),
                                    );
                                }
                            }
                            _ => {
                                set_header(
                                    &mut headers,
                                    "Authorization",
                                    data.to_header(cfg.realm.as_deref()),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        print_error_line(&rel, &e);
                        result.error = Some(e);
                        result.run_duration = started.elapsed().as_secs_f64();
                        return result;
                    }
                }
            }
            "oauth2" => {
                match self.oauth2_token_for(&auth, &ctx) {
                    Ok(Some((header_value, query_pair))) => {
                        if let Some(hv) = header_value {
                            set_header(&mut headers, "Authorization", hv);
                        }
                        if let Some((k, v)) = query_pair {
                            set_query_param(&mut url, &k, &v);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        // run-single-request.js: a token fetch error
                        // is logged and the request proceeds without
                        // a token; the run is not failed.
                        eprintln!("OAuth2 token fetch error: {e}");
                    }
                }
            }
            "akamai-edgegrid" => {
                let cfg = edgegrid_config(&auth, &ctx);
                let body_text = if let Some(b) = &body_bytes {
                    String::from_utf8_lossy(b).into_owned()
                } else if let Some(pairs) = &body_form {
                    pairs
                        .iter()
                        .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
                        .collect::<Vec<_>>()
                        .join("&")
                } else {
                    String::new()
                };
                match edgegrid::sign_edgegrid_request(
                    &cfg,
                    &raw_method,
                    &url.to_string(),
                    &headers,
                    &body_text,
                ) {
                    Ok(sig) => set_header(&mut headers, "Authorization", sig),
                    Err(e) => {
                        print_error_line(&rel, &e);
                        result.error = Some(e);
                        result.run_duration = started.elapsed().as_secs_f64();
                        return result;
                    }
                }
            }
            "none" | "" => {}
            other => {
                eprintln!(
                    "[bru-rs] note: auth mode '{other}' is not supported; sending without it: {rel}"
                );
            }
        }

        // Snapshot for the report
        let mut req_headers_map = Map::new();
        for (n, v) in &headers {
            req_headers_map.insert(n.clone(), json!(v));
        }
        result.req_method = Some(raw_method.clone());
        result.req_url = Some(url.to_string());
        result.req_headers = Some(req_headers_map);
        result.req_data = req_data.clone();

        // Client: cached per transport configuration (redirect/timeout
        // settings are per request; cookies/proxy/certs/http-version are
        // resolved per request URL).
        let follow = item.request.settings.follow_redirects.unwrap_or(true);
        // run-single-request.js: settings.maxRedirects ?? request.maxRedirects
        // ?? 5; invalid or negative falls back to 5; followRedirects=false
        // forces 0. parse_settings already maps non-numeric to None.
        let max_redir = item.request.settings.max_redirects.unwrap_or(5);
        let client = match self.client_for(
            &url,
            &url.to_string(),
            &ctx,
            follow,
            max_redir,
            item.request.settings.timeout_ms,
        ) {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                print_error_line(&rel, &msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                return result;
            }
        };
        if self.options.verbose {
            eprintln!("[verbose] {} {}", raw_method, url);
            for (n, v) in &headers {
                eprintln!("[verbose] > {n}: {v}");
            }
        }

        let method = reqwest::Method::from_bytes(raw_method.as_bytes())
            .unwrap_or(reqwest::Method::GET);
        // One send attempt; replayable bodies (bytes / form pairs) can be
        // re-sent for the NTLM handshake, multipart forms cannot.
        let replayable = multipart_form.is_none();
        let send_once = |extra_auth: Option<&str>| -> Result<reqwest::blocking::Response, reqwest::Error> {
            let mut builder = client.request(method.clone(), url.clone());
            for (n, v) in &headers {
                builder = builder.header(n.as_str(), v.as_str());
            }
            if let Some(a) = extra_auth {
                builder = builder.header("Authorization", a);
            }
            if let Some(pairs) = &body_form {
                builder = builder.form(pairs);
            } else if let Some(bytes) = &body_bytes {
                builder = builder.body(bytes.clone());
            }
            builder.send()
        };
        let send_start = Instant::now();
        let mut response = if let Some(form) = multipart_form {
            let mut builder = client.request(method.clone(), url.clone());
            for (n, v) in &headers {
                builder = builder.header(n.as_str(), v.as_str());
            }
            builder.multipart(form).send()
        } else {
            send_once(None)
        };

        // NTLM 3-way handshake (Type1 → Type2 → Type3) on the same
        // client, whose connection pool reuses the keep-alive
        // connection, as axios-ntlm does. The MIC is computed here over
        // the full transcript (auth_ext leaves it zeroed): with no key
        // exchange performed, the session key is the session base key
        // from compute_ntlmv2, and MIC = HMAC-MD5(session key,
        // Type1 || Type2 || Type3-with-zero-MIC) at offset 72 when the
        // server negotiated a version field.
        if let (Some((nuser, npass, ndomain)), true) = (&ntlm_creds, replayable) {
            let challenged = response.as_ref().map(|r| {
                r.status().as_u16() == 401
                    && r.headers()
                        .get_all("www-authenticate")
                        .iter()
                        .filter_map(|v| v.to_str().ok())
                        .any(|v| ntlm::is_ntlm_auth_header(v))
            });
            if challenged.unwrap_or(false) {
                if let Ok(handshake) = self.ntlm_handshake(
                    &send_once,
                    nuser,
                    npass,
                    ndomain,
                    response.as_ref().ok(),
                ) {
                    if let Some(final_resp) = handshake {
                        response = Ok(final_resp);
                    }
                }
            }
        }
        // Digest challenge/response (digestauth-helper.js): on a 401
        // carrying a Digest challenge, and only when the request did not
        // already carry an Authorization header, retry exactly once with
        // the computed Authorization: Digest header. Multipart bodies
        // cannot be replayed, so they are not retried.
        if let (Some((duser, dpass)), true) = (&digest_creds, replayable) {
            let challenge = response.as_ref().ok().and_then(|r| {
                if r.status().as_u16() != 401 {
                    return None;
                }
                if headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("authorization")) {
                    return None;
                }
                let values: Vec<String> = r
                    .headers()
                    .get_all("www-authenticate")
                    .iter()
                    .filter_map(|v| v.to_str().ok().map(|s| s.to_string()))
                    .collect();
                digest::find_challenge(values.iter().map(|s| s.as_str()))
            });
            if let Some(challenge) = challenge {
                let uri = {
                    let mut u = url.path().to_string();
                    if let Some(q) = url.query() {
                        u.push('?');
                        u.push_str(q);
                    }
                    if u.is_empty() {
                        u.push('/');
                    }
                    u
                };
                match digest::authorization_header(
                    duser,
                    dpass,
                    &raw_method,
                    &uri,
                    &challenge,
                    &digest::generate_cnonce(),
                ) {
                    Ok(auth_value) => {
                        if let Ok(retry) = send_once(Some(&auth_value)) {
                            response = Ok(retry);
                        }
                    }
                    Err(e) => {
                        // Upstream rejects the 401 in this case (e.g. an
                        // unsupported algorithm); the 401 response stands
                        // as the result and the failure is only logged.
                        eprintln!("[bru-rs] warning: digest auth failed: {e}: {rel}");
                    }
                }
            }
        }
        let elapsed_ms = send_start.elapsed().as_millis() as u64;

        let resp = match response {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                print_error_line(&rel, &msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                // runtime vars may have been set by pre-request phase in the
                // original even on error; nothing to persist here
                self.base_ctx.runtime.clone_from(&ctx.runtime);
                self.base_ctx.env_vars.clone_from(&ctx.env_vars);
                self.base_ctx.global_env_vars.clone_from(&ctx.global_env_vars);
                return result;
            }
        };

        let status = resp.status().as_u16();
        let status_text = resp
            .status()
            .canonical_reason()
            .unwrap_or("")
            .to_string();
        let http_version = format!("{:?}", resp.version())
            .replace("HTTP/", "")
            .replace("HTTP/0.9", "0.9");
        let resp_url = resp.url().to_string();
        let mut resp_headers: Vec<(String, String)> = Vec::new();
        let mut resp_headers_map = Map::new();
        let mut content_type = String::new();
        for (name, value) in resp.headers().iter() {
            let v = value.to_str().unwrap_or("").to_string();
            if name.as_str().eq_ignore_ascii_case("content-type") {
                content_type = v.clone();
            }
            resp_headers.push((name.as_str().to_lowercase(), v.clone()));
            resp_headers_map.insert(name.as_str().to_string(), json!(v));
        }
        let bytes = resp.bytes().unwrap_or_default();
        let size = bytes.len();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let data: Value = if content_type.contains("json") {
            serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!(text))
        } else {
            json!(text)
        };

        // run-single-request.js: the path in green, the
        // " (status text) - N ms" suffix dim.
        println!(
            "{}{}",
            crate::color::green(&strip_extension(&rel)),
            crate::color::dim(&format!(" ({status} {status_text}) - {elapsed_ms} ms"))
        );
        if self.options.verbose {
            eprintln!("[verbose] < {status} {status_text} ({http_version})");
            for (n, v) in &resp_headers {
                eprintln!("[verbose] < {n}: {v}");
            }
        }

        let res_info = ResponseInfo {
            status,
            status_text: status_text.clone(),
            headers: resp_headers.clone(),
            body: data.clone(),
            response_time_ms: elapsed_ms,
        };
        let req_info = RequestInfo {
            method: raw_method.clone(),
            url: url.to_string(),
        };

        print_test_results("Pre-Request Tests", &result.pre_request_test_results);

        // Post-response vars (before assertions, as in the original);
        // inherited roots first (mergeVars order), then the request's.
        let mut post_vars: Vec<&Pair> = Vec::new();
        for r in root_refs.iter().flatten() {
            post_vars.extend(r.vars_res.iter());
        }
        post_vars.extend(item.request.vars_res.iter());
        for v in post_vars.iter().filter(|v| v.enabled) {
            match eval_var_expr(v.value_str(), &req_info, &res_info, &ctx) {
                Ok(val) => {
                    ctx.runtime.insert(v.name.clone(), jsvalue_to_value(val));
                }
                Err(_) => {
                    // original collects these errors and only surfaces them
                    // in the app UI; the CLI ignores them
                }
            }
        }

        // Post-response script (script:post-response). Its test() calls
        // land in postResponseTestResults; a script error becomes a
        // synthetic failed test and execution continues, as in the
        // original.
        if !post_script.is_empty() {
            let sres = ScriptResponse {
                status,
                status_text: status_text.clone(),
                headers: resp_headers.clone(),
                body: data.clone(),
                body_text: text.clone(),
                response_time_ms: elapsed_ms,
            };
            let sreq = ScriptRequest {
                method: raw_method.clone(),
                url: url.to_string(),
                headers: headers.clone(),
                body: req_data.clone(),
            };
            let scopes = scopes_from_ctx(&ctx, &self.collection.name);
            match run_script_with_sender(
                ScriptKind::PostResponse,
                &post_script,
                scopes,
                Some(&sreq),
                Some(&sres),
                Some(&|cfg: &Value| self.send_script_request(cfg)),
            ) {
                Ok(out) => {
                    for line in &out.console_output {
                        println!("{line}");
                    }
                    apply_scopes(&mut ctx, &out.scopes);
                    result.post_response_test_results =
                        script_tests_to_entries(&out.test_results);
                    if out.next_request.is_some() {
                        result.next_request = out.next_request.clone();
                    }
                    if out.stop_execution {
                        result.stop_execution = true;
                    }
                }
                Err(e) => {
                    eprintln!("{}", crate::color::red(&format!("[{rel}] Post-response script error:")));
                    eprintln!("{e}");
                    result.post_response_test_results = vec![TestResultEntry {
                        description: "Post-Response Script Error".to_string(),
                        status: "fail".to_string(),
                        error: Some(e),
                    }];
                }
            }
            print_test_results("Post-Response Tests", &result.post_response_test_results);
        }

        // Assertions
        if !item.request.assertions.is_empty() {
            let mut uid_gen = || self.next_uid();
            let results = run_assertions(&item.request.assertions, &req_info, &res_info, &ctx, &mut uid_gen);
            if !results.is_empty() {
                // The published CLI 1.16.0 prints each assertion as
                // "assert: <lhs>: <rhs>" with no section header.
                for r in &results {
                    let msg = format!("assert: {}: {}", r.lhs_expr, r.rhs_expr);
                    if r.status == "pass" {
                        println!(
                            "{}{}",
                            crate::color::green("   ✓ "),
                            crate::color::dim(&msg)
                        );
                    } else {
                        println!(
                            "{}{}",
                            crate::color::red("   ✕ "),
                            crate::color::red(&msg)
                        );
                        if let Some(e) = &r.error {
                            println!("{}", crate::color::red(&format!("      {e}")));
                        }
                    }
                }
            }
            result.assertion_results = results;
        }

        // Tests script (the `tests` block plus inherited tests). A
        // script error becomes a synthetic failed test, as in the
        // original; test() failures are recorded, not thrown.
        if !tests_script.is_empty() {
            let sres = ScriptResponse {
                status,
                status_text: status_text.clone(),
                headers: resp_headers.clone(),
                body: data.clone(),
                body_text: text.clone(),
                response_time_ms: elapsed_ms,
            };
            let sreq = ScriptRequest {
                method: raw_method.clone(),
                url: url.to_string(),
                headers: headers.clone(),
                body: req_data.clone(),
            };
            let scopes = scopes_from_ctx(&ctx, &self.collection.name);
            match run_script_with_sender(
                ScriptKind::Tests,
                &tests_script,
                scopes,
                Some(&sreq),
                Some(&sres),
                Some(&|cfg: &Value| self.send_script_request(cfg)),
            ) {
                Ok(out) => {
                    for line in &out.console_output {
                        println!("{line}");
                    }
                    apply_scopes(&mut ctx, &out.scopes);
                    result.test_results = script_tests_to_entries(&out.test_results);
                    if out.next_request.is_some() {
                        result.next_request = out.next_request.clone();
                    }
                    if out.stop_execution {
                        result.stop_execution = true;
                    }
                }
                Err(e) => {
                    eprintln!("{}", crate::color::red(&format!("[{rel}] Test script error:")));
                    eprintln!("{e}");
                    result.test_results = vec![TestResultEntry {
                        description: "Test Script Error".to_string(),
                        status: "fail".to_string(),
                        error: Some(e),
                    }];
                }
            }
            print_test_results("Tests", &result.test_results);
        }

        result.resp_status = json!(status);
        result.resp_status_text = Some(status_text);
        result.resp_http_version = Some(http_version);
        result.resp_headers = Some(resp_headers_map);
        result.resp_data = data;
        result.resp_url = Some(resp_url);
        result.response_time = elapsed_ms;
        result.size = size;
        result.error = None;
        result.status = "pass".to_string();
        result.run_duration = started.elapsed().as_secs_f64();

        // persist runtime var changes for subsequent requests
        self.base_ctx.runtime.clone_from(&ctx.runtime);
        self.base_ctx.env_vars.clone_from(&ctx.env_vars);
        self.base_ctx.global_env_vars.clone_from(&ctx.global_env_vars);
        result
    }
}

/// Build a skipped result (bail), mirroring createSkippedResult in run.js.
pub fn skipped_result(item: &RequestItem, root: &Path, reason: &str) -> RunResult {
    let rel = rel_path(root, &item.pathname);
    RunResult {
        test_filename: rel.clone(),
        req_method: if item.request.method.is_empty() {
            None
        } else {
            Some(item.request.method.clone())
        },
        req_url: if item.request.url.is_empty() {
            None
        } else {
            Some(item.request.url.clone())
        },
        req_headers: None,
        req_data: None,
        resp_status: json!("skipped"),
        resp_status_text: None,
        resp_http_version: None,
        resp_headers: None,
        resp_data: Value::Null,
        resp_url: None,
        response_time: 0,
        size: 0,
        error: None,
        status: "skipped".to_string(),
        assertion_results: Vec::new(),
        test_results: Vec::new(),
        pre_request_test_results: Vec::new(),
        post_response_test_results: Vec::new(),
        next_request: None,
        stop_execution: false,
        run_duration: 0.0,
        suitename: strip_extension(&item.pathname.to_string_lossy()),
        name: item.name.clone(),
        path: rel,
        skipped: true,
        skip_reason: Some(reason.to_string()),
        reduced_response: true,
    }
}

/// Build a result for a file that failed to parse (createSkippedFileResults).
pub fn skipped_file_result(path: &Path, root: &Path, error: &str) -> RunResult {
    let rel = rel_path(root, path);
    RunResult {
        test_filename: rel.clone(),
        req_method: None,
        req_url: None,
        req_headers: None,
        req_data: None,
        resp_status: json!("skipped"),
        resp_status_text: Some(error.to_string()),
        resp_http_version: None,
        resp_headers: None,
        resp_data: Value::Null,
        resp_url: None,
        response_time: 0,
        size: 0,
        error: Some(error.to_string()),
        status: "skipped".to_string(),
        assertion_results: Vec::new(),
        test_results: Vec::new(),
        pre_request_test_results: Vec::new(),
        post_response_test_results: Vec::new(),
        next_request: None,
        stop_execution: false,
        run_duration: 0.0,
        suitename: strip_extension(&rel),
        name: path.file_name().unwrap_or_default().to_string_lossy().to_string(),
        path: rel,
        skipped: true,
        skip_reason: None,
        reduced_response: true,
    }
}
