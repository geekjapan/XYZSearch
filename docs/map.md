# サイトの URL を探す

テーマや URL から関連サイトを提案する場合は、MCP または REST の `map_site` で `{"theme":"rust-guide"}` か `{"url":"https://doc.rust-lang.org/","propose":true}` を指定する。[発見経路、除外理由と専用テーマへの登録手順](theme-sources.md)を参照。以下は通常の URL マップの使い方。

MCP の map_site、POST /api/v1/tools/map_site と GET /api/v1/map で利用できる。通常は robots.txt のサイトマップを調べ、URL が見つからなければ起点ページのリンクを収集する。MCP は最大200件、GET は最大5,000件。

```json
{"url":"https://docs.python.org/","search":"tutorial","mode":"local","include_subdomains":true,"links":true,"limit":20}
```

- sitemap は include、skip、only のいずれか。only はリンクも検索も無効。links は true で起点リンクを常に追加し、false で無効にする。
- search は URL に含まれる文字列で絞り、検索結果で補完する。search_results=true で語句を指定せず検索結果を追加できる。検索には MCP の search 権限も必要。検索結果の source は search。既存の URL と重複するときは元の発見方法を残す。
- mode の既定は local。auto、hybrid、external はドメインと検索語が外部に送られる場合がある。fallback_used は自動切替の有無を示す。
- 既定は同一オリジン内。include_subdomains=true の場合もスキームと実効ポートが同じサブドメインのみ。返された URL を取得するときも通常の権限と公開 URL 制限が適用される。
- サイトマップや起点を取得せず、自前索引だけで探す場合は sitemap=skip、links=false、mode=local、search_results=true を指定する。

起点ページを読む場合、`source_url` は転送後の URL を示します。提供元が案内する Markdown、RSS、Atom、JSON Feed、PDF やダウンロード資料は `alternatives` に URL と種類を返します。これらは巡回範囲外の配布先を含むことがあり、候補を挙げるだけです。選んだ資料を読むには [resolve_source](source-resolution.md) を使います。`nofollow` のときは候補を展開しません。
