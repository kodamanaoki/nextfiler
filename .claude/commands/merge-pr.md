PRをSquash Mergeし、作業 worktree を撤去して後片付けします。

このスキルは作業 worktree の中から実行されることを想定しています。
撤去対象の worktree 内からは自分自身を削除できないため、途中でメイン worktree へ移動します。

以下の手順を実行してください：

## ステップ1: ブランチ確認

`git rev-parse --abbrev-ref HEAD` で現在のブランチを確認する。
mainブランチの場合は **即座に停止** し、「作業ブランチ（worktree）で実行してください」と報告する。

現在のブランチ名と、現在の worktree パス（`git rev-parse --show-toplevel`）を記録しておく。

## ステップ2: メイン worktree パスの取得

```bash
git worktree list --porcelain
```

最初の `worktree ...` エントリがメイン worktree（`nextfiler/`、main常駐）。そのパスを記録する。

## ステップ3: PR状態確認

```bash
gh pr view --json number,title,state,mergeable,statusCheckRollup
```

- PRが存在しない場合は停止し、「このブランチにはPRがありません。/send-pr を先に実行してください」と報告する。
- PRが既にmerged/closedの場合は、マージはスキップしてステップ5（後片付け）へ進む。
- `mergeable` が `CONFLICTING` の場合は **即座に停止** し、次を案内する：

  ```bash
  git fetch origin
  git rebase origin/main
  git push --force-with-lease
  ```

  競合が出た場合は自動で解決せず、競合ファイルをユーザーに提示して指示を仰ぐ。解決・push後に `/merge-pr` を再実行する。
- `statusCheckRollup` のCIステータスを確認し、失敗しているチェックがある場合はその一覧をユーザーに提示する。
  - CIが失敗している場合は「CIが失敗しています。続行しますか？（使用量制限による失敗の場合はスキップ可）」とユーザーに確認を求める。
  - ユーザーが続行しない場合は停止する。

## ステップ4: Squash Merge

```bash
gh pr merge --squash --delete-branch
```

失敗した場合は **即座に停止** し、エラー内容を報告する。

## ステップ5: メイン worktree へ移動して更新

ステップ2で記録したメイン worktree パスへ移動し、mainを更新する：

```bash
cd <メインworktreeパス>
git checkout main
git pull
```

以降のコマンドはメイン worktree 上（cwd がメイン）で実行する。作業 worktree の中から自分自身は削除できないため、この移動は必須。

## ステップ6: 作業 worktree の撤去

ステップ1で記録した作業 worktree パス・ブランチ名を使う：

```bash
git worktree remove <作業worktreeパス>
git branch -d <作業ブランチ名>
git worktree prune
```

- `git worktree remove` が未コミット変更で失敗する場合は、内容を確認のうえ問題なければ `--force` を付ける。
- `git branch -d` で削除できない場合（マージ済み扱いにならない場合）は `-D` を使う。

## ステップ7: 完了報告

以下を報告する：

- マージしたPR番号・タイトル
- 撤去した worktree パスと削除したブランチ名
- 現在のブランチ（main）の最新コミット
