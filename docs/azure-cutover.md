# Firecrawl の接続先を維持した Azure への切り替え

旧系を停止できるかは[依存の集計と隔離試験](retirement.md)で確認する。既存利用者の結果回収と長期観測が残っている。

既存クライアントは Tailscale 内の `http://firecrawl:3002` を使う。旧機の Tailscale Serve がループバックのゲートウェイに渡し、ゲートウェイが HTTP 要求ごとに転送先を決める。新規の AI エージェントは同じホストの `/agents/agent/mcp` を使う。Azure の公開ポートを追加する必要はない。
主系の接続障害時も自前限定の検索を続けるには、[旧機の予備索引](standby.md)を設定する。


[初回の切り替え](azure-cutover-results.md)と[日英索引の拡充後の実測](azure-bilingual-results.md)に、試験した経路と未移行の機能を記録している。

## 何がどこへ届くか

| 要求 | 処理先 |
| --- | --- |
| XYZSearch 専用の Bearer を付けた `/v2/…`、`/v1/scrape`、`/agents/<名前>/mcp` | 全段階で Azure。所有者・操作権限は XYZSearch が検査 |
| `GET /` の疎通確認 | 入口が[固定の本文](retirement.md#トップページの疎通確認は入口が答える)を返す |
| 既存の Crawl、Batch、Browser、Interact、Extract、Agent、ジョブ照会・取消 | Firecrawl。移行中のジョブは発行元で回収する |
| 既存の対応済み Search、Map、v1/v2 Scrape | 下表の段階に応じて Azure に移す。応答の `X-XYZSearch-Backend` は `xyzsearch` または `firecrawl` |
| 未対応オプションや 64 KiB を超える通常の JSON | Firecrawl。旧系用でも 10 MiB を上限とする |
| 旧系を遮断した `live` 段階で、対応済みの検索元に `alexandria` を加えた正しい Search | Azure。検索を始めずに403を返す |
| 振り分け不能な明示的な `mode`、TLS 検証無効化 | 422。不正な JSON と下記の重複キーは400、圧縮された振り分け対象の要求は415 |

既存の Search、Map、v1/v2 Scrape を振り分ける際、入口は本体直下と `scrapeOptions` 直下の重複キーを拒否する。Search では `sources` の配下全体と、`scrapeOptions.formats` 配列の各オブジェクト直下も対象になる。未対応の入れ子全体を検査する機能はない。`origin` と `integration` は省略するか文字列で送る。`null` は旧系を必要とする指定に含まれる。専用認証で直送した Search と Map は、項目名が重複した本体を XYZSearch が422で拒否する。

公式 CLI と MCP が自動で加える `alexandria` は、`live` 段階で `-disable-legacy` を付けた場合だけ Azure へ送る。入口は検索元を取り除かず、元の本体をそのまま渡す。[403の条件](v2.md)は Azure が判定し、対応するクライアントが元の条件で再送する。旧系を併用している間は従来どおり旧系へ送り、`mode` を明示した要求は422で拒否する。予備系には送らない。オフラインの `-check-search` は併用時の判定なので、`legacy` または `blocked` を返す。

[公式クライアントの Search と Map](retirement.md#公式クライアントの検索と-map)に対応する版へは、検索サーバー、入口の順に更新する。入口だけ先に更新すると、従来は旧系に送った要求を古い検索サーバーが422で拒否する。

`xyz_` は新しい資格情報の予約接頭辞。旧系のキーは新系へ渡さない。変換時にクライアントの Cookie、キー、Tailscale の識別情報を取り除き、専用の `compat` 権限だけで処理する。ローカルの転送元と Serve の最後の転送元アドレスを検査し、指定端末または Serve がユーザーを識別した接続に限定する。タグ付き端末など、利用者を識別できない端末は指定端末を除き旧系を使う。旧機のローカルプロセスは信頼境界内に置く。Serve へのアクセス権は tailnet 側でも制限する。

| 段階 | 既存の要求を Azure に移す範囲 |
| --- | --- |
| `legacy`、設定なし、未知の値 | なし |
| `canary` | 指定した1端末からの `scrapeOptions` なしの Web 検索 |
| `search` | 対象端末の `scrapeOptions` なしの検索と Map |
| `live` | 上記、`scrapeOptions` 付きの Web 検索、v1/v2 の対応済みページ取得 |

互換転送は [request.go](../deploy/cutover/request.go) の許可リストで判断する。検索は最大10件、検索の `timeout` は1〜300,000ミリ秒、地域は省略または検証した日英の組み合わせ、Map は最大200件、取得の待機は最大5秒。ブラウザー操作、セッション維持などは旧系に残す。専用 Bearer では [XYZSearch の v2 仕様](v2.md) を使う。

検索元の文字列配列と、Python SDK が送る `[{"type":"web"}]` などの配列は同じ基準で転送する。予備系の対象も従来どおり Web 単独の自前限定検索に限る。本体直下の `tbs` は [期間を指定した検索](v2.md#期間を指定した検索)の条件に合えば Azure へ送る。検索元の中に `tbs` などの追加条件を指定すると、互換転送ではモード未指定なら旧系に残り、モードを指定すると拒否される。重複した検索元のキーは入口で拒否する。更新は [主系を先にして入口を後にする](retirement.md#検索サーバーと入口の更新順)。

[Search で指定できる既定値](v2.md) は、入力に明記されていても互換転送できる。`scrapeOptions` が空の場合や `formats` が空配列の場合も、従来形式の要求を移すのは `live` 段階に限る。既存の入口の判定と XYZSearch の入力処理は組み合わせて確認する。古い XYZSearch はこれらを拒否したり、形式を省略した検索で本文を取得したりするため、ゲートウェイだけを先に更新しない。

[旧系専用の操作名](retirement.md#旧系の操作名を確認する) を記録する版に更新するときは、最初に集計とダッシュボードの取り込みに使う `tools/retirement.py` を更新する。主系、入口の順に動作を確認する。新しい操作名が付いても、旧系転送と遮断の件数には引き続き含まれる。

ゲートウェイは `backend`、`route`、`status`、`ms`、`reason` を記録する。`reason` が `unknown_field` なら未対応の引数、`unsupported_value` なら未対応の値、`not_ready` なら準備未完了を示す。実際のキー名、検索語、URL、認証情報は含めない。[手元での転送判定](retirement.md#検索の転送原因を手元で調べる)には架空の入力を使う。[判定の定数](../deploy/cutover/proxy.go)で集計する。新系の取得処理では `rustxng::scrape` に分類と、判明した場合は相手先の HTTP ステータスを記録する。旧版のアクセス記録から過去の失敗理由は復元できない。

通常の互換転送では、POST の前に1秒以内の匿名 GET で Azure の `/readyz` と自前索引を確認する。停止中や索引未準備なら旧系に1回送る。明示した `mode` と専用 Bearer は必ず新系へ送り、到達不能なら 502 を返す。送信後の切断・タイムアウト・拒否では再送しない。Azure の検索モードは別の判断で、`local` は自前限定、既定の `auto` は0件・タイムアウト・検索障害時に外部検索を許可する。検索語を外部に出せない場合は専用認証で `mode=local` を選ぶ。

## Azure で準備するもの

[VM の作成](azure-vm.md)を終えた Linux x86_64 と `!override` に対応する Docker Compose を使う。実機で検証した Compose は v5.8.1。以下の `AZURE_IP`、`EDGE_IP`、`CANARY_IP` は各マシンで `tailscale ip -4` を実行して確認した IPv4 アドレス。リリースは検証済みコミットの `git archive` から展開する。タグと `XYZ_RELEASE` には同じ完全なコミット ID を使う。

初回だけ、他の利用者が読めないディレクトリで `python3 deploy/cutover/init_settings.py settings.new firecrawl:3002 "${EDGE_IP}:3002" 127.0.0.1:18081` を実行する。既存の設定を上書きしない。設定はコンテナの UID 10001 だけが読めるように配置する。次の更新からは同じファイルを使い、配布物・ログ・Git から除外する。

```bash
export XYZ_LIVE_SETTINGS="$HOME/XYZSearch-live/settings.private.toml"
test ! -e "$XYZ_LIVE_SETTINGS" && sudo install -o 10001 -g root -m 0400 settings.new "$XYZ_LIVE_SETTINGS"
```

保管元の平文コピーも保護する。権限は検索専用の `reader`、変換専用の `compat`、ブラウザーとジョブを使える `agent` に分ける。管理者用・変換用のキーはクライアントに渡さない。同じ `agent` キーを複数利用者で共有するとジョブの所有者も共通になる。利用者を分ける場合は個別の `[[mcp.agents]]` と MCP パスを用意する。

移行用の初期設定では `[outgoing]` の `keepalive_expiry = 60.0` で、同じサイトへの接続を最大60秒間再利用する。本文を保存する時間や明示的な待機時間は変わらない。以前の設定を引き継ぐ場合は、必要に応じてこの値だけを更新する。

リリース直下の `.env` に `XYZ_LIVE_SETTINGS` の絶対パス、`XYZ_RELEASE`、`XYZ_PUBLIC_ORIGIN=http://firecrawl:3002` を指定する。秘密値は入れない。比較用インスタンスでは別のプロジェクト名・ボリューム・ループバックポートを用意し、公開起点にもそのポートを使う。既存の索引を使う場合は更新中の書き込みを避け、`index-docs` と `seeds.txt` のバックアップを別ボリュームへ復元して [v4 索引を検査](recovery.md)する。試験環境に実ジョブをコピーしない。索引のロックを作成できるよう、実行ユーザーが書き込めるデータ領域に復元する。

```bash
compose_live() {
  sudo docker compose -p xyzlive -f compose.yaml -f deploy/cutover/azure.yaml --profile extraction "$@"
}
compose_live config -q
compose_live build xyzsearch capture extractor
compose_live pull searxng
compose_live up -d --no-build --pull never --no-deps searxng xyzsearch capture extractor
compose_live exec -T xyzsearch rustxng-index verify --index /data/index-docs </dev/null
curl -fsS http://127.0.0.1:18081/readyz
```

SSH 経由でスクリプトを標準入力から渡す場合、入力を必要としない `docker compose exec -T` には `</dev/null` を指定する。後続の確認や復旧用トラップの解除が読み飛ばされるのを防げる。完了後は別の接続で、稼働中のイメージ、索引件数、ジョブ状態、実際の検索結果を再確認する。

`searxng` は期間を指定した検索だけに使い、ホストのポートを公開しない。設定は [deploy/cutover/searxng](../deploy/cutover/searxng) にあり、検索元を Google CSE に限定する。起動しなくても `/readyz` は変わらないため、`tbs` を付けた検索も1回実行して確認する。

`ready` と `local_index` が両方 true であることを確認する。新規環境では先に[索引を作成](azure-vm.md)する。初回の Capture ビルドは Compose で固定した Playwright サービスを使う。検索コンテナ内の `FIRECRAWL_URL` は空にして、同じ入口への循環を防ぐ。

Azure 側の転送は旧機のアドレスだけに制限する。ソケットは Tailscale より後に起動し、通常のソケット起動順との循環を避ける。

```bash
sed -e "s/@AZURE_IP@/$AZURE_IP/g" -e "s/@EDGE_IP@/$EDGE_IP/g" \
  deploy/cutover/xyzsearch-private.socket.in > xyzsearch-private.socket
sudo systemd-analyze verify "$PWD/xyzsearch-private.socket" "$PWD/deploy/cutover/xyzsearch-private.service"
sudo install -m 0644 xyzsearch-private.socket deploy/cutover/xyzsearch-private.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now xyzsearch-private.socket
```

旧機から `curl -fsS --max-time 5 "http://$AZURE_IP:18081/readyz"` が成功し、第三の端末からは接続できないことを確かめる。拒否を実測できない場合はソケットを有効なままにしない。

## 旧機で入口を設置する

元の Serve のルールとバックエンドを読み取り、`3002` が旧機の `127.0.0.1:3002` に転送されていることを確認する。設定の退避先に既存ファイルがある場合は上書きしない。旧系のキュー、未回収結果、監視対象も確認する。

```bash
umask 077
mkdir -p "$HOME/xyzsearch-cutover"
( set -C && sudo tailscale serve status --json > "$HOME/xyzsearch-cutover/serve-before.json" )
sudo install -d -m 0755 /etc/xyzsearch-edge
```

管理経路を通して Azure の `compat` だけを旧機の `/etc/xyzsearch-edge/compat.token` に渡す。root 所有、0600 とし、キーをログ、コマンド引数、シェル履歴に載せない。サービスは systemd の `LoadCredential` 経由で読む。

旧機と同じアーキテクチャで Go 1.23 以降を使い、`deploy/cutover` で `go test -race ./...` と `go vet ./...` を実行する。`CGO_ENABLED=0 go build -trimpath -o xyzsearch-edge .` で作った実行ファイルと [サービス定義](../deploy/cutover/xyzsearch-edge.service.in) を旧機に配置する。以下はこの2ファイルのあるディレクトリで実行する。

```bash
sudo install -m 0755 -D xyzsearch-edge /usr/local/libexec/xyzsearch-edge
sed -e "s/@AZURE_IP@/$AZURE_IP/g" -e "s/@CANARY_IP@/$CANARY_IP/g" \
  xyzsearch-edge.service.in > xyzsearch-edge.service
sudo systemd-analyze verify "$PWD/xyzsearch-edge.service"
sudo install -m 0644 xyzsearch-edge.service /etc/systemd/system/
sudo systemctl daemon-reload

set_search_stage() {
  case "$1" in legacy|canary|search|live) ;; *) return 2 ;; esac
  printf '%s\n' "$1" | sudo tee /etc/xyzsearch-edge/stage.new >/dev/null &&
    sudo chmod 0644 /etc/xyzsearch-edge/stage.new &&
    sudo mv /etc/xyzsearch-edge/stage.new /etc/xyzsearch-edge/stage
}
set_search_stage legacy
sudo systemctl enable --now xyzsearch-edge.service
sudo systemctl is-active xyzsearch-edge.service
```

先に旧機のループバックで確認する。試験クライアントから `ssh -NT -L 127.0.0.1:13002:127.0.0.1:13002 firecrawl` で限定接続し、別の端末で `python3 tools/check_cutover.py --origin http://127.0.0.1:13002 --stage legacy` を実行する。この試験は公開例だけを使う。旧系の検索は外部検索を利用することがある。

## 実際の切り替えと復旧

1. 旧機で `sudo tailscale serve --bg --yes --http=3002 http://127.0.0.1:13002` を実行する。Serve 全体をリセットしない。他ポートの設定が変わっていないことを確認する。
2. 指定端末で `python3 tools/check_cutover.py --origin http://firecrawl:3002 --stage legacy` を実行する。旧系の保存済みジョブを照会できることも確認する。
3. 旧機で `set_search_stage canary`、指定端末で上の試験の `--stage` を `canary` に変えて実行する。次に `search`、最後に `live` を同じ手順で確認する。予期しない宛先や重複実行があれば次に進めない。
4. `live` では `firecrawl-py==4.63.0` で `XYZ_MCP_TOKEN=fc-test python3 tools/check_firecrawl_sdk.py --candidate http://firecrawl:3002` を実行し、既存 SDK の変換経路を通す。専用の認証付きエージェントからも検索、ジョブの発行・照会、MCP の利用を確認する。キーは秘密管理から対象プロセスにだけ渡す。
5. 旧機の `sudo journalctl -u xyzsearch-edge.service -o cat` で処理先、操作、HTTP 状態、所要時間を照合する。URL、本文、キー、個別ジョブ番号は記録しない。

**互換転送の停止**には `set_search_stage legacy` を使う。次の要求から通常の互換呼び出しが旧系に戻る。専用 MCP と新系のジョブはそのまま回収できる。

**入口全体の復旧**には旧機で `sudo tailscale serve --bg --yes --http=3002 http://127.0.0.1:3002` を実行し、保存してある Serve 設定と比較する。この場合は同じ入口から専用 Bearer を送らない。新系の処理は Azure 側の認証済み管理経路から回収する。戻し先の健全性を確認し、変更前の要求を自動再送しない。障害が解消したら `legacy` から再試験する。

バイナリを戻すときは互換転送を先に止めて実行中の新系ジョブを回収し、直前のリリースと設定で同じ Compose プロジェクトを再起動する。旧版に戻せない索引は別ボリュームに復元・検査してから使う。旧系停止の判断は[併用・移行計画 M7](firecrawl-migration.md)に従い、少なくとも7日間と最長の実行周期を観察してから行う。

### Azure が再起動したとき

1. 旧機でゲートウェイの稼働と段階を確認する。`live` での通常の互換呼び出しに `backend=firecrawl` と `reason=not_ready` が出ていれば、送信前の準備確認で旧系を選んでいる。専用 Bearer を付けた要求と `mode` を明示した要求は Azure にだけ送る。接続できない場合は502を返し、指定された権限と外部送信条件を保つ。
2. Azure で対象のリリースと Compose プロジェクトを照合し、`/readyz` の `ready` と `local_index`、`rustxng-index verify` の件数・チェックサムを確かめる。書き込み中だったジョブは発行元に同じ ID で照会する。完了や中断の確認前に新しいジョブを発行しない。
3. 既存の入口から公開のサンプルで通常検索と `mode=local` の検索を行う。両方が `X-XYZSearch-Backend: xyzsearch`、自前に存在する語が `fallbackUsed=false` を返すことを確認する。既存 SDK と単一 MCP も新しいセッションで確認する。ゲートウェイは要求ごとに準備状態を検査する。復旧のたびに Serve の設定を上書きする必要はない。
