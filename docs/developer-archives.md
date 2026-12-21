# 公開されている開発資料から検索候補を作る

[固定した入力一覧](developer-sources.json) と [変換器](../tools/developer_archives.py) を使う。通常の入力と追加分は独立している。2026-12-21 に Python 3.12.3 で通常分 13,136 件、追加分 13,435 件を確認した。これらは取り込み前の件数で、既存索引との重複や検索品質は別途測定する。

## 入力の準備

1. 通常分は `files`、追加分は `supplement.files` を使う。各項目のキーが保存名で、`url` が取得元。対象の説明、版、公開先、対象パス、権利者とライセンスは各組の `sources` にある。配布元の利用条件と対象範囲を再確認する。本文、原本、権利表示を同じ作業領域に保管し、Git には入れない。
2. 公開先、配布元、転送先ごとに `/robots.txt` を確認し、応答本文を `{host}.robots` に保存する。HTTP 404 も確認できた応答本文と状態を使う。今回の NumPy と static.scipy.org の HTTP 200 はコメントのみ。通信失敗、確認画面、解釈できない規則を 404 として扱わない。
3. 取得前に [共通の判定器](../tools/archive_policy.py) で XYZSearch に対する許可と間隔を確認する。自動転送を止め、移動先も確認してから次の要求を送る。個別の公開ページを一括巡回せず、対象のアーカイブ、権利表示、公開一覧だけを取得する。認証や Cookie は不要。SciPy ZIP は `docs.scipy.org` から `static.scipy.org` への転送を `redirects` に記録した。
4. 各ファイルの SHA-256 を照合する。公開目次や `stable`、`latest`、`current`、再生成されたアーカイブは内容が変わり得る。同一結果の再現には保存した原本を使う。差が出た場合は、入力一覧の更新前に版、公開 URL、権利表示、変更点を再確認する。

## オフライン変換

`work` は作業領域。原本をそれぞれ `developer-input` と `developer-extra-input` に用意し、出力は存在しないディレクトリを指定する。

```bash
python3 tools/test_developer_archives.py
python3 tools/developer_archives.py "$work/developer-input" "$work/developer"
python3 tools/developer_archives.py --supplement "$work/developer-extra-input" "$work/developer-extra"
```

変換器は通信せず、配布コードの実行、インポート、アーカイブの展開保存を行わない。アーカイブは 192 MiB 以下、宣言された展開量は合計 768 MiB 以下、最大 10 万項目。本文を読むファイルは 2 MiB 以下、GIR は 8 MiB 以下、公開一覧や圧縮解除した Sphinx 目録は 12 MiB 以下に制限する。ハッシュ、規定のルート、パス、重複エントリー、通常ファイルかどうかを検査する。失敗時には出力途中のファイルが残る場合があるので、終了コード 0 と `report.json` を確認する。

| ファイル | 検査での使い方 |
| --- | --- |
| `pages.jsonl` | `url`、`title`、`lang`、`body` の 4 項目。取り込み候補は公開 URL ごとに 1 行 |
| `manifest.jsonl` | 同順で版、元ファイル、本文の SHA-256、権利者、ライセンスとリンク、権利表示ファイル、加工内容を確認できる |
| `aliases.jsonl` | 同一本文の別 URL と採用先 `duplicate_of`。取り込み件数に含めない |
| `urls.txt` | 採用 URL と既存索引の URL 集合を比較する |
| `report.json` | 入力ハッシュ、3 種の JSONL のハッシュ、資料ごとの採用件数と除外理由を記録する |
| 各 `notice` | 元の権利表示の写し。Go の HTML もデータとして保管する |

両組とも掲載一覧にあるパスを照合してから robots の規則を適用する。空の表題、80 文字未満の本文、日本語を含まない日本語版を除く。装飾やコードブロックを省いて空白を整えた本文の SHA-256 が各組内で同じ場合は最初の URL を採用する。同じ URL が別名を含めて繰り返された場合は変換を停止する。類似度による重複排除、翻訳の同期、原本の完全な再現は保証しない。`published` は公開一覧の規模で、除外数の集計単位は文書、節、シンボルなど資料ごとに異なる。

取り込み用の JSONL には抜粋上限を保存できない。HTML で `robots` または `XYZSearch` 向けに `noindex`、`none`、`nosnippet`、`max-snippet`、`noarchive`、`no-store` のいずれかが指定されたページは、別名も含めて除外する。本文を切り出す前にページ全体を調べ、`data-nosnippet` の付いた要素がある場合もそのページを除く。Go と TypeScript の公開目次に `nofollow` があれば変換を中止する。

## 通常分の出典と範囲

| 公開資料と版 | 採用 | 権利表示 |
| --- | ---: | --- |
| [NumPy 2.5](https://numpy.org/doc/) | 1,506 | NumPy Developers、[BSD-3-Clause](https://raw.githubusercontent.com/numpy/numpy/v2.5.0/LICENSE.txt) |
| [SciPy 1.18.0](https://docs.scipy.org/doc/) | 3,150 | Enthought, Inc.、SciPy Developers、SciPy community、[BSD-3-Clause](https://raw.githubusercontent.com/scipy/scipy/v1.18.0/LICENSE.txt) |
| [pandas 3.1.2](https://pandas.pydata.org/docs/) | 1,505 | AQR Capital Management、Lambda Foundry、PyData Development Team ほか、[BSD-3-Clause](https://raw.githubusercontent.com/pandas-dev/pandas/v3.1.2/LICENSE) |
| [PostgreSQL 19.0](https://ftp.postgresql.org/pub/source/v19.0/) | 1,150 | PostgreSQL Global Development Group と The Regents of the University of California、[PostgreSQL License](https://www.postgresql.org/about/licence/) |
| [Ruby 4.0 日本語版](https://docs.ruby-lang.org/ja/latest/doc/license.html) `99e54c5` | 5,188 | るりまプロジェクト、[CC BY 3.0](https://creativecommons.org/licenses/by/3.0/) |
| [TypeScript](https://www.typescriptlang.org/docs/) `0f42ac7` | 66 | Microsoft とドキュメント寄稿者、[CC BY 4.0](https://github.com/microsoft/TypeScript-Website/blob/v2/LICENSE) |
| [Go](https://go.dev/doc/) `f7d4ef5` | 42 | The Go Authors、[本文は CC BY 4.0](https://go.dev/copyright) |
| [Docker](https://docs.docker.com/) `093ee5b` | 529 | Docker, Inc. と寄稿者、[Apache-2.0](https://github.com/docker/docs/blob/main/LICENSE) |

NumPy、SciPy、pandas の HTML ZIP 内と公開中の `objects.inv` は同じバイト列だった。公開目録の `std:doc` と HTML の本文を照合し、入門、利用ガイド、API などに絞った。見出しや署名、ナビゲーション、非表示部分を省く。PostgreSQL は英語の HTML 配布物を [公開サイトマップ](https://www.postgresql.org/sitemap.xml) の `docs/current/` と照合し、リリース履歴等を省く。

[Ruby 原本](https://github.com/rurema/doctree) は版の条件を解釈して 4.0 に該当するクラス、メソッド、定数を [日本語版サイトマップ](https://docs.ruby-lang.org/ja/latest/sitemap.xml) と照合し、同じページのオーバーロードをまとめる。TypeScript と Go は英語の公開目次にある経路に、Docker は [サイトマップ](https://docs.docker.com/sitemap.xml) にあるマニュアルと選定したリファレンスに限る。草稿、公開対象外のメタデータ、転送、テンプレート部分を省く。

## 追加分の出典と範囲

| 公開資料と版 | 採用 | 権利表示 |
| --- | ---: | --- |
| [Gtk](https://docs.gtk.org/gtk4/)、[Gdk](https://docs.gtk.org/gdk4/)、[Gsk](https://docs.gtk.org/gsk4/) 4.0 | 3,430、568、258 | GTK Development Team、[LGPL-2.1-or-later](https://raw.githubusercontent.com/GNOME/glib/main/LICENSES/LGPL-2.1-or-later.txt) |
| [GLib](https://docs.gtk.org/glib/)、[GObject](https://docs.gtk.org/gobject/)、[Gio](https://docs.gtk.org/gio/) 2.0 | 1,743、451、1,994 | GLib Development Team、[LGPL-2.1-or-later](https://raw.githubusercontent.com/GNOME/glib/main/LICENSES/LGPL-2.1-or-later.txt) |
| [Pango 1.0](https://docs.gtk.org/Pango/) | 467 | Owen Taylor、Behdad Esfahbod、[LGPL-2.1-or-later](https://raw.githubusercontent.com/GNOME/glib/main/LICENSES/LGPL-2.1-or-later.txt) |
| Django 6.1 [英語](https://docs.djangoproject.com/en/6.1/)・[日本語](https://docs.djangoproject.com/ja/6.1/) | 240、224 | Django Software Foundation ほか、[BSD-3-Clause](https://raw.githubusercontent.com/django/django/stable/6.1.x/LICENSE) |
| [NetworkX 3.7](https://networkx.org/documentation/stable/) | 798 | NetworkX developers、[BSD-3-Clause](https://raw.githubusercontent.com/networkx/networkx/networkx-3.7/LICENSE.txt) |
| [Matplotlib 3.11.2](https://matplotlib.org/stable/) | 270 | Matplotlib Development Team と John D. Hunter、[Matplotlib License](https://matplotlib.org/stable/project/license.html) |
| [scikit-learn 1.10.0](https://scikit-learn.org/stable/) | 504 | scikit-learn developers、[BSD-3-Clause](https://raw.githubusercontent.com/scikit-learn/scikit-learn/1.10.0/COPYING) |
| [statsmodels 0.15.0](https://www.statsmodels.org/stable/) | 1,440 | Jonathan E. Taylor、SciPy と statsmodels の開発者、[BSD-3-Clause](https://raw.githubusercontent.com/statsmodels/statsmodels/v0.15.0/LICENSE.txt) |
| [Xarray 2026.12.0](https://docs.xarray.dev/en/stable/) | 405 | Xarray developers、[Apache-2.0](https://raw.githubusercontent.com/pydata/xarray/v2026.12.0/LICENSE) |
| [CuPy 14.3.0](https://docs.cupy.dev/en/stable/) | 279 | Preferred Infrastructure, Inc. と Preferred Networks, Inc.、[MIT](https://raw.githubusercontent.com/cupy/cupy/v14.3.0/LICENSE) |
| [Astropy 8.0.0](https://docs.astropy.org/en/stable/) | 364 | Astropy developers、[BSD-3-Clause](https://raw.githubusercontent.com/astropy/astropy/v8.0.0/LICENSE.rst) |

GTK 系の版は API 版。[GIR 配布物の固定コミット](https://github.com/gtk-rs/gir-files/tree/fe52f6004d86379b49df6ea458c14097b1db5078) の XML と、公式サイトの名前空間ごとの `index.json` を照合した。種別、所有型、名前、C 識別子が合う公開項目について、説明、引数、戻り値を平文に変換した。非公開、非推奨の印があるものは省く。[サイトのリンク規則](https://docs.gtk.org/gtk4/search.js) をデータとして確認し、[Gtk.Widget.set_visible](https://docs.gtk.org/gtk4/method.Widget.set_visible.html) と [Gio.File.read](https://docs.gtk.org/gio/method.File.read.html) も個別に確認した。公開先のライブラリ版と固定した XML の作成日は一致するとは限らない。

Django は 6.1 の配布 ZIP（`6.1.5.dev20261211130505`）から入門、リファレンス、トピック、手順、FAQ を選んだ。公開目録は各言語 680 件で、ZIP 内の 681 件に同じ文書名、表題で全て含まれた。ZIP の `.html` の代わりに公開目録の末尾 `/` を使用する。日本語版は仮名と漢字が本文の 20% 未満の 14 件を除いた。採用した日本語版にも未訳部分がある。

残り 7 プロジェクトでは公開中の Sphinx 目録にある API の文書名と、対応するタグの Python ソースを照合する。標準ライブラリの [ast](https://docs.python.org/3/library/ast.html) で関数、クラス、メソッドの文字列リテラルと明示的な再エクスポートを読む。テスト、同梱された外部依存、異なるライセンスや追加の権利表示を含む範囲は `exclude_modules` 等で省く。例、参照一覧、装飾を省いた検索用の説明で、動的な補完や継承元の展開を行わない。

派生テキストを渡す際も原資料の版、ページ名、URL、権利者、ライセンス原文やリンク、加工内容を維持する。GTK 系は加工日を含む表示、元の GIR と変換手順、LGPL の条件を併せて扱う。公開サイトの利用条件と個別の再配布条件は配布前に再確認する。

## 2026-12-21 の再現結果

両組を別の出力先で再実行し、全ファイルがバイト単位で一致した。通常分と追加分を合わせた 26,571 件の URL と本文ハッシュに重複はなかった。別名 2,493 件を含めて公開一覧と robots を再照合した。これは配布物と公開一覧による検査で、全ページへの HTTP 要求は行っていない。

| 組 | 英語 | 日本語 | 別名 | 変換時間 | 最大 RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| 通常 | 7,948 | 5,188 | 1,853 | 15.74 秒 | 65,352 KiB |
| 追加 | 13,211 | 224 | 640 | 9.39 秒 | 138,348 KiB |

| 組 | ファイル | SHA-256 |
| --- | --- | --- |
| 通常 | `pages.jsonl` | `73abc14765e03e172cbb12256896058a11f46c27239a875a4279a3e964390274` |
| 通常 | `manifest.jsonl` | `8bbd336c89d9e0b2d014e45b3eb1d8415da0f6a8f05dbc2d6ae459a73757f927` |
| 追加 | `pages.jsonl` | `aead253706da7a9254f29e6c5c6dda2124fc88341a039089c528a4eea4efe2c1` |
| 追加 | `manifest.jsonl` | `bde0b9329361581b2067e89f2c27e4e8c6db843b0301527b8498738ae4cdc838` |

取得用クライアントでの調査は転送と失敗を含め 201 要求。採用に関係する 83 件は、配布元と転送先 61 件、両組共通の 2 ホストを一度だけ数えた robots 22 件だった。SciPy ZIP の転送先は取得後に制限と待ち時間の指定がないことを確認した。

未採用 118 件には次の調査を含む。CMake は最終版の共通判定器で robots の一部が不正と判定されたため除外した。Boto3 の初期調査は転送先での 4 要求が約 2 秒に集中し、後から確認した 5 秒の取得間隔を満たさなかった。間隔をあけて再取得した目録も含め、[サイトの条件](https://aws.amazon.com/terms/) を確認したうえで AWS 関連は全て除外した。以後の取得では自動転送を停止した。
