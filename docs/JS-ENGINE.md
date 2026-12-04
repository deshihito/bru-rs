# JS engine for bru-rs scripts

## Choice: rquickjs (QuickJS)

bru-rs executes Bruno scripts with **QuickJS**, through the `rquickjs`
crate (0.15.x, vendored QuickJS compiled by its sys crate). The pure-Rust
alternative, Boa, was rejected.

### Facts behind the choice

- bruno-js has two sandboxes (`ref-bruno/packages/bruno-js/src/sandbox/`):
  `node-vm` (Developer Mode) and `quickjs` (Safe Mode, via
  `quickjs-emscripten`). The **default runtime is QuickJS**: both
  `ScriptRuntime` and `TestRuntime` default `props.runtime` to `'quickjs'`,
  and `bru.isSafeMode()` returns `this.runtime === 'quickjs'`. Script
  compatibility in the wild is therefore primarily tested against QuickJS
  semantics, not V8/Node semantics.
- QuickJS implements ES2020 (classes, async/await, spread, optional
  chaining, template literals, `Promise`, `Map`/`Set`) — the language
  surface Bruno scripts use. It has no Node APIs, which matches the
  bruno-js Safe Mode surface: bruno-js itself shims `bru`, `req`, `res`,
  `test`, `console`, `require` and a small library set into the QuickJS
  context (see `sandbox/quickjs/shims/`), exactly the layer `src/jsrt.rs`
  re-implements in its JS prelude.
- Boa is an embeddable interpreter written in Rust, but it is not the
  engine bruno-js targets in either mode; its semantics and completeness
  differ from QuickJS in edge cases (and it offers no compatibility win —
  scripts are not written against Boa anywhere).
- Build check on this VM: `cargo +stable build` and `cargo +stable test`
  with `rquickjs = "0.15"` succeed (the bundled C QuickJS compiles with
  the system toolchain; first build of the dependency takes a few
  minutes, incremental builds are fast). Note: rquickjs 0.15 removed
  `Runtime::execute_pending_job`; `src/jsrt.rs` drives the job queue with
  `Ctx::drain_jobs` + `Runtime::is_job_pending` instead.

## Implementation shape

- `src/jsrt.rs` exposes `run_script(kind, source, scopes, request, response)`
  and exchanges all state with the JS side as JSON.
- The API surface (`bru`, `req`, `res`, callable `res(...)` with
  @usebruno/query path semantics, `test`, chai-compatible `expect`/`assert`,
  `console`, `require`) lives in the JS prelude
  `src/jsrt_prelude.js`, evaluated into a fresh QuickJS context per script.
- A 30 s interrupt deadline and a 256 MB memory limit bound each script.

## require() resolution table

Implemented in the prelude: `lodash` (subset: get/set/has/cloneDeep/
isEqual/merge/pick/omit/map/filter/find/groupBy/sortBy/uniq/chunk/string
cases, etc.), `moment` (subset: format with common tokens, add/subtract,
startOf/endOf, diff, unix, toISOString), `chai` ({expect, assert}),
`crypto-js` (MD5, SHA256, HmacSHA256, enc.Hex/Base64/Utf8/Latin1 —
verified against known test vectors), `uuid` (v4), `nanoid`, `buffer`
({Buffer}), `btoa`, `atob`, `path` (posix subset), `jsonwebtoken`
(decode only).

Globals provided without require: `Buffer`, `btoa`/`atob`, `moment`,
`CryptoJS`, `nanoid`, `_` (lodash), `process.env` (snapshot of the
process-env scope), `setTimeout`/`setInterval`/`clearTimeout`/
`clearInterval`, `queueMicrotask`.

## Explicitly unsupported (all fail loudly, never silently succeed)

- `bru.sendRequest(...)` and `bru.runRequest(...)` — throw
  `... is not supported by the bru-rs JS runtime`. Scripts cannot perform
  HTTP from inside the sandbox in this module.
- `bru.cookies` — its methods throw a not-supported error.
- Modules bundled by bruno-js but not implemented here — `axios`,
  `cheerio`, `xml2js`, `ajv`, `ajv-formats`, `tv4`, `node-fetch`,
  `xml-formatter`, `yaml`, `json-query` — and Node builtins (`crypto`,
  `fs`, `os`, `http`, ...) throw
  `Cannot find module '<name>': the module is bundled by bruno-js but is
  not supported by the bru-rs JS runtime`. Unknown modules throw the
  bruno-js-style `Cannot find module '<name>'`.
- Local file modules (`require('./x')`, absolute paths) throw an explicit
  error: the module contract (`ScriptScopes`) carries no collection path,
  so there is no base directory to resolve against.
- `expect(...).to.have.jsonSchema(...)` throws a not-supported error
  (ajv is not bundled). `CryptoJS.SHA512`, `CryptoJS.AES`, `CryptoJS.PBKDF2`,
  `CryptoJS.HmacMD5`, `uuid.v1`, `jsonwebtoken.sign/verify` likewise throw.
- `getCollectionName()` / `getCollectionPath()` / `bru.cwd()`: the module
  contract has no collection name/path fields, so these read the
  `__name__` / `__path__` keys of the collection-vars scope and return
  `undefined` when the integrator does not supply them.
- `res.getUrl()` returns `null` (the contract's `ScriptResponse` carries
  no request URL).

## Async limits

- Top-level `await`, async `test()` callbacks and promise-returning
  script bodies are supported; the host drives the QuickJS job queue
  until the script and all registered `test()`s settle.
- Timers are not real-time: `setTimeout`/`setInterval` callbacks and
  `bru.sleep(ms)` fire/resolve as soon as the job queue drains, without
  honouring the delay. `setInterval` fires once.
- A promise that never resolves and schedules no work makes
  `run_script` return an explicit `Err` ("script did not settle…")
  instead of hanging.
- Values stored in variable scopes must be JSON-representable; functions,
  symbols, bigints and circular references are dropped on extraction
  (bruno-js applies the same JSON cleaning to its results).
- Request headers cross the boundary as a JSON object, so duplicate
  header names collapse to the last value (bruno-js likewise models
  request headers as an object).
