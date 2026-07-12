作業用 worktree を一覧表示し、残骸を掃除します。

引数なし（一覧）／`clean`（マージ済み・不要 worktree の掃除を提案）

通常の worktree 撤去は `/merge-pr` が `ExitWorktree` で同一セッション内に行うため、このスキルは
**残骸の掃除専用**です。掃除対象になるのは主に次のもの：

- セッションがクラッシュした、あるいは `ExitWorktree` を `keep` で抜けたために残った
  ハーネス管理 worktree（`.claude/worktrees/<番号>-<略称>`）。
- 旧 VSCode 運用時代に `nextfiler-wt/<番号>-<略称>` に作られ、マージ済みで残っているレガシー worktree。

**このスキルは、撤去対象の worktree に入っていないセッションから実行してください**（メインの
`nextfiler/`（main常駐）が最適）。対象 worktree に現在入っているセッションが生きている場合は、
先にそのセッションで `ExitWorktree` するか、セッションを終了してから実行する。

## 一覧（引数なし）

```bash
git worktree list
```

各 worktree について、パス・ブランチ・HEAD を提示する。あわせて各作業ブランチの状態を確認する：

- そのブランチに対応する PR の状態（`gh pr view <ブランチ名> --json number,state,title` など）
- リモートブランチが既に消えている（マージ済みで delete-branch 済み）かどうか

「マージ済み・PRクローズ済み・detached HEAD の古い worktree」を掃除候補としてユーザーに提示する。

あわせて `.claude/worktrees/` と（レガシーがあれば）`nextfiler-wt/` の実ディレクトリを列挙し、
`git worktree list` に出てこないディレクトリも掃除候補に含める。これは過去に撤去が中断して残った
**空ディレクトリの残骸**である。

## 掃除（引数 `clean`）

1. 上記の掃除候補を列挙し、ユーザーに撤去可否を確認する（**確認なしに削除しない**）。
2. 承認された各候補について、対象 worktree に入っていないセッション（メインの `nextfiler/` など）の cwd から実行する：

   ```bash
   git worktree remove <パス>
   git branch -D <ブランチ名>
   git worktree prune
   ```

   - 未コミット変更で `remove` が失敗し、内容を確認して破棄してよい場合のみ `--force` を付ける。
   - squash merge ではコミットが作り直されるため、作業ブランチは `--merged` 扱いにならず `git branch -d` は失敗する。`-D` を使う。
   - `git worktree list` に無い空ディレクトリの残骸は `rmdir <パス>` で消す。空でなければ中身を確認してからユーザーに判断を仰ぐ。
3. `remove` や `rmdir` が「ディレクトリを削除できない」で失敗した場合、その worktree に入っている
   セッションやターミナルがまだ生きている。閉じて（または `ExitWorktree` して）から再実行する
   （このスキル自身がそのディレクトリを cwd にしていないことも確認する）。
4. 撤去した worktree パス・ブランチ名の一覧を報告する。
