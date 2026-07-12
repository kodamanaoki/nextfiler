PRをSquash Mergeし、mainを更新し、作業 worktree をこのセッションのまま撤去します。

このスキルは作業 worktree の中（`EnterWorktree` で入ったセッション）から実行されることを想定しています。デスクトップアプリの `ExitWorktree` は、削除前にセッションの作業ディレクトリを元の場所へ戻してから worktree を消すため、**このセッション内でマージから撤去まで完結**できます（VSCode 運用時のようなディレクトリロックは起きません）。

以下の手順を実行してください：

## ステップ1: ブランチ確認

`git rev-parse --abbrev-ref HEAD` で現在のブランチを確認する。
`main` ブランチの場合は **即座に停止** し、「作業 worktree（`EnterWorktree` で入ったセッション）で実行してください」と報告する。

作業 worktree のブランチ名は `worktree-<番号>-<略称>` の形。記録しておく。

## ステップ2: PR状態確認

```bash
gh pr view --json number,title,state,mergeable,statusCheckRollup
```

- PRが存在しない場合は停止し、「このブランチにはPRがありません。/send-pr を先に実行してください」と報告する。
- PRの `state` が `MERGED` の場合は、マージをスキップしてステップ4（撤去）へ進む（作業内容は main に取り込まれているため撤去して安全）。
- PRの `state` が `CLOSED`（未マージのままクローズ）の場合は **即座に停止** する。この worktree の作業コミットはどこにもマージされておらず、ステップ4の撤去（`ExitWorktree(remove, discard_changes:true)`）はそれを失わせる（リモートブランチが既に削除されていれば復元不能）。マージし直すのか、worktree を保存（`ExitWorktree(keep)`）するのか、撤去してよいのかをユーザーに確認し、指示を仰ぐ。**確認なしに撤去しない。**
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

## ステップ3: Squash Merge

```bash
gh pr merge --squash
```

`--delete-branch` は **付けない**。作業 worktree から実行すると `gh` がローカルの `main` を
チェックアウトし直そうとし、`main` はメイン worktree（`nextfiler/`）が占有しているため
`fatal: 'main' is already used by worktree at ...` で必ず失敗する。
リモートブランチはGitHubがマージ時に自動削除する（`delete_branch_on_merge: true`）。ローカルブランチはステップ4の `ExitWorktree` が削除する。

失敗した場合は **即座に停止** し、エラー内容を報告する。

## ステップ4: worktree を撤去（同一セッションで）

`ExitWorktree` ツールを `action: "remove"`、`discard_changes: true` で呼ぶ。

- これでセッションの作業ディレクトリが**元のディレクトリ（メインの `nextfiler/`、main常駐）へ戻り**、そのうえで worktree ディレクトリとローカルブランチ `worktree-<番号>-<略称>` が削除される。
- `discard_changes: true` が必要な理由: squash merge はコミットを作り直すため、作業ブランチのコミットは `main` 上に存在せず「元ブランチに無いコミット」と判定される。既にマージ済みなので破棄して問題ない。もし想定外の未コミット変更が理由で拒否された場合は、内容を確認しユーザーに諮ってから再実行する。
- リモートブランチの削除は不要（マージ時にGitHubが自動削除）。

## ステップ5: mainを更新

`ExitWorktree` で `nextfiler/`（main）に戻っているので、mainを最新化する：

```bash
git checkout main
git pull --ff-only
```

これはファイル削除を伴わないため安全。

## ステップ6: 完了報告

以下を報告する：

- マージしたPR番号・タイトル
- 更新後の main の最新コミット
- 撤去した worktree のパス（`.claude/worktrees/<番号>-<略称>`）とブランチ名

**別ウィンドウを閉じる操作や `/worktrees clean` は不要**（このセッションで撤去まで完了している）。
