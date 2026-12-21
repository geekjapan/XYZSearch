# .NET API の英語資料をオフラインで取り込む

[dotnet/dotnet-api-docs の固定版](https://github.com/dotnet/dotnet-api-docs/tree/7cc99ae4d80a97e5c033e190f2e864130dd2d530) にある XML から検索用の平文を作る。Microsoft Learn のサイトマップは掲載 URL の確認だけに使う。個別のページは取得しない。サイトマップでの掲載確認では、各ページの応答や現在の掲載状況、原文との完全な一致までは確認できない。

## 入力を確認する

[固定した URL、版、SHA-256](dotnet-sources.json) に一致する保存済みの入力を使う。Git には原本、サイトマップ、変換した本文を追加しない。

| 置き場所 | ファイル | 保存した内容 |
| --- | --- | --- |
| `$archives` | `dotnet-api-docs.tgz` | GitHub の `main` 配布書庫。PAX の `comment` が固定コミットと一致する |
| `$archives` | `ms-dotnet-72` から `ms-dotnet-83` | `sitemaps` に記載した英語版の XML 12件 |
| `$publication` | `ms-index` | [サイトマップ一覧](https://learn.microsoft.com/_sitemaps/sitemapindex.xml) |
| `$publication` | `learn.microsoft.com.robots` | [公開規則](https://learn.microsoft.com/robots.txt) の HTTP 200 応答本文 |
| `$publication` | `codeload.github.com.404` | [配布ホストの公開規則](https://codeload.github.com/robots.txt) の HTTP 404 応答本文。固定した14バイトと照合する |

`main` の配布内容は変わる。同じ結果には保存した書庫が必要になる。入力を更新するときは [取得条件](crawl-policy.md) と権利表示を再確認する。過去の応答を次の取得の許可には使えない。

## 生成と照合

Python 3.11 以降で実行する。出力先には未使用のパスを指定する。変換器は書庫内の XML をメモリー上で読み、コード例を収録しない。外部との通信や原本のコードの実行は行わない。

```bash
python3 tools/test_dotnet_archives.py
PYTHONHASHSEED=9001 python3 tools/dotnet_archives.py "$archives" "$publication" "$work/dotnet"
PYTHONHASHSEED=37 python3 tools/dotnet_archives.py "$archives" "$publication" "$work/repeat"
diff -qr "$work/dotnet" "$work/repeat"
sha256sum "$work/dotnet/"{pages.jsonl,manifest.jsonl,report.json}
```

`pages.jsonl` の各行には `url`、`lang`、`title`、`body` が入る。`manifest.jsonl` の同じ行に、対応する掲載 URL、サイトマップ名、版、原本パス、文書 ID、本文の SHA-256、変更点、帰属情報を残す。`report.json` で入力ハッシュ、除外理由別の件数、出力ハッシュを確認する。

[原本の権利表示](https://github.com/dotnet/dotnet-api-docs/blob/7cc99ae4d80a97e5c033e190f2e864130dd2d530/ThirdPartyNotices) では、文書を Microsoft と寄稿者が [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) で提供している。本文を利用する際は対応する `manifest.jsonl` の帰属・変更表示と、出力した `LICENSE`、`ThirdPartyNotices` を一緒に保存する。

## 採用条件

1. 英語版の `loc` にある完全な URL を使う。公開規則が許可し、同じパスに複数の候補がないものに絞る。`view` は `net-11.0`、`net-11.0-pp`、`windowsdesktop-11.0` に限定する。
2. 型とメンバーの `DocId` を原本パス、`xml/FrameworksIndex/<view>.xml`、公開 URL と照合する。`xml/_filter.xml` の非掲載指定、内部用、継承指定付きの説明、明示的なインターフェイス実装を除く。同じ URL のオーバーロードは、異なる単語に含まれる英字が最も多い一つを選ぶ。
3. 概要を必須とし、値、戻り値、解説、型引数と引数の説明を抽出する。識別子への参照や定型句を除き、異なる英単語に含まれる英字が80字以上あるものを残す。そのうち6ページ以上で共通する連続7語を文字数から除き、再度80字以上を求める。この値が `prose_letters` になる。
4. Unicode NFKC、大文字小文字、空白を正規化した本文が同じ場合、または説明の単語集合の Jaccard 係数が 5/6 以上の場合、書庫順で先のページを残す。この判定では意味の近い説明をすべて検出できるとは限らない。

## 2026-12-21 の照合結果

上記の手順で2回生成し、5ファイルすべての内容が一致した。掲載候補94,753件から、版や原本との照合などで6,321件、説明不足で48,011件、頻出表現の除外で12,265件、本文の重複や類似で3,215件を除いた。残る24,941件は `net-11.0` が10,826件、`net-11.0-pp` が3,024件、`windowsdesktop-11.0` が11,091件。

全行の URL と本文を照合し、サイトマップの掲載 URL、原本の版別文書 ID、出典情報が一致した。検索用候補の件数であり、既存索引との重複判定や検索順位の検証は別途行う。

| ファイル | SHA-256 |
| --- | --- |
| `pages.jsonl` | `8c3cab306585885cbf6c617883e13591074a83d633f2b3ed6fd486fe21081f5d` |
| `manifest.jsonl` | `1fe70869c8fbe543baf3dd2d80018ee5919414e0f0c7ac739d4ba91c6a726236` |
| `report.json` | `f84596fdc0174432a6694f09cfda7b9dd2e94f839732e6382e41f5e22ba228ae` |
