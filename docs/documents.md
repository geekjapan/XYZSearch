# PDF、画像 PDF、Office 文書

MCP の full / crawler で parse_document を呼ぶか、同じ引数を認証付き POST /api/v1/tools/parse_document に送る。Compose の XYZSearch イメージには Poppler と英語・日本語の Tesseract 辞書が入る。Rust 単体版でこの機能を使うには Linux と Python 3 が必要。PDF には poppler-utils、OCR には tesseract-ocr と言語パックを追加する。

```json
{
  "url":"https://www.w3.org/WAI/ER/tests/xhtml/testfiles/resources/pdf/dummy.pdf",
  "ocr":"auto",
  "language":"eng+jpn"
}
```

- url は同一セッションの検索結果か、直接取得が許された公開 URL。代わりに data_base64 で文書そのものを渡せる。ファイルパスは受け付けない。デコード後の上限は 4 MiB。HTTP のツール経路では JSON 全体が 64 KiB までなので、大きなファイルには公開 URL または stdio を使う。
- ocr は auto でテキスト層が空のページのみ、always で全ページ、never でテキスト層のみを読む。language は Tesseract の言語名で既定は eng。日本語は jpn を指定する。画像によって誤認識があるため原文と照合する。
- markdown はプレーンテキストを空行で連結したもの。blocks は 1 始まりの number と text、ocr_pages は OCR を使ったページ番号を返す。
- PDF は先頭10ページ、DOCX は本文の段落、XLSX は最大100シートの保存済み値をタブ区切り、PPTX は最大100スライドの段落を抽出する。シートとスライドは内部ファイル番号順で、表示順と異なる場合がある。旧バイナリ形式、暗号化、画像やレイアウトの復元、数式の再計算には対応しない。
- 本文は合計約2万文字まで。途中で打ち切った場合は truncated が true になる。Office の展開は全体32 MB、個々の XML は8 MBまで。解析は同時2件、各45秒まで。

## 動作確認

python3 tools/test_documents.py target/debug/xyzsearch --ocr で英語画像 PDF と Office 3形式、破損ファイル、展開サイズ制限、内部 URL の拒否を確認する。日本語は Pillow、Noto Serif CJK、Tesseract の jpn 辞書を用意して --japanese を追加する。既存の read_pdf は引き続き Poppler のみを使う。
