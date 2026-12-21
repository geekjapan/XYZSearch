# v4 索引に CPU の意味検索を加える

`semantic_search` を明示的に使うときにだけ、既存のローカル検索と CPU で計算した近さを組み合わせる。Rust 単体の通常検索には追加の依存関係はない。設定する場合も常駐の HTTP サービスや外部の埋め込み API は使わない。以下の資料、モデル、プログラムは信頼できる運用者が確認して配置する。

## 利用範囲を決める

1つのサーバープロセスに1つのテーマと1つの世代を指定する。例えば次の `scope.json` は許可を受けた運用者と、トークンの設定で `semantic_search` を許可した `docs-reader` だけに、この2件を許可する。名前付きエージェントにはツールとスコープ両方の許可が必要。公開の匿名 HTTP セッションからこの機能は呼び出せない。

```json
{
  "theme": "rust",
  "agents": ["docs-reader"],
  "urls": ["https://rust-lang.org/", "https://rust-lang.org/ja/"]
}
```

`urls` は v4 に登録されている正規 URL との完全一致。テーマを分けるにはそのテーマの承認済み URL と専用の世代を用いる。スコープは `semantic_search` のキーワード候補と意味検索候補の双方に適用される。他の検索・読み取りツールには個別の権限設定がある。同じ制限を受けるエージェントには、より広い資料を読めるツールを付与しない。スコープ、エージェント、モデル、世代を変更するときは設定とサーバーを一緒に切り替える。

キーワード検索は `local_index` の許可済み URL だけを対象に上位20件を選び、通常のホスト別上限や順位調整を適用する。`wikipedia_index` の別索引は使わない。許可 URL が現行世代の全文書を含むと実際に照合できた場合だけ、同じ索引の読み取り世代と同じ URL 集合でその判定を再利用する。世代の切り替えや資料の追加・削除では再確認する。返却前の許可 URL の照合はキーワードとベクトルの双方で毎回行う。

[専用のテーマ索引](theme-sources.md)は `search_theme` で検索する。固定スコープが専用テーマと同名の場合、テーマ名省略時やキーワードのみの検索も含めて `semantic_search` を拒否する。

## 事前準備

公開の配布物の取得と、手元での索引作成・検索は別の工程とする。CPython 3.12 と Linux x86-64 で確認した。[固定したリリースとファイルの SHA-256](vector-models.json) に従い、使うモデルだけを `$work/models/e5` または `$work/models/bge` に置く。ファイル名は各モデルの `model.onnx` と `tokenizer.json`。運用中はモデル、実行環境と世代を読み取り専用にする。

- [multilingual-e5-small](https://huggingface.co/intfloat/multilingual-e5-small) は [公式の CPU 向け量子化版](https://huggingface.co/intfloat/multilingual-e5-small/tree/main/onnx) を使用。問い合わせに `query: `、資料に `passage: ` を付け、パディングを除く平均を正規化する。384次元。AVX-512 VNNI 向けの版を使用した。
- [BGE-M3](https://huggingface.co/BAAI/bge-m3) は [Xenova の int8 変換](https://huggingface.co/Xenova/bge-m3) と BAAI のトークナイザーを使用。[CLS の出力](https://huggingface.co/BAAI/bge-m3/blob/main/1_Pooling/config.json)を正規化する。1024次元の密ベクトルだけを評価した。両モデルの配布元は MIT と表示している。
- [ONNX Runtime](https://onnxruntime.ai/docs/performance/tune-performance/threading.html) の CPU プロバイダーで、1回の処理に最大4スレッドを使う。どちらも一度に16件、先頭64トークンを使う。[USearch](https://github.com/unum-cloud/usearch) で半精度行列をメモリマップし、コサイン距離を全件について計算する。候補を最大40件に絞る。

`work` は絶対パスの作業領域とする。以下はリポジトリのルートで実行する。モデルを別途配置し、最初の準備時だけ Python の依存パッケージを取得する。

```bash
python3.12 -m venv "$work/venv"
"$work/venv/bin/python" -m pip install --only-binary=:all: -r tools/local-vectors-requirements.txt
cargo build --locked --release --bin rustxng-index --bin xyzsearch
bin="$(pwd)/target/release"
"$bin/rustxng-index" verify --index "$work/next"
"$work/venv/bin/python" tools/local_vectors.py build \
  --indexer "$bin/rustxng-index" --index "$work/next" --scope "$work/scope.json" \
  --model e5 --models "$work/models" --generation "$work/generation-1"
```

`rustxng-index vector-inputs` はコミット済みの v4 資料だけを読み、タイトル最大200文字と許された抜粋最大300文字を標準出力経由で渡す。抜粋禁止ならタイトルだけを使い、本文で補わない。URL、言語、内容と入力の指紋を記録し、埋め込み後の世代に本文や抜粋を複製しない。ベクトル自体も資料由来の情報として管理する。スコープは32 MiB、URL は10万件、世代のマニフェストは64 MiB が上限。

## 問い合わせる

対象の v4 索引を `settings.toml` の `search.local_index_path` に設定し、`search.mode = "local_only"` とする。以下は運用者が使うローカルの標準入出力モード。HTTP を使う場合は認証を設定し、同じ環境変数で起動する。

```bash
export XYZ_VECTOR_PYTHON="$work/venv/bin/python"
export XYZ_VECTOR_SCOPE="$work/scope.json"
export XYZ_VECTOR_MODEL=e5
export XYZ_VECTOR_MODELS="$work/models"
export XYZ_VECTOR_GENERATION="$work/generation-1"
"$bin/xyzsearch" mcp --profile clean --tools search --config "$work/settings.toml"
```

`semantic_search` に次のような引数を渡す。

```json
{"query":"Rust でどんなプログラムを書けますか","mode":"local","language":"ja-JP","theme":"rust","limit":5,"timeout_ms":5000}
```

- `theme` を省くと設定中のテーマに限定する。異なる名前や許可外のエージェント、無効なスコープでは処理を拒否する。一般の `search` に範囲を広げて再試行しない。
- `keywords_only: true` で同じ範囲のキーワード結果だけを確認できる。`ranking` は `keyword`、`e5_rrf`、`bge_rrf` のいずれか。別設定の [Qdrant](vectors.md) 経路は `qdrant_rrf` を返す。
- 最初のリクエストで、サーバーが隔離モードの Python 子プロセスを1つ起動する。認証情報を引き継がず、問い合わせは標準入力に渡す。モデルと世代のチェックサムをロード時に照合する。対応する CPU 命令、依存関係、モデルファイルの不足、破損、異常終了、期限超過時は、許可されたキーワード結果と `warning` を返す。埋め込み先への切替は行わない。ストレージの破損検査は配布元の署名検証を代替しない。
- `timeout_ms` は子プロセスの待ち行列・起動・処理全体の予算で、1～10,000 ms、既定は5,000 ms。キーワード検索は並行する。処理中の期限超過では子を終了させ、次のリクエストで作り直す。コールドスタートと同時接続時の待機時間に注意する。

## 更新、削除と復旧

変更後の作業用 v4 索引を確認し、同じ作成コマンドで `--previous "$work/generation-1" --generation "$work/generation-2"` と指定する。既存のディレクトリは上書きしない。モデル、テーマ、URL、言語、内容の指紋と許可された入力が一致した行だけを再利用する。モデル変更時は全件再計算する。削除済みの URL は新世代に含めない。世代を作るたびに v4 全体の走査とベクトルファイルの書き出しは必要になる。

稼働中も結果を返す直前に v4 を読み直し、削除、`noindex`、本文や抜粋制限の変更で無効になった候補を除く。未反映の更新は対応する世代の再作成で取り込む。旧世代からの復旧時は現行の閲覧許可・取り下げに反しないことを確認し、検証済みの v4 索引と対応する世代、モデル、スコープを指定して再起動する。取り下げを含む旧ファイルは運用の削除方針に従う。

[評価と実測結果](vector-evaluation.md) に比較方法、性能と未確認点を示す。
