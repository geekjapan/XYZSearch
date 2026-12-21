# テーマ巡回の探索と終了条件

`/themes` でテーマを登録し、画面または `crawl_theme` から実行する。設定には管理用トークン、実行には直接取得と索引更新の権限が必要。登録済みのテーマは新しい設定を指定せずに利用できる。`POST /api/v1/themes` の登録例を示す。

```json
{
  "action": "save",
  "theme": {
    "name": "Rust_入門",
    "seeds": ["https://doc.rust-lang.org/book/"],
    "keywords": ["Rust", "所有権", "ownership"],
    "exclude": ["unrelated.example"],
    "max_depth": 3,
    "max_pages": 20,
    "per_host": 12,
    "interval_hours": 0,
    "include_sitemaps": true,
    "include_feeds": true,
    "stop_when": {
      "required_terms": ["ownership", "borrowing"],
      "min_pages": 3,
      "min_gain_percent": 15,
      "low_gain_pages": 2
    }
  }
}
```

この例は従来の共有テーマを登録する。利用者を限定して登録する場合は [専用索引と利用者の設定](theme-sources.md) を参照。

## どのリンクをたどるか

- 既存のページリーダーが公開 URL、robots、リダイレクト、再訪間隔を確認する。テーマの除外は指定ホストとそのサブドメインに適用する。ページの nofollow と各リンクの nofollow、ugc、sponsored が優先される。
- 本文抽出と同じ基準で読めるリンクだけを対象にする。同一サイトでは関連語を含むリンクを優先する。外部リンクには、表示されるアンカーの文字または URL のパス中にテーマの語が必要。非表示の子要素の文字は判定に使わない。`restrict_css` に例えば `main, article` を指定すると、選択した要素とその子孫のリンクだけを調べる。該当範囲が空ならリンクをたどらない。セレクター指定時は範囲外にあるフィード、サイトマップ、メタリフレッシュから探索を広げない。
- `include_feeds` で同一オリジンに公開された RSS・Atom の参照を、`include_sitemaps` で起点の robots 宣言、HTML の公開サイトマップ、同一オリジンの下位目次を使う。いずれも省略時は無効。目次やフィードも同じジョブに入り、各取得を1件、各リンクを深さ1として数える。最大100件、深さ0～5。フィード本文やサイトマップは検索・必要語判定の対象外。記事を別途読み、取得条件と関連性を確認する。
- `interval_hours` が正なら既存のスケジューラーが実行期限を確認する。再訪候補では URL ごとに変更頻度を記録し、確認時期を過ぎている資料を優先する。テーマ内で同じ本文を繰り返し登録しない。版や言語を分け、類似判定はさらに同じホストと見出しに限定する。別テーマの参照先は維持する。

## いつ止まるか

`stop_when` を明示したテーマだけで早期終了を判定する。確認済みの可読本文を使い、HTML では先頭2万文字、PDF では抽出済みの範囲を見る。URL やタイトルだけの一致、取得失敗、確認画面、noindex、重複本文は必要語・増分の判定に使わない。

本文を小文字化し空白をまとめ、連続する4文字ごとのハッシュから小さい順に最大128個を採る。各本文について、以前の本文の標本にない割合を整数の百分率で記録する。これは新規性の近似であり、意味の同一性を保証しない。同じ版・言語・ホスト・見出しの長い資料では、標本が大きい側の95%以上を共有する場合も重複として扱う。

登録例では必要語がすべて見つかった状態で、増分15%未満が2件続き、判定対象の本文が3件以上になったら終了する。`get_job_status` と管理画面で進捗を確認できる。

| `exploration` の項目 | 値 |
| --- | --- |
| `unmet` | 未確認の必要語 |
| `gain_percent` | 対象になった本文ごとの新規情報の割合 |
| `failures` | 取得エラーの種類と件数 |
| `listings`, `remaining` | 取得したフィードと目次の件数、待ち行列に残った件数 |
| `reason` | `coverage_saturated`、`page_budget`、`frontier_exhausted`、`cancelled`、`failed` |

`cancel_job` の後や異常終了後には同じジョブを `resume_job` で再開する。判定の標本と待ち行列を一緒に保存する。早期終了は `partially_completed` と `coverage_saturated` で明示する。未訪問ページを索引から消さない。条件を変えて続きを調べたい場合はテーマを更新し、新しい巡回を開始する。

## 確認方法

`cargo test --locked --lib jobs::` で、ローカル HTTP フィード、同一の巡回を途中から再開した場合の停止位置、既存ページの保持を検証する。`cargo test --locked --lib web::crawl_api::discovery` で DOM と nofollow を検証する。`python3 tools/test_themes.py target/debug/xyzsearch` は外部のページを読まずに管理 API を検査する。大きな資料群の追加については [日英資料の取り込みと計測](manuals.md) を参照。
