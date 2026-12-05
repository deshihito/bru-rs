//! Integration tests reproducing the manual comparison against the original
//! `@usebruno/cli` v1.16.0 (see docs/SPEC.md §9 for the comparison record).
//!
//! They run the built `bru` binary against a fixture collection served by a
//! local Python echo server (tests/fixtures/echo_server.py, port 18741).
//! The expected per-request assertion outcomes below are exactly what the
//! original CLI produced on the same fixtures. Since the 2026-12-05
//! drop-in decision (docs/SPEC.md §9.1), that includes the original's
//! bugs: `query {}` params are not sent, `params:path` / `params:query`
//! files are rejected, and secret variables interpolate as `null`.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PORT: u16 = 18741;

static SERVER: Mutex<Option<Child>> = Mutex::new(None);

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn server_up() -> bool {
    std::net::TcpStream::connect(("127.0.0.1", PORT)).is_ok()
}

/// Start the echo server unless one is already listening on the port.
fn ensure_server() {
    if server_up() {
        return;
    }
    let mut guard = SERVER.lock().unwrap();
    if server_up() {
        return;
    }
    let child = Command::new("python3")
        .arg(fixtures_dir().join("echo_server.py"))
        .arg(PORT.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn echo server (python3 required)");
    *guard = Some(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if server_up() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("echo server did not start on port {PORT}");
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Copy the fixture collection to a fresh temp dir and return its path.
fn stage_collection(tag: &str, extra_files: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bru-rs-it-{}-{tag}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    copy_dir(&fixtures_dir().join("collection"), &dir);
    for f in extra_files {
        fs::copy(fixtures_dir().join("divergence").join(f), dir.join(f)).unwrap();
    }
    dir
}

struct RunOutput {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    report: Option<serde_json::Value>,
}

const PROXY_PORT: u16 = 18742;
const TLS_PORT: u16 = 18743;

static PROXY_SERVER: Mutex<Option<Child>> = Mutex::new(None);

fn proxy_up() -> bool {
    std::net::TcpStream::connect(("127.0.0.1", PROXY_PORT)).is_ok()
}

fn ensure_proxy_server() {
    if proxy_up() {
        return;
    }
    let mut guard = PROXY_SERVER.lock().unwrap();
    if proxy_up() {
        return;
    }
    let child = Command::new("python3")
        .arg(fixtures_dir().join("proxy_server.py"))
        .arg(PROXY_PORT.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn proxy server (python3 required)");
    *guard = Some(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if proxy_up() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("proxy server did not start on port {PROXY_PORT}");
}

/// Stage the transport fixture collection (cookies/graphql/file/
/// multipart/redirect requests) into a fresh temp dir.
fn stage_transport_collection(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bru-rs-it-{}-{tag}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    copy_dir(&fixtures_dir().join("transport-collection"), &dir);
    dir
}

fn run_bru(cwd: &Path, args: &[&str]) -> RunOutput {
    run_bru_env(cwd, args, &[])
}

fn run_bru_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> RunOutput {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bru"));
    cmd.args(args).current_dir(cwd);
    // Deterministic proxy behavior: the ambient environment may carry
    // egress proxy variables; tests set them explicitly when needed.
    for var in [
        "http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY",
        "no_proxy", "NO_PROXY",
    ] {
        cmd.env_remove(var);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to run bru binary");
    let report = fs::read_to_string(cwd.join("report.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    RunOutput {
        status: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        report,
    }
}

/// filename -> number of failed assertions, from a JSON report.
fn failed_asserts_by_file(report: &serde_json::Value) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for r in report["results"].as_array().unwrap() {
        let file = r["test"]["filename"].as_str().unwrap().to_string();
        let failed = r["assertionResults"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["status"] == "fail")
            .count();
        map.insert(file, failed);
    }
    map
}

#[test]
fn full_collection_matches_original_v1_16_0() {
    ensure_server();
    let dir = stage_collection("full", &[]);
    let out = run_bru(&dir, &["run", "--env", "local", "-o", "report.json", "-f", "json"]);

    // The original exits 1 on this collection (assertion failures present).
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);

    let report = out.report.expect("JSON report was written");
    let summary = &report["summary"];
    // All 9 fixture requests run, including the one with JS.
    assert_eq!(summary["totalRequests"], 9);
    assert_eq!(summary["totalAssertions"], 22);
    // The scripted request's test() runs and passes.
    assert_eq!(summary["totalTests"], 1);
    assert_eq!(summary["passedTests"], 1);
    // 3 failed assertions, exactly as the original: the `query {}`
    // block param is silently dropped by the original v1.16.0 (it
    // parses and interpolates it but never applies it to the URL),
    // and bru-rs now reproduces that bug by design (SPEC §9.1), so
    // `res.body.query.extra` fails here just as it does there.
    assert_eq!(summary["failedAssertions"], 3);

    let failed = failed_asserts_by_file(&report);
    let expected: HashMap<&str, usize> = [
        ("01-get-echo.bru", 1), // res.body.query.extra: query {} not sent, as in the original
        ("02-post-json.bru", 0),
        ("03-post-form.bru", 1), // form.count: '3' (string) vs 3, same as original
        ("05-bearer.bru", 0),
        ("06-basic.bru", 0),
        ("07-assert-fail.bru", 1), // res.status eq 201, fails in both
        ("08-chain-source.bru", 0),
        ("09-chain-consumer.bru", 0), // vars:post-response chaining works
        ("10-with-script.bru", 0),   // JS pre-request + tests execute
    ]
    .into_iter()
    .collect();
    assert_eq!(failed.len(), expected.len());
    for (file, count) in expected {
        assert_eq!(failed.get(file), Some(&count), "failed asserts for {file}");
    }
    // The JS request's test() result is in the report's testResults.
    let scripted = report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["test"]["filename"] == "10-with-script.bru")
        .expect("scripted request in results");
    assert_eq!(scripted["testResults"][0]["description"], "status is 200");
    assert_eq!(scripted["testResults"][0]["status"], "pass");
}

#[test]
fn form_urlencoded_body_is_sent() {
    // Guards the parser fix: body:form-urlencoded is a dictionary block,
    // not a text block (docs/SPEC.md §9.4).
    ensure_server();
    let dir = stage_collection("form", &[]);
    let out = run_bru(&dir, &["run", "03-post-form.bru", "--env", "local", "-o", "report.json", "-f", "json"]);
    let report = out.report.expect("JSON report was written");
    let failed = failed_asserts_by_file(&report);
    // Only form.count fails (string vs number); form.field must pass,
    // which requires the body to actually be sent and echoed back.
    assert_eq!(failed.get("03-post-form.bru"), Some(&1));
    let data = &report["results"][0]["response"]["data"];
    assert_eq!(data["form"]["field"], "value-world");
}

#[test]
fn params_blocks_are_rejected_like_the_original() {
    // The published CLI 1.16.0 cannot parse `params:path` /
    // `params:query` blocks (its bundled @usebruno/lang 0.12.0 grammar
    // cannot reach the `params` rule). Measured against the oracle:
    // the request never executes, it is reported failed with the
    // message below, the summary counts it as a failed request, and
    // the run exits 1. bru-rs reproduces this by design (SPEC §9.1).
    // (In recursive folder runs the oracle additionally dies on an
    // unhandled promise rejection — a timing race, not reproduced;
    // see SPEC §9.1.)
    ensure_server();
    for file in [
        "04-path-param.bru",
        "05-path-param.bru",
        "06-empty-path-param.bru",
        "07-query-param-block.bru",
    ] {
        let dir = stage_collection("paramsreject", &[file]);
        let out = run_bru(
            &dir,
            &["run", file, "--env", "local", "-o", "report.json", "-f", "json"],
        );
        assert_eq!(out.status, Some(1), "{file} stdout:\n{}", out.stdout);
        let stem = file.trim_end_matches(".bru");
        assert!(
            out.stdout.contains(&format!(
                "{stem} (Cannot read properties of undefined (reading 'headers'))"
            )),
            "{file} stdout:\n{}",
            out.stdout
        );
        assert!(
            out.stdout.contains("Requests:    0 passed, 1 failed, 1 total"),
            "{file} stdout:\n{}",
            out.stdout
        );
        let report = out.report.expect("JSON report was written");
        let summary = &report["summary"];
        assert_eq!(summary["totalRequests"], 1, "{file}");
        assert_eq!(summary["passedRequests"], 0, "{file}");
        assert_eq!(summary["failedRequests"], 1, "{file}");
        let result = &report["results"][0];
        assert_eq!(
            result["error"],
            "Cannot read properties of undefined (reading 'headers')",
            "{file}"
        );
    }
}

#[test]
fn all_passing_run_exits_zero() {
    ensure_server();
    let dir = stage_collection("pass", &[]);
    let out = run_bru(&dir, &["run", "02-post-json.bru", "--env", "local"]);
    assert_eq!(out.status, Some(0), "stdout:\n{}", out.stdout);
    // The console summary is the published CLI 1.16.0's three lines.
    assert!(
        out.stdout.contains("Requests:    1 passed, 1 total"),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Assertions:  4 passed, 4 total"),
        "stdout:\n{}",
        out.stdout
    );
}

#[test]
fn transport_collection_end_to_end() {
    // Cookies, GraphQL (http + meta type), file body, multipart file
    // parts and redirect settings against the echo server. Expected
    // outcomes were cross-checked with the original CLI (see
    // docs/SPEC.md transport notes): GraphQL matches @usebruno/cli
    // v1.16.0 exactly; cookie behavior follows the ref-bruno sources
    // (the npm-published 1.16.0 predates the cookie implementation).
    ensure_server();
    let dir = stage_transport_collection("transport");
    let out = run_bru(&dir, &["run", "--env", "local", "-o", "report.json", "-f", "json"]);
    // 28-redirect-limit errors by design (maxRedirects: 2 < 3 hops).
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 9);
    let by_file: HashMap<&str, &serde_json::Value> = results
        .iter()
        .map(|r| (r["test"]["filename"].as_str().unwrap(), r))
        .collect();
    for file in [
        "20-cookie-set.bru",
        "21-cookie-echo.bru",
        "22-graphql.bru",
        "23-graphql-meta.bru",
        "24-file-body.bru",
        "25-multipart.bru",
        "26-redirect-follow.bru",
        "27-redirect-off.bru",
    ] {
        assert_eq!(by_file[file]["status"], "pass", "{file} must pass");
    }
    // maxRedirects exceeded -> request error, as in the original
    assert_eq!(by_file["28-redirect-limit.bru"]["status"], "error");
    assert!(by_file["28-redirect-limit.bru"]["error"]
        .as_str()
        .map(|e| e.contains("redirect"))
        .unwrap_or(false));
    // Cookie round trip: both Set-Cookie values from request 20 are sent
    // back, in jar order, on request 21.
    assert_eq!(
        by_file["21-cookie-echo.bru"]["response"]["data"]["headers"]["cookie"],
        "session=abc123; pref=dark"
    );
    // GraphQL meta-type request without a vars block sends variables: {}
    assert_eq!(
        by_file["23-graphql-meta.bru"]["request"]["data"]["variables"],
        serde_json::json!({})
    );
    // All 24 fixture assertions pass (the redirect-limit request has none).
    assert_eq!(report["summary"]["failedAssertions"], 0);
    assert_eq!(report["summary"]["totalAssertions"], 24);
}

#[test]
fn disable_cookies_flag_stops_cookie_round_trip() {
    ensure_server();
    let dir = stage_transport_collection("nocookies");
    let out = run_bru(
        &dir,
        &[
            "run",
            "20-cookie-set.bru",
            "21-cookie-echo.bru",
            "--env",
            "local",
            "--disable-cookies",
            "-o",
            "report.json",
            "-f",
            "json",
        ],
    );
    // The cookie assertions in 21 now fail because no Cookie header is sent.
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    let echo = &report["results"][1];
    assert_eq!(echo["test"]["filename"], "21-cookie-echo.bru");
    assert!(echo["response"]["data"]["headers"].get("cookie").is_none());
}

#[test]
fn env_proxy_and_noproxy_flag() {
    ensure_server();
    ensure_proxy_server();
    let dir = stage_collection("proxy", &[]);
    let proxy_url = format!("http://127.0.0.1:{PROXY_PORT}");
    // HTTP_PROXY routes the request through the proxy (it adds X-Proxied).
    let out = run_bru_env(
        &dir,
        &["run", "01-get-echo.bru", "--env", "local", "-o", "report.json", "-f", "json"],
        &[("HTTP_PROXY", &proxy_url), ("no_proxy", "")],
    );
    // Exit 1: 01-get-echo's `res.body.query.extra` assertion fails
    // because `query {}` params are not sent (original bug, §9.1);
    // the proxy assertions below are what this test is about.
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    assert_eq!(report["results"][0]["response"]["data"]["headers"]["x-proxied"], "yes");
    // --noproxy disables the env proxy.
    let out = run_bru_env(
        &dir,
        &["run", "01-get-echo.bru", "--env", "local", "--noproxy", "-o", "report.json", "-f", "json"],
        &[("HTTP_PROXY", &proxy_url), ("no_proxy", "")],
    );
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    assert!(report["results"][0]["response"]["data"]["headers"].get("x-proxied").is_none());
}

#[test]
fn collection_proxy_and_bypass() {
    ensure_server();
    ensure_proxy_server();
    let dir = stage_collection("collproxy", &[]);
    let write_bruno_json = |bypass: &str| {
        let cfg = serde_json::json!({
            "name": "bru-rs-fixture", "type": "collection", "version": "1",
            "proxy": {
                "enabled": true, "protocol": "http", "hostname": "127.0.0.1",
                "port": PROXY_PORT, "auth": {"enabled": false}, "bypassProxy": bypass
            }
        });
        fs::write(dir.join("bruno.json"), cfg.to_string()).unwrap();
    };
    write_bruno_json("");
    let out = run_bru(&dir, &["run", "01-get-echo.bru", "--env", "local", "-o", "report.json", "-f", "json"]);
    // Exit 1 for the same `query {}` reason as in env_proxy_and_noproxy_flag.
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    assert_eq!(report["results"][0]["response"]["data"]["headers"]["x-proxied"], "yes");
    // bypassProxy matching the target host skips the proxy.
    write_bruno_json("127.0.0.1");
    let out = run_bru(&dir, &["run", "01-get-echo.bru", "--env", "local", "-o", "report.json", "-f", "json"]);
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    assert!(report["results"][0]["response"]["data"]["headers"].get("x-proxied").is_none());
}

#[test]
fn http2_forced_uses_prior_knowledge() {
    // Forced HTTP/2 against an HTTP/1.1-only server must fail (h2c prior
    // knowledge), while the default http1 mode succeeds on the same URL.
    ensure_server();
    let dir = stage_transport_collection("http2");
    let out = run_bru(
        &dir,
        &["run", "20-cookie-set.bru", "--env", "local", "--http2", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    assert_eq!(report["results"][0]["status"], "error");
    let out = run_bru(
        &dir,
        &["run", "20-cookie-set.bru", "--env", "local", "--http-version", "auto", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(out.status, Some(0), "stdout:\n{}", out.stdout);
}

/// Generate a CA + server/client certs (v3, SAN 127.0.0.1) with openssl
/// and stage an mTLS collection. Returns (collection dir, ca path).
fn stage_mtls_collection(tag: &str, with_client_cert: bool) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("bru-rs-it-{}-{tag}", std::process::id()));
    if base.exists() {
        fs::remove_dir_all(&base).unwrap();
    }
    let certs = base.join("certs");
    fs::create_dir_all(&certs).unwrap();
    let run = |args: &[&str]| {
        let st = Command::new("openssl")
            .args(args)
            .current_dir(&certs)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("openssl required for the mTLS test");
        assert!(st.success(), "openssl {args:?} failed");
    };
    run(&["req", "-x509", "-newkey", "rsa:2048", "-keyout", "ca.key", "-out", "ca.crt",
           "-days", "2", "-nodes", "-subj", "/CN=bru-rs-test-ca",
           "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign"]);
    run(&["req", "-newkey", "rsa:2048", "-keyout", "server.key", "-out", "server.csr",
           "-nodes", "-subj", "/CN=localhost"]);
    fs::write(certs.join("server.cnf"),
        "subjectAltName=IP:127.0.0.1,DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n").unwrap();
    run(&["x509", "-req", "-in", "server.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
           "-CAcreateserial", "-out", "server.crt", "-days", "2", "-extfile", "server.cnf"]);
    run(&["req", "-newkey", "rsa:2048", "-keyout", "client.key", "-out", "client.csr",
           "-nodes", "-subj", "/CN=bru-rs-client"]);
    fs::write(certs.join("client.cnf"),
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n").unwrap();
    run(&["x509", "-req", "-in", "client.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
           "-CAcreateserial", "-out", "client.crt", "-days", "2", "-extfile", "client.cnf"]);

    let col = base.join("collection");
    fs::create_dir_all(col.join("environments")).unwrap();
    fs::copy(certs.join("client.crt"), col.join("client.crt")).unwrap();
    fs::copy(certs.join("client.key"), col.join("client.key")).unwrap();
    let bruno_json = if with_client_cert {
        serde_json::json!({
            "name": "bru-rs-mtls-fixture", "type": "collection", "version": "1",
            "clientCertificates": {"certs": [{
                "domain": "127.0.0.1", "type": "cert",
                "certFilePath": "client.crt", "keyFilePath": "client.key"
            }]}
        })
    } else {
        serde_json::json!({"name": "bru-rs-mtls-fixture", "type": "collection", "version": "1"})
    };
    fs::write(col.join("bruno.json"), bruno_json.to_string()).unwrap();
    fs::write(
        col.join("environments/local.bru"),
        format!("vars {{\n  baseUrl: https://127.0.0.1:{TLS_PORT}\n}}\n"),
    )
    .unwrap();
    fs::write(
        col.join("01-mtls.bru"),
        "meta {\n  name: MTLS Echo\n  type: http\n  seq: 1\n}\n\nget {\n  url: {{baseUrl}}/echo\n  body: none\n  auth: none\n}\n\nassert {\n  res.status: eq 200\n  res.body.ok: eq true\n  res.body.clientVerified: eq true\n}\n",
    )
    .unwrap();
    (col, certs.join("ca.crt"))
}

#[test]
fn mtls_client_certificate_is_presented() {
    // Self-signed CA + a TLS server that requires a client certificate:
    // the run passes only when bruno.json's clientCertificates entry is
    // actually presented, and fails the handshake without it.
    let (col, ca) = stage_mtls_collection("mtls", true);
    let certs_dir = ca.parent().unwrap().to_path_buf();
    let mut tls_child = Command::new("python3")
        .arg(fixtures_dir().join("tls_server.py"))
        .arg(TLS_PORT.to_string())
        .arg(&certs_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn tls server (python3 required)");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", TLS_PORT)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let ca_str = ca.to_string_lossy().to_string();
    let out = run_bru(&col, &["run", "--env", "local", "--cacert", &ca_str]);
    assert_eq!(out.status, Some(0), "stdout:\n{}\nstderr:\n{}", out.stdout, out.stderr);

    // Same server, collection without clientCertificates: handshake fails.
    let (col2, _) = stage_mtls_collection("mtls-nocert", false);
    let out = run_bru(&col2, &["run", "--env", "local", "--cacert", &ca_str, "-o", "report.json", "-f", "json"]);
    assert_eq!(out.status, Some(1), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    assert_eq!(report["results"][0]["status"], "error");
    let _ = tls_child.kill();
}

#[test]
fn not_in_collection_exits_4() {
    let dir = std::env::temp_dir().join(format!("bru-rs-it-{}-empty", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bru"))
        .args(["run"])
        .current_dir(&dir)
        .output()
        .expect("failed to run bru binary");
    assert_eq!(out.status.code(), Some(4));
    let mut stderr = String::new();
    let _ = out.stderr.as_slice().read_to_string(&mut stderr);
}

/// Stage the final-integration fixture collection (scripts, auth,
/// secret vars, decomment, runner control flow). The path-param
/// fixtures that used to live here moved to `divergence/`: files with
/// `params:path` / `params:query` blocks are now rejected, matching
/// the published CLI 1.16.0 (SPEC §9.1).
fn stage_final_collection(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bru-rs-it-{}-{tag}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    copy_dir(&fixtures_dir().join("final-collection"), &dir);
    dir
}

fn oauth_token_hits() -> i64 {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", PORT)).unwrap();
    write!(stream, "GET /oauth/hits HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
    serde_json::from_str::<serde_json::Value>(body).unwrap()["hits"]
        .as_i64()
        .unwrap()
}

#[test]
fn final_collection_scripts_auth_and_runner_control() {
    ensure_server();
    let hits_before = oauth_token_hits();
    let dir = stage_final_collection("final");
    let out = run_bru(
        &dir,
        &["run", "--env", "local", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    let report = out.report.expect("JSON report was written");
    let results = report["results"].as_array().unwrap();
    let names: Vec<&str> = results
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    // setNextRequest jumps from Next Source (seq 3) to Next Target
    // (seq 5): "Skipped By Next" never appears. stopExecution at
    // Stop Source leaves "Never Runs" as a skipped result.
    assert!(
        !names.contains(&"Skipped By Next"),
        "names: {names:?}"
    );
    let pos = |n: &str| names.iter().position(|x| *x == n).unwrap();
    assert!(pos("Next Target") == pos("Next Source") + 1, "names: {names:?}");
    let never = &results[pos("Never Runs")];
    assert_eq!(never["status"], "skipped");
    assert_eq!(never["skipReason"], "stopExecution");

    // No failed assertions anywhere in this collection.
    let failed = failed_asserts_by_file(&report);
    for (file, count) in &failed {
        assert_eq!(count, &0, "failed asserts in {file}");
    }

    // Scripted request: 2 tests + 1 post-response test, all passing.
    // The JSON summary is the @usebruno/cli 1.16.0 shape: exactly the
    // 9 fields of the CLI's reporters/json.js, with pre-request,
    // tests and post-response test results all counted as tests.
    let summary = &report["summary"];
    assert_eq!(summary.as_object().unwrap().len(), 9, "summary: {summary}");
    assert_eq!(summary["totalTests"], 3);
    assert_eq!(summary["passedTests"], 3);
    assert_eq!(summary["failedTests"], 0);

    // OAuth2 token was fetched once and reused for both requests.
    assert_eq!(oauth_token_hits() - hits_before, 1);
}

#[test]
fn default_environment_fallback_and_secret_vars() {
    ensure_server();
    let dir = stage_final_collection("defaultenv");
    // No --env / --env-file: bruno.json presets.defaultEnvironment
    // must load environments/local.bru (baseUrl + vars:secret).
    let out = run_bru(
        &dir,
        &["run", "11-secret.bru", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("Using default environment: local"),
        "stdout:\n{}",
        out.stdout
    );
    let report = out.report.expect("JSON report was written");
    let failed = failed_asserts_by_file(&report);
    assert_eq!(failed.get("11-secret.bru"), Some(&0));
}

#[test]
fn secret_vars_interpolate_as_null_at_all_sites() {
    // The published CLI 1.16.0 resolves env-file secret variables to
    // JS null, which its interpolation renders as the literal string
    // "null" at every site — measured against the oracle on this
    // exact fixture: URL path `/echo/nullx`, query `q=null`, header
    // `X-Secret: null`, JSON body `{"v": "null"}` (and the bearer
    // token on the wire). bru-rs reproduces this by design
    // (SPEC §9.1); the ref source tree's '' was not followed.
    ensure_server();
    let dir = stage_final_collection("secretsites");
    let out = run_bru(
        &dir,
        &["run", "18-secret-sites.bru", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    let report = out.report.expect("JSON report was written");
    let failed = failed_asserts_by_file(&report);
    assert_eq!(failed.get("18-secret-sites.bru"), Some(&0));
    // The remaining sites are checked on the wire values in the
    // report (the assert DSL's bare `null` is JS null, not the string
    // "null", so .bru asserts cannot express them — the oracle shows
    // the same assert outcomes on this fixture for the same reason).
    let result = &report["results"][0];
    assert_eq!(result["request"]["url"], "http://127.0.0.1:18741/echo/nullx?q=null");
    assert_eq!(result["request"]["headers"]["X-Secret"], "null");
    let data = &result["response"]["data"];
    assert_eq!(data["query"]["q"], "null");
    assert_eq!(data["headers"]["x-secret"], "null");
    assert_eq!(data["body"]["v"], "null");
}

#[test]
fn junit_report_includes_js_test_cases() {
    ensure_server();
    let dir = stage_final_collection("junit");
    let out = run_bru(
        &dir,
        &[
            "run",
            "01-scripted.bru",
            "--env",
            "local",
            "--reporter-junit",
            "report.xml",
        ],
    );
    assert_eq!(out.status, Some(0), "stdout:\n{}", out.stdout);
    let xml = fs::read_to_string(dir.join("report.xml")).expect("junit report written");
    assert!(xml.contains("status is 200"), "xml:\n{xml}");
    assert!(
        xml.contains("runtime var was set by pre-request"),
        "xml:\n{xml}"
    );
    assert!(xml.contains("post script sees status"), "xml:\n{xml}");
    // 4 assertions + 2 tests + 1 post-response test = 7 tests in the suite
    assert!(xml.contains("tests=\"7\""), "xml:\n{xml}");
}

#[test]
fn import_openapi_and_docs_generate() {
    // `bru import` with no type: the original's validation error.
    let dir = stage_final_collection("importdocs");
    let out = Command::new(env!("CARGO_BIN_EXE_bru"))
        .args(["import"])
        .current_dir(&dir)
        .output()
        .expect("failed to run bru binary");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("Import type must be one of: openapi, wsdl, postman"),
        "stderr:\n{stderr}"
    );

    // OpenAPI import (bru format) produces a runnable collection.
    let spec = dir.join("spec.json");
    fs::write(
        &spec,
        r#"{
  "openapi": "3.0.0",
  "info": {"title": "Imported API", "version": "1.0.0"},
  "servers": [{"url": "https://example.com"}],
  "paths": {
    "/ping": {
      "get": {
        "summary": "Ping",
        "tags": ["Misc"],
        "responses": {"200": {"description": "OK"}}
      }
    }
  }
}"#,
    )
    .unwrap();
    let out_dir = dir.join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bru"))
        .args([
            "import",
            "openapi",
            "--source",
            spec.to_str().unwrap(),
            "--output",
            out_dir.to_str().unwrap(),
            "--collection-format",
            "bru",
        ])
        .current_dir(&dir)
        .output()
        .expect("failed to run bru binary");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let imported = out_dir.join("Imported API");
    assert!(imported.join("bruno.json").exists(), "bruno.json written");
    let req = imported.join("Misc").join("Ping.bru");
    let req_text = fs::read_to_string(&req).expect("request file written");
    assert!(req_text.contains("url: {{baseUrl}}/ping"), "request:\n{req_text}");
    assert!(
        imported.join("environments").join("Environment 1.bru").exists(),
        "environment written"
    );

    // `bru docs generate` in the fixture collection writes the
    // documentation HTML with the CDN renderer references.
    let out = Command::new(env!("CARGO_BIN_EXE_bru"))
        .args(["docs", "generate"])
        .current_dir(&dir)
        .output()
        .expect("failed to run bru binary");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let docs = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().unwrap().to_string_lossy().ends_with("-documentation.html"))
        .expect("documentation html written");
    let html = fs::read_to_string(&docs).unwrap();
    assert!(html.contains("https://cdn.usebruno.com/api-docs/api-docs.css"), "html head");
    assert!(html.contains("const collectionData = "), "embedded data");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn send_request_from_script() {
    ensure_server();
    let dir = std::env::temp_dir().join(format!("bru-rs-it-{}-sendreq", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(dir.join("environments")).unwrap();
    fs::write(
        dir.join("bruno.json"),
        r#"{"name":"sendreq","version":"1","type":"collection"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("environments/local.bru"),
        "vars {\n  baseUrl: http://127.0.0.1:18741\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("01-send.bru"),
        r#"meta {
  name: Send Request
  type: http
  seq: 1
}

get {
  url: {{baseUrl}}/echo
  body: none
  auth: none
}

tests {
  const res = await bru.sendRequest(bru.getEnvVar("baseUrl") + "/echo?via=sendRequest");
  test("sendRequest returns the response", function() {
    expect(res.status).to.equal(200);
    expect(res.data.query.via).to.equal("sendRequest");
  });
  bru.sendRequest(bru.getEnvVar("baseUrl") + "/status/404", function(err, res2) {
    test("sendRequest callback receives the error", function() {
      expect(err.status).to.equal(404);
      expect(res2).to.equal(null);
    });
  });
}
"#,
    )
    .unwrap();
    let out = run_bru(&dir, &["run", "--env", "local", "-o", "report.json", "-f", "json"]);
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    let report = out.report.expect("JSON report was written");
    assert_eq!(report["summary"]["totalTests"], 2);
    assert_eq!(report["summary"]["passedTests"], 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn global_environment_from_workspace() {
    ensure_server();
    let ws = std::env::temp_dir().join(format!("bru-rs-it-{}-ws", std::process::id()));
    if ws.exists() {
        fs::remove_dir_all(&ws).unwrap();
    }
    let col = ws.join("col");
    fs::create_dir_all(col.join("environments")).unwrap();
    fs::create_dir_all(ws.join("environments")).unwrap();
    fs::write(ws.join("workspace.yml"), "name: Test Workspace\n").unwrap();
    fs::write(
        ws.join("environments/global1.yml"),
        "name: global1\nvariables:\n  - name: gval\n    value: from-global-env\n    enabled: true\n    type: text\n",
    )
    .unwrap();
    fs::write(
        col.join("bruno.json"),
        r#"{"name":"wscol","version":"1","type":"collection"}"#,
    )
    .unwrap();
    fs::write(
        col.join("environments/local.bru"),
        "vars {\n  baseUrl: http://127.0.0.1:18741\n}\n",
    )
    .unwrap();
    fs::write(
        col.join("01-global.bru"),
        r#"meta {
  name: Global Env
  type: http
  seq: 1
}

get {
  url: {{baseUrl}}/echo?g={{gval}}
  body: none
  auth: none
}

assert {
  res.body.query.g: eq from-global-env
}
"#,
    )
    .unwrap();
    let out = run_bru(
        &col,
        &["run", "--env", "local", "--global-env", "global1", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );

    // --global-env outside any workspace: exit code 12.
    let plain = std::env::temp_dir().join(format!("bru-rs-it-{}-nows", std::process::id()));
    if plain.exists() {
        fs::remove_dir_all(&plain).unwrap();
    }
    fs::create_dir_all(plain.join("environments")).unwrap();
    fs::write(
        plain.join("bruno.json"),
        r#"{"name":"plain","version":"1","type":"collection"}"#,
    )
    .unwrap();
    fs::write(
        plain.join("environments/local.bru"),
        "vars {\n  baseUrl: http://127.0.0.1:18741\n}\n",
    )
    .unwrap();
    fs::write(
        plain.join("01-a.bru"),
        "meta {\n  name: A\n  type: http\n  seq: 1\n}\n\nget {\n  url: {{baseUrl}}/echo\n  body: none\n  auth: none\n}\n",
    )
    .unwrap();
    let out = run_bru(&plain, &["run", "--env", "local", "--global-env", "global1"]);
    assert_eq!(out.status, Some(12), "stdout:\n{}\nstderr:\n{}", out.stdout, out.stderr);
    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&plain);
}

#[test]
fn digest_and_awsv4_auth_round_trip() {
    ensure_server();
    let dir = std::env::temp_dir().join(format!("bru-rs-it-{}-auth", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    copy_dir(&fixtures_dir().join("auth-collection"), &dir);
    let out = run_bru(
        &dir,
        &["run", "--env", "local", "-o", "report.json", "-f", "json"],
    );
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    let report = out.report.expect("JSON report was written");
    let failed = failed_asserts_by_file(&report);
    for (file, count) in &failed {
        assert_eq!(count, &0, "failed asserts in {file}");
    }
    // The AWSv4 request reached the echo server with a SigV4
    // Authorization header in the documented shape.
    let results = report["results"].as_array().unwrap();
    let aws = results
        .iter()
        .find(|r| r["name"] == "AWSv4 Signed Echo")
        .expect("awsv4 result present");
    let auth = aws["response"]["data"]["headers"]["authorization"]
        .as_str()
        .expect("authorization header echoed");
    assert!(
        auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/\
             "
        ) || auth.contains("Credential=AKIDEXAMPLE/"),
        "authorization: {auth}"
    );
    assert!(auth.contains("/us-east-1/execute-api/aws4_request"), "authorization: {auth}");
    assert!(auth.contains("SignedHeaders="), "authorization: {auth}");
    assert!(auth.contains("x-amz-security-token"), "authorization: {auth}");
    assert!(auth.contains("Signature="), "authorization: {auth}");

    // HTML reporter: single self-contained file carrying the summary
    // and the request list.
    let out = run_bru(&dir, &["run", "--env", "local", "--reporter-html", "report.html"]);
    assert_eq!(
        out.status,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("Wrote html results to report.html"),
        "stdout:\n{}",
        out.stdout
    );
    let html = fs::read_to_string(dir.join("report.html")).expect("html report written");
    // The HTML reporter is the CLI 1.16.0 construction: the bundled
    // Vue/naive-ui template with the results JSON injected in place
    // of the __RESULTS_JSON__ placeholder.
    assert!(html.contains("Bruno run dashboard"), "html missing template");
    assert!(!html.contains("__RESULTS_JSON__"), "placeholder not replaced");
    assert!(html.contains("Digest Round Trip"), "html missing digest request");
    assert!(html.contains("AWSv4 Signed Echo"), "html missing awsv4 request");
    assert!(html.contains("\"totalRequests\""), "html missing summary json");
    let _ = fs::remove_dir_all(&dir);
}
