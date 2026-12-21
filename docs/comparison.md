# 出典をたどって主張を検証する

`search_and_verify` は主張の支持・反証を調べる。たとえば「Atlas v2 throughput in 2025 is 120 req/s.」から対象・指標・年を取り出し、期待値の 120 を条件に入れずに最初の検索を行う。`search_and_compare` は一つ以上の質問を原文で検索し、同じ根拠を複数の項目に照らして比較する。いずれも Markdown の比較表と構造化された JSON を一度に返す。

単一 MCP の `search`、`research`、`full` プロファイルで使える。専用の権限設定では必要なツールを選ぶ。`essential` は従来の構成を維持する。認証した REST クライアントには `POST /api/v1/tools/search_and_verify` と `POST /api/v1/tools/search_and_compare` がある。

## 呼び出し例

検証用の架空の主張を二つ渡す。公開 URL の取得には通信が発生する。既定の `local` は検索と LLM への外部送信を禁止する。

```json
{
  "question": "Atlas v2 supports Unicode.\nAtlas v2 throughput in 2025 is 120 req/s.",
  "mode": "local",
  "max_queries": 4,
  "max_sources": 6,
  "timeout_ms": 10000,
  "max_payload_bytes": 32768,
  "primary_domains": ["docs.example.org"],
  "follow_references": false,
  "report": false
}
```

問いは改行、疑問符、句点、空白が続くピリオド、セミコロンで分割する。略語を含む場合は一問ずつ渡す。入力全体に通常の検索語長上限があり、項目は最大5件。`language` には既存の検索と同じ言語指定を渡せる。判定保留の項目だけを追加検索する。調査中に見つかった文中の指示や検索語を次の検索式には使わない。

| 制約 | 既定 | 指定範囲 |
| --- | ---: | --- |
| `max_queries` | 3 | 全項目と追加検索を通算して1〜10回 |
| `max_sources` | 10 | 失敗と参照先を含めて1〜12資料 |
| `timeout_ms` | 30,000 | 1〜120,000 ms。設定した調査期限も適用 |
| `max_payload_bytes` | 24,000 | 構造化 JSON で512〜128,000バイト。64,000文字の上限も適用 |

検索回数は検索処理を呼び出した回数、資料数は本文取得を試みた URL 数を指す。robots.txt の確認、転送、検索先ごとの内部通信数は別に数える。`elapsed_ms` はサーバーでの調査時間。応答転送やクライアントの処理時間は含まない。MCP の通信フレームの大きさも別に扱う。

## 結果の読み方

1. `stop` と `unresolved` を確認する。`complete`、`insufficient_evidence`、`query_limit`、`source_limit`、`timeout`、`response_limit` のいずれかで終わる。応答が小さすぎる場合は引用を切らず項目番号を残す。`queries` の `follow_up` と `network` で各検索の経緯が分かる。検索が中断され、外部通信の有無を確定できない場合は `search_network` が `null` になる。
2. `items[].assessment` は `support`、`refute`、`undetermined` の3値。同じ方向に独立した根拠が2群以上あり、反対意見も矛盾もないときに限って支持・反証を示す。`exact_mention` は大小文字を無視した原文一致を示す。語句の一致だけでは結論を出さない。疑問文には根拠と矛盾の一覧を返し、命題の判定を保留する。
3. `items[].evidence` と `conflicts` の `source` と `block` はどちらも1から数える。`source=2, block=1` は `sources[1].blocks[0]` に対応する。`excerpt` には原文、見出し、Markdown での位置、ハッシュが入る。MCP では権限があれば同じ接続の [get_evidence](evidence.md) で再確認できる。単発の REST 応答には再確認用 ID を発行しない。
4. `cluster` と `cluster_reason` は同じサイトや転載、同じ論文などをまとめた結果。`primary_candidate` は利用者が指定した完全一致のホスト名に基づく候補で、原典であることは別に確認する。arXiv の版番号は表示し、同じ論文の各版を1群にまとめる。版は `document_sha256` で比較できる。`coverage` は公開日と更新日の各範囲、日付不明の件数を示す。取得・索引時刻を公開日には使わない。
5. `references` は DOI、arXiv、明示的な引用リンクを区別する。原典を読みたい場合は `follow_references` と `primary_domains` の両方を設定する。1資料から最大1リンクをたどる。ページ側の nofollow、取得権限、公開 URL 制限を毎回適用する。ホスト指定で権限は増えない。

判定は明示的な日英の対応・非対応の文と、同じ対象・版、指標、年または日付、単位の数値を扱う。表現が複雑、時点が曖昧、単位が異なる、引用に補足が必要といった場合は保留する。引用文、訂正や誤りの見出しがある段落、通常の HTML 段落と一意に照合できない箇所は `context_only` として支持数・反証数に含めない。文脈の判定は定型表現に限られるため、元の資料も確認する。1資料から10か所を超える引用が必要なときや、反証を含む大きな段落を返せないときは応答上限で停止する。単位換算や真偽の保証は行わない。資料の独立性と重複の判定には取得した本文の冒頭2万文字までを使う。順位、語句の一致、言語、別サイト、原典候補を考慮して資料を選別するため、網羅性には検索順位と取得上限による制約がある。

## モデルを使う場合

`report: true`、`local` 以外の明示的なモード、`deep_research` の権限、利用可能な調査用 LLM 設定がそろうと、調査後に問いと引用文をそのモデルへ送る。検索語を外部へ出したくない場合は `local` を維持する。`auto` は自前0件・タイムアウト・索引障害で外部検索を許可する。

モデルは既存の項目と引用番号を選び、順序を決める。サーバーが引用本文と出典 URL を照合して `report` を組み立てる。存在しない番号、別の結論を示す引用、矛盾の片側だけの選択、自由記述の追加を棄却する。検証に失敗した場合は `model_status` が `rejected` となり、比較表と JSON を残す。取得文、引用、生成されたレポートはすべて信頼できないデータとして扱う。

`deep_research` と調査枠・モデル選択・引用番号の検証、`verify_claim` と完全一致、`compare_sources` と日付範囲の処理を共有する。最近の投稿の日付別件数、反応、提供元の制限については `compare_sources` を利用する。比較のためにソーシャル API を再度呼び出すことはない。

## 再現試験

```sh
cargo test --locked --lib mcp::agent::comparison
cargo test --locked --lib evidence::assessment
cargo test --locked --test route_matrix
cargo test --locked --release --lib compare_investigation_cost -- --ignored --nocapture
```

同一の7資料について、既存の `search_and_read` の `evidence` 出力を `build_evidence_bundle` に渡した場合と、`search_and_verify` の結果を交互に30回測る。双方とも同じ v4 索引、隔離されたテスト用 HTTP サーバーと MCP 接続を使う。検索先とモデルはローカルの計数器で検査する。日英の経路別試験では同じ資料を REST と MCP で照合する。

### 2026年12月21日の測定

[66ca928](https://github.com/geekjapan/XYZSearch/tree/66ca928) の Linux x86_64 リリースビルドで、準備用1回を除き、呼び出し順を交替した。7資料は原著、転載、別の試験、異なる測定値、前年の値、404、指示文を含む文書。応答バイト数は MCP の構造化 JSON の平均で、従来側で追加するローカルの比較計算は処理時間だけに含めた。

| 操作 | p50 | p95 | 本文取得 | JSON 平均 |
| --- | ---: | ---: | ---: | ---: |
| `search_and_read` と既存の出典比較 | 1.191 ms | 1.313 ms | 210回 | 6,405 B |
| `search_and_verify`、最大3検索・10資料・5秒 | 2.413 ms | 2.764 ms | 210回 | 10,262 B |

同一条件で120件/秒とする本文は3件。このうち1件は転載。従来の1段落だけから独立性を推定すると、同じ文を載せた別の試験まで同一の1群になった。従来の広い矛盾検出は前年の値や指示文を含む資料に関係する13件を挙げ、当年の99件/秒との対立を拾えなかった。新しい検証では本文を用いて支持2群、反証1群を識別し、当年の異なる数値の組み合わせ3件を原文に照合できた。結論は保留。時点違いの誤検知、架空の引用、根拠を欠く確定判定、外部検索、モデル呼び出しはこの試験で各0件だった。

順位上位の3件が同じ転載元の6候補から4件を取る別試験では、順位順の2サイト・原典候補1版から、3サイト・原典候補の日英両版に増えた。実際の公開ウェブ全体での精度や通信時間はこの試験に含めていない。モデル応答はローカルの模擬サービスで正常・架空番号・自由記述・無関係な引用を検査した。
