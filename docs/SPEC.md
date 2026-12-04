# bru-rs SPEC — Bruno CLI ランナー (`bru run`) の Rust 移植仕様

対象: usebruno/bruno、CLI パッケージ `@usebruno/cli` v1.16.0
参照クローン: `ref-bruno/`（commit 0f3a393 時点）。根拠パスはすべて `ref-bruno/packages/` からの相対。
ライセンス: 本家 MIT → 移植側も MIT。バイナリ名 `bru`。

## 1. パッケージ構成（CLI に関係するもの）

実測 LOC（src のみ、テスト除外、概数）:

| パッケージ | LOC | 役割 |
|---|---|---|
| bruno-cli | 6,480 | CLI 本体。コマンド、ランナー、レポーター |
| bruno-lang | 5,744 | .bru 文法（v1/v2）。v2 が現行 |
| bruno-filestore | 6,209 | ファイル形式の読み書き。CLI は実際にはこちら経由でパースする（`@usebruno/filestore` の parseRequest / parseCollection）。中身は bruno-lang v2 の semantics と等価な変換 |
| bruno-common | 4,550 | 補間、ランナー集計、タグ判定など共通ロジック（TypeScript） |
| bruno-js | 13,752 | JS サンドボックス、`bru`/`req`/`res` オブジェクト、assert/test/vars ランタイム |
| bruno-requests | 9,163 | HTTP 実行（axios ラッパ）、認証ヘルパー、プロキシ、HTTP/2 |
| bruno-query | 204 | `res('body.path')` 形式のクエリ |
| bruno-schema | 735 | コレクション等のスキーマ検証 |

`bru run` の実行経路:
`bruno-cli/src/index.js`（yargs）→ `bruno-cli/src/commands/run.js`（ハンドラ全体）
→ `bruno-cli/src/utils/collection.js`（コレクション構築・実行順決定）
→ `bruno-cli/src/runner/run-single-request.js`（1件実行）
→ `bruno-cli/src/runner/prepare-request.js`（継承マージ・認証・ボディ構築）
→ `@usebruno/requests` の axios インスタンスで送信。
assert は `bruno-js/src/runtime/assert-runtime.js`、集計は `bruno-common/src/runner/runner-summary.ts`。

## 2. .bru 文法（リクエストファイル）

根拠: `bruno-lang/v2/src/bruToJson.js`（ohm-js 文法定義 L43–、semantics L379–）。

ファイルはブロックの列。ブロックは3種:

- 辞書ブロック: `名前 {` 〜 `}`、中身は `key: value` の行列
- テキストブロック: `名前 {` 〜 改行+`}`、中身は生テキスト
- 値としてのリスト: `key: [` 〜 `]`（複数行、要素は `[A-Za-z0-9_-]+`）

辞書ブロック共通の規則:

- キー: `:`・空白・改行を含まない文字列。前後に空白可
- クォートキー: `"key with spaces"` 可。 `\"` エスケープ可
- 行頭 `~` 付きのキーは **disabled**（`enabled: false`）。クォートキーは `~"key"` の形
- 値: 行末まで（trim される）。複数行テキストは `'''` 〜 `'''`（前後空白4文字分を各行から除去する outdent 処理あり、末尾に `@contentType(...)` を付けられる）
- アノテーション: ペアの直前に `@名前` または `@名前(引数)` の行を置ける（description 等に使われる）。実行にはほぼ無関係

### 2.1 ブロック種別一覧

| ブロック | 種別 | 変換先 |
|---|---|---|
| `meta` | 辞書 | `meta {name, type, seq, tags}`。seq 欠落時は 1、type 欠落時は `http` |
| `get` `post` `put` `delete` `patch` `options` `head` `connect` `trace` `http` | 辞書 | `http {method, url, body, auth, ...}`。`http` の場合 method は辞書内の `method:` キー |
| `headers` | 辞書 | ヘッダ一覧（name/value/enabled） |
| `metadata` | 辞書 | gRPC メタデータ |
| `query` | 辞書 | クエリパラメータ（type=query） |
| `params:query` | 辞書 | 同上 |
| `params:path` | 辞書 | パスパラメータ（type=path） |
| `auth:basic` | 辞書 | username / password |
| `auth:bearer` | 辞書 | token |
| `auth:digest` | 辞書 | username / password |
| `auth:ntlm` | 辞書 | username / password / domain |
| `auth:awsv4` | 辞書 | accessKeyId / secretAccessKey / sessionToken / service / region / profileName |
| `auth:oauth1` | 辞書 | consumer_key 等（snake_case キー） |
| `auth:oauth2` | 辞書 | grant_type で形が変わる（password / authorization_code / client_credentials / implicit） |
| `auth:wsse` | 辞書 | username / password |
| `auth:apikey` | 辞書 | key / value / placement（header \| queryparams） |
| `auth:akamai-edgegrid` | 辞書 | accessToken 等 |
| `auth:oauth2:additional_params:*` | 辞書 | OAuth2 追加パラメータ（headers / queryparams / body × auth_req / access_token_req / refresh_token_req） |
| `body:json` `body:text` `body:xml` `body:sparql` | テキスト | outdent 済み文字列 |
| `body` | テキスト | json として扱われ、http の body モードも json になる |
| `body:graphql` / `body:graphql:vars` | テキスト | graphql.query / graphql.variables |
| `body:form-urlencoded` | 辞書 | キー/値リスト |
| `body:multipart-form` | 辞書 | キー/値リスト。値が `@file(path1\|path2)` ならファイルパート、`@contentType(...)` 末尾注記可 |
| `body:file` | 辞書 | `file: @file(path) @contentType(...)` 形式 |
| `body:grpc` / `body:ws` | 辞書 | name / content（ws は type / selected も） |
| `vars:pre-request` | 辞書 | リクエスト変数。名前が `@` 始まりなら local |
| `vars:post-response` | 辞書 | 値は JS 式（後述）。`@` 始まりは local |
| `assert` | 辞書（専用文法） | キーは空白を含むことができる（`:` で分割）。値は「演算子＋右辺」文字列 |
| `script:pre-request` / `script:post-response` | テキスト | JS ソース |
| `script:grpc:*` | テキスト | gRPC 用 JS |
| `tests` | テキスト | JS ソース |
| `docs` | テキスト | ドキュメント文字列 |
| `settings` | 辞書 | encodeUrl / timeout（数値 or `inherit`、欠落時 0）/ followRedirects / maxRedirects / forwardAuthorizationHeader / keepAliveInterval / omitHeaders |
| `example` | テキスト | 実行無関係 |
| `grpc` / `ws` | 辞書 | gRPC / WebSocket リクエスト定義。**CLI では実行対象外**（後述） |

### 2.2 パース後のリクエストモデル

根拠: `bruno-cli/src/utils/bru.js` の `bruToJson` 変換。

```
item = {
  type: 'http-request' | 'graphql-request' | 'grpc-request' | 'ws-request',  // meta.type から
  name: meta.name,
  seq: Number(meta.seq) | 1,
  tags: meta.tags | [],
  settings: {...},
  request: {
    method: http.method を大文字化,
    url: http.url,
    headers: [{name, value, enabled}],
    params: [{name, value, enabled, type: 'query'|'path'}],
    auth: { mode: http.auth | 'none', basic?, bearer?, ... },
    body: { mode: http.body | 'none', json?, text?, xml?, sparql?,
            formUrlEncoded?, multipartForm?, file?, graphql? },
    vars: { req: [...], res: [...] },
    assertions: [{name, value, enabled}],
    script: { req?, res? },
    tests: string
  }
}
```

### 2.3 コレクションファイル

- `bruno.json`（コレクションルート必須）: `{version, name, type: 'collection', proxy?, scripts?, clientCertificates?, presets?}`。根拠: `bruno-tests/collection/bruno.json`、`bruno-cli/src/utils/collection.js` L17–27
- `collection.bru`: コレクション全体への継承元。ブロックは `meta {type: collection}`、`headers`、`auth {mode: ...}`、`auth:*`、`vars:pre-request`、`vars:post-response`、`script:pre-request`、`script:post-response`、`docs`。根拠: `bruno-lang/v2/src/collectionBruToJson.js`、`bruno-cli/src/utils/bru.js` の `collectionBruToJson`
- `folder.bru`: フォルダ単位の継承元。形式は collection.bru と同じ＋ `meta {name, seq}`
- 継承マージ（根拠: `bruno-cli/src/runner/prepare-request.js` L16–30、`bruno-cli/src/utils/collection.js` の mergeHeaders / mergeScripts / mergeVars / mergeAuth）:
  - ヘッダ: コレクション→フォルダ（外側から内側）→リクエストの順にマージ。同名は内側が優先
  - 変数: 同様にマージ
  - 認証: リクエストの `auth.mode` が `inherit` のとき、最も近い祖先の認証を使う
  - スクリプト: `scripts.flow`（既定 `sandwich`）に従い前後へ連結

## 3. コレクション探索と実行順序

根拠: `bruno-cli/src/utils/collection.js`（createCollectionJsonFromPathname L41–、getCallStack L554–）。

- カレントディレクトリがコレクションルートであることが前提。`bruno.json` がなければ終了コード 4（`ERROR_NOT_IN_COLLECTION`、L45）
- フォルダは `sortByNameThenSequence`（名前→seq）でソート、フォルダ内のリクエストは **seq 昇順**
- 引数なし: `./` 全体を再帰実行
- 引数がファイル: その1件のみ。フォルダ: 直下のリクエストのみ、`-r` で再帰
- `meta.type` が grpc / ws のリクエストは CLI では対象外として除外し、最後に `Ignored N request(s). WebSocket and gRPC requests are not supported in CLI` と表示

## 4. 環境と変数

### 4.1 環境ファイル

`environments/<名前>.bru`。文法は `bruno-lang/v2/src/envToJson.js`:

- `vars { key: value ... }` — 通常変数
- `vars:secret [ name1, name2 ]` — 秘密変数の**名前だけ**を宣言。値

<!-- 編集注記: 本 SPEC は初回インポート時点で §4.2 以降が欠落している（§5〜§8 は未記載）。実装は ref-bruno のソースを直接の根拠としており、実機突き合わせで確定した差異は以下の §9 に集約する。 -->

## 9. 既知の差異（本家 v1.16.0 実機突き合わせ、2026-12-04）

突き合わせ条件: `@usebruno/cli` v1.16.0（npm 一時導入）と bru-rs を、同一のフィクスチャコレクション（`tests/fixtures/collection`、ローカル echo サーバー `tests/fixtures/echo_server.py`）で実行し、終了コード・リクエスト毎の成否・assert 結果・JSON レポートを比較した。再現テストは `tests/integration.rs`。

### 9.1 本家のバグを再現していないもの（意図された挙動側に倒した）

1. **`query {}` ブロックのパラメータを本家は送信しない。** v1.16.0 の CLI は query ブロックをパースして補間までするが、URL へ付加するコードが存在しない（`bruno-cli/src/runner/prepare-request.js` に適用箇所なし）。bru-rs は付加する。フィクスチャ 01-get-echo の `res.body.query.extra` は本家のみ fail する（本家 3 件 fail / bru-rs 2 件 fail の差分はこの 1 件のみ）。
2. **`params:path` / `params:query` ブロックを本家は受理できない。** v1.16.0 同梱の `@usebruno/lang` 0.12.0 では文法規則 `params` が `BruFile` から到達不能で、フォルダ再帰実行では全体がパースエラーで異常終了し、単体指定では対象リクエストが failed になる。bru-rs は ref-bruno（新しめ）の文法に従い受理し、パスパラメータ置換とクエリ付加を行う（フィクスチャは `tests/fixtures/divergence/04-path-param.bru` に分離）。

### 9.2 形式・集計の差異（実測で確定）

3. **JSON レポートの summary 集計。** bru-rs は bruno-common の `getRunnerSummary` 準拠（§1 の指定どおり）で、assert 失敗を `failedRequests` に計上し 18 フィールドを出す。v1.16.0 CLI 自身の `printRunSummary` は、assert/test を持つリクエストは assert が失敗しても `passedRequests` に数え（failed になるのは「エラーかつ assert/test なし」の場合のみ）、9 フィールドのみを出す。終了コードは両者とも失敗時 1 で一致。result エントリは bru-rs が追加フィールド（`name` / `path` / `status` / `runDuration`、response の `duration` / `size` / `httpVersion` / `url`、request の `data`）を持つが、本家にある核フィールド（`summary` / `results`、request の method/url/headers、response の status/statusText/headers/data/responseTime、`assertionResults` のキー一式、error、test.filename、suitename、testResults）は同一。
4. **JavaScript の扱い。** 本家は script/tests を実行する。bru-rs v1 は自前の `script:pre-request` / `script:post-response` / `tests` を持つリクエストを実行せず、stderr に `[bru-rs] note: ... JavaScript is not supported in v1` と明示して集計から除外する。継承（collection/folder）スクリプトについては note のみ出し、リクエストは実行する。

### 9.3 一致を確認したもの

5. **フォーム値の型。** form-urlencoded の値は文字列として扱われ、`res.body.form.count: eq 3`（数値）は本家・bru-rs ともに fail する（chai の厳密等価 `expected '3' to equal 3`、文面まで一致）。
6. GET/POST（JSON・フォーム）、headers、bearer/basic 認証、環境変数と `{{var}}` 補間、宣言的 assert の成功系・失敗系、`vars:post-response` の連鎖は、リクエスト毎の成否と assert 結果が本家と一致した。

### 9.5 トランスポート層（2026-12-04 追加、根拠は ref-bruno ソース）

実装: `src/runner.rs` の `Executor`（クライアントは設定署名ごとにキャッシュし Cookie jar を共有）。

- **Cookie**: ref-bruno の jar はモジュール単位でプロセス全体に保持（`bruno-requests/src/cookies/index.ts` の tough-cookie jar、`run-single-request.js` の `saveCookies` / 送信前マージ）。bru-rs は run 全体で 1 つの reqwest jar を共有し、`--disable-cookies` で無効化。実測: Set-Cookie 2 件が次リクエストで `session=abc123; pref=dark` として送信される（`tests/fixtures/transport-collection` 20/21）。差異: 本家は手書き `Cookie` ヘッダーと jar を名前単位でマージする（jar 側が勝つ）が、reqwest は手書きヘッダーがある場合 jar を付けない。
- **突き合わせ上の注意**: npm 公開の `@usebruno/cli@1.16.0` は ref-bruno（bruno-cli package.json も 1.16.0）より古いコードで、Cookie 実装自体を持たない（実測で Cookie を送信しないことを確認）。Cookie の正は ref-bruno ソースとし、npm 版とは意図的に異なる。GraphQL は npm 版と完全一致（22/23 の assert が本家でも全 pass）。
- **プロキシ**: bruno.json `proxy`（旧形式 `enabled/protocol/hostname/port/auth/bypassProxy` と新形式 `{disabled, inherit, config}` の両対応、`transformProxyConfig` 準拠）。`enabled:true` はコレクション設定、`false` は無効、`'global'`/inherit はシステムプロキシ（環境変数 `http_proxy||HTTP_PROXY||all_proxy||ALL_PROXY` 等、OS 検出は対象外）。`--noproxy` は全て無効化。bypass は proxy-from-env 意味論。実測: ローカルプロキシ経由（X-Proxied 付与）・`--noproxy`・bypassProxy を統合テストで確認。
- **mTLS**: bruno.json `clientCertificates.certs`（domain は `^https://` + domain の正規表現、`*` 可、無効化フラグ対応）と `--client-cert-config`（JSON `{enabled, certs}` を bruno.json 側へ追加、ファイル無しは終了コード 5、JSON 不正は 10）。cert/key は PEM 連結で `Identity::from_pem`、pfx は reqwest rustls に PKCS#12 パーサが無いため openssl CLI で PEM 変換してから構築（openssl が無い環境ではエラー表示して証明書なしで続行、本家の読み込み失敗時の挙動に合わせる）。実測: 自己署名 CA + クライアント認証必須 TLS サーバーで、証明書ありは 200・なしはハンドシェイク失敗を確認（統合テスト `mtls_client_certificate_is_presented`、pfx と --client-cert-config は手動実測）。
- **HTTP/2**: `--http-version http1|http2|auto` と `--http2`（= http2）。優先順位は CLI > bruno.json `http.version` > http1（`resolveHttpVersion`）。http2 は reqwest の prior-knowledge（クリアテキストは h2c、本家の強制 http2 と同じく ALPN を経ない）、auto は ALPN ネゴシエーション（https のみ、失敗時 http/1.1）。差異: 本家 auto は ALPN プローブ結果を origin 単位で 10 分キャッシュするが reqwest は接続ごとにネゴシエーションする。本家 http1 は ALPN で h2 のみ提示された場合の扱い等、専用トランスポート（`bruno-requests/src/utils/http2/`）の細部は再現しない。
- **リダイレクト**: settings の followRedirects（既定 true）/ maxRedirects（既定 5、負値・不正は 5、followRedirects=false で 0）を reqwest の Policy に配線済み。差異: 本家は cross-host リダイレクトでも Authorization を転送する設定（forwardAuthorizationHeader、既定 true）を持つが、reqwest は機密ヘッダーを落とすため再現しない。
- **その他配線**: settings.encodeUrl（bruno-common の encodeUrl: パスは decode→encodeURIComponent、クエリは内容無差別に encodeURIComponent で二重エンコードあり、`#` はデータ扱い）、settings.timeout（0 は無制限）、スキーム無し URL への `http://` 補完、`--ignore-truststore`（--cacert と併用時に組み込みルートを無効化）、`--verbose`（リクエスト/レスポンスのヘッダーを stderr に出力）。
- **GraphQL**: `body:graphql` + `body:graphql:vars` を `{query, variables}` で送信。vars 無しは `variables: {}`（本家 prepare-request の既定 `'{}'`）、補間後の JSON パース失敗は本家同様リクエストエラー（`Failed to parse GraphQL variables: ...`）。meta.type が graphql のリクエストも対象。
- **ファイル送信**: `body:file` の `@file` 解決（コレクションルート相対）と `@contentType` のヘッダー反映（本家は file エントリの contentType を無条件に設定）、multipart の `@file(...)` パートの実ファイル送信と `@contentType` 反映、テキストパートの contentType も反映。

### 9.4 突き合わせで見つけて直した実装側の不具合

7. **辞書ブロックの誤判定。** パーサが `body:` 前缀のブロックを一律テキストブロックとして扱い、`body:form-urlencoded` / `body:multipart-form`（辞書ブロック）のペアが読めず、フォームボディが空で送信されていた。テキストブロックを文法どおりの列挙（body, body:json, body:text, body:xml, body:sparql, body:graphql, body:graphql:vars 等）に修正した。