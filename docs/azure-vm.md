# Azure に XYZSearch の移行試験用 VM を作る

既存クライアントの接続先は `http://firecrawl:3002` のままにする。新しい VM は `xyzsearch` という別名で Tailscale に参加させる。最初に新 VM 内で検索を確認する。ここまでの作業では旧サーバーを停止せず、名前・IP・ポートを変更しない。

試験用 VM の構築後は[認証付きの転送経路と切り戻しの手順](azure-cutover.md)に進む。

## 1. Azure Portal で VM を作成する

[Microsoft の Linux VM 作成手順](https://learn.microsoft.com/azure/virtual-machines/linux/quick-create-portal)に沿って「仮想マシン」から作成を選ぶ。サブスクリプションと料金見積もりを確認してから確定する。以下は検索と少数の巡回を試すための初期案。LLM の同居や10万件での性能は別に検証する。

| 設定 | 試験用の例 |
| --- | --- |
| リソースグループ | 専用の `rg-xyzsearch` |
| VM 名・管理者 | `xyzsearch`、`azureuser` |
| リージョン | 旧機や利用者に近く、必要な SKU の割当量があるリージョン |
| イメージ | Ubuntu Server 24.04 LTS、x64、Gen2 |
| サイズ | [Standard_D4s_v5](https://learn.microsoft.com/azure/virtual-machines/sizes/general-purpose/dsv5-series) の 4 vCPU、16 GiB |
| OS ディスク | 128 GiB のマネージド SSD。試験用の索引と Docker のビルド領域を含む |
| 認証 | 管理者の SSH 公開鍵。秘密鍵は管理端末だけに保管 |
| ネットワーク | 専用 VNet とサブネット。公開受信ポートは「なし」。NSG で送信元を限定 |
| 送信 | 既存の NAT Gateway または VM に割り当てた Standard パブリック IP など、[明示的な送信経路](https://learn.microsoft.com/azure/virtual-network/ip-services/default-outbound-access)を用意 |

管理経路がある場合は Azure Bastion などから初回 SSH 接続する。Bastion を使う場合はそのサブネットからの TCP 22 を許可する。パブリック IP で初回接続する場合だけ、[NSG](https://learn.microsoft.com/azure/virtual-network/network-security-groups-overview) に管理端末のグローバル IPv4 アドレス1件を `/32` で指定し、TCP 22 を一時許可する。3002、8080、ブラウザ用ポートは公開しない。

Azure Portal の新 VM で「実行コマンド」から [RunShellScript](https://learn.microsoft.com/azure/virtual-machines/linux/run-command) を選択し、次のコマンドで SSH ホスト鍵の指紋を取得する。初回接続時に照合する。

```sh
ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
```

## 2. 新 VM を Tailscale に参加させる

新 VM にログインし、Ubuntu 24.04 用の[公式パッケージ](https://pkgs.tailscale.com/stable/#ubuntu-noble)を設定する。以下のブロックは新 VM の Bash で実行する。

```bash
set -euo pipefail
source /etc/os-release
test "$VERSION_CODENAME" = noble
test "$(dpkg --print-architecture)" = amd64
sudo apt-get update
sudo apt-get install -y ca-certificates curl openssl
curl -fsSL https://pkgs.tailscale.com/stable/ubuntu/noble.noarmor.gpg |
  sudo tee /usr/share/keyrings/tailscale-archive-keyring.gpg >/dev/null
curl -fsSL https://pkgs.tailscale.com/stable/ubuntu/noble.tailscale-keyring.list |
  sudo tee /etc/apt/sources.list.d/tailscale.list >/dev/null
sudo apt-get update
sudo apt-get install -y tailscale
sudo systemctl enable --now tailscaled
sudo tailscale up --hostname=xyzsearch
tailscale ip -4
tailscale status
```

表示された URL を自分のブラウザで開き、旧機と同じ tailnet に参加する。承認が必要な場合は管理画面で承認する。認証用 URL や鍵をチャットに貼らない。

通常の OpenSSH を Tailscale 経由で使う。管理端末から新 VM の TCP 22 に接続できるように tailnet のアクセス権を限定する。既存の Tailscale SSH を使う場合は[接続ポリシーと既存接続への影響](https://tailscale.com/docs/features/tailscale-ssh)を確認する。旧機の SSH 設定はこの手順では変更しない。

管理端末の別のターミナルで次を実行する。MagicDNS を利用できない場合は新 VM の Tailscale IP を使う。SSH ホスト鍵を照合し、別のセッションで再接続できてから一時的な公開 SSH 受信規則を削除する。管理用の鍵と復旧手段は残す。

```bash
tailscale ping --c 2 xyzsearch
ssh azureuser@xyzsearch 'hostname; id -un; tailscale ip -4; df -h /'
```

ここまでで構築担当へ引き継げる。新旧の SSH 接続名とユーザー名、管理コマンドを実行できる接続元を共有する。秘密鍵や認証トークンは共有しない。

## 3. 新 VM に Docker Engine と Compose を導入する

新規の Ubuntu 24.04 x64 VM で[Docker 公式の apt リポジトリ](https://docs.docker.com/engine/install/ubuntu/)を使う。

```bash
set -euo pipefail
sudo install -m 0755 -d /etc/apt/keyrings
sudo curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
sudo chmod a+r /etc/apt/keyrings/docker.asc
sudo tee /etc/apt/sources.list.d/docker.sources >/dev/null <<'APT'
Types: deb
URIs: https://download.docker.com/linux/ubuntu
Suites: noble
Components: stable
Architectures: amd64
Signed-By: /etc/apt/keyrings/docker.asc
APT
sudo apt-get update
sudo apt-get install -y docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
sudo systemctl enable --now docker
sudo docker compose version
sudo docker buildx version
```

## 4. main のソースを転送する

XYZSearch のリポジトリがある開発機で実行する。新 VM に空のディレクトリを作る。既存ディレクトリがあれば中断する。`git archive` は追跡済みのソースだけを送る。開発機の索引、秘密設定、ジョブはコピーしない。

```bash
set -euo pipefail
git fetch origin main
rev=$(git rev-parse origin/main)
printf 'Deploying %s\n' "$rev"
git archive "$rev" | ssh azureuser@xyzsearch 'mkdir -m 700 ~/XYZSearch-stage && tar -xf - -C ~/XYZSearch-stage'
```

## 5. ループバック限定で試験起動する

新 VM で実行する。試験用の Compose プロジェクトを分ける。静的取得と自前索引を先に確認するため、JS 描画と直接 URL 取得を無効化し、同梱の Firecrawl を起動しない。初回ビルドにはインターネットへの送信が必要。

```bash
set -euo pipefail
cd ~/XYZSearch-stage
umask 077
test ! -e .env
token=$(openssl rand -hex 32)
printf 'COMPOSE_PROJECT_NAME=xyzstage\nXYZ_MCP_TOKEN=%s\nXYZ_ALLOW_FETCH=0\nXYZ_ALLOW_INDEX=0\nXYZ_RENDER=off\nXYZ_BROWSER_URL=\nXYZ_SCREENSHOT_URL=\n' "$token" > .env
unset token
sudo docker compose -p xyzstage config -q
sudo docker compose -p xyzstage up -d --build --no-deps xyzsearch
sudo docker compose -p xyzstage ps
curl --retry 15 --retry-connrefused --retry-delay 2 -fsS http://127.0.0.1:8080/healthz
```

一覧で `127.0.0.1:8080` のみを公開していることを確認する。新規の索引は空。次の試験では同梱の公開サンプルを最大10ページ取得する。既存の本番索引に対しては実行しない。

```bash
set -euo pipefail
cd ~/XYZSearch-stage
sudo docker compose -p xyzstage cp tools/compare-seeds.txt xyzsearch:/data/seeds.txt
sudo docker compose -p xyzstage exec -T xyzsearch rustxng-index crawl \
  --seeds /data/seeds.txt --out /data/index-docs --max-pages 10 --max-depth 0
sudo docker compose -p xyzstage restart xyzsearch
curl --retry 15 --retry-connrefused --retry-delay 2 -fsS http://127.0.0.1:8080/healthz
token=$(sed -n 's/^XYZ_MCP_TOKEN=//p' .env)
test -n "$token"
printf 'Authorization: Bearer %s\n' "$token" |
  curl -fsS -H @- -H 'Content-Type: application/json' \
    -d '{"query":"Python tutorial","mode":"local","limit":2}' http://127.0.0.1:8080/v2/search |
  python3 -c 'import json,sys; r=json.load(sys.stdin); assert r["success"] and r["data"]["web"] and r["fallbackUsed"] is False; print("local search OK")'
unset token
```

検索が0件なら取得履歴と索引を確認する。サンプルは運用データに含めない。実運用には別の永続ボリューム、対象テーマと起点 URL、バックアップおよび[復元試験](recovery.md)を用意する。

## 6. 既存の入口を維持して切り替える

- 旧機で 3002 番を管理するプロセス、リバースプロキシの有無、設定の保存先、実行中のジョブ、認証、利用中の API を調べる。変更前の設定を退避し、復旧コマンドを確認する。
- 新 VM は試験中のループバック待受を維持する。管理端末からの確認には `ssh -N -L 127.0.0.1:18080:127.0.0.1:8080 azureuser@xyzsearch` を使う。管理用トンネルは本番経路にしない。
- 本番では旧機からだけ到達できる Tailscale 内の認証付き入口を新 VM に用意する。旧機の 3002 番で既存プロキシまたは新設のプロキシが振り分ける。Firecrawl が直接 3002 番を使う場合は待受の競合と中断時間を事前に確認する。
- [移行計画](firecrawl-migration.md)に従い、利用者を識別できる試験用の検索だけから始める。旧機の匿名利用者全員に共通の管理者トークンを付与しない。未対応の要求と既存ジョブの照会は旧系に固定する。エラー時に同じ POST を再送しない。
- 差異や障害が発生した場合は新規要求を旧機に戻す。発行済みのジョブとセッションは発行元で完了させる。試験用の新 VM だけを停止する場合は `~/XYZSearch-stage` で `sudo docker compose -p xyzstage stop xyzsearch` を実行する。ボリュームを残す。
- この構成では旧 VM が入口として残る。旧 VM 自体の廃止には、名前解決と IP 直指定の利用状況を確認し、別途入口を移す必要がある。
