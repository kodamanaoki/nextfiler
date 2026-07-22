タスク完了時にフルCIチェックを実行し、GitHubへpushしてPRを作成します。

以下の手順を実行してください：

## ステップ1: ブランチ確認

`git rev-parse --abbrev-ref HEAD` で現在のブランチを確認する。
mainブランチの場合は **即座に停止** し、「作業ブランチで実行してください」と報告する。

ブランチ名から issue番号を抽出しておく（作業ブランチは `worktree-<issue番号>-<機能名>` の形）。

## ステップ1.5: origin/main の取り込み（リベース）

CIの前に最新の `origin/main` を取り込む。main 側の変更と組み合わせた状態でCIを回すため、この順序は必須。

```bash
git fetch origin
git rebase origin/main
```

- 作業 worktree ではローカルの `main` はメイン worktree が占有しており更新されない。必ず `origin/main` を使う（`git merge main` は不可）。
- **競合が発生した場合は即座に停止** し、`git status` の競合ファイル一覧と各ファイルの競合箇所をユーザーに提示して指示を仰ぐ。**自動で解決してはならない。**
  ユーザーが解決した後、`git rebase --continue` で再開する（中止する場合は `git rebase --abort`）。

## ステップ1.7: セルフコードレビュー（自動実行）

`.claude/commands/self-review.md` を **Read ツールで読み込み、その手順をこの場で実行する**（スキル呼び出しには依存しない。ユーザーの指示も待たない）。

- このセッションで既に最新の変更に対してセルフレビューを完了しており、その後コード変更が無い場合はスキップしてよい（self-review.md 側にも同じ判定がある）。ただし **ステップ1.5のリベースで origin/main 側の新規コミットを取り込んだ場合、および直前の self-review が「未収束」で終了している場合はスキップしない**。
- レビューで修正が発生した場合は self-review 手順内でローカルコミットされ、直後のフルCIで最終検証される。
- self-review が **「未収束」**（第3ラウンドでも採用指摘が発生）を報告した場合は、**push せずに停止** し、当該指摘（修正済み・再レビュー未実施）をユーザーに提示して続行可否の指示を仰ぐ。

## ステップ2: フルCIチェック

以下を順番に実行する：

```bash
cargo fmt
cargo check
cargo clippy -- -D warnings
cargo test
```

いずれかのステップが失敗した場合は **即座に停止** し、エラー内容を修正して該当ステップから再実行する。
すべて成功するまで繰り返す。この段階で修正（`cargo fmt` の自動整形を含む）が発生した場合は、
全ステップ成功後にローカルコミットしてから次へ進む（未コミットの修正は push に乗らないため）。

## ステップ3: push

```bash
git push --force-with-lease -u origin <現在のブランチ名>
```

ステップ1.5のリベースで履歴が書き換わるため、push済みブランチへの再pushには `--force-with-lease` が必要。
`--force` は使わない（リモートに想定外の更新がある場合に拒否させるため）。

## ステップ4: PR作成

1. `gh issue view <issue番号>` でIssueのタイトル・内容を確認する
2. 以下の形式でPRを作成する：

   ```bash
   gh pr create \
     --title "<PRタイトル>" \
     --body "..." \
     --reviewer kodamanaoki
   ```

   PR本文のフォーマット：

   ```markdown
   ## 概要
   <変更内容の要約を箇条書きで>

   ## 対応Issue
   Closes #<issue番号>

   ## テスト
   - [ ] cargo fmt
   - [ ] cargo check
   - [ ] cargo clippy -- -D warnings
   - [ ] cargo test

   🤖 Generated with [Claude Code](https://claude.com/claude-code)
   ```

3. PR URLをユーザーに報告する
