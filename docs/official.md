# 公的資料を ID と版で照合する

e-Gov の法令と世界銀行の統計は、既存の検索エンジンと [MCP の調査ツール](recent.md) から参照できる。通常の設定では両方とも無効。利用するエンジンだけを設定ファイルで有効にする。

```toml
[[engines]]
name = "egov"
disabled = false

[[engines]]
name = "worldbank"
disabled = false
```

`xyzsearch mcp --tools research --config public.toml` で起動し、`get_capabilities` の `discovery.official_sources` を確認する。`search.engine_allowlist` を設定している場合は許可リストが優先される。ローカル専用モードでは利用できない。検索には専用の `categories` を、調査には `sources` を明示する。一般検索・ニュース検索・通常の調査で自動的に問い合わせることはない。

## 日本語の法令

1. `search` に `{"mode":"external","categories":["egov"],"query":"行政手続法"}` を渡す。e-Gov の法令名部分一致検索で最大10件を得る。検索結果の `metadata` に法令 ID と履歴 ID が入る。
2. `research_sources` に `{"mode":"external","sources":["egov"],"lookup":["405AC0000000088_20260724_508AC0000000066#1"]}` を渡す。履歴 ID は検索で得た版を使う。末尾の `#1` は第一条で、省略時も第一条を指定する。条番号は1から9999の整数。法令 ID だけを指定すると API の既定の版を取得する。
3. `official_records` の `id`、`version`、`metadata.article` を照合し、`url` を引用する。例では [行政手続法の第一条](https://laws.e-gov.go.jp/api/2/law_data/405AC0000000088_20260724_508AC0000000066?elm=Article_1) に対応する。取得した版や条が一致しない場合は引用しない。

出典はデジタル庁 e-Gov 法令検索。条文は [法令 API バージョン2](https://laws.e-gov.go.jp/api/2/swagger-ui/) の試行版 JSON からテキストに加工し、先頭500文字までを返す。`verify_claim` に `lookup` と `query` を渡すと、その抜粋の一致箇所を示す。条文の効力や主張の真偽の判断は行わない。

`revision_status`、`effective_on`、`repeal_status` を区別する。廃止・失効・停止を含む過去の版にも出典を残す。`repeal_processed_on` はデータ上の処理日で、実際の廃止日とは異なる場合がある。廃止後の効力に関する提供元のフラグは `remain_in_force` で確認できる。撤回などで取得不能な版を別の版に置き換えない。

## 英語の統計

`search` に `{"mode":"external","categories":["worldbank"],"query":"Japan population 2023"}` を渡す。`日本 人口 2023` でも同じ系列を選べる。国・地域には3文字のコードも使える。対応する指標は次の3つ。

| 検索語 | 指標 ID | API の単位欄が空の場合に使う定義 |
| --- | --- | --- |
| population、人口、総人口 | `SP.POP.TOTL` | [人口](https://databank.worldbank.org/metadataglossary/world-development-indicators/series/SP.POP.TOTL) の人数 |
| population growth、人口増加率 | `SP.POP.GROW` | [年間増加率](https://data.worldbank.org/indicator/SP.POP.GROW) のパーセント |
| GDP、国内総生産 | `NY.GDP.MKTP.CD` | [名目 GDP](https://data.worldbank.org/indicator/NY.GDP.MKTP.CD) の当年米ドル |

`research_sources` に `{"mode":"external","sources":["worldbank"],"lookup":["JPN:SP.POP.TOTL:2023"]}` を渡す。国・指標・年を照合し、[同じ観測値の API URL](https://api.worldbank.org/v2/country/JPN/indicator/SP.POP.TOTL?date=2023&source=2&format=json) を引用する。出典は World Bank, World Development Indicators。再利用時は [データセットの利用条件](https://data.worldbank.org/summary-terms-of-use) と各指標の提供元・ライセンスを確認し、出典を保持する。

`metadata.year` は観測年、`version` は提供元が返したデータ更新日。更新日の指定で過去の値を復元する機能はない。同じ ID でも提供元の改訂で値が変わり得るため、引用時に更新日も残す。`unit_source` は応答の単位欄を使った場合が `api`、指標定義から補った場合が `indicator_definition`。欠測の `value: null` と数値の `value: 0` を分け、欠測時の `value_status` は `missing` とする。観測値の行が消えた場合は取得不能又は空の結果として扱う。

調査では `query` も指定できる。法令の施行日や統計の観測年は最近の記事件数に含めない。`days` による日付絞り込みの対象外とし、`comparison.<source>.records` と `official_records` に分けて返す。

## 採否と通信上限

汎用検索ではリンクや短い説明、学術検索では論文名や DOI を得られる。既存の `src/official.rs` は Wikipedia の記事に対応する公式サイトなどを探す。以下の ID と版を同時に照合するには、提供元の応答が必要になる。

| 候補 | 汎用検索で一致を保証できない項目 | 条件と今回の扱い |
| --- | --- | --- |
| e-Gov | 法令 ID、履歴 ID、条番号、施行日、廃止状態 | [利用規約](https://laws.e-gov.go.jp/terms) と [API 仕様](https://laws.e-gov.go.jp/api/2/swagger-ui/) を確認。公開データの取得は認証不要。法令一覧は `limit` で取得上限を指定でき、既定100件を10件に絞る。条文取得は1条に限定する |
| 世界銀行 | データベース、国、指標、観測年、更新日、単位 | [認証不要の Indicators API](https://datahelpdesk.worldbank.org/knowledgebase/articles/889392-about-the-indicators-api-documentation) を採用。[1要求の上限](https://datahelpdesk.worldbank.org/knowledgebase/articles/898581-api-basic-call-structures) は60指標、URL 全体4,000文字。ここでは WDI の1か国・1指標・1年に限定する |
| SEC EDGAR | CIK、提出番号、訂正報告、XBRL の対象期間と単位 | [認証不要](https://www.sec.gov/edgar/sec-api-documentation) だが、[利用者単位で全端末合計毎秒10件まで](https://www.sec.gov/about/developer-resources)。今回の2例には不要で、訂正報告の突合も必要なため追加しない |
| EDINET | 書類管理番号、提出日、訂正・取下げ、XBRL の単位 | [API キーが必須で、一覧取得は毎分1回以下が目安](https://disclosure2dl.edinet-fsa.go.jp/guide/static/disclosure/WZEK0090_001.html)。利用登録や認証付き試験は行わず追加しない |
| e-Stat | 統計表 ID、分類コード、対象時点、更新日、単位 | [利用登録とアプリケーション ID が必要](https://www.e-stat.go.jp/api/index.php/api-dev/faq)。FAQ では使用回数の制限なし。認証付き試験は行わず追加しない |

採用した2件では、公開仕様に毎秒・毎日の固定回数枠を確認できなかった。無制限とは扱わず、同じホストへの送信間隔を既定で1.1秒以上とした。1回の検索で要求するのは1ページだけ。検索基盤のキャッシュ、期限、プロキシ、再試行の設定が適用される。再試行と転送を認めない検証では `[outgoing]` に `retries = 0` と `max_redirects = 0` を設定する。実送信数を区別できない場合、調査結果の `requests` は null になる。送信前に拒否された場合は0件となる。

[参考にした RustScrapling の候補一覧](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_official.rs#L100-L117) は [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE)。API 仕様から既存の Engine 向けに実装し、上流のソース、テストデータ、CLI、認証保管庫は取り込んでいない。

## 確認結果

2026年12月21日 UTC に認証情報なしで上記2例を `xyzsearch mcp --tools research` から確認した。既存の Wikipedia エンジンは同じ検索語で日本語・英語各5件を返したが、対象の履歴 ID と観測 ID は含まれていなかった。全検索エンジンの網羅性を比較したものではない。

- e-Gov では「行政手続法」で3件を取得し、法令 ID `405AC0000000088` の履歴 ID `405AC0000000088_20260724_508AC0000000066` と第一条の引用 URL、本文を照合した。最終確認で検索は約1,525ミリ秒、履歴 ID による条文取得は約18ミリ秒だった。
- 世界銀行では `JPN:SP.POP.TOTL:2023` と [原典](https://api.worldbank.org/v2/country/JPN/indicator/SP.POP.TOTL?date=2023&source=2&format=json) の値が一致した。更新日は2026年12月16日、日本の2023年の人口は124,516,650人。検索は約47ミリ秒、同じ ID の再照会は約7ミリ秒だった。

固定応答は `cargo test --locked --lib mcp::recent::policy_tests::official -- --nocapture --test-threads=1` で再現できる。既存の YaCy には提供元の案内ページを返し、追加した各エンジンには版や時点を含む API 応答を返す。両方のケースで案内ページだけでは版まで一致する引用が0件、専用検索では1件になった。通常検索時の2社への追加送信は0件。実送信数はローカルの模擬サーバーで数えた。

| 固定例の操作 | 1回の実送信数 | 中央値（ミリ秒） | p95（ミリ秒） |
| --- | ---: | ---: | ---: |
| 法令の一般検索 | 1 | 4.58 | 6.11 |
| e-Gov 法令名検索 | 1 | 2.36 | 4.21 |
| e-Gov 履歴 ID から条文取得 | 1 | 2.28 | 2.94 |
| 統計の一般検索 | 1 | 2.02 | 4.88 |
| 世界銀行 指標検索 | 1 | 1.93 | 3.67 |
| 世界銀行 同じ観測 ID の再照会 | 0 | 1.33 | 1.48 |

各行は同一マシンで MCP の呼び出しから応答までを20回計測した。p95 は小さい順に19番目。検索の後に ID を照会する順序を固定したため、世界銀行の再照会では共有キャッシュに同一 URL があった。公開 API の速度や、キャッシュ失効後の送信数はこの表から推定できない。
