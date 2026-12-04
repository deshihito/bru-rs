//! Request preparation and execution.
//!
//! Source: ref-bruno/packages/bruno-cli/src/runner/prepare-request.js
//! (inheritance merge, auth, body construction) and
//! ref-bruno/packages/bruno-cli/src/runner/run-single-request.js
//! (execution flow, console output, result shape).

use crate::assert::{
    eval_var_expr, jsvalue_to_value, run_assertions, AssertionResult, RequestInfo, ResponseInfo,
};
use crate::bru::{Pair, RequestItem, RootData};
use crate::collection::Collection;
use crate::interp::{interpolate_json, VarContext};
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
        obj.insert("testResults".into(), json!([]));
        obj.insert("preRequestTestResults".into(), json!([]));
        obj.insert("postResponseTestResults".into(), json!([]));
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

pub struct Executor<'a> {
    pub collection: &'a Collection,
    pub base_ctx: VarContext,
    pub options: GlobalOptions,
    pub uid_counter: u64,
    /// Shared cookie jar for the whole run (the original keeps one
    /// module-level tough-cookie jar for the CLI process; see
    /// bruno-requests/src/cookies/index.ts). None when --disable-cookies.
    cookie_jar: Option<std::sync::Arc<reqwest::cookie::Jar>>,
    system_proxy: SystemProxy,
    /// Built clients cached by their transport configuration signature.
    clients: HashMap<String, reqwest::blocking::Client>,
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

        // JS skip notices
        let mut js_blocks: Vec<&str> = Vec::new();
        for r in root_refs.iter().flatten() {
            if r.script_req.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                js_blocks.push("script:pre-request (inherited)");
            }
            if r.script_res.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                js_blocks.push("script:post-response (inherited)");
            }
            if r.tests.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                js_blocks.push("tests (inherited)");
            }
        }
        if item.request.script_req.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            js_blocks.push("script:pre-request");
        }
        if item.request.script_res.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            js_blocks.push("script:post-response");
        }
        if item.request.tests.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            js_blocks.push("tests");
        }
        if !js_blocks.is_empty() {
            eprintln!(
                "[bru-rs] note: JavaScript not executed ({}): {}",
                js_blocks.join(", "),
                rel
            );
        }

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

        // URL: interpolate, substitute path params, append query params
        let mut url_str = ctx.interpolate(&item.request.url);
        for p in item.request.params.iter().filter(|p| p.enabled && p.kind == "path") {
            let name = ctx.interpolate(&p.name);
            let value = ctx.interpolate(&p.value);
            url_str = url_str.replace(&format!(":{name}"), &value);
        }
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
                println!("{} ({})", strip_extension(&rel), msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                return result;
            }
        };
        {
            let mut qp = url.query_pairs_mut();
            for p in item.request.params.iter().filter(|p| p.enabled && p.kind == "query") {
                qp.append_pair(&ctx.interpolate(&p.name), &ctx.interpolate(&p.value));
            }
            if auth.mode == "apikey" {
                if let Some((k, v, placement)) = &auth.apikey {
                    if placement == "queryparams" {
                        qp.append_pair(&ctx.interpolate(k), &ctx.interpolate(v));
                    }
                }
            }
        }

        // Headers (interpolated)
        let mut headers: Vec<(String, String)> = merged_headers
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

        // Body construction
        let body = &item.request.body;
        let mut req_data: Option<Value> = None;
        let mut multipart_form: Option<reqwest::blocking::multipart::Form> = None;
        let mut body_bytes: Option<Vec<u8>> = None;
        let mut body_form: Option<Vec<(String, String)>> = None;
        let mut default_content_type: Option<&str> = None;

        // A graphql-request (meta.type: graphql) whose http block does not
        // repeat `body: graphql` still sends its body:graphql as GraphQL.
        let effective_mode: &str =
            if item.req_type == "graphql-request" && body.graphql_query.is_some()
                && (body.mode.is_empty() || body.mode == "none")
            {
                "graphql"
            } else {
                body.mode.as_str()
            };
        match effective_mode {
            "json" => {
                let raw = body.json.clone().unwrap_or_default();
                let text = ctx.interpolate(&raw);
                req_data = Some(
                    serde_json::from_str::<Value>(&text)
                        .map(|v| interpolate_json(&v, &ctx))
                        .unwrap_or_else(|_| json!(text)),
                );
                body_bytes = Some(text.into_bytes());
                default_content_type = Some("application/json");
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
                                    println!("{} ({})", strip_extension(&rel), msg);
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
                            println!("{} ({})", strip_extension(&rel), msg);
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
                let vars_text = ctx.interpolate(body.graphql_vars.as_deref().unwrap_or("{}"));
                let vars_text = if vars_text.trim().is_empty() { "{}".to_string() } else { vars_text };
                match serde_json::from_str::<Value>(&vars_text) {
                    Ok(v) => {
                        obj.insert("variables".into(), v);
                    }
                    Err(e) => {
                        let msg = format!("Failed to parse GraphQL variables: {e}");
                        println!("{} ({})", strip_extension(&rel), msg);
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

        // Auth headers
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
            "none" | "" => {}
            other => {
                eprintln!(
                    "[bru-rs] note: auth mode '{other}' is not supported in v1; sending without it: {rel}"
                );
            }
        }

        // Snapshot for the report
        let mut req_headers_map = Map::new();
        for (n, v) in &headers {
            req_headers_map.insert(n.clone(), json!(v));
        }
        result.req_method = Some(item.request.method.clone());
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
                println!("{} ({})", strip_extension(&rel), msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                return result;
            }
        };
        if self.options.verbose {
            eprintln!("[verbose] {} {}", item.request.method, url);
            for (n, v) in &headers {
                eprintln!("[verbose] > {n}: {v}");
            }
        }

        let method = reqwest::Method::from_bytes(item.request.method.as_bytes())
            .unwrap_or(reqwest::Method::GET);
        let mut request_builder = client.request(method, url.clone());
        for (n, v) in &headers {
            request_builder = request_builder.header(n.as_str(), v.as_str());
        }
        if let Some(form) = multipart_form {
            request_builder = request_builder.multipart(form);
        } else if let Some(pairs) = body_form {
            request_builder = request_builder.form(&pairs);
        } else if let Some(bytes) = body_bytes {
            request_builder = request_builder.body(bytes);
        }

        let send_start = Instant::now();
        let response = request_builder.send();
        let elapsed_ms = send_start.elapsed().as_millis() as u64;

        let resp = match response {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                println!("{} ({})", strip_extension(&rel), msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                // runtime vars may have been set by pre-request phase in the
                // original even on error; nothing to persist here
                self.base_ctx.runtime.clone_from(&ctx.runtime);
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

        println!(
            "{} ({} {}) - {} ms",
            strip_extension(&rel),
            status,
            status_text,
            elapsed_ms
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
            headers: resp_headers,
            body: data.clone(),
            response_time_ms: elapsed_ms,
        };
        let req_info = RequestInfo {
            method: item.request.method.clone(),
            url: url.to_string(),
        };

        // Post-response vars (before assertions, as in the original)
        for v in item.request.vars_res.iter().filter(|v| v.enabled) {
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

        // Assertions
        if !item.request.assertions.is_empty() {
            let mut uid_gen = || self.next_uid();
            let results = run_assertions(&item.request.assertions, &req_info, &res_info, &ctx, &mut uid_gen);
            if !results.is_empty() {
                println!("Assertions");
                for r in &results {
                    let msg = format!("{}: {}", r.lhs_expr, r.rhs_expr);
                    if r.status == "pass" {
                        println!("   ✓ {msg}");
                    } else {
                        println!("   ✕ {msg}");
                        if let Some(e) = &r.error {
                            println!("      {e}");
                        }
                    }
                }
            }
            result.assertion_results = results;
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
        run_duration: 0.0,
        suitename: strip_extension(&rel),
        name: path.file_name().unwrap_or_default().to_string_lossy().to_string(),
        path: rel,
        skipped: true,
        skip_reason: None,
        reduced_response: true,
    }
}
