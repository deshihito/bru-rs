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
- 実装: bru-rs は秘密変数の名前を値 `"null"`（文字列）で変数マップに入れる（`~` 付きの disabled な secret は入れない）。`--env-var` で実値を注入できる。npm 公開版 v1.16.0 では秘密変数が全補間箇所で文字列 `null` になる実測結果があり、2026-12-05 のユーザー判断で公開版側に寄せた（ref-bruno の `envToJson.js` L137/168 は値 `''`。§9.1 の 3）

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
- 環境の読み込み順（本家）: `--env-file` →（`--env` / `--env-file` どちらの指定も無い場合のみ `bruno.json` の `presets.defaultEnvironment`）→ `--env`（`--env-file` の変数を上書き）→ `--env-var`（最後に上書き）。実装もデフォルト環境フォールバックを持つ（run.js L468–502 準拠: 名前が bare file name でない場合は警告して無視、ファイルが無い場合は警告して続行、読み込めた場合は `Using default environment: {名前}` を表示）
- 環境変数の値は、まず `process.env` に対してだけ補間されてから全体の解決に使われる
- 補間規則: 未解決の `{{...}}` はそのまま残る。解決された値の中に `{{...}}` を含む場合は再帰的に解決される（実装の再帰深度上限は 10）。`{{$guid}}` 等のモック関数（bruno-common の faker 関数）は本家のみで、v1 未対応

<!-- 編集注記: §4.2〜§8 は 2026-12-04 に src/ 実装と ref-bruno のソースを根拠として補完した。実機突き合わせで確定した差異は §9 に集約する。 -->

## 5. CLI

根拠: `bruno-cli/src/index.js`、`bruno-cli/src/commands/run.js`（yargs builder と handler）、`bruno-cli/src/constants.js`、実装 `src/main.rs`。

### 5.1 コマンド構成

- 本家のコマンドは `run` / `import` / `docs` の3つ（`bruno-cli/src/commands/`）。bru-rs が実装するのは `run` のみ。`import` と `docs` は未実装を明示するメッセージを出して終了コード 255 で終わる（§9.6 の 18）。未知のコマンドは使い方を表示して終了コード 1 で終わる（yargs の引数エラーと同じ。§8.6 実測）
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
| `--sandbox <モード>` | JS サンドボックス選択 | 値を受け取るのみ（QuickJS 実行には影響しない） |
| `--ignore-truststore` / `--disable-cookies` / `--verbose` / `--noproxy` | 信頼ストア / Cookie / 詳細出力 / プロキシの制御 | 実装（§6.6、§9.5） |
| `--client-cert-config` / `--http-version` / `--http2` | クライアント証明書、HTTP バージョン | 実装（§9.5） |
| `--global-env` / `--global-env-var` / `--workspace-path` | グローバル環境 | 値を読み捨て、note を出して無視 |
| `--cache-modules` / `--experimental-cache-modules` / `--cache-ssl-session` / `--reporter-skip-*` | 同上 | note を出して無視 |

- 未知のオプションはエラーとして終了コード 1 で終わる（本家 yargs の strict モード。§8.6 実測で確定）
- `--tests-only` の判定: 本家はコメントと文字列リテラルを除去した上で、独立した `test(` 呼び出しがあるかを見る（`bruno-cli/src/utils/request.js` の `hasExecutableTestInScript`）。実装は `test(` の単純な含有判定で代用している
- タグ判定: 実効タグはリクエスト自身のタグ＋祖先フォルダのタグ（フォルダの `meta.tags`）。include は OR 条件、exclude は1つでも当たれば除外（`bruno-common/src/tags/index.ts` の `isRequestTagsIncluded`）

### 5.3 終了コード

根拠: `bruno-cli/src/constants.js` の `EXIT_STATUS`。

| コード | 意味 | v1 で使用 |
|---|---|---|
| 0 | 全て成功 | ○ |
| 1 | `ERROR_FAILED_COLLECTION` — assert / test / リクエストのいずれかが失敗 | ○ |
| 2 | `ERROR_MISSING_OUTPUT_DIR` — レポート出力先ディレクトリが存在しない | ○ |
| 3 | `ERROR_INFINITE_LOOP` — JS のジャンプループ検出 | ○（setNextRequest のジャンプが 10,000 回を超えた場合） |
| 4 | `ERROR_NOT_IN_COLLECTION` — コレクションルートでない | ○ |
| 5 | `ERROR_FILE_NOT_FOUND` — 指定パスが存在しない | ○ |
| 6 | `ERROR_ENV_NOT_FOUND` — 環境ファイルが存在しない | ○ |
| 7 | `ERROR_MALFORMED_ENV_OVERRIDE` — env 上書きの型不正 | CLI 引数は常に文字列のため不使用 |
| 8 | `ERROR_INCORRECT_ENV_OVERRIDE` — `--env-var` が `name=value` 形式でない | ○ |
| 9 | `ERROR_INCORRECT_OUTPUT_FORMAT` — `--format` が json/junit/html 以外 | ○ |
| 10 | `ERROR_INVALID_FILE` — 環境ファイルのパース失敗 | ○ |
| 11–13 | ワークスペース / グローバル環境が見つからない | グローバル環境未対応のため不使用 |
| 255 | `ERROR_GENERIC` — その他（レポート書き込み失敗等） | ○ |
| 1 | yargs の引数エラー（未知オプション、値不足、未知コマンド、コマンド無し）も本家では終了コード 1（§8.6 実測）。`ERROR_FAILED_COLLECTION` と同じ値のため区別はつかない | ○ |

## 6. リクエスト準備と実行

根拠: `bruno-cli/src/runner/prepare-request.js`、`bruno-cli/src/runner/run-single-request.js`、実装 `src/runner.rs`。

### 6.1 実行フロー

1件ごとに、継承マージ（§2.3）→ pre-request スクリプト（§7.4）→ 補間（§4.2）→ 認証（§6.4）→ 送信 → `vars:post-response` 評価（§7.3）→ post-response スクリプト → assert 評価（§7.1）→ tests スクリプト → 結果記録、の順で処理する（本家 run-single-request.js の順序）。送信に失敗したリクエストは error として記録し、実行は後続へ継続する（`--bail` 時を除く）。

### 6.2 URL 構築

- URL を補間した後、本家はスキームが無ければ `http://` を補う。実装も補完する（§9.5）
- パスパラメータ（type=path）: 本家はパスセグメント単位で置換し、値が空または未設定のパラメータは `:名前` のまま残す。OData 形式（`Entity('key')` 等）のセグメント内置換にも対応する。実装も `interpolate-vars.js` の置換規則を移植した（セグメント単位置換、空値・未設定・disabled は `:名前` を残す、OData セグメント内置換）
- クエリパラメータ: 実装は params の type=query のうち `params:query` 由来のものだけを URL に付加し、`query {}` ブロック由来のものは付加しない（本家のバグを再現。§9.1 の 1）。なお `params:query` を使うファイル自体は §9.1 の 2 により実行前に失敗するため、実際に付加が起きる経路は通常存在しない。apikey 認証が queryparams 配置の場合は `searchParams.set` 相当で同名を置換する

### 6.3 ヘッダ

§2.3 のマージに加えて、disabled なエントリは同名ヘッダを取り除く（後段で有効な同名エントリがあれば復活する）。同名判定は名前の完全一致で、出力順は初出順（実装 `src/runner.rs` の `merge_headers`）。

### 6.4 認証

根拠: `prepare-request.js` の認証構築。認証値も補間対象。

| mode | 本家の処理 | 実装 |
|---|---|---|
| `basic` | `Authorization: Basic base64(username:password)` | 実装 |
| `bearer` | `Authorization: Bearer {token}` | 実装 |
| `apikey` | placement=header ならその名前のヘッダ、queryparams なら URL クエリ（§6.2） | 実装 |
| `digest` | 401 チャレンジへの応答として資格情報を送る | 実装（auth_ext::digest＋runner のリトライ）。本家 digestauth-helper.js どおりチャレンジ応答方式: 無認証で送り、401＋`WWW-Authenticate: Digest`（かつリクエストに Authorization が無い場合）に応えて1回だけ再送する。対応は **MD5 のみ**（本家も MD5 以外は 401 を棄却。MD5-sess / SHA-256 / auth-int は本家にも無い）。qop は `auth` のみ判定し、無ければ RFC 2069 式。nc は固定 `00000001`、cnonce は 24 バイト乱数の hex |
| `awsv4` | SigV4 署名 | 実装（auth_ext::awsv4）。本家は awsv4auth-helper.js が aws4-axios（aws4 パッケージ）でヘッダ署名する。region/service 未指定時はホスト名から推定し region は us-east-1 にフォールバック（aws4 準拠）。sessionToken は `X-Amz-Security-Token` ヘッダとして署名対象に含める。クエリ署名（presign）は本家も使わない。profileName は `~/.aws/credentials`（または `$AWS_SHARED_CREDENTIALS_FILE`）の該当セクションから解決する（fromIni 相当。ただし `~/.aws/config` は見ない）。資格情報が欠けている場合は警告して無署名で送る（本家準拠） |
| `ntlm` | 401 + `WWW-Authenticate: NTLM` への Type1→Type2→Type3 ハンドシェイク（同一接続） | 実装。MIC は統合側でトランスクリプト（Type1‖Type2‖Type3・MIC ゼロ）に対する HMAC-MD5(session base key) として計算し、Version ネゴシエーション時のオフセット 72 に書く。キー交換（EncryptedRandomSessionKey）は行わないため、その場合のセッションキーは session base key そのものになる。接続再利用は reqwest のプール経由（keep-alive 前提） |
| `oauth1` | `bruno-requests` の applyOAuth1ToRequest で署名。placement は header（既定）/ query / body | 実装（auth_ext::oauth1）。query は `searchParams.set` 相当、body はフォームへ oauth パラメータを set し、非フォーム時は Content-Type を form-urlencoded に切り替える |
| `oauth2` | client_credentials / password グラントでトークンを取得し配置（token_placement: header（既定）/ url、token_header_prefix、token_query_key）。トークンは tokenStore にキャッシュされ同一 run 内で再利用 | 実装（auth_ext::oauth2）。キャッシュキーは credentials_id + トークン URL + client_id + grant_type + username で、失効（expires_in 経過）まで再利用。取得失敗はリクエストエラー。authorization_code の対話ステップと auto_refresh は未実装（code / refresh_token が .bru に直接書かれている場合は交換・更新リクエストとして処理する） |
| `wsse` | `X-WSSE: UsernameToken ...` ヘッダを構築 | 実装（auth_ext::wsse） |
| `akamai-edgegrid` | 最終的な method/url/headers/body で EG1-HMAC-SHA256 署名 | 実装（auth_ext::edgegrid） |

- `inherit` の解決は §2.3 のとおり（最も近い祖先の認証を使う）

### 6.5 ボディ

根拠: `prepare-request.js` のボディ構築。ユーザーが `headers` で Content-Type を定義している場合は既定値を付けない。

| mode | 送信内容 | 既定 Content-Type |
|---|---|---|
| `json` | 補間後のテキスト。本家はコメント除去（decomment）してから送り、空の場合はボディなし扱いで Content-Type も付けない | `application/json`（実装も decomment し、空またはコメントのみの場合はボディ・Content-Type とも送らない） |
| `text` / `xml` / `sparql` | 補間後のテキスト | `text/plain` / `application/xml` / `application/sparql-query` |
| `formUrlEncoded` | enabled なペアのみを urlencoded 形式で。値は文字列として扱われる（§9.3 の 5） | `application/x-www-form-urlencoded` |
| `multipartForm` | enabled なペアのみ。`@file(...)` はファイルパート（相対パスはコレクションルート基準）、`@contentType(...)` 注記がパートの Content-Type になる | `multipart/form-data`（境界付きの値は HTTP ライブラリが付加） |
| `file` | selected なエントリのファイル内容 | エントリの `@contentType(...)`、無ければ `application/octet-stream` |
| `graphql` | `{query, variables}` の JSON。variables は decomment のうえ補間後に JSON として解釈される（実装も同じ） | `application/json` |
| `none` | ボディなし。本家は `content-type: null` を明示して HTTP ライブラリの既定付加を抑止する | — |

- レポート上の `request.data`: json はパースした値（パースできない場合は文字列）、フォームは urlencoded 文字列、その他テキスト系は文字列になる

### 6.6 設定と接続

- `settings.timeout`: 0 または欠落で無制限。`inherit` は既定（無制限）に帰着する。実装は正の値のみを適用する
- `settings.followRedirects`: 既定 true。`settings.maxRedirects`: 既定 5（`bruno-common` の `DEFAULT_MAX_REDIRECTS`）
- `settings.encodeUrl`: 本家は真の場合に URL をエンコードする。実装も適用する（§9.5）
- `--cacert`: 本家はファイルが存在しない場合は警告して続行し、`--insecure` 同時指定時は cacert を無視する旨を表示する。実装は読み込み失敗時に warning を出して続行する
- プロキシ（`bruno.json` の `proxy`、システムプロキシ）と Cookie の自動保存は実装済み（§9.5）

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

### 7.4 JS スクリプト実行

根拠: `bruno-cli/src/runner/run-single-request.js`、`bruno-js`、実装 `src/jsrt.rs`（QuickJS）＋ `src/runner.rs` の配線。

- 継承スクリプトの連結は mergeScripts 準拠: pre-request は collection → folder（外→内）→ request の順。post-response と tests は `bruno.json` の `scripts.flow` が `sequential` のとき同順、既定の `sandwich` のとき request → folder（内→外）→ collection の順。各セグメントは独立した async クロージャで実行される（本家の wrapAndJoinScripts と同じく、トップレベル `return` はそのセグメントだけを終える）
- pre-request: 補間前の準備済みリクエストに対して実行する。スコープ変更（`bru.setVar` 等）は後続の補間と後続リクエストに反映され、`req.setUrl/setMethod/setHeader/setBody` 等の書き換えは送信内容に反映される。`bru.runner.skipRequest()` はそのリクエストを skipped（statusText `request skipped via pre-request script`）にする。スクリプトのエラーはリクエストエラーとして早期リターンする（本家準拠）
- post-response: レスポンス確定後、`vars:post-response` の次に実行する。エラー時は `Post-Response Script Error` という失敗テストを postResponseTestResults に合成して続行する（本家準拠）
- tests: assert の後に実行する。`test()` の結果は testResults に入る。エラー時は `Test Script Error` の失敗テストを合成する。pre-request スクリプト内の `test()` は preRequestTestResults に入る
- `bru.runner.setNextRequest(名前)`: 次に実行するリクエストを名前で指定する（本家 run.js のループ準拠: 見つからなければエラーを表示して次へ進む、`null` で実行終了、ジャンプ 10,000 回超で終了コード 3）。`bru.runner.stopExecution()`: そのリクエストの完了後に残りを skipped（skipReason `stopExecution`）にして終了する
- スクリプトの `console.log` 等は標準出力に出る。`bru.setEnvVar` 等の環境変数変更も run 内で持続する
- 未対応: `bru.sendRequest`（jsrt が明示エラーを投げる）、グローバル環境変数（`bru.getGlobalEnvVar` は undefined を返す）、`@` ローカル変数のスコープ制限（§8.6 実測: 本家 CLI では vars:post-response の `@` 変数も通常のランタイム変数として後続へ引き継がれるため、実装も引き継ぐ）

## 8. レポーターと出力

根拠: `bruno-cli/src/commands/run.js` の `printRunSummary`、`bruno-common/src/runner/runner-summary.ts`、`bruno-cli/src/reporters/junit.js`、実装 `src/report.rs`。

### 8.1 コンソール出力

- 実行前に、対象ごとに `Running Request` / `Running Folder` / `Running Folder Recursively` の見出し（yellow、末尾スペース＋改行を含む文字列＋改行）を出す（§9.7 の 19(d)）
- リクエスト毎に `{相対パス（拡張子を除く）} ({status} {statusText}) - {responseTime} ms` を1行出す。エラー時は `{パス} ({エラーメッセージ})`
- assert 結果は見出しなしで `   ✓ assert: {lhs}: {rhs}` / `   ✕ assert: {lhs}: {rhs}` の行で出し、fail 時は続けてエラー文を出す。JS の test 結果も見出しなしで同形式（`assert:` プレフィックスなし）
- 実行後は公開版の3行サマリー（`Requests:` / `Tests:` / `Assertions:`、ラベル12桁右詰め、全体 bold、passed は緑、failed は0より大きい場合のみ赤）と `Ran all requests - {合計} ms` を出す（§9.7 の 19(c)）
- 対象が0件なら `No requests found`。grpc / ws の除外がある場合は §3 の Ignored 表示が付く
- 色付けは本家の chalk と同一（§9.7 の 19(a)）。パイプ時は無色でバイト一致する
- `--delay` が数値でない場合の注意は、本家どおり2件目以降のリクエスト前に毎回 stdout（赤）へ出す

### 8.2 JSON レポート

- 構造は `{summary, results}` で、インデント2で書き出す
- `summary` は公開版 CLI 自身の9フィールド（totalRequests / passedRequests / failedRequests / totalAssertions / passedAssertions / failedAssertions / totalTests / passedTests / failedTests、この順）。集計規則は公開版どおり「assert/test を持つリクエストは失敗しても passed、failedRequests は assert/test なし＋エラーのみ」。bru-rs の pre-request / post-response のテスト結果は totalTests 系に合算する（公開版にはバケットが1つしかないため）。経緯は §9.7 の 20
- `results[]` のエントリ: `test {filename}`、`request {method, url, headers, data}`、`response {status, statusText, httpVersion, headers, data, url, responseTime, duration, size}`、`error`、`status`（pass / error / skipped）、`assertionResults[] {uid, lhsExpr, rhsExpr, rhsOperand, operator, status, error?}`、`testResults` / `preRequestTestResults` / `postResponseTestResults`（`{description, status, error}` の配列。JS の test() 結果が入る）、`runDuration`、`suitename`、`name`、`path`。`bru.runner.setNextRequest` が呼ばれた場合は `nextRequestName` も入る
- skipped なエントリは response が縮小形（status は文字列 `'skipped'`、data は null、responseTime は 0）になり、`skipped` と `skipReason` を持つ
- `uid` は本家では nanoid。実装も21文字の同形式の文字列を生成する（値そのものは一致しない）

### 8.3 JUnit レポート

公開版 1.16.0 の `reporters/junit.js` のバイト形式（§9.7 の 21）:

- XML 宣言は `<?xml version="1.0"?>`（encoding なし）、インデントは2スペース、末尾改行なし、空要素は自己終了
- testsuite の属性順は name / errors / failures / skipped / tests / timestamp / hostname / time（file 属性なし）。name は suitename（パスの拡張子を除いたもの）
- assert 毎に testcase を作り、name は `{lhsExpr} {rhsExpr}`、classname はリクエスト URL、time は runDuration をその suite のテスト件数で割った値（小数3桁）。fail の場合は `failure` 要素にエラー文が入る。JS の test 結果（pre-request / tests / post-response）も testcase になり、name は description
- エラーのリクエストは tests=1 として、`Test suite has no errors` という testcase に `error` 要素が入る
- skipped のリクエストは `skipped` 要素を持ち、bail による場合はメッセージが `Request skipped due to bail` になる

### 8.4 HTML レポート

公開版 1.16.0 の `reporters/html.js` と同一構成: 同梱テンプレート `html-template.html`（Vue 3＋naive-ui を unpkg CDN から読み込む）の `__RESULTS_JSON__` を、JSON レポート（`{summary, results}`、インデント2）で置換して書き出す。サーバーは立てない。テンプレート実物を `src/html_template.html` にバンドルしている（§9.7 の 22）。

### 8.5 出力先

レポートの出力先ディレクトリが存在しない場合は終了コード 2 で終了する。書き込みに成功すると、`-o` の場合は公開版どおり `Wrote results to {path}`、`--reporter-*` の場合は `Wrote {format} results to {path}` を表示する。

### 8.6 確定事項（2026-12-04 実測）

npm 公開の `@usebruno/cli@1.16.0` を実機で動かして確定したもの。npm 同梱版は ref-bruno の v1.16.0 ソースより古い世代のコードを含む（§9.6 の 13）ため、食い違う場合は ref-bruno ソースを正とした:

- **JUnit**: 同一フィクスチャ（@ローカル変数フィクスチャ）で実出力して diff した。構造（testsuites/testsuite/testcase、fail 時の failure 要素、エラー時の error testcase）は一致。バイト単位では一致しない: npm 版は XML 宣言が `<?xml version="1.0"?>`（encoding なし）、testsuite に `file` 属性がなく、classname がリクエストパスではなく URL になる。ref-bruno の junit.js は `file` 属性を持ち classname はパスであり、当時は bru-rs は ref 準拠とした（§9.6 の 15）。**2026-12-05 に公開版準拠へ変更済み（§9.7 の 21）**
- **yargs 引数エラー**: 未知オプション・値不足（`--env` のみ）・未知コマンド・引数なし、すべて終了コード **1**（実測）。bru-rs も 1 に合わせた
- **`@` ローカル変数**: 2リクエスト連鎖フィクスチャ（A の `vars:post-response` で `@localTok` と通常変数を設定し、B が両方をヘッダで使う）を本家で実行したところ、`@localTok` も通常変数と**同じく後続リクエストへ引き継がれた**（B のヘッダに値が入った）。本家 CLI の VarsRuntime は local フラグを見ていないためで、bru-rs も同じく引き継ぐ
- **chalk 色付け**: pty 下（`script -qec`）で本家を実行しても、この環境では ANSI 色コードは一切出なかった（TERM 未設定のため chalk が無色判定）。bru-rs は常時無色なので、この環境では一致する。色が出る端末では本家だけが色付けする差が残る（§9.6 の 16）。**2026-12-05 に色付けを実装し、TERM ありの pty 実測でバイト一致を確認（§9.7 の 19）**

## 9. 既知の差異（本家 v1.16.0 実機突き合わせ、2026-12-04）

突き合わせ条件: `@usebruno/cli` v1.16.0（npm 一時導入）と bru-rs を、同一のフィクスチャコレクション（`tests/fixtures/collection`、ローカル echo サーバー `tests/fixtures/echo_server.py`）で実行し、終了コード・リクエスト毎の成否・assert 結果・JSON レポートを比較した。再現テストは `tests/integration.rs`。

### 9.1 本家のバグを再現しているもの（2026-12-05 ユーザー判断「本家に寄せて」）

かつて「例外提案」として再現しなかった3件は、ユーザー判断により公開版 1.16.0 の挙動へ寄せた。**いずれも本家のバグであり、意図的に再現している。将来の読者は「修正」して戻さないこと。** drop-in 互換が、直した挙動を保つことより優先される。

1. **`query {}` ブロックのパラメータを送信しない。** v1.16.0 の CLI は query ブロックをパースして補間までするが、URL へ付加するコードが存在しない（`bruno-cli/src/runner/prepare-request.js` に適用箇所なし）。bru-rs も付加しない（モデルには保持し、URL 適用時に `query {}` 由来のペアだけを除外する）。検証: 共有フィクスチャ（`tests/fixtures/collection`）で本家との diff が完全に解消した — stdout（タイミング正規化後）、JSON summary（failedAssertions 3 を含む全フィールド）、JUnit（timestamp/hostname/time を正規化）がすべて一致。
2. **`params:path` / `params:query` ブロックを本家どおり受理しない。** v1.16.0 同梱の `@usebruno/lang` 0.12.0 では文法規則 `params` が `BruFile` から到達不能。実測した本家の挙動: CLI の `bruToJson` ラッパがパース失敗を reject された Promise に変換するため、対象リクエストは実行されず `01-path-param (Cannot read properties of undefined (reading 'headers'))` と表示されて failed になり、summary では failedRequests に数えられ、終了コードは 1（単体指定・フォルダ指定・対象ファイルのみの再帰実行で確認）。bru-rs も同じ文面・集計・終了コードで失敗させる。なお再帰実行で通常ファイルが混在する場合、本家は未処理の Promise rejection により ohm のパースエラーとスタックトレースを stderr に出して異常終了することがある（通常リクエストが残っている間に発火するためで、タイミング依存。対象ファイルのみの場合は発火せず、報告付き単体実行ではハングするケースも観測した）。この異常終了はレースであり安定したインターフェースではないため、bru-rs は安定部分（リクエスト失敗）までを再現し、異常終了そのものは再現しない。フィクスチャは `tests/fixtures/divergence/04〜07` に分離し、統合テスト `params_blocks_are_rejected_like_the_original` が単体実行の文面・集計・終了コード・レポートの error を固定する。final-collection にあった 13/14（params:path 使用）は divergence へ移動した。
3. **秘密変数は文字列 `null` に補間される。** 公開版 1.16.0 の `envToJson` は秘密変数の値を JS の null のまま残し、補間時に文字列 `null` として描画される。実測した箇所はすべて `null`: URL パス（`/echo/nullx`）、URL クエリ（`q=null`）、ヘッダ（`X-Secret: null`）、JSON ボディ（`{"v": "null"}`）、Bearer トークン（`Bearer null`）。bru-rs は環境ファイルの秘密変数を変数マップへ `"null"` で入れることで全補間箇所を一致させた（ref-bruno の `envToJson.js` が返す `''` には合わせない）。グローバル環境（yml）の秘密変数も同じく `"null"` にした。公開版 1.16.0 にはグローバル環境機能自体がないためオラクルは存在せず、環境ファイルとの一貫性を仕様とした。なお JS の `bru.getVar` で秘密変数を引いた場合、公開版は JS の null を返すが bru-rs は文字列 `"null"` を返す（JS まわりは §9.6 の 13 のとおり ref を正とする方針を維持）。

### 9.2 形式・集計の差異（実測で確定）

3. **JSON レポートの summary 集計。** bru-rs は bruno-common の `getRunnerSummary` 準拠（§1 の指定どおり）で、assert 失敗を `failedRequests` に計上し 18 フィールドを出す。v1.16.0 CLI 自身の `printRunSummary` は、assert/test を持つリクエストは assert が失敗しても `passedRequests` に数え（failed になるのは「エラーかつ assert/test なし」の場合のみ）、9 フィールドのみを出す。終了コードは両者とも失敗時 1 で一致。result エントリは bru-rs が追加フィールド（`name` / `path` / `status` / `runDuration`、response の `duration` / `size` / `httpVersion` / `url`、request の `data`）を持つが、本家にある核フィールド（`summary` / `results`、request の method/url/headers、response の status/statusText/headers/data/responseTime、`assertionResults` のキー一式、error、test.filename、suitename、testResults）は同一。
4. **JavaScript の扱い。** 旧 v1 では自前の script/tests を持つリクエストを実行しなかったが、最終統合で QuickJS ランタイム（`src/jsrt.rs`）を配線し、本家どおり実行する（§7.4）。npm 公開版 v1.16.0 との比較では、同梱 bruno-js が古く `bru.runner` が未定義（setNextRequest / stopExecution が例外になる）、tests の実行で `test is not defined` になる等の差が実測されたが、いずれも ref-bruno 側の挙動（runner API あり）が正であり bru-rs は ref に合わせた（§9.6 の 13）。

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

### 9.6 最終統合（2026-12-04、JS 配線・認証配線・残件）

突き合わせ条件: `tests/fixtures/final-collection`（スクリプト付きコレクション: pre での変数設定＋URL/ヘッダ書き換え、post の test()、setNextRequest の分岐、stopExecution、OAuth2（モックトークンサーバー＋echo）、WSSE/OAuth1/EdgeGrid のヘッダ、秘密変数、デフォルト環境、decomment JSON、apikey set）を bru-rs で実行し、全リクエスト成功・終了コード 0・OAuth2 トークン取得が run 内で1回のみ、を確認した（統合テスト `final_collection_scripts_auth_and_runner_control` 他）。NTLM は簡易 NTLM サーバー（Type2 を返すスクラッチ実装）で Type1→Type2→Type3 の完了と MIC が非ゼロで書かれることを実測した。skipRequest は専用フィクスチャで本家形状（statusText・preRequestTestResults の保持）どおりの skipped 結果になることを確認した。本家 npm 版との比較は下記 13 の制約のため部分実施。

13. **npm 公開版 v1.16.0 は ref-bruno の v1.16.0 ソースより古い。** 実測で確認した差: (a) 同梱 `@usebruno/lang` 0.12.0 の文法が `auth:wsse` / `auth:oauth1` / `auth:akamai-edgegrid` / `auth:apikey` / `params:path` ブロックを受理できず、該当ファイルを含むコレクション実行がパースエラーで異常終了する。(b) 同梱 bruno-js には `bru.runner` がなく setNextRequest / stopExecution が例外になる。(c) OAuth2 のトークン取得が発動せず（モックサーバーへのアクセス 0 回）Authorization ヘッダが付かない。(d) 結果 JSON の形が古い（`runtime` フィールドを持ち `status` / `name` / `path` がない、summary は 9 フィールド）。(e) `--reporter-json` 等のオプション自体がない。したがって JS・認証まわりの正は §9.5 の Cookie と同様に ref-bruno ソースとし、npm 版とは意図的に異なる。
14. **秘密変数の補間。** npm 版では `{{secretName}}` が文字列 `null` に解決される（実測: パスが `/echo/nullx` になった）。ref-bruno の `envToJson.js` は値 `''` を返す。当初は ref を正として `''` に解決していたが、2026-12-05 のユーザー判断で公開版に寄せ、現在は全補間箇所で `null` に解決する（§9.1 の 3）。
15. **JUnit のバイト差。** §8.6 のとおり。bru-rs は ref-bruno の junit.js の形式（`file` 属性、classname はパス、XML 宣言に encoding 付き）を実装する。属性順と改行は xmlbuilder の整形に完全には一致しない。
16. **コンソール出力の色付け。** bru-rs は色コードを一切出さない。本家は chalk で、色対応端末では色付けする（この環境の pty 実測では無色だった）。記号（✓/✕）と文面は一致させるが、色は再現しない。
17. **残る未実装・制約。** (a) digest 認証は本家どおり MD5 のみ（MD5-sess / SHA-256 / auth-int は本家にも無い）。awsv4 の profileName 解決は `~/.aws/credentials` のみで `~/.aws/config` を見ない。awsv4 の canonical URI は既存の `%XX` を再エンコードする（aws4 の encodeURI 方式とはエンコード済みパスで差が出うる）。multipart ボディの awsv4 署名はペイロードハッシュを空ボディで計算する。(b) OAuth2 の authorization_code 対話ステップ（ブラウザ認可）と自動リフレッシュは未実装。(c) NTLM は reqwest のコネクションプールでの再利用が前提で、サーバーが接続を切る場合はハンドシェイクが成立しないことがある。キー交換を行うサーバー構成では MIC のセッションキーが本家（axios-ntlm）と異なる可能性がある。(d) JS のグローバル環境変数と `bru.sendRequest` は未対応（後者は明示エラー）。(e) HTML レポーターは実装済みだが本家（CDN 依存の Vue SPA）とは構造が異なる（§8.4）。
19. **digest / awsv4 / HTML レポーターの実装（2026-12-04 追加）。** digest は RFC 7616 §3.9.1 の実例（Mufasa、response `6629fae49393a05397450978507c4ef1`）で単体検証し、固定 nonce の簡易 digest サーバー（`tests/fixtures/echo_server.py` の `/protected/digest`、期待 response をサーバー側で独立計算）との往復で 200 を確認した（統合テスト `digest_and_awsv4_auth_round_trip`、`tests/fixtures/auth-collection`）。awsv4 は AWS 公式 aws-sig-v4-test-suite の get-vanilla（署名 `5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31`）と get-vanilla-query-order-key-case、AWS ドキュメントの IAM ListUsers 実例で単体検証し、echo サーバーで `Authorization` / `X-Amz-Date` / `X-Amz-Security-Token` の存在と形式を同統合テストで確認した。HTML レポーターは同統合テストでサマリとリクエスト一覧の含有を確認した（npm 版の実出力採取は行わず、ref-bruno の template.ts を根拠にした）。
18. **`bru import` / `bru docs` は未実装。** 本家 import は `@usebruno/converters`（OpenAPI/WSDL/Postman 変換）、docs generate は同 converters の `brunoToOpenCollection` と bruno-common の `generateApiDocsHtml` に依存する大規模機能のため、bru-rs では「未実装を明示するメッセージ＋終了コード 255」とした。再現条件: converters 相当の変換器を実装すること。

### 9.7 ドロップイン化（2026-12-05、公開版 1.16.0 をオラクルに再突き合わせ）

方針変更: ユーザー指示により「許容できる差分はサイズと速度のみ」とし、ユーザーに見える出力が食い違う場合は公開版 `@usebruno/cli` 1.16.0 を正とした（§9.6 の 13 で ref を正とした判断は、出力形式に関する限りここで置き換える）。突き合わせは同一フィクスチャ（`tests/fixtures/collection` ＋ echo サーバー）で両バイナリを実行し、stdout（無色時・pty 色付き時）、JSON/JUnit/HTML レポート、終了コードを diff した。

解消した差異:

19. **コンソール出力。** (a) 色付けを実装（`src/color.rs`）: chalk 3 / supports-color 7.2 準拠のレベル検出（TTY、`FORCE_COLOR`、`--color`。`NO_COLOR` は本家が honor しないため bru-rs もしない）、改行をまたぐ場合は chalk と同じく閉じて開き直す。pty 実測で色付き stdout がオラクルとバイト一致（タイミング値除く）。(b) assert 行は `assert: <lhs>: <rhs>` 形式にし、「Assertions」「Tests」の見出し行を削除（公開版の形式）。(c) サマリーは cli-table3 の表をやめ、公開版の bold 3行（`Requests:` / `Tests:` / `Assertions:`、ラベル12桁）＋緑/赤の部分色付けにした。(d) 実行見出し `Running Request` / `Running Folder` / `Running Folder Recursively`（yellow、末尾スペース＋改行込み）を追加。(e) `-o` 使用時の書き出し行は `Wrote results to <path>`（公開版）。`--reporter-*` は公開版に無いため ref 形式の `Wrote <format> results to <path>` を維持。
20. **JSON レポート summary。** 公開版の9フィールドとその集計（assert/test を持つリクエストは失敗しても passed、failedRequests は「assert/test なし＋エラー」のみ）に変更。当時は §9.1 の query バグ由来の1件（failedAssertions 3 vs 2）を除き全フィールド一致だったが、その1件も §9.8 で解消し、現在は全フィールド一致。`results[]` の追加フィールド（name/path/status/runDuration、pre/post テスト結果）は公開版に受け皿が無いため残置（README に明記）。
21. **JUnit。** 公開版 junit.js のバイト形式に全面変更（宣言 `<?xml version="1.0"?>`、2スペースインデント、末尾改行なし、testsuite 属性順 name/errors/failures/skipped/tests/timestamp/hostname/time、file 属性なし、classname はリクエスト URL、testcase time は runtime/件数）。実測 diff は当時 §9.1 の例外スイートを除き一致（timestamp/hostname/time を正規化）だったが、そのスイートも §9.8 で一致。§9.6 の 15 は解消。
22. **HTML レポーター。** 公開版同梱の `html-template.html`（Vue 3 + naive-ui を unpkg CDN から読む実物テンプレート）をバンドルし、`__RESULTS_JSON__` を JSON レポートで置換する公開版と同一の構成にした。サーバーは立てない（公開版も立てない）。§9.6 の 17(e) は解消。
23. **URL の末尾 `?`。** クエリパラメータが無い場合でも `Url::query_pairs_mut()` を呼ぶことで URL 文字列に `?` が残り、レポートの request.url と JUnit classname が本家とずれていた。追加するパラメータがある場合のみ触るよう修正。
24. **`bru.sendRequest`。** 実装した（`src/jsrt.rs` のホスト決済＋ `Executor::send_script_request`）。文字列 URL / Axios 設定オブジェクト、補間なし、Cookie jar を経由しない同一トランスポート、コールバック契約（失敗時は `callback(error, null)`、error.status 正規化、コールバックが投げた場合のみ reject）まで ref ソースどおり。fire-and-forget のコールバックもスクリプト終了前に決済する。なお公開版 1.16.0 の @usebruno/js には sendRequest 自体が存在しない（ref が唯一の仕様）。
25. **グローバル環境。** 実装した（`src/main.rs` / `src/yaml_env.rs` / `src/interp.rs`）。ワークスペース上方探索、`--workspace-path` 検証（終了コード 11）、自動探索失敗（12）、環境ファイル欠如（13）、`<workspace>/environments/<name>.yml`（extends 継承、secret は `''`、typed value 変換）、優先順位は最低、`--global-env-var` は `--global-env` なしでも有効。残: スクリプトからの書き戻しの永続化は未実装。公開版 1.16.0 にはこの機能自体が無い（ref が唯一の仕様）。
26. **OAuth2。** ランナー配線を CLI の prepare-request 意味論に変更: `authorization_code` / `implicit` は黙ってトークンなし（ブラウザも開かずエラーも出ない）、トークン取得失敗は `OAuth2 token fetch error: <msg>` を表示してトークンなしで続行。`auto_fetch_token=false` は保存済みトークンがあれば期限切れでもそれを返し、無ければ何もしない。自動リフレッシュは `auto_refresh_token=true` ＋保存済み refresh token がある場合に refresh_token grant（refresh_token_url 優先）を試し、失敗時は元の grant で再取得する（デスクトップ版 `refreshOauth2Token` の意味論。CLI 自身は autoRefreshToken を読むが使わない）。§9.6 の 17(b) はこの形で解消。
27. **`bru import` / `bru docs`。** 公開版 1.16.0 には両コマンド自体が存在しない（yargs の Unknown arguments になることを実測）。そのため ref ツリーの CLI を仕様としてサブセット実装した（`src/import.rs` / `src/docs.rs`）。import: OpenAPI 3.x / Swagger 2.0（$ref 解決、オブジェクトスキーマのクエリパラメータ展開、本文の例生成、servers → baseUrl 環境、tags/path グルーピング、basic/bearer/apikey 配置）と Postman v2.x（フォルダ木、URL/ヘッダ/ボディ/認証、コレクション変数、`--env` 環境、インポートレポート）を bru / opencollection(yml) / `--output-file` JSON で出力。docs generate: HTML シェル・ファイル名・メッセージ・環境/タグ絞り込み・git リンク・終了コードは bruno-common の api-docs と同一、埋め込み OpenCollection YAML はサブセット変換。未完: WSDL 変換（約1,490行＋wsdl-core）、Postman スクリプト変換（約3,300行）、yml ライタの完全な filestore 互換、OpenAPI 3.1 固有構文。§9.6 の 18 はこの範囲で解消。
28. **`--version`。** クレートバージョン（0.1.0）を出していたため、再現対象の CLI バージョン `1.16.0` を出すよう変更。

残る差異は 20 の results[] 追加フィールド、および 27 の未完範囲のみ（§9.1 の例外提案は §9.8 で全て解消）。

### 9.8 本家寄せ（2026-12-05、例外提案3件を公開版へ一致）

ユーザー判断「本家に寄せて」により、§9.1 の例外提案3件（query {} 未送信、params ブロック受理不可、秘密変数の `null` 解決）をすべて公開版 1.16.0 の挙動へ移した。詳細と実測根拠は §9.1 の各項に記載。検証: 共有フィクスチャで stdout / JSON summary / JUnit が本家と完全一致（query 由来の最後の差分が解消）。統合テストは `full_collection_matches_original_v1_16_0`（failedAssertions 3 に更新）、`params_blocks_are_rejected_like_the_original`（旧 `path_params_block_is_accepted` を置き換え）、`secret_vars_interpolate_as_null_at_all_sites`（新規、ワイヤ値で検証）、`default_environment_fallback_and_secret_vars`（11-secret の期待パスを `/echo/nullx` に更新）。