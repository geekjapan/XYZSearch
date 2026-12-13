# Firecrawl 主要機能の実装計画

基準は 50c7de1。単一 MCP と認証付き HTTP から検索、収集、操作、監視を利用できるようにする。軽量版では追加サービスが必要な操作だけ設定エラーを返す。

## 進め方

- [x] 既存のツール、権限、公開 URL 検査、同梱 Playwright の実行経路を確認する。
- [x] Playwright でブラウザ状態を持ち、Rust でコマンドと呼び出し権限を検証する。セッションは所有者とランダム ID で識別する。
- [x] ブラウザ、Rust 側のツール、HTTP 変換を分けて検証する。監視の永続状態は Rust が管理し、同一監視の同時実行を防ぐ。
- [x] 公開面のテストを機能単位で追加する。ローカルで検証した結果を順に main に反映する。PR と GitHub CI は使わない。

## 依存関係と受入条件

20 → 21 → 22 → 23 の順に接続する。24〜27 の各機能は既存の取得処理と権限制御を再利用し、28 は 20〜21 と 25 を使う。番号順に確認し、チェックは実装・試験後に更新する。

### P0 [#20](https://github.com/geekjapan/XYZSearch/issues/20) Browser Sandbox とセッション管理

独立したブラウザを開き、所有者だけが利用・終了できる。期限、同時数、公開URLの制限を設ける。 対象は `deploy/capture, src/mcp/browser.rs`。

- [x] 異なる利用者、終了後、期限切れ、内部URLを拒否し、公開ページを表示できる。

### P0 [#21](https://github.com/geekjapan/XYZSearch/issues/21) Interact でページを継続操作

同じページでクリック、文字入力、キー操作、スクロール、待機、再抽出を実行する。 対象は `deploy/capture, src/mcp/browser.rs`。

- [x] 複数回の呼び出しで状態と遷移後の本文を確認する。無効な操作を拒否する。

### P0 [#22](https://github.com/geekjapan/XYZSearch/issues/22) Scrape Actions

scrape_page で操作列を適用した後のページを取得し、一時セッションを破棄する。 対象は `src/mcp/mod.rs, deploy/capture`。

- [x] 操作後のMarkdownに変更が現れ、通常の取得と権限制限を維持する。

### P1 [#23](https://github.com/geekjapan/XYZSearch/issues/23) Firecrawl v2 互換API

既存の認証とツール権限を適用する変換層を追加する。検索、取得、一括取得、巡回、進捗、Map、ブラウザ操作を扱う。 対象は `src/web`。

- [x] HTTPで主要な成功応答、ジョブ状態、認証拒否、未対応指定の明示を確認し、対応範囲を記載する。

### P1 [#24](https://github.com/geekjapan/XYZSearch/issues/24) Map の探索範囲を拡張

サイトマップ、リンク、検索結果から関連URLを収集し、範囲、検索語、上限を指定できるようにする。 対象は `src/extract.rs, src/mcp, src/web`。

- [x] 追加URLの発見、範囲外の排除、重複排除、上限、既定のローカル動作を確認する。

### P1 [#25](https://github.com/geekjapan/XYZSearch/issues/25) LLMによる汎用構造化抽出

取得した本文と依頼文から任意の構造を抽出し、指定したJSON Schemaで検証して出典と返す。 対象は `src/mcp, src/deep_research.rs`。

- [ ] ローカル互換LLMの正常・不正出力、設定なし、取得権限を確認する。

### P1 [#26](https://github.com/geekjapan/XYZSearch/issues/26) Change Tracking・Monitor・Webhook

定期取得、履歴と差分、変更時のWebhook通知を提供する。 対象は `src/mcp, src/web`。

- [ ] 初回と無変化を区別し、変更時のみ通知する。再起動、停止、送信失敗と権限を検証する。

### P2 [#27](https://github.com/geekjapan/XYZSearch/issues/27) PDF OCR とOffice文書解析

画像PDFをOCRで読み、Word、Excel、PowerPoint文書からテキストと構造を抽出する。 対象は `src/mcp, deploy`。

- [ ] 固定文書で読取結果、破損文書とサイズ制限、未設定時の挙動を確認する。

### P2 [#28](https://github.com/geekjapan/XYZSearch/issues/28) ブラウザ操作を含む自律型Agent

目標、URL、ステップ上限を受け、観察・判断・操作・再取得を繰り返し、根拠と結果を返す。 対象は `src/mcp`。

- [ ] 複数ステップの実行、上限停止、不正操作拒否、セッション解放を確認する。

## 検証

MCP は stdio と HTTP でツール公開範囲を、REST は Bearer 認証と実際の JSON 応答を検証する。公開サイトの動作はネットワークの影響を受けるため、ローカルの固定データで失敗時の挙動も確認する。既定のローカル検索で外部送信が発生しないこと、取得・ジョブ・操作に上限があること、ブラウザを閉じて再び開けることを確認する。実行時間・上限や実測できない点は試験記録に明記する。
