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

## 役割と名前で操作する

`browser_create` と `interact` では `accessibility` を指定したときだけ、既存の `controls` と本文に操作候補の一覧または差分を追加する。例えば、画面上の設定パネルを調べるには `interact` に次の引数を渡す。

```json
{"session_id":"SESSION","actions":[],"accessibility":{"scope":"#panel","max_depth":8,"max_items":40,"max_chars":4096}}
```

初回は `accessibility.mode` が `full` で、`items` には `{"ref":"2ec31c5d90bee2bb48f1cd36","role":"button","name":"設定","state":{"expanded":false}}` のような候補が入る。パネル内の「設定」が一つなら、役割と名前の完全一致で指定できる。

```json
{
  "session_id":"SESSION",
  "actions":[{"type":"click","target":{"role":"button","name":"設定"}}],
  "accessibility":{"scope":"#panel","diff":true}
}
```

同じ範囲と上限で前回の一覧が残っていれば `mode` は `diff` となる。追加した候補は `added`、消えた参照 ID は `removed`、名前や状態が変わった候補は `changed` に入る。前回の一覧にこの差分を適用する。例えば設定パネルが開くと、同じ `ref` の `expanded` が `true` になり、新しい項目が `added` に入る。新しいページや範囲では再び `full` が返る。

- `scope` はメイン文書で一つの要素を指す CSS セレクタ。既定は `body`、最大 512 バイト。範囲は操作候補に適用する。通常の `controls` や本文の範囲は変わらない。
- 既定値は上の例と同じ。範囲のルートを深さ 0 とし、深さは 1〜16、候補数は 1〜80、名前の合計は Unicode 文字で 1〜4,096。名前が 160 文字を超える候補や無名の要素は操作対象にしない。最大 2,048 要素を走査する。`truncated` が真なら範囲を絞って読み直す。
- `click`、`write`、`press` の対象には `selector` または `target` を使う。同名のボタンは、内容を確認した上で `"target":{"ref":"2ec31c5d90bee2bb48f1cd36"}` のように前回の実際の ID を指定する。候補が曖昧、要素が差し替わった、名前・状態・リンク先が変わった等の場合は操作を止める。空の `actions` で再取得し、操作列を丸ごと再送しない。成功済みの操作は取り消されない。
- 参照は同じ利用者の同じセッション内で保持し、画面遷移、終了、期限切れで破棄する。操作付きの一時取得では使えない。既存の権限、操作数、サイト側の制限を適用する。自動エージェントが選べる操作は増えない。
- パスワード欄、ファイル、非表示の項目を候補に含めない。入力欄の値を一覧に載せず、継続セッションでは現在の入力値がタイトルや本文にそのまま反映された場合も該当部分を除く。サイトが加工・送信した内容を取り消すことはできない。秘密情報は入力しない。明示した原文取得は従来どおり抽出前の HTML を扱う。

[実装の参照元と Chromium での検証結果](browser-controls.md)も参照。

## 取得前にまとめて操作する

scrape_page に url と同じ actions 配列を渡せば一時セッションで操作後の本文を取得できる。形式は通常の formats で選ぶ。操作列の途中にある scrape は DOM の読み込みを待つ。応答は最後の状態のみ。直接操作は外部サイトにデータを送信し得るため、操作が許可されたサイトに限定する。任意コード、ファイル操作は受け付けない。

- 1回の操作列は最大12件。wait は CSS セレクタまたは milliseconds を指定する。時間指定は各5秒、計10秒以下。write の text は4,096バイトまで。
- セッションの有効期間は作成から既定120秒。XYZ_BROWSER_TTL_MS で1秒から600秒に変更できる。ワーカー再起動で破棄される。同時に開ける数は撮影と共有で標準2件。操作中の失敗でセッションが終了することがある。
- 同じ認証主体だけが操作できる。管理トークンの共有を避ける。ワーカーのネットワークから内部ネットワークへの送信も制限する。
- HTTP では同じ引数を Bearer 認証付き POST /api/v1/tools/{ツール名} で送る。ワーカー起動後の確認には python3 tools/test_browser_backend.py と python3 tools/test_interact.py target/debug/xyzsearch を使用する。
