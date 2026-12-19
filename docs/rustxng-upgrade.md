# XYZSearch を RustXNG v1.0.0 ベースに更新する

XYZSearch の基盤を旧ミラーの [0.40.1](https://github.com/geekjapan/RustXNG/tree/86d190c3d956c2b5ab81e5633f5ef0bb1716af40) から [RustXNG/RustXNG v1.0.0](https://github.com/RustXNG/RustXNG/tree/aa38231ac8e99802a2b95e944924859f55220530) に更新しました。既存の索引をそのまま使って試験できます。起動時に索引の形式は変わりません。

## 1. 設定とバイナリを確認する

1. 現行のバイナリ、設定、起点 URL の一覧を残します。巡回と索引への書き込みを止め、[バックアップと復元の手順](recovery.md)で全体を退避します。
2. このリポジトリのルートでビルドします。標準ビルドは自前の Tantivy 索引と MCP を含みます。

```bash
cargo build --locked --release --bins
export PATH="$PWD/target/release:$PATH"
xyzsearch --version
xyzsearch --check-config
```

3. 外部データベースの検索エンジンを使う場合は `cargo build --locked --release --bins --features db-engines` でビルドします。旧版で既定だった機能を公式版に合わせて選択式に変更しました。Compose の標準イメージは引き続き軽量版です。
4. 実際に使う設定ファイルを指定して `xyzsearch --config settings.private.toml --check-config` を実行します。出力の `engines`、`warnings`、`reasons` を確認します。公式版で既定無効のエンジンが整理されたため、旧版で独自に有効化した検索元や `engine_allowlist` がある場合は名前を照合します。[公式変更履歴](https://github.com/RustXNG/RustXNG/blob/v1.0.0/CHANGELOG.md)と[公式プロバイダー一覧](https://github.com/RustXNG/RustXNG/blob/v1.0.0/docs/PROVIDERS.md)を参照してください。

`xyzsearch --version` は基盤の版を `RustXNG 1.0.0` と表示します。XYZSearch の更新にはこのリポジトリのソースを使います。公式の実行ファイルで上書きする `--update` は無効にしています。

`settings.toml` のコメントにある索引設定や順位付けの資料は、公式 v1.0.0 の [LOCAL-INDEX.md](https://github.com/RustXNG/RustXNG/blob/v1.0.0/docs/LOCAL-INDEX.md) と [RANKING-QUALITY.md](https://github.com/RustXNG/RustXNG/blob/v1.0.0/docs/RANKING-QUALITY.md) で確認できます。

## 2. 既存索引を検査する

索引と同じ作業ディレクトリで実行します。設定の `local_index_path` が異なる場合は下記のパスを置き換えてください。

```bash
rustxng-index stats --index index-docs
rustxng-index verify --index index-docs
rustxng-index search --index index-docs "日本語の検索語"
rustxng-index search --index index-docs "English query"
```

検索語には収録済みのページにある語を使います。`verify` の `ok`、`checksum_ok` と文書数を確認します。Wikipedia 索引を使う場合は `index-wikipedia` でも同じ検査を行います。

| 形式 | 扱い |
|---|---|
| 旧 XYZSearch v3 | 読み書きを継続できます。言語別の canonical キーはありません。 |
| 旧 XYZSearch v4 | 日英の URL を保って読み書きできます。`legacy XYZSearch schema 4` の警告は旧トークナイザーの使用を示します。 |
| 公式 RustXNG v4 | 時刻や本文ハッシュを使えます。公式索引には XYZSearch の言語別 canonical キーがありません。 |
| 更新後の XYZSearch v4 | 新規作成時に公式 v4 のフィールドと言語別 canonical キーを備えます。 |

### 全文と日英の別名を保持する場合

新しい空のディレクトリへ再巡回します。両言語の起点を含め、上限を収集範囲に合わせてください。

```bash
rustxng-index crawl --seeds seeds.txt --out index-docs-next --max-pages 100 --max-depth 2 --sitemaps
rustxng-index verify --index index-docs-next
```

日英の検索結果と件数を比較してから、`[search]` の `local_index_path` を新しいディレクトリに変更します。Wikipedia の全文を作り直す場合は[ダンプの取り込み手順](https://github.com/RustXNG/RustXNG/blob/v1.0.0/docs/WIKIPEDIA-INDEX.md)を使います。

### 保存済みの抜粋から試験用に移行する場合

**旧索引は本文全体を保存していません。** `migrate` は保存された抜粋を本文として再索引するため、抜粋の外にある語が検索できなくなることがあります。原本を残し、別名のコピーで試します。次の例では出力先に未使用のディレクトリ名を指定します。

```bash
rustxng-index backup index-docs-snapshot --index index-docs
rustxng-index restore index-docs-snapshot --index index-docs-trial
rustxng-index migrate --index index-docs-trial
rustxng-index verify --index index-docs-trial
```

旧 XYZSearch v4 は `from_version` と `to_version` がどちらも 4 になります。`migrated` と `warnings` も確認してください。`backup_dir` は移行直前の索引ディレクトリです。`restore` の入力には `backup` が作ったマニフェスト付きのディレクトリを指定します。

索引単体のバックアップには、巡回の進捗、Wikipedia の処理済み一覧、リンク順位データも含めます。合計上限は 4 GiB です。大きな索引やジョブ、テーマを含めて退避する場合は [全体バックアップ](recovery.md) を使います。

## 3. 利用経路を確認する

まず外部検索を止めた状態で起動します。起動例ではカレントディレクトリの `index-docs` を使います。

```bash
xyzsearch serve --profile clean --bind 127.0.0.1 --port 8080
```

別の端末から HTTP の検索結果を確認します。

```bash
curl -fsS http://127.0.0.1:8080/healthz
curl -fsSG http://127.0.0.1:8080/api/v1/search --data-urlencode q=Rust -d mode=local
curl -fsSG http://127.0.0.1:8080/search --data-urlencode q=Rust -d format=json -d mode=local_only -d include_evidence=1
```

- XYZSearch の検索画面、API、MCP は既定で `auto` を使います。標準構成に戻すと、0 件、タイムアウト、索引障害で外部に検索語を送ります。Rust ライブラリを直接使う場合は公式の既定値を維持しているため、自前優先には `SearchMode::Auto` を明示します。
- MCP と認証付きツール API の `research` は `depth=3` で検索結果の先も巡回します。外部の関連ページを取得する場合は `XYZ_ALLOW_FETCH=1` を設定します。名前付きエージェントには `fetch` 権限も必要です。
- `--profile clean` または `search.mode = "local_only"` の調査は外部 LLM と SNS を呼びません。明示した公開 URL の取得やブラウザ操作は別の権限で制御します。
- [公式 HTTP API](openapi.yaml)と [Firecrawl 互換 API](v2.md) は別の経路です。既存の接続先やポートはこの更新で切り替わりません。

問題があれば新しいサーバーを停止し、退避したバイナリと設定で原本の索引を開きます。新形式の索引は旧バイナリに渡さないでください。

## 追加の回帰試験

今回の更新で確認した範囲と試験結果を[32分野の検証記録](rustxng-validation.md)にまとめました。

通常の検証は `bash tools/verify-local.sh` です。次の設定は必要なものだけを組み合わせて指定できます。

| 指定 | 準備と試験内容 |
|---|---|
| `DB_ENGINES=1` | DB 連携のビルドと回帰試験を追加します。 |
| `LOAD_TEST=1` | 一時的な 10 万件の索引を作って検索時間を計測します。 |
| `BROWSER_PYTHON` | Playwright と Chromium を導入した Python 実行ファイルのパスを指定します。 |
| `EXTRACT_PYTHON` | `deploy/extractor/requirements.txt` を導入した Python 実行ファイルのパスを指定します。 |
| `FIREFOX_TEST=1` | [描画ワーカー](../tools/page-renderer/README.md)に Node.js と Firefox を導入して実行します。 |
| `TYPESCRIPT_TEST=1` | Node.js 20 以上で `npm ci --prefix sdk/typescript` を実行してから指定します。 |
| `COMPOSE_BIN` | 単体の Compose v2 実行ファイルを使う場合に指定します。検査対象は設定ファイルです。 |
