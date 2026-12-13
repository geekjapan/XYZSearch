# 目的を指定してブラウザを操作する

MCP の browser_agent は、最初のページを開いてから、設定済みの LLM に次の操作を選ばせる。リンクをたどるたびに新しい状態を観察し、最終ページの本文から引用を添えて回答する。ジョブ登録は不要で、結果を同じリクエストで受け取る。

## 必要な設定

- [ブラウザワーカー](browser.md)を起動し、XYZ_BROWSER_URL、XYZ_ALLOW_FETCH=1、full ツールセットを設定する。
- Compose では XYZ_LLM_MODEL と OpenAI 互換の XYZ_LLM_URL、XYZ_LLM_KEY を設定する。Rust 単体版では設定ファイルの [research] で enabled、base_url、api_key、model を指定する。ローカルの Ollama も利用できる。モデルの API は chat/completions の response_format で json_schema と oneOf を扱える必要がある。
- 制限付きエージェントには fetch と browser_agent、browser_create、interact、browser_close の全権限が必要。

```json
{
  "url": "https://books.toscrape.com/",
  "goal": "Travel カテゴリーを開き、最初の書籍名を英語の引用付きで教えてください。",
  "max_steps": 4
}
```

同じ JSON は認証付き POST /api/v1/tools/browser_agent でも使用できる。[v2 互換 API](v2.md) の POST /v2/agent では次のように指定する。

```json
{
  "urls": ["https://books.toscrape.com/"],
  "prompt": "Travel カテゴリーの最初の書籍名を調べてください。",
  "maxSteps": 4
}
```

## 結果の確認

status が completed のとき、answer に回答、quote に根拠として引用した本文またはタイトル、source_url に最後のページが入る。引用が取得済み Markdown またはタイトルに含まれることを検査する。主張と引用の対応は利用者が確認する。sources は訪問した URL、steps は操作と遷移先の記録。操作上限に達し、次の判断で回答が得られなければ status は step_limit となり、answer と quote は null になる。

- max_steps は1〜8で既定4。モデルに問い合わせる回数は最大で操作上限に1を足した回数。制限時間は research.deadline と100秒の短い方。終了処理は別途最大5秒。完了時やエラー時にセッションを閉じる。ワーカー自体の有効期限も適用される。
- 目的、閲覧 URL、本文の抜粋、リンクのラベル、操作履歴をモデルに渡す。秘密情報を含む URL や目的は入力しない。外部への送信を避ける場合は信頼できるローカルモデルを使う。
- 各観察で取得した先頭40件の操作候補に含まれるリンクのみを番号で選べる。他の選択肢はスクロール、待機、回答。入力、フォーム送信、任意のコード・URL・セレクタの実行はモデルに許可しない。リンクのクリックでサイト側の処理が走ることはある。開始時と異なるオリジンへの遷移を検出すると、遷移先の内容をモデルに送らずに終了する。

モデルに渡す Markdown からは長いリンク先を除き、クリック候補には同一オリジンのリンクだけを使う。目標で名指しされたリンクがある場合はその候補を優先し、既に開いたタイトルと同じラベルを除く。リンクの選択はモデルが行う。明示的に別のリンクを操作したい場合は interact を使う。

## 実行試験

XYZ_BROWSER_URL を設定し、python3 tools/test_web_agent.py target/debug/xyzsearch を実行する。試験は Chromium で公開デモを読み、ローカルで起動する固定応答のモデルで操作、出典、権限、上限、失敗後の解放を確認する。実際のモデルが適切な回答を生成するかはモデルごとに異なる。
