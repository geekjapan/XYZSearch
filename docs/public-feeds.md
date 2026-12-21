# 指定した公開フィードで技術記事と投稿を補う

配信元が案内し、目的に沿った利用が認められているフィードを選びます。メタデータだけ必要なら [`get_feed`](media.md) または [`resolve_source`](source-resolution.md) を使います。最近の項目を整理するには、[調査ツール](recent.md)に次の形式で渡します。

```json
{
  "mode": "external",
  "sources": ["feed"],
  "query": "Rust",
  "days": 7,
  "feed_urls": ["https://example.org/articles/feed", "https://example.net/posts.xml"]
}
```

例の URL は許可済みの配信 URL に置き換えます。`research_sources`、`compare_sources`、`get_timeline`、`get_trends`、`verify_claim` で共通です。`sources` に `web` を加えると検索エンジンにも検索語が送られます。`feed` だけなら検索語は手元で照合し、URL を含む検索語も取得先には使いません。

## 権限と通信範囲

- 操作前に `get_capabilities.discovery.feed` を確認します。`research` または `full` の単一 MCP で使えます。カスタム設定や名前付きエージェントには、使う調査ツールと `resolve_source` または `get_feed` の権限が必要です。
- サーバーの外部検索と直接取得を有効にします。`XYZ_ALLOW_FETCH=1` が必要で、名前付きエージェントは `fetch = true` も必要です。過去に検索した URL にも同じ条件がかかります。ローカル専用設定や、外部代行サービス経由の取得では使えません。
- 単体版の MCP と認証付き `POST /api/v1/tools/research_sources` に同じ入力を渡せます。Compose の `xyzsearch` も同じ実装です。`XYZ_ALLOW_FETCH` の初期値は `0` です。追加のコンテナ、ブラウザー、LLM、API キーは不要です。設定可否は運用者が判断します。
- `feed_urls` は 1〜4 個の公開 HTTP(S) URL です。資格情報を含む URL や不正な組み合わせは送信前に拒否します。`lookup` と併用できません。重複する入力をまとめ、各 URL の先頭ページを順に 1 回、最大 8 秒ずつ読みます。既存の DNS 検査、robots.txt、ホスト間隔、応答サイズの上限を適用します。転送は同一オリジン内に限定します。
- 記事、埋め込み URL、次ページ、別オリジンへの転送、拒否された応答の再試行を自動で要求しません。リンクの取得権限も追加しません。`feed` の結果は一時的な調査結果で、索引、ベクトル、本文キャッシュ、巡回キューには登録しません。新たに読める RSS 1.0 の参照先と `xml:base` で解決先が変わる URL は既存のテーマ巡回にも加えません。

## 結果の読み方

| 場所 | 意味 |
| --- | --- |
| `comparison.feed.feeds[]` | 指定した `discovery_url`、取得した `source_url`、形式 `source_kind`、取得時刻 `retrieved_at`、利用制限 `restrictions`、状態 `warning` |
| `timeline[].url` | 記事または投稿の参照先。フィード取得時にリンク先の本文は読みません |
| `timeline[].feed_sources[]` | 出典フィード `source_url`、項目 ID `entry_id`、`language`、配信項目の `published` と `updated`、確認範囲 `scope`。`same_origin` は記事とフィードのオリジンの一致だけを示します |
| `date_basis` | `feed_entry` は配信項目の公開日、`rss_dc_date` は RSS 1.0 の `dc:date`。ブックマークでは登録日を示し、原記事の公開日は未確認です |
| `evidence` | `feed_summary` はフィード由来の抜粋、`feed_metadata` は表題などの情報です。一般検索と重複した場合は検索結果の出典も残ります。X、Reddit、YouTube のリンクだけなら `url_only` です |

項目 ID は Atom の `id`、RSS の `guid`、RSS 1.0 の `rdf:about`、JSON Feed の `id` など、配信元が示した値です。参照先の URL と ID が異なることもあります。第三者の再配信で原投稿の ID が不明な場合、推測で補いません。日付は UTC にそろえ、日だけの値には時刻を足しません。更新日だけの項目は公開日不明です。

同じフィードでは項目 ID と主要言語ごとに更新日の新しい版を残します。ID がなければ URL を使います。削除は [RFC 6721](https://www.rfc-editor.org/rfc/rfc6721.html) の有効な `deleted-entry` に限り、同じフィードの ID に適用します。削除より新しい `updated` があれば再公開として扱います。項目が一覧から消えただけでは削除と判定しません。`deleted` は再公開を除いた削除 ID 数、`superseded` は古い版などの除外数です。

表題の先頭 180 文字と、許可された抜粋の先頭 300 文字以内で、空白区切りの各語を大文字小文字を区別せず照合します。抜粋は同一オリジンの配信元が示す `summary` または `description` のテキストに限ります。別サイトのブックマーク本文、RSS 1.0 の説明、入れ子の XHTML 本文、`content` や `content_html` は使いません。`nosnippet`、`max-snippet` を適用します。`verify_claim` はフィードだけにある語を原記事の言及として数えません。

配信元をまたぐ項目は既存の URL 正規化でまとめます。比較の際に追跡用パラメーターを除去し、配信元が指定した日本語版と英語版を先に分けます。同じ URL の `en` と `en-US` はまとめます。言語が同じなら同一オリジンの配信情報を優先します。言語不明の再配信は版を特定できる場合だけ結合し、複数の版があれば `ambiguous_omitted` に数えます。サイト間で同じ短い ID を使っても、ID だけで結合しません。一般検索と比較するときは、横断総数に `timeline`、情報源別の件数に `comparison` を使います。

## 欠落と制限

| 応答 | 読み方 |
| --- | --- |
| `tool_denied`、`external_disabled`、`access_denied` | ツール権限不足、外部検索無効、直接取得の権限不足や取得先の拒否。送信前の拒否では `requests` は 0 |
| `login_required`、`challenge`、`robots_blocked` | ログイン要求、利用者確認、robots.txt による拒否。自動再試行なし |
| `not_found`、`deleted` | 404 では理由は不明、410 は配信 URL の削除。個別の原記事については推定しません |
| `rate_limited`、`retry_after_seconds` | 配信元の頻度制限と読み取れた待機秒数。枠の残量は推定しません |
| `undated_excluded`、`outside_window` | 検索語に一致し公開日が不明な項目、または指定した UTC 日付範囲外の項目 |
| `has_more`、`result_limit`、`omitted_by_limit` | 各フィードは先頭 1,000 項目まで、統合後は新しい順に 10 件まで。続きの存在と、10 件を超えて省略した件数を区別します |

`requests` は入力の重複を除いた読取試行数です。ネットワーク上の要求数は robots.txt の参照、送信前の拒否、転送で変わります。複数の配信元の一部が失敗しても、取得できた資料を保持して `status: partial` を返します。[ローカルの比較画面](../tools/research-report.html)では件数と制限を確認できます。

## 採用範囲

[RustScrapling の対象一覧](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_social.rs#L139-L228) を XYZSearch `7ee6372` と照合しました。参照した固定版は `e63d7706680e727c5e52bfca7bf58faa72a58518`、ライセンスは [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE) です。上流のコード、テスト資料、クレートを取り込まず、既存の Rust の読取処理、`quick-xml`、調査ツールを拡張しました。

| 情報源 | 既存機能と判断 |
| --- | --- |
| [Zenn](https://zenn.dev/zenn/articles/zenn-feed-rss) | 全体、利用者、トピックの公開 RSS は指定 URL で扱えます。専用の経路を追加しません |
| [はてなブックマーク](https://developer.hatena.ne.jp/ja/documents/bookmark/misc/feed/) | 公開フィードに必要な RSS 1.0 の参照と日付を補いました。別 URL のコメント API や認証付きフィードは対象外です |
| [note](https://www.help-note.com/hc/ja/articles/900001001246) | 通常の配信は記事の冒頭です。全文配信を設定できる場合もフィード経由の確認範囲は要約までです |
| [Bluesky の RSS に関する公開議論](https://github.com/bluesky-social/social-app/issues/2273)、[公開 API の案内](https://github.com/bluesky-social/bsky-docs/blob/main/docs/advanced-guides/api-directory.mdx) | 許可されたプロフィール配信 URL を利用者が指定できます。検索、アカウント探索、スレッド取得などの自動問い合わせは保留します |
| [Qiita](https://qiita.com/api/v2/docs) | 既存の任意設定の検索エンジンで API の `id` を `updated_at` とともに残します。タグや利用者の Atom は共通の経路で扱えます |
| [Mastodon](https://docs.joinmastodon.org/methods/search/) | 既存のエンジンはアカウントとタグを検索します。アカウント作成日やタグを投稿の証拠には使いません。各サーバーの公開範囲と利用条件の確認が必要です |
| 一般検索とその他 | 一般検索が返す URL と抜粋を残します。X、Reddit、YouTube は[既存の個別権限](recent.md)を維持します。Telegram、Substack、Threads などの専用取得は必要性と利用条件が確認できるまで保留します |

## 固定例の検証

2026-12-21 に Linux のループバックで実行しました。[固定資料と計測コード](../src/mcp/recent/policy_tests/feed.rs) では、毎回新しい MCP セッションを用意してから、検索語 `Rust`、30 日間、一般検索 1 系統と 3 フィードを調べます。日付は実行当日を基準にしています。通信先はテスト用の模擬サーバーです。実サービスの配信状況、利用条件への個別適合、所要時間は確認範囲外です。

正解集合は検索結果 1 件、日本語の技術記事と英訳 2 件、表題が空の英語投稿 1 件、RSS 1.0 のブックマークが示す別の参照先 1 件です。最後の 1 件は日付付きの参照情報です。リンク先本文を読めた件数は 0 件です。旧版、追跡パラメーター付き再配信、削除通知、日付不明、期間外、別の話題を混ぜました。

既存経路は `research_sources` で `web` を検索して `get_feed` を 3 回呼び、呼び出し側で表題、公開日、URL の重複を確認します。統合経路は `sources: ["web", "feed"]` で 1 回呼びます。各経路 30 回の実測です。計時は最初のツール呼び出し直前から URL 集合を作成するまでで、表は昇順の 15 番目と 29 番目です。最大 RSS は Linux のテストプロセス全体の常駐メモリです。

| 構成 | 有効 / URL 集合 | MCP 呼出し | 検索・フィード要求 + robots.txt | p50 / p95 (ms) | 最大 RSS (KiB) |
| --- | --- | --- | --- | --- | --- |
| 変更前の検索と `get_feed` | 3 / 4 | 4 | 4 + 3 | 11.267 / 13.669 | 64,052 |
| 更新したパーサーで同じ操作 | 4 / 4 | 4 | 4 + 3 | 11.212 / 17.983 | 65,256 |
| 同じ配信元を指定した統合調査 | 5 / 5 | 1 | 4 + 3 | 9.842 / 11.262 | 66,052 |

変更前は削除済みの参照が 1 件残り、RSS 1.0 と表題が空の英語投稿が漏れました。共通のパーサーで削除を反映し、RSS 1.0 の有効な参照が 1 件増えました。統合調査では公開要約と一致する英語投稿がさらに 1 件増えました。要求の追加は 0 件です。出典、URL、言語、版を個別に照合した試験で同一資料の重複と出典の取り違えは各 0 件でした。別配信だけの試験と、元の配信と再配信の指定順を逆転した試験でも日英それぞれの ID を保持しました。

`cargo build --locked --bin rustxng` のデバッグ情報を除いた開発用バイナリは 110,027,488 → 110,537,776 バイトです。追加依存はありません。配布用の最適化ビルドと Compose の実行サイズはこの比較に含みません。測定値は小規模な固定例と測定時のホスト負荷に依存します。特に別々に呼び出した場合の p95 にはばらつきがあります。

### 再現手順

変更前は `7ee6372` にテストだけを追加した状態で `measure_feed_sample` を実行しました。更新版で最初のコマンドを実行すると新しいパーサーでの個別呼び出しを、2 行目で統合調査を計測できます。最大 RSS はコンパイル後のテスト実行ファイルを `/usr/bin/time -f %M` で実行して比較します。

```sh
cargo test --locked --lib measure_feed_sample -- --ignored --nocapture
XYZ_TEST_COMBINED_FEEDS=1 cargo test --locked --lib measure_feed_sample -- --ignored --nocapture
cargo test --locked --lib --test source_resolution --test mcp --test access_pages --test redirect_policy
node --test tools/page-renderer/research-report.test.cjs
```

MCP の試験は拒否された権限、URL の妥当性、フィード内の別 URL、上限外の項目、同名の投稿 ID、削除後の再公開と時差を扱います。`source_resolution` は認証付き REST に対し、直接取得の権限がない利用者は送信 0 回、許可された利用者が `noindex,nosnippet` を 2 回指定するとフィード要求が 2 回、記事の要求と抜粋は 0 件であることを検査します。最後の試験には Playwright と Firefox が必要です。
