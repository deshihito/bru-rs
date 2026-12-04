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
- `vars:secret [ name1, name2 ]` — 秘密変数の**名前だけ**を宣言。値はファイルに書かれず、パース結果では値 `''`（空文字列）になる（`envToJson.js` の `mapArrayListToKeyValPairs`）。実値の供給は `--env-var` 等の実行時注入による。名前の先頭に `~` を付けると disabled
- `vars:externalsecrets:<名前> { ... }` — 外部シークレットストア参照。v1 実装対象外
- `extends <環境名>` — 環境継承。本家は `--env` 指定時に extends チェーンを解決し、祖先の変数を下位に敷く（`bruno-cli/src/utils/environment.js` の `resolveEnvironmentInheritance`）。`--env-file` 指定時は解決しない。v1 実装は extends を無視する
- 同名変数は後勝ち。ただし secret は通常変数より優先される（`bruno-common/src/utils/environment-variables.ts` の `toVariablesMap`）
- 実装注記: bru-rs v1 は秘密変数の名前を変数マップに入れないため、`{{名前}}` は未解決のまま残る（本家は空文字列に解決する）。コード読みで確認した差異で、実機突き合わせは未実施

### 4.2 変数の優先順位と補間

根拠: `bruno-cli/src/runner/interpolate-vars.js`（`combinedVars` の合成順）、`bruno-common/src/interpolate/index.ts`、`bruno-cli/src/commands/run.js`（環境の読み込み順）。

補間対象文字列での解決順（高い順）:

1. ランタイム変数（`vars:post-response` で設定されたもの。実行中のみ保持される）
2. リクエスト変数（`vars:pre-request`、§2.3 の継承マージ後）
3. フォルダ変数
4. 環境変数（`--env` / `--env-file` / デフォルト環境）
5. コレクション変数（`collection.bru` の `vars:pre-request`）
6. グローバル環境変数（本家のみ。v1 未対応）

- `{{process.env.NAME}}` は上記とは別の名前空間で、プロセス環境から引く。プロセス環境は実環境変数にコレクション直下の `.env` を重ねたもので、`.env` 側が優先する（本家・実装とも）
- 環境の読み込み順（本家）: `--env-file` →（`--env` / `--env-file` どちらの指定も無い場合のみ `bruno.json` の `presets.defaultEnvironment`）→ `--env`（`--env-file` の変数を上書き）→ `--env-var`（最後に上書き）。v1 実装はデフォルト環境のフォールバックを持たない
- 環境変数の値は、まず `process.env` に対してだけ補間されてから全体の解決に使われる
- 補間規則: 未解決の `{{...}}` はそのまま残る。解決された値の中に `{{...}}` を含む場合は再帰的に解決される（実装の再帰深度上限は 10）。`{{$guid}}` 等のモック関数（bruno-common の faker 関数）は本家のみで、v1 未対応

<!-- 編集注記: §4.2〜§8 は 2026-12-04 に src/ 実装と ref-bruno のソースを根拠として補完した。実機突き合わせで確定した差異は §9 に集約する。 -->

## 5. CLI

根拠: `bruno-cli/src/index.js`、`bruno-cli/src/commands/run.js`（yargs builder と handler）、`bruno-cli/src/constants.js`、実装 `src/main.rs`。

### 5.1 コマンド構成

- 本家のコマンドは `run` / `import` / `docs` の3つ（`bruno-cli/src/commands/`）。bru-rs v1 が実装するのは `run` のみで、未知のコマンドは使い方を表示して終了コード 255 で終わる
- 引数なしの場合は `Bru CLI {version}` と使い方を表示する

### 5.2 `bru run` のオプション

| オプション | 意味 | v1 実装 |
|---|---|---|
| `paths...` | 実行対象のファイル/フォルダ（省略時は `./` 全体を再帰実行） | 実装（§3） |
| `-r`, `--recursive` | フォルダ配下を再帰実行 | 実装 |
| `--env <名前>` | `environments/<名前>.bru` を使う | 実装 |
| `--env-file <パス>` | 任意の環境ファイル（本家は `.json` / `.yml` も可） | 実装（`.bru` のみ） |
| `--env-var <name=value>` | 環境変数の上書き（繰り返し可） | 実装 |
| `-o`, `--output <パス>` | レポートの出力先（形式は `--format` で指定） | 実装 |
| `-f`, `--format <形式>` | `json`（既定）/ `junit` / `html` | 実装（html は §8.4） |
| `--reporter-json <パス>` / `--reporter-junit <パス>` / `--reporter-html <パス>` | 形式別の出力先 | 実装（html は §8.4） |
| `--insecure` | TLS 検証を無効化 | 実装 |
| `--cacert <パス>` | 検証用の CA 証明書（PEM） | 実装（§6.6） |
| `--bail` | 失敗したリクエストで実行を打ち切り、残りを skipped にする | 実装 |
| `--tests-only` | test または有効な assert を持つリクエストのみ実行 | 実装（判定方法は下記） |
| `--delay <ms>` | リクエスト間の待ち時間 | 実装（§8.1 の注記あり） |
| `--tags <a,b>` / `--exclude-tags <a,b>` | 実効タグでの絞り込み | 実装（下記） |
| `--sandbox <モード>` | JS サンドボックス選択 | 値を受け取るのみ（JS を実行しないため無効） |
| `--ignore-truststore` / `--disable-cookies` / `--verbose` / `--noproxy` | 信頼ストア / Cookie / 詳細出力 / プロキシの制御 | フラグとして受理するのみ（§6.6） |
| `--global-env` / `--global-env-var` / `--workspace-path` / `--client-cert-config` / `--http-version` | グローバル環境、クライアント証明書、HTTP バージョン | 値を読み捨て、note を出して無視 |
| `--http2` / `--cache-modules` / `--experimental-cache-modules` / `--cache-ssl-session` / `--reporter-skip-*` | 同上 | note を出して無視 |

- 未知のオプションはエラーとして終了コード 255 で終わる（本家は yargs の strict モード）
- `--tests-only` の判定: 本家はコメントと文字列リテラルを除去した上で、独立した `test(` 呼び出しがあるかを見る（`bruno-cli/src/utils/request.js` の `hasExecutableTestInScript`）。実装は `test(` の単純な含有判定で代用している
- タグ判定: 実効タグはリクエスト自身のタグ＋祖先フォルダのタグ（フォルダの `meta.tags`）。include は OR 条件、exclude は1つでも当たれば除外（`bruno-common/src/tags/index.ts` の `isRequestTagsIncluded`）

### 5.3 終了コード

根拠: `bruno-cli/src/constants.js` の `EXIT_STATUS`。

| コード | 意味 | v1 で使用 |
|---|---|---|
| 0 | 全て成功 | ○ |
| 1 | `ERROR_FAILED_COLLECTION` — assert / test / リクエストのいずれかが失敗 | ○ |
| 2 | `ERROR_MISSING_OUTPUT_DIR` — レポート出力先ディレクトリが存在しない | ○ |
| 3 | `ERROR_INFINITE_LOOP` — JS のジャンプループ検出 | JS 未対応のため不使用 |
| 4 | `ERROR_NOT_IN_COLLECTION` — コレクションルートでない | ○ |
| 5 | `ERROR_FILE_NOT_FOUND` — 指定パスが存在しない | ○ |
| 6 | `ERROR_ENV_NOT_FOUND` — 環境ファイルが存在しない | ○ |
| 7 | `ERROR_MALFORMED_ENV_OVERRIDE` — env 上書きの型不正 | CLI 引数は常に文字列のため不使用 |
| 8 | `ERROR_INCORRECT_ENV_OVERRIDE` — `--env-var` が `name=value` 形式でない | ○ |
| 9 | `ERROR_INCORRECT_OUTPUT_FORMAT` — `--format` が json/junit/html 以外 | ○ |
| 10 | `ERROR_INVALID_FILE` — 環境ファイルのパース失敗 | ○ |
| 11–13 | ワークスペース / グローバル環境が見つからない | グローバル環境未対応のため不使用 |
| 255 | `ERROR_GENERIC` — その他（引数エラー、レポート書き込み失敗等） | ○ |

## 6. リクエスト準備と実行

根拠: `bruno-cli/src/runner/prepare-request.js`、`bruno-cli/src/runner/run-single-request.js`、実装 `src/runner.rs`。

### 6.1 実行フロー

1件ごとに、継承マージ（§2.3）→ 補間（§4.2）→ 送信 → `vars:post-response` 評価（§7.3）→ assert 評価（§7.1）→ 結果記録、の順で処理する。本家はこの前後に JS スクリプト実行が入る（§7.4）。送信に失敗したリクエストは error として記録し、実行は後続へ継続する（`--bail` 時を除く）。

### 6.2 URL 構築

- URL を補間した後、本家はスキームが無ければ `http://` を補う。実装注記: v1 はスキーム無しの URL を `Invalid URL` エラーにする（コード読みで確認）
- パスパラメータ（type=path）: 本家はパスセグメント単位で置換し、値が空または未設定のパラメータは `:名前` のまま残す。OData 形式（`Entity('key')` 等）のセグメント内置換にも対応する。実装は URL 文字列全体への単純置換で、空値でも置換する
- クエリパラメータ: 実装は params の type=query を URL に付加する（`query {}` ブロック分を含む。本家との差異は §9.1）。apikey 認証が queryparams 配置の場合もここに加わる（本家は `searchParams.set` で同名を置換、実装は追加する）

### 6.3 ヘッダ

§2.3 のマージに加えて、disabled なエントリは同名ヘッダを取り除く（後段で有効な同名エントリがあれば復活する）。同名判定は名前の完全一致で、出力順は初出順（実装 `src/runner.rs` の `merge_headers`）。

### 6.4 認証

根拠: `prepare-request.js` の認証構築。認証値も補間対象。

| mode | 本家の処理 | v1 実装 |
|---|---|---|
| `basic` | `Authorization: Basic base64(username:password)` | 実装 |
| `bearer` | `Authorization: Bearer {token}` | 実装 |
| `apikey` | placement=header ならその名前のヘッダ、queryparams なら URL クエリ（§6.2） | 実装 |
| `digest` | 401 チャレンジへの応答として資格情報を送る | note を出して無認証で送信 |
| `ntlm` / `awsv4` / `oauth1` / `oauth2` / `wsse` / `akamai-edgegrid` | 各種 config を構築し `bruno-requests` 側で処理 | 同上（未対応） |

- `inherit` の解決は §2.3 のとおり（最も近い祖先の認証を使う）

### 6.5 ボディ

根拠: `prepare-request.js` のボディ構築。ユーザーが `headers` で Content-Type を定義している場合は既定値を付けない。

| mode | 送信内容 | 既定 Content-Type |
|---|---|---|
| `json` | 補間後のテキスト。本家はコメント除去（decomment）してから送り、空の場合はボディなし扱いで Content-Type も付けない | `application/json` |
| `text` / `xml` / `sparql` | 補間後のテキスト | `text/plain` / `application/xml` / `application/sparql-query` |
| `formUrlEncoded` | enabled なペアのみを urlencoded 形式で。値は文字列として扱われる（§9.3 の 5） | `application/x-www-form-urlencoded` |
| `multipartForm` | enabled なペアのみ。`@file(...)` はファイルパート（相対パスはコレクションルート基準）、`@contentType(...)` 注記がパートの Content-Type になる | `multipart/form-data`（境界付きの値は HTTP ライブラリが付加） |
| `file` | selected なエントリのファイル内容 | エントリの `@contentType(...)`、無ければ `application/octet-stream` |
| `graphql` | `{query, variables}` の JSON。variables は補間後に JSON として解釈される | `application/json` |
| `none` | ボディなし。本家は `content-type: null` を明示して HTTP ライブラリの既定付加を抑止する | — |

- レポート上の `request.data`: json はパースした値（パースできない場合は文字列）、フォームは urlencoded 文字列、その他テキスト系は文字列になる

### 6.6 設定と接続

- `settings.timeout`: 0 または欠落で無制限。`inherit` は既定（無制限）に帰着する。実装は正の値のみを適用する
- `settings.followRedirects`: 既定 true。`settings.maxRedirects`: 既定 5（`bruno-common` の `DEFAULT_MAX_REDIRECTS`）
- `settings.encodeUrl`: 本家は真の場合に URL をエンコードする。実装はパースのみで未適用
- `--cacert`: 本家はファイルが存在しない場合は警告して続行し、`--insecure` 同時指定時は cacert を無視する旨を表示する。実装は読み込み失敗時に warning を出して続行する
- プロキシ（`bruno.json` の `proxy`、システムプロキシ）と Cookie の自動保存は v1 未対応（`--noproxy` / `--disable-cookies` は受理のみ）

### 6.7 レスポンスとエラー

- レスポンスからは status / statusText / headers / data / responseTime（ms）/ size（バイト数）を記録する。data は Content-Type に `json` を含む場合に JSON パースし、失敗すれば文字列のままにする
- 送信エラー時はそのリクエストを error とし、エラーメッセージを記録して実行を続ける

## 7. assert と宣言的評価（JS の壁）

根拠: `bruno-js/src/runtime/assert-runtime.js`、実装 `src/assert.rs`。

### 7.1 assert の評価

- 演算子は28種: `eq` `neq` `gt` `gte` `lt` `lte` `in` `notIn` `contains` `notContains` `length` `matches` `notMatches` `startsWith` `endsWith` `between` と、単項の `isEmpty` `isNotEmpty` `isNull` `isUndefined` `isDefined` `isTruthy` `isFalsy` `isJson` `isNumber` `isString` `isBoolean` `isArray`
- 右辺の型付け: `true` / `false` / `null` / `undefined` リテラル、引用符付き文字列、数値、それ以外は（補間後の）文字列として解釈される。`in` / `notIn` の右辺はカンマ区切りのリスト、`between` は「下限, 上限」
- 比較は chai 準拠の厳密等価（§9.3 の 5）。`isTruthy` / `isFalsy` は chai の `.true` / `.false` と同じく、真理値そのものとの一致を見る
- 無効化（`~`）された assert は評価しない

### 7.2 LHS で評価できる式

本家は LHS を JS として評価する。v1 の評価器（`src/assert.rs`）が扱えるのは次の範囲で、それ以外の式（関数呼び出し、演算など）は JS が必要なため、その assert は fail になり理由が `error` に入る:

- `res.status` / `res.statusText` / `res.responseTime` / `res.body` / `res.body.<パス>` / `res.headers` / `res.headers.<名前>` / `req.method` / `req.url`
- `$res.〜`（`res` の別名）、裸の変数名、末尾の `.toString()`
- パスは `.a.b`、`[0]`、`["key"]` の形式

### 7.3 `vars:post-response`

- 値は §7.2 と同じ評価器で評価され、型付きのままランタイム変数として後続リクエストに引き継がれる（§4.2 の優先順位 1）
- 評価できない式のエントリは無視される。本家 CLI でも評価エラーは実行結果に表面化しない

### 7.4 JS の壁（v1 の範囲）

- `script:pre-request` / `script:post-response` / `tests` を自前で持つリクエストは実行しない。継承スクリプトについては note のみ出して実行する（いずれも §9.2 の 4）
- `bru.*` API、`bru.runRequest` によるジャンプ、`bru.runner.stopExecution` は未対応（本家の終了コード 3 はこのジャンプループ検出用）

## 8. レポーターと出力

根拠: `bruno-cli/src/commands/run.js` の `printRunSummary`、`bruno-common/src/runner/runner-summary.ts`、`bruno-cli/src/reporters/junit.js`、実装 `src/report.rs`。

### 8.1 コンソール出力

- リクエスト毎に `{相対パス（拡張子を除く）} ({status} {statusText}) - {responseTime} ms` を1行出す。エラー時は `{パス} ({エラーメッセージ})`
- assert 結果は `Assertions` 見出しの下に `   ✓ {lhs}: {rhs}` / `   ✕ {lhs}: {rhs}` の行で出し、fail 時は続けてエラー文を出す
- 実行後に集計表（`📊 Execution Summary`、Metric / Result の2列。行は Status（`✓ PASS` / `✗ FAIL`）、Requests、Tests、Assertions、Duration (ms)）と `Ran all requests - {合計} ms` を出す。Requests セルは `N (x Passed, y Failed, z Skipped, w Skipped (Bail))` の形で、該当する分だけを並べる
- 対象が0件なら `No requests found`。grpc / ws の除外がある場合は §3 の Ignored 表示が付く
- 本家は chalk で色付けする。実装は色なし（✓ / ✕ 等の記号は同じ）
- `--delay` が数値でない場合の注意は、本家は2件目以降のリクエスト前に毎回 stdout へ出す。実装は実行前に1回だけ stderr へ出す

### 8.2 JSON レポート

- 構造は `{summary, results}` で、インデント2で書き出す
- `summary` は `getRunnerSummary` の18フィールド: totalRequests / passedRequests / failedRequests / errorRequests / skippedRequests / skippedByBail / totalAssertions / passedAssertions / failedAssertions / totalTests / passedTests / failedTests / totalPreRequestTests / passedPreRequestTests / failedPreRequestTests / totalPostResponseTests / passedPostResponseTests / failedPostResponseTests。集計規則は「assert か test が1つでも失敗したリクエストは failed、失敗がなく status が error のリクエストは error、それ以外は passed、skipped は別枠」。v1.16.0 パッケージ同梱版との集計差異は §9.2 の 3
- `results[]` のエントリ: `test {filename}`、`request {method, url, headers, data}`、`response {status, statusText, httpVersion, headers, data, url, responseTime, duration, size}`、`error`、`status`（pass / error / skipped）、`assertionResults[] {uid, lhsExpr, rhsExpr, rhsOperand, operator, status, error?}`、`testResults` / `preRequestTestResults` / `postResponseTestResults`（v1 では常に空）、`runDuration`、`suitename`、`name`、`path`
- skipped なエントリは response が縮小形（status は文字列 `'skipped'`、data は null、responseTime は 0）になり、`skipped` と `skipReason` を持つ
- `uid` は本家では nanoid。実装も21文字の同形式の文字列を生成する（値そのものは一致しない）

### 8.3 JUnit レポート

- 構造は `testsuites > testsuite`（リクエスト毎）。testsuite の属性は name / file / errors / failures / skipped / tests / timestamp / hostname / time
- assert 毎に testcase を作り、name は `{lhsExpr} {rhsExpr}`、time は runDuration をその suite のテスト件数で割った値。fail の場合は `failure` 要素にエラー文が入る。JS の test 結果も本家では testcase になる（v1 では常に対象なし）
- エラーのリクエストは tests=1 として、`Test suite has no errors` という testcase に `error` 要素が入る
- skipped のリクエストは `skipped` 要素を持ち、bail による場合はメッセージが `Request skipped due to bail` になる

### 8.4 HTML レポート

本家は `bruno-cli/src/reporters/html.js` が生成する。v1 未実装で、`--reporter-html` または `-f html` を指定すると note を出してその形式だけをスキップする（終了コードには影響しない）。

### 8.5 出力先

レポートの出力先ディレクトリが存在しない場合は終了コード 2 で終了する。書き込みに成功すると `Wrote {format} results to {path}` を表示する。

### 8.6 未確認事項

以下は ref-bruno のコードと実装の突き合わせだけでは確定できなかったもの:

- JUnit 出力のバイト単位の一致（XML の整形・属性順）。§9 の実機突き合わせ対象は JSON レポートまで
- コンソール出力の色付け条件（本家 chalk の TTY 判定）と、行単位の完全な一致
- 本家 yargs の引数エラー（未知オプション、値の不足）時の終了コード。実装は 255
- `vars` の `@` ローカル変数について、本家での有効範囲（同一リクエスト内のみか、後続リクエストへの引き継ぎ可否）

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