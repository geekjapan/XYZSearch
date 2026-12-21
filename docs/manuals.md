# Rust と MDN の日英資料を取り込む

対象は Rust でプログラムを書くための入門・開発資料と、MDN の Web 技術リファレンス。本文は外部配布物なので Git に置かない。公開の確認に使った入力、変換結果、出典、ライセンスは同じ作業領域に保存する。公開サイトの巡回条件や掲載範囲は変わり得る。再収集前に各配布元の条件を確認する。

## 収集範囲と権利表示

[配布元の固定コミットと SHA-256](manual-sources.json) ごとに以下を選んだ。

- [Rust 公式サイト](https://github.com/rust-lang/www.rust-lang.org) の日英トップと、そこから直接参照される学習、ツール、用途のページ。公開トップのリンクと該当ロケールの Fluent メッセージを照合する。テンプレート中の変数や画像の代替テキストを省く。ライセンスは MIT を選択した。
- [The Rust Programming Language](https://github.com/rust-lang/book) と、[英語版から案内される](https://doc.rust-lang.org/book/appendix-06-translation.html) [日本語コミュニティ訳](https://github.com/rust-lang-ja/book-ja) の目次と章。MIT を選択した。英語版の配布テキストは Rust 1.99.1 以降と 2024 Edition、日本語訳は Rust 1.58 以降を前提としている。調査時に英語の公開トップが示す前提は 1.98.0 だった。公開 URL の確認に現在の目次を使い、本文の版はリポジトリのコミットで識別する。異なる版で同名の章が見つからない 18 件には原書全体への参照と `translation_scope=book` を記録した。
- [MDN 英語版](https://github.com/mdn/content) と [翻訳版](https://github.com/mdn/translated-content) から、両言語の公式サイトマップにある `Web/` 配下を選ぶ。寄稿者は Mozilla Contributors。本文は [CC BY-SA 2.5](https://creativecommons.org/licenses/by-sa/2.5/) で、Markdown の装飾、コードブロック、マクロ、コメントを省いた平文に加工した。[MDN の帰属表示](https://developer.mozilla.org/en-US/docs/MDN/Writing_guidelines/Attrib_copyright_license) に従い、ページ名、公開 URL、変更、クレジット、ライセンスへのリンクを各行に残す。日本語版から原文の URL と `l10n.sourceCommit` を参照できる。元コミットの記載がない 186 件は `null` で、英語の最新版を代入しない。

翻訳や別の版を重複扱いしない。80文字未満の本文、日本語を含まない日本語版、未公開の経路を除き、同一ソース・同一言語で本文の SHA-256 が一致する別 URL は `aliases.jsonl` に残す。検索のための抽出なので、原本の完全なレンダリングや翻訳の同時性は保証しない。派生資料を再配布する場合は出典と変更内容を添え、各ライセンスの原文と表示条件を維持する。

## 入力を用意する

各コミットの公開アーカイブを `https://codeload.github.com/{repo}/tar.gz/{sha}` から `{id}.tar.gz` として保存する。`id` は固定コミット一覧のキー。認証情報や閲覧セッションは使わない。変換器は圧縮ファイルのサイズ、ハッシュ、ルート、エントリーの種類と上限を確認する。再生成により配布物のバイト列が変わった場合は出典と差分を再確認する。

追加の入力も同じディレクトリに置く。各ホストの公開 `robots.txt` を `{host}.robots` として先に保存する。通信失敗や拒否、確認画面の場合は取り込まない。検証時点の `rust-lang.org/robots.txt` は HTTP 404 だったため、そのファイルだけは空で保存した。

| ファイル | 公開元 |
| --- | --- |
| `en-us.sitemap.xml.gz`, `ja.sitemap.xml.gz` | [MDN のサイトマップ一覧](https://developer.mozilla.org/sitemap.xml) にある各言語の gzip |
| `toc-en.html` | [Rust Book 目次](https://doc.rust-lang.org/book/toc.html) |
| `toc-ja.html` | [Rust Book 日本語版の目次付きトップ](https://doc.rust-jp.rs/book-ja/) |
| `rust-en.html`, `rust-ja.html` | [英語トップ](https://rust-lang.org/)、[日本語トップ](https://rust-lang.org/ja/) |

## 別の索引で検査する

Python 3.11 以降と v4 の `rustxng-index` を使用する。`work` は作業領域、`source` は更新を停止した既存索引、`base` は作業用索引だけを使うローカルサーバーの URL とする。

```bash
python3 tools/test_manual_archives.py
python3 tools/manual_archives.py "$work/archives" "$work/official"
rustxng-index backup "$work/backup" --index "$source"
rustxng-index restore "$work/backup" --index "$work/next"
rustxng-index import-jsonl "$work/official/pages.jsonl" --index "$work/next"
rustxng-index verify --index "$work/next"
rustxng-index inventory --index "$work/next" > "$work/inventory.json"
python3 -c 'import json;print(json.dumps(json.load(open("docs/quality-gate-results.json"))["rust"]))' > "$work/prior.json"
python3 tools/quality_gate.py --candidate "$base" --previous "$work/prior.json"
```

`report.json` に変換結果と入力ハッシュ、`urls.txt` に採用 URL、`manifest.jsonl` に各ページの出典を記録する。出力先は空きパスを指定する。承認前に既存 URL と追加 URL の集合が `inventory` と一致するか確認する。`quality_gate.py` は作業用サーバーの `XYZ_MCP_TOKEN` を環境から読む。90問の条件は [品質ゲート](../tools/quality_gate.py) と共通。

## 2026-12-21 の検証

[全順位、変更箇所、計測値とハッシュ](manual-results.json) を保存した。1,012件の v4 索引を複製して18,316件をインポートした。既存と重複する URL は4件。新しい19,324件は英語9,676件、日本語9,648件で、入力 URL の和集合と完全に一致し、`verify` のチェックサムも一致した。原本のダウンロードは5件とも成功した。アーカイブ変換は6.50秒、最大 RSS は98,204 KiB、インポートは0.89秒、最大 RSS は201,296 KiB だった。

同じ release ビルドでループバックのクリーンサーバーを起動し、外部検索を無効にして索引を交互に5回ずつ測定した。各回90問の順位は全て同じだった。p95 は各回の86番目の応答時間で、表は5回の中央値。メモリは `time -v` でサーバー起動から評価終了までの最大 RSS を測った中央値。

| 指標 | 元の索引 | 拡充後 |
| --- | ---: | ---: |
| 収録 URL | 1,012 | 19,324 |
| 日本語の上位5件 | 38/40 | 39/40 |
| 英語の上位5件 | 38/40 | 40/40 |
| Python の1位 | 40/40 | 40/40 |
| 上位10件に日英両方 | 10/10 | 10/10 |
| 検索 p95 | 2.608 ms | 3.577 ms |
| 索引サイズ | 12,569,006 B | 55,046,614 B |
| 最大 RSS | 46,328 KiB | 86,764 KiB |
| 公開ページの取得 | 4/4 | 4/4 |

公開ページの計測には両索引の別コピーを用意し、[4件の公開 URL](manual-results.json) に `crawl --workers 1 --max-pages 4 --max-per-host 1 --max-depth 0 --max-retries 0 --delay-ms 2000` を実行した。取得時間は順に11.99秒と10.11秒だった。アクセス拒否、失敗、再試行は0件。取得率は各ホスト1件の小さな標本に限られる。全件を個別に巡回していない。

### 既存の Rust 4問

収録は `inventory` の URL、候補は同じ索引の `rustxng-index search --limit 10000`、最終順位は `mode=local` の `/v2/search` で確認した。各段階とも [評価器](../tools/evaluate_search.py) と同じディレクトリ一致で判定した。元の索引では対象の起点が各1件あり、4問とも起点は字句検索の候補に入らなかった。

| 質問 | 対象の収録数 | 候補内の最初の順位／候補総数 | 最終順位 |
| --- | ---: | ---: | ---: |
| Rust 公式サイト 日本語 | 9 | 2 / 19 | 1 |
| Rust の特徴と用途 | 9 | 該当なし / 27 | 圏外 |
| getting started with Rust programming | 111 | 2 / 27 | 1 |
| Rust book understanding ownership | 111 | 1 / 47 | 1 |

日英別の改善は日本語1問、英語2問。[日本語の学習ページ](https://rust-lang.org/ja/learn)、[英語の入門章](https://doc.rust-lang.org/book/ch01-00-getting-started.html)、[所有権の章](https://doc.rust-lang.org/book/ch04-00-understanding-ownership.html) が該当した。日本語の残り1問では対象9ページに「特徴」「用途」の表記がなく、字句検索の一致数が不足した。語彙の違いを順位補正だけで回復できない。追加資料の確認では英語と日本語の所有権の節がいずれも2位、MDN の Fetch API の使い方がいずれも1位だった。

拡充後の同一索引に従来の順位付けを適用すると、日本語39問、英語40問、Python の1位39問、日英両方9問だった。短い見出しへの部分一致が優先され、同一ホストの上限で片方の言語が欠けた。v4 の通常の英数字検索では、先頭の識別子が見出しの独立した項目名と末尾のファイル名に一致し、全検索語がタイトルに揃う資料を、先頭20候補の中で優先した。特定のドメイン、問題文、回答 URL は使わない。従来の90問の基準ファイルと比べて順位が下がったのは `default.ja.03` の2→3位、`default.ja.15` の1→3位、`mixed.ja.01` の2→4位、`mixed.en.01` の1→3位で、いずれも対象範囲に残った。
