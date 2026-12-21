# 取得先が確認画面を返したとき

HTTP 200 でも、人による確認やログインを求めるページには目的の本文が含まれないことがある。XYZSearch は受信時と描画後に本文を判定する。確認操作やログインを自動で行わない。

| 分類 | 判定例 | 次の手順 |
| --- | --- | --- |
| `challenge` | `cf-mitigated: challenge`、人による確認を求める短い画面 | 取得を停止し、提供元の公式 API や利用許可のある資料を選ぶ |
| `login_required` | HTTP 401、本文のパスワード入力欄、ログイン必須の案内 | 許可済みの取得方法を確認する |
| `access_denied` | HTTP 403、451、アクセス拒否画面 | アクセス権を確認する |
| `rate_limited` | HTTP 429、リクエスト数の制限を告げる画面 | 配信元の待機指示に従い、すぐに再送しない |
| `indeterminate` | 短い待機画面に確認用の部品があるなど、本文と確認画面の区別がつかない | 自動再試行を止めて資料を確認する |

## 結果の読み方

- `/scrape`・`/extract` と `/crawl` の開始 URL が該当すると HTTP 502 と `error_kind` を返す。個別の取得結果、巡回ジョブの明細には `error_kind`、検索結果への本文付加には `raw_content_status` が入る。MCP のエラー文字列では末尾の `[challenge]` などを使える。
- 上記のいずれかに該当すると、`/v1/scrape` と `/v2/scrape` は HTTP 422、`success=false`、`errorKind` を返す。巡回・一括取得では `data[].metadata.errorKind` を参照する。数値の待機指示があれば `retryAfterSeconds` が付く。
- 確認画面の本文を成功キャッシュ、本文索引、ベクトル、調査の引用候補、変更通知へ渡さない。更新できない間は既存の索引と監視の基準を保持する。以前に誤って登録された資料を一括削除する処理は含まない。
- 確認要求が判明した時点でその取得を終える。ブラウザでの操作後や描画サービスからの応答も検査する。別のジョブや明示的な再取得は新しい要求として扱う。

## 判定範囲

[Cloudflare が示す応答ヘッダー](https://developers.cloudflare.com/cloudflare-challenges/challenge-types/challenge-pages/detect-response/)を HTTP ステータスより先に確認する。短い本文と要求文を組み合わせる考え方、ログイン欄の位置を区別する考え方は RustScrapling の[中間画面の判定](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/content.rs#L1140-L1160)と[ログイン画面の判定](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/login_wall.rs#L25-L50)を参考にし、XYZSearch の本文抽出器で実装した。

日本語と英語の短い案内が主な対象。サイドバーやナビゲーションのパスワード欄、記事に登場する CAPTCHA という単語だけでは判定しない。HTML の本文が 512 文字を超える場合も、冒頭の確認要求やログイン欄に長い規約が続く画面を検査する。長い `article` 要素がある場合は記事を優先する。Markdown は指定された文字数で切り詰める前に短い本文を検査する。

ブラウザの文面判定は取得した最終 DOM に対して行う。画像だけの画面、未知の表現、CSS で隠れた要素、記事の中に制限画面を含む場合は誤判定し得る。

## ローカルでの再現

`tests/access_pages.rs` は `example.com` をループバックの模擬サイトに固定し、検索も自前索引に限定する。埋め込みとベクトル保存先は別の模擬サーバーで検査する。外部サイトに対する検証は不要。JavaScript 版は [Firefox の準備手順](../tools/page-renderer/README.md)を先に実行する。

```sh
cargo test --locked --test access_pages
cargo test --locked --test access_pages -- --ignored --exact js_scrape_and_crawl_only_accept_the_article
cargo test --locked --bin rustxng-index an_access_screen_does_not_replace_or_prune_existing_pages
python3 -m unittest discover -s deploy -p test_bridge.py
NODE_PATH="$PWD/tools/page-renderer/node_modules" node --test deploy/capture/sessions.test.cjs
```

最後の確認には Node.js 22.18 以降と Playwright の Chromium も必要。

変更前は、正常な記事に加えて確認画面 2 件とログイン画面 1 件を登録した。変更後は静的 HTML と Firefox のどちらでも、4 件のうち正常な解説記事だけを登録した。HTTP 403、429、判定不能のページも登録されなかった。保存済みの記事を再取得して確認画面になった場合、既存の本文は残り、模擬のベクトル保存先に削除や上書きの要求は届かなかった。

両方式に共通の試験では、単独取得と巡回を 7 種類ずつ、保存済み記事の作成と再取得を各 1 回、一括取得とキャッシュ付きの読み取りを各 1 回行った。計 18 回の要求に対して本文の取得は 18 回。同じ確認 URL を 2 回含む一括取得でも通信は 1 回で、確認画面由来の本文・ベクトル登録は 0 件。別の試験では、文書ダウンロード時のログイン要求と HTTP 403 を区別できた。通知、引用、模擬 LLM に渡す資料にも確認画面が含まれなかった。

## p95 の測り方

`POST /v2/scrape` へ 1 ページずつ Markdown を要求する。リクエスト作成から応答 JSON の読み取りまでを計測し、各 URL で最初の 1 回を除外した後、所要時間の小さい順に並べて 95% の位置を取る。API はプロセス内のルーターを使い、模擬サイトとの通信にはループバックを使う。Firefox は要求ごとに起動する。

```sh
export XYZ_ALLOW_FETCH=1 XYZ_TOOLS=full
unset XYZ_TEST_JS
cargo test --locked --release --test access_pages -- --ignored --exact measure_access_scrapes --nocapture
XYZ_TEST_JS=1 cargo test --locked --release --test access_pages -- --ignored --exact measure_access_scrapes --nocapture
```

変更前を測るときは `ea670ff` の作業用コピーに同じ `tests/access_pages.rs` とブラウザの依存パッケージを用意する。通常の合否判定は変更前に失敗する。上の計測用テストでは確認画面を本文として受け取る 200 と、アクセス要求を分類した 422 のどちらも記録する。

## 計測結果

Linux の共有ホストで Rust の release ビルド、Node.js 22.22.0、Playwright 1.65.2、Firefox 159.0 を使用した。変更前と判定導入後の順序を交互に入れ替えて 5 回ずつ計測した。表の単位はミリ秒で、各回の p95 の中央値と、括弧内に最小値と最大値を示す。

| 模擬ページ | 毎回の標本数 | 変更前 | 判定導入後 |
| --- | ---: | ---: | ---: |
| 静的な解説記事 | 200 | 0.595 (0.574〜0.654) | 0.716 (0.632〜0.817) |
| 静的な確認画面 | 200 | 0.564 (0.533〜0.594) | 0.468 (0.452〜0.521) |
| Firefox で描画した解説記事 | 20 | 2,310 (1,884〜2,636) | 2,075 (1,911〜2,565) |
| Firefox で描画した確認画面 | 20 | 2,343 (2,010〜3,985) | 2,070 (1,958〜2,173) |

事前の 1 回を含む本文取得は両版とも、各 URL につき静的 HTML が毎回 201 回、Firefox が毎回 21 回。`robots.txt` は取得回数から除外している。解説記事は全件 200。確認画面は変更前の全件 200 から、判定導入後は全件 422 に変わった。

長い利用規約と Markdown への対応を加えた最終版でも、変更前のバイナリと再比較した。静的 HTML は同じ条件で 5 回、Firefox は 1 回の追加確認を行った。本文取得回数と応答コードは上の結果と同じだった。

| 模擬ページ | 再計測した変更前 | 最終版 |
| --- | ---: | ---: |
| 静的な解説記事 | 0.599 (0.491〜0.764) | 0.535 (0.501〜0.612) |
| 静的な確認画面 | 0.498 (0.439〜0.567) | 0.392 (0.375〜0.428) |
| Firefox で描画した解説記事 | 2,131 | 1,688 |
| Firefox で描画した確認画面 | 2,001 | 1,703 |

静的な解説記事は本文の前処理で DOM の検査が増える。初回の比較では p95 が 0.121 ミリ秒増え、再比較では 0.064 ミリ秒減った。確認画面では拒否の時点で Markdown の生成を省ける。共有ホスト上で通常記事の増減の向きが変わり、Firefox も最初の 5 回の計測範囲が重なっているため、安定した速度の変化は判断できない。
