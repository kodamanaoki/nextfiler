PRをSquash Mergeし、mainを更新し、作業 worktree をこのセッションのまま撤去します。

このスキルは作業 worktree の中（`EnterWorktree` で入ったセッション）から実行されることを想定しています。デスクトップアプリの `ExitWorktree` は、削除前にセッションの作業ディレクトリを元の場所へ戻してから worktree を消すため、**このセッション内でマージから撤去まで完結**できます（VSCode 運用時のようなディレクトリロックは起きません）。

以下の手順を実行してください：

## ステップ1: ブランチ確認

`git rev-parse --abbrev-ref HEAD` で現在のブランチを確認する。
`main` ブランチの場合は **即座に停止** し、「作業 worktree（`EnterWorktree` で入ったセッション）で実行してください」と報告する。

作業 worktree のブランチ名は `worktree-<番号>-<略称>` の形。記録しておく。

## ステップ2: PR状態確認

```bash
gh pr view --json number,title,state,mergeable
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

- **GitHub Actions（CIチェック）の成否は確認しない。** マージ可否の判断材料は上記の `state` と `mergeable`（競合の有無）のみで、`statusCheckRollup` / `gh pr checks` / `gh run view` は参照しない。GitHub 側の CI は課金/利用上限で偽の failure になることがあり、品質は `/send-pr` 時のローカルフルCIで担保済み（#1209）。CI が赤・pending のままでもマージをためらわない。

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

## ステップ5.5: Obsidian Workboard を更新（マージ済）

main を最新化したので、対象Issueの Workboard 行を✅マージ済にする。

1. マージcommitの短縮ハッシュを取得: `git log -1 --format=%h`
2. ブランチ名 `worktree-<番号>-<略称>` から issue番号を取り出す。
3. ボードフォルダー `C:\Users\kodam\OneDrive\Obsidian\開発\NextFiler\開発管理\` で、表に `| #<issue番号> |` の行を持つボードを Grep で特定する。
4. その行を次のように書き換える：
   - **状態列を ✅**
   - **備考(PR/commit)列を `PR#<番号> / <commit短縮ハッシュ>`**（既存備考に注記があれば `<注記>。PR#… / …` の形で残す）
   - ファイル冒頭の `更新:` を今日の日付にする。
   - 依存/並行/着手順・判断根拠の手書き部分は変更しない。
5. どのボードにも該当行が無い場合は、ボード更新をスキップし、完了報告でその旨を伝える。

## ステップ5.6: 親トラッキングIssueを更新（全子完了ならクローズ）

マージしたIssueが親トラッキングIssueのサブIssueである場合、親側の進捗も更新し、全子完了なら親をクローズする。

1. **子Issue自身のクローズ確認**: `gh issue view <issue番号> --json state -q .state` が `OPEN` のままなら（PR本文の `Closes #` 記載漏れ）、`gh issue close <issue番号>` でクローズする。
2. **親の検出**: オープンIssueの本文タスクリストからマージしたIssueを子として参照する親を探す：

   ```bash
   gh issue list --state open --limit 200 --json number,title,body
   ```

   本文にタスクリスト行 `- [ ] #<issue番号>` または `- [x] #<issue番号>` を含むIssueが親候補。Workboard上で当該Issue行が `├`/`└` 付きサブ行になっている場合、その直上の親行も補助情報にする。**親が見つからなければこのステップ全体をスキップ**する。
3. **親本文のチェックボックスを都度更新**: 親本文を `gh issue view <親番号> --json body -q .body` で一時ファイル（スクラッチパッド）に取得し、該当行の `- [ ] #<issue番号>` を `- [x] #<issue番号>` に書き換えて `gh issue edit <親番号> --body-file <一時ファイル>` で反映する。**タスクリストの該当行以外は一切変更しない。**
4. **全子の完了確認**: 親本文のタスクリストから全子Issue番号を抽出し、各 `gh issue view <子番号> --json state -q .state` が **すべて `CLOSED`** かを確認する（コード変更なしでクローズされた子も CLOSED なら完了扱い）。
5. **全子完了の場合 — 親をクローズ**:

   ```bash
   gh issue close <親番号> --comment "全サブIssue完了につきクローズ（<子番号: PR番号 の一覧>）"
   ```

   Workboard の親行も **状態列を✅** にし、備考へ「全子✅」とクローズ日を記録する（既存の手書き注記は残す）。ファイル冒頭の `更新:` も今日の日付にする。
6. **未完了の子が残る場合 — 親はオープンのまま**: Workboard の親行の **備考の進捗表記だけ** を現状に合わせて書き換える（例: 「P1-P3✅、残はP4」→「P1-P4✅」ではなく実際の残フェーズを反映）。状態列と手書きの依存/判断根拠は変更しない。
7. 親を複数検出した場合（多重トラッキング）は、それぞれに 3〜6 を適用する。

## ステップ6: 完了報告

以下を報告する：

- マージしたPR番号・タイトル
- 更新後の main の最新コミット
- 撤去した worktree のパス（`.claude/worktrees/<番号>-<略称>`）とブランチ名
- 更新した Workboard 名（該当行が無くスキップした場合はその旨）
- 親トラッキングIssueの扱い（クローズした / 残り子 #a, #b で継続 / 親なし）

**別ウィンドウを閉じる操作や `/worktrees clean` は不要**（このセッションで撤去まで完了している）。
