<br />
<img src="assets/wordmark.svg" width="300" alt="bru-rs" />

### bru-rs - A Rust implementation of the Bruno CLI collection runner (`bru run`).

[![CI](https://github.com/deshihito/bru-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/deshihito/bru-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

**English**
| [日本語](README.ja.md)

Bruno is an open-source API client that stores collections as plain-text
`.bru` files: https://github.com/usebruno/bruno

bru-rs runs the same collections with the same CLI interface as
`@usebruno/cli` 1.16.0, as a single binary with no Node.js runtime.
Compatibility was verified against the original CLI and against the
Bruno source tree; the full specification and the list of known
differences are in `docs/SPEC.md`.

bru-rs implements the Bruno CLI only. The Bruno desktop application
(GUI) is not included.

## Table of Contents

- [Installation](#installation)
- [Usage](#usage)
- [Features](#features)
  - [Implemented](#implemented)
  - [Not implemented](#not-implemented)
- [Benchmark](#benchmark)
- [Documentation](#documentation)
- [Contribute](#contribute)
- [License](#license)

## Installation

Requires a Rust toolchain.

Build from source:

```
cargo build --release
```

The binary is written to `target/release/bru`.

Or install into the Cargo bin directory:

```
cargo install --path .
```

## Usage

Run collections from the directory that contains them:

```sh
# Run every request in the collection, recursively
bru run -r

# Run a single request
bru run get-users.bru

# Run a folder against a specific environment
bru run users --env local

# Write a JSON report
bru run -r -o report.json -f json
```

`bru run --help` prints the full list of options. Exit codes match the
original CLI.

## Features

### Implemented

- `bru run` with the options of the original CLI (recursive runs,
  `--env`, `--env-file`, `--env-var`, `--bail`, `--tests-only`,
  `--tags` / `--exclude-tags`, `--delay`, reporters, proxy and
  certificate options, `--http-version`)
- `.bru` parsing: requests, folders, collections, environments,
  inheritance of headers / auth / variables / scripts from folders and
  the collection root
- Variable interpolation (`{{var}}`) with the original's precedence
  rules, including secret variables and `process.env`
- Request bodies: JSON (with comment stripping), text, XML, form
  urlencoded, multipart (including file parts), file, GraphQL
- Authentication: basic, bearer, API key, digest (MD5), OAuth1,
  OAuth2 (client credentials, password, authorization code with PKCE,
  implicit), NTLM, WSSE, AWS Signature v4, Akamai EdgeGrid
- Assertions (`assert {}` blocks, all 28 operators) and
  `vars:post-response`
- JavaScript execution of pre-request scripts, post-response scripts,
  and `tests {}` blocks on a QuickJS runtime (the same engine family
  the original uses in its safe sandbox mode), including the `bru`,
  `req`, and `res` objects, `test()` / `expect()`, and
  `bru.runner.setNextRequest` / `stopExecution`
- Cookies (shared jar per run, `--disable-cookies`), proxies
  (collection config, environment variables, `--noproxy`), client
  certificates (mTLS, PEM and PKCS#12), HTTP/2, redirects, timeouts
- Reporters: console, JSON, JUnit, HTML; exit codes match the original

### Not implemented

- `bru import` and `bru docs`: print a "not implemented" message and
  exit with code 255. Both depend on the `@usebruno/converters`
  package (OpenAPI / Postman / WSDL conversion).
- `bru.sendRequest` from scripts: returns an explicit error.
- OAuth2 authorization code flow: the interactive browser
  authorization step and automatic token refresh are not implemented.
  Exchanging an authorization code and PKCE are implemented.
- Global environments (`--global-env`, `--global-env-var`,
  `--workspace-path`): values are read and ignored, with a note.
- Console output coloring: output is never colored. Symbols and text
  match the original.
- The HTML reporter is a static report generated locally; the
  original serves a Vue application loaded from a CDN.

Intentional differences from the original (details in `docs/SPEC.md`
section 9):

- Bugs in the original CLI are not reproduced. For example, the
  original does not send parameters from a `query {}` block; bru-rs
  sends them.
- Where the published npm build of `@usebruno/cli` 1.16.0 differs
  from the Bruno source tree of the same version (JavaScript runner
  API, OAuth2, cookies, several auth blocks), bru-rs follows the
  source tree.
- The JSON report summary follows `getRunnerSummary` from
  bruno-common (18 fields); the 1.16.0 CLI prints 9 fields and counts
  assertion failures differently.
- JUnit output matches the structure of the original; byte-level
  formatting (attribute order, whitespace) differs.

## Benchmark

Same-condition comparison against `@usebruno/cli` 1.16.0 on a local
echo server. Full method and notes: `BENCHMARK.md`.

| Case | `@usebruno/cli` 1.16.0 | bru-rs | Ratio |
|---|---|---|---|
| bench50 (51 requests, 240 assertions), median of 15 | 3,278.1 ms | 2,114.3 ms | 1.55x |
| bench1 (1 request), median of 15 | 897.2 ms | 3.7 ms | 242x |
| Peak RSS, bench50, median of 5 | 200,212 KiB | 11,436 KiB | |
| Peak RSS, bench1, median of 5 | 141,944 KiB | 11,652 KiB | |
| Install size | 37,011,921 bytes (`node_modules`) + 126,879,696 bytes (Node.js binary) | 11,445,600 bytes (single binary) | |

Result equivalence was checked before timing: exit codes, per-request
results, and assertion results were identical for both collections.

## Documentation

- `docs/SPEC.md` - specification and list of differences from the
  original CLI
- `docs/JS-ENGINE.md` - JavaScript runtime notes
- `BENCHMARK.md` - benchmark method and notes

## Contribute

Issues and pull requests are accepted at
https://github.com/deshihito/bru-rs. Run the test suite before
submitting a change:

```
cargo test
```

## License

MIT. Bruno is also released under the MIT license.
