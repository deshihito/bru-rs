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
  OAuth2 (client credentials and password grants fetched and cached
  per run, as in the original CLI; see "Not implemented" for the
  other grants), NTLM, WSSE, AWS Signature v4, Akamai EdgeGrid
- Assertions (`assert {}` blocks, all 28 operators) and
  `vars:post-response`
- JavaScript execution of pre-request scripts, post-response scripts,
  and `tests {}` blocks on a QuickJS runtime (the same engine family
  the original uses in its safe sandbox mode), including the `bru`,
  `req`, and `res` objects, `test()` / `expect()`,
  `bru.runner.setNextRequest` / `stopExecution`, and
  `bru.sendRequest` (string URL or config object, with the original's
  callback contract; sent through the same transport machinery,
  without the cookie jar, as in the original)
- Cookies (shared jar per run, `--disable-cookies`), proxies
  (collection config, environment variables, `--noproxy`), client
  certificates (mTLS, PEM and PKCS#12), HTTP/2, redirects, timeouts
- Global environments (`--global-env`, `--global-env-var`,
  `--workspace-path`): workspace discovery from the collection
  upward, `environments/<name>.yml` files with `extends` chains,
  lowest variable precedence, exit codes 11/12/13 as in the original
- Console output coloring identical to the original's chalk output
  (same elements, colors, and enablement rules: TTY detection,
  `FORCE_COLOR`, `--color`; piped output is uncolored)
- Reporters: console, JSON, JUnit, HTML; exit codes match the
  original. The JSON report summary is the CLI's own 9-field summary
  with the CLI's counting rules; JUnit matches the CLI's byte-level
  format; the HTML report is the CLI's bundled Vue template with the
  results JSON injected, as the CLI writes it
- `bru import openapi` (OpenAPI 3.x and Swagger 2.0, JSON or YAML)
  and `bru import postman` (v2.x JSON, with `--env` environment
  files and the import report), writing `bru` or `opencollection`
  (yml) collections, or the collection JSON with `--output-file`
- `bru docs generate`: standalone HTML documentation page using the
  original's template and CDN renderer, with `--envs` / `--all-envs`
  / `--tags` filtering and the git remote link

### Not implemented

- `bru import wsdl`: the read step and its messages match the
  original; the WSDL conversion itself is not implemented and fails
  with an explicit error (the original's converter is ~1,490 lines
  plus its wsdl-core dependency).
- Postman script translation in `bru import postman`: scripts are
  dropped, as with the original's default; with
  `--preserve-scripts` each script is reported as a warning instead
  of being translated (the original's pm.* translator is ~3,300
  lines).
- Parts of the OpenAPI converter: the `opencollection` (yml) writer
  is a subset layout, OpenAPI 3.1-specific constructs, callbacks and
  links are not converted, and only the first server becomes the
  `baseUrl` environment variable.
- `bru docs generate`: the embedded OpenCollection YAML is produced
  by a subset converter (http/graphql items, folders,
  environments); the HTML shell, file naming, messages, filtering
  and exit codes match the original.
- Writes to global environment variables from scripts are not
  persisted back to the workspace files (the original persists
  them).
- OAuth2 `authorization_code` and `implicit` grants produce no
  token, exactly as in the original CLI (its prepare-request drops
  those blocks; no browser is opened). Automatic refresh with a
  stored refresh token follows the desktop app's semantics, gated
  on `auto_refresh_token`.

Matched to the original, bugs included — the following are bugs
in the published 1.16.0 that bru-rs reproduces on purpose
(drop-in parity outranks the corrected behaviour; do not "fix"
these back — details in `docs/SPEC.md` section 9.1):

- Parameters from a `query {}` block are never sent: the
  original parses and interpolates them but has no code that
  applies them to the URL, and neither does bru-rs.
- `params:path` / `params:query` blocks cannot be parsed by the
  original 1.16.0 (grammar bug); a file using one fails with
  `Cannot read properties of undefined (reading 'headers')`,
  counts as a failed request, and the run exits 1 — exactly as
  in the original.
- Secret variables resolve to the string `null` at every
  interpolation site (URL, headers, body), as the published
  1.16.0 does (the source tree returns `''`; the published CLI
  was chosen as the oracle).

Other remaining differences from the published 1.16.0 CLI:

- The JSON report's `results[]` entries carry additional fields
  (name / path / status / runDuration, pre-request and post-response
  test results) that the 1.16.0 CLI does not emit; the `summary`
  object is identical.
- Features that do not exist in the published 1.16.0 at all
  (`bru.sendRequest`, global environments, `bru import`,
  `bru docs`, OAuth2 token fetching, the cookie jar, `bru.runner`)
  follow the Bruno source tree, which is the only specification
  for them.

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
