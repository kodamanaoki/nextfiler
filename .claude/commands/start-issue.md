GitHubのIssueを確認し、このセッションを作業用の worktree に入れて、そのまま作業を開始します。

引数: Issue番号（例: `/start-issue 163`）

デスクトップアプリのネイティブ worktree 機能（`EnterWorktree`）を使い、**このセッションのまま** worktree に入って作業します。新しいウィンドウ・新しいセッションは不要です。worktree はハーネス管理の `.claude/worktrees/<番号>-<略称>` に作成され、独立した `target/` を持つため他セッションと並行してビルド・テストできます。

以下の手順を実行してください：

## ステップ1: Issue確認

`gh issue view <番号>` でIssue内容を取得し、タイトル・概要・ラベルをユーザーに提示する。

## ステップ2: worktree名を決定

Issue番号とタイトルから機能略称（英小文字・ハイフン区切り）を決め、worktree名を組み立てる：

- worktree名 = `<issue番号>-<機能略称>`（例: `163-progress-fix`）
- これを `EnterWorktree` の `name` に渡す。ハーネスが自動でブランチ `worktree-<issue番号>-<機能略称>`（例: `worktree-163-progress-fix`）を `origin/main` の最新から分岐し、`.claude/worktrees/<issue番号>-<機能略称>` に worktree を作成する。
  - **ブランチ名の接頭辞 `worktree-` はハーネスが自動で付ける**。`name` にはブランチ名ではなく worktree名（接頭辞なし）を渡すこと。

## ステップ3: worktree に入る

`EnterWorktree` ツールを `name: <issue番号>-<機能略称>` で呼ぶ。これでこのセッションの作業ディレクトリが worktree に切り替わり、以後の作業はすべてこの worktree 内で行われる。

- `git worktree add` や `git fetch` は不要（`EnterWorktree` が最新の `origin/main` から分岐する）。
- メインの `nextfiler/`（main常駐）や他セッションの作業には一切触れない。

## ステップ4: 報告と rename 案内

以下を報告する：

- 入った worktree のパス（`.claude/worktrees/<番号>-<略称>`）とブランチ名（`worktree-<番号>-<略称>`）
- Issueの作業内容の要約

あわせて、セッションを識別しやすくするため **`/rename` の実行を案内する**。デスクトップアプリの自動セッション名にはIssue番号が含まれず区別が付きにくいため、そのまま貼り付けられる文字列を提示する：

```
/rename #<issue番号> <機能略称>
```

（例: `/rename #163 progress-fix`。`/rename` はユーザー自身がタイプする。ツールバーのセッションタイトルをクリックしても変更できる。なお `mcp__ccd_session_mgmt__set_session_title` は現在のセッション自身は変更できないため使わない。）

ただし、セッションタイトルが既に `#<issue番号>` 付きで設定されている場合（`/next-issue` が発行したチップから起動したセッション等、起動プロンプトにその旨の記載がある場合）は、この案内をスキップする。

## ステップ5: Obsidian Workboard を更新（進行中）

作業を開始したので、対象Issueが載っている Workboard の状態を🟨進行中にする。

ボードフォルダー: `C:\Users\kodam\OneDrive\Obsidian\開発\NextFiler\開発管理\`

1. フォルダー内の各ボード `.md` の表から、`| #<issue番号> |` の行を持つボードを特定する（Grep で `#<番号>` を検索）。
2. 見つかったら、その行の **状態列を 🟨** に書き換え、ファイル冒頭の `更新: YYYY-MM-DD` を今日の日付にする。
   - **備考(PR/commit)列と、依存/並行/着手順・判断根拠の手書き部分は変更しない**（状態列と更新日のみ触る）。
3. どのボードにも該当行が無い、または複数該当する場合は、ボードは書き換えず、その旨をユーザーに報告して指示を仰ぐ（新規テーマなら `/create-issue` で登録済みのはず）。作業自体はブロックしない。

補足：

- このまま `/checkpoint` → `/send-pr` → `/merge-pr` と進める。**タスクは1セッションで完結する**（別ウィンドウは開かない）。
- `/merge-pr` がマージ後に `ExitWorktree` で worktree を撤去し、このセッションを元のディレクトリへ戻す。
- 中断で残った worktree の掃除は `/worktrees` を使う。
