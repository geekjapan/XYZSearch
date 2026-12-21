# ブラウザ操作

Compose の capture は撮影とブラウザ操作を提供する。操作には XYZ_ALLOW_FETCH=1 と full または crawler ツールセットを使う。制限付きエージェントには fetch と利用するツール名を個別に許可する。Rust 単体版では XYZ_BROWSER_URL に信頼できる専用ワーカーを指定する。ワーカーに利用者認証はないため、外部に公開しない。

```sh
docker compose build capture
docker compose run -d --rm --name local-browser --no-deps -p 127.0.0.1:3100:3000 capture
export XYZ_BROWSER_URL=http://127.0.0.1:3100
export XYZ_ALLOW_FETCH=1
xyzsearch mcp --profile clean --tools full
```

## 取得先の制限

Rust 本体と capture は同じ版に更新する。セッション作成、操作付き取得、撮影、組み込み描画の開始時に Rust 側で [robots.txt の規則](crawl-policy.md)を確認し、対象のオリジンと選択済みの規則を内部の `robotsPolicy` で渡す。ワーカーは規則がない要求を受け付けない。MCP と公開 REST API の利用者がこの項目を指定する必要はない。

- Chromium はセッション開始時の規則を各要求に適用する。別オリジンの文書やスクリプトは規則を確認できないため読み込まない。外部 CDN を使うページでは表示内容が不足する場合がある。
- 自動描画と撮影では確認済みの URL に限定する。パスフィルター付き巡回で capture を使う場合は、Rust の正規表現をワーカーが評価できないため追加リソースを要求しない。単体版の Firefox レンダラーは各リソースを Rust に問い合わせ、描画中のメイン文書の差し替えを拒否する。
- 自動操作ではページ全体の `nofollow` とリンク単位の `rel` を確認する。利用者が明示的に指定する操作は、許可されたサイトでのみ実行する。
- この制御は同梱ワーカー向け。外部の Firecrawl や独自レンダラーが内部で行う通信は、そのサービス側でも制限する。

メイン文書が確認画面やログイン要求になった場合、ブラウザ操作は本文や操作候補を返さず、セッションを閉じる。エラー末尾の `[challenge]` などを確認し、[取得できなかった理由と対処](access-pages.md)に従って情報源を選び直す。

ブラウザが返す `visibility` は、本文や操作候補の表示判定に使えた情報を示す。`computed_styles` ではブラウザの計算済みスタイルも参照する。DOM の照合に失敗した場合は `html_only` となる。[本文の選別と判定の限界](visibility.md)を参照。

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
