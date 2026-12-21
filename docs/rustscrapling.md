# RustScrapling との機能対応と検証

[XYZSearch の比較元](https://github.com/geekjapan/XYZSearch/tree/ea670ff)には検索、巡回、公開 URL 検査、ジョブ、ブラウザーと MCP がそろっている。追加処理は取得済みの文書、既存のアクセス判定、利用者の許可を共有する。既定の起動に別のクローラー、MCP サーバー、モデル、外部の API キーは必要ない。

## 参照版

2026年12月21日に [RustScrapling の固定コミット](https://github.com/iiinno/RustScrapling/tree/e63d7706680e727c5e52bfca7bf58faa72a58518) のファイル33件を再照合した。全行で同じ SHA `e63d7706680e727c5e52bfca7bf58faa72a58518` と [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE) を参照する。表内のリンクは各ファイルの固定版を指す。参照元のコード、試験データ、バイナリを転記せず、既存の処理に独自実装した。クレジットは [NOTICE](../NOTICE) に含めた。

[上流のマニフェスト](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/Cargo.toml) は 0.3.0、11クレート。タグ [v0.3.0 からの比較](https://github.com/iiinno/RustScrapling/compare/v0.3.0...e63d7706680e727c5e52bfca7bf58faa72a58518) では28コミット、42ファイルが変わった。参照した33ファイルのうち変更があるのは `sanitize.rs` と `ssr.rs`。タグ側の仕様に置き換えず固定版で非表示要素と埋め込みデータの扱いを確認した。

## 採用範囲

参照ファイル名のうち、クレート名は `crates/rustscrapling-` を省略した。担当 Issue をまたぐ機能は共通の処理を指す。

| 参照ファイル | 担当 | XYZSearch の対応先 | 取り込んだ内容と判断 |
|---|---|---|---|
| [`Cargo.toml`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/Cargo.toml) | 依存範囲 | [`Cargo.toml`](../Cargo.toml) | 11クレートの構成を確認。既存の HTML パーサー、Tantivy、ルーターを使い、上流のデーモンや MCP サーバーは導入しない。 |
| [`LICENSE`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE) | 帰属 | [`NOTICE`](../NOTICE) | 参照版は BSD-3-Clause。独自の実装と自作の試験データを使い、参照元を記録。 |
| [`docs/ROUTE_CONSISTENCY_MATRIX.md`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/docs/ROUTE_CONSISTENCY_MATRIX.md) | 経路比較 | [`tests/route_matrix.rs`](../tests/route_matrix.rs) | 同一資料を各経路で検査する考え方を採用。既存の配布形態に合わせて比較。 |
| [`dom/Cargo.toml`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-dom/Cargo.toml) | DOM | [`src/content.rs`](../src/content.rs) | HTML と CSS の既存処理を維持。libxml の新規ビルドを増やさない。 |
| [`fetch/src/login_wall.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/login_wall.rs) | #37 | [`src/fetch/access.rs`](../src/fetch/access.rs) | HTTP 200 のログイン要求や確認画面を本文候補から外し、理由を返す。 |
| [`fetch/src/content.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/content.rs) | #37・#56 | [`src/content/selection.rs`](../src/content/selection.rs) | 標準の取得結果からマークアップ、Markdown、埋め込み本文を識別。 |
| [`fetch/src/learning.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/learning.rs) | #56 | [`src/fetch/direct.rs`](../src/fetch/direct.rs) | 既存の取得と描画の判定を使い、利用者間の認証や回避手順は学習しない。 |
| [`fetch/src/ssr.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/ssr.rs) | #56 | [`src/content/selection/embedded.rs`](../src/content/selection/embedded.rs) | JSON-LD 等の公開記事を検査して採用。スクリプトの任意実行や非公開データの抽出を含めない。 |
| [`extract/src/page_type.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/page_type.rs) | #37 | [`src/fetch/access.rs`](../src/fetch/access.rs) | アクセス制限と記事の区別を既存の取得失敗分類に統合。 |
| [`extract/src/sanitize.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/sanitize.rs) | #55 | [`src/content/visibility.rs`](../src/content/visibility.rs) | 本文、表、候補リンクで表示判定を共有。宣言済みの非表示と描画計測を併用。 |
| [`spider/src/lib.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-spider/src/lib.rs) | #38・#43 | [`src/mcp/jobs.rs`](../src/mcp/jobs.rs) | 既存の再開可能ジョブを使用。起点の発見と書き込みを分離。 |
| [`spider/src/links.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-spider/src/links.rs) | #38 | [`src/web/crawl_api/theme_links.rs`](../src/web/crawl_api/theme_links.rs) | 範囲選択と可視テキストに基づく外部候補の抽出。 |
| [`spider/src/scheduler.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-spider/src/scheduler.rs) | #38 | [`src/mcp/jobs.rs`](../src/mcp/jobs.rs) | 既存の待ち行列でページ予算、重複判定、早期終了を管理。 |
| [`select/src/generate.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-select/src/generate.rs) | #57 | [`deploy/extractor/row_selectors.py`](../deploy/extractor/row_selectors.py) | 選択式の生成は任意の抽出ワーカー内に限定。 |
| [`adaptive/Cargo.toml`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-adaptive/Cargo.toml) | #57 | [`docs/row-recovery.md`](../docs/row-recovery.md) | 追加の DOM と SQLite 依存を避け、既存のワーカーで評価。 |
| [`adaptive/src/dict.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-adaptive/src/dict.rs) | #57 | [`src/mcp/extraction/rules.rs`](../src/mcp/extraction/rules.rs) | 公開属性と構造の数値化、所有者と最終オリジン、版、期限を保存。 |
| [`adaptive/src/scoring.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-adaptive/src/scoring.rs) | #57 | [`deploy/extractor/row_recovery.py`](../deploy/extractor/row_recovery.py) | 役割、商品、型を確認。候補が曖昧な場合は値を決めない。 |
| [`extract/src/tables.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/tables.rs) | #58 | [`src/mcp/media/tables/grid.rs`](../src/mcp/media/tables/grid.rs) | 結合セル、行と列の見出しを追跡し、任意の詳細形式で型の根拠を返す。 |
| [`extract/src/charts.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/charts.rs) | #58 | [`src/mcp/media/tables/charts.rs`](../src/mcp/media/tables/charts.rs) | 宣言済みの対応可能な系列を読み、画像からの値の推定を行わない。 |
| [`browser/src/ax_snapshot.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-browser/src/ax_snapshot.rs) | #59 | [`deploy/capture/accessibility.cjs`](../deploy/capture/accessibility.cjs) | 既存の Playwright で役割、名前、世代ごとの変更を照合。新しいブラウザ常駐は不要。 |
| [`extract/src/warc.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/warc.rs) | #60 | [`src/bin/warc/mod.rs`](../src/bin/warc/mod.rs) | 取得と再解析を分離し、保存許可と期限を持つ形式だけを隔離再生。 |
| [`extract/src/provenance.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/provenance.rs) | #42 | [`src/mcp/agent/provenance.rs`](../src/mcp/agent/provenance.rs) | 見出し、位置、版、ハッシュを結合し、再確認時に権限と取得版を検査。 |
| [`extract/src/fit_markdown.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/fit_markdown.rs) | #42 | [`src/content/chunker.rs`](../src/content/chunker.rs) | 表、コード、引用をブロック単位で選択。文字数、バイト数、トークン数を別々に検査。 |
| [`extract/src/media.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/media.rs) | #52 | [`src/mcp/recent/youtube.rs`](../src/mcp/recent/youtube.rs) | 公式のメタデータと許可された字幕の区間を既存の出典に接続。 |
| [`cli/src/sources_common.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_common.rs) | #41・#49 | [`src/mcp/source.rs`](../src/mcp/source.rs) | 許可済み別資料、出典 URL、取得範囲と失敗の理由を共通の結果に集約。 |
| [`cli/src/sources_reddit/mod.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_reddit/mod.rs) | #50 | [`src/mcp/recent/reddit.rs`](../src/mcp/recent/reddit.rs) | 認証と取得許可を確認した API の投稿とコメントを使用。代替ミラーは導入しない。 |
| [`cli/src/sources_x/mod.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_x/mod.rs) | #51 | [`src/mcp/recent/x.rs`](../src/mcp/recent/x.rs) | 明示指定の公式 API で投稿日と取得範囲を返す。認証状態の移行はしない。 |
| [`cli/src/sources_official.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_official.rs) | #61 | [`src/mcp/recent/official.rs`](../src/mcp/recent/official.rs) | 既存エンジンを優先し、公的資料の識別子と対象期間を追加。 |
| [`cli/src/sources_social.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_social.rs) | #62 | [`src/mcp/recent/feed.rs`](../src/mcp/recent/feed.rs) | 利用者が許可した配信元に限定。RSS と Atom の解析、翻訳版、削除と更新を共有。 |
| [`cli/src/research/citations.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/research/citations.rs) | #44 | [`src/mcp/agent/comparison/metadata.rs`](../src/mcp/agent/comparison/metadata.rs) | 明示的な引用先、DOI、arXiv を識別し、許可された原典候補だけを再確認して取得する。 |
| [`extract/src/source_tier.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/source_tier.rs) | #44 | [`src/mcp/agent/comparison/findings.rs`](../src/mcp/agent/comparison/findings.rs) | 指定した原典候補と、同一サイト・転載・論文の重複で判定する独立性を分ける。 |
| [`cli/src/research/fusion.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/research/fusion.rs) | #44 | [`src/mcp/agent/comparison/select.rs`](../src/mcp/agent/comparison/select.rs) | 調査候補の順位と語句を使い、同じ記事の転載より日英の両版と原典候補を優先する。 |
| [`cli/src/research/conflict.rs`](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/research/conflict.rs) | #44 | [`src/evidence/assessment.rs`](../src/evidence/assessment.rs) | 版・対象・指標・単位・期間がそろった数値の違いを検出する。矛盾時の結論は保留する。 |

## 追加の稼働条件

| 機能 | Rust 単体の範囲 | 追加するもの |
|---|---|---|
| 本文と表、検索、引用、発見、フィード | 既存の HTML 処理、v4 索引、REST と単一 MCP で利用 | URL の読み取りには公開先の許可と既存の権限が必要 |
| 描画、操作、操作対象の差分 | 静的な内容の取得と判定まで | [描画ワーカー](automatic-render.md) と [操作用 Playwright](browser-controls.md) を使う処理だけに必要 |
| 行の再検出 | 通常の組み込み抽出は継続 | [抽出ワーカー](row-recovery.md) とルールを保存する権限 |
| WARC | [コマンドラインで隔離再生](warc.md) | 対応する Linux と保存を認められた資料。MCP から任意ファイルを開く機能は追加しない |
| 公開投稿、論文、公式記録 | 許可された資料の出典と日付を追跡 | [公式情報](official.md) と [指定フィード](public-feeds.md) は対象を明示。外部検索、専用キー、字幕等は個別の許可がある場合だけ使う |
| 多言語の意味検索 | キーワード検索が既定 | [オフラインのベクトル処理](vectors-local.md) は設定したコーパスとモデルに限定 |

[取得制限](access-pages.md)、[表示範囲](visibility.md)、[追加資料](source-resolution.md)、[テーマ巡回](theme-discovery.md)、[表と系列](tables.md)、[引用の再確認](evidence.md) の仕様と試験結果を参照。各ページはそれぞれの試験時点の条件と制約を記載する。
