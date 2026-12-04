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

#[derive(Debug, Clone, Default)]
pub struct GlobalOptions {
    pub insecure: bool,
    pub cacert: Option<PathBuf>,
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

        match body.mode.as_str() {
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
                        form = form.text(name, ctx.interpolate(&p.value));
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
                let query = ctx.interpolate(body.graphql_query.as_deref().unwrap_or(""));
                let mut obj = Map::new();
                obj.insert("query".into(), json!(query));
                if let Some(vars_raw) = &body.graphql_vars {
                    let vars_text = ctx.interpolate(vars_raw);
                    if let Ok(v) = serde_json::from_str::<Value>(&vars_text) {
                        obj.insert("variables".into(), v);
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
                if body.mode != "multipartForm" {
                    headers.push(("content-type".to_string(), ct.to_string()));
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

        // Client (per request: redirect/timeout settings are per request)
        let mut builder = reqwest::blocking::Client::builder();
        if self.options.insecure {
            builder = builder.danger_accept_invalid_certs(true);
        }
        if let Some(cacert) = &self.options.cacert {
            match std::fs::read(cacert) {
                Ok(pem) => match reqwest::Certificate::from_pem(&pem) {
                    Ok(cert) => builder = builder.add_root_certificate(cert),
                    Err(e) => eprintln!("[bru-rs] warning: could not load --cacert: {e}"),
                },
                Err(e) => eprintln!("[bru-rs] warning: could not read --cacert: {e}"),
            }
        }
        let follow = item.request.settings.follow_redirects.unwrap_or(true);
        let max_redir = item.request.settings.max_redirects.unwrap_or(5);
        builder = builder.redirect(if !follow {
            reqwest::redirect::Policy::none()
        } else {
            reqwest::redirect::Policy::limited(max_redir)
        });
        if let Some(t) = item.request.settings.timeout_ms {
            if t > 0 {
                builder = builder.timeout(std::time::Duration::from_millis(t as u64));
            }
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                println!("{} ({})", strip_extension(&rel), msg);
                result.error = Some(msg);
                result.run_duration = started.elapsed().as_secs_f64();
                return result;
            }
        };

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
