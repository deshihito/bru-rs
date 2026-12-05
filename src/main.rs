//! bru-rs: Rust implementation of the Bruno CLI runner (`bru run`).
//!
//! Behavior follows ref-bruno/packages/bruno-cli (v1.16.0); see
//! docs/SPEC.md for the full specification and the list of v1 deviations.

mod assert;
mod auth_ext;
mod color;
mod docs;
mod import;
mod yaml_env;
mod bru;
mod collection;
mod interp;
mod jsrt;
mod report;
mod runner;

use bru::parse_env_file;
use collection::{effective_tags, get_call_stack, load_collection, LoadError};
use interp::VarContext;
use report::{make_html_report, make_json_report, make_junit_report, print_run_summary};
use runner::{
    skipped_file_result, skipped_result, ClientCertConfig, Executor, GlobalOptions,
    HttpVersionMode, RunResult,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

// Exit codes (ref-bruno/packages/bruno-cli/src/constants.js)
const EXIT_FAILED_COLLECTION: u8 = 1;
const EXIT_MISSING_OUTPUT_DIR: u8 = 2;
const EXIT_INFINITE_LOOP: u8 = 3;
const EXIT_NOT_IN_COLLECTION: u8 = 4;
const EXIT_FILE_NOT_FOUND: u8 = 5;
const EXIT_ENV_NOT_FOUND: u8 = 6;
const EXIT_INCORRECT_ENV_OVERRIDE: u8 = 8;
const EXIT_INCORRECT_OUTPUT_FORMAT: u8 = 9;
const EXIT_INVALID_FILE: u8 = 10;
const EXIT_WORKSPACE_NOT_FOUND: u8 = 11;
const EXIT_GLOBAL_ENV_REQUIRES_WORKSPACE: u8 = 12;
const EXIT_GLOBAL_ENV_NOT_FOUND: u8 = 13;
const EXIT_GENERIC: u8 = 255;

/// The CLI version this binary reproduces. `--version` and the
/// usage banner print this, exactly as @usebruno/cli 1.16.0 does;
/// it is deliberately not the crate version.
const VERSION: &str = "1.16.0";

#[derive(Default, Debug)]
struct RunArgs {
    paths: Vec<String>,
    recursive: bool,
    cacert: Option<String>,
    ignore_truststore: bool,
    disable_cookies: bool,
    env: Option<String>,
    env_file: Option<String>,
    env_vars: Vec<String>,
    global_env: Option<String>,
    global_env_vars: Vec<String>,
    workspace_path: Option<String>,
    output: Option<String>,
    format: String,
    reporter_json: Option<String>,
    reporter_junit: Option<String>,
    reporter_html: Option<String>,
    insecure: bool,
    tests_only: bool,
    bail: bool,
    delay: Option<f64>,
    tags: Option<String>,
    exclude_tags: Option<String>,
    sandbox: Option<String>,
    verbose: bool,
    noproxy: bool,
    http_version: Option<String>,
    http2: bool,
    client_cert_config: Option<String>,
}

fn print_usage() {
    eprintln!("Usage: bru <command> [options]");
    eprintln!();
    eprintln!("Commands:");
    eprintln!("  run [paths...]    Run one or more requests/folders");
    eprintln!("  import <type>     Import a collection from another format (openapi, wsdl, postman)");
    eprintln!("  docs generate     Generate a standalone HTML documentation page for the collection");
    eprintln!();
    eprintln!("Run `bru run --help` for run options.");
}

fn print_run_help() {
    println!("Usage: bru run [paths...] [options]");
    println!();
    println!("Options:");
    println!("  -r                      Indicates a recursive run");
    println!("  --env <name>            Environment to use (environments/<name>.bru)");
    println!("  --env-file <path>       Path to environment file (.bru)");
    println!("  --env-var <name=value>  Overwrite a single environment variable (repeatable)");
    println!("  --global-env <name>     Global environment name (requires collection to be in a workspace)");
    println!("  --global-env-var <name=value>  Overwrite a single global environment variable (repeatable)");
    println!("  --workspace-path <path> Path to workspace directory (auto-detected if not provided)");
    println!("  -o, --output <path>     Path to write file results to");
    println!("  -f, --format <format>   Output format: \"json\" (default), \"junit\" or \"html\"");
    println!("  --reporter-json <path>  Path to write json file results to");
    println!("  --reporter-junit <path> Path to write junit file results to");
    println!("  --insecure              Allow insecure server connections");
    println!("  --cacert <path>         CA certificate to verify peer against");
    println!("  --bail                  Stop execution after a failure");
    println!("  --tests-only            Only run requests that have a test or active assertion");
    println!("  --delay <ms>            Delay between requests (in milliseconds)");
    println!("  --tags <a,b>            Tags to include in the run");
    println!("  --exclude-tags <a,b>    Tags to exclude from the run");
    println!("  --sandbox <mode>        JS sandbox mode (developer/safe); scripts run on QuickJS");
    println!("  --disable-cookies       Disable automatic cookie saving/sending");
    println!("  --noproxy               Disable all proxy settings (collection and system)");
    println!("  --ignore-truststore     With --cacert, use only the custom CA (ignore default truststore)");
    println!("  --http-version <mode>   HTTP version: http1 (default), http2 (forced) or auto (ALPN)");
    println!("  --http2                 Shorthand for --http-version http2");
    println!("  --client-cert-config <path>  JSON file with client certificates to add");
    println!("  --verbose               Verbose request/response logging");
}

fn parse_run_args(args: &[String]) -> Result<RunArgs, String> {
    let mut out = RunArgs {
        format: "json".to_string(),
        ..Default::default()
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let take_value = |i: &mut usize| -> Result<String, String> {
            if let Some(v) = &inline_val {
                return Ok(v.clone());
            }
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "-r" | "--recursive" => out.recursive = true,
            "--cacert" => out.cacert = Some(take_value(&mut i)?),
            "--ignore-truststore" => out.ignore_truststore = true,
            "--disable-cookies" => out.disable_cookies = true,
            "--env" => out.env = Some(take_value(&mut i)?),
            "--env-file" => out.env_file = Some(take_value(&mut i)?),
            "--env-var" => out.env_vars.push(take_value(&mut i)?),
            "--global-env" => out.global_env = Some(take_value(&mut i)?),
            "--global-env-var" => out.global_env_vars.push(take_value(&mut i)?),
            "--workspace-path" => out.workspace_path = Some(take_value(&mut i)?),
            "-o" | "--output" => out.output = Some(take_value(&mut i)?),
            "-f" | "--format" => out.format = take_value(&mut i)?,
            "--reporter-json" => out.reporter_json = Some(take_value(&mut i)?),
            "--reporter-junit" => out.reporter_junit = Some(take_value(&mut i)?),
            "--reporter-html" => out.reporter_html = Some(take_value(&mut i)?),
            "--insecure" => out.insecure = true,
            "--tests-only" => out.tests_only = true,
            "--bail" => out.bail = true,
            "--delay" => {
                let v = take_value(&mut i)?;
                out.delay = v.parse::<f64>().ok();
                if out.delay.is_none() {
                    out.delay = Some(f64::NAN);
                }
            }
            "--tags" => out.tags = Some(take_value(&mut i)?),
            "--exclude-tags" => out.exclude_tags = Some(take_value(&mut i)?),
            "--sandbox" => out.sandbox = Some(take_value(&mut i)?),
            "--verbose" => out.verbose = true,
            "--noproxy" => out.noproxy = true,
            "--http-version" => out.http_version = Some(take_value(&mut i)?),
            "--http2" => out.http2 = true,
            "--client-cert-config" => out.client_cert_config = Some(take_value(&mut i)?),
            // Accepted but not applicable to the Rust implementation:
            "--reporter-skip-headers" => {
                let _ = take_value(&mut i)?;
                eprintln!("[bru-rs] note: option {flag} is not supported in v1 and was ignored");
            }
            "--cache-modules" | "--experimental-cache-modules"
            | "--reporter-skip-all-headers" | "--reporter-skip-request-body"
            | "--reporter-skip-response-body" | "--reporter-skip-body" | "--cache-ssl-session" => {
                eprintln!("[bru-rs] note: option {flag} is not supported in v1 and was ignored");
            }
            "-h" | "--help" => {
                print_run_help();
                std::process::exit(0);
            }
            _ => {
                if flag.starts_with('-') {
                    return Err(format!("Unknown argument: {flag}"));
                }
                out.paths.push(arg.clone());
            }
        }
        i += 1;
    }
    Ok(out)
}

fn fail(msg: &str, code: u8) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::from(code)
}

fn run_command(args: &[String]) -> ExitCode {
    let opts = match parse_run_args(args) {
        Ok(o) => o,
        // yargs argument errors exit 1 in the original (measured
        // against @usebruno/cli v1.16.0: unknown option and missing
        // option value both exit 1, with the help text printed).
        Err(e) => return fail(&e, 1),
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let collection = match load_collection(&cwd) {
        Ok(c) => c,
        Err(LoadError::NotInCollection) => {
            return fail(
                &color::red("You can run only at the root of a collection"),
                EXIT_NOT_IN_COLLECTION,
            );
        }
        Err(LoadError::Io(e)) => return fail(&e, EXIT_GENERIC),
    };

    // process env: real env, with collection .env taking precedence
    let mut process_env: HashMap<String, String> = std::env::vars().collect();
    let dotenv_path = cwd.join(".env");
    if dotenv_path.exists() {
        if let Ok(content) = std::fs::read_to_string(&dotenv_path) {
            for (k, v) in bru::parse_dotenv(&content) {
                process_env.insert(k, v);
            }
        }
    }

    // environment variables
    let mut env_vars: HashMap<String, String> = HashMap::new();
    let mut load_env_from = |path: &Path, display: &str| -> Result<(), ExitCode> {
        let content = std::fs::read_to_string(path).map_err(|_| {
            eprintln!(
                "{}",
                color::red(&format!("Failed to parse environment file: could not read {display}"))
            );
            ExitCode::from(EXIT_INVALID_FILE)
        })?;
        match parse_env_file(&content) {
            Ok((vars, secrets)) => {
                for p in vars.iter().filter(|p| p.enabled) {
                    env_vars.insert(p.name.clone(), p.value_str().to_string());
                }
                // vars:secret names enter the map with the string
                // "null": the published CLI 1.16.0's envToJson leaves
                // the value as JS null, and its interpolation renders
                // that as the literal text `null` at every site (URL,
                // headers, body — measured, docs/SPEC.md §9.1). The
                // ref source tree's '' was NOT followed here, by the
                // user's drop-in decision. They take precedence over
                // same-named plain vars, and --env-var can inject the
                // real value later.
                for name in &secrets {
                    env_vars.insert(name.clone(), "null".to_string());
                }
                Ok(())
            }
            Err(e) => {
                eprintln!(
                    "{}",
                    color::red(&format!("Failed to parse environment file: {e}"))
                );
                Err(ExitCode::from(EXIT_INVALID_FILE))
            }
        }
    };
    // Default environment fallback (run.js): only when neither --env
    // nor --env-file was given, bruno.json presets.defaultEnvironment
    // names the environment to load. The name must be a bare file name;
    // anything else is warned about and ignored.
    if opts.env.is_none() && opts.env_file.is_none() {
        let default_env = collection
            .bruno_config
            .get("presets")
            .and_then(|p| p.get("defaultEnvironment"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(name) = default_env {
            let is_safe = !name.is_empty()
                && name != "."
                && name != ".."
                && !name.contains('/')
                && !name.contains('\\')
                && Path::new(&name).file_name().map(|f| f == name.as_str()).unwrap_or(false);
            if !is_safe {
                eprintln!(
                    "{}{}",
                    color::yellow("Ignoring invalid default environment name: "),
                    color::dim(&name)
                );
            } else {
                let path = cwd.join("environments").join(format!("{name}.bru"));
                if path.exists() {
                    if let Err(code) =
                        load_env_from(&path, &format!("environments/{name}.bru"))
                    {
                        return code;
                    }
                    println!(
                        "{}",
                        color::dim(&format!("Using default environment: {name}"))
                    );
                } else {
                    eprintln!(
                        "{}{}",
                        color::yellow("Configured default environment not found: "),
                        color::dim(&format!("environments/{name}.bru"))
                    );
                }
            }
        }
    }
    if let Some(env_file) = &opts.env_file {
        let path = cwd.join(env_file);
        if !path.exists() {
            return fail(
                &format!(
                    "{}{}",
                    color::red("Environment file not found: "),
                    color::dim(env_file)
                ),
                EXIT_ENV_NOT_FOUND,
            );
        }
        if let Err(code) = load_env_from(&path, env_file) {
            return code;
        }
    }
    if let Some(env_name) = &opts.env {
        let path = cwd.join("environments").join(format!("{env_name}.bru"));
        if !path.exists() {
            return fail(
                &format!(
                    "{}{}",
                    color::red("Environment file not found: "),
                    color::dim(&format!("environments/{env_name}.bru"))
                ),
                EXIT_ENV_NOT_FOUND,
            );
        }
        if let Err(code) = load_env_from(&path, &format!("environments/{env_name}.bru")) {
            return code;
        }
    }
    for v in &opts.env_vars {
        match v.split_once('=') {
            Some((k, val)) if !k.is_empty() => {
                env_vars.insert(k.to_string(), val.to_string());
            }
            _ => {
                return fail(
                    &format!(
                        "{}{}",
                        color::red("Overridable environment variable not correct: use name=value - presented: "),
                        color::dim(v)
                    ),
                    EXIT_INCORRECT_ENV_OVERRIDE,
                );
            }
        }
    }

    // Global environment (--global-env / --global-env-var /
    // --workspace-path), following run.js: the workspace is found by
    // walking up from the collection for workspace.yml (or taken
    // from --workspace-path), and the environment is the YAML file
    // <workspace>/environments/<name>.yml. Global variables form the
    // lowest-priority scope; --global-env-var overrides the file.
    let mut global_env_vars: HashMap<String, String> = HashMap::new();
    let mut global_env_name: Option<String> = None;
    if let Some(genv) = &opts.global_env {
        let workspace: Option<PathBuf> = match &opts.workspace_path {
            Some(wp) => {
                let p = cwd.join(wp);
                if !p.exists() {
                    return fail(
                        &format!(
                            "{}{}",
                            color::red("Workspace path not found: "),
                            color::dim(wp)
                        ),
                        EXIT_WORKSPACE_NOT_FOUND,
                    );
                }
                if !p.join("workspace.yml").exists() {
                    return fail(
                        &format!(
                            "{}{}",
                            color::red("Invalid workspace: workspace.yml not found in "),
                            color::dim(wp)
                        ),
                        EXIT_WORKSPACE_NOT_FOUND,
                    );
                }
                Some(p)
            }
            None => {
                let mut cur: Option<PathBuf> = Some(cwd.clone());
                let mut found = None;
                while let Some(p) = cur {
                    if p.join("workspace.yml").exists() {
                        found = Some(p);
                        break;
                    }
                    cur = p.parent().map(|x| x.to_path_buf());
                }
                found
            }
        };
        let Some(workspace) = workspace else {
            return fail(
                &color::red("Workspace not found. Please specify a workspace path using --workspace-path or ensure the collection is inside a workspace directory."),
                EXIT_GLOBAL_ENV_REQUIRES_WORKSPACE,
            );
        };
        let env_path = workspace.join("environments").join(format!("{genv}.yml"));
        if !env_path.exists() {
            eprintln!(
                "{}{}",
                color::red("Global environment not found: "),
                color::dim(&format!("environments/{genv}.yml"))
            );
            eprintln!("{}", color::dim(&format!("Workspace: {}", workspace.display())));
            return ExitCode::from(EXIT_GLOBAL_ENV_NOT_FOUND);
        }
        match yaml_env::load_global_env(&workspace.join("environments"), genv) {
            Ok(vars) => {
                global_env_vars = vars;
                global_env_name = Some(genv.clone());
            }
            Err(e) => {
                return fail(
                    &color::red(&format!("Failed to parse global environment: {e}")),
                    EXIT_INVALID_FILE,
                );
            }
        }
    }
    for v in &opts.global_env_vars {
        match v.split_once('=') {
            Some((k, val)) if !k.is_empty() => {
                global_env_vars.insert(k.to_string(), val.to_string());
            }
            _ => {
                return fail(
                    &format!(
                        "{}{}",
                        color::red("Overridable global environment variable not correct: use name=value - presented: "),
                        color::dim(v)
                    ),
                    EXIT_INCORRECT_ENV_OVERRIDE,
                );
            }
        }
    }

    // output formats
    if !["json", "junit", "html"].contains(&opts.format.as_str()) {
        return fail("Format must be one of \"json\", \"junit\" or \"html\"", EXIT_INCORRECT_OUTPUT_FORMAT);
    }
    // (format, path, from --output): the published CLI's
    // "Wrote results to ..." line is used for --output; the
    // --reporter-* flags (which 1.16.0 does not have) keep the
    // ref tree's "Wrote <format> results to ..." line.
    let mut formats: Vec<(String, String, bool)> = Vec::new();
    if let Some(o) = &opts.output {
        formats.push((opts.format.clone(), o.clone(), true));
    }
    if let Some(p) = &opts.reporter_json {
        formats.push(("json".to_string(), p.clone(), false));
    }
    if let Some(p) = &opts.reporter_junit {
        formats.push(("junit".to_string(), p.clone(), false));
    }
    if let Some(p) = &opts.reporter_html {
        formats.push(("html".to_string(), p.clone(), false));
    }

    // paths
    let (paths, recursive) = if opts.paths.is_empty() {
        (vec!["./".to_string()], true)
    } else {
        (opts.paths.clone(), opts.recursive)
    };
    let mut resolved_paths: Vec<PathBuf> = Vec::new();
    for p in &paths {
        let resolved = cwd.join(p);
        if !resolved.exists() {
            return fail(&format!("Path not found: {}", resolved.display()), EXIT_FILE_NOT_FOUND);
        }
        // normalize ./ and trailing slashes away for comparisons
        let normalized = normalize_path(&resolved);
        resolved_paths.push(normalized);
    }
    let root_normalized = normalize_path(&cwd);

    // run.js prints a yellow header per target before running:
    // "Running Request" for a file, "Running Folder" for a folder,
    // "Running Folder Recursively" for a recursive folder run (the
    // string itself ends with a space and a newline; console.log
    // adds the second newline).
    for p in &resolved_paths {
        let label = if p.is_file() {
            "Running Request"
        } else if recursive {
            "Running Folder Recursively"
        } else {
            "Running Folder"
        };
        println!("{}", color::yellow(&format!("{label} \n")));
    }

    let mut items = get_call_stack(&collection, &resolved_paths, recursive);
    // get_call_stack compares against collection.root_path; ensure root path match
    if items.is_empty() && resolved_paths.iter().any(|p| *p == root_normalized) {
        items = get_call_stack(&collection, &[cwd.clone()], recursive);
    }

    if opts.tests_only {
        items.retain(|item| {
            let has_asserts = item.request.assertions.iter().any(|a| a.enabled);
            let has_tests = item
                .request
                .tests
                .as_deref()
                .map(|t| t.contains("test("))
                .unwrap_or(false);
            let has_script_tests = [&item.request.script_req, &item.request.script_res]
                .iter()
                .any(|s| s.as_deref().map(|t| t.contains("test(")).unwrap_or(false));
            has_asserts || has_tests || has_script_tests
        });
    }

    let include_tags: Vec<String> = opts
        .tags
        .as_deref()
        .map(|t| t.split(',').map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();
    let exclude_tags: Vec<String> = opts
        .exclude_tags
        .as_deref()
        .map(|t| t.split(',').map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();
    if !include_tags.is_empty() || !exclude_tags.is_empty() {
        items.retain(|item| {
            let tags = effective_tags(&collection, item);
            let included =
                include_tags.is_empty() || tags.iter().any(|t| include_tags.contains(t));
            let excluded = tags.iter().any(|t| exclude_tags.contains(t));
            included && !excluded
        });
    }

    let total_before_unsupported = items.len();
    items.retain(|item| item.req_type != "grpc-request" && item.req_type != "ws-request");
    let unsupported_count = total_before_unsupported - items.len();

    // --client-cert-config: JSON file {enabled, certs:[...]} whose certs are
    // appended to bruno.json's clientCertificates (run.js). Missing file
    // exits 5, invalid JSON exits 10, as in the original.
    let mut cli_client_certs: Vec<ClientCertConfig> = Vec::new();
    if let Some(cfg_path) = &opts.client_cert_config {
        let path = cwd.join(cfg_path);
        if !path.exists() {
            return fail(
                &color::red(&format!(
                    "Client Certificate Config file \"{cfg_path}\" does not exist."
                )),
                EXIT_FILE_NOT_FOUND,
            );
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => return fail(&format!("Unexpected error: {e}"), EXIT_GENERIC),
        };
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(&content);
        match parsed {
            Ok(v) => {
                let enabled = v.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false);
                if enabled {
                    if let Some(certs) = v.get("certs").and_then(|c| c.as_array()) {
                        cli_client_certs =
                            certs.iter().filter_map(ClientCertConfig::from_json).collect();
                        println!("{}", color::green("Client certificates has been added"));
                    }
                }
            }
            Err(e) => {
                return fail(
                    &color::red(&format!(
                        "Failed to parse Client Certificate Config JSON: {e}"
                    )),
                    EXIT_INVALID_FILE,
                );
            }
        }
    }

    // --http2 is shorthand for --http-version http2 (run.js)
    let http_version = if opts.http2 {
        Some(HttpVersionMode::Http2)
    } else if let Some(v) = &opts.http_version {
        match HttpVersionMode::parse(v) {
            Some(m) => Some(m),
            None => {
                eprintln!("[bru-rs] note: unknown --http-version '{v}'; falling back to collection/default");
                None
            }
        }
    } else {
        None
    };

    let base_ctx = VarContext {
        env_vars,
        process_env,
        global_env_vars,
        global_env_name,
        ..Default::default()
    };
    let mut executor = Executor::new(
        &collection,
        base_ctx,
        GlobalOptions {
            insecure: opts.insecure,
            cacert: opts.cacert.as_ref().map(|c| cwd.join(c)),
            ignore_truststore: opts.ignore_truststore,
            disable_cookies: opts.disable_cookies,
            noproxy: opts.noproxy,
            verbose: opts.verbose,
            http_version,
            client_certs: cli_client_certs,
        },
    );

    let mut results: Vec<RunResult> = Vec::new();
    let delay_ms = opts.delay.filter(|d| !d.is_nan() && *d > 0.0);
    let delay_invalid = opts.delay.map(|d| d.is_nan()).unwrap_or(false);

    let items_len = items.len();
    let mut idx = 0usize;
    let mut is_first = true;
    let mut n_jumps = 0usize;
    while idx < items_len {
        if !is_first {
            if let Some(d) = delay_ms {
                println!(
                    "{}",
                    color::yellow(&format!(
                        "Waiting for {}ms or {:.3}s before next request.",
                        d as i64,
                        d / 1000.0
                    ))
                );
                std::thread::sleep(std::time::Duration::from_millis(d as u64));
            } else if delay_invalid {
                // run.js prints this on stdout, in red, before every
                // request after the first when --delay is not a number.
                println!(
                    "{}",
                    color::red("Ignoring delay because it's not a valid number.")
                );
            }
        }
        is_first = false;
        let item = items[idx];
        let result = executor.execute(item);
        let failed = result.error.is_some()
            || result.assertion_results.iter().any(|a| a.status == "fail")
            || result.test_results.iter().any(|t| t.status == "fail")
            || result
                .pre_request_test_results
                .iter()
                .any(|t| t.status == "fail")
            || result
                .post_response_test_results
                .iter()
                .any(|t| t.status == "fail");
        let stop_execution = result.stop_execution;
        let next_request = result.next_request.clone();
        results.push(result);

        if opts.bail && failed {
            let remaining: Vec<_> = items[idx + 1..].to_vec();
            let reason = if results.last().map(|r| r.error.is_some()).unwrap_or(false) {
                "request failure"
            } else {
                "assertion failure"
            };
            let name = items[idx].name.clone();
            for r in &remaining {
                results.push(skipped_result(r, &collection.root_path, "bail"));
            }
            println!(
                "\n{}",
                color::orange(&format!(
                    "Bail: Stopping run, {} in \"{}\". Remaining {} request(s) skipped.",
                    reason,
                    name,
                    remaining.len()
                ))
            );
            break;
        }

        // bru.runner.stopExecution(): remaining requests are reported
        // as skipped (reason 'stopExecution') and the run ends.
        if stop_execution {
            for r in &items[idx + 1..] {
                results.push(skipped_result(r, &collection.root_path, "stopExecution"));
            }
            break;
        }

        // bru.runner.setNextRequest(name | null)
        match next_request {
            Some(next) => {
                n_jumps += 1;
                if n_jumps > 10000 {
                    eprintln!("Too many jumps, possible infinite loop");
                    return ExitCode::from(EXIT_INFINITE_LOOP);
                }
                match next {
                    None => break, // setNextRequest(null) ends the run
                    Some(name) => {
                        if let Some(pos) = items.iter().position(|it| it.name == name) {
                            idx = pos;
                        } else {
                            eprintln!("Could not find request with name '{name}'");
                            idx += 1;
                        }
                    }
                }
            }
            None => idx += 1,
        }
    }

    for (path, err) in &collection.skipped_files {
        results.push(skipped_file_result(path, &collection.root_path, err));
    }

    let summary = print_run_summary(&results, unsupported_count);
    if !results.is_empty() {
        let total_time: u64 = results.iter().map(|r| r.response_time).sum();
        println!(
            "{}",
            color::dim_grey(&format!("Ran all requests - {total_time} ms"))
        );
    }

    // reports
    let mut exit = ExitCode::SUCCESS;
    for (format, path, from_output) in &formats {
        let report_path = cwd.join(path);
        let dir = report_path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        if !dir.as_os_str().is_empty() && !dir.exists() {
            eprintln!(
                "{}",
                color::red(&format!("Output directory {} does not exist", dir.display()))
            );
            return ExitCode::from(EXIT_MISSING_OUTPUT_DIR);
        }
        let content = match format.as_str() {
            "json" => make_json_report(&results),
            "junit" => make_junit_report(&results),
            "html" => make_html_report(&results),
            _ => continue,
        };
        if let Err(e) = std::fs::write(&report_path, content) {
            eprintln!("Failed to write report {path}: {e}");
            return ExitCode::from(EXIT_GENERIC);
        }
        if *from_output {
            println!(
                "{}",
                color::dim_grey(&format!("Wrote results to {path}"))
            );
        } else {
            println!(
                "{}",
                color::dim_grey(&format!("Wrote {format} results to {path}"))
            );
        }
    }

    if summary.has_failures() {
        exit = ExitCode::from(EXIT_FAILED_COLLECTION);
    }
    exit
}

fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        // The original's yargs demandCommand failure exits 1.
        println!("Bru CLI {VERSION}");
        print_usage();
        return ExitCode::from(1);
    }
    match args[0].as_str() {
        "run" => run_command(&args[1..]),
        "import" => ExitCode::from(import::import_command(&args[1..])),
        "docs" => ExitCode::from(docs::docs_command(&args[1..])),
        "--version" | "-v" => {
            println!("{VERSION}");
            ExitCode::SUCCESS
        }
        "--help" | "-h" => {
            println!("Bru CLI {VERSION}");
            print_usage();
            ExitCode::SUCCESS
        }
        other => {
            // Unknown commands are yargs errors in the original: exit 1.
            eprintln!("Unknown command: {other}");
            print_usage();
            ExitCode::from(1)
        }
    }
}
