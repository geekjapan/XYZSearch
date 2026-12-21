# 公開ページの監視と変更通知

MCP の full プロファイルで `monitor_create` に次の引数を渡す。登録とチェックには `XYZ_ALLOW_FETCH=1` が必要。制限付きエージェントには `fetch=true` と使うツール名を個別に許可する。

```json
{
  "urls": ["https://example.org/"],
  "interval_seconds": 3600,
  "notify": false
}
```

- 監視対象は公開 HTTP(S) URL が1〜10件。登録時には取得しない。返された `monitor_id` を使う。
- `monitor_check` に `{"monitor_id":"ID"}` を渡すと直ちに確認する。最初の正常な観測が比較基準になる。
- `monitor_list` は自分の監視設定を一覧表示する。`monitor_history` は監視 ID を受け取り、最新32件の差分を古い順に返す。
- `monitor_stop` は監視 ID を受け取り、自動・手動チェックと通知再送を停止する。過去の履歴は残る。実行中は完了を待って再試行する。

HTTP の場合は同じ JSON を Bearer 認証付きで `POST /api/v1/tools/monitor_create` などへ送る。stdio では手動チェックを利用できる。自動チェックには同じ `XYZ_JOB_DIR` で `xyzsearch serve` を起動する。サーバー側でも full プロファイル、取得権限、所有者の認証設定と `monitor_create`、`monitor_check` が必要。

`interval_seconds` は省略または0で手動、60〜2,592,000で自動。サーバーは起動時と以降約15秒ごとに実行期限を確認する。登録後の最初の確認は次の巡回時に実行する。定期実行は順番に処理し、取得時間や他の監視状況によって遅れることがある。手動と定期を合わせて同時チェックは1プロセス4件まで。同じ監視 ID は排他実行する。時刻は Unix 秒。保存先は `XYZ_JOB_DIR/monitors` で、再起動後も状態を保持する。エージェント名を所有者として使うため、別の利用者に同じ名前を割り当てない。

## 結果の読み方

| status | 意味 |
| --- | --- |
| created | 未確認 |
| baseline | 比較基準を記録 |
| unchanged | 内容は同一 |
| changed | 変更、追加、削除を検出 |
| incomplete | 取得失敗あり。failed_urls と履歴を確認 |
| stopped | 監視停止済み |

取得した本文全体の SHA-256 を比較する。取得元の時刻表示や広告などの変更も対象になる。履歴には変更前後のハッシュと、Markdown 先頭4,000文字で最初に異なる部分を含む最大400文字の抜粋を残す。Markdown に差がない場合は冒頭を返す。404 と 410 はページの不在とみなし、存在から不在への変化を removed、不在から存在への変化を added と記録する。その他の取得失敗時には前回の基準を保つ。

`noindex` の URL は再訪対象から外し、保存した抜粋、変更履歴、未送信の通知を削除します。対象がなくなると監視を停止します。`nosnippet` と `max-snippet` は保存する抜粋を制限します。

robots による拒否、確認画面、要ログイン、アクセス拒否、429 の URL は `paused_urls` に表示します。自動確認を休止して前回の正常な基準を保ちます。条件が整ってから `monitor_check` で手動確認してください。確認できた URL の定期実行を再開します。

## Webhook

通知は既定で無効。作成時に `webhook_url` で公開先を指定するか、サーバー管理者が `XYZ_WEBHOOK_URL` に設定した送信先を使う場合は `notify=true` を渡す。管理者設定は内部 URL も許可するため、信頼できる受信先のみ指定する。個別 URL を指定した場合はそちらを優先する。リダイレクトは追わない。

変更時だけ event_id、monitor_id、url、kind、checked_at、before、after、pending を JSON で POST する。監視対象の URL と本文抜粋が送信される。成功は HTTP 2xx。失敗時は次回チェックで古い通知から再送する。受信側は `Idempotency-Key` ヘッダーの値と同じ event_id で重複を除く。未送信分は pending_notifications で確認できる。未送信分と次回確認の対象数の合計が32件を超える場合は、配信が回復するまで新しい取得を保留する。

## ローカル試験

```sh
cargo test --locked --lib mcp::monitor
cargo build --locked --bin xyzsearch
python3 tools/test_monitor.py target/debug/xyzsearch --live
```

Rust テストはローカル固定サイトで本文変更、配信失敗、同一 ID による再送、ページ削除と再出現を確認する。Python テストは認証付き HTTP で権限と再起動後の保持を確認する。`--live` は example.org で定期実行と再取得も検証する。
