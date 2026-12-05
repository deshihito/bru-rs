//! Run summary, console summary table, JSON and JUnit reporters.
//!
//! Source: ref-bruno/packages/bruno-common/src/runner/runner-summary.ts,
//! ref-bruno/packages/bruno-cli/src/commands/run.js (printRunSummary),
//! ref-bruno/packages/bruno-cli/src/reporters/junit.js.

use crate::color;
use crate::runner::RunResult;
use serde_json::{json, Map, Value};

#[derive(Debug, Default, Clone)]
pub struct Summary {
    pub total_requests: i64,
    pub passed_requests: i64,
    pub failed_requests: i64,
    pub error_requests: i64,
    pub skipped_requests: i64,
    pub skipped_by_bail: i64,
    pub total_assertions: i64,
    pub passed_assertions: i64,
    pub failed_assertions: i64,
    pub total_tests: i64,
    pub passed_tests: i64,
    pub failed_tests: i64,
    pub total_pre_request_tests: i64,
    pub passed_pre_request_tests: i64,
    pub failed_pre_request_tests: i64,
    pub total_post_response_tests: i64,
    pub passed_post_response_tests: i64,
    pub failed_post_response_tests: i64,
}

impl Summary {
    pub fn has_failures(&self) -> bool {
        self.failed_requests > 0
            || self.failed_assertions > 0
            || self.failed_tests > 0
            || self.failed_pre_request_tests > 0
            || self.failed_post_response_tests > 0
            || self.error_requests > 0
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("totalRequests".into(), json!(self.total_requests));
        m.insert("passedRequests".into(), json!(self.passed_requests));
        m.insert("failedRequests".into(), json!(self.failed_requests));
        m.insert("errorRequests".into(), json!(self.error_requests));
        m.insert("skippedRequests".into(), json!(self.skipped_requests));
        m.insert("skippedByBail".into(), json!(self.skipped_by_bail));
        m.insert("totalAssertions".into(), json!(self.total_assertions));
        m.insert("passedAssertions".into(), json!(self.passed_assertions));
        m.insert("failedAssertions".into(), json!(self.failed_assertions));
        m.insert("totalTests".into(), json!(self.total_tests));
        m.insert("passedTests".into(), json!(self.passed_tests));
        m.insert("failedTests".into(), json!(self.failed_tests));
        m.insert("totalPreRequestTests".into(), json!(self.total_pre_request_tests));
        m.insert("passedPreRequestTests".into(), json!(self.passed_pre_request_tests));
        m.insert("failedPreRequestTests".into(), json!(self.failed_pre_request_tests));
        m.insert("totalPostResponseTests".into(), json!(self.total_post_response_tests));
        m.insert("passedPostResponseTests".into(), json!(self.passed_post_response_tests));
        m.insert("failedPostResponseTests".into(), json!(self.failed_post_response_tests));
        Value::Object(m)
    }
}

/// getRunnerSummary from bruno-common.
pub fn compute_summary(results: &[RunResult]) -> Summary {
    let mut s = Summary::default();
    for r in results {
        s.total_requests += 1;
        s.total_assertions += r.assertion_results.len() as i64;
        if r.status == "skipped" {
            s.skipped_requests += 1;
            if r.skip_reason.as_deref() == Some("bail") {
                s.skipped_by_bail += 1;
            }
            continue;
        }
        let mut any_failed = false;
        for a in &r.assertion_results {
            if a.status == "pass" {
                s.passed_assertions += 1;
            } else {
                any_failed = true;
                s.failed_assertions += 1;
            }
        }
        for t in &r.test_results {
            s.total_tests += 1;
            if t.status == "pass" {
                s.passed_tests += 1;
            } else {
                any_failed = true;
                s.failed_tests += 1;
            }
        }
        for t in &r.pre_request_test_results {
            s.total_pre_request_tests += 1;
            if t.status == "pass" {
                s.passed_pre_request_tests += 1;
            } else {
                any_failed = true;
                s.failed_pre_request_tests += 1;
            }
        }
        for t in &r.post_response_test_results {
            s.total_post_response_tests += 1;
            if t.status == "pass" {
                s.passed_post_response_tests += 1;
            } else {
                any_failed = true;
                s.failed_post_response_tests += 1;
            }
        }
        if !any_failed && r.status != "error" {
            s.passed_requests += 1;
        } else if any_failed {
            s.failed_requests += 1;
        } else {
            s.error_requests += 1;
        }
    }
    s
}

/// formatRequestsCellFromSummary in run.js: each part is colored
/// (green Passed, red Failed, magenta Skipped, orange Skipped (Bail)).
fn requests_cell(s: &Summary) -> String {
    let total = s.total_requests;
    let passed = s.passed_requests;
    let failed_or_errored = s.failed_requests + s.error_requests;
    let skipped_by_bail = s.skipped_by_bail;
    let skipped_by_user = (s.skipped_requests - skipped_by_bail).max(0);
    let mut parts: Vec<String> = Vec::new();
    if passed > 0 {
        parts.push(color::green(&format!("{passed} Passed")));
    }
    if failed_or_errored > 0 {
        parts.push(color::red(&format!("{failed_or_errored} Failed")));
    }
    if skipped_by_user > 0 {
        parts.push(color::magenta(&format!("{skipped_by_user} Skipped")));
    }
    if skipped_by_bail > 0 {
        parts.push(color::orange(&format!("{skipped_by_bail} Skipped (Bail)")));
    }
    if parts.is_empty() {
        format!("{total}")
    } else {
        format!("{total} ({})", parts.join(", "))
    }
}

fn display_width(s: &str) -> usize {
    color::visible_width(s)
}

/// Print the summary table (cli-table3 default layout, no colors).
/// Returns the summary. Mirrors printRunSummary in run.js.
pub fn print_run_summary(results: &[RunResult], unsupported_count: usize) -> Summary {
    let summary = compute_summary(results);
    if results.is_empty() {
        if unsupported_count > 0 {
            println!("\n{}\n", color::yellow("WebSocket and gRPC requests are not supported in CLI"));
        } else {
            println!("\n{}\n", color::yellow("No requests found"));
        }
        return summary;
    }

    // printRunSummary in the published CLI 1.16.0's run.js: three
    // bold lines, labels right-padded to 12 columns, the passed count
    // green, the failed count (only when > 0) red. The counts are
    // the CLI's own (see oracle_summary_json).
    let o = oracle_summary_json(results);
    let get = |k: &str| o.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let line = |label: &str, passed: i64, failed: i64, total: i64| -> String {
        let mut s = format!("{label:<12} {}", color::green(&format!("{passed} passed")));
        if failed > 0 {
            s.push_str(&format!(", {}", color::red(&format!("{failed} failed"))));
        }
        s.push_str(&format!(", {total} total"));
        color::bold(&s)
    };
    println!(
        "\n{}",
        line(
            "Requests:",
            get("passedRequests"),
            get("failedRequests"),
            get("totalRequests")
        )
    );
    println!(
        "{}",
        line("Tests:", get("passedTests"), get("failedTests"), get("totalTests"))
    );
    println!(
        "{}",
        line(
            "Assertions:",
            get("passedAssertions"),
            get("failedAssertions"),
            get("totalAssertions")
        )
    );

    if unsupported_count > 0 {
        let noun = if unsupported_count == 1 { "request" } else { "requests" };
        println!(
            "{}",
            color::yellow(&format!(
                "Ignored {} {}. WebSocket and gRPC requests are not supported in CLI\n",
                unsupported_count, noun
            ))
        );
    }
    summary
}

/// The summary object the published @usebruno/cli 1.16.0 writes into
/// its JSON report (printRunSummary in its run.js): exactly 9 fields,
/// in this order, with the CLI's own counting rules — a request counts
/// as failed only when it has no assertions and no tests and carries
/// an error; a request whose assertions/tests failed still counts as
/// passed (the CLI computes `anyFailed` but never uses it — the exit
/// code is driven by failedAssertions/failedTests/failedRequests).
/// bru-rs's three test buckets (pre-request / tests / post-response)
/// are folded into the single totalTests bucket, since the CLI's
/// result shape has only `testResults`. Skipped results (a bru-rs /
/// newer-source concept the 1.16.0 CLI does not produce) count toward
/// totalRequests only.
pub fn oracle_summary_json(results: &[RunResult]) -> Value {
    let mut total_requests = 0i64;
    let mut passed_requests = 0i64;
    let mut failed_requests = 0i64;
    let mut total_assertions = 0i64;
    let mut passed_assertions = 0i64;
    let mut failed_assertions = 0i64;
    let mut total_tests = 0i64;
    let mut passed_tests = 0i64;
    let mut failed_tests = 0i64;
    for r in results {
        total_requests += 1;
        total_assertions += r.assertion_results.len() as i64;
        for a in &r.assertion_results {
            if a.status == "pass" {
                passed_assertions += 1;
            } else {
                failed_assertions += 1;
            }
        }
        let tests = r
            .pre_request_test_results
            .iter()
            .chain(r.test_results.iter())
            .chain(r.post_response_test_results.iter());
        let mut n_tests = 0i64;
        for t in tests {
            n_tests += 1;
            total_tests += 1;
            if t.status == "pass" {
                passed_tests += 1;
            } else {
                failed_tests += 1;
            }
        }
        if r.status == "skipped" {
            continue;
        }
        let has_any = !r.assertion_results.is_empty() || n_tests > 0;
        if !has_any && r.error.is_some() {
            failed_requests += 1;
        } else {
            passed_requests += 1;
        }
    }
    let mut m = Map::new();
    m.insert("totalRequests".into(), json!(total_requests));
    m.insert("passedRequests".into(), json!(passed_requests));
    m.insert("failedRequests".into(), json!(failed_requests));
    m.insert("totalAssertions".into(), json!(total_assertions));
    m.insert("passedAssertions".into(), json!(passed_assertions));
    m.insert("failedAssertions".into(), json!(failed_assertions));
    m.insert("totalTests".into(), json!(total_tests));
    m.insert("passedTests".into(), json!(passed_tests));
    m.insert("failedTests".into(), json!(failed_tests));
    Value::Object(m)
}

pub fn make_json_report(results: &[RunResult]) -> String {
    let mut obj = Map::new();
    obj.insert("summary".into(), oracle_summary_json(results));
    obj.insert(
        "results".into(),
        Value::Array(results.iter().map(|r| r.to_json()).collect()),
    );
    serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default()
}

/// The HTML template bundled with @usebruno/cli 1.16.0
/// (src/reporters/html-template.html in the CLI package, MIT
/// licensed, same as Bruno itself): a Vue 3 + naive-ui app loaded
/// from the unpkg CDN, with the run results injected as JSON.
const HTML_TEMPLATE: &str = include_str!("html_template.html");

/// HTML reporter — identical construction to the original CLI's
/// reporters/html.js: take the bundled template and replace the
/// `__RESULTS_JSON__` placeholder with the JSON report
/// (`{summary, results}` serialized with 2-space indent). The
/// original writes the file and prints nothing beyond the generic
/// "Wrote results to ..." line; so does bru-rs.
pub fn make_html_report(results: &[RunResult]) -> String {
    HTML_TEMPLATE.replace("__RESULTS_JSON__", &make_json_report(results))
}

fn xml_escape(s: &str) -> String {
    // xmlbuilder's attribute escaping: &, <, > and " (apostrophes are
    // left as-is in double-quoted attributes).
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// makeJUnitOutput from @usebruno/cli 1.16.0's reporters/junit.js,
/// rendered the way its xmlbuilder `end({pretty: true})` renders:
/// declaration `<?xml version="1.0"?>` (no encoding), 2-space indent
/// per level, empty elements self-closed, no trailing newline.
/// Attribute order is name/errors/failures/skipped/tests/timestamp/
/// hostname/time for testsuite and name/status/classname/time for
/// testcase; classname is the request URL and the suite name is the
/// suitename (file path minus extension), as in the CLI. bru-rs's
/// pre/post-request test results become testcases alongside the
/// tests (the CLI's single testResults bucket); skipped results —
/// which the 1.16.0 CLI does not produce — keep a `<skipped/>`
/// element so the information is not lost.
pub fn make_junit_report(results: &[RunResult]) -> String {
    let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\"?>\n");
    if results.is_empty() {
        out.push_str("<testsuites/>");
        return out;
    }
    out.push_str("<testsuites>\n");
    for r in results {
        let total_tests = (r.assertion_results.len()
            + r.test_results.len()
            + r.pre_request_test_results.len()
            + r.post_response_test_results.len()) as i64;
        let classname = r.req_url.clone().unwrap_or_default();
        let suitename = crate::runner::strip_extension(&r.test_filename);
        let case_time = if total_tests > 0 {
            r.run_duration / total_tests as f64
        } else {
            0.0
        };
        let mut failures = 0i64;
        let mut cases: Vec<String> = Vec::new();
        for a in &r.assertion_results {
            let mut case = format!(
                "    <testcase name=\"{}\" status=\"{}\" classname=\"{}\" time=\"{:.3}\"",
                xml_escape(&format!("{} {}", a.lhs_expr, a.rhs_expr)),
                a.status,
                xml_escape(&classname),
                case_time
            );
            if a.status == "fail" {
                failures += 1;
                case.push_str(&format!(
                    ">\n      <failure type=\"failure\" message=\"{}\"/>\n    </testcase>",
                    xml_escape(a.error.as_deref().unwrap_or(""))
                ));
            } else {
                case.push_str("/>");
            }
            cases.push(case);
        }
        for t in r
            .pre_request_test_results
            .iter()
            .chain(r.test_results.iter())
            .chain(r.post_response_test_results.iter())
        {
            let mut case = format!(
                "    <testcase name=\"{}\" status=\"{}\" classname=\"{}\" time=\"{:.3}\"",
                xml_escape(&t.description),
                t.status,
                xml_escape(&classname),
                case_time
            );
            if t.status == "fail" {
                failures += 1;
                case.push_str(&format!(
                    ">\n      <failure type=\"failure\" message=\"{}\"/>\n    </testcase>",
                    xml_escape(t.error.as_deref().unwrap_or(""))
                ));
            } else {
                case.push_str("/>");
            }
            cases.push(case);
        }
        let (errors, skipped_attr, tests_attr) = if r.skipped {
            (0, 1, total_tests)
        } else if r.error.is_some() {
            (1, 0, 1)
        } else {
            (0, 0, total_tests)
        };
        let suite_open = format!(
            "  <testsuite name=\"{}\" errors=\"{}\" failures=\"{}\" skipped=\"{}\" tests=\"{}\" timestamp=\"{}\" hostname=\"{}\" time=\"{:.3}\"",
            xml_escape(&suitename),
            errors,
            failures,
            skipped_attr,
            tests_attr,
            timestamp,
            xml_escape(&hostname),
            r.run_duration
        );
        if r.skipped {
            out.push_str(&suite_open);
            let msg = if r.skip_reason.as_deref() == Some("bail") {
                "Request skipped due to bail"
            } else {
                "Request Skipped"
            };
            out.push_str(&format!(">\n    <skipped message=\"{msg}\"/>\n  </testsuite>\n"));
        } else if let Some(err) = &r.error {
            out.push_str(&suite_open);
            out.push_str(&format!(
                ">\n    <testcase name=\"Test suite has no errors\" status=\"fail\" classname=\"{}\" time=\"{:.3}\">\n      <error type=\"error\" message=\"{}\"/>\n    </testcase>\n  </testsuite>\n",
                xml_escape(&classname),
                r.run_duration,
                xml_escape(err)
            ));
        } else if cases.is_empty() {
            out.push_str(&suite_open);
            out.push_str("/>\n");
        } else {
            out.push_str(&suite_open);
            out.push_str(">\n");
            for c in &cases {
                out.push_str(c);
                out.push_str("\n");
            }
            out.push_str("  </testsuite>\n");
        }
    }
    out.push_str("</testsuites>");
    out
}
