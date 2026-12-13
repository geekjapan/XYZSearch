# XYZSearch 利用シナリオ試験

2026年12月13日 UTC に main の 3235db0 で初回試験を行い、4e7d304 で再試験した。[実装計画](firecrawl-plan.md)の9項目と、日英検索、権限、復元、負荷を対象とした。各行を1シナリオと数える。複数の検査がある行は全部が成立した場合のみ合格とした。エラーを期待する場合も、指定した拒否や復旧が確認できて初めて合格になる。

- XYZSearch は一時ディレクトリで起動した。通常版は Rust の debug ビルド。実際の HTTP、MCP、Chromium を使い、公開ページを取得した。利用中の索引は変更していない。
- 表の `W` は [test_workflows.py](../tools/test_workflows.py) のテスト名から `test_` を除いたもの。ほかの Python 試験名は `tools/test_名前.py` に対応する。Rust は `tools/verify-local.sh` 内の試験を指す。
- 固定データを使う場合は表に記載した。外部検索への切替、変更通知、LLM 異常応答などの再現にはローカルのテスト用サービスを使った。実モデルの回答は別に採点した。

## 改善後の再試験

**既存47件はすべて合格。** 42・43の質問、期待する回答、引用、遷移先は変えていない。変更前のバイナリで2件とも失敗を再現し、改善後はモデル呼び出し回数も検査した。下表は再試験時の判定。初回の失敗は後段の記録に残した。

|確認内容|実測結果|
|---|---|
|42 タイトル|回答と引用はともに `Example Domain`。操作0回、モデル呼び出し0回。|
|43 サイト内移動|Travel へ1クリックで移動。回答と引用はともに `It's Only the Himalayas`。モデル呼び出し0回。|
|モデル設定を外した追加試験|42と43が両方合格。日本語で指示したタイトル取得と Travel への移動でもモデルは呼ばれなかった。|
|W model_select_evidence|名称を尋ねる別の質問で実際の qwen2.5:1.5b を呼び出した。モデルの回答保留後、Rust が質問中の語と短いタイトルを照合して名称を復元した。回答・引用・根拠IDの検査に合格。|
|W catalog_names|Books to Scrape の一覧1〜20ページで日英各10問。静的HTMLの表紙画像の alt と、ブラウザから得た先頭書名・引用を比較。20件すべて一致し、取得元URLも正しかった。モデルは全件0回。同一サイト内の結果で、他のサイトでの正答率は未測定。|
|固定応答モデル|誤ったIDと原文にない回答は再試行後に unverified。再試行で正しい番号を選べた場合は completed。画面が変化しない上下スクロールは1操作で停止。|
|回帰試験|Rust 1,478件成功、失敗0件。通常版、軽量版、画面操作、日英OCR、抽出ワーカー、Compose の設定を確認。公開サイトを使う一括試験のうち、20ページの追加試験は別に実行。|

### 10万文書での再測定

日英各5万件の v4 合成索引を使い、debug ビルドで実施。プロセス内の100検索は p50 47.06 ms、p95 130.11 ms。HTTP は毎回サーバーを起動し、同時5件で100検索。先頭結果のトピックと外部切替なしを確認した。

|HTTP の測定条件|各回の p95（ms）|
|---|---|
|改善後の初回測定|113.89、106.62、104.88|
|交互測定の変更前|107.02、111.68、96.02|
|交互測定の改善後|114.43、126.36、102.31|

既存の判定基準500 msには全件合格した。**追加目標の100 ms以内は未達。** 同じ索引、同じホストで、変更前・改善後・改善後・変更前・変更前・改善後の順に比較した。共有CPU上の各3回の結果では差の原因を特定できない。実運用ビルドと専用環境での測定は未実施。

## 検索、管理、権限

|ID|操作と判定条件|実行した試験|結果|
|---|---|---|---|
|01|Chromium から「復旧試験」を local で検索。Recovery へのリンクが現れ、検索モードが保持される|browser、固定索引|合格|
|02|画面から「情報検索」「Rust」を登録し再読込。2テーマと保存したキーワードを復元。API から不正な名前と除外対象の起点も試す|browser、themes|合格|
|03|Python 公式チュートリアルの日英版を MCP で一括索引化。Python で両方がヒットし、日英の語句では各言語のページが1位になる|W bilingual_index|合格|
|04|自前索引にある語とない語を検索。auto で0件時のみ切替、local は0件のまま、external と hybrid はそれぞれ2件と3件|Rust modes_route_to_local_first_and_keep_firecrawl_local、固定検索元|合格|
|05|自前の検索処理をタイムアウトさせ、索引も利用不可にする。auto で代替検索に切り替わる|Rust auto_falls_back_on_timeout_and_unavailable_index、単独実行|合格|
|06|別のエージェントのトークンで接続し、許可外ツールと別所有者のジョブを要求。接続や結果参照を拒否|access、HTTP MCP・CLI・REST|合格|
|07|公開URLを直接取得できない利用者が未検索URLを指定。内部URL、非公開宛ての名前解決も拒否|agent、Rust read_page_refuses_urls_that_search_did_not_return ほか|合格|
|08|日付付きの固定記事を横断調査し時系列を確認。Reddit・YouTube・X の認証情報がないと各ソースに missing_credentials|Rust recent_tools_compare_dated_articles_over_mcp、agent|合格|
|09|調査レポートの引用番号を正しいものと範囲外のものに切替。有効な出典番号のレポートだけを採用|Rust research_only_publishes_reports_with_valid_source_numbers、固定応答|合格|

## ブラウザと取得操作

|ID|操作と判定条件|実行した試験|結果|
|---|---|---|---|
|10|TodoMVC を開き、別所有者の操作と終了を拒否。別の一時セッションに入力内容が漏れない|browser_backend|合格|
|11|同時1枠・有効期限1秒で2件目を拒否。1.5秒後は元のIDが無効で新規取得できる|browser_backend --expiry|合格・再試験|
|12|任意コード、長すぎる待機、許可外のキー、ファイル指定、13操作をそれぞれ拒否|browser_backend|合格|
|13|TodoMVC に入力し Enter で追加。再読取、チェック、スクロール後に完了済み項目の操作が現れる|interact|合格|
|14|一時操作列で追加した文字列が Markdown に反映される。操作権限がなければ拒否|interact|合格|
|15|v2 で開いた書籍一覧を同じ主体の MCP で2ページ目へ移動。v2 で In Her Wake を確認し、終了後の再操作は422|W interact_across_apis|合格|
|16|存在しない要素をクリックして失敗させる。直後に2枠を開け、3件目は拒否される|W action_failure_releases_capacity|合格|
|17|Example Domain の本文と JPEG を同時取得。Base64 と JPEG の先頭・末尾を確認。待機操作との併用は422|W screenshot|合格|
|18|動的に生成された日本語本文を Chromium で取得し、変換後のHTMLを確認|browser、固定ページと模擬 Firecrawl|合格|

## v2、巡回、Map

|ID|操作と判定条件|実行した試験|結果|
|---|---|---|---|
|19|認証失敗は401。閲覧者による取得・巡回関連の権限外要求と未対応形式を拒否し、許可された検索は成功|v2|合格|
|20|Books to Scrape の Markdown・HTML・リンク・元URLを確認。操作列と keepSession の両方で次ページへ移動|v2 --live|合格|
|21|空の索引で0件を確認後、Travel を MCP で巡回・索引化。再起動なしで検索、リンクとサイトマップを切った Map、v2 本文取得、ドメイン除外を確認|W index_search_map_read|合格|
|22|Map で Travel を発見。フラグメント違いと Example Domain を加え一括取得。3入力を2件にまとめ、1件ずつ次ページを確認|W discovery_and_batch|合格|
|23|深さ1、上限3、Travel のパスだけを指定。起点と該当ページの計2件で終了|W crawl_scope|合格|
|24|5件を上限として巡回開始直後に中止。cancelled になり処理件数が5件未満|W cancel_crawl|合格|
|25|Map 上限超過・不正な sitemap 値、深さ6、相対パス、101 URL、初回操作付きセッション保持、ニュースの本文取得を個別に拒否|W invalid_options、7条件|合格|
|26|固定のリンクとサイトマップで同一オリジンを維持。サブドメイン許可時もスキーム・ポート・ドメイン境界を確認|Rust map_keeps_every_candidate_on_the_seed_origin、map_subdomains_require_matching_domain_suffix_scheme_and_port ほか|合格|
|27|テーマ付き巡回で関連する外部リンクだけを選ぶ。robots、noindex、nofollow と転送先の制限も確認|Rust only_themed_walks_follow_relevant_external_anchors、crawl_obeys_robots_noindex_nofollow_and_announces_itself ほか、固定サイト|合格|

## 抽出、監視、文書

|ID|操作と判定条件|実行した試験|結果|
|---|---|---|---|
|28|Travel の先頭書名を CSS と XPath で独立に取得。どちらも `It's Only the Himalayas` で出典と検証結果が一致|W selectors、実際の抽出ワーカー|合格|
|29|書籍と名言の2ページから構造化抽出。入力2件がモデルへ渡り、出典順と Albert Einstein が一致|llm_extract、固定LLMと実際の検証ワーカー|合格|
|30|モデル無効・直接取得不可・外部スキーマ参照・内部URL混入ではモデル未呼出。入れ子の型違いと壊れた JSON は拒否|llm_extract、固定LLM|合格|
|31|Example Domain と Travel を同じ監視に登録。初回 baseline、次回 unchanged、未送信0件。停止後の変更履歴は空|W monitor_multiple|合格|
|32|監視を再起動してIDを確認。取得権限を外して実行を拒否し、戻すと自動実行。次回予定は60秒後、停止済みなら手動実行不可|monitor --live|合格|
|33|本文変更後に通知先が502を返す。次回に同じイベントIDで再送し、未送信件数が1から0へ戻る|Rust monitor_reports_changes_and_retries_only_pending_events、固定サイト・受信先|合格|
|34|同じ監視で403、410、復活を順に再現。403は incomplete、削除と再出現を別イベントとして履歴に保持|同上|合格|
|35|W3C の公開PDFを OCR 無効で取得。1ページ目が Dummy PDF file、OCR 対象は空|W pdf_without_ocr|合格|
|36|日英の画像PDFから「日本語の検索試験」と DOCUMENT TEST を復元。英語版を OCR 無効で渡すと拒否|documents --japanese、--ocr、合成画像|合格|
|37|合成 DOCX の日本語段落、XLSX の文字列と数値、PPTX の2番・10番スライドの順序を確認|documents|合格|
|38|壊れたZIP、過大な展開後XML、内部URL、Python がない環境で文書解析を拒否|documents、--missing-python|合格|

## ブラウザ Agent と実モデル

|ID|操作と判定条件|実行した試験|結果|
|---|---|---|---|
|39|固定応答で待機、Travel クリック、終了。Chromium の遷移先、出典2件、本文中の引用と操作数を確認|web_agent|合格|
|40|1操作で上限停止。権限不足、内部URL、存在しない引用、書込み、コード実行を拒否し、次の操作が成功|web_agent、固定LLM|合格|
|41|v2 extract にタイトルの JSON Schema を指定。値が Example Domain、出典が example.org であること|W model_extract、実LLM|合格|
|42|v2 agent にページタイトルと正確な引用を要求。移動せずに回答し、回答と引用の両方に Example Domain が必要|W model_direct、DOM|合格|
|43|書籍一覧から Travel を開き先頭書名を回答。3操作以内に正しいページに移動し、回答と引用の両方に先頭書名が必要|W model_navigation、DOM|合格|

## 運用と負荷

|ID|操作と判定条件|実行した試験|結果|
|---|---|---|---|
|44|索引をバックアップ・復元後に日英検索。秘密ファイルを含めず、破損・上書き・シンボリックリンクを拒否|restore|合格|
|45|軽量版をビルド。stdio でツール列挙、URL制限、認証情報なしの調査、Office と英語 OCR を確認|--no-default-features、agent、documents --ocr|合格|
|46|10万文書を作り、プロセス内の HTTP ルーターで100検索。全件ヒットし、p95 が500 ms未満|Rust local_search_100k|合格|
|47|同じ索引を別プロセスに読み込み、実HTTPで100検索。すべて先頭のトピックが一致し外部切替なし、p95 が500 ms未満|stack|合格|

## 初回試験の記録（改善前）

**47件中45件合格、2件不合格。** 実モデルは Ollama 0.12.6、qwen2.5:1.5b、CPU、コンテキスト4,096。採点は期待する文字列と遷移先をテスト側に固定した。モデルが生成した文章はそのまま正解とみなさない。

- 42 は HTTP 200 でタイトルは正しかった。引用にはドメインの用途を説明する本文が入り、タイトルを含まなかった。原文に存在する引用でも答えを裏付けるとは限らない。
- 43 は HTTP 422。診断時にローカルのモデル入出力を照合すると、Travel を開いた直後から `It's Only the Himalayas` が入力に含まれていた。モデルは上下にスクロール後、別の書名を回答して引用を空にした。XYZSearch がこの回答を拒否した。固定の一覧から書名を取る用途には、28 の CSS `article.product_pod` とフィールド `h3 a` で正しい結果を得られた。
- 43 の補足試験で、同じ操作上限と目標を qwen2.5:3b にも2回与えた。どちらも Travel に到達したが、100秒の制限で終了した。ほかの試験と CPU を共有したため、モデル間の速度比較には使えない。
- 11 の初回はワーカー起動直後に接続がリセットされた。HTTP 応答を待って再試験し、期限切れと枠の再利用を確認した。一括実行にも起動待ちを追加した。
- 46、47 は日英各5万件の短い合成文書で、`rustxng-index stats` で schema 4、100,000件を確認。日英交互に100クエリ、同時5件、local 指定。プロセス内は p50 20.81 ms、p95 55.48 ms。ループバックの HTTP は p50 44.41 ms、p95 66.12 ms。ページ取得、LLM、外部検索を含まない。どちらも1回の測定で、本番の応答時間は保証しない。
- Rust の試験実行は1,470件成功、失敗0件。既定で除外される10件のうち、切替と負荷の2件を別途実行した数を含む。3件は親試験が起動する補助処理。MySQL 1件、旧 Firefox レンダラー3件、保存済み応答の再評価1件は未実施。Python のシナリオ数と Rust の試験数は重複するため合算しない。
- この試験では Compose 構成の検証と個別コンテナの起動を行った。全サービスをまとめたデプロイ、Tailscale 上の別サーバーとの再比較、実契約のSNS API、実運用の Webhook 送信は対象外。

## 再実行

### ローカル回帰試験

[ローカル試験と10万文書の手順](acceptance.md)を参照。Python の検証には Playwright と Chromium、抽出には [抽出ワーカーの依存](extraction.md)、日本語 OCR には [文書解析の依存](documents.md)と Pillow、Noto Serif CJK Bold を用意する。

```bash
cargo build --locked --bins
binary="${CARGO_TARGET_DIR:-target}/debug/xyzsearch"
BROWSER_PYTHON=python3 EXTRACT_PYTHON=python3 LOAD_TEST=1 tools/verify-local.sh
python3 tools/test_documents.py "$binary" --ocr --japanese
```

軽量版の確認は通常版と別のビルド先で実行できる。

```bash
lite="$(mktemp -d)"
cargo build --locked --no-default-features --bin xyzsearch --target-dir "$lite"
python3 tools/test_agent.py "$lite/debug/xyzsearch"
python3 tools/test_documents.py "$lite/debug/xyzsearch" --ocr
```

### 公開サイトを使う結合試験

公開サイトを使う試験には専用の通常2枠と期限確認用1枠の capture、127.0.0.1:8090 の抽出ワーカーが必要。一括試験の URL は XYZ_BROWSER_URL と XYZ_TEST_EXPIRY_URL で変更できる。既存の検索サービスを停止する必要はない。ポートが空いているテスト環境でリポジトリのルートから実行する。公開サイトの本文、URL、応答時間が変わると結果も変わる。

```bash
docker compose build capture
docker compose run --rm -d --no-deps --name xyz-cases -p 127.0.0.1:3100:3000 capture
docker compose run --rm -d --no-deps --name xyz-expiry -p 127.0.0.1:3101:3000 \
  -e MAX_CONCURRENT_PAGES=1 -e XYZ_BROWSER_TTL_MS=1000 capture
python3 deploy/extractor/worker.py &
worker=$!
```

実モデルにはローカルの Ollama を 127.0.0.1:11434 で起動し、`ollama pull qwen2.5:1.5b` でモデルを用意する。実モデル試験を含めた一括実行は次の通り。失敗時も後続の試験を続け、最後に非ゼロで終了する。モデル指定を省略すると41と追加試験の model_select_evidence をスキップする。42と43は常に実行する。

```bash
XYZ_TEST_MODEL=qwen2.5:1.5b tools/verify-live.sh
```

個別に再現する場合は同じ環境で次を実行する。

```bash
export XYZ_BROWSER_URL=http://127.0.0.1:3100
XYZ_TEST_MODEL=qwen2.5:1.5b python3 tools/test_workflows.py "$binary" \
  Workflow.test_model_direct Workflow.test_model_navigation
python3 tools/test_workflows.py "$binary" Workflow.test_selectors
XYZ_TEST_MODEL=qwen2.5:1.5b python3 tools/test_workflows.py "$binary" Workflow.test_model_select_evidence
XYZ_TEST_CATALOG=1 python3 tools/test_workflows.py "$binary" Workflow.test_catalog_names
```

試験用に起動したプロセスを片付ける。

```bash
kill "$worker"
docker stop xyz-cases xyz-expiry
```
