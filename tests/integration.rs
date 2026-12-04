//! Integration tests reproducing the manual comparison against the original
//! `@usebruno/cli` v1.16.0 (see docs/SPEC.md §9 for the comparison record).
//!
//! They run the built `bru` binary against a fixture collection served by a
//! local Python echo server (tests/fixtures/echo_server.py, port 18741).
//! The expected per-request assertion outcomes below are exactly what the
//! original CLI produced on the same fixtures, except for the documented
//! divergences (original bugs not reproduced, and the JS exclusion).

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

fn run_bru(cwd: &Path, args: &[&str]) -> RunOutput {
    let out = Command::new(env!("CARGO_BIN_EXE_bru"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to run bru binary");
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

    // The JS request is excluded from the run and reported explicitly.
    assert!(
        out.stderr.contains("JavaScript is not supported in v1"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(out.stderr.contains("With Script"), "stderr:\n{}", out.stderr);

    let report = out.report.expect("JSON report was written");
    let summary = &report["summary"];
    // 9 fixture requests minus the excluded JS one.
    assert_eq!(summary["totalRequests"], 8);
    assert_eq!(summary["totalAssertions"], 22);
    // Original: 3 failed assertions; bru-rs: 2. The difference is the
    // `query {}` block param, which the original v1.16.0 silently drops
    // (SPEC §9.1) but bru-rs applies.
    assert_eq!(summary["failedAssertions"], 2);

    let failed = failed_asserts_by_file(&report);
    let expected: HashMap<&str, usize> = [
        ("01-get-echo.bru", 0),
        ("02-post-json.bru", 0),
        ("03-post-form.bru", 1), // form.count: '3' (string) vs 3, same as original
        ("05-bearer.bru", 0),
        ("06-basic.bru", 0),
        ("07-assert-fail.bru", 1), // res.status eq 201, fails in both
        ("08-chain-source.bru", 0),
        ("09-chain-consumer.bru", 0), // vars:post-response chaining works
    ]
    .into_iter()
    .collect();
    assert_eq!(failed.len(), expected.len());
    for (file, count) in expected {
        assert_eq!(failed.get(file), Some(&count), "failed asserts for {file}");
    }
    assert!(
        !failed.contains_key("10-with-script.bru"),
        "JS request must not appear in the results"
    );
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
fn path_params_block_is_accepted() {
    // The original v1.16.0 cannot run this file at all (grammar bug,
    // SPEC §9.2); bru-rs runs it and substitutes the path param.
    ensure_server();
    let dir = stage_collection("pathparam", &["04-path-param.bru"]);
    let out = run_bru(&dir, &["run", "04-path-param.bru", "--env", "local", "-o", "report.json", "-f", "json"]);
    assert_eq!(out.status, Some(0), "stdout:\n{}", out.stdout);
    let report = out.report.expect("JSON report was written");
    let failed = failed_asserts_by_file(&report);
    assert_eq!(failed.get("04-path-param.bru"), Some(&0));
}

#[test]
fn all_passing_run_exits_zero() {
    ensure_server();
    let dir = stage_collection("pass", &[]);
    let out = run_bru(&dir, &["run", "02-post-json.bru", "--env", "local"]);
    assert_eq!(out.status, Some(0), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("✓ PASS"), "stdout:\n{}", out.stdout);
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
