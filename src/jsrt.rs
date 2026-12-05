//! JS script runtime for bru-rs (bruno-js equivalent), powered by QuickJS
//! via the `rquickjs` crate.
//!
//! The public surface of this module is the contract used by the runner
//! integration (`run_script` plus the `Script*` types below). Everything
//! else — the `bru` / `req` / `res` objects, the chai-compatible
//! `expect` / `assert`, `test()` and the `require()` resolution table — is
//! implemented in the JS prelude (`PRELUDE_JS`) that is evaluated inside a
//! fresh QuickJS context for every script. State crosses the Rust/JS
//! boundary as JSON in both directions.
//!
//! See docs/JS-ENGINE.md for the engine choice and the list of explicitly
//! unsupported features. `bru.sendRequest` is supported when the host
//! supplies a sender (the runner does); without one it fails with an
//! explicit "not supported" error instead of silently succeeding.
#![allow(dead_code)]

use serde::Serialize;
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    PreRequest,
    PostResponse,
    Tests,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScriptRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScriptResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub body_text: String,
    pub response_time_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptScopes {
    pub runtime_vars: Map<String, Value>,
    pub env_vars: Map<String, Value>,
    pub global_env_vars: Map<String, Value>,
    pub collection_vars: Map<String, Value>,
    pub folder_vars: Map<String, Value>,
    pub request_vars: Map<String, Value>,
    pub process_env: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScriptTestResult {
    pub name: String,
    pub status: String, // "pass" | "fail"
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptOutcome {
    pub scopes: ScriptScopes,
    pub request: Option<ScriptRequest>,
    pub skip_request: bool,
    pub stop_execution: bool,
    pub next_request: Option<Option<String>>,
    pub test_results: Vec<ScriptTestResult>,
    pub console_output: Vec<String>,
}

#[derive(Serialize)]
struct InitPayload {
    scopes: InitScopes,
    request: Option<InitRequest>,
    response: Option<InitResponse>,
}

#[derive(Serialize)]
struct InitScopes {
    runtime_vars: Map<String, Value>,
    env_vars: Map<String, Value>,
    global_env_vars: Map<String, Value>,
    collection_vars: Map<String, Value>,
    folder_vars: Map<String, Value>,
    request_vars: Map<String, Value>,
    process_env: Map<String, Value>,
}

#[derive(Serialize)]
struct InitRequest {
    method: String,
    url: String,
    headers: Map<String, Value>,
    body: Value,
    has_body: bool,
}

#[derive(Serialize)]
struct InitResponse {
    status: u16,
    status_text: String,
    headers: Map<String, Value>,
    body: Value,
    body_text: String,
    response_time_ms: u64,
}

fn headers_to_map(headers: &[(String, String)], lowercase_keys: bool) -> Map<String, Value> {
    let mut map = Map::new();
    for (k, v) in headers {
        let key = if lowercase_keys { k.to_lowercase() } else { k.clone() };
        map.insert(key, Value::String(v.clone()));
    }
    map
}

fn map_to_headers(map: &Map<String, Value>) -> Vec<(String, String)> {
    map.iter()
        .map(|(k, v)| {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (k.clone(), s)
        })
        .collect()
}

fn value_to_map(v: &Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    }
}

/// One `bru.sendRequest()` call handed to the host: the cleaned
/// request config JSON the script passed (`{url, method, headers,
/// data, params, timeout, ...}`).
pub type SendRequestHandler<'a> = dyn Fn(&Value) -> SendOutcome + 'a;

/// The host's result for one sendRequest call. On success `payload`
/// is the response object (`{status, statusText, headers, data,
/// responseTime}`); on failure it is `{message, status?, response?}`
/// where `response` has the success shape when a response was
/// received (the original's Axios error carries it).
pub struct SendOutcome {
    pub ok: bool,
    pub payload: Value,
}

/// Run one Bruno script (pre-request, post-response or tests) in a fresh
/// QuickJS context and return the mutated state.
///
/// An uncaught script error (including a failed `expect` outside `test()`)
/// is returned as `Err(message)`. Assertion failures *inside* `test()` are
/// reported through `ScriptOutcome::test_results`, mirroring bruno-js.
pub fn run_script(
    kind: ScriptKind,
    source: &str,
    scopes: ScriptScopes,
    request: Option<&ScriptRequest>,
    response: Option<&ScriptResponse>,
) -> Result<ScriptOutcome, String> {
    run_script_with_sender(kind, source, scopes, request, response, None)
}

/// `run_script` with a host handler for `bru.sendRequest()`. Without
/// a handler, sendRequest calls are completed with an explicit
/// "not supported" error, as before.
pub fn run_script_with_sender(
    kind: ScriptKind,
    source: &str,
    scopes: ScriptScopes,
    request: Option<&ScriptRequest>,
    response: Option<&ScriptResponse>,
    sender: Option<&SendRequestHandler<'_>>,
) -> Result<ScriptOutcome, String> {
    let _ = kind; // all three kinds share the same context surface in bruno-js

    let payload = InitPayload {
        scopes: InitScopes {
            runtime_vars: scopes.runtime_vars.clone(),
            env_vars: scopes.env_vars.clone(),
            global_env_vars: scopes.global_env_vars.clone(),
            collection_vars: scopes.collection_vars.clone(),
            folder_vars: scopes.folder_vars.clone(),
            request_vars: scopes.request_vars.clone(),
            process_env: scopes.process_env.clone(),
        },
        request: request.map(|r| InitRequest {
            method: r.method.clone(),
            url: r.url.clone(),
            headers: headers_to_map(&r.headers, false),
            body: r.body.clone().unwrap_or(Value::Null),
            has_body: r.body.is_some(),
        }),
        response: response.map(|r| InitResponse {
            status: r.status,
            status_text: r.status_text.clone(),
            headers: headers_to_map(&r.headers, true),
            body: r.body.clone(),
            body_text: r.body_text.clone(),
            response_time_ms: r.response_time_ms,
        }),
    };
    let payload_json = serde_json::to_string(&payload).map_err(|e| e.to_string())?;

    let runtime = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
    runtime.set_memory_limit(256 * 1024 * 1024);
    let deadline = Instant::now() + Duration::from_secs(30);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));
    let context = rquickjs::Context::full(&runtime).map_err(|e| e.to_string())?;

    // 1. Prelude (bru/req/res/expect/test/require/...).
    context.with(|ctx| {
        ctx.eval::<(), _>(PRELUDE_JS).map_err(|e| e.to_string())
    })?;

    // 2. Inject the initial state and build the context objects.
    let init_code = format!(
        "globalThis.__bru_init(JSON.parse({}));",
        serde_json::to_string(&payload_json).map_err(|e| e.to_string())?
    );
    context.with(|ctx| ctx.eval::<(), _>(init_code.as_str()).map_err(|e| e.to_string()))?;

    // 3. Run the user script inside an async closure (top-level await and
    //    top-level return both work, like bruno-js's wrapped scripts).
    let wrapped = format!(
        "globalThis.__bru_main = (async () => {{\n{source}\n}})();\n\
         globalThis.__bru_main.then(\
           () => {{ globalThis.__bru_finish(null); }},\
           (e) => {{ globalThis.__bru_finish(e); }});"
    );
    context.with(|ctx| ctx.eval::<(), _>(wrapped.as_str()).map_err(|e| e.to_string()))?;

    // 4. Drive the QuickJS job queue until the script (including pending
    //    test() callbacks and timers) has settled.
    //    rquickjs 0.15 removed `Runtime::execute_pending_job`; the
    //    replacement is `Ctx::drain_jobs` (drains until empty, stops at the
    //    first throwing job) plus `Runtime::is_job_pending`.
    let mut guard = 0u32;
    loop {
        // Settle any queued bru.sendRequest() calls through the host
        // handler before checking completion: a fire-and-forget
        // sendRequest with a callback must still complete (and run
        // its callback) before the script is considered done, as in
        // bruno-js.
        let pending_json: String = context.with(|ctx| {
            ctx.eval::<String, _>("globalThis.__bru_pending_send_requests()")
                .unwrap_or_else(|_| "[]".to_string())
        });
        let pending: Vec<Value> =
            serde_json::from_str(&pending_json).unwrap_or_default();
        if !pending.is_empty() {
            for req in &pending {
                let id = req.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                let config = req.get("config").cloned().unwrap_or(Value::Null);
                let outcome = match sender {
                    Some(handler) => handler(&config),
                    None => SendOutcome {
                        ok: false,
                        payload: json!({
                            "message": "bru.sendRequest() is not supported in this script context"
                        }),
                    },
                };
                let payload_text = outcome.payload.to_string();
                let call = format!(
                    "globalThis.__bru_complete_send_request({}, {}, {});",
                    id,
                    outcome.ok,
                    serde_json::to_string(&payload_text).unwrap_or_default()
                );
                context.with(|ctx| {
                    let _ = ctx.eval::<(), _>(call.as_str());
                });
            }
            // Let the completion callbacks / promise reactions run.
            let _ = context.with(|ctx| ctx.drain_jobs());
            guard += 1;
            if guard > 1_000_000 {
                return Err("script exceeded the job-queue limit".to_string());
            }
            continue;
        }
        // Drain all currently queued microtasks / promise reactions.
        if let Err(job_err) = context.with(|ctx| ctx.drain_jobs()) {
            // Extract the throwing job's exception message when possible.
            let msg = context.with(|ctx| {
                job_err
                    .clone()
                    .into_value(&ctx)
                    .ok()
                    .and_then(|v| {
                        v.as_object()
                            .and_then(|o| o.get::<_, String>("message").ok())
                    })
                    .unwrap_or_else(|| job_err.to_string())
            });
            return Err(msg);
        }
        let done: bool = context.with(|ctx| {
            ctx.eval::<bool, _>("globalThis.__bru_done === true")
                .unwrap_or(false)
        });
        if done {
            break;
        }
        // No pending jobs after a drain: fire any pending timer callbacks
        // (setTimeout / bru.sleep), which may schedule new jobs.
        if !runtime.is_job_pending() {
            let fired: i64 = context.with(|ctx| {
                ctx.eval::<i64, _>("globalThis.__bru_fire_timers()")
                    .unwrap_or(0)
            });
            if fired > 0 {
                guard += 1;
                if guard > 1_000_000 {
                    return Err("script exceeded the job-queue limit".to_string());
                }
                continue;
            }
            // Nothing left to run but the promise never settled (e.g.
            // a promise that never resolves). Fail explicitly.
            let done: bool = context.with(|ctx| {
                ctx.eval::<bool, _>("globalThis.__bru_done === true")
                    .unwrap_or(false)
            });
            if !done {
                return Err(
                    "script did not settle: a promise was left pending with no scheduled work"
                        .to_string(),
                );
            }
            break;
        }
        guard += 1;
        if guard > 1_000_000 {
            return Err("script exceeded the job-queue limit".to_string());
        }
    }

    // 5. Extract the resulting state as JSON.
    let result_json: String = context.with(|ctx| {
        ctx.eval::<String, _>("globalThis.__bru_extract()")
            .map_err(|e| e.to_string())
    })?;
    let result: Value = serde_json::from_str(&result_json).map_err(|e| e.to_string())?;

    if let Some(err) = result.get("scriptError").and_then(|v| v.as_str()) {
        if !err.is_empty() {
            return Err(err.to_string());
        }
    }

    let out_scopes = result.get("scopes").cloned().unwrap_or(Value::Null);
    let out_scopes = ScriptScopes {
        runtime_vars: value_to_map(out_scopes.get("runtime_vars").unwrap_or(&Value::Null)),
        env_vars: value_to_map(out_scopes.get("env_vars").unwrap_or(&Value::Null)),
        global_env_vars: value_to_map(out_scopes.get("global_env_vars").unwrap_or(&Value::Null)),
        collection_vars: value_to_map(out_scopes.get("collection_vars").unwrap_or(&Value::Null)),
        folder_vars: value_to_map(out_scopes.get("folder_vars").unwrap_or(&Value::Null)),
        request_vars: value_to_map(out_scopes.get("request_vars").unwrap_or(&Value::Null)),
        process_env: value_to_map(out_scopes.get("process_env").unwrap_or(&Value::Null)),
    };

    // Request: Some only when a request was supplied and the script changed it.
    let out_request = match (request, result.get("request")) {
        (Some(orig), Some(req_val)) if !req_val.is_null() => {
            let headers = map_to_headers(&value_to_map(
                req_val.get("headers").unwrap_or(&Value::Null),
            ));
            let body = if req_val
                .get("hasBody")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                Some(req_val.get("body").cloned().unwrap_or(Value::Null))
            } else {
                None
            };
            let candidate = ScriptRequest {
                method: req_val
                    .get("method")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                url: req_val
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                headers,
                body,
            };
            if candidate != *orig {
                Some(candidate)
            } else {
                None
            }
        }
        _ => None,
    };

    let runner = result.get("runner").cloned().unwrap_or(Value::Null);
    let next_request = if runner
        .get("nextCalled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        Some(
            runner
                .get("next")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        )
    } else {
        None
    };

    let test_results = result
        .get("tests")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|t| ScriptTestResult {
                    name: t
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    status: t
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pass")
                        .to_string(),
                    error: t.get("error").and_then(|v| v.as_str()).map(|s| s.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();

    let console_output = result
        .get("console")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    Ok(ScriptOutcome {
        scopes: out_scopes,
        request: out_request,
        skip_request: runner
            .get("skip")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        stop_execution: runner
            .get("stop")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        next_request,
        test_results,
        console_output,
    })
}

const PRELUDE_JS: &str = include_str!("jsrt_prelude.js");


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scopes_with(pairs: &[(&str, Value)]) -> ScriptScopes {
        let mut s = ScriptScopes::default();
        for (k, v) in pairs {
            s.runtime_vars.insert(k.to_string(), v.clone());
        }
        s
    }

    fn sample_request() -> ScriptRequest {
        ScriptRequest {
            method: "GET".to_string(),
            url: "https://example.com/users".to_string(),
            headers: vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("X-Old".to_string(), "1".to_string()),
            ],
            body: Some(json!({"a": 1})),
        }
    }

    fn sample_response() -> ScriptResponse {
        ScriptResponse {
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("X-Powered-By".to_string(), "Express".to_string()),
            ],
            body: json!({"user": {"name": "bruno", "tags": ["a", "b"]}, "items": [{"id": 1, "amount": 10}, {"id": 2, "amount": 30}]}),
            body_text: "{\"user\":{\"name\":\"bruno\"}}".to_string(),
            response_time_ms: 42,
        }
    }

    #[test]
    fn var_read_write_delete() {
        let mut scopes = scopes_with(&[("existing", json!("hello"))]);
        scopes.env_vars.insert("host".to_string(), json!("https://api.example.com"));
        let out = run_script(
            ScriptKind::PreRequest,
            r#"
            bru.setVar('token', 'abc123');
            bru.setVar('fromExisting', bru.getVar('existing'));
            bru.setVar('gone', 1);
            bru.deleteVar('gone');
            bru.setEnvVar('fresh', bru.getEnvVar('host') + '/v1');
            bru.deleteEnvVar('host');
            bru.setGlobalEnvVar('region', 'eu');
            "#,
            scopes,
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.scopes.runtime_vars.get("token"), Some(&json!("abc123")));
        assert_eq!(out.scopes.runtime_vars.get("fromExisting"), Some(&json!("hello")));
        assert_eq!(out.scopes.runtime_vars.get("gone"), None);
        assert_eq!(out.scopes.env_vars.get("fresh"), Some(&json!("https://api.example.com/v1")));
        assert_eq!(out.scopes.env_vars.get("host"), None);
        assert_eq!(out.scopes.global_env_vars.get("region"), Some(&json!("eu")));
        assert!(out.request.is_none());
    }

    #[test]
    fn var_scopes_and_process_env() {
        let mut scopes = ScriptScopes::default();
        scopes.collection_vars.insert("cv".to_string(), json!("collection"));
        scopes.folder_vars.insert("fv".to_string(), json!("folder"));
        scopes.request_vars.insert("rv".to_string(), json!("request"));
        scopes.process_env.insert("API_KEY".to_string(), json!("secret"));
        scopes.collection_vars.insert("__name__".to_string(), json!("my-collection"));
        let out = run_script(
            ScriptKind::PreRequest,
            r#"
            bru.setVar('joined', [bru.getCollectionVar('cv'), bru.getFolderVar('fv'), bru.getRequestVar('rv'), bru.getProcessEnv('API_KEY'), bru.getCollectionName()].join('|'));
            bru.setVar('interp', bru.interpolate('{{cv}}/{{process.env.API_KEY}}'));
            "#,
            scopes,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            out.scopes.runtime_vars.get("joined"),
            Some(&json!("collection|folder|request|secret|my-collection"))
        );
        assert_eq!(out.scopes.runtime_vars.get("interp"), Some(&json!("collection/secret")));
    }

    #[test]
    fn request_rewrite() {
        let req = sample_request();
        let out = run_script(
            ScriptKind::PreRequest,
            r#"
            req.setUrl('https://example.com/v2/users');
            req.setMethod('POST');
            req.setHeader('Authorization', 'Bearer xyz');
            req.setHeader('X-Old', '2');
            const b = req.getBody();
            b.a = 2;
            req.setBody(b);
            bru.setVar('authMode', req.getAuthMode());
            bru.setVar('host', req.getHost());
            "#,
            ScriptScopes::default(),
            Some(&req),
            None,
        )
        .unwrap();
        let new_req = out.request.expect("request should be reported as changed");
        assert_eq!(new_req.method, "POST");
        assert_eq!(new_req.url, "https://example.com/v2/users");
        assert!(new_req.headers.contains(&("Authorization".to_string(), "Bearer xyz".to_string())));
        assert!(new_req.headers.contains(&("X-Old".to_string(), "2".to_string())));
        assert_eq!(new_req.body, Some(json!({"a": 2})));
        assert_eq!(out.scopes.runtime_vars.get("authMode"), Some(&json!("bearer")));
        assert_eq!(out.scopes.runtime_vars.get("host"), Some(&json!("example.com")));
    }

    #[test]
    fn request_unchanged_is_none() {
        let req = sample_request();
        let out = run_script(
            ScriptKind::PreRequest,
            "const u = req.getUrl();",
            ScriptScopes::default(),
            Some(&req),
            None,
        )
        .unwrap();
        assert!(out.request.is_none());
    }

    #[test]
    fn response_reading_and_query() {
        let res = sample_response();
        let out = run_script(
            ScriptKind::Tests,
            r#"
            test('status ok', () => {
              expect(res.getStatus()).to.equal(200);
              expect(res.getStatusText()).to.equal('OK');
              expect(res.getHeader('X-Powered-By')).to.equal('Express');
              expect(res.getResponseTime()).to.equal(42);
              expect(res.body.user.name).to.equal('bruno');
            });
            test('bruno-query paths', () => {
              expect(res('user.name')).to.equal('bruno');
              expect(res('items[1].amount')).to.equal(30);
              expect(res('..amount')).to.eql([10, 30]);
              expect(res('items[?].amount', (i) => i.amount > 20)).to.eql([30]);
            });
            "#,
            ScriptScopes::default(),
            None,
            Some(&res),
        )
        .unwrap();
        assert_eq!(out.test_results.len(), 2);
        assert!(out.test_results.iter().all(|t| t.status == "pass"), "{:?}", out.test_results);
    }

    #[test]
    fn test_pass_and_fail_messages() {
        let res = sample_response();
        let out = run_script(
            ScriptKind::Tests,
            r#"
            test('passing', () => { expect(1 + 1).to.equal(2); });
            test('failing equal', () => { expect('a').to.equal('b'); });
            test('failing deep', () => { expect({x: 1}).to.eql({x: 2}); });
            test('failing length', () => { expect([1, 2]).to.have.lengthOf(3); });
            "#,
            ScriptScopes::default(),
            None,
            Some(&res),
        )
        .unwrap();
        assert_eq!(out.test_results.len(), 4);
        assert_eq!(out.test_results[0].status, "pass");
        assert_eq!(out.test_results[1].status, "fail");
        assert_eq!(out.test_results[1].error.as_deref(), Some("expected 'a' to equal 'b'"));
        assert_eq!(out.test_results[2].status, "fail");
        assert_eq!(
            out.test_results[2].error.as_deref(),
            Some("expected { x: 1 } to deeply equal { x: 2 }")
        );
        assert_eq!(out.test_results[3].status, "fail");
        assert_eq!(
            out.test_results[3].error.as_deref(),
            Some("expected [ 1, 2 ] to have a length of 3 but got 2")
        );
    }

    #[test]
    fn expect_assertion_surface() {
        let out = run_script(
            ScriptKind::Tests,
            r#"
            test('chai surface', () => {
              expect(5).to.be.above(3);
              expect(5).to.be.below(10);
              expect(5).to.be.at.least(5);
              expect('hello world').to.include('world');
              expect([1, 2, 3]).to.include(2);
              expect({a: 1, b: 2}).to.have.property('a', 1);
              expect({a: 1}).to.have.keys('a');
              expect('abc123').to.match(/^[a-z]+\d+$/);
              expect(true).to.be.true;
              expect(null).to.be.null;
              expect(undefined).to.be.undefined;
              expect(() => { throw new Error('boom'); }).to.throw('boom');
              expect(3.14159).to.be.closeTo(3.14, 0.01);
              expect(2).to.be.oneOf([1, 2, 3]);
              expect('x').to.not.equal('y');
              assert.equal(2, 2);
              assert.deepEqual({a: [1]}, {a: [1]});
              assert.isString('s');
              assert.lengthOf('abcd', 4);
            });
            test('negated failure message', () => {
              expect(1).to.not.equal(1);
            });
            "#,
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.test_results[0].status, "pass", "{:?}", out.test_results[0]);
        assert_eq!(out.test_results[1].status, "fail");
        assert_eq!(out.test_results[1].error.as_deref(), Some("expected 1 to not equal 1"));
    }

    #[test]
    fn runner_controls() {
        let out = run_script(
            ScriptKind::PreRequest,
            "bru.runner.setNextRequest('login');",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.next_request, Some(Some("login".to_string())));
        assert!(!out.skip_request && !out.stop_execution);

        let out = run_script(
            ScriptKind::PreRequest,
            "bru.runner.skipRequest(); bru.runner.stopExecution(); bru.setNextRequest(null);",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap();
        assert!(out.skip_request);
        assert!(out.stop_execution);
        assert_eq!(out.next_request, Some(None));

        let out = run_script(
            ScriptKind::PreRequest,
            "bru.setVar('x', 1);",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.next_request, None);
    }

    #[test]
    fn require_resolution_table() {
        let out = run_script(
            ScriptKind::PreRequest,
            r#"
            const _ = require('lodash');
            bru.setVar('got', _.get({a: {b: 7}}, 'a.b'));
            bru.setVar('uniq', _.uniq([1, 1, 2]).join(','));
            const { v4 } = require('uuid');
            bru.setVar('uuidOk', /^[0-9a-f-]{36}$/.test(v4()));
            const CryptoJS = require('crypto-js');
            bru.setVar('sha', CryptoJS.SHA256('abc').toString());
            bru.setVar('md5', CryptoJS.MD5('abc').toString());
            bru.setVar('b64', Buffer.from('hello').toString('base64'));
            bru.setVar('roundtrip', atob(btoa('bruno')));
            bru.setVar('momentFmt', require('moment')('2024-01-02T03:04:05').format('YYYY-MM-DD'));
            bru.setVar('pathJoin', require('path').join('a', 'b', 'c.txt'));
            "#,
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.scopes.runtime_vars.get("got"), Some(&json!(7)));
        assert_eq!(out.scopes.runtime_vars.get("uniq"), Some(&json!("1,2")));
        assert_eq!(out.scopes.runtime_vars.get("uuidOk"), Some(&json!(true)));
        assert_eq!(
            out.scopes.runtime_vars.get("sha"),
            Some(&json!("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        );
        assert_eq!(
            out.scopes.runtime_vars.get("md5"),
            Some(&json!("900150983cd24fb0d6963f7d28e17f72"))
        );
        assert_eq!(out.scopes.runtime_vars.get("b64"), Some(&json!("aGVsbG8=")));
        assert_eq!(out.scopes.runtime_vars.get("roundtrip"), Some(&json!("bruno")));
        assert_eq!(out.scopes.runtime_vars.get("momentFmt"), Some(&json!("2024-01-02")));
        assert_eq!(out.scopes.runtime_vars.get("pathJoin"), Some(&json!("a/b/c.txt")));
    }

    #[test]
    fn require_unknown_module_is_explicit_error() {
        let err = run_script(
            ScriptKind::PreRequest,
            "require('axios');",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("axios"), "{err}");
        assert!(err.contains("not supported"), "{err}");

        let err = run_script(
            ScriptKind::PreRequest,
            "require('totally-unknown-mod');",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("Cannot find module 'totally-unknown-mod'"), "{err}");
    }

    #[test]
    fn send_request_is_explicit_error() {
        let err = run_script(
            ScriptKind::PreRequest,
            "await bru.sendRequest('https://example.com');",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("sendRequest"), "{err}");
        assert!(err.contains("not supported"), "{err}");
    }

    #[test]
    fn console_output_captured() {
        let out = run_script(
            ScriptKind::PreRequest,
            "console.log('hello', 42); console.error('oops');",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.console_output, vec!["hello 42".to_string(), "oops".to_string()]);
    }

    #[test]
    fn async_script_and_sleep() {
        let out = run_script(
            ScriptKind::Tests,
            r#"
            await bru.sleep(1);
            bru.setVar('afterSleep', true);
            test('async test', async () => {
              await bru.sleep(1);
              expect(res.getStatus()).to.equal(200);
            });
            "#,
            ScriptScopes::default(),
            None,
            Some(&sample_response()),
        )
        .unwrap();
        assert_eq!(out.scopes.runtime_vars.get("afterSleep"), Some(&json!(true)));
        assert_eq!(out.test_results.len(), 1);
        assert_eq!(out.test_results[0].status, "pass");
    }

    #[test]
    fn uncaught_error_is_err() {
        let err = run_script(
            ScriptKind::PreRequest,
            "throw new Error('kaboom');",
            ScriptScopes::default(),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("kaboom"), "{err}");
    }

    // Modelled on ref-bruno/packages/bruno-tests fixtures:
    // collection/scripting/api/bru/setVar.bru + api/res/getBody.bru +
    // scripting/js data-types test (bru var round-trip with eql).
    #[test]
    fn bruno_tests_fixture_style() {
        let res = sample_response();
        let out = run_script(
            ScriptKind::Tests,
            r#"
            bru.setVar('dataTypeVarTest', {
              boolean: false, number: 1, string: 'bruno',
              array: [1, 2, 3, 4, 5], object: { hello: 'bruno' }, null: null
            });
            test('data types check via bru var', function() {
              const v = bru.getVar('dataTypeVarTest');
              expect(v).to.eql({
                boolean: false, number: 1, string: 'bruno',
                array: [1, 2, 3, 4, 5], object: { hello: 'bruno' }, null: null
              });
            });
            test('res.getBody()', function() {
              const data = res.getBody();
              expect(data.user.name).to.eql('bruno');
            });
            "#,
            ScriptScopes::default(),
            None,
            Some(&res),
        )
        .unwrap();
        assert_eq!(out.test_results.len(), 2);
        assert!(out.test_results.iter().all(|t| t.status == "pass"), "{:?}", out.test_results);
    }
}
