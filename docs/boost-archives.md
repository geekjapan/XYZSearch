# Boost 1.93.0 の英語マニュアルをオフラインで変換する

[Boost 1.93.0 の公式配布物](https://archives.boost.io/release/1.93.0/source/boost_1_93_0.tar.bz2) から、説明文と出典を確認できる検索候補を作る。変換器は通信せず、入力と出力は Git の外に置く。

## 入力と公開範囲

[保存時の URL、応答コード、SHA-256](boost-sources.json) に対応する入力を使う。`archive` は `boost_1_93_0.tar.bz2`、`evidence` は次の応答本文を収めたディレクトリ、`work` は作業用ディレクトリを指す。

| ファイル | 確認する内容 |
| --- | --- |
| `boost-release` | [公式リリース案内](https://www.boost.org/releases/latest/) にある版別の目次、配布 URL、配布物の SHA-256 |
| `boost-reference` | [Asio のリファレンス](https://www.boost.org/doc/libs/1_93_0/doc/html/boost_asio/reference.html) と配布版で共通する本文とリンク先 |
| `www.boost.org.robots` | 公開サイトの `robots.txt`。保存時は HTTP 200 で全エージェントに対する `Disallow` が空 |
| `archives.boost.io.404` | 配布ホストの `robots.txt`。保存時は HTTP 404。エラー応答の本文も保存 |

変換器は保存済みの応答本文をハッシュで照合する。HTTP ステータスは取得時の記録による。`latest` や公開サイトの外枠は更新されるため、同じ版でも再取得したファイルでは照合に失敗し得る。新規収集時は各ホストの条件と公開範囲を改めて確認する。

[版別の目次](https://www.boost.org/doc/libs/1_93_0/) と Asio の参照ページを起点に、アーカイブ内の相対リンクをたどる。`doc/html/` と `libs/` 下の `doc/` を対象にし、各 URL を [archive_policy.py](../tools/archive_policy.py) で検査する。`nofollow` のリンクは追わず、リダイレクト、正規 URL の指定、`noindex` や `nosnippet` などの指定のあるページを除く。

## 本文と権利表示

- 目次や履歴、サンプルなどをパスと表題で除く。段落と箇条書きなどからナビゲーション、表、コードブロック、権利表示、定型句を取り除き、説明文を残す。本文中の英単語列と、リンクやインラインコードも省いた英単語列の両方で、空白を含め 80 文字以上かつ異なる単語 10 語以上を求める。
- 本文を NFKC、大小文字、空白で正規化して重複を判定する。さらに、上記のどちらかの単語列で連続 3 語の組の共通数が、大きい方の集合の 80% 以上なら同じ説明とみなす。短いパスを優先し、同じ長さなら辞書順で代表を選ぶ。説明が似た別の API を省く場合や、表現の異なる重複が残る場合がある。
- 年を含む著作権表示と [Boost Software License 1.0](https://www.boost.org/LICENSE_1_0.txt) の明記を確認する。生成文書の一部は HTML の編集リンク（JSON、Decimal、Int128）または宣言元の表示（DynamicBitset、VMD）から配布版内の原稿・ヘッダーを特定して照合する。編集リンク先の開発ブランチにはアクセスしない。表示が不明確なものや別条件との混在を検知したものは除く。

## 再現と照合

Python 3.11 以降の標準ライブラリを使う。`work` 内に出力先と同名のファイルやディレクトリがない状態で実行する。

```bash
python3 -m unittest tools.test_boost_archives tools.test_archive_policy
PYTHONHASHSEED=188 python3 tools/boost_archives.py "$archive" "$evidence" "$work/boost-a"
PYTHONHASHSEED=722 python3 tools/boost_archives.py "$archive" "$evidence" "$work/boost-b"
diff -rq "$work/boost-a" "$work/boost-b"
sha256sum "$work/boost-a/"*.jsonl
```

`pages.jsonl` と `manifest.jsonl` は行順が一致する。本文を使う際は、各行の出典、変更内容、著作権表示 `credit`、表示元 `credit_path` と配布物の `LICENSE_1_0.txt` を一緒に保持する。`urls.txt` は採用 URL、`aliases.jsonl` は重複と代表 URL の対応、`report.json` は入力情報、処理件数、出力ハッシュを記録する。

## 2026-12-21 の検証

配布物の HTML 31,538 件のうち 7,626 件を採用した。各ページを最初に該当した理由で 1 回だけ数えた。

| 除外理由 | 件数 |
| --- | ---: |
| リダイレクトや索引化の制限、正規 URL の指定など | 7,416 |
| 対象外のパス・表題など | 3,680 |
| 公開の起点からたどれない | 1,226 |
| 権利表示を確認できない | 540 |
| 表題や説明文の条件を満たさない | 8,036 |
| 同じ本文 | 922 |
| よく似た説明 | 2,092 |

保存した公開ページとの直接照合は Asio のリファレンス 1 件で、本文 11,550 文字と配下の HTML へのリンク 512 件が一致した。別の検査コードで配布版の `index.html` から採用全件に到達でき、各行の表題、本文の語順、権利表示と原本の対応を確認した。表示元は HTML 7,180 件、ヘッダー 374 件、AsciiDoc 72 件。個別 URL の現在の HTTP 応答や `X-Robots-Tag`、検索順位は検証の範囲外。

Python 3.12.3 で 2 回変換し、出力 6 ファイルがバイト単位で一致した。

| ファイル | SHA-256 |
| --- | --- |
| `pages.jsonl` | `c4395a12c55512a0b57742ed28880dc0f13cc29db483e9da81f8f52a09ad464a` |
| `manifest.jsonl` | `4723e9ee0c4a74a24ca087c2c4f6bfdde03f4f8bb20c2c9a203337729917262f` |
| `aliases.jsonl` | `0329a5faa52895cbb41d001ca7970ffb807422875353d1bd3f8f280c056e611d` |
