//! Run summary, console summary table, JSON and JUnit reporters.
//!
//! Source: ref-bruno/packages/bruno-common/src/runner/runner-summary.ts,
//! ref-bruno/packages/bruno-cli/src/commands/run.js (printRunSummary),
//! ref-bruno/packages/bruno-cli/src/reporters/junit.js.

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

fn requests_cell(s: &Summary) -> String {
    let total = s.total_requests;
    let passed = s.passed_requests;
    let failed_or_errored = s.failed_requests + s.error_requests;
    let skipped_by_bail = s.skipped_by_bail;
    let skipped_by_user = (s.skipped_requests - skipped_by_bail).max(0);
    let mut parts: Vec<String> = Vec::new();
    if passed > 0 {
        parts.push(format!("{passed} Passed"));
    }
    if failed_or_errored > 0 {
        parts.push(format!("{failed_or_errored} Failed"));
    }
    if skipped_by_user > 0 {
        parts.push(format!("{skipped_by_user} Skipped"));
    }
    if skipped_by_bail > 0 {
        parts.push(format!("{skipped_by_bail} Skipped (Bail)"));
    }
    if parts.is_empty() {
        format!("{total}")
    } else {
        format!("{total} ({})", parts.join(", "))
    }
}

fn display_width(s: &str) -> usize {
    s.chars().count()
}

/// Print the summary table (cli-table3 default layout, no colors).
/// Returns the summary. Mirrors printRunSummary in run.js.
pub fn print_run_summary(results: &[RunResult], unsupported_count: usize) -> Summary {
    let summary = compute_summary(results);
    if results.is_empty() {
        if unsupported_count > 0 {
            println!("\nWebSocket and gRPC requests are not supported in CLI\n");
        } else {
            println!("\nNo requests found\n");
        }
        return summary;
    }

    let duration = (results.iter().map(|r| r.run_duration).sum::<f64>() * 1000.0).round() as i64;
    let total_tests = summary.total_tests + summary.total_pre_request_tests + summary.total_post_response_tests;
    let passed_tests =
        summary.passed_tests + summary.passed_pre_request_tests + summary.passed_post_response_tests;

    let status = if summary.has_failures() { "✗ FAIL" } else { "✓ PASS" };
    let rows: Vec<(&str, String)> = vec![
        ("Status", status.to_string()),
        ("Requests", requests_cell(&summary)),
        ("Tests", format!("{passed_tests}/{total_tests}")),
        (
            "Assertions",
            format!("{}/{}", summary.passed_assertions, summary.total_assertions),
        ),
        ("Duration (ms)", format!("{duration}")),
    ];

    let headers = ("Metric", "Result");
    let col0 = display_width(headers.0)
        .max(rows.iter().map(|r| display_width(r.0)).max().unwrap_or(0));
    let col1 = display_width(headers.1)
        .max(rows.iter().map(|r| display_width(&r.1)).max().unwrap_or(0));

    let border = |l: &str, m: &str, r: &str| {
        format!("{}{}{}{}{}{}", l, "─".repeat(col0 + 2), m, "─".repeat(col1 + 2), r, "")
    };
    let row = |a: &str, b: &str| {
        format!(
            "│ {:<w0$} │ {:<w1$} │",
            a,
            b,
            w0 = col0,
            w1 = col1
        )
    };

    println!("\n📊 Execution Summary");
    println!("{}", border("┌", "┬", "┐"));
    println!("{}", row(headers.0, headers.1));
    println!("{}", border("├", "┼", "┤"));
    for (i, (a, b)) in rows.iter().enumerate() {
        println!("{}", row(a, b));
        if i + 1 < rows.len() {
            println!("{}", border("├", "┼", "┤"));
        }
    }
    println!("{}", border("└", "┴", "┘"));

    if unsupported_count > 0 {
        let noun = if unsupported_count == 1 { "request" } else { "requests" };
        println!(
            "Ignored {} {}. WebSocket and gRPC requests are not supported in CLI\n",
            unsupported_count, noun
        );
    }
    summary
}

pub fn make_json_report(summary: &Summary, results: &[RunResult]) -> String {
    let mut obj = Map::new();
    obj.insert("summary".into(), summary.to_json());
    obj.insert(
        "results".into(),
        Value::Array(results.iter().map(|r| r.to_json()).collect()),
    );
    serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// HTML reporter — functionally equivalent to the original's
/// (bruno-cli/src/reporters/html.js -> @usebruno/common's
/// generateHtmlReport over reports/html/template.ts): a single HTML
/// file carrying the run summary and one entry per request with its
/// request/response/assertion/test details. Differences from the
/// original (see SPEC §8.4): the original is a Vue SPA loaded from a
/// CDN with the results embedded as base64 JSON; this version renders
/// the same information as static HTML with no external resources and
/// embeds the JSON report in a machine-readable script block.
pub fn make_html_report(summary: &Summary, results: &[RunResult]) -> String {
    let duration = (results.iter().map(|r| r.run_duration).sum::<f64>() * 1000.0).round() as i64;
    let total_tests = summary.total_tests + summary.total_pre_request_tests + summary.total_post_response_tests;
    let passed_tests =
        summary.passed_tests + summary.passed_pre_request_tests + summary.passed_post_response_tests;
    let status = if summary.has_failures() { "FAIL" } else { "PASS" };
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\" />\n");
    out.push_str("<title>Bruno Run Report</title>\n<style>\n");
    out.push_str("body{font-family:sans-serif;margin:2em}table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:4px 10px;text-align:left}.pass{color:green}.fail,.error{color:red}.skipped{color:#888}pre{background:#f6f6f6;padding:8px;overflow:auto}\n");
    out.push_str("</style>\n</head>\n<body>\n<h1>Bruno Run Report</h1>\n");
    out.push_str("<h2>Execution Summary</h2>\n<table>\n");
    out.push_str("<tr><th>Metric</th><th>Result</th></tr>\n");
    out.push_str(&format!("<tr><td>Status</td><td>{status}</td></tr>\n"));
    out.push_str(&format!(
        "<tr><td>Requests</td><td>{}</td></tr>\n",
        html_escape(&requests_cell(summary))
    ));
    out.push_str(&format!("<tr><td>Tests</td><td>{passed_tests}/{total_tests}</td></tr>\n"));
    out.push_str(&format!(
        "<tr><td>Assertions</td><td>{}/{}</td></tr>\n",
        summary.passed_assertions, summary.total_assertions
    ));
    out.push_str(&format!("<tr><td>Duration (ms)</td><td>{duration}</td></tr>\n"));
    out.push_str("</table>\n<h2>Requests</h2>\n");
    for r in results {
        let heading = format!(
            "{} {} ({})",
            r.req_method.as_deref().unwrap_or(""),
            if r.name.is_empty() { crate::runner::strip_extension(&r.path) } else { r.name.clone() },
            r.path
        );
        out.push_str(&format!(
            "<section class=\"{}\">\n<h3>{}</h3>\n",
            html_escape(&r.status),
            html_escape(&heading)
        ));
        let status_line = match &r.resp_status_text {
            Some(t) => format!("{} {}", r.resp_status, t),
            None => r.resp_status.to_string(),
        };
        out.push_str(&format!(
            "<p>Status: <span class=\"{}\">{}</span> - {} ms</p>\n",
            html_escape(&r.status),
            html_escape(&status_line),
            r.response_time
        ));
        if let Some(url) = &r.req_url {
            out.push_str(&format!("<p>URL: {}</p>\n", html_escape(url)));
        }
        if let Some(err) = &r.error {
            out.push_str(&format!("<p class=\"error\">Error: {}</p>\n", html_escape(err)));
        }
        if !r.assertion_results.is_empty() {
            out.push_str("<h4>Assertions</h4>\n<ul>\n");
            for a in &r.assertion_results {
                out.push_str(&format!(
                    "<li class=\"{}\">{} {} ({}){}</li>\n",
                    html_escape(&a.status),
                    html_escape(&a.lhs_expr),
                    html_escape(&a.rhs_expr),
                    html_escape(&a.status),
                    a.error.as_deref().map(|e| format!(": {}", html_escape(e))).unwrap_or_default()
                ));
            }
            out.push_str("</ul>\n");
        }
        let all_tests: Vec<&crate::runner::TestResultEntry> = r
            .pre_request_test_results
            .iter()
            .chain(r.test_results.iter())
            .chain(r.post_response_test_results.iter())
            .collect();
        if !all_tests.is_empty() {
            out.push_str("<h4>Tests</h4>\n<ul>\n");
            for t in all_tests {
                out.push_str(&format!(
                    "<li class=\"{}\">{} ({}){}</li>\n",
                    html_escape(&t.status),
                    html_escape(&t.description),
                    html_escape(&t.status),
                    t.error.as_deref().map(|e| format!(": {}", html_escape(e))).unwrap_or_default()
                ));
            }
            out.push_str("</ul>\n");
        }
        if let Some(data) = &r.req_data {
            if !data.is_null() {
                out.push_str(&format!(
                    "<h4>Request Body</h4>\n<pre>{}</pre>\n",
                    html_escape(&data.to_string())
                ));
            }
        }
        if !r.resp_data.is_null() {
            out.push_str(&format!(
                "<h4>Response Body</h4>\n<pre>{}</pre>\n",
                html_escape(&r.resp_data.to_string())
            ));
        }
        out.push_str("</section>\n");
    }
    // Machine-readable copy of the full JSON report (the original
    // embeds the same data as base64 JSON for its SPA).
    let json = make_json_report(summary, results).replace("</script>", "<\\/script>");
    out.push_str(&format!(
        "<script type=\"application/json\" id=\"bru-run-results\">{json}</script>\n"
    ));
    out.push_str("</body>\n</html>\n");
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// makeJUnitOutput from bruno-cli/src/reporters/junit.js.
pub fn make_junit_report(results: &[RunResult]) -> String {
    let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<testsuites>\n");
    for r in results {
        // junit.js: total tests = assertions + pre-request tests +
        // tests + post-response tests; JS test results become testcases
        // named by their description.
        let total_tests = (r.assertion_results.len()
            + r.test_results.len()
            + r.pre_request_test_results.len()
            + r.post_response_test_results.len()) as i64;
        let classname = crate::runner::strip_extension(&r.path);
        let mut failures = 0i64;
        let mut cases = String::new();
        let case_time = if total_tests > 0 {
            r.run_duration / total_tests as f64
        } else {
            0.0
        };
        for a in &r.assertion_results {
            cases.push_str(&format!(
                "  <testcase name=\"{}\" status=\"{}\" classname=\"{}\" time=\"{:.3}\">",
                xml_escape(&format!("{} {}", a.lhs_expr, a.rhs_expr)),
                a.status,
                xml_escape(&classname),
                case_time
            ));
            if a.status == "fail" {
                failures += 1;
                cases.push_str(&format!(
                    "<failure type=\"failure\" message=\"{}\"/>",
                    xml_escape(a.error.as_deref().unwrap_or(""))
                ));
            }
            cases.push_str("</testcase>\n");
        }
        for t in r
            .pre_request_test_results
            .iter()
            .chain(r.test_results.iter())
            .chain(r.post_response_test_results.iter())
        {
            cases.push_str(&format!(
                "  <testcase name=\"{}\" status=\"{}\" classname=\"{}\" time=\"{:.3}\">",
                xml_escape(&t.description),
                t.status,
                xml_escape(&classname),
                case_time
            ));
            if t.status == "fail" {
                failures += 1;
                cases.push_str(&format!(
                    "<failure type=\"failure\" message=\"{}\"/>",
                    xml_escape(t.error.as_deref().unwrap_or(""))
                ));
            }
            cases.push_str("</testcase>\n");
        }
        let (errors, skipped, tests_attr) = if r.skipped {
            (0, 1, total_tests)
        } else if r.error.is_some() {
            (1, 0, 1)
        } else {
            (0, 0, total_tests)
        };
        out.push_str(&format!(
            " <testsuite name=\"{}\" file=\"{}\" errors=\"{}\" failures=\"{}\" skipped=\"{}\" tests=\"{}\" timestamp=\"{}\" hostname=\"{}\" time=\"{:.3}\">\n",
            xml_escape(&r.name),
            xml_escape(&r.test_filename),
            errors,
            failures,
            skipped,
            tests_attr,
            timestamp,
            xml_escape(&hostname),
            r.run_duration
        ));
        if r.skipped {
            let msg = if r.skip_reason.as_deref() == Some("bail") {
                "Request skipped due to bail"
            } else {
                "Request Skipped"
            };
            out.push_str(&format!("  <skipped message=\"{msg}\"/>\n"));
        } else if let Some(err) = &r.error {
            out.push_str(&format!(
                "  <testcase name=\"Test suite has no errors\" status=\"fail\" classname=\"{}\" time=\"{:.3}\"><error type=\"error\" message=\"{}\"/></testcase>\n",
                xml_escape(&classname),
                r.run_duration,
                xml_escape(err)
            ));
        } else {
            out.push_str(&cases);
        }
        out.push_str(" </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}
