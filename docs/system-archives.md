# Linux と Kubernetes の日英資料を変換する

#47 の 5 万件段階に使う候補を、公開アーカイブと公開目録の両方にあるページから作る。変換器はネットワークを使わない。原稿のスクリプト、テンプレート、マクロ、外部参照は実行しない。本文と配布物は Git に含めず、出典と一緒にローカルで保管する。

## 2026-12-21 に確認した範囲

[固定版、配布先、アーカイブの SHA-256、ライセンスファイル](system-sources.json) を使った。候補は対象ディレクトリ内の文書形式に一致した通常ファイル数。除外には別名、重複、対象外の言語、非掲載、本文不足、未対応の権利表示を含む。

| 原稿 | 候補 | 英語 | 日本語 | 除外 |
| --- | ---: | ---: | ---: | ---: |
| Kubernetes 1.38 | 2,390 | 972 | 371 | 1,047 |
| Linux 7.4 | 4,099 | 1,727 | 2 | 2,370 |
| Linux man-pages 6.20 | 3,149 | 1,476 | 0 | 1,673 |
| systemd v263-rc3 | 508 | 485 | 0 | 23 |
| 合計 | 10,146 | 4,660 | 373 | 5,113 |

5,033 件すべてについて、公開目録の URL、保存した robots.txt、アーカイブ内の原稿、各ライセンスの条文、本文ハッシュを照合した。2 回の変換で全出力が一致した。既存索引や別の配布物との重複は統合時に検査する。この表は変換器単体の結果で、各 URL への個別アクセスや検索品質は測っていない。

- `pages.jsonl` の SHA-256 は `0d110defa35bb1905f35b91743a4f7eabc0518aeba80860904fd2ea4d16bc12d`。
- `manifest.jsonl` の SHA-256 は `e26257963a2c3ec052c9600b3d4e7dba9797d3ebca955d924e09846d7a623476`。

## 収録と権利表示

- [Kubernetes 公式原稿](https://github.com/kubernetes/website/tree/a75067ecba304468473a3bf9fee10383b9961b0f) の `content/en/docs/` と `content/ja/docs/` を、[公式サイトマップ一覧](https://kubernetes.io/sitemap.xml) の [英語](https://kubernetes.io/en/sitemap.xml) と [日本語](https://kubernetes.io/ja/sitemap.xml) に照合する。サイトのテストページと寄稿案内を除く。生成済み kubeadm の説明も対象とする。[英語版](https://kubernetes.io/docs/home/) と [日本語版](https://kubernetes.io/ja/docs/home/) の公開元は The Kubernetes Authors。本文は [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) で、マークアップやコードブロックを除いた。本文の版をコミットで識別する。翻訳と原文の版は揃うとは限らない。
- [Linux の配布物](https://www.kernel.org/) の `Documentation/` から、[公式目録](https://docs.kernel.org/objects.inv) と版が一致する `std:doc` の原稿を選ぶ。英語と `translations/ja_JP/` が対象。見出しだけの項目や外部ファイルの参照だけの項目を除く。[カーネルのライセンス規則](https://docs.kernel.org/process/license-rules.html) に従い、ファイル先頭の SPDX 表示を確認する。明示がない原稿は除く。選択肢に GPL があればその条項を選び、単独の [GFDL 1.1 以降、変更不可部分なし](https://spdx.org/licenses/GFDL-1.1-no-invariants-or-later.html) なども個別に記録する。
- [Linux man-pages の配布物](https://www.kernel.org/pub/linux/docs/man-pages/) は [man7 のプロジェクト別目録](https://man7.org/linux/man-pages/dir_by_project.html#man-pages) が示す 6.20 を使った。各原稿の `.TH` とファイル名、節番号を照合し、`.so` による別名 1,591 件を除いた。[Linux-man-pages-copyleft](https://spdx.org/licenses/Linux-man-pages-copyleft.html) など各ページの SPDX 表示を記録する。
- [systemd の原稿](https://github.com/systemd/systemd/tree/26efc005a5073b2ecaf8d364a8249d6365bb2a98/man) は [systemctl(1) の公開版](https://man7.org/linux/man-pages/man1/systemctl.1.html) と同じ 263~rc3 系を選んだ。man7 が示す取得日は 12 月 13 日、原稿のタグは 12 月 11 日で、同一コミットは確認できない。[systemd の目録](https://man7.org/linux/man-pages/dir_by_project.html#systemd) にある主見出しの文書だけを使い、[LGPL 2.1 以降](https://spdx.org/licenses/LGPL-2.1-or-later.html) の表示を確認する。

変換後の平文は検索用の抜粋。原稿の整形、表、コード例、外部参照の内容を完全には再現しない。原稿の権利表示は元のアーカイブに残す。再配布する場合は、ページ単位の変更表示、原著者の表示、同一条件での配布、対応するソースの提供など、各ライセンスの要件を別途確認する。

## 入力を用意する

1. 作業用に新しいディレクトリを用意する。各ホストとパスで [取得規則](crawl-policy.md) と利用条件を再確認する。認証や閲覧セッションは使わない。拒否や確認画面、通信失敗では取得を止める。
2. 配布元と掲載元の各 `/robots.txt` が HTTP 200 なら、本文を `{host}.robots` として保存する。HTTP 404 を確認した場合だけ `{host}.robots.404` に `404` と改行を保存する。両方の状態を同時に置かない。検証時は `kubernetes.io` と `man7.org` が 200、`docs.kernel.org`、`www.kernel.org`、`cdn.kernel.org`、`codeload.github.com` が 404 だった。
3. [固定版一覧](system-sources.json) の `url` を `archive` の名前で保存する。`publication` の各 URL を対応するキーの名前で同じディレクトリに保存する。`man-index.html` は 2 つの配布物で共有する。アーカイブは固定ハッシュで検査する。公開目録が変われば収録範囲も変わるので、比較試験用に同じ目録を残す。

### 取得判定の訂正

この調査では日本語 man ページを探す際に、Python 標準の `urllib.robotparser` が許可と判定した GitHub Releases のリンクを 1 件要求し、転送先で配布物を取得した。その後、[GitHub の規則](https://github.com/robots.txt) の `/*/*/download/*` が複数のパス要素をまたいで一致すると確認した。取得物を隔離し、変換対象から除外した。再取得しない。上記 4 配布物の URL と掲載先は [ワイルドカードを解釈する判定器](../tools/archive_policy.py) で確認した。

## 変換する

Python 3.11 以降を使う。`inputs` は入力を置いたディレクトリ、`out` はまだ存在しない出力先を指定する。

```bash
python3 tools/test_system_archives.py
python3 tools/system_archives.py "$inputs" "$out"
sha256sum "$out/pages.jsonl" "$out/manifest.jsonl"
```

`pages.jsonl` は `url`、`title`、`lang`、`body` を持つ。本文は 80 文字以上で、日本語版では日本語文字を確認する。URL または本文の SHA-256 が既出の行は除く。`manifest.jsonl` は同じ URL 順に、原稿、版、ファイル名、本文ハッシュ、クレジット、ライセンス、変更内容を記録する。`licenses/` に原本のライセンスファイルを、`report.json` に配布物別の採用数、除外理由別の件数、入力と出力の SHA-256 を残す。
