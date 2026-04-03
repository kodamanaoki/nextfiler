GitHubのIssueを確認して作業ブランチを作成します。

引数: Issue番号（例: `/start-issue 163`）

以下の手順を実行してください：

1. `gh issue view <番号>` でIssue内容を取得し、タイトル・概要・ラベルをユーザーに提示する
2. Issue番号とタイトルから機能略称を決定する（英小文字・ハイフン区切り）
3. ブランチ名を `claude/<issue番号>-<機能略称>` 形式で決定する（例: `claude/163-progress-fix`）
4. `git checkout main && git pull` で最新状態に更新する
5. `git checkout -b <ブランチ名>` でブランチを作成する
6. 作成したブランチ名と作業内容の要約をユーザーに報告する
