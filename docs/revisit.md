# 再クロール中の検索負荷をローカルで再現する

`revisit` はプロセス内の `/crawl` を並行して呼び、同じ 18 ページを繰り返し取得します。
検索の計測は同じホストで別に実行します。検索インデックスは変更しません。

1. UTF-8 の `pages.jsonl` を用意します。各行に `lang` と `body` の文字列が必要です。
   `en` と `ja` から、空白以外の本文がある先頭 9 件ずつを使います。
   本文は HTML エスケープして埋め込みます。入力の `url` は使いません。
2. 依存パッケージが手元にある状態でビルドし、空の制御ディレクトリを指定して起動します。
   `PageReader` はプロキシ設定があると取得を拒否するため、子プロセスの環境から外します。

   ```sh
   cargo build --offline --locked --release --example revisit
   control=$(mktemp -d)
   env -u HTTP_PROXY -u HTTPS_PROXY -u ALL_PROXY -u http_proxy -u https_proxy -u all_proxy \
     "${CARGO_TARGET_DIR:-target}/release/examples/revisit" pages.jsonl "$control" &
   pid=$!
   ```

3. `$control/progress.json` が現れ、`errors` が 0 であることを確認してから、検索を計測します。
   1 バッチは深さ 1 の 3 クロールです。各クロールは起点とそこからリンクした 5 ページを取得します。
   `revisit.example` の接続先は `127.0.0.1` の一時ポートに固定しています。
   HTML は `Cache-Control: no-store` で返し、`robots.txt` は通常どおりキャッシュします。
4. 計測後、同じシェルで停止を指示し、終了コードと最終集計を確認します。

   ```sh
   touch "$control/stop"
   wait "$pid"
   cat "$control/progress.json"
   ```

各バッチの終了時にファイル全体を入れ替えます。正常時は次の関係が成り立ちます。

- `pages` は HTML の取得回数で、`batches` の 18 倍です。
- `languages.en` と `languages.ja` はそれぞれ `batches` の 9 倍です。
- `robots` は `robots.txt` の取得回数です。
- `errors` は検証の失敗件数です。予定外のリクエスト、取得回数の過不足、応答の URL・言語・本文ダイジェストの不一致、空の Markdown を検出すると異常終了します。

停止指示が届くと進行中のバッチを終えて終了します。1 バッチの制限は 6 秒、全体の制限は 180 秒です。
制限時間を超えた場合も終了コードは 0 以外になります。
