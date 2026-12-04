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
...[truncated 11014 chars]