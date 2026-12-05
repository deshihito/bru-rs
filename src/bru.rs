//! Parser for the .bru format (bruno-lang v2) and conversion to the
//! request model used by the runner.
//!
//! Source of truth: ref-bruno/packages/bruno-lang/v2/src/bruToJson.js
//! (ohm grammar + semantics) and ref-bruno/packages/bruno-cli/src/utils/bru.js
//! (bruToJson transform into the runner's item shape).

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum PairValue {
    Str(String),
    List(Vec<String>),
}

impl PairValue {
    pub fn as_str(&self) -> &str {
        match self {
            PairValue::Str(s) => s,
            PairValue::List(_) => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub name: String,
    pub value: PairValue,
    pub enabled: bool,
    /// vars blocks: name started with '@' (local variable)
    pub local: bool,
}

impl Pair {
    pub fn value_str(&self) -> &str {
        self.value.as_str()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BlockData {
    Dict(Vec<Pair>),
    Text(String),
}

#[derive(Debug, Clone, Default)]
pub struct ParsedFile {
    /// (block name, data) in file order; repeated blocks are all kept.
    pub blocks: Vec<(String, BlockData)>,
}

impl ParsedFile {
    pub fn dict(&self, name: &str) -> Option<&Vec<Pair>> {
        self.blocks.iter().find_map(|(n, d)| {
            if n == name {
                if let BlockData::Dict(pairs) = d {
                    return Some(pairs);
                }
            }
            None
        })
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.blocks.iter().find_map(|(n, d)| {
            if n == name {
                if let BlockData::Text(t) = d {
                    return Some(t.as_str());
                }
            }
            None
        })
    }

    pub fn has_block(&self, name: &str) -> bool {
        self.blocks.iter().any(|(n, _)| n == name)
    }
}

fn is_text_block(name: &str) -> bool {
    // Text blocks per the bruno-lang v2 grammar. Note that body:form-urlencoded,
    // body:multipart-form, body:file, body:grpc and body:ws are *dictionary*
    // blocks, so a blanket `body:` prefix check would be wrong.
    matches!(
        name,
        "body"
            | "body:json"
            | "body:text"
            | "body:xml"
            | "body:sparql"
            | "body:graphql"
            | "body:graphql:vars"
            | "tests"
            | "docs"
            | "example"
    ) || name.starts_with("script:")
}

/// Remove up to `spaces` leading spaces from each line (outdentString in
/// bruno-lang/v2/src/utils.js; default 2 spaces for text blocks).
fn outdent(s: &str, spaces: usize) -> String {
    let pat = " ".repeat(spaces);
    s.split('\n')
        .map(|line| line.strip_prefix(&pat).unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_quoted_key(s: &str) -> Option<(String, usize)> {
    // s starts with '"'; returns (unescaped key, bytes consumed incl. closing quote)
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1] == b'"' => {
                out.push('"');
                i += 2;
            }
            b'"' => return Some((out, i + 1)),
            _ => {
                // push one UTF-8 char
                let ch_len = utf8_len(bytes[i]);
                out.push_str(&s[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    None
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

/// Parse one dictionary pair line. Returns None for annotation lines and
/// blank lines.
fn parse_pair_line(line: &str) -> Option<(String, String, bool)> {
    let mut rest = line.trim_start();
    if rest.is_empty() {
        return None;
    }
    // Annotation lines: `@name` or `@name(args)` with no key colon. A var
    // name like `@orderNumber: ...` has a colon directly after the name.
    if rest.starts_with('@') {
        let head = rest.split(':').next().unwrap_or("");
        if !rest.contains(':') || head.contains('(') || head.contains(' ') {
            return None;
        }
    }
    let mut enabled = true;
    let key: String;
    if let Some(stripped) = rest.strip_prefix('~') {
        // `~key: v` or `~"key": v`
        enabled = false;
        rest = stripped;
        if rest.starts_with('"') {
            let (k, consumed) = parse_quoted_key(rest)?;
            key = k;
            rest = &rest[consumed..];
        } else {
            let idx = rest.find(':')?;
            key = rest[..idx].trim().to_string();
            rest = &rest[idx..];
        }
    } else if rest.starts_with('"') {
        let (k, consumed) = parse_quoted_key(rest)?;
        key = k;
        rest = &rest[consumed..];
    } else {
        let idx = rest.find(':')?;
        let raw_key = rest[..idx].trim();
        if let Some(stripped) = raw_key.strip_prefix('~') {
            enabled = false;
            key = stripped.trim().to_string();
        } else {
            key = raw_key.to_string();
        }
        rest = &rest[idx..];
    }
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':')?;
    let value = rest.trim().to_string();
    Some((key, value, enabled))
}

/// Parse a whole .bru file.
pub fn parse_bru(input: &str) -> Result<ParsedFile, String> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut parsed = ParsedFile::default();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        i += 1;
        if trimmed.is_empty() {
            continue;
        }
        // Block header: `name {`
        let Some(open) = trimmed.rfind('{') else {
            return Err(format!("unexpected line outside block: {trimmed}"));
        };
        if !trimmed.ends_with('{') {
            return Err(format!("unexpected line outside block: {trimmed}"));
        }
        let name = trimmed[..open].trim().to_string();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-' | '.'))
        {
            return Err(format!("invalid block header: {trimmed}"));
        }

        if is_text_block(&name) {
            let mut content_lines: Vec<&str> = Vec::new();
            let mut closed = false;
            while i < lines.len() {
                let l = lines[i];
                i += 1;
                if l == "}" {
                    closed = true;
                    break;
                }
                content_lines.push(l);
            }
            if !closed {
                return Err(format!("unterminated text block: {name}"));
            }
            let content = outdent(&content_lines.join("\n"), 2);
            parsed.blocks.push((name, BlockData::Text(content)));
            continue;
        }

        // Dictionary block
        let mut pairs: Vec<Pair> = Vec::new();
        let mut closed = false;
        while i < lines.len() {
            let l = lines[i];
            i += 1;
            if l.trim() == "}" {
                closed = true;
                break;
            }
            if l.trim().is_empty() {
                continue;
            }
            let Some((key, value, enabled)) = parse_pair_line(l) else {
                continue; // annotation or malformed line: original grammar is
                          // strict, but skipping keeps the runner usable
            };
            // Multiline list value: `key: [` ... `]`
            if value == "[" || (value.starts_with('[') && !value.ends_with(']')) {
                let mut items: Vec<String> = Vec::new();
                if value.len() > 1 {
                    // tokens after '[' on the same line (not valid ohm, tolerated)
                    let inner = value[1..].trim();
                    if !inner.is_empty() {
                        items.push(inner.to_string());
                    }
                }
                let list_closed = value.ends_with(']') && value.len() > 1;
                while !list_closed && i < lines.len() {
                    let il = lines[i].trim();
                    i += 1;
                    if il == "]" || il.ends_with(']') {
                        if il.len() > 1 {
                            let tok = il.trim_end_matches(']');
                            if !tok.is_empty() {
                                items.push(tok.to_string());
                            }
                        }
                        break;
                    }
                    if !il.is_empty() {
                        items.push(il.to_string());
                    }
                }
                pairs.push(Pair {
                    name: key,
                    value: PairValue::List(items),
                    enabled,
                    local: false,
                });
                continue;
            }
            // Multiline text block value: `key: '''` ... `'''`
            if value.starts_with("'''") {
                let mut content: Vec<String> = Vec::new();
                let after = &value[3..];
                if let Some(end) = after.find("'''") {
                    // single-line form '''content'''
                    let inner = &after[..end];
                    content.push(inner.to_string());
                    let tail = &after[end + 3..];
                    let mut v = content.join("\n");
                    if !tail.trim().is_empty() {
                        v = format!("{v} {}", tail.trim());
                    }
                    pairs.push(Pair {
                        name: key,
                        value: PairValue::Str(v),
                        enabled,
                        local: false,
                    });
                    continue;
                }
                if !after.is_empty() {
                    content.push(after.to_string());
                }
                while i < lines.len() {
                    let ml = lines[i];
                    i += 1;
                    if let Some(end) = ml.find("'''") {
                        let before = &ml[..end];
                        if !before.trim().is_empty() {
                            content.push(before.to_string());
                        }
                        break;
                    }
                    // original semantics: each content line loses its first 4 chars
                    let stripped = if ml.chars().count() >= 4 {
                        ml.chars().skip(4).collect::<String>()
                    } else {
                        String::new()
                    };
                    content.push(stripped);
                }
                pairs.push(Pair {
                    name: key,
                    value: PairValue::Str(content.join("\n")),
                    enabled,
                    local: false,
                });
                continue;
            }
            pairs.push(Pair {
                name: key,
                value: PairValue::Str(value),
                enabled,
                local: false,
            });
        }
        if !closed {
            return Err(format!("unterminated block: {name}"));
        }
        parsed.blocks.push((name, BlockData::Dict(pairs)));
    }
    Ok(parsed)
}

pub fn pairs_to_map(pairs: &[Pair]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for p in pairs {
        map.insert(p.name.clone(), p.value_str().to_string());
    }
    map
}

/// Auth configuration extracted from `auth:*` blocks plus the mode.
/// One entry of an `auth:oauth2:additional_params:access_token_req:*`
/// block (the token-request scope; auth_req / refresh_token_req entries
/// are parsed but unused by the CLI token fetch).
#[derive(Debug, Clone, Default)]
pub struct OAuth2AdditionalParam {
    /// "headers" | "queryparams" | "body"
    pub send_in: String,
    pub name: String,
    pub value: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    pub mode: String, // none | basic | bearer | apikey | digest | ...
    pub basic: Option<(String, String)>,
    pub bearer_token: Option<String>,
    pub apikey: Option<(String, String, String)>, // key, value, placement
    pub ntlm: Option<(String, String, String)>,   // username, password, domain
    pub wsse: Option<(String, String)>,          // username, password
    pub digest: Option<(String, String)>,        // username, password
    pub oauth2_additional_params: Vec<OAuth2AdditionalParam>,
    pub raw: BTreeMap<String, BTreeMap<String, String>>,
}

impl AuthConfig {
    pub fn is_empty(&self) -> bool {
        self.mode.is_empty() || self.mode == "none"
    }
}

fn extract_auth(parsed: &ParsedFile, mode: Option<String>) -> AuthConfig {
    let mut auth = AuthConfig {
        mode: mode.unwrap_or_else(|| "none".to_string()),
        ..Default::default()
    };
    for (name, data) in &parsed.blocks {
        let BlockData::Dict(pairs) = data else { continue };
        let Some(kind) = name.strip_prefix("auth:") else {
            continue;
        };
        if let Some(rest) = kind.strip_prefix("oauth2:additional_params:") {
            // rest = "<scope>:<placement>", scope is auth_req |
            // access_token_req | refresh_token_req. Only the
            // access_token_req entries feed the token fetch.
            let mut parts = rest.split(':');
            let scope = parts.next().unwrap_or("");
            let placement = parts.next().unwrap_or("");
            if scope == "access_token_req" {
                for p in pairs {
                    auth.oauth2_additional_params.push(OAuth2AdditionalParam {
                        send_in: placement.to_string(),
                        name: p.name.clone(),
                        value: p.value_str().to_string(),
                        enabled: p.enabled,
                    });
                }
            }
            continue;
        }
        let map = pairs_to_map(pairs);
        match kind {
            "basic" | "digest" | "ntlm" | "wsse" => {
                if kind == "basic" {
                    auth.basic = Some((
                        map.get("username").cloned().unwrap_or_default(),
                        map.get("password").cloned().unwrap_or_default(),
                    ));
                }
                if kind == "ntlm" {
                    auth.ntlm = Some((
                        map.get("username").cloned().unwrap_or_default(),
                        map.get("password").cloned().unwrap_or_default(),
                        map.get("domain").cloned().unwrap_or_default(),
                    ));
                }
                if kind == "wsse" {
                    auth.wsse = Some((
                        map.get("username").cloned().unwrap_or_default(),
                        map.get("password").cloned().unwrap_or_default(),
                    ));
                }
                if kind == "digest" {
                    auth.digest = Some((
                        map.get("username").cloned().unwrap_or_default(),
                        map.get("password").cloned().unwrap_or_default(),
                    ));
                }
            }
            "bearer" => {
                auth.bearer_token = Some(map.get("token").cloned().unwrap_or_default());
            }
            "apikey" => {
                auth.apikey = Some((
                    map.get("key").cloned().unwrap_or_default(),
                    map.get("value").cloned().unwrap_or_default(),
                    map.get("placement").cloned().unwrap_or_else(|| "header".to_string()),
                ));
            }
            _ => {}
        }
        auth.raw.insert(kind.to_string(), map);
    }
    auth
}

/// Settings block of a request.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub timeout_ms: Option<i64>, // None = inherit / 0 = no timeout
    pub encode_url: bool,
    pub follow_redirects: Option<bool>,
    pub max_redirects: Option<usize>,
}

fn parse_settings(parsed: &ParsedFile) -> Settings {
    let mut s = Settings::default();
    if let Some(pairs) = parsed.dict("settings") {
        let map = pairs_to_map(pairs);
        if let Some(t) = map.get("timeout") {
            if t != "inherit" {
                s.timeout_ms = t.parse::<i64>().ok();
            }
        }
        s.encode_url = map.get("encodeUrl").map(|v| v == "true").unwrap_or(false);
        s.follow_redirects = map.get("followRedirects").map(|v| v == "true");
        s.max_redirects = map
            .get("maxRedirects")
            .and_then(|v| v.parse::<f64>().ok())
            .map(|v| v as usize);
    }
    s
}

#[derive(Debug, Clone, Default)]
pub struct BodyData {
    pub mode: String, // none | json | text | xml | sparql | formUrlEncoded | multipartForm | file | graphql
    pub json: Option<String>,
    pub text: Option<String>,
    pub xml: Option<String>,
    pub sparql: Option<String>,
    pub form_url_encoded: Vec<Pair>,
    pub multipart: Vec<MultipartPair>,
    pub file: Vec<FilePair>,
    pub graphql_query: Option<String>,
    pub graphql_vars: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MultipartPair {
    pub name: String,
    pub enabled: bool,
    pub is_file: bool,
    pub value: String, // text value, or file paths joined by '|'
    pub content_type: String,
}

#[derive(Debug, Clone)]
pub struct FilePair {
    pub file_path: String,
    pub content_type: String,
    pub selected: bool,
}

fn split_content_type(value: &str) -> (String, String) {
    // `... @contentType(x)` suffix, per multipartExtractContentType
    if let Some(idx) = value.rfind("@contentType(") {
        if value.ends_with(')') {
            let ct = value[idx + "@contentType(".len()..value.len() - 1].to_string();
            let v = value[..idx].trim_end().to_string();
            return (v, ct);
        }
    }
    (value.to_string(), String::new())
}

#[derive(Debug, Clone, Default)]
pub struct RequestData {
    pub method: String,
    pub url: String,
    pub headers: Vec<Pair>,
    pub params: Vec<ParamPair>,
    pub auth: AuthConfig,
    pub body: BodyData,
    pub vars_req: Vec<Pair>,
    pub vars_res: Vec<Pair>,
    pub assertions: Vec<Pair>,
    pub script_req: Option<String>,
    pub script_res: Option<String>,
    pub tests: Option<String>,
    pub settings: Settings,
}

#[derive(Debug, Clone)]
pub struct ParamPair {
    pub name: String,
    pub value: String,
    pub enabled: bool,
    pub kind: String, // query | path
    /// True when this pair came from a `query {}` block (as opposed to
    /// `params:query`). The published CLI 1.16.0 parses and interpolates
    /// `query {}` pairs but never applies them to the URL (prepare-request
    /// has no code for it) — reproduced by design, see docs/SPEC.md §9.1.
    pub query_block: bool,
}

#[derive(Debug, Clone)]
pub struct RequestItem {
    pub name: String,
    pub seq: i64,
    pub tags: Vec<String>,
    pub req_type: String, // http-request | graphql-request | grpc-request | ws-request
    pub request: RequestData,
    pub pathname: std::path::PathBuf,
    /// True when the file contains a `params:path` or `params:query`
    /// block. The published CLI 1.16.0's bundled @usebruno/lang 0.12.0
    /// grammar cannot reach the `params` rule, so such files never
    /// execute there: the request fails with "Cannot read properties of
    /// undefined (reading 'headers')". Reproduced by design, see
    /// docs/SPEC.md §9.1.
    pub params_rejected: bool,
}

/// Convert a parsed request file into a RequestItem (the bruToJson transform).
pub fn request_item_from_parsed(parsed: &ParsedFile, pathname: std::path::PathBuf) -> RequestItem {
    let meta = parsed.dict("meta").map(|p| pairs_to_map(p)).unwrap_or_default();
    let mut item = RequestItem {
        name: meta.get("name").cloned().unwrap_or_default(),
        seq: meta.get("seq").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1),
        tags: Vec::new(),
        req_type: "http-request".to_string(),
        request: RequestData::default(),
        pathname,
        params_rejected: parsed.has_block("params:path") || parsed.has_block("params:query"),
    };
    if let Some(pairs) = parsed.dict("meta") {
        for p in pairs {
            if p.name == "tags" {
                if let PairValue::List(items) = &p.value {
                    item.tags = items.clone();
                }
            }
        }
    }
    match meta.get("type").map(|s| s.as_str()) {
        Some("graphql") => item.req_type = "graphql-request".to_string(),
        Some("grpc") => item.req_type = "grpc-request".to_string(),
        Some("ws") => item.req_type = "ws-request".to_string(),
        _ => {}
    }

    let req = &mut item.request;
    // http method block
    const METHODS: [&str; 10] = [
        "get", "post", "put", "delete", "patch", "options", "head", "connect", "trace", "http",
    ];
    let mut http_map = BTreeMap::new();
    for m in METHODS {
        if let Some(pairs) = parsed.dict(m) {
            http_map = pairs_to_map(pairs);
            req.method = if m == "http" {
                http_map.get("method").cloned().unwrap_or_default().to_uppercase()
            } else {
                m.to_uppercase()
            };
            break;
        }
    }
    if item.req_type == "grpc-request" {
        if let Some(pairs) = parsed.dict("grpc") {
            let map = pairs_to_map(pairs);
            req.url = map.get("url").cloned().unwrap_or_default();
            req.method = map.get("method").cloned().unwrap_or_default();
        }
    } else if item.req_type == "ws-request" {
        if let Some(pairs) = parsed.dict("ws") {
            let map = pairs_to_map(pairs);
            req.url = map.get("url").cloned().unwrap_or_default();
        }
    } else {
        req.url = http_map.get("url").cloned().unwrap_or_default();
    }

    if let Some(pairs) = parsed.dict("headers") {
        req.headers = pairs.clone();
    }
    if item.req_type == "grpc-request" {
        if let Some(pairs) = parsed.dict("metadata") {
            req.headers = pairs.clone();
        }
    }
    for (block, kind) in [("query", "query"), ("params:query", "query"), ("params:path", "path")] {
        if let Some(pairs) = parsed.dict(block) {
            for p in pairs {
                req.params.push(ParamPair {
                    name: p.name.clone(),
                    value: p.value_str().to_string(),
                    enabled: p.enabled,
                    kind: kind.to_string(),
                    query_block: block == "query",
                });
            }
        }
    }

    let auth_mode = http_map.get("auth").cloned();
    req.auth = extract_auth(parsed, auth_mode);

    // body
    let mut body = BodyData {
        mode: http_map.get("body").cloned().unwrap_or_else(|| "none".to_string()),
        ..Default::default()
    };
    if let Some(t) = parsed.text("body") {
        body.json = Some(t.to_string());
        if http_map.get("body").is_none() {
            body.mode = "json".to_string();
        }
    }
    if let Some(t) = parsed.text("body:json") {
        body.json = Some(t.to_string());
    }
    if let Some(t) = parsed.text("body:text") {
        body.text = Some(t.to_string());
    }
    if let Some(t) = parsed.text("body:xml") {
        body.xml = Some(t.to_string());
    }
    if let Some(t) = parsed.text("body:sparql") {
        body.sparql = Some(t.to_string());
    }
    if let Some(t) = parsed.text("body:graphql") {
        body.graphql_query = Some(t.to_string());
    }
    if let Some(t) = parsed.text("body:graphql:vars") {
        body.graphql_vars = Some(t.to_string());
    }
    if let Some(pairs) = parsed.dict("body:form-urlencoded") {
        body.form_url_encoded = pairs.clone();
    }
    if let Some(pairs) = parsed.dict("body:multipart-form") {
        for p in pairs {
            let (v, ct) = split_content_type(p.value_str());
            if v.starts_with("@file(") && v.ends_with(')') {
                body.multipart.push(MultipartPair {
                    name: p.name.clone(),
                    enabled: p.enabled,
                    is_file: true,
                    value: v["@file(".len()..v.len() - 1].to_string(),
                    content_type: ct,
                });
            } else {
                body.multipart.push(MultipartPair {
                    name: p.name.clone(),
                    enabled: p.enabled,
                    is_file: false,
                    value: v,
                    content_type: ct,
                });
            }
        }
    }
    if let Some(pairs) = parsed.dict("body:file") {
        for p in pairs {
            let (v, ct) = split_content_type(p.value_str());
            if v.starts_with("@file(") && v.ends_with(')') {
                body.file.push(FilePair {
                    file_path: v["@file(".len()..v.len() - 1].to_string(),
                    content_type: ct,
                    selected: p.enabled,
                });
            }
        }
    }
    req.body = body;

    for (block, is_req) in [("vars:pre-request", true), ("vars:post-response", false)] {
        if let Some(pairs) = parsed.dict(block) {
            let mut out = Vec::new();
            for p in pairs {
                let mut pair = p.clone();
                if let Some(stripped) = pair.name.strip_prefix('@') {
                    pair.name = stripped.to_string();
                    pair.local = true;
                }
                out.push(pair);
            }
            if is_req {
                req.vars_req = out;
            } else {
                req.vars_res = out;
            }
        }
    }
    if let Some(pairs) = parsed.dict("assert") {
        req.assertions = pairs.clone();
    }
    req.script_req = parsed.text("script:pre-request").map(|s| s.to_string());
    req.script_res = parsed.text("script:post-response").map(|s| s.to_string());
    req.tests = parsed.text("tests").map(|s| s.to_string());
    req.settings = parse_settings(parsed);
    item
}

/// Root of a collection.bru / folder.bru (inherited headers/auth/vars).
#[derive(Debug, Clone, Default)]
pub struct RootData {
    pub name: Option<String>,
    pub seq: Option<i64>,
    pub tags: Vec<String>,
    pub headers: Vec<Pair>,
    pub auth: AuthConfig,
    pub vars_req: Vec<Pair>,
    pub vars_res: Vec<Pair>,
    pub script_req: Option<String>,
    pub script_res: Option<String>,
    pub tests: Option<String>,
}

pub fn root_from_parsed(parsed: &ParsedFile) -> RootData {
    let mut root = RootData::default();
    if let Some(pairs) = parsed.dict("meta") {
        let map = pairs_to_map(pairs);
        root.name = map.get("name").cloned();
        root.seq = map.get("seq").and_then(|v| v.parse::<i64>().ok());
        for p in pairs {
            if p.name == "tags" {
                if let PairValue::List(items) = &p.value {
                    root.tags = items.clone();
                }
            }
        }
    }
    if let Some(pairs) = parsed.dict("headers") {
        root.headers = pairs.clone();
    }
    let auth_mode = parsed
        .dict("auth")
        .map(|p| pairs_to_map(p))
        .and_then(|m| m.get("mode").cloned());
    root.auth = extract_auth(parsed, auth_mode);
    if let Some(pairs) = parsed.dict("vars:pre-request") {
        root.vars_req = pairs.clone();
    }
    if let Some(pairs) = parsed.dict("vars:post-response") {
        let mut out = Vec::new();
        for p in pairs {
            let mut pair = p.clone();
            if let Some(stripped) = pair.name.strip_prefix('@') {
                pair.name = stripped.to_string();
                pair.local = true;
            }
            out.push(pair);
        }
        root.vars_res = out;
    }
    root.script_req = parsed.text("script:pre-request").map(|s| s.to_string());
    root.script_res = parsed.text("script:post-response").map(|s| s.to_string());
    root.tests = parsed.text("tests").map(|s| s.to_string());
    root
}

/// Parse an environment file (environments/*.bru).
/// Returns (vars, secret var names).
pub fn parse_env_file(input: &str) -> Result<(Vec<Pair>, Vec<String>), String> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut vars: Vec<Pair> = Vec::new();
    let mut secrets: Vec<String> = Vec::new();

    // vars:secret uses an array block: `vars:secret [` ... `]`
    let mut rest = normalized.as_str();
    if let Some(pos) = rest.find("vars:secret") {
        let after = &rest[pos + "vars:secret".len()..];
        if let Some(bopen) = after.find('[') {
            if let Some(bclose) = after[bopen..].find(']') {
                let inner = &after[bopen + 1..bopen + bclose];
                for tok in inner.split(',') {
                    let t = tok.trim();
                    // `~name` declares a disabled secret (envToJson.js);
                    // disabled secrets do not enter the variable map.
                    if !t.is_empty() && !t.starts_with('~') {
                        secrets.push(t.to_string());
                    }
                }
            }
        }
        // Remove the secret block so the main parser does not choke on it.
        let mut cleaned = String::new();
        cleaned.push_str(&rest[..pos]);
        if let Some(bopen) = after.find('[') {
            if let Some(bclose) = after[bopen..].find(']') {
                cleaned.push_str(&after[bopen + bclose + 1..]);
                rest = Box::leak(cleaned.into_boxed_str());
            }
        }
    }

    // `extends { ... }` and other env-only blocks are ignored by the generic
    // parser only if they are dictionary blocks; extends is one, so fine.
    let parsed = parse_bru(rest)?;
    if let Some(pairs) = parsed.dict("vars") {
        vars = pairs.clone();
    }
    Ok((vars, secrets))
}

/// Parse a .env (dotenv) file into key/value pairs.
pub fn parse_dotenv(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in input.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some(eq) = line.find('=') {
            let key = line[..eq].trim().to_string();
            let mut value = line[eq + 1..].trim().to_string();
            if (value.starts_with('"') && value.ends_with('"') && value.len() >= 2)
                || (value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2)
            {
                value = value[1..value.len() - 1].to_string();
            }
            out.push((key, value));
        }
    }
    out
}
