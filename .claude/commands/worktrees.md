並行作業用の worktree を一覧表示し、残骸を掃除します。

引数なし（一覧）／`clean`（マージ済み・不要 worktree の掃除を提案）

worktree は `C:/home/workspace/project/nextfiler-wt/<番号>-<略称>` に作成され、
各Issueの作業ディレクトリです。`/start-issue` が作成し、`/merge-pr` が撤去します。
このスキルは取り残された worktree を確認・掃除するための補助です。

## 一覧（引数なし）

```bash
git worktree list
```

各 worktree について、パス・ブランチ・HEAD を提示する。あわせて各作業ブランチの状態を確認する：

- そのブランチに対応する PR の状態（`gh pr view <ブランチ名> --json number,state,title` など）
- リモートブランチが既に消えている（マージ済みで delete-branch 済み）かどうか

「マージ済み・PRクローズ済み・detached HEAD の古い worktree」を掃除候補としてユーザーに提示する。

## 掃除（引数 `clean`）

1. 上記の掃除候補を列挙し、ユーザーに撤去可否を確認する（**確認なしに削除しない**）。
2. 承認された各候補について、メイン worktree（main常駐の `nextfiler/`）の cwd から実行する：

   ```bash
   git worktree remove <パス>
   git worktree prune
   ```

   - 未コミット変更で `remove` が失敗し、内容を確認して破棄してよい場合のみ `--force` を付ける。
   - ブランチがまだローカルに残っていれば、必要に応じて `git branch -d <ブランチ名>`（未マージなら `-D`）で削除する。
3. 撤去した worktree パス・ブランチ名の一覧を報告する。

注意：撤去対象の worktree の内側を cwd にしていると自分自身は削除できない。メイン worktree など対象外のディレクトリから実行する。
