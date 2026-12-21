# ブラウザの操作候補と差分の検証

[使い方と上限](browser.md#役割と名前で操作する)を参照。操作候補を指定すると、既存の capture ワーカーが同じ Chromium セッションを使って読み取る。利用者に CDP 接続や任意コードの実行権限を渡さない。

## 参照元と採用範囲

RustScrapling の固定版 `e63d7706680e727c5e52bfca7bf58faa72a58518` の [ax_snapshot.rs の要素選別と識別](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-browser/src/ax_snapshot.rs#L108-L164)と[差分の分類](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-browser/src/ax_snapshot.rs#L251-L296)を参照した。上流は [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE)。コードや試験用の資料は取り込まず、既存のセッション管理に合わせて実装した。依存パッケージ、常駐サービス、ページ取得の経路は増えていない。

従来は HTML から CSS セレクタとラベルを返していた。今回の追加情報は指定範囲の候補だけを [Chromium の Accessibility.getPartialAXTree](https://chromedevtools.github.io/devtools-protocol/tot/Accessibility/#method-getPartialAXTree) で調べる。親要素の最初の子の名前を誤って使わないように、各要素自身の役割と名前を確認する。状態は DOM の選択・展開・無効化などの属性やプロパティから読み取る。別フレーム、Shadow DOM の内部、標準の CSS で指定できない範囲は対象外。

ワーカーは直近の要素をメモリ内で保持し、外部には無作為な参照 ID を返す。操作の直前に、同じ範囲と位置に元の要素があること、役割・名前・状態やリンク先が変わっていないことを確認する。名前で指定したときは一覧の上限外も含めて同名候補を確認する。操作は保存した実物の要素に対して行う。エラー時に別の候補で再試行しない。画面内のスクリプトが行うすべての変更や操作先で起きる処理を事前に判定することはできない。

操作中にフォームが自動で空になる場合も、`write` の直前の値と送った値をセッション専用のメモリ上で照合する。反映された文字列をタイトル、本文、属性、操作名と差分から取り除く。既知の値を別ページに渡さず、非表示にする箇所の番号だけをブラウザーへ戻す。終了時に消去し、128種類か合計65,536バイトを超える書き込みは実行前に停止する。サイトが値を要約、分割、変換して再表示する場合の完全な秘匿は保証できない。公開ページの操作に認証情報を入力しない。

## ローカル試験

Node.js 22.18 以降、Playwright、Chromium を用意する。日英の画面は [accessibility.test.cjs](../deploy/capture/accessibility.test.cjs) 内で生成し、実際のワーカーのハンドラーに渡す。Chromium の通信はオフラインに設定し、試験ページだけをローカルで供給する。

```sh
export NODE_PATH="$PWD/tools/page-renderer/node_modules"
node --test deploy/capture/sessions.test.cjs deploy/capture/accessibility.test.cjs
cargo test --locked --offline --lib -- browser:: browser_document_preserves browser_sessions_accept web_agent
cargo test --locked --offline --test mcp --test access_pages --test agent_integration_v070
```

Chromium で同名候補、分岐と復帰、要素・範囲・リンク先の差し替え、入力、確認画面、ページ移動、所有者違い、別セッション、終了、期限切れを確認した。試験で記録した誤操作と入力値の混入はどちらも 0 件。既存の capture を含む 24 件が通過した。Rust 側では模擬ワーカーと MCP、v2 の入出力、操作権限を検証した。Compose イメージでの起動と実サイトでの操作は今回の測定に含めていない。

## 1 セッションの応答量とメモリ

Linux 上で Node.js 22.22.0、Playwright 1.65.2、Chromium 159.0.8154.6 を使用。日英のボタン 40 個のうち 1 個だけを同じ CSS 操作で毎回切り替えた。各方式で Node と Chromium を新たに起動し、1 セッションで 3 回の準備後に 31 回測った。条件の順序を交互に反転して 5 周した。各セッションのページ取得は最初の 1 回だけで、追加取得は 0 件。

```sh
for mode in none full diff
do
  XYZ_MEASURE_ACCESSIBILITY="$mode" node --test deploy/capture/accessibility.test.cjs
done
```

変更前は `3e4b0fc` に `accessibility.test.cjs` だけをコピーして `none` を実行した。時間は操作要求からワーカー応答の JSON 化までで、ネットワーク転送と Rust 側の本文変換は含めない。応答全体は内部の HTML とレイアウト情報を含む。表は各回の中央値と p95 の 5 周の中央値、括弧内は p95 の最小値と最大値。RSS はセッション作成後に 10 ミリ秒間隔と各応答時点で Node と Chromium のプロセスを合計し、5 周での最大を示す。共有ページが重複する可能性がある。

| 条件 | 操作候補のバイト数 | 応答全体のバイト数 | 中央値 ms | p95 ms | 最大 RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| 変更前 | 0 | 2,818 | 34.0 | 47.0 (34.4〜53.1) | 493.8 |
| 追加指定なし | 0 | 2,818 | 33.4 | 46.7 (35.0〜51.0) | 498.0 |
| 全件 | 3,914 | 6,749 | 49.7 | 58.0 (55.9〜66.4) | 533.0 |
| 差分 | 164 | 2,999 | 49.8 | 57.1 (55.4〜63.4) | 533.0 |

この画面では差分にすると操作候補の部分が 95.8%、応答全体が 55.6% 減った。差分でも画面を再確認するため、応答時間と最大 RSS は全件とほぼ同じだった。候補の入れ替わりが多い画面では削減量が変わる。capture の実行用ソース合計は 24,219 バイトから 39,708 バイトに増えた。これは TypeScript、CommonJS の合計で、コンテナや Rust 実行ファイルのサイズは含めていない。
