# XYZSearch での作業方針

スキル名やコマンドの指定がなくても、依頼の目的と現在の作業段階から手順を選ぶ。ユーザーが進め方を指定した場合は、その指定を優先する。

## pstack を既定にする

1. 開発作業の開始時に `~/.codex/skills/poteto-mode/SKILL.md` を読み、このプロジェクトの既定の作業方針として適用する。
2. 目的に合う手順を同ディレクトリの `playbooks/` から選ぶ。例えば、原因の調査には `investigation.md`、不具合の修正には `bug-fix.md`、性能の改善には `perf-issue.md` を使う。該当する原則や個別スキルは `~/.codex/skills/<名前>/SKILL.md` で確認する。
3. 調査から修正に移るなど、目的が変わった時点で手順を選び直す。完了前に依頼された結果を実物で検証し、確認できたことと未確認の点を伝える。

## Matt Pocock の手法で補う

次の条件に当てはまる段階で、表のスキルを自動で併用する。必要な `.agents/skills/mattpocock/<分類>/<名前>/SKILL.md` だけを読み、該当する手法を pstack の手順に組み込む。重複する作業は一度だけ行い、手順が競合したら pstack を優先する。

| 依頼や作業の内容 | 分類と名前 |
| --- | --- |
| 不具合や性能低下を再現し、原因を切り分ける | `engineering/diagnosing-bugs` |
| モジュールの責務、公開 API、テストの境界を設計する | `engineering/codebase-design` |
| 業務用語の意味を決める、用語集や設計判断の記録を更新する | `engineering/domain-modeling` |
| UI や状態遷移の案を試作して判断する | `engineering/prototype` |
| テストから実装を進める、結合テストを設計する | `engineering/mattpocock-tdd` |
| 変更差分を仕様とリポジトリの規約に照らしてレビューする | `engineering/code-review` |
| PR の本文を書く | `engineering/pr` |
| 一次資料を調べて調査結果を文書にまとめる | `engineering/research` |
| 本人しか行えない設定作業を対話式スクリプトで案内する | `engineering/wizard` |
| 質問を重ねて計画の前提や弱点を検討するよう依頼された | `productivity/grilling` |
| AGENTS.md やスキルなど、エージェント向けの指示を書く | `productivity/writing-for-agents` |

例えば「検索が遅くなった」なら、pstack の `perf-issue.md` で計測を進め、`diagnosing-bugs` で再現条件と原因を絞る。調査だけの依頼なら、原因と根拠を報告して終える。

Matt Pocock の `disable-model-invocation: true` の手順はユーザーが開始を選ぶ。仕様の公開やチケットの登録などは、依頼にその操作が含まれる場合に限る。スキルの選択自体を外部操作の許可とみなさない。

名前を指定された場合、`tdd` と `teach` は pstack 版を指す。Matt Pocock 版は `mattpocock-tdd` と `mattpocock-teach` で区別する。
