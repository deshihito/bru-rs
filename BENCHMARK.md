# Benchmark

Same-condition comparison of bru-rs against the original Bruno CLI.

## Implementations

| Implementation | Version | Runtime |
|---|---|---|
| `@usebruno/cli` | 1.16.0 | Node.js v24.22.1 |
| bru-rs | 0.1.0 (commit ecf7076, release build) | single binary, no runtime |

## Fixture

Local collections run against a local echo server
(`tests/fixtures/echo_server.py`, Python 3.12.3, ThreadingHTTPServer on
127.0.0.1). The server returns immediately; it is not the bottleneck.

- `bench50`: 51 requests, 240 assertions. 43 GET `/echo` (5 assertions
  each), 5 POST `/echo` with JSON bodies (4 assertions each), 1
  bearer-auth request, 1 basic-auth request, 1 GET `/token`. All
  requests use environment variables from `environments/local.bru`
  (`baseUrl`, `who`, `apiToken`, `basicUser`, `basicPass`).
- `bench1`: the first GET `/echo` request of `bench50` alone
  (1 request, 5 assertions).

The fixture puts query parameters in the URL and does not use a
`query {}` block, because the two implementations differ on that block
(see `docs/SPEC.md`).

## Result equivalence (checked before timing)

| Collection | Exit code (both) | Requests passed | Assertions passed | Per-request status and assertion results |
|---|---|---|---|---|
| bench50 | 0 | 51 / 51 (both) | 240 / 240 (both) | identical |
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
| bench50 (51 requests) | 3,278.1 ms (min 3,181.6, max 4,008.6) | 2,114.3 ms (min 2,083.2, max 2,164.5) | 1.55x |
| bench1 (1 request) | 897.2 ms (min 748.5, max 1,065.6) | 3.7 ms (min 3.5, max 5.3) | 242x |

Notes:

- Wall clock includes process startup and exit. The original CLI's
  self-reported request-execution time was 2,151 ms for bench50 in a
  spot check; the remainder of its wall time is startup and exit.
- A previous measurement of the pre-JS-runtime build (commit 333336c)
  on the same fixture recorded 19,989.6 ms vs 1,069.8 ms for bench50.
  The original CLI's wall time varies widely between measurement
  sessions on this shared VM; the table above is the measurement of
  the final build.

## Memory (peak RSS, median of 5)

| Collection | `@usebruno/cli` 1.16.0 | bru-rs |
|---|---|---|
| bench50 | 200,212 KiB | 11,436 KiB |
| bench1 | 141,944 KiB | 11,652 KiB |

## Install size

| Implementation | Size |
|---|---|
| `@usebruno/cli` 1.16.0 (`node_modules` after `npm install`) | 37,011,921 bytes |
| Node.js runtime (node binary only; required by the original, not included above) | 126,879,696 bytes |
| bru-rs release binary | 11,445,600 bytes |
