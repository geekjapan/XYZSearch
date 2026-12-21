# PHP 公式マニュアルから検索用の抜粋を作る

Python 3.11 以降で [tools/php_archives.py](../tools/php_archives.py) を使う。変換器はネットワークに接続せず、ローカルの公開目録と原稿から平文を作る。配布物、取得記録、変換結果は Git の外に保管し、検索実験に限って使う。

## 配布条件を確認する

[英語版](https://www.php.net/manual/en/copyright.php)、[日本語版](https://www.php.net/manual/ja/copyright.php)、[拡張機能版](https://www.php.net/manual/extensions/copyright.php) の著作権者は PHP Documentation Group。各版の表示は © 1997-2026、Creative Commons Attribution 3.0 以降。今回は [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/) を選んだ。ページ名、公開 URL、著作権者、ライセンスとそのリンク、加工内容、原稿のリポジトリ、コミット、パスを各行の出典として保持する。

新しく取得する場合は[取得規則](crawl-policy.md)と配布先の条件を確認する。各オリジンでHTTPS の `/robots.txt` を要求ごとに確認し、クエリを含む要求先を `archive_policy.Robots` で判定する。自動転送を無効にし、転送先も要求前に確認する。同一ホストへの要求は最低3秒空け、より長い待機指定を守る。認証、確認画面、拒否、索引制限、不明な規則があれば止める。`www.php.net/distributions/` は取得禁止。原稿には PHP プロジェクトが別途公開する公式リポジトリを使う。

## 固定入力をそろえる

2026-12-21 の検証に使った7ファイルを `$work/php-input` に置く。ハッシュは変換器の `INPUTS`、原稿のコミットは `REVISIONS` にある。目録と取得規則は変更されるため、同じ版の再現には記録時のファイルを使う。ハッシュが変わった場合は停止し、収録範囲、内容、条件を改めて確認する。

| ファイル | 入力元 |
| --- | --- |
| `www.php.net.robots` | [PHP の取得規則](https://www.php.net/robots.txt) の応答本文 |
| `codeload.github.com.robots.404` | [GitHub 配布元の取得規則](https://codeload.github.com/robots.txt) で記録した HTTP 404 の本文 |
| `en.json` | [英語版の公式検索目録](https://www.php.net/js/search-index.php?lang=en) |
| `ja.json` | [日本語版の公式検索目録](https://www.php.net/js/search-index.php?lang=ja) |
| `en.tar.gz` | [php/doc-en の固定版](https://codeload.github.com/php/doc-en/tar.gz/d083587714e593938a338ca1f4786a3f90716faf) |
| `ja.tar.gz` | [php/doc-ja の固定版](https://codeload.github.com/php/doc-ja/tar.gz/aa9c6ec8dff7e8c5f67357fe457946cba92d09fb) |
| `extensions.tar.gz` | [php/doc-extensions の固定版](https://codeload.github.com/php/doc-extensions/tar.gz/beb51130751338cc7b29f720408d4e2672a2fdb5) |

[PHP の検索画面](https://github.com/php/web-php/blob/master/public/js/search.js) と同じ規則で公開先を決める。目録の `id` を原稿の `xml:id` と照合し、`https://www.php.net/manual/{版}/{id}.php` を取得規則で再判定する。両言語の目録に載る `manual=extensions` は[英語だけの別冊](https://github.com/php/doc-extensions)なので、英語目録から1回だけ採る。個別ページへの通信は行わない。目録に載ることは、各ページの現在の応答やヘッダーを保証しない。

## 出力を検査する

`work` には自分だけが読める作業ディレクトリを指定する。出力先は未使用のパスにする。

```bash
python3 tools/test_php_archives.py
python3 tools/php_archives.py "$work/php-input" "$work/php"
python3 tools/php_archives.py "$work/php-input" "$work/php-check"
cmp "$work/php/pages.jsonl" "$work/php-check/pages.jsonl"
cmp "$work/php/manifest.jsonl" "$work/php-check/manifest.jsonl"
cmp "$work/php/report.json" "$work/php-check/report.json"
```

`pages.jsonl` は `url`、`title`、`lang`、`body` の4項目。`manifest.jsonl` は同じ順序で出典と本文の SHA-256 を持つ。`report.json` に両ファイルと入力のハッシュ、版別件数を記録する。

対象は言語仕様、リファレンス、インストール、機能、セキュリティと技術的な付録・FAQ の一部。

DocBook の外部実体は展開せず、アーカイブ内のコードは実行しない。未解説や廃止を示す実体参照がある原稿は除外する。未解決の参照を含む段落、サンプル、コードブロック、一覧表、投稿は収録しない。

引数ラベルを除いた説明が80文字以上あり、要約以外に30文字以上の段落があるものを選ぶ。日本語は `Status: ready` の原稿に限る。本文には仮名・漢字が12文字以上あり、かつ全体の8分の1以上を占めることを求める。引数ラベルを外した本文を Unicode NFKC、大小文字、空白で正規化して重複を判定する。

固定入力では公開先17,792件から12,043件を採用した。英語本体4,411件、日本語本体3,903件、英語の拡張機能3,729件。再生成した3ファイルはバイト単位で一致した。以下は公開先単位の除外数。

| 理由 | 件数 |
| --- | ---: |
| 対象範囲内で利用可能な原稿が見つからない | 2,326 |
| 同じ ID に複数の原稿がある | 28 |
| 説明不足または別名のみ | 3,278 |
| 日本語の文字数不足 | 6 |
| 本文が重複 | 111 |

`alias` と `invalid_index_entry` は公開先を数える前に落とした目録の行数。`skipped_xml` は読み飛ばしたファイル数で、公開先単位の除外数には加算しない。
