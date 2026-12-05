<br />
<img src="assets/wordmark.svg" width="300" alt="bru-rs" />

### bru-rs - Bruno CLI コレクションランナー（`bru run`）の Rust 実装

[![CI](https://github.com/deshihito/bru-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/deshihito/bru-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

[English](README.md)
| **日本語**

Bruno は、コレクションをプレーンテキストの `.bru` ファイルとして
保存するオープンソースの API クライアントです:
https://github.com/usebruno/bruno

bru-rs は、`@usebruno/cli` 1.16.0 と同じコレクションを、同じ CLI
インターフェースで実行します。単一バイナリで、Node.js ランタイムは
不要です。互換性は本家 CLI および Bruno のソースツリーに対して検証
済みで、完全な仕様と既知の差異の一覧は `docs/SPEC.md` にあります。

bru-rs が実装するのは Bruno CLI のみです。Bruno のデスクトップ
アプリケーション（GUI）は含まれません。

## 目次

- [インストール](#インストール)
- [使い方](#使い方)
- [機能](#機能)
  - [実装済み](#実装済み)
  - [未実装](#未実装)
- [ベンチマーク](#ベンチマーク)
- [ドキュメント](#ドキュメント)
- [コントリビュート](#コントリビュート)
- [ライセンス](#ライセンス)

## インストール

Rust ツールチェーンが必要です。

ソースからビルド:

```
cargo build --release
```

バイナリは `target/release/bru` に出力されます。

または、Cargo の bin ディレクトリへインストール:

```
cargo install --path .
```

## 使い方

コレクションのあるディレクトリで実行します:

```sh
# コレクション内の全リクエストを再帰的に実行
bru run -r

# 単一のリクエストを実行
bru run get-users.bru

# 特定の環境でフォルダを実行
bru run users --env local

# JSON レポートを出力
bru run -r -o report.json -f json
```

`bru run --help` でオプションの全一覧が表示されます。終了コードは
本家 CLI と一致します。

## 機能

### 実装済み

- `bru run` と本家 CLI のオプション（再帰実行、`--env`、
  `--env-file`、`--env-var`、`--bail`、`--tests-only`、
  `--tags` / `--exclude-tags`、`--delay`、レポーター、プロキシと
  証明書のオプション、`--http-version`）
- `.bru` のパース: リクエスト、フォルダ、コレクション、環境、
  フォルダとコレクションルートからのヘッダー / 認証 / 変数 /
  スクリプトの継承
- 本家の優先順位ルールに従った変数展開（`{{var}}`）。シークレット
  変数と `process.env` を含む
- リクエストボディ: JSON（コメント除去付き）、テキスト、XML、
  フォーム URL エンコード、マルチパート（ファイルパートを含む）、
  ファイル、GraphQL
- 認証: basic、bearer、API キー、digest（MD5）、OAuth1、
  OAuth2（client credentials と password グラントを実行単位で
  取得・キャッシュ。本家 CLI と同じ。その他のグラントは
  「未実装」を参照）、NTLM、WSSE、AWS Signature v4、Akamai
  EdgeGrid
- アサーション（`assert {}` ブロック、全28演算子）と
  `vars:post-response`
- QuickJS ランタイム上での事前リクエストスクリプト、事後レスポンス
  スクリプト、`tests {}` ブロックの JavaScript 実行（本家が safe
  sandbox モードで使うのと同じエンジン系統）。`bru`、`req`、`res`
  オブジェクト、`test()` / `expect()`、
  `bru.runner.setNextRequest` / `stopExecution`、`bru.sendRequest`
  （文字列 URL または設定オブジェクト、本家のコールバック契約、
  Cookie jar を経由しない同一トランスポート）を含む
- Cookie（実行単位で共有する jar、`--disable-cookies`）、プロキシ
  （コレクション設定、環境変数、`--noproxy`）、クライアント証明書
  （mTLS、PEM と PKCS#12）、HTTP/2、リダイレクト、タイムアウト
- グローバル環境（`--global-env`、`--global-env-var`、
  `--workspace-path`）: コレクションから上方へのワークスペース
  探索、`extends` チェーン付き `environments/<name>.yml`、最も
  低い変数優先順位、終了コード 11/12/13
- コンソール出力の色付けは本家の chalk 出力と同一（要素・色・
  有効化規則: TTY 判定、`FORCE_COLOR`、`--color`。パイプ時は無色）
- レポーター: コンソール、JSON、JUnit、HTML。終了コードは本家と
  一致。JSON サマリーは CLI 自身の9フィールドとその集計規則、
  JUnit は CLI のバイトレベル形式、HTML は CLI 同梱の Vue
  テンプレートへの結果 JSON 注入（CLI の書き方そのもの）
- `bru import openapi`（OpenAPI 3.x と Swagger 2.0、JSON/YAML）
  と `bru import postman`（v2.x JSON、`--env` 環境ファイルと
  インポートレポート付き）。`bru` / `opencollection`（yml）
  コレクション出力、または `--output-file` のコレクション JSON
- `bru docs generate`: 本家のテンプレートと CDN レンダラを使う
  単独 HTML ドキュメントページ。`--envs` / `--all-envs` /
  `--tags` の絞り込みと git リモートリンク付き

### 未実装

- `bru import wsdl`: 読み取りステップとメッセージは本家と一致
  しますが、WSDL 変換自体は未実装で、明示的なエラーで終了します
  （本家の変換器は約1,490行＋wsdl-core 依存）。
- `bru import postman` のスクリプト変換: スクリプトは本家の
  既定どおり破棄されます。`--preserve-scripts` 指定時は変換の
  代わりに警告として報告します（本家の pm.* 変換器は約3,300行）。
- OpenAPI 変換器の一部: `opencollection`（yml）ライタはサブセット
  レイアウト、OpenAPI 3.1 固有の構文・callbacks・links は変換
  されず、サーバーは最初の1つだけが `baseUrl` 環境変数になります。
- `bru docs generate`: 埋め込む OpenCollection YAML はサブセット
  変換器（http/graphql アイテム、フォルダ、環境）の出力です。
  HTML シェル、ファイル名、メッセージ、絞り込み、終了コードは
  本家と一致します。
- スクリプトからのグローバル環境変数への書き込みはワークスペース
  ファイルへ永続化されません（本家は永続化します）。
- OAuth2 の `authorization_code` / `implicit` グラントは、本家
  CLI と同様にトークンを生成しません（prepare-request が対象
  ブロックを落とすため。ブラウザは開きません）。保存済み
  refresh token による自動更新は `auto_refresh_token` 有効時に
  デスクトップ版の意味論に従います。

本家に寄せた箇所（バグを含む）— 以下は公開版 1.16.0 のバグ
ですが、drop-in 互換を優先して bru-rs でも意図的に再現して
います（「直す」方向に戻さないこと。詳細は `docs/SPEC.md`
セクション 9.1）:

- `query {}` ブロックのパラメータは送信されません。本家は
  パースと補間まではしますが URL へ適用するコードがなく、
  bru-rs も適用しません。
- `params:path` / `params:query` ブロックは本家 1.16.0 では
  パースできません（文法バグ）。使用したファイルは
  `Cannot read properties of undefined (reading 'headers')`
  で失敗し、失敗リクエストとして数えられ、実行は終了コード
  1 になります。本家と同一です。
- 秘密変数は全ての補間箇所（URL、ヘッダ、ボディ）で文字列
  `null` に解決されます。公開版 1.16.0 と同一です（ソース
  ツリーは `''` を返しますが、オラクルとして公開版 CLI を
  選びました）。

公開版 1.16.0 とのその他の残差異:

- JSON レポートの `results[]` エントリは 1.16.0 が出さない追加
  フィールド（name / path / status / runDuration、pre-request /
  post-response のテスト結果）を持ちます。`summary` オブジェクト
  は同一です。
- 公開版 1.16.0 に存在しない機能（`bru.sendRequest`、グローバル
  環境、`bru import`、`bru docs`、OAuth2 トークン取得、Cookie
  jar、`bru.runner`）は、唯一の仕様である Bruno ソースツリーに
  従います。

## ベンチマーク

ローカルの echo サーバーに対する、`@usebruno/cli` 1.16.0 との
同一条件での比較。完全な方法と注記は `BENCHMARK.md` にあります。

| ケース | `@usebruno/cli` 1.16.0 | bru-rs | 比率 |
|---|---|---|---|
| bench50（51リクエスト、240アサーション）、15回の中央値 | 3,278.1 ms | 2,114.3 ms | 1.55x |
| bench1（1リクエスト）、15回の中央値 | 897.2 ms | 3.7 ms | 242x |
| ピーク RSS、bench50、5回の中央値 | 200,212 KiB | 11,436 KiB | |
| ピーク RSS、bench1、5回の中央値 | 141,944 KiB | 11,652 KiB | |
| インストールサイズ | 37,011,921 バイト（`node_modules`）+ 126,879,696 バイト（Node.js バイナリ） | 11,445,600 バイト（単一バイナリ） | |

計測前に結果の等価性を確認済みです: 終了コード、リクエストごとの
結果、アサーション結果は両コレクションで同一でした。

## ドキュメント

- `docs/SPEC.md` - 仕様と本家 CLI との差異の一覧
- `docs/JS-ENGINE.md` - JavaScript ランタイムに関する注記
- `BENCHMARK.md` - ベンチマークの方法と注記

## コントリビュート

Issue と pull request は https://github.com/deshihito/bru-rs で
受け付けます。変更を提出する前にテストスイートを実行してください:

```
cargo test
```

## ライセンス

MIT。Bruno も MIT ライセンスで公開されています。
