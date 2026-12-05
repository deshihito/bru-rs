//! `bru docs generate` — standalone HTML documentation for the
//! collection in the current directory, following
//! ref-bruno/packages/bruno-cli/src/commands/docs/generate.js and
//! bruno-common's api-docs module (buildApiDocsHtml).
//!
//! The HTML shell is byte-identical to the original's: same
//! template, same CDN renderer base (https://cdn.usebruno.com),
//! same embedded-data construction (OpenCollection YAML, jsesc-style
//! double-quoted escaping, script-sequence hardening), same file
//! naming, messages and exit codes. The OpenCollection conversion
//! of the collection items is bru-rs's subset (http/graphql items,
//! folders, environments); see docs/SPEC.md §9.

use crate::bru::{AuthConfig, BodyData, Pair};
use crate::collection::FolderItem;
use crate::color;
use serde_json::{json, Map as JMap, Value as JValue};
use std::path::{Path, PathBuf};

const EXIT_GENERIC: u8 = 255;
const EXIT_ENV_NOT_FOUND: u8 = 6;
const EXIT_INVALID_FILE: u8 = 10;

fn escape_html_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn harden_script_sequences(value: &str) -> String {
    value.replace("</", "<\\/").replace("<!--", "<\\!--")
}

fn sanitize_docs_file_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20 {
                '-'
            } else {
                c
            }
        })
        .collect();
    replaced
        .trim_start_matches(|c| c == '.' || c == ' ' || c == '-')
        .trim_end_matches(|c| c == '.' || c == ' ')
        .to_string()
}

fn api_docs_file_name(collection_name: &str) -> String {
    let base = sanitize_docs_file_name(collection_name);
    let base = if base.is_empty() { "collection".to_string() } else { base };
    format!("{base}-documentation.html")
}

fn strip_git_credentials(url: &str) -> String {
    // Minimal URL userinfo stripping, mirroring stripGitCredentials.
    if let Some(scheme_end) = url.find("://") {
        let rest = &url[scheme_end + 3..];
        if let Some(at) = rest.find('@') {
            let after = &rest[at + 1..];
            if !after.contains('/') || rest[..at].contains(':') || !rest[..at].is_empty() {
                return format!("{}{}", &url[..scheme_end + 3], after);
            }
        }
    }
    url.to_string()
}

fn git_remote_url(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "--get", "remote.origin.url"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if url.is_empty() {
        None
    } else {
        Some(strip_git_credentials(&url))
    }
}

// ---------------------------------------------------------------------------
// OpenCollection conversion (subset)

fn pairs_json(pairs: &[Pair]) -> JValue {
    JValue::Array(
        pairs
            .iter()
            .map(|p| json!({"name": p.name, "value": p.value_str(), "enabled": p.enabled}))
            .collect(),
    )
}

fn auth_oc(auth: &AuthConfig) -> JValue {
    let mut out = JMap::new();
    out.insert("type".to_string(), json!(auth.mode));
    match auth.mode.as_str() {
        "basic" => {
            if let Some((u, p)) = &auth.basic {
                out.insert("username".into(), json!(u));
                out.insert("password".into(), json!(p));
            }
        }
        "bearer" => {
            if let Some(t) = &auth.bearer_token {
                out.insert("token".into(), json!(t));
            }
        }
        "apikey" => {
            if let Some((k, v, placement)) = &auth.apikey {
                out.insert("key".into(), json!(k));
                out.insert("value".into(), json!(v));
                out.insert("placement".into(), json!(placement));
            }
        }
        "oauth2" => {
            if let Some(raw) = auth.raw.get("oauth2") {
                for (k, v) in raw {
                    out.insert(k.clone(), json!(v));
                }
            }
        }
        _ => {}
    }
    JValue::Object(out)
}

fn body_oc(body: &BodyData) -> JValue {
    match body.mode.as_str() {
        "json" => json!({"type": "json", "content": body.json.clone().unwrap_or_default()}),
        "text" => json!({"type": "text", "content": body.text.clone().unwrap_or_default()}),
        "xml" => json!({"type": "xml", "content": body.xml.clone().unwrap_or_default()}),
        "sparql" => json!({"type": "sparql", "content": body.sparql.clone().unwrap_or_default()}),
        "formUrlEncoded" => json!({"type": "form-urlencoded", "content": pairs_json(&body.form_url_encoded)}),
        "multipartForm" => {
            let content: Vec<JValue> = body
                .multipart
                .iter()
                .map(|p| {
                    let value = if p.is_file {
                        format!("@file({})", p.value)
                    } else {
                        p.value.clone()
                    };
                    json!({"name": p.name, "value": value, "enabled": p.enabled})
                })
                .collect();
            json!({"type": "multipart-form", "content": content})
        }
        "graphql" => json!({
            "type": "graphql",
            "query": body.graphql_query.clone().unwrap_or_default(),
            "variables": body.graphql_vars.clone().unwrap_or_default(),
        }),
        _ => json!({"type": "none"}),
    }
}

fn request_oc(item: &crate::bru::RequestItem) -> JValue {
    let req = &item.request;
    let params: Vec<JValue> = req
        .params
        .iter()
        .map(|p| json!({"name": p.name, "value": p.value, "type": p.kind, "enabled": p.enabled}))
        .collect();
    let kind = match item.req_type.as_str() {
        "graphql-request" => "graphql",
        "grpc-request" => "grpc",
        "ws-request" => "ws",
        _ => "http",
    };
    let mut doc = json!({
        "type": kind,
        "name": item.name,
        "seq": item.seq,
        "tags": item.tags,
    });
    doc[kind] = json!({
        "method": req.method,
        "url": req.url,
        "headers": pairs_json(&req.headers),
        "params": params,
        "auth": auth_oc(&req.auth),
        "body": body_oc(&req.body),
    });
    doc
}

fn items_oc(items: &[FolderItem], include_tags: &[String], exclude_tags: &[String]) -> Vec<JValue> {
    let mut out = Vec::new();
    for item in items {
        match item {
            FolderItem::Request(r) => {
                let has_include = include_tags.is_empty()
                    || r.tags.iter().any(|t| include_tags.contains(t));
                let has_exclude = r.tags.iter().any(|t| exclude_tags.contains(t));
                if has_include && !has_exclude {
                    out.push(request_oc(r));
                }
            }
            FolderItem::Folder(f) => {
                let children = items_oc(&f.items, include_tags, exclude_tags);
                if !children.is_empty() || (include_tags.is_empty() && exclude_tags.is_empty()) {
                    out.push(json!({"type": "folder", "name": f.name, "items": children}));
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Environments

#[derive(Debug, Clone)]
struct DocEnv {
    name: String,
    /// (name, value, enabled, secret)
    variables: Vec<(String, String, bool, bool)>,
}

fn load_doc_environments(root: &Path) -> Result<Vec<DocEnv>, String> {
    let dir = root.join("environments");
    let mut envs = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(envs);
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        match ext {
            "bru" => {
                let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                let (pairs, secrets) = crate::bru::parse_env_file(&text)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let variables = pairs
                    .iter()
                    .map(|p| {
                        (
                            p.name.clone(),
                            p.value_str().to_string(),
                            p.enabled,
                            secrets.contains(&p.name),
                        )
                    })
                    .collect();
                envs.push(DocEnv { name, variables });
            }
            "yml" | "yaml" => {
                let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                let doc: serde_yaml::Value =
                    serde_yaml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
                let mut variables = Vec::new();
                if let Some(seq) = doc.get("variables").and_then(|v| v.as_sequence()) {
                    for entry in seq {
                        let get = |k: &str| entry.get(k);
                        let vname = get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        if vname.is_empty() {
                            continue;
                        }
                        let value = match get("value") {
                            Some(serde_yaml::Value::String(s)) => s.clone(),
                            Some(serde_yaml::Value::Number(n)) => n.to_string(),
                            Some(serde_yaml::Value::Bool(b)) => b.to_string(),
                            _ => String::new(),
                        };
                        let enabled = get("enabled")
                            .and_then(|v| v.as_bool())
                            .unwrap_or_else(|| !get("disabled").and_then(|v| v.as_bool()).unwrap_or(false));
                        let secret = get("secret").and_then(|v| v.as_bool()).unwrap_or(false);
                        variables.push((vname, value, enabled, secret));
                    }
                }
                envs.push(DocEnv { name, variables });
            }
            _ => {}
        }
    }
    Ok(envs)
}

fn envs_json(envs: &[DocEnv]) -> JValue {
    JValue::Array(
        envs.iter()
            .map(|env| {
                json!({
                    "name": env.name,
                    "variables": env.variables.iter().map(|(n, v, e, s)| {
                        json!({"name": n, "value": v, "enabled": e, "secret": s, "type": "text"})
                    }).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// HTML construction (buildApiDocsHtml)

fn build_api_docs_html(collection_name: &str, embedded_data: &str, git_url: Option<&str>) -> String {
    let git_line = match git_url {
        Some(url) => format!(
            "\n            repositoryUrl: {},",
            serde_json::to_string(&strip_git_credentials(url)).unwrap_or_default()
        ),
        None => String::new(),
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n    <meta charset=\"UTF-8\">\n    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n    <title>{} - API Documentation</title>\n    <style>\n        body {{ margin: 0; padding: 0; }}\n        #bruno-api-docs {{ width: 100vw; height: 100vh; }}\n    </style>\n    <link rel=\"stylesheet\" href=\"https://cdn.usebruno.com/api-docs/api-docs.css\">\n    <script src=\"https://cdn.usebruno.com/api-docs/api-docs.js\"></script>\n</head>\n<body>\n    <div id=\"bruno-api-docs\"></div>\n    <script>\n        const collectionData = {};\n        Bruno.apiDocs(document.getElementById('bruno-api-docs'), {{\n            content: collectionData,{}\n            theme: 'light'\n        }});\n    </script>\n</body>\n</html>",
        escape_html_text(collection_name),
        embedded_data,
        git_line
    )
}

// ---------------------------------------------------------------------------
// Command

struct DocsArgs {
    output: Option<String>,
    envs: Vec<String>,
    exclude_envs: Vec<String>,
    all_envs: bool,
    tags: Vec<String>,
    exclude_tags: Vec<String>,
    git_link: Option<bool>, // None = default, Some(true) = explicit --git-link
}

fn parse_list(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        for part in v.split(',') {
            let p = part.trim().to_string();
            if !p.is_empty() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn parse_docs_args(args: &[String]) -> DocsArgs {
    let mut out = DocsArgs {
        output: None,
        envs: Vec::new(),
        exclude_envs: Vec::new(),
        all_envs: false,
        tags: Vec::new(),
        exclude_tags: Vec::new(),
        git_link: None,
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
            "--output" | "-o" => out.output = take(&mut i),
            "--envs" => {
                if let Some(v) = take(&mut i) {
                    out.envs.push(v);
                }
            }
            "--exclude-envs" => {
                if let Some(v) = take(&mut i) {
                    out.exclude_envs.push(v);
                }
            }
            "--tags" => {
                if let Some(v) = take(&mut i) {
                    out.tags.push(v);
                }
            }
            "--exclude-tags" => {
                if let Some(v) = take(&mut i) {
                    out.exclude_tags.push(v);
                }
            }
            "--all-envs" => out.all_envs = true,
            "--git-link" => out.git_link = Some(true),
            "--no-git-link" => out.git_link = Some(false),
            _ => {}
        }
        i += 1;
    }
    out
}

/// `bru docs generate ...`; returns the process exit code.
pub fn docs_command(args: &[String]) -> u8 {
    if args.first().map(|s| s.as_str()) != Some("generate") {
        eprintln!("Usage: bru docs generate [--output <path>] [--envs <names>] [--all-envs] [--tags <tags>]");
        return 1;
    }
    let parsed = parse_docs_args(&args[1..]);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    let collection = match crate::collection::load_collection(&cwd) {
        Ok(c) => c,
        Err(_) => {
            eprintln!(
                "{} {}",
                color::red("Failed to generate documentation:"),
                "Unable to find bruno.json in the current directory"
            );
            return EXIT_GENERIC;
        }
    };
    let all_envs = match load_doc_environments(&collection.root_path) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("{} {}", color::red("Failed to parse environment file: "), color::dim(&msg));
            return EXIT_INVALID_FILE;
        }
    };

    let include_envs = parse_list(&parsed.envs);
    let exclude_envs = parse_list(&parsed.exclude_envs);
    if parsed.all_envs && !include_envs.is_empty() {
        eprintln!("{}", color::red("--all-envs cannot be combined with --envs"));
        return EXIT_GENERIC;
    }
    let available: Vec<String> = all_envs.iter().map(|e| e.name.clone()).collect();
    let mut missing: Vec<String> = Vec::new();
    for name in include_envs.iter().chain(exclude_envs.iter()) {
        if !available.contains(name) && !missing.contains(name) {
            missing.push(name.clone());
        }
    }
    if !missing.is_empty() {
        let word = if missing.len() == 1 { "Environment" } else { "Environments" };
        eprintln!(
            "{}{}",
            color::red(&format!("{word} not found: ")),
            color::dim(&missing.join(", "))
        );
        return EXIT_ENV_NOT_FOUND;
    }
    let selected_envs: Vec<DocEnv> = if !include_envs.is_empty() {
        include_envs
            .iter()
            .filter(|n| !exclude_envs.contains(n))
            .filter_map(|n| all_envs.iter().find(|e| &e.name == n).cloned())
            .collect()
    } else if parsed.all_envs {
        all_envs
            .iter()
            .filter(|e| !exclude_envs.contains(&e.name))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let include_tags = parse_list(&parsed.tags);
    let exclude_tags = parse_list(&parsed.exclude_tags);

    let git_enabled = parsed.git_link != Some(false);
    let git_url = if git_enabled {
        git_remote_url(&collection.root_path)
    } else {
        None
    };
    if parsed.git_link == Some(true) && git_url.is_none() {
        eprintln!("{}", color::yellow("No git remote 'origin' found; the git link was omitted."));
    }

    let name = if collection.name.is_empty() {
        "Untitled Collection".to_string()
    } else {
        collection.name.clone()
    };
    let version = collection
        .bruno_config
        .get("version")
        .and_then(|v| match v {
            JValue::String(s) => Some(s.clone()),
            JValue::Number(n) => Some(n.to_string()),
            _ => None,
        });
    let exported_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let mut info = JMap::new();
    info.insert("name".to_string(), json!(name));
    if let Some(v) = version {
        info.insert("version".to_string(), json!(v));
    }
    let open_collection = json!({
        "opencollection": "1.0.0",
        "info": JValue::Object(info),
        "items": items_oc(&collection.items, &include_tags, &exclude_tags),
        "environments": envs_json(&selected_envs),
        "extensions": {
            "bruno": {
                "exportedAt": exported_at,
                "exportedUsing": format!("usebruno-cli/{}", crate::VERSION),
            }
        },
    });
    let yaml = match serde_yaml::to_string(&open_collection) {
        Ok(y) => y,
        Err(e) => {
            eprintln!("{} {}", color::red("Failed to generate documentation:"), e);
            return EXIT_GENERIC;
        }
    };
    let escaped = serde_json::to_string(&yaml).unwrap_or_else(|_| "\"\"".to_string());
    let embedded = harden_script_sequences(&escaped);
    let html = build_api_docs_html(&name, &embedded, git_url.as_deref());

    let output_path = match &parsed.output {
        Some(o) => abs_of(&cwd, o),
        None => cwd.join(api_docs_file_name(&name)),
    };
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if let Err(e) = std::fs::write(&output_path, html) {
        eprintln!("{} {}", color::red("Failed to generate documentation:"), e);
        return EXIT_GENERIC;
    }
    println!(
        "{}",
        color::green(&format!("Documentation generated: {}", output_path.display()))
    );
    if !collection.skipped_files.is_empty() {
        eprintln!(
            "{}",
            color::yellow(&format!(
                "{} file(s) could not be parsed and were left out of the documentation.",
                collection.skipped_files.len()
            ))
        );
    }
    0
}

fn abs_of(cwd: &Path, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}
