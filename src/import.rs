//! `bru import` — conversion of OpenAPI / Postman sources into a
//! Bruno collection, following ref-bruno/packages/bruno-cli/src/
//! commands/import.js and the @usebruno/converters package.
//!
//! Implemented subset (see docs/SPEC.md §9 for what remains):
//! - OpenAPI 3.x (JSON or YAML) and Swagger 2.0: paths/operations,
//!   $ref-resolved parameters (including object-schema query
//!   parameter expansion), request bodies (json / form-urlencoded /
//!   multipart / text / xml) with example generation from schemas,
//!   servers -> the `baseUrl` variable of "Environment 1", tag or
//!   path grouping, basic/bearer/apikey security schemes with
//!   request or collection placement.
//! - Postman v2.x JSON: folder tree, requests (url/headers/body/
//!   auth), collection variables, `--env` environment files, and
//!   the import report (summary + issues). Scripts are dropped
//!   unless --preserve-scripts is passed, matching the original's
//!   default; with --preserve-scripts the original translates
//!   pm.* scripts, which bru-rs does not, so each script becomes a
//!   warning issue instead of being silently lost.
//! - WSDL: the read step and its messages match the original; the
//!   conversion itself is not implemented (measured in SPEC §9)
//!   and fails with an explicit error, never a fake success.
//!
//! Output formats: `opencollection` (yml, the original's default)
//! and `bru`, plus `--output-file` (the collection as JSON, with
//! secret environment values blanked, as in the original).

use crate::color;
use serde_json::{json, Map as JMap, Value as JValue};
use serde_yaml::Value as YValue;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Intermediate representation

#[derive(Debug, Clone, PartialEq)]
pub enum ImportAuth {
    Inherit,
    None,
    Basic(String, String),
    Bearer(String),
    ApiKey(String, String, String), // key, value, placement (header|query)
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImportBody {
    None,
    Json(String),
    Text(String),
    Xml(String),
    Form(Vec<(String, String, bool)>),
    Multipart(Vec<(String, String, bool)>),
}

#[derive(Debug, Clone)]
pub struct ImportRequest {
    pub name: String,
    pub seq: i64,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String, bool)>,
    pub query: Vec<(String, String, bool)>,
    pub path_params: Vec<(String, String, bool)>,
    pub auth: ImportAuth,
    pub body: ImportBody,
    pub docs: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ImportItem {
    Folder {
        name: String,
        seq: i64,
        items: Vec<ImportItem>,
    },
    Request(Box<ImportRequest>),
}

#[derive(Debug, Clone)]
pub struct ImportEnv {
    pub name: String,
    /// (name, value, enabled, secret)
    pub variables: Vec<(String, String, bool, bool)>,
}

#[derive(Debug, Default)]
pub struct ImportCollection {
    pub name: String,
    pub version: Option<String>,
    pub items: Vec<ImportItem>,
    pub environments: Vec<ImportEnv>,
    /// Collection-level variables: (name, value, enabled).
    pub vars: Vec<(String, String, bool)>,
    pub auth: Option<ImportAuth>,
}

#[derive(Debug, Clone)]
pub struct ImportIssue {
    pub severity: &'static str, // "error" | "warning"
    pub path: String,
    pub message: String,
}

fn warning(path: &str, message: impl Into<String>) -> ImportIssue {
    ImportIssue {
        severity: "warning",
        path: path.to_string(),
        message: message.into(),
    }
}

// ---------------------------------------------------------------------------
// Name sanitizing (bruno-common/src/utils/naming.ts)

pub fn sanitize_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20 {
            out.push('-');
        } else {
            out.push(c);
        }
    }
    let out = out.trim_start_matches(|c| c == ' ' || c == '-');
    let out = out.trim_end_matches(|c| c == '.' || c == ' ');
    out.to_string()
}

pub fn validate_name(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > 255 {
        return false;
    }
    let upper = name.to_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper[3..].chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let first = name.chars().next().unwrap();
    if first == ' ' || first == '-' || matches!(first, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (first as u32) < 0x20 {
        return false;
    }
    if name.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20) {
        return false;
    }
    let last = name.chars().last().unwrap();
    if last == '.' || last == ' ' || (last as u32) < 0x20 {
        return false;
    }
    true
}

pub fn validate_name_error(name: &str) -> &'static str {
    if name.is_empty() {
        return "Name cannot be empty.";
    }
    if name.chars().count() > 255 {
        return "Name cannot exceed 255 characters.";
    }
    let upper = name.to_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper[3..].chars().all(|c| c.is_ascii_digit()))
    {
        return "Name cannot be a reserved device name.";
    }
    "Name contains invalid characters or leading/trailing characters that are not allowed."
}

fn unique_name(base: &str, taken: &[String]) -> String {
    if !taken.iter().any(|t| t == base) {
        return base.to_string();
    }
    let mut n = 2;
    loop {
        let candidate = format!("{base} {n}");
        if !taken.iter().any(|t| t == &candidate) {
            return candidate;
        }
        n += 1;
    }
}

// ---------------------------------------------------------------------------
// YAML helpers (OpenAPI documents are read as YAML; JSON is a subset)

fn yget<'a>(v: &'a YValue, key: &str) -> Option<&'a YValue> {
    match v {
        YValue::Mapping(m) => m.get(YValue::String(key.to_string())),
        _ => None,
    }
}

fn ymap(v: &YValue) -> Option<&serde_yaml::Mapping> {
    match v {
        YValue::Mapping(m) => Some(m),
        _ => None,
    }
}

fn yarr<'a>(v: &'a YValue) -> Option<&'a Vec<YValue>> {
    match v {
        YValue::Sequence(s) => Some(s),
        _ => None,
    }
}

fn ystr(v: &YValue) -> Option<String> {
    match v {
        YValue::String(s) => Some(s.clone()),
        YValue::Number(n) => Some(n.to_string()),
        YValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn y2j(v: &YValue) -> JValue {
    match v {
        YValue::Null => JValue::Null,
        YValue::Bool(b) => json!(*b),
        YValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                json!(i)
            } else if let Some(u) = n.as_u64() {
                json!(u)
            } else if let Some(f) = n.as_f64() {
                serde_json::Number::from_f64(f).map(JValue::Number).unwrap_or(JValue::Null)
            } else {
                JValue::Null
            }
        }
        YValue::String(s) => json!(s),
        YValue::Sequence(seq) => JValue::Array(seq.iter().map(y2j).collect()),
        YValue::Mapping(m) => {
            let mut out = JMap::new();
            for (k, val) in m {
                let key = ystr(k).unwrap_or_default();
                out.insert(key, y2j(val));
            }
            JValue::Object(out)
        }
        YValue::Tagged(t) => y2j(&t.value),
    }
}

/// Resolve a local JSON pointer reference like
/// `#/components/schemas/Pet` against the document root.
fn resolve_ref<'a>(root: &'a YValue, reference: &str) -> Option<&'a YValue> {
    let pointer = reference.strip_prefix('#')?;
    let mut cur = root;
    for raw_seg in pointer.split('/') {
        if raw_seg.is_empty() {
            continue;
        }
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        cur = yget(cur, &seg)?;
    }
    Some(cur)
}

fn deref<'a>(root: &'a YValue, v: &'a YValue) -> &'a YValue {
    if let Some(r) = yget(v, "$ref").and_then(ystr) {
        if let Some(target) = resolve_ref(root, &r) {
            return target;
        }
    }
    v
}

fn scalar_string(v: &YValue) -> String {
    match y2j(v) {
        JValue::String(s) => s,
        JValue::Null => String::new(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// OpenAPI / Swagger conversion

pub struct OpenApiOptions {
    pub group_by: String,          // "tags" | "path"
    pub auth_placement: String,    // "request" | "collection"
    pub request_name_source: String, // "summary" | "operationId" | "path"
}

impl Default for OpenApiOptions {
    fn default() -> Self {
        OpenApiOptions {
            group_by: "tags".to_string(),
            auth_placement: "request".to_string(),
            request_name_source: "summary".to_string(),
        }
    }
}

fn schema_example(schema: &YValue, root: &YValue, depth: usize) -> JValue {
    if depth > 16 {
        return JValue::Null;
    }
    let schema = deref(root, schema);
    if let Some(d) = yget(schema, "default") {
        return y2j(d);
    }
    if let Some(e) = yget(schema, "example") {
        return y2j(e);
    }
    if let Some(all) = yget(schema, "allOf").and_then(yarr) {
        // Merge object properties of all entries (approximation of
        // the converter's composition handling).
        let mut merged = JMap::new();
        for part in all {
            if let JValue::Object(o) = schema_example(part, root, depth + 1) {
                for (k, v) in o {
                    merged.insert(k, v);
                }
            }
        }
        if !merged.is_empty() {
            return JValue::Object(merged);
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(list) = yget(schema, key).and_then(yarr) {
            if let Some(first) = list.first() {
                return schema_example(first, root, depth + 1);
            }
        }
    }
    if let Some(en) = yget(schema, "enum").and_then(yarr) {
        if let Some(first) = en.first() {
            return y2j(first);
        }
    }
    let ty = yget(schema, "type").and_then(ystr).unwrap_or_else(|| {
        if yget(schema, "properties").is_some() {
            "object".to_string()
        } else {
            "string".to_string()
        }
    });
    match ty.as_str() {
        "object" => {
            let mut out = JMap::new();
            if let Some(props) = yget(schema, "properties").and_then(ymap) {
                for (k, sub) in props {
                    let key = ystr(k).unwrap_or_default();
                    out.insert(key, schema_example(sub, root, depth + 1));
                }
            }
            JValue::Object(out)
        }
        "array" => {
            let items = yget(schema, "items").cloned().unwrap_or(YValue::Null);
            json!([schema_example(&items, root, depth + 1)])
        }
        "integer" | "number" => json!(0),
        "boolean" => json!(true),
        _ => json!(""),
    }
}

fn param_value(param: &YValue, root: &YValue) -> String {
    if let Some(e) = yget(param, "example") {
        return scalar_string(e);
    }
    if let Some(schema) = yget(param, "schema") {
        let schema = deref(root, schema);
        if let Some(d) = yget(schema, "default") {
            return scalar_string(d);
        }
        if let Some(e) = yget(schema, "example") {
            return scalar_string(e);
        }
    }
    String::new()
}

fn openapi_auth(
    doc: &YValue,
    op: &YValue,
    issues: &mut Vec<ImportIssue>,
    op_path: &str,
) -> ImportAuth {
    let security = yget(op, "security").or_else(|| yget(doc, "security"));
    let Some(reqs) = security.and_then(yarr) else {
        return ImportAuth::Inherit;
    };
    let Some(first) = reqs.first() else {
        return ImportAuth::Inherit;
    };
    let Some(map) = ymap(first) else {
        return ImportAuth::Inherit;
    };
    let Some((scheme_name, _)) = map.iter().next() else {
        return ImportAuth::Inherit;
    };
    let scheme_name = ystr(scheme_name).unwrap_or_default();
    let schemes = yget(doc, "components")
        .and_then(|c| yget(c, "securitySchemes"))
        .or_else(|| yget(doc, "securityDefinitions"));
    let Some(scheme) = schemes.and_then(|s| yget(s, &scheme_name)) else {
        return ImportAuth::Inherit;
    };
    let ty = yget(scheme, "type").and_then(ystr).unwrap_or_default();
    match ty.as_str() {
        "http" => {
            let sub = yget(scheme, "scheme").and_then(ystr).unwrap_or_default();
            match sub.to_lowercase().as_str() {
                "basic" => ImportAuth::Basic(String::new(), String::new()),
                "bearer" => ImportAuth::Bearer(String::new()),
                _ => {
                    issues.push(warning(op_path, format!("HTTP security scheme \"{scheme_name}\" ({sub}) is not supported and was imported without auth")));
                    ImportAuth::Inherit
                }
            }
        }
        "apiKey" => {
            let key = yget(scheme, "name").and_then(ystr).unwrap_or_default();
            let placement = yget(scheme, "in").and_then(ystr).unwrap_or_else(|| "header".to_string());
            ImportAuth::ApiKey(key, String::new(), if placement == "query" { "query".into() } else { "header".into() })
        }
        "oauth2" | "openIdConnect" => {
            issues.push(warning(op_path, format!("Security scheme \"{scheme_name}\" ({ty}) was imported as inherit; configure the OAuth2 credentials in Bruno")));
            ImportAuth::Inherit
        }
        _ => ImportAuth::Inherit,
    }
}

pub fn openapi_to_bruno(doc: &YValue, opts: &OpenApiOptions) -> (ImportCollection, Vec<ImportIssue>) {
    let mut issues: Vec<ImportIssue> = Vec::new();
    let mut collection = ImportCollection::default();

    let title = yget(doc, "info")
        .and_then(|i| yget(i, "title"))
        .and_then(ystr)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Untitled Collection".to_string());
    collection.name = title;
    collection.version = yget(doc, "info").and_then(|i| yget(i, "version")).and_then(ystr);

    let swagger2 = yget(doc, "swagger").is_some();
    // Servers -> Environment 1 with baseUrl.
    let mut server_url: Option<String> = None;
    if swagger2 {
        let scheme = yget(doc, "schemes")
            .and_then(yarr)
            .and_then(|a| a.first())
            .and_then(ystr)
            .unwrap_or_else(|| "https".to_string());
        let host = yget(doc, "host").and_then(ystr).unwrap_or_default();
        let base = yget(doc, "basePath").and_then(ystr).unwrap_or_default();
        if !host.is_empty() {
            server_url = Some(format!("{scheme}://{host}{base}"));
        }
    } else if let Some(servers) = yget(doc, "servers").and_then(yarr) {
        if let Some(first) = servers.first() {
            if let Some(mut url) = yget(first, "url").and_then(ystr) {
                if let Some(vars) = yget(first, "variables").and_then(ymap) {
                    for (k, v) in vars {
                        let key = ystr(k).unwrap_or_default();
                        let default = yget(v, "default").and_then(ystr).unwrap_or_default();
                        url = url.replace(&format!("{{{key}}}"), &default);
                    }
                }
                if !url.is_empty() {
                    server_url = Some(url);
                }
            }
        }
    }
    if let Some(url) = &server_url {
        collection.environments.push(ImportEnv {
            name: "Environment 1".to_string(),
            variables: vec![("baseUrl".to_string(), url.clone(), true, false)],
        });
    }
    let url_prefix = if server_url.is_some() { "{{baseUrl}}" } else { "" };

    let mut root_items: Vec<ImportItem> = Vec::new();
    let methods = ["get", "put", "post", "delete", "patch", "options", "head", "trace"];
    if let Some(paths) = yget(doc, "paths").and_then(ymap) {
        for (path_key, path_item) in paths {
            let path = ystr(path_key).unwrap_or_default();
            let path_item = deref(doc, path_item);
            let shared_params: Vec<YValue> = yget(path_item, "parameters")
                .and_then(yarr)
                .cloned()
                .unwrap_or_default();
            for method in methods {
                let Some(op) = yget(path_item, method) else { continue };
                let op = deref(doc, op);
                let op_label = format!("{} {}", method.to_uppercase(), path);

                // Name.
                let summary = yget(op, "summary").and_then(ystr);
                let operation_id = yget(op, "operationId").and_then(ystr);
                let name = match opts.request_name_source.as_str() {
                    "operationId" => operation_id.clone().or(summary.clone()),
                    "path" => Some(op_label.clone()),
                    _ => summary.clone().or(operation_id.clone()),
                }
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| op_label.clone());

                // Parameters: shared + operation (operation wins).
                let mut params: Vec<YValue> = shared_params.clone();
                if let Some(op_params) = yget(op, "parameters").and_then(yarr) {
                    for p in op_params {
                        let pd = deref(doc, p);
                        let pname = yget(pd, "name").and_then(ystr).unwrap_or_default();
                        let pin = yget(pd, "in").and_then(ystr).unwrap_or_default();
                        params.retain(|existing| {
                            let ed = deref(doc, existing);
                            !(yget(ed, "name").and_then(ystr).as_deref() == Some(pname.as_str())
                                && yget(ed, "in").and_then(ystr).as_deref() == Some(pin.as_str()))
                        });
                        params.push(p.clone());
                    }
                }
                let mut headers: Vec<(String, String, bool)> = Vec::new();
                let mut query: Vec<(String, String, bool)> = Vec::new();
                let mut path_params: Vec<(String, String, bool)> = Vec::new();
                let mut cookie_parts: Vec<String> = Vec::new();
                let mut body_from_params = ImportBody::None;
                for p in &params {
                    let pd = deref(doc, p);
                    let pname = yget(pd, "name").and_then(ystr).unwrap_or_default();
                    let pin = yget(pd, "in").and_then(ystr).unwrap_or_default();
                    let value = param_value(pd, doc);
                    match pin.as_str() {
                        "query" => {
                            // Object-schema parameters expand into
                            // one query param per property.
                            let schema = yget(pd, "schema").map(|s| deref(doc, s));
                            let is_object = schema
                                .map(|s| {
                                    yget(s, "type").and_then(ystr).as_deref() == Some("object")
                                        || yget(s, "properties").is_some()
                                })
                                .unwrap_or(false);
                            if is_object {
                                if let Some(props) = schema.and_then(|s| yget(s, "properties")).and_then(ymap) {
                                    for (pk, pv) in props {
                                        let key = ystr(pk).unwrap_or_default();
                                        let v = yget(pv, "default")
                                            .map(|d| scalar_string(d))
                                            .or_else(|| yget(pv, "example").map(|e| scalar_string(e)))
                                            .unwrap_or_default();
                                        query.push((key, v, true));
                                    }
                                } else {
                                    query.push((pname, value, true));
                                }
                            } else {
                                query.push((pname, value, true));
                            }
                        }
                        "path" => path_params.push((pname, value, true)),
                        "header" => headers.push((pname, value, true)),
                        "cookie" => cookie_parts.push(format!("{pname}={value}")),
                        "body" => {
                            // Swagger 2.0 body parameter.
                            if let Some(schema) = yget(pd, "schema") {
                                let ex = schema_example(schema, doc, 0);
                                body_from_params = ImportBody::Json(
                                    serde_json::to_string_pretty(&ex).unwrap_or_default(),
                                );
                            }
                        }
                        "formData" => {
                            let entry = (pname, value, true);
                            match &mut body_from_params {
                                ImportBody::Form(list) => list.push(entry),
                                ImportBody::Multipart(list) => list.push(entry),
                                _ => {
                                    body_from_params =
                                        ImportBody::Form(vec![entry]);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !cookie_parts.is_empty() {
                    headers.push(("Cookie".to_string(), cookie_parts.join("; "), true));
                }

                // Body.
                let mut body = body_from_params;
                if let Some(rb) = yget(op, "requestBody") {
                    let rb = deref(doc, rb);
                    if let Some(content) = yget(rb, "content").and_then(ymap) {
                        let pick = |pred: &dyn Fn(&str) -> bool| -> Option<(String, YValue)> {
                            content.iter().find_map(|(k, v)| {
                                let ks = ystr(k)?;
                                if pred(&ks) {
                                    Some((ks, v.clone()))
                                } else {
                                    None
                                }
                            })
                        };
                        if let Some((_, media)) = pick(&|k| k == "application/json" || k.ends_with("+json")) {
                            body = ImportBody::Json(media_body_json(&media, doc));
                        } else if let Some((_, media)) = pick(&|k| k == "application/x-www-form-urlencoded") {
                            body = ImportBody::Form(form_pairs(&media, doc));
                        } else if let Some((_, media)) = pick(&|k| k.starts_with("multipart/")) {
                            body = ImportBody::Multipart(form_pairs(&media, doc));
                        } else if let Some((_, media)) = pick(&|k| k == "application/xml" || k == "text/xml") {
                            body = ImportBody::Xml(media_body_text(&media, doc));
                        } else if let Some((_, media)) = pick(&|k| k.starts_with("text/")) {
                            body = ImportBody::Text(media_body_text(&media, doc));
                        } else if let Some((ct, media)) = pick(&|_| true) {
                            issues.push(warning(&op_label, format!("Request body content type \"{ct}\" was imported as text")));
                            body = ImportBody::Text(media_body_text(&media, doc));
                        }
                    }
                }

                // Auth.
                let auth = openapi_auth(doc, op, &mut issues, &op_label);
                let (req_auth, coll_auth) = if opts.auth_placement == "collection" {
                    if collection.auth.is_none() && auth != ImportAuth::Inherit {
                        collection.auth = Some(auth.clone());
                    }
                    (ImportAuth::Inherit, ())
                } else {
                    (auth, ())
                };
                let _ = coll_auth;

                let docs = yget(op, "description")
                    .and_then(ystr)
                    .filter(|d| !d.trim().is_empty() && Some(d) != summary.as_ref());

                let request = ImportRequest {
                    name,
                    seq: 0,
                    method: method.to_uppercase(),
                    url: format!("{url_prefix}{path}"),
                    headers,
                    query,
                    path_params,
                    auth: req_auth,
                    body,
                    docs,
                };

                // Grouping.
                let folder_name: Option<String> = if opts.group_by == "path" {
                    path.split('/').find(|s| !s.is_empty()).map(|s| s.to_string())
                } else {
                    yget(op, "tags")
                        .and_then(yarr)
                        .and_then(|t| t.first())
                        .and_then(ystr)
                };
                match folder_name {
                    Some(fname) => {
                        let idx = root_items.iter().position(|it| matches!(it, ImportItem::Folder { name, .. } if *name == fname));
                        let idx = match idx {
                            Some(i) => i,
                            None => {
                                root_items.push(ImportItem::Folder {
                                    name: fname,
                                    seq: 0,
                                    items: Vec::new(),
                                });
                                root_items.len() - 1
                            }
                        };
                        if let ImportItem::Folder { items, .. } = &mut root_items[idx] {
                            items.push(ImportItem::Request(Box::new(request)));
                        }
                    }
                    None => root_items.push(ImportItem::Request(Box::new(request))),
                }
            }
        }
    }
    assign_seqs(&mut root_items);
    collection.items = root_items;
    (collection, issues)
}

fn media_body_json(media: &YValue, doc: &YValue) -> String {
    if let Some(e) = yget(media, "example") {
        return serde_json::to_string_pretty(&y2j(e)).unwrap_or_default();
    }
    if let Some(examples) = yget(media, "examples").and_then(ymap) {
        if let Some((_, first)) = examples.iter().next() {
            if let Some(v) = yget(first, "value") {
                return serde_json::to_string_pretty(&y2j(v)).unwrap_or_default();
            }
        }
    }
    if let Some(schema) = yget(media, "schema") {
        let ex = schema_example(schema, doc, 0);
        return serde_json::to_string_pretty(&ex).unwrap_or_default();
    }
    String::new()
}

fn media_body_text(media: &YValue, doc: &YValue) -> String {
    if let Some(e) = yget(media, "example") {
        return scalar_string(e);
    }
    if let Some(schema) = yget(media, "schema") {
        return match schema_example(schema, doc, 0) {
            JValue::String(s) => s,
            other => other.to_string(),
        };
    }
    String::new()
}

fn form_pairs(media: &YValue, doc: &YValue) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    if let Some(schema) = yget(media, "schema") {
        let schema = deref(doc, schema);
        if let Some(props) = yget(schema, "properties").and_then(ymap) {
            for (k, sub) in props {
                let key = ystr(k).unwrap_or_default();
                let v = match schema_example(sub, doc, 0) {
                    JValue::String(s) => s,
                    JValue::Null => String::new(),
                    other => other.to_string(),
                };
                out.push((key, v, true));
            }
        }
    }
    out
}

fn assign_seqs(items: &mut [ImportItem]) {
    let mut seq = 1i64;
    for item in items.iter_mut() {
        match item {
            ImportItem::Folder { seq: s, items, .. } => {
                *s = seq;
                seq += 1;
                assign_seqs(items);
            }
            ImportItem::Request(r) => {
                r.seq = seq;
                seq += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Postman conversion

fn jget<'a>(v: &'a JValue, key: &str) -> Option<&'a JValue> {
    v.get(key)
}

fn jstr(v: &JValue) -> Option<String> {
    match v {
        JValue::String(s) => Some(s.clone()),
        JValue::Number(n) => Some(n.to_string()),
        JValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Postman auth values come either as an array of {key, value}
/// entries (v2.1) or as a plain object (v2.0).
fn pm_auth_value(auth: &JValue, kind: &str, key: &str) -> Option<String> {
    let section = jget(auth, kind)?;
    match section {
        JValue::Array(entries) => entries.iter().find_map(|e| {
            if jget(e, "key").and_then(jstr).as_deref() == Some(key) {
                jget(e, "value").and_then(jstr)
            } else {
                None
            }
        }),
        JValue::Object(_) => jget(section, key).and_then(jstr),
        _ => None,
    }
}

fn pm_auth(auth: &JValue, issues: &mut Vec<ImportIssue>, path: &str) -> ImportAuth {
    let ty = jget(auth, "type").and_then(jstr).unwrap_or_default();
    match ty.as_str() {
        "basic" => ImportAuth::Basic(
            pm_auth_value(auth, "basic", "username").unwrap_or_default(),
            pm_auth_value(auth, "basic", "password").unwrap_or_default(),
        ),
        "bearer" => ImportAuth::Bearer(pm_auth_value(auth, "bearer", "token").unwrap_or_default()),
        "apikey" => {
            let placement = pm_auth_value(auth, "apikey", "in").unwrap_or_else(|| "header".to_string());
            ImportAuth::ApiKey(
                pm_auth_value(auth, "apikey", "key").unwrap_or_default(),
                pm_auth_value(auth, "apikey", "value").unwrap_or_default(),
                if placement == "query" { "query".into() } else { "header".into() },
            )
        }
        "noauth" => ImportAuth::None,
        "oauth2" => {
            issues.push(warning(path, "OAuth2 auth was imported as inherit; configure the OAuth2 credentials in Bruno"));
            ImportAuth::Inherit
        }
        "" => ImportAuth::Inherit,
        other => {
            issues.push(warning(path, format!("Auth type \"{other}\" is not supported and was imported as inherit")));
            ImportAuth::Inherit
        }
    }
}

fn split_url_query(raw: &str) -> (String, Vec<(String, String, bool)>) {
    let Some(idx) = raw.find('?') else {
        return (raw.to_string(), Vec::new());
    };
    let (base, qs) = raw.split_at(idx);
    let mut params = Vec::new();
    for pair in qs[1..].split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((k, v)) => params.push((k.to_string(), v.to_string(), true)),
            None => params.push((pair.to_string(), String::new(), true)),
        }
    }
    (base.to_string(), params)
}

fn pm_request(
    item: &JValue,
    inherited_auth: &ImportAuth,
    issues: &mut Vec<ImportIssue>,
    path: &str,
    preserve_scripts: bool,
) -> Option<ImportRequest> {
    let req = jget(item, "request")?;
    let name = jget(item, "name").and_then(jstr).unwrap_or_else(|| "Untitled Request".to_string());
    let (method, url_raw, headers_v, body_v, auth_v) = match req {
        JValue::String(u) => ("GET".to_string(), u.clone(), None, None, None),
        JValue::Object(_) => (
            jget(req, "method").and_then(jstr).unwrap_or_else(|| "GET".to_string()),
            String::new(),
            jget(req, "header").cloned(),
            jget(req, "body").cloned(),
            jget(req, "auth").cloned(),
        ),
        _ => return None,
    };
    let mut url = url_raw;
    let mut query: Vec<(String, String, bool)> = Vec::new();
    if url.is_empty() {
        if let Some(u) = jget(req, "url") {
            match u {
                JValue::String(s) => url = s.clone(),
                JValue::Object(_) => {
                    if let Some(raw) = jget(u, "raw").and_then(jstr) {
                        url = raw;
                    } else {
                        let protocol = jget(u, "protocol").and_then(jstr).unwrap_or_else(|| "https".to_string());
                        let host = jget(u, "host")
                            .and_then(|h| h.as_array())
                            .map(|parts| parts.iter().filter_map(jstr).collect::<Vec<_>>().join("."))
                            .unwrap_or_default();
                        let path = jget(u, "path")
                            .and_then(|p| p.as_array())
                            .map(|parts| parts.iter().filter_map(jstr).collect::<Vec<_>>().join("/"))
                            .unwrap_or_default();
                        url = format!("{protocol}://{host}/{path}");
                    }
                    if let Some(qs) = jget(u, "query").and_then(|q| q.as_array()) {
                        for q in qs {
                            let key = jget(q, "key").and_then(jstr).unwrap_or_default();
                            let value = jget(q, "value").and_then(jstr).unwrap_or_default();
                            let disabled = jget(q, "disabled").and_then(|d| d.as_bool()).unwrap_or(false);
                            if !key.is_empty() {
                                query.push((key, value, !disabled));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let (base, from_url) = split_url_query(&url);
    url = base;
    if query.is_empty() {
        query = from_url;
    }

    let mut headers: Vec<(String, String, bool)> = Vec::new();
    if let Some(JValue::Array(list)) = &headers_v {
        for h in list {
            let key = jget(h, "key").and_then(jstr).unwrap_or_default();
            let value = jget(h, "value").and_then(jstr).unwrap_or_default();
            let disabled = jget(h, "disabled").and_then(|d| d.as_bool()).unwrap_or(false);
            if !key.is_empty() {
                headers.push((key, value, !disabled));
            }
        }
    }

    let mut body = ImportBody::None;
    if let Some(b) = &body_v {
        let mode = jget(b, "mode").and_then(jstr).unwrap_or_default();
        match mode.as_str() {
            "raw" => {
                let raw = jget(b, "raw").and_then(jstr).unwrap_or_default();
                let language = jget(b, "options")
                    .and_then(|o| jget(o, "raw"))
                    .and_then(|r| jget(r, "language"))
                    .and_then(jstr)
                    .unwrap_or_default();
                if language == "json" {
                    body = ImportBody::Json(raw);
                } else if language == "xml" {
                    body = ImportBody::Xml(raw);
                } else {
                    body = ImportBody::Text(raw);
                }
            }
            "urlencoded" => {
                let mut pairs = Vec::new();
                if let Some(JValue::Array(list)) = jget(b, "urlencoded") {
                    for e in list {
                        let key = jget(e, "key").and_then(jstr).unwrap_or_default();
                        let value = jget(e, "value").and_then(jstr).unwrap_or_default();
                        let disabled = jget(e, "disabled").and_then(|d| d.as_bool()).unwrap_or(false);
                        if !key.is_empty() {
                            pairs.push((key, value, !disabled));
                        }
                    }
                }
                body = ImportBody::Form(pairs);
            }
            "formdata" => {
                let mut pairs = Vec::new();
                if let Some(JValue::Array(list)) = jget(b, "formdata") {
                    for e in list {
                        let key = jget(e, "key").and_then(jstr).unwrap_or_default();
                        let is_file = jget(e, "type").and_then(jstr).as_deref() == Some("file");
                        let value = if is_file {
                            let src = jget(e, "src");
                            match src {
                                Some(JValue::String(s)) => format!("@file({s})"),
                                Some(JValue::Array(a)) => format!(
                                    "@file({})",
                                    a.first().and_then(jstr).unwrap_or_default()
                                ),
                                _ => String::new(),
                            }
                        } else {
                            jget(e, "value").and_then(jstr).unwrap_or_default()
                        };
                        let disabled = jget(e, "disabled").and_then(|d| d.as_bool()).unwrap_or(false);
                        if !key.is_empty() {
                            pairs.push((key, value, !disabled));
                        }
                    }
                }
                body = ImportBody::Multipart(pairs);
            }
            "graphql" => {
                issues.push(warning(path, format!("GraphQL body of \"{name}\" was imported as JSON text")));
                let q = jget(b, "query").and_then(jstr).unwrap_or_default();
                body = ImportBody::Text(q);
            }
            "" => {}
            other => issues.push(warning(path, format!("Body mode \"{other}\" of \"{name}\" is not supported and was dropped"))),
        }
    }

    // Scripts: dropped by default in the original too. With
    // --preserve-scripts the original translates them; bru-rs
    // cannot, so surface each as a warning.
    if preserve_scripts {
        if let Some(JValue::Array(events)) = jget(item, "event") {
            for ev in events {
                let listen = jget(ev, "listen").and_then(jstr).unwrap_or_default();
                let has_code = jget(ev, "script")
                    .and_then(|s| jget(s, "exec"))
                    .map(|exec| match exec {
                        JValue::Array(lines) => lines.iter().any(|l| jstr(l).map(|s| !s.trim().is_empty()).unwrap_or(false)),
                        JValue::String(s) => !s.trim().is_empty(),
                        _ => false,
                    })
                    .unwrap_or(false);
                if has_code {
                    issues.push(warning(path, format!("The {listen} script of \"{name}\" was not translated (bru-rs does not translate pm.* scripts) and was dropped")));
                }
            }
        }
    }

    let auth = match &auth_v {
        Some(a) => pm_auth(a, issues, path),
        None => inherited_auth.clone(),
    };

    Some(ImportRequest {
        name,
        seq: 0,
        method: method.to_uppercase(),
        url,
        headers,
        query,
        path_params: Vec::new(),
        auth,
        body,
        docs: None,
    })
}

fn pm_items(
    list: &[JValue],
    inherited_auth: &ImportAuth,
    issues: &mut Vec<ImportIssue>,
    path: &str,
    preserve_scripts: bool,
) -> Vec<ImportItem> {
    let mut out = Vec::new();
    for item in list {
        let name = jget(item, "name").and_then(jstr).unwrap_or_default();
        let item_path = if path.is_empty() { name.clone() } else { format!("{path}/{name}") };
        if let Some(JValue::Array(children)) = jget(item, "item") {
            let auth = match jget(item, "auth") {
                Some(a) => pm_auth(a, issues, &item_path),
                None => inherited_auth.clone(),
            };
            out.push(ImportItem::Folder {
                name,
                seq: 0,
                items: pm_items(children, &auth, issues, &item_path, preserve_scripts),
            });
        } else if let Some(req) = pm_request(item, inherited_auth, issues, &item_path, preserve_scripts) {
            out.push(ImportItem::Request(Box::new(req)));
        }
    }
    out
}

pub fn postman_to_bruno(doc: &JValue, preserve_scripts: bool) -> (ImportCollection, Vec<ImportIssue>) {
    let mut issues = Vec::new();
    let mut collection = ImportCollection::default();
    let info = jget(doc, "info");
    collection.name = info
        .and_then(|i| match jget(i, "name") {
            Some(JValue::String(s)) => Some(s.clone()),
            other => other.and_then(jstr),
        })
        .unwrap_or_else(|| "Untitled Collection".to_string());
    if let Some(JValue::Array(vars)) = jget(doc, "variable") {
        for v in vars {
            let key = jget(v, "key").and_then(jstr).unwrap_or_default();
            let value = jget(v, "value").and_then(jstr).unwrap_or_default();
            let disabled = jget(v, "disabled").and_then(|d| d.as_bool()).unwrap_or(false);
            if !key.is_empty() {
                collection.vars.push((key, value, !disabled));
            }
        }
    }
    let root_auth = match jget(doc, "auth") {
        Some(a) => pm_auth(a, &mut issues, &collection.name.clone()),
        None => ImportAuth::Inherit,
    };
    if let Some(JValue::Array(items)) = jget(doc, "item") {
        collection.items = pm_items(items, &root_auth, &mut issues, "", preserve_scripts);
    }
    assign_seqs(&mut collection.items);
    (collection, issues)
}

pub fn postman_env_to_bruno(doc: &JValue) -> Option<ImportEnv> {
    let name = jget(doc, "name").and_then(jstr)?;
    let mut variables = Vec::new();
    if let Some(JValue::Array(values)) = jget(doc, "values") {
        for v in values {
            let key = jget(v, "key").and_then(jstr).unwrap_or_default();
            let value = jget(v, "value").and_then(jstr).unwrap_or_default();
            let enabled = jget(v, "enabled").and_then(|e| e.as_bool()).unwrap_or(true);
            let secret = jget(v, "type").and_then(jstr).as_deref() == Some("secret");
            if !key.is_empty() {
                variables.push((key, value, enabled, secret));
            }
        }
    }
    Some(ImportEnv { name, variables })
}

// ---------------------------------------------------------------------------
// Writers

fn pairs_json(pairs: &[(String, String, bool)]) -> JValue {
    JValue::Array(
        pairs
            .iter()
            .map(|(n, v, e)| json!({"name": n, "value": v, "enabled": e}))
            .collect(),
    )
}

fn auth_json(auth: &ImportAuth) -> JValue {
    match auth {
        ImportAuth::Inherit => json!({"mode": "inherit", "basic": null, "bearer": null, "digest": null}),
        ImportAuth::None => json!({"mode": "none", "basic": null, "bearer": null, "digest": null}),
        ImportAuth::Basic(u, p) => {
            json!({"mode": "basic", "basic": {"username": u, "password": p}, "bearer": null, "digest": null})
        }
        ImportAuth::Bearer(t) => {
            json!({"mode": "bearer", "basic": null, "bearer": {"token": t}, "digest": null})
        }
        ImportAuth::ApiKey(k, v, placement) => {
            json!({"mode": "apikey", "basic": null, "bearer": null, "digest": null,
                   "apikey": {"key": k, "value": v, "placement": placement}})
        }
    }
}

fn body_json(body: &ImportBody) -> JValue {
    match body {
        ImportBody::None => json!({"mode": "none", "json": null, "text": null, "xml": null, "formUrlEncoded": [], "multipartForm": []}),
        ImportBody::Json(s) => json!({"mode": "json", "json": s, "text": null, "xml": null, "formUrlEncoded": [], "multipartForm": []}),
        ImportBody::Text(s) => json!({"mode": "text", "json": null, "text": s, "xml": null, "formUrlEncoded": [], "multipartForm": []}),
        ImportBody::Xml(s) => json!({"mode": "xml", "json": null, "text": null, "xml": s, "formUrlEncoded": [], "multipartForm": []}),
        ImportBody::Form(pairs) => json!({"mode": "formUrlEncoded", "json": null, "text": null, "xml": null, "formUrlEncoded": pairs_json(pairs), "multipartForm": []}),
        ImportBody::Multipart(pairs) => json!({"mode": "multipartForm", "json": null, "text": null, "xml": null, "formUrlEncoded": [], "multipartForm": pairs_json(pairs)}),
    }
}

fn request_json(req: &ImportRequest) -> JValue {
    let mut params: Vec<JValue> = Vec::new();
    for (n, v, e) in &req.query {
        params.push(json!({"name": n, "value": v, "enabled": e, "type": "query"}));
    }
    for (n, v, e) in &req.path_params {
        params.push(json!({"name": n, "value": v, "enabled": e, "type": "path"}));
    }
    json!({
        "type": "http-request",
        "name": req.name,
        "seq": req.seq,
        "request": {
            "method": req.method,
            "url": req.url,
            "headers": pairs_json(&req.headers),
            "params": params,
            "body": body_json(&req.body),
            "auth": auth_json(&req.auth),
        }
    })
}

fn items_json(items: &[ImportItem]) -> JValue {
    JValue::Array(
        items
            .iter()
            .map(|item| match item {
                ImportItem::Folder { name, items, .. } => {
                    json!({"type": "folder", "name": name, "items": items_json(items)})
                }
                ImportItem::Request(r) => request_json(r),
            })
            .collect(),
    )
}

pub fn collection_json(col: &ImportCollection, blank_secrets: bool) -> JValue {
    let environments: Vec<JValue> = col
        .environments
        .iter()
        .map(|env| {
            json!({
                "name": env.name,
                "variables": env.variables.iter().map(|(n, v, e, secret)| {
                    json!({
                        "name": n,
                        "value": if blank_secrets && *secret { "" } else { v.as_str() },
                        "enabled": e,
                        "secret": secret,
                        "type": "text",
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "name": col.name,
        "version": "1",
        "items": items_json(&col.items),
        "environments": environments,
    })
}

fn abs_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(p)
    }
}

fn resolve_output_dir(output: &str, collection_name: &str) -> Result<PathBuf, String> {
    let folder_name = sanitize_name(collection_name);
    if !validate_name(&folder_name) {
        return Err(format!(
            "Invalid collection name \"{collection_name}\": {}",
            validate_name_error(&folder_name)
        ));
    }
    let resolved = abs_path(Path::new(output));
    if resolved.exists() {
        if !resolved.is_dir() {
            return Err(format!("Output path is not a directory: {}", resolved.display()));
        }
    } else {
        let parent = resolved.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        if !parent.exists() {
            return Err(format!("Parent directory does not exist: {}", parent.display()));
        }
    }
    Ok(resolved.join(folder_name))
}

// ---- .bru writing ----

fn bru_key(name: &str) -> String {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'));
    if ok {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn bru_dict_block(out: &mut String, block: &str, pairs: &[(String, String, bool)]) {
    if pairs.is_empty() {
        return;
    }
    out.push_str(block);
    out.push_str(" {\n");
    for (n, v, e) in pairs {
        if !e {
            out.push_str("  ~");
        } else {
            out.push_str("  ");
        }
        out.push_str(&bru_key(n));
        out.push_str(": ");
        out.push_str(&v.replace('\n', " "));
        out.push('\n');
    }
    out.push_str("}\n\n");
}

fn bru_text_block(out: &mut String, block: &str, text: &str) {
    out.push_str(block);
    out.push_str(" {\n");
    for line in text.lines() {
        if line.is_empty() {
            out.push('\n');
        } else {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("}\n\n");
}

fn bru_auth_blocks(out: &mut String, auth: &ImportAuth) {
    match auth {
        ImportAuth::Basic(u, p) => {
            bru_dict_block(out, "auth:basic", &[("username".into(), u.clone(), true), ("password".into(), p.clone(), true)]);
        }
        ImportAuth::Bearer(t) => {
            bru_dict_block(out, "auth:bearer", &[("token".into(), t.clone(), true)]);
        }
        ImportAuth::ApiKey(k, v, placement) => {
            bru_dict_block(
                out,
                "auth:apikey",
                &[
                    ("key".into(), k.clone(), true),
                    ("value".into(), v.clone(), true),
                    ("placement".into(), placement.clone(), true),
                ],
            );
        }
        _ => {}
    }
}

fn auth_mode_str(auth: &ImportAuth) -> &'static str {
    match auth {
        ImportAuth::Inherit => "inherit",
        ImportAuth::None => "none",
        ImportAuth::Basic(..) => "basic",
        ImportAuth::Bearer(..) => "bearer",
        ImportAuth::ApiKey(..) => "apikey",
    }
}

fn body_mode_str(body: &ImportBody) -> &'static str {
    match body {
        ImportBody::None => "none",
        ImportBody::Json(_) => "json",
        ImportBody::Text(_) => "text",
        ImportBody::Xml(_) => "xml",
        ImportBody::Form(_) => "form-urlencoded",
        ImportBody::Multipart(_) => "multipart-form",
    }
}

fn request_to_bru(req: &ImportRequest) -> String {
    let mut out = String::new();
    out.push_str("meta {\n");
    out.push_str(&format!("  name: {}\n", req.name.replace('\n', " ")));
    out.push_str("  type: http\n");
    out.push_str(&format!("  seq: {}\n", req.seq));
    out.push_str("}\n\n");
    out.push_str(&req.method.to_lowercase());
    out.push_str(" {\n");
    out.push_str(&format!("  url: {}\n", req.url));
    out.push_str(&format!("  body: {}\n", body_mode_str(&req.body)));
    out.push_str(&format!("  auth: {}\n", auth_mode_str(&req.auth)));
    out.push_str("}\n\n");
    bru_dict_block(&mut out, "headers", &req.headers);
    bru_dict_block(&mut out, "params:query", &req.query);
    bru_dict_block(&mut out, "params:path", &req.path_params);
    match &req.body {
        ImportBody::Json(s) => bru_text_block(&mut out, "body:json", s),
        ImportBody::Text(s) => bru_text_block(&mut out, "body:text", s),
        ImportBody::Xml(s) => bru_text_block(&mut out, "body:xml", s),
        ImportBody::Form(pairs) => bru_dict_block(&mut out, "body:form-urlencoded", pairs),
        ImportBody::Multipart(pairs) => bru_dict_block(&mut out, "body:multipart-form", pairs),
        ImportBody::None => {}
    }
    bru_auth_blocks(&mut out, &req.auth);
    if let Some(docs) = &req.docs {
        bru_text_block(&mut out, "docs", docs);
    }
    out
}

fn env_to_bru(env: &ImportEnv) -> String {
    let pairs: Vec<(String, String, bool)> = env
        .variables
        .iter()
        .map(|(n, v, e, _)| (n.clone(), v.clone(), *e))
        .collect();
    let mut out = String::new();
    bru_dict_block(&mut out, "vars", &pairs);
    out
}

fn write_bru_items(items: &[ImportItem], dir: &Path) -> Result<(), String> {
    let mut taken: Vec<String> = Vec::new();
    for item in items {
        match item {
            ImportItem::Folder { name, seq, items } => {
                let base = sanitize_name(name);
                let fname = unique_name(&base, &taken);
                taken.push(fname.clone());
                let sub = dir.join(&fname);
                std::fs::create_dir_all(&sub).map_err(|e| e.to_string())?;
                let folder_bru = format!(
                    "meta {{\n  name: {}\n  type: folder\n  seq: {}\n}}\n",
                    name.replace('\n', " "),
                    seq
                );
                std::fs::write(sub.join("folder.bru"), folder_bru).map_err(|e| e.to_string())?;
                write_bru_items(items, &sub)?;
            }
            ImportItem::Request(req) => {
                let base = sanitize_name(&req.name);
                let fname = unique_name(&base, &taken);
                taken.push(fname.clone());
                std::fs::write(dir.join(format!("{fname}.bru")), request_to_bru(req))
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn write_bru_collection(col: &ImportCollection, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let bruno_json = json!({"name": col.name, "version": "1", "type": "collection"});
    std::fs::write(
        dir.join("bruno.json"),
        serde_json::to_string_pretty(&bruno_json).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let has_root = !col.vars.is_empty()
        || matches!(&col.auth, Some(a) if !matches!(a, ImportAuth::Inherit | ImportAuth::None));
    if has_root {
        let mut out = String::new();
        if !col.vars.is_empty() {
            bru_dict_block(&mut out, "vars:pre-request", &col.vars);
        }
        if let Some(auth) = &col.auth {
            if !matches!(auth, ImportAuth::Inherit | ImportAuth::None) {
                out.push_str("auth {\n");
                out.push_str(&format!("  mode: {}\n", auth_mode_str(auth)));
                out.push_str("}\n\n");
                bru_auth_blocks(&mut out, auth);
            }
        }
        std::fs::write(dir.join("collection.bru"), out).map_err(|e| e.to_string())?;
    }
    write_bru_items(&col.items, dir)?;
    if !col.environments.is_empty() {
        let env_dir = dir.join("environments");
        std::fs::create_dir_all(&env_dir).map_err(|e| e.to_string())?;
        let mut taken: Vec<String> = Vec::new();
        for env in &col.environments {
            let fname = unique_name(&sanitize_name(&env.name), &taken);
            taken.push(fname.clone());
            std::fs::write(env_dir.join(format!("{fname}.bru")), env_to_bru(env))
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// ---- OpenCollection (yml) writing ----

fn auth_yaml(auth: &ImportAuth) -> JValue {
    match auth {
        ImportAuth::Inherit => json!({"type": "inherit"}),
        ImportAuth::None => json!({"type": "none"}),
        ImportAuth::Basic(u, p) => json!({"type": "basic", "username": u, "password": p}),
        ImportAuth::Bearer(t) => json!({"type": "bearer", "token": t}),
        ImportAuth::ApiKey(k, v, p) => json!({"type": "apikey", "key": k, "value": v, "placement": p}),
    }
}

fn body_yaml(body: &ImportBody) -> JValue {
    match body {
        ImportBody::None => json!({"type": "none"}),
        ImportBody::Json(s) => json!({"type": "json", "content": s}),
        ImportBody::Text(s) => json!({"type": "text", "content": s}),
        ImportBody::Xml(s) => json!({"type": "xml", "content": s}),
        ImportBody::Form(pairs) => json!({"type": "form-urlencoded", "content": pairs_json(pairs)}),
        ImportBody::Multipart(pairs) => json!({"type": "multipart-form", "content": pairs_json(pairs)}),
    }
}

fn request_yaml(req: &ImportRequest) -> JValue {
    let mut params: Vec<JValue> = Vec::new();
    for (n, v, e) in &req.query {
        params.push(json!({"name": n, "value": v, "type": "query", "enabled": e}));
    }
    for (n, v, e) in &req.path_params {
        params.push(json!({"name": n, "value": v, "type": "path", "enabled": e}));
    }
    let mut doc = json!({
        "info": {"name": req.name, "type": "http", "seq": req.seq},
        "http": {
            "method": req.method,
            "url": req.url,
            "headers": pairs_json(&req.headers),
            "params": params,
            "auth": auth_yaml(&req.auth),
            "body": body_yaml(&req.body),
        }
    });
    if let Some(d) = &req.docs {
        doc["docs"] = json!(d);
    }
    doc
}

fn yaml_string(v: &JValue) -> Result<String, String> {
    serde_yaml::to_string(v).map_err(|e| e.to_string())
}

fn write_yml_items(items: &[ImportItem], dir: &Path, root: &Path) -> Result<Vec<JValue>, String> {
    let mut refs = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for item in items {
        match item {
            ImportItem::Folder { name, seq, items } => {
                let fname = unique_name(&sanitize_name(name), &taken);
                taken.push(fname.clone());
                let sub = dir.join(&fname);
                std::fs::create_dir_all(&sub).map_err(|e| e.to_string())?;
                let folder_doc = json!({"info": {"name": name, "type": "folder", "seq": seq}});
                std::fs::write(sub.join("folder.yml"), yaml_string(&folder_doc)?)
                    .map_err(|e| e.to_string())?;
                let children = write_yml_items(items, &sub, root)?;
                let rel = sub.strip_prefix(root).unwrap_or(&sub).to_string_lossy().replace('\\', "/");
                refs.push(json!({"folder": rel, "name": name, "items": children}));
            }
            ImportItem::Request(req) => {
                let fname = unique_name(&sanitize_name(&req.name), &taken);
                taken.push(fname.clone());
                let file = dir.join(format!("{fname}.yml"));
                std::fs::write(&file, yaml_string(&request_yaml(req))?).map_err(|e| e.to_string())?;
                let rel = file.strip_prefix(root).unwrap_or(&file).to_string_lossy().replace('\\', "/");
                refs.push(json!({"file": rel}));
            }
        }
    }
    Ok(refs)
}

fn write_yml_collection(col: &ImportCollection, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let refs = write_yml_items(&col.items, dir, dir)?;
    let mut root_doc = json!({
        "opencollection": "1.0.0",
        "info": {"name": col.name},
        "items": refs,
    });
    if let Some(v) = &col.version {
        root_doc["info"]["version"] = json!(v);
    }
    if !col.vars.is_empty() {
        root_doc["variables"] = JValue::Array(
            col.vars
                .iter()
                .map(|(n, v, e)| json!({"name": n, "value": v, "enabled": e}))
                .collect(),
        );
    }
    if let Some(auth) = &col.auth {
        root_doc["auth"] = auth_yaml(auth);
    }
    std::fs::write(dir.join("opencollection.yml"), yaml_string(&root_doc)?)
        .map_err(|e| e.to_string())?;
    if !col.environments.is_empty() {
        let env_dir = dir.join("environments");
        std::fs::create_dir_all(&env_dir).map_err(|e| e.to_string())?;
        let mut taken: Vec<String> = Vec::new();
        for env in &col.environments {
            let fname = unique_name(&sanitize_name(&env.name), &taken);
            taken.push(fname.clone());
            let doc = json!({
                "info": {"name": env.name},
                "variables": env.variables.iter().map(|(n, v, e, secret)| {
                    json!({"name": n, "value": v, "enabled": e, "secret": secret})
                }).collect::<Vec<_>>(),
            });
            std::fs::write(env_dir.join(format!("{fname}.yml")), yaml_string(&doc)?)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn count_items(items: &[ImportItem]) -> (usize, usize) {
    let mut requests = 0usize;
    let mut folders = 0usize;
    for item in items {
        match item {
            ImportItem::Folder { items, .. } => {
                folders += 1;
                let (r, f) = count_items(items);
                requests += r;
                folders += f;
            }
            ImportItem::Request(_) => requests += 1,
        }
    }
    (requests, folders)
}

// ---------------------------------------------------------------------------
// Command

fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

fn read_source(source: &str, insecure: bool) -> Result<String, String> {
    if is_url(source) {
        let client = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(insecure)
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client.get(source).send().map_err(|e| e.to_string())?;
        let resp = resp.error_for_status().map_err(|e| e.to_string())?;
        resp.text().map_err(|e| e.to_string())
    } else {
        std::fs::read_to_string(source).map_err(|e| e.to_string())
    }
}

struct ImportArgs {
    itype: Option<String>,
    source: Option<String>,
    output: Option<String>,
    output_file: Option<String>,
    collection_name: Option<String>,
    collection_format: Option<String>,
    group_by: Option<String>,
    auth_placement: Option<String>,
    request_name_source: Option<String>,
    insecure: bool,
    preserve_scripts: bool,
    envs: Vec<String>,
}

fn parse_import_args(args: &[String]) -> ImportArgs {
    let mut out = ImportArgs {
        itype: None,
        source: None,
        output: None,
        output_file: None,
        collection_name: None,
        collection_format: None,
        group_by: None,
        auth_placement: None,
        request_name_source: None,
        insecure: false,
        preserve_scripts: false,
        envs: Vec::new(),
    };
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let take = |i: &mut usize| -> Option<String> {
            if let Some(v) = &inline_val {
                return Some(v.clone());
            }
            *i += 1;
            args.get(*i).cloned()
        };
        match flag.as_str() {
            "--source" | "-s" => out.source = take(&mut i),
            "--output" | "-o" => out.output = take(&mut i),
            "--output-file" | "-f" => out.output_file = take(&mut i),
            "--collection-name" | "-n" => out.collection_name = take(&mut i),
            "--collection-format" => out.collection_format = take(&mut i),
            "--group-by" | "-g" => out.group_by = take(&mut i),
            "--auth-placement" => out.auth_placement = take(&mut i),
            "--request-name-source" => out.request_name_source = take(&mut i),
            "--env" | "-e" => {
                if let Some(v) = take(&mut i) {
                    out.envs.push(v);
                }
            }
            "--insecure" => out.insecure = true,
            "--preserve-scripts" => out.preserve_scripts = true,
            other if !other.starts_with('-') && out.itype.is_none() => {
                out.itype = Some(other.to_string());
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn write_collection(
    col: &ImportCollection,
    args: &ImportArgs,
) -> Result<(), String> {
    if let Some(output_file) = &args.output_file {
        let path = abs_path(Path::new(output_file));
        let value = collection_json(col, true);
        let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        println!("{}", color::green(&format!("Bruno collection saved as JSON to {}", path.display())));
        return Ok(());
    }
    let output = args.output.as_deref().unwrap_or("");
    let dir = resolve_output_dir(output, &col.name)?;
    match args.collection_format.as_deref().unwrap_or("opencollection") {
        "bru" => write_bru_collection(col, &dir)?,
        _ => write_yml_collection(col, &dir)?,
    }
    println!("{}", color::green(&format!("Bruno collection created at {}", dir.display())));
    Ok(())
}

fn print_import_report(col: &ImportCollection, issues: &[ImportIssue]) -> bool {
    let (requests, folders) = count_items(&col.items);
    let env_count = col.environments.len();
    let env_part = if env_count > 0 {
        format!(", {env_count} environments")
    } else {
        String::new()
    };
    println!("Imported {requests} requests in {folders} folders{env_part}");
    if issues.is_empty() {
        return false;
    }
    let skipped = issues.iter().filter(|i| i.severity == "error").count();
    let warnings = issues.len() - skipped;
    println!("{skipped} item(s) skipped, {warnings} warning(s)");
    for issue in issues {
        if issue.severity == "error" {
            println!("{}", color::red(&format!("  error   [{}] {}", issue.path, issue.message)));
        } else {
            println!("{}", color::yellow(&format!("  warning [{}] {}", issue.path, issue.message)));
        }
    }
    skipped > 0
}

/// `bru import <type> ...`; returns the process exit code.
pub fn import_command(args: &[String]) -> u8 {
    let parsed = parse_import_args(args);
    let itype = parsed.itype.as_deref().unwrap_or("");
    if !matches!(itype, "openapi" | "wsdl" | "postman") {
        eprintln!("{}", color::red("Import type must be one of: openapi, wsdl, postman"));
        return 1;
    }
    let Some(source) = parsed.source.clone() else {
        eprintln!("{}", color::red("Source file or URL is required"));
        return 1;
    };
    if itype == "postman" && parsed.collection_format.is_some() {
        eprintln!(
            "{}",
            color::red("Error: --collection-format is not supported for postman; Postman imports are always written as OpenCollection (yml)")
        );
        return 1;
    }
    if parsed.output.is_none() && parsed.output_file.is_none() {
        eprintln!("{}", color::red("Either --output or --output-file is required"));
        return 1;
    }

    match itype {
        "openapi" => {
            println!("{}", color::yellow(&format!("Reading OpenAPI specification from {source}...")));
            let spec_text = match read_source(&source, parsed.insecure) {
                Ok(t) => t,
                Err(_) => {
                    eprintln!("{}", color::red("Failed to parse OpenAPI specification"));
                    return 1;
                }
            };
            let doc: Option<YValue> = serde_yaml::from_str(&spec_text).ok();
            let doc = match doc {
                Some(d) if ymap(&d).is_some() && (yget(&d, "openapi").is_some() || yget(&d, "swagger").is_some()) => d,
                _ => {
                    eprintln!("{}", color::red("Failed to parse OpenAPI specification"));
                    return 1;
                }
            };
            println!("{}", color::yellow("Converting OpenAPI specification to Bruno format..."));
            let opts = OpenApiOptions {
                group_by: parsed.group_by.clone().unwrap_or_else(|| "tags".to_string()),
                auth_placement: parsed.auth_placement.clone().unwrap_or_else(|| "request".to_string()),
                request_name_source: parsed
                    .request_name_source
                    .clone()
                    .unwrap_or_else(|| "summary".to_string()),
            };
            let (mut col, _issues) = openapi_to_bruno(&doc, &opts);
            if let Some(name) = &parsed.collection_name {
                col.name = name.clone();
            }
            match write_collection(&col, &parsed) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{}", color::red(&format!("Error: {e}")));
                    1
                }
            }
        }
        "wsdl" => {
            println!("{}", color::yellow(&format!("Reading WSDL from {source}...")));
            if read_source(&source, parsed.insecure).is_err() {
                eprintln!("{}", color::red("Failed to read WSDL file"));
                return 1;
            }
            println!("{}", color::yellow("Converting WSDL to Bruno format..."));
            eprintln!(
                "{}",
                color::red("Error: WSDL conversion is not implemented in bru-rs (the original's WSDL converter is ~1,490 lines plus its wsdl-core dependency; see docs/SPEC.md §9)")
            );
            1
        }
        _ => {
            // postman
            println!("{}", color::yellow(&format!("Reading Postman collection from {source}...")));
            let text = match read_source(&source, parsed.insecure) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{}", color::red(&format!("Error: {e}")));
                    return 1;
                }
            };
            let doc: JValue = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", color::red(&format!("Error: {e}")));
                    return 1;
                }
            };
            let (mut col, issues) = postman_to_bruno(&doc, parsed.preserve_scripts);
            for env_source in &parsed.envs {
                let env_text = match read_source(env_source, parsed.insecure) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("{}", color::red(&format!("Error: {e}")));
                        return 1;
                    }
                };
                let env_doc: JValue = match serde_json::from_str(&env_text) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("{}", color::red(&format!("Error: {e}")));
                        return 1;
                    }
                };
                let Some(env) = postman_env_to_bruno(&env_doc) else {
                    eprintln!("{}", color::red("Error: Invalid environment: missing or invalid name"));
                    return 1;
                };
                let base = sanitize_name(&env.name);
                if !validate_name(&base) {
                    eprintln!(
                        "{}",
                        color::red(&format!(
                            "Error: Invalid environment name \"{}\": {}",
                            env.name,
                            validate_name_error(&base)
                        ))
                    );
                    return 1;
                }
                let taken: Vec<String> = col.environments.iter().map(|e| e.name.to_lowercase()).collect();
                let name = unique_name(&base, &taken.iter().map(|t| t.to_lowercase()).collect::<Vec<_>>());
                let mut env = env;
                env.name = name;
                col.environments.push(env);
            }
            if let Some(name) = &parsed.collection_name {
                col.name = name.clone();
            }
            match write_collection(&col, &parsed) {
                Ok(()) => {
                    if print_import_report(&col, &issues) {
                        1
                    } else {
                        0
                    }
                }
                Err(e) => {
                    eprintln!("{}", color::red(&format!("Error: {e}")));
                    1
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use super::*;

    const OPENAPI_DOC: &str = r#"
openapi: "3.0.0"
info:
  version: "1.0.0"
  title: "Hello World OpenAPI"
paths:
  /get:
    get:
      tags:
        - Folder1
        - Folder2
      summary: "Request1 and Request2"
      operationId: "getRequests"
      parameters:
        - name: q
          in: query
          schema:
            type: string
            default: "value1"
      responses:
        '200':
          description: "Successful response"
servers:
  - url: "https://echo.usebruno.com"
"#;

    #[test]
    fn openapi_basic_conversion() {
        let doc: YValue = serde_yaml::from_str(OPENAPI_DOC).unwrap();
        let (col, issues) = openapi_to_bruno(&doc, &OpenApiOptions::default());
        assert!(issues.is_empty());
        assert_eq!(col.name, "Hello World OpenAPI");
        assert_eq!(col.environments.len(), 1);
        assert_eq!(col.environments[0].variables[0].1, "https://echo.usebruno.com");
        assert_eq!(col.items.len(), 1);
        match &col.items[0] {
            ImportItem::Folder { name, items, .. } => {
                assert_eq!(name, "Folder1");
                assert_eq!(items.len(), 1);
                match &items[0] {
                    ImportItem::Request(r) => {
                        assert_eq!(r.name, "Request1 and Request2");
                        assert_eq!(r.method, "GET");
                        assert_eq!(r.url, "{{baseUrl}}/get");
                        assert_eq!(r.auth, ImportAuth::Inherit);
                        assert_eq!(r.query, vec![("q".to_string(), "value1".to_string(), true)]);
                    }
                    _ => panic!("expected request"),
                }
            }
            _ => panic!("expected folder"),
        }
    }

    #[test]
    fn sanitize_and_validate_names() {
        assert_eq!(sanitize_name("a/b:c"), "a-b-c");
        assert_eq!(sanitize_name("  padded  "), "padded");
        assert!(validate_name("My Collection"));
        assert!(!validate_name(""));
        assert!(!validate_name("CON"));
        assert!(!validate_name("-leading"));
    }

    #[test]
    fn postman_basic_conversion() {
        let doc: JValue = serde_json::json!({
            "info": {"name": "PM Col"},
            "item": [{
                "name": "Echo",
                "request": {
                    "method": "post",
                    "url": "http://x.test/echo?a=1",
                    "header": [{"key": "X-A", "value": "b"}],
                    "body": {"mode": "raw", "raw": "{\"k\":1}", "options": {"raw": {"language": "json"}}}
                }
            }]
        });
        let (col, issues) = postman_to_bruno(&doc, false);
        assert!(issues.is_empty());
        assert_eq!(col.name, "PM Col");
        match &col.items[0] {
            ImportItem::Request(r) => {
                assert_eq!(r.method, "POST");
                assert_eq!(r.url, "http://x.test/echo");
                assert_eq!(r.query, vec![("a".to_string(), "1".to_string(), true)]);
                assert_eq!(r.body, ImportBody::Json("{\"k\":1}".to_string()));
            }
            _ => panic!("expected request"),
        }
    }

    #[test]
    fn bru_writer_roundtrip() {
        let doc: YValue = serde_yaml::from_str(OPENAPI_DOC).unwrap();
        let (col, _) = openapi_to_bruno(&doc, &OpenApiOptions::default());
        let dir = std::env::temp_dir().join(format!("bru-rs-import-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_bru_collection(&col, &dir).unwrap();
        let file = dir.join("Folder1").join("Request1 and Request2.bru");
        let text = std::fs::read_to_string(&file).unwrap();
        let parsed = crate::bru::parse_bru(&text).unwrap();
        let item = crate::bru::request_item_from_parsed(&parsed, file.clone());
        assert_eq!(item.name, "Request1 and Request2");
        assert_eq!(item.request.method, "GET");
        assert_eq!(item.request.url, "{{baseUrl}}/get");
        assert_eq!(item.request.auth.mode, "inherit");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
