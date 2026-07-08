GitHubのIssueを確認し、並行作業用の worktree を切り出します。

引数: Issue番号（例: `/start-issue 163`）

各Issueは独立した worktree（`C:/home/workspace/project/nextfiler-wt/<番号>-<略称>`）で作業します。
メインの `nextfiler/`（main常駐）や他セッションの作業ディレクトリには一切触れません。

以下の手順を実行してください：

1. `gh issue view <番号>` でIssue内容を取得し、タイトル・概要・ラベルをユーザーに提示する
2. Issue番号とタイトルから機能略称を決定する（英小文字・ハイフン区切り）
3. 名前を決める：
   - ブランチ名 = `claude/<issue番号>-<機能略称>`（例: `claude/163-progress-fix`）
   - worktreeパス = `C:/home/workspace/project/nextfiler-wt/<issue番号>-<機能略称>`（例: `C:/home/workspace/project/nextfiler-wt/163-progress-fix`）
4. `git fetch origin` で最新のリモート参照を取得する（現在のブランチはチェックアウトし直さない）
5. worktree を作成する：

   ```bash
   git worktree add <worktreeパス> -b <ブランチ名> origin/main
   ```

   - 最新の `origin/main` から新ブランチを分岐する
   - **現在の cwd・ブランチには触れない**ので、他セッションの作業を壊さない

6. 作成した worktree パス・ブランチ名・作業内容の要約をユーザーに報告し、
   **「この worktree を新しい VSCode ウィンドウで開き、そこで新しい Claude Code セッションを起動して作業してください」** と案内する。
   あわせて、そのまま実行できる起動コマンドを提示する：

   ```bash
   code <worktreeパス>
   ```

   （1タスク=1ウィンドウ=1セッション。メインの `nextfiler/` ウィンドウは main 常駐のまま触らない）

補足：

- worktree ごとに独立した `target/` を持つため、他セッションと並行してビルド・テストできる（ロック競合なし）。
- worktree 一覧・残骸の掃除は `/worktrees` を使う。
