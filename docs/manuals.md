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
