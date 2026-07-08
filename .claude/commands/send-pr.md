タスク完了時にフルCIチェックを実行し、GitHubへpushしてPRを作成します。

以下の手順を実行してください：

## ステップ1: ブランチ確認

`git rev-parse --abbrev-ref HEAD` で現在のブランチを確認する。
mainブランチの場合は **即座に停止** し、「作業ブランチで実行してください」と報告する。

ブランチ名から `claude/<issue番号>-<機能名>` のissue番号を抽出しておく。

## ステップ2: フルCIチェック

以下を順番に実行する：

```bash
cargo fmt
cargo check
cargo clippy -- -D warnings
cargo test
```

いずれかのステップが失敗した場合は **即座に停止** し、エラー内容を修正して該当ステップから再実行する。
すべて成功するまで繰り返す。

## ステップ3: push

```bash
git push -u origin <現在のブランチ名>
```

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
