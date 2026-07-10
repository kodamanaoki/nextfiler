PRをSquash Mergeし、mainを更新して、作業 worktree の撤去手順を案内します。

このスキルは作業 worktree の中から実行されることを想定しています。
**worktree の撤去そのものはこのセッションでは行いません。** Windows では、あるディレクトリが
プロセスのカレントディレクトリになっている間そのディレクトリを削除できません。作業 worktree を
開いている VSCode ウィンドウ（拡張ホストと、そこから起動された Claude Code プロセス）が
worktree ルートを cwd として掴んでいるため、シェルで `cd` しても解放されず、
`git worktree remove` はファイルを消したあとルートディレクトリの削除で必ず失敗します。

撤去はウィンドウを閉じたあと、メインの `nextfiler/` ウィンドウで `/worktrees clean` から行います。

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
- `mergeable` が `UNKNOWN` の場合は、GitHub側がマージ可否を非同期に計算中。少し待ってから
  `gh pr view --json mergeable -q .mergeable` で再取得する。数回試しても `UNKNOWN` のままなら
  判定できない旨をユーザーに報告し、続行するか確認する。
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
gh pr merge --squash
```

`--delete-branch` は **付けない**。作業 worktree から実行すると `gh` がローカルの `main` を
チェックアウトし直そうとし、`main` はメイン worktree が占有しているため
`fatal: 'main' is already used by worktree at ...` で必ず失敗する。
リモートブランチはGitHubがマージ時に自動削除する（`delete_branch_on_merge: true`）。ローカルブランチの削除はステップ6で行う。

失敗した場合は **即座に停止** し、エラー内容を報告する。

## ステップ5: メイン worktree の main を更新

ステップ2で記録したメイン worktree パスへ移動し、mainを更新する：

```bash
cd <メインworktreeパス>
git checkout main
git pull --ff-only
```

これはファイル削除を伴わないため、作業 worktree のセッションからでも安全に実行できる。

## ステップ6: 撤去はしない

**`git worktree remove` も `git branch -D` もこのセッションでは実行しない。**

- `git worktree remove` は上述のとおりルートディレクトリの削除で失敗し、空ディレクトリの残骸を残す。
- `git branch -D <作業ブランチ名>` は、そのブランチが作業 worktree にチェックアウトされたままなので
  `Cannot delete branch ... checked out at ...` で失敗する。

リモートブランチの削除は不要。このリポジトリは `delete_branch_on_merge: true` のため、マージ時にGitHubが自動削除する。

## ステップ7: 完了報告と撤去手順の案内

以下を報告する：

- マージしたPR番号・タイトル
- メイン worktree の main の最新コミット
- **残っている作業 worktree のパスとブランチ名**

そのうえで、次の 2 ステップを案内する：

1. この VSCode ウィンドウ（作業 worktree）を閉じる。
2. メインの `nextfiler/` ウィンドウで `/worktrees clean` を実行し、worktree とローカルブランチを撤去する。
