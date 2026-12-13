# ブラウザ操作

Compose の capture は撮影とブラウザ操作を提供する。操作には XYZ_ALLOW_FETCH=1 と full または crawler ツールセットを使う。制限付きエージェントには fetch と利用するツール名を個別に許可する。Rust 単体版では XYZ_BROWSER_URL に信頼できる専用ワーカーを指定する。ワーカーに利用者認証はないため、外部に公開しない。

```sh
docker compose build capture
docker compose run -d --rm --name local-browser --no-deps -p 127.0.0.1:3100:3000 capture
export XYZ_BROWSER_URL=http://127.0.0.1:3100
export XYZ_ALLOW_FETCH=1
xyzsearch mcp --profile clean --tools full
```

## セッションを継続する

1. browser_create に `{"url":"https://demo.playwright.dev/todomvc/"}` を渡す。応答の session_id は秘密として扱う。controls に操作候補の CSS セレクタとラベル、markdown に取得した本文が入る。
2. interact に次の引数を渡す。SESSION は応答の session_id に置き換える。
3. 同じ session_id と空の actions で再取得できる。終了時は browser_close に `{"session_id":"SESSION"}` を渡す。

```json
{
  "session_id": "SESSION",
  "actions": [
    {"type":"wait","selector":".new-todo"},
    {"type":"write","selector":".new-todo","text":"XYZSearch fixture"},
    {"type":"press","key":"Enter"},
    {"type":"click","selector":".toggle"},
    {"type":"scroll","direction":"down"},
    {"type":"scrape"}
  ]
}
```

## 取得前にまとめて操作する

scrape_page に url と同じ actions 配列を渡せば一時セッションで操作後の本文を取得できる。形式は通常の formats で選ぶ。操作列の途中にある scrape は DOM の読み込みを待つ。応答は最後の状態のみ。直接操作は外部サイトにデータを送信し得るため、操作が許可されたサイトに限定する。任意コード、ファイル操作は受け付けない。

- 1回の操作列は最大12件。wait は CSS セレクタまたは milliseconds を指定する。時間指定は各5秒、計10秒以下。write の text は4,096バイトまで。
- セッションの有効期間は作成から既定120秒。XYZ_BROWSER_TTL_MS で1秒から600秒に変更できる。ワーカー再起動で破棄される。同時に開ける数は撮影と共有で標準2件。操作中の失敗でセッションが終了することがある。
- 同じ認証主体だけが操作できる。管理トークンの共有を避ける。ワーカーのネットワークから内部ネットワークへの送信も制限する。
- HTTP では同じ引数を Bearer 認証付き POST /api/v1/tools/{ツール名} で送る。ワーカー起動後の確認には python3 tools/test_browser_backend.py と python3 tools/test_interact.py target/debug/xyzsearch を使用する。
