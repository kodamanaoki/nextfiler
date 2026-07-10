並行作業用の worktree を一覧表示し、残骸を掃除します。

引数なし（一覧）／`clean`（マージ済み・不要 worktree の掃除を提案）

worktree は `C:/home/workspace/project/nextfiler-wt/<番号>-<略称>` に作成され、
各Issueの作業ディレクトリです。`/start-issue` が作成し、**このスキルが撤去します**。

`/merge-pr` は作業 worktree のセッションから実行されるため、自分自身のディレクトリを削除できません
（Windows はプロセスの cwd になっているディレクトリを削除できず、VSCode ウィンドウがそれを掴んでいます）。
そのため `/merge-pr` はマージと main 更新までを行い、撤去はこのスキルに委譲します。

**このスキルはメインの `nextfiler/` ウィンドウ（main常駐）で実行してください。**
撤去対象の worktree を開いている VSCode ウィンドウは、実行前に閉じておく必要があります。

## 一覧（引数なし）

```bash
git worktree list
```

各 worktree について、パス・ブランチ・HEAD を提示する。あわせて各作業ブランチの状態を確認する：

- そのブランチに対応する PR の状態（`gh pr view <ブランチ名> --json number,state,title` など）
- リモートブランチが既に消えている（マージ済みで delete-branch 済み）かどうか

「マージ済み・PRクローズ済み・detached HEAD の古い worktree」を掃除候補としてユーザーに提示する。

あわせて `nextfiler-wt/` の実ディレクトリを列挙し、`git worktree list` に出てこないディレクトリも
掃除候補に含める。これは過去に撤去が中断して残った**空ディレクトリの残骸**である。

## 掃除（引数 `clean`）

1. 上記の掃除候補を列挙し、ユーザーに撤去可否を確認する（**確認なしに削除しない**）。
2. 承認された各候補について、メイン worktree（main常駐の `nextfiler/`）の cwd から実行する：

   ```bash
   git worktree remove <パス>
   git branch -D <ブランチ名>
   git worktree prune
   ```

   - 未コミット変更で `remove` が失敗し、内容を確認して破棄してよい場合のみ `--force` を付ける。
   - squash merge ではコミットが作り直されるため、作業ブランチは `--merged` 扱いにならず `git branch -d` は失敗する。`-D` を使う。
   - `git worktree list` に無い空ディレクトリの残骸は `rmdir <パス>` で消す。空でなければ中身を確認してからユーザーに判断を仰ぐ。
3. `remove` や `rmdir` が「ディレクトリを削除できない」で失敗した場合、そのディレクトリを開いている
   VSCode ウィンドウやターミナルがまだ残っている。閉じてもらってから再実行する（このスキル自身が
   そのディレクトリを cwd にしていないことも確認する）。
4. 撤去した worktree パス・ブランチ名の一覧を報告する。
