# docs.rs の配布 ZIP から Rust の英語 API 資料を取り込む

[docs.rs の配布案内](https://docs.rs/about/download)によると、ZIP にはビルドした各ターゲットの rustdoc 出力が含まれる。変換器は保存済みの ZIP から既定ターゲットの説明を抜粋する。外部通信、リンクの追跡、Rust コードのビルド、JavaScript の実行は行わない。アーカイブ、抜粋本文、権利表示は Git の外で保管する。

## 固定した入力を配置する

[対象の crate、バージョン、SHA-256、帰属表示](rustdoc-sources.json) を使う。表の `name` はパッケージ名、`version` は固定したリリース番号を指す。

| 保存先 | 取得元 |
| --- | --- |
| `$archives/docs.rs.robots` | `https://docs.rs/robots.txt` |
| `$archives/{name}-{version}.zip` | `https://docs.rs/crate/{name}/{version}/download` |
| `$archives/{name}-{version}.crate` | `https://static.crates.io/crates/{name}/{name}-{version}.crate` |
| `$registry/{name}.index` | `https://index.crates.io/{prefix}/{name}` |

名前が 3 文字なら `prefix` は `3/先頭1文字`、4 文字以上なら `先頭2文字/次の2文字` とする。たとえば `syn` は `3/s`、`tokio` は `to/ki` になる。索引ファイルにはその時点の全リリースが入る。追加リリースや docs.rs の再ビルドで入力が変わると照合に失敗するので、同じ結果を再現するときは元のファイルを使う。

再取得時には[取得規則](crawl-policy.md)に従い、各ホストの最新の規則と応答を改めて確認する。今回の保存時は `index.crates.io` と `static.crates.io` の `robots.txt` がいずれも `NoSuchKey` だった。保存した docs.rs の規則は当時の検証用に使う。

## 変換して照合する

Python 3.11 以降の標準ライブラリで実行できる。`archives` と `registry` に表の入力ディレクトリ、`work` に出力先の親ディレクトリを指定する。既存の出力を上書きしない。

```sh
python3 tools/test_rustdoc_archives.py
python3 tools/rustdoc_archives.py "$archives" "$registry" "$work/rustdoc"
python3 tools/rustdoc_archives.py "$archives" "$registry" "$work/replay"
diff -r "$work/rustdoc" "$work/replay"
```

変換器は展開前に各入力のサイズと SHA-256 を照合する。crates.io の該当レコードが一意で、取り下げられておらず、`cksum` が `.crate` の SHA-256 と一致することを確認する。`Cargo.toml` のパッケージ名、バージョン、ライセンス表記と、同梱のライセンス本文も照合する。入力不備があれば出力を確定しない。

| 出力 | 確認する内容 |
| --- | --- |
| `pages.jsonl` | 索引用の `url`、`title`、`lang`、`body` |
| `manifest.jsonl` | 同じ行の配布元、バージョン、ZIP 内のパス、参照元の Rust ファイル名、HTML と本文のハッシュ、帰属、変更内容、ライセンス |
| `licenses/{name}-{version}/` | パッケージに含まれるライセンス、著作権表示、`NOTICE`、著者一覧の原文 |
| `report.json` | 採用件数、除外理由別の件数、固定入力一覧、本文、出典、権利ファイルの SHA-256 |

抜粋を利用するときは、同じ行の出典と変更内容、`license_dir` が示す権利表示を一緒に保管する。選択したライセンスを `license` に記録する。複数の選択肢に MIT が含まれる場合は MIT を選んだ。

## 対象ページの決め方

- `https://docs.rs/{name}/{version}/{ZIP 内のパス}` を公開 URL とする。例は [Tokio の Mutex](https://docs.rs/tokio/1.55.0/tokio/sync/struct.Mutex.html)。配布 URL と各ページの URL に保存済みの規則を適用する。各ページの現在の HTTP 状態やレスポンスヘッダーは個別に確認していない。
- ライブラリ配下の英語版で、パスと `title`、`h1`、rustdoc のライブラリ名と階層が一致するページを選ぶ。対象部分の `Source` リンクが同じ ZIP と同じ `.crate` に対応することも確認する。別ターゲット、転送、索引や抜粋の禁止、他の crate の再公開、変更履歴を除く。
- 説明文、フィールド、列挙型の値、固有メソッド、トレイトの定義を対象にする。対応する識別子は元のページから残す。ソースファイルの本文、宣言、実行例のコードブロック、汎用のトレイト実装一覧を含めない。インラインの識別子や短い用例は残る。
- 本文に Unicode NFKC、大小文字の統一、空白の整理を適用して重複を調べる。正規化後の 160～100,000 文字を候補とする。大文字、数字、アンダースコアを含む語や `::` でつないだ名前を置き換えて定型文を検出する。4 回以上現れる文、URL、識別子の見出しを除いた部分で、160 文字以上かつ英字 2 文字以上の単語が 24 語以上あるページを残す。説明が全て定型文のブロックは省く。残った説明が同じ場合や名前だけが異なる場合は、crate 名とパス順で最初の 1 件を採用する。

## 2026-12-21 の検証結果

保存した ZIP 51 件のうち 47 件を使った。`egui` と `opentelemetry` はライセンス本文が同梱されていなかった。`wasmtime` は今回の変換器が扱わない LLVM 例外付きのライセンスのみで、`web-sys` は自動生成の短い案内が中心だった。別に確認した `nix` は ZIP の配布 URL が 404 だった。

採用した 5,816 件は英語で、MIT が 4,759 件、Apache-2.0 が 1,057 件。全 URL と正規化後の本文はいずれも一意だった。別の検査処理で本文と識別子を ZIP 内のページに照合し、対象範囲の `Source` リンク 34,655 件が ZIP 内とパッケージ内の両方に対応することを確かめた。Python のハッシュシードを変えた 2 回の出力は権利ファイル 87 点を含む全 90 ファイルでバイト単位で一致した。

| ファイル | SHA-256 |
| --- | --- |
| `pages.jsonl` | `808ba8e466434bf8e9fab5557941282e5cc0e65806efb9666454e6e1e219ef45` |
| `manifest.jsonl` | `6de90d01f3d848da70f761f158660073f4a424b9e4edbaa4441e54dcf29a07b8` |
| `report.json` | `b4c4b111dd553010a7126416a9079efb06fae9e9a24c59db5c2d6073f365d20b` |
