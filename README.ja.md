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
  OAuth2（client credentials、password、PKCE 付き authorization
  code、implicit）、NTLM、WSSE、AWS Signature v4、Akamai EdgeGrid
- アサーション（`assert {}` ブロック、全28演算子）と
  `vars:post-response`
- QuickJS ランタイム上での事前リクエストスクリプト、事後レスポンス
  スクリプト、`tests {}` ブロックの JavaScript 実行（本家が safe
  sandbox モードで使うのと同じエンジン系統）。`bru`、`req`、`res`
  オブジェクト、`test()` / `expect()`、
  `bru.runner.setNextRequest` / `stopExecution` を含む
- Cookie（実行単位で共有する jar、`--disable-cookies`）、プロキシ
  （コレクション設定、環境変数、`--noproxy`）、クライアント証明書
  （mTLS、PEM と PKCS#12）、HTTP/2、リダイレクト、タイムアウト
- レポーター: コンソール、JSON、JUnit、HTML。終了コードは本家と一致

### 未実装

- `bru import` と `bru docs`: 「未実装」のメッセージを表示して
  コード 255 で終了します。どちらも `@usebruno/converters`
  パッケージ（OpenAPI / Postman / WSDL 変換）に依存しています。
- スクリプトからの `bru.sendRequest`: 明示的なエラーを返します。
- OAuth2 の authorization code フロー: 対話的なブラウザ認可の
  ステップとトークンの自動更新は未実装です。認可コードの交換と
  PKCE は実装済みです。
- グローバル環境（`--global-env`、`--global-env-var`、
  `--workspace-path`）: 値は読み取って無視し、その旨を表示します。
- コンソール出力の色付け: 出力は常に色なしです。記号とテキストは
  本家と一致します。
- HTML レポーターはローカルで生成する静的レポートです。本家は
  CDN から読み込む Vue アプリケーションを提供します。

本家との意図的な差異（詳細は `docs/SPEC.md` のセクション9）:

- 本家のバグは再現しません。例えば本家は `query {}` ブロックの
  パラメータを送信しませんが、bru-rs は送信します。
- `@usebruno/cli` 1.16.0 の公開 npm ビルドと同バージョンの Bruno
  ソースツリーで異なる箇所（JavaScript ランナー API、OAuth2、
  Cookie、いくつかの認証ブロック）では、bru-rs はソースツリーに
  従います。
- JSON レポートのサマリーは bruno-common の `getRunnerSummary` に
  従います（18フィールド）。1.16.0 の CLI は9フィールドを表示し、
  アサーション失敗の数え方も異なります。
- JUnit 出力は本家の構造と一致します。バイトレベルの整形
  （属性の順序、空白）は異なります。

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
