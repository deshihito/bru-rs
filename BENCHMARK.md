# Benchmark

Same-condition comparison of bru-rs against the original Bruno CLI.

## Implementations

| Implementation | Version | Runtime |
|---|---|---|
| `@usebruno/cli` | 1.16.0 | Node.js v24.22.1 |
| bru-rs | 0.1.0 (commit 333336c, release build) | single binary, no runtime |

## Fixture

Local collections run against a local echo server
(`tests/fixtures/echo_server.py`, Python 3.12.3, ThreadingHTTPServer on
127.0.0.1). The server returns immediately; it is not the bottleneck.

- `bench50`: 50 requests, 240 assertions. 43 GET `/echo` (5 assertions
  each), 5 POST `/echo` with JSON bodies (4 assertions each), 1 bearer-auth
  request, 1 basic-auth request, 1 GET `/token`. All requests use
  environment variables from `environments/local.bru` (`baseUrl`, `who`,
  `apiToken`, `basicUser`, `basicPass`).
- `bench1`: the first GET `/echo` request of `bench50` alone
  (1 request, 5 assertions).

The fixture puts query parameters in the URL and does not use a
`query {}` block, because the two implementations differ on that block
(see `docs/SPEC.md`).

## Result equivalence (checked before timing)

| Collection | Exit code (both) | Requests passed | Assertions passed | Per-request status and assertion results |
|---|---|---|---|---|
| bench50 | 0 | 50 / 50 (both) | 240 / 240 (both) | identical |
| bench1 | 0 | 1 / 1 (both) | 5 / 5 (both) | identical |

## Method

- Command: `bru run -r --env local`, run inside the collection directory,
  output discarded, no reporter file.
- Time: wall clock from process spawn to exit, median of 15 runs.
- Memory: peak RSS of the child process (`ru_maxrss`), median of 5 runs.
- Machine: Linux VM, 1.5 shared vCPUs. Measured 2026-12-04.

## Time (wall clock, median of 15)

| Collection | `@usebruno/cli` 1.16.0 | bru-rs | Ratio |
|---|---|---|---|
| bench50 (50 requests) | 19,989.6 ms (min 13,505.1, max 25,735.5) | 1,069.8 ms (min 753.1, max 1,580.9) | 18.7x |
| bench1 (1 request) | 13,154.3 ms (min 2,715.7, max 24,598.3) | 11.1 ms (min 3.5, max 2,237.6) | 1,185x |

Notes:

- Wall clock includes process startup and exit. The original CLI's
  self-reported request-execution time was 2,822 ms for bench50 and
  44–81 ms for bench1 in spot checks; the remainder is startup, exit,
  and variance on this shared VM.
- The original CLI's wall time varied widely between runs
  (2.7–24.6 s for bench1). The bench1 ratio is computed from the two
  medians and inherits that variance.

## Memory (peak RSS, median of 5)

| Collection | `@usebruno/cli` 1.16.0 | bru-rs |
|---|---|---|
| bench50 | 198,860 KiB | 9,104 KiB |
| bench1 | 119,968 KiB | 9,072 KiB |

## Install size

| Implementation | Size |
|---|---|
| `@usebruno/cli` 1.16.0 (`node_modules` after `npm install`) | 37,011,922 bytes |
| Node.js runtime (node binary only; required by the original, not included above) | 126,879,696 bytes |
| bru-rs release binary | 7,884,056 bytes |
