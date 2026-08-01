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

## ステップ2: フルCIチェック

セルフレビューの前にフルCIを実行し、機械的に検出できる問題を先に潰す：

```bash
cargo fmt
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
```

いずれかのステップが失敗した場合は **即座に停止** し、エラー内容を修正して該当ステップから再実行する。
すべて成功するまで繰り返す。この段階で修正（`cargo fmt` の自動整形を含む）が発生した場合は、
全ステップ成功後にローカルコミットしてから次へ進む（未コミットの修正は push に乗らないため）。

## ステップ2.5: セルフコードレビュー（自動実行）

`.claude/commands/self-review.md` を **Read ツールで読み込み、その手順をこの場で実行する**（スキル呼び出しには依存しない。ユーザーの指示も待たない）。

- 直前のステップ2でフルCIを実施済みのため、self-review.md 内のCI先行ステップは省略する。
- このセッションで既に最新の変更に対してセルフレビューを完了しており、その後コード変更が無い場合はスキップしてよい（self-review.md 側にも同じ判定がある）。ただし **ステップ1.5のリベースで origin/main 側の新規コミットを取り込んだ場合はスキップしない**。
- レビューで high / medium の修正が発生した場合は、self-review 手順内でフルCIが再実行されローカルコミットされる。修正しなかった low 指摘は self-review の報告に列挙される（push はブロックしない）。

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
   - [ ] cargo clippy --all-targets -- -D warnings
   - [ ] cargo test

   🤖 Generated with [Claude Code](https://claude.com/claude-code)
   ```

3. PR URLをユーザーに報告する

## GitHub Actions は確認しない

push・PR作成の後に、GitHub Actions の結果を確認・待機しては **ならない**（`gh pr checks` / `gh run list` / `gh run view` / `gh run watch` を呼ばない）。品質ゲートは**ステップ2のローカルフルCIのみ**。

GitHub 側の CI は課金/利用上限により、コードと無関係にジョブ未起動のまま failure になることが繰り返しある（偽の赤）。その真偽の切り分けは時間の浪費なので、確認自体を行わない。本物の CI 赤（toolchain 差分起因など）がマージ前に検出されなくなるのは、この方針の意図的な帰結として受け入れている（#1209）。
