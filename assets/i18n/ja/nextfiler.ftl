menu-file = ファイル(&F)
menu-register-folder = 登録フォルダーに追加(&B)
menu-unregister-folder = 登録フォルダーから削除(&B)
menu-pin-add = ピン留めに追加(&P)
menu-pin-remove = ピン留めを解除(&P)
menu-show-registered-folders = 登録フォルダー一覧(&L)
menu-tags-submenu = タグ(&G)
menu-tags-clear = すべてのタグを外す(&C)
menu-tags-new-temporary = 新しい一時タグにまとめる(&T)
menu-tags-manage = タグの管理(&M)...
menu-tags-rules = 自動付与ルール(&R)...
menu-tags-sweep = 見つからない付与を掃除(&W)...
menu-tags-empty = タグがありません
tags-menu-truncated = ほか { $count } 件は表示していません
# トーストは読み切れる長さに保つ（#652 の当時は単一行・末尾省略で、長いと肝心の結論が省略で消えた。今は折り返す, #2772）。
toast-tags-disabled = タグ機能が無効です（設定 > 表示 > ファイルタグ）
toast-tags-recycle-bin = ごみ箱の中の項目にはタグを付けられません
toast-tags-no-target = タグを付ける対象がありません
toast-tags-save-failed = タグを保存できませんでした。変更は失われます
toast-tags-sweep-none = 掃除する付与はありません
toast-tags-sweep-done = { $count } 件の付与を掃除しました
toast-tag-temporary-created = 一時タグ「{ $name }」に { $count } 件をまとめました（終了時に破棄）
toast-folder-registered = 登録フォルダーに追加しました
toast-folder-unregistered = 登録フォルダーから削除しました
toast-pinned-added = ピン留めに追加しました
toast-pinned-removed = ピン留めを解除しました
toast-pinned-removed-count = { $count } 件のピン留めを解除しました
toast-no-registered-folders = 登録フォルダーがありません
toast-readonly-location = この場所は読み取り専用です
toast-synthetic-view-not-writable = 検索結果やタグの一覧には作成・複製できません
toast-duplicate-parent-unknown = 親フォルダーを特定できない項目があるため複製できません
toast-duplicate-invalid-count = 複製数を解釈できません: 「{$count}」（1〜{$max} の整数で指定してください）
toast-transfer-masked-into-self = マスクを適用したフォルダーは、そのフォルダー自身やその中へは転送できません
toast-transfer-excluded-into-self = 除外パターンを付けたフォルダーは、そのフォルダー自身やその中へは転送できません
toast-rename-pinned = ピン留めは改名できません
toast-rename-synced-root = 同期フォルダーはここから改名できません
toast-synced-root-not-movable = 同期フォルダーはここから移動できません
toast-rename-scattered = 別の接続先の項目は一緒に改名できません
toast-move-into-new-folder-failed = 選択項目を移動できませんでした
toast-compress-unsupported = この場所は圧縮に対応していません
toast-virtual-trash-not-created = 仮想ごみ箱はまだ使われていません。ごみ箱の無い保存先で削除すると、ここに退避されます。
toast-compress-no-parent = ルートは圧縮できません（書庫を置く親フォルダーがありません）
toast-compress-scattered = 別々のフォルダーの項目は一緒に圧縮できません
toast-compress-dest-is-source = 圧縮対象と同じ名前は指定できません
toast-compress-password-unsupported = {$format} はパスワードに対応していません。パスワードを消すか、対応する形式を選んでください
toast-extract-unsupported = この場所は展開に対応していません
toast-split-unsupported = この場所は分割に対応していません
toast-split-needs-single-file = 分割するファイルを 1 つ選んでください
toast-split-invalid-size = 分割サイズを解釈できません: {$size}
toast-join-unsupported = この場所は結合に対応していません
toast-join-needs-single-file = 結合するパートを 1 つ選んでください
toast-join-not-a-part = 連番のパート（.001 / .002 …）ではありません: {$name}
toast-attr-unsupported = この場所は属性変更に対応していません
# ブロックの解除（Zone.Identifier の削除, #1373）
toast-unblock-unsupported = この場所はブロックの解除に対応していません
toast-unblock-done = {$count} 件のブロックを解除しました
toast-properties-unsupported = この場所はプロパティの表示に対応していません
toast-timestamp-unsupported = この場所はタイムスタンプ変更に対応していません
toast-timestamp-shift-skipped = {$count} 個の項目をずらせませんでした（元の日時が分からないか、ずらした先が扱える範囲を超えます）
toast-undo-nothing = これ以上取り消す操作はありません
toast-redo-nothing = これ以上やり直す操作はありません
toast-undo-not-reversible = 直前の操作は取り消せません
toast-redo-not-reversible = この操作はやり直せません
toast-undo-links-overwritten = 上書きした { $count } 件のリンクは取り消さずに残します
toast-undo-target-missing = 対象が見つからないため、この操作を履歴から削除しました
toast-redo-target-missing = 対象が見つからないため、この操作を履歴から削除しました
toast-undo-selective-changed = 履歴が変わったため、選んだ操作を取り消しませんでした
toast-undo-selective-busy = 取り消し／やり直しの実行中のため、選んだ操作を取り消しませんでした
toast-undo-selective-done = { $count } 件の操作を取り消しました
toast-undo-selective-stopped = { $total } 件中 { $done } 件を取り消したところで止めました
# ごみ箱の操作のシェルのダイアログが開いている間に届いた 2 つ目（#3092）
toast-recycle-bin-shell-op-busy = ごみ箱の別の操作がダイアログの応答を待っているため、実行しませんでした。そのダイアログを閉じてから、もう一度試してください
toast-clipboard-cut-local-only = 切り取りはローカルファイルのみ対応しています
toast-clipboard-copy-unsupported = この項目はクリップボードにコピーできません
toast-clipboard-failed = クリップボードへの設定に失敗しました
toast-virtual-entries-failed = 対象の一覧を取得できませんでした
# 他のアプリへのドラッグやクリップボードコピーで、相手が書き込むフォルダーで名前を使えないために渡さなかった項目（#3235）。$name は渡した項目内での位置つきの先頭の項目（"folder\..\x.bat" など）。
toast-virtual-entries-omitted = { $count ->
    [1] 「{$name}」は名前を宛先のフォルダーで使えないため渡しませんでした
   *[other] 「{$name}」など {$count} 項目は名前を宛先のフォルダーで使えないため渡しませんでした
}
# 一括フォルダー作成（#1365）
toast-create-dirs-done = {$created} 個のフォルダーを作成しました
toast-create-dirs-done-skipped = {$created} 個のフォルダーを作成しました（{$skipped} 件はスキップ）
toast-create-dirs-partial = {$created} 個作成・{$skipped} 件スキップ・{$failed} 件失敗: {$first}（{$reason}）
toast-create-dirs-invalid = フォルダー名に使えない指定があります: {$item}
toast-create-dirs-empty = 作成するフォルダー名がありません
toast-create-dirs-move-needs-single = 選択項目の移動は、フォルダーを 1 つだけ作るときに使えます
toast-path-copied = クリップボードにコピーしました ({$count} 件)
toast-path-copied-short-fallback = クリップボードにコピーしました ({$count} 件)。{$fallback} 件は 8.3 形式を取得できず元のパスのままです
toast-dir-tree-copied = フォルダー構造をコピーしました ({$count} 件)
toast-dir-tree-copied-partial = フォルダー構造をコピーしました ({$count} 件)。{$unreadable} か所は読み取れず含まれていません
toast-dir-tree-empty = コピーするフォルダーがありません
toast-clipboard-paste-failed = この場所には貼り付けできません
toast-clipboard-paste-fetch-failed = 貼り付けるデータを取得できませんでした
toast-paste-into-folder-unavailable = 貼り付け先にするフォルダーを一覧で 1 つ選んでください
toast-shortcut-local-only = ショートカットはローカルフォルダーでのみ作成できます
toast-link-local-only = リンクはローカルのフォルダー間でのみ作成できます
toast-new-local-only = テンプレートからの新規作成はローカルフォルダーでのみ行えます
toast-smart-paste-local-only = テキストや画像からのファイル作成はローカルフォルダーでのみ行えます
toast-smart-paste-unsupported-image = この形式の画像は貼り付けられません
toast-bulk-create-local-only = 一括作成はローカルフォルダーでのみ行えます
toast-bulk-create-done = {$created} 個のファイルを作成
toast-bulk-create-partial = {$created} 個作成・{$failed} 件失敗: {$first}（{$reason}）
bulk-create-title = ファイル一括作成
bulk-create-kind-label = 種類:
bulk-create-kind-empty = 空のファイル
# 新しい空ファイルに付ける名前（新規ファイルと一括作成で共通）。ファイル名になるので使えない文字（\ / : * ? " < > |）や末尾の空白・ピリオドは不可。
new-file-default-name = 新しいファイル
bulk-create-prefix-label = 前置き:
bulk-create-suffix-label = 後置き:
bulk-create-start-label = 開始値:
bulk-create-width-label = 桁数:
bulk-create-count-label = 作成数:
bulk-create-ext-label = 拡張子:
bulk-create-col-name = 名前
bulk-create-col-status = 状態
bulk-create-status-create = 作成
bulk-create-status-exists = 既存と衝突
bulk-create-status-invalid = 使えない名前
bulk-create-summary-ok = {$count} 個のファイルを作成します
bulk-create-summary-blocked = 作成できません（既存と衝突 {$exists} 件・使えない名前 {$invalid} 件）
bulk-create-error-start = 開始値を数で入力してください
bulk-create-error-start-too-large = 開始値が大きすぎます（番号が上限を超えます）
bulk-create-error-width = 桁数は 0〜{$max} で入力してください
bulk-create-error-count = 作成数は 1〜{$max} で入力してください
toast-terminal-local-only = ターミナルはローカルフォルダーでのみ開けます
toast-explorer-local-only = エクスプローラーはローカルフォルダーでのみ開けます
toast-eject-done = { $drive } を安全に取り外せます
toast-eject-in-use = { $drive } は使用中のため取り外せません
toast-eject-in-use-by = { $drive } は使用中のため取り外せません（{ $name }）
toast-eject-not-removable = { $drive } は取り外しできるドライブではありません
toast-eject-rejected = Windows が { $drive } の取り外しを拒否しました
toast-eject-failed = { $drive } を取り外せませんでした
toast-eject-busy = { $drive } は取り外し処理中です
toast-eject-no-drive = 現在の場所はローカルドライブではありません
toast-mount-done = { $path } を { $drive } としてマウントしました
toast-mount-in-use = { $drive } は既に使われています
toast-mount-failed = { $drive } としてマウントできませんでした
toast-mount-not-local = ローカルのフォルダーだけをドライブとしてマウントできます
toast-unmount-done = { $drive } のマウントを解除しました
toast-unmount-not-mounted = { $drive } はマウントされていません
toast-unmount-not-subst = { $drive } はフォルダーのマウントで作られたものではないため、ここでは解除できません
toast-unmount-failed = { $drive } のマウントを解除できませんでした
toast-unmount-no-drive = 現在の場所はドライブ文字の上にありません
toast-map-network-drive-done = { $drive } を { $path } に接続しました
toast-map-network-drive-done-letter = { $drive } にネットワークドライブを割り当てました
toast-map-network-drive-failed = ネットワークドライブを割り当てられませんでした: { $reason }
toast-disconnect-network-drive-done = { $drive } ({ $path }) を切断しました
toast-disconnect-network-drive-not-connected = ネットワークドライブは既に切断されています
toast-disconnect-network-drive-in-use = ネットワークドライブが使用中のため切断できません
toast-disconnect-network-drive-busy = { $drive } は切断中です
toast-disconnect-network-drive-changed = { $drive } の接続先が変わったため切断しませんでした
toast-disconnect-network-drive-failed = { $drive } を切断できませんでした（エラー { $code }）
toast-disconnect-not-network = { $drive } はネットワークドライブではありません
toast-disconnect-no-drive = 現在の場所はドライブ文字の上にありません
confirm-force-disconnect-title = ネットワークドライブの切断
confirm-force-disconnect-body = { $drive } ({ $path }) には開いているファイルがあります。強制的に切断すると、保存されていない変更が失われることがあります。切断しますか？
mount-letter-menu-empty = 空いているドライブ文字がありません
toast-viewer-not-configured = ビューアーアプリが登録されていません
toast-viewer-file-only = ビューアーで開けるのはファイルだけです
toast-viewer-local-only = ビューアーで開けるのはローカルファイルだけです
toast-viewer-no-rule-matched = このファイルに一致するビューアーが登録されていません
toast-viewer-command-too-long = コマンドラインが長すぎてビューアーを起動できません
toast-open-rule-command-too-long = コマンドラインが長すぎて開くアプリを起動できません
toast-edit-file-only = 編集で開けるのはファイルだけです
toast-edit-local-only = 編集で開けるのはローカルファイルだけです
toast-edit-too-long = 多すぎて一度に開けません。選択を減らしてください
toast-edit-remote-multiple = リモートのファイルは 1 件ずつ編集してください
toast-edit-not-writable = 書き戻せないファイルは編集できません
toast-remote-edit-started = 「{ $name }」を編集中です。保存すると書き戻すかを確認します
toast-remote-open-read-only = 「{ $name }」を読み取り専用のコピーで開きました。編集して書き戻すには編集（E）を使ってください。
toast-remote-open-read-only-no-write-back = 「{ $name }」を読み取り専用のコピーで開きました。この場所へは変更を書き戻せません。
toast-remote-edit-kept = 書き戻していない編集を残しました: { $path }
toast-diff-not-configured = 設定の「差分ツール」で登録してください
toast-diff-too-many = 比較するマークは 2 件までです
toast-diff-other-too-many = 反対側のペインのマークは 1 件までです
toast-diff-needs-two = 比較する 2 件を選んでください
toast-diff-kind-mismatch = ファイルとフォルダーは比較できません
toast-diff-remote-folder = フォルダーの比較はローカル同士だけです
toast-diff-too-long = コマンドラインが長すぎて起動できません
toast-diff-not-fetchable = この場所の項目は差分ツールへ渡せません
toast-user-command-not-configured = 外部コマンドが登録されていません
toast-user-command-none-for-target = 選択中の項目に一致する外部コマンドがありません
toast-user-command-local-only = 外部コマンドに渡せるのはローカル項目だけです
toast-user-command-missing-value = { $macro_name } に渡せる対象がありません
toast-user-command-failed = 外部コマンドを起動できませんでした
toast-user-command-multi-valued-workdir = 作業ディレクトリの { $macro_name } が複数の項目を指しています
toast-user-command-unknown-alias = 割り当て先のユーザーコマンドが見つかりません
# 内蔵コマンドの列（#1536）。トーストは折り返す（最大 8 行）が、読み切れる長さに短く
toast-command-sequence-stopped = 手順の実行を止めました
toast-command-sequence-failed = { $step } が失敗したため中止しました
toast-command-sequence-cancelled = { $step } が取り消されたため中止しました
toast-command-sequence-after-dialog = { $step } のダイアログの後で止めました
toast-command-sequence-disabled = { $step } は今は実行できません
user-commands-truncated = ほか { $count } 件は表示していません
user-command-input-title = { $name } への入力
open-with-truncated = ほか { $count } 件は表示していません
# パターンマークのプリセット（#1487）
mark-preset-truncated = ほか { $count } 件は表示していません
# 即時フィルターのプリセット（#1356）。行ラベル。日付は選んだ時点の絶対日付として足される。
# attr:hidden は置かない（既定の隠しファイル非表示では列挙時点で落ちていて常に 0 件になる）。
filter-preset-today = 今日更新されたもの
filter-preset-this-week = 今週更新されたもの（月曜から）
filter-preset-this-month = 今月更新されたもの
filter-preset-min-1mb = 1 MB 以上
filter-preset-min-10mb = 10 MB 以上
filter-preset-min-100mb = 100 MB 以上
# 保存したフィルター（#1451）
saved-filter-menu-empty = 保存したフィルターはありません（設定の「フィルター › プリセット」で登録）
# タブの装飾（#1437）
tab-rename-title = タブ名（空欄でフォルダー名に戻す）
# タブセット（#1396）
tab-set-menu-empty = 保存されたタブセットはありません
tab-set-save-title = タブセットを保存
tab-set-overwrite-confirm = 「{ $name }」を上書きしますか？
tab-set-delete-confirm = タブセット「{ $name }」を削除しますか？
toast-tab-set-saved = タブセット「{ $name }」を保存しました
toast-tab-set-saved-excluded = { $count } 個のタブを除外して「{ $name }」を保存しました
toast-tab-set-nothing-to-save = 保存できるタブがありません（クラウドや検索結果のタブは保存されません）
toast-tab-set-deleted = タブセット「{ $name }」を削除しました
toast-tab-set-save-failed = タブセットを保存できませんでした
toast-tab-set-limit = タブセットは { $count } 個まで保存できます。不要なものを削除するか、既存の名前で上書きしてください
toast-preview-encoding-unavailable = 文字コードを指定できるのはテキストを表示しているときだけです
toast-preview-load-full-unavailable = 続きを読み込めるのは、プレビューにテキストを途中まで表示しているときだけです
toast-preview-load-full-limit = このファイルは大きすぎるため、これ以上はプレビューに表示できません
toast-preview-load-excluded-unavailable = 読み込めるのは、除外パターンで自動読み込みを止めたファイルを表示しているときだけです
toast-preview-window-open-failed = プレビューを別窓で開けませんでした
toast-preview-image-unavailable = 回転・反転・倍率の変更ができるのは画像を表示しているときだけです
toast-preview-copy-image-failed = 画像をクリップボードにコピーできませんでした
toast-preview-image-copied = 画像をコピーしました
toast-preview-copy-text-unavailable = コピーできるのはプレビューにテキストを表示しているときだけです
toast-preview-copy-text-no-selection = 範囲が選ばれていません。ドラッグで選ぶか、Alt を押しながらドラッグしてブロックを選んでください
toast-preview-copy-text-failed = テキストをクリップボードにコピーできませんでした
toast-preview-advance-no-more = このフォルダーにはこれ以上のファイルがありません
toast-preview-advance-unavailable = 先にプレビューを表示してください
toast-preview-slideshow-started = スライドショーを開始しました（{ $seconds } 秒間隔）
toast-preview-slideshow-stopped = スライドショーを停止しました
toast-preview-slideshow-ended = スライドショーを終了しました
toast-archive-encoding-no-target = 書庫を 1 つ選ぶか、書庫の中で実行してください
toast-archive-encoding-unsupported = この形式はファイル名の文字コードを書庫の中に持っています
toast-archive-encoding-applied = 書庫の文字コードを { $encoding } にしました
toast-archive-password-no-target = 書庫を 1 つ選ぶか、書庫の中で実行してください
toast-archive-password-unsupported = この形式はパスワードに対応していません
toast-archive-password-not-keyable = 名前が特殊な書庫には鍵を預けられません
toast-archive-password-stored = 「{ $name }」のパスワードを預かりました（このセッションの間）
toast-pane-sync-needs-dual = ペインの同期には 2 ペイン表示が必要です
toast-nav-sync-on = ナビゲーション同期をオンにしました
toast-nav-sync-off = ナビゲーション同期をオフにしました
toast-nav-sync-needs-dual = ナビゲーション同期には 2 ペイン表示が必要です
toast-nav-sync-unreachable = 対応する場所が無く、反対側は追従しませんでした
toast-nav-sync-missing = 対応するフォルダーが無く、反対側は追従しませんでした
toast-nav-sync-locked = 反対側のタブがロック中のため、追従しませんでした
toast-device-wait = {$name} の読み込みを待っています。端末がロックされていると読み込めません。ロックを解除してください
toast-tree-lock-on = ツリーをロックしました（Enter で開きます）
toast-tree-lock-off = ツリーのロックを解除しました
toast-pane-swap-needs-dual = ペインの交換には 2 ペイン表示が必要です
toast-pane-focus-needs-dual = ペインの切替には 2 ペイン表示が必要です
toast-compare-needs-dual = フォルダー比較には 2 ペイン表示が必要です
toast-compare-synthetic-view = 実フォルダーでない一覧は比較できません
toast-compare-marked = 条件に該当する {$count} 件をマークしました
toast-compare-unreadable = {$count} 件は読み取れず内容を比較できませんでした
toast-compare-view-changed = 比較中に表示が変わったためマークしませんでした
toast-compare-cancelled = 内容比較を中止したためマークしませんでした
menu-file-new-window = 新しいウィンドウ(&N)
menu-file-exit = 終了(&X)
menu-file-open = 開く(&O)
menu-open-in-new-tab = 新しいタブで開く(&N)
menu-open-in-other-pane = もう一方のペインで開く(&H)
menu-tab-new = 新しいタブ(&T)
menu-tab-duplicate = タブを複製(&D)
menu-tab-move-to-other-pane = タブを反対のペインへ移動(&M)
menu-tab-copy-to-other-pane = タブを反対のペインへ複製(&Y)
menu-tab-toggle-lock = タブをロック(&K)
menu-tab-rename = タブ名を変更…(&N)
menu-tab-color = タブの色(&V)
menu-tab-color-none = なし(&N)
menu-tab-close = タブを閉じる(&C)
menu-tab-close-others = 他のタブを閉じる(&O)
menu-tab-close-left = 左のタブをすべて閉じる(&L)
menu-tab-close-right = 右のタブをすべて閉じる(&R)
menu-tab-reopen-closed = 閉じたタブを開き直す(&U)
menu-tab-set-save = タブセットを保存…(&S)
menu-tab-set-open = タブセットを開く…(&P)
menu-file-properties = 属性の変更(&A)
menu-create-shortcut = ショートカットの作成(&S)
menu-create-link = リンクの作成(&L)
menu-bulk-create = ファイル一括作成(&B)...
menu-shell-more = その他(&W)
menu-dir = ディレクトリ(&D)
menu-dir-new = 新規作成(&N)
menu-dir-new-with-selection = 選択項目を新しいフォルダーへ(&M)
menu-new-submenu = 新規作成(&N)
menu-new-folder-item = フォルダー(&F)
menu-new-file-item = 空のファイル(&E)
menu-edit = 編集(&E)
menu-edit-copy = コピー(&C)
menu-edit-move = 移動(&M)
menu-edit-delete = 削除(&D)
menu-edit-delete-permanent = 完全に削除(&E)
menu-edit-rename = 名前変更(&R)
menu-batch-rename = 一括リネーム(&A)...
menu-clipboard-copy = クリップボードにコピー(&K)
menu-clipboard-cut = クリップボードに切り取り(&T)
menu-copy-path-submenu = パスのコピー(&P)
# メニューバーのサブメニュー見出し（#3016）。以後アクセスキーは自分のメニュー・サブメニューの中で
# 一意なら足りる。このカタログで「表示メニュー／ツールメニューで空いている」と書いた注記は、
# 項目がサブメニューへ移る前、そのキーを選んだ時点の状態を記録したもの。
menu-mark-submenu = 選択とマーク(&S)
menu-recycle-bin-submenu = ごみ箱(&N)
menu-layout-submenu = レイアウト(&L)
menu-preview-submenu = プレビューと詳細(&P)
menu-icon-size-submenu = アイコンサイズ(&Z)
menu-filter-submenu = フィルター(&F)
menu-archive-submenu = 書庫(&C)
menu-analysis-submenu = フォルダーの分析(&F)
menu-verify-submenu = 検証(&V)
menu-modify-files-submenu = ファイルの加工(&M)
menu-drives-submenu = ドライブ(&D)
menu-copy-path = フルパスのコピー(&P)
menu-copy-name = 名前のコピー(&N)
menu-copy-parent-path = フォルダーパスのコピー(&F)
menu-copy-path-quoted = 引用符付きフルパスのコピー(&Q)
menu-copy-path-forward-slash = スラッシュ形式のコピー(&S)
menu-copy-path-double-backslash = 二重バックスラッシュ形式のコピー(&B)
menu-copy-path-extended = 長いパス形式のコピー(&L)
menu-copy-path-short = 8.3 形式のコピー(&8)
menu-copy-dir-tree = フォルダー構造（相対パス）(&D)
menu-clipboard-paste = クリップボードから貼り付け(&V)
menu-paste-into-folder = 選択フォルダーへ貼り付け(&J)
menu-clipboard-paste-history = クリップボード履歴から貼り付け(&9)...
menu-lift-contents = フォルダーの中身を引き上げ(&L)
menu-edit-restore = 元に戻す(&U)
menu-edit-restore-all = すべて元に戻す(&L)
menu-edit-empty-recycle-bin = ごみ箱を空にする(&S)
menu-go-recycle-bin = ごみ箱を開く(&T)
menu-go-virtual-trash = 仮想ごみ箱を開く(&V)...
menu-edit-undo = 取り消し(&Z)
menu-edit-redo = やり直し(&Y)
menu-edit-undo-history = 取り消し履歴(&8)...
menu-edit-select-all = すべて選択(&A)
menu-mark-pattern = パターンでマーク(&G)...
menu-mark-pattern-preset = プリセットでマーク(&Q)...
menu-mark-pattern-toggle = 直前パターンのマークを切り替え(&O)
menu-mark-invert = マークを反転(&I)
menu-mark-restore = マークを復元(&X)
menu-mark-to-end = カーソル以降をマーク(&1)
menu-mark-to-start = カーソル以前をマーク(&2)
menu-mark-range-from-last = 直前のマーク位置から範囲マーク(&3)
menu-mark-same-extension = 同じ拡張子をマーク(&4)
menu-mark-same-basename = 同じベース名をマーク(&5)
menu-mark-copy-to-other = マークを逆ペインへ写す(&6)
menu-mark-copy-from-other = 逆ペインのマークを写す(&7)
menu-compare-mark = フォルダー比較でマーク(&W)...
menu-folder-sync = フォルダーの同期(&H)...
menu-view = 表示(&V)
menu-view-refresh = 最新の情報に更新(&R)
# 止めている間だけチェックが付く。保存しないので、次の起動では自動更新が効いた状態に戻る（#1375）。
menu-view-auto-update = 自動更新を一時停止(&A)
menu-view-nav-sync = ナビゲーション同期(&2)
# ペイン分割（#1496）。2 つで 1 組の排他ラジオで、今の枚数の側にだけチェックが付く。
# 綴りは設定ダイアログ（`settings-display-dual-pane`）とパレット（`cmd-view-*-pane`）に揃える
# ——同じコマンドが画面ごとに違う名前で出ると、探している項目だと分からない。
menu-view-single-pane = シングルペイン表示(&I)
menu-view-dual-pane = デュアルペイン表示(&E)
menu-view-tree = フォルダーツリー(&T)
# ツリーの余白（背景）右クリックメニューの項目（#1752）。メニューバーには載せない。
menu-tree-reveal-current = 現在のフォルダーまで展開(&E)
menu-tree-collapse-all = すべて折りたたむ(&C)
menu-tree-collapse-others = 現在のフォルダー以外を折りたたむ(&O)
menu-tree-filter = ツリーを絞り込む(&F)
menu-tree-lock = ツリーをロック(&5)
# アクセスキーは表示メニュー内で重複させない（#1666）。T / S / B は既に使われているので
# 「toolbar」「status Bar」から残っている文字を採る（#1505）。
menu-view-toolbar = ツールバー(&O)
menu-view-status-bar = ステータスバー(&B)
# 表示メニューの英字は使い切っているので、空いていた数字の 6 を使う（#1431）。
menu-view-folder-bar = フォルダーバー(&6)
menu-view-grid = グリッド表示(&G)
menu-view-icon-size-medium = 中アイコン(&M)
menu-view-icon-size-large = 大アイコン(&L)
menu-view-icon-size-extra-large = 特大アイコン(&X)
menu-view-sort-menu = 並べ替え(&V)...
menu-view-group-menu = グループ化(&U)...
menu-view-show-hidden = 隠しファイルを表示(&H)
# サブフォルダー平坦化トグル（#1424）。現在フォルダー配下の全項目を 1 枚に合流させて表示する。
menu-view-flatten-subfolders = サブフォルダーを含める(&J)
# 解除している間だけチェックが付く。保存しないので、次の起動ではパターンが効いた状態に戻る（#1457）。
menu-view-suspend-global-hide = 常時非表示パターンを一時解除(&N)
# 即時フィルターの組み込みプリセット（#1356）。選ぶとトークンが絞り込みの入力欄へ足される。
menu-filter-preset = プリセットで絞り込み(&Q)...
# 即時フィルターの照合語を保持へ移す／解除する（#1347）。保持中はフォルダーを移っても同じ
# 照合語が再構築のたびに再適用される。
menu-toggle-held-filter = フィルターを保持(&K)
# 保持フィルターの照合語を、フォルダーを選んだコピー/移動とフォルダーサイズの配下計算にも
# 効かせるかを切り替える（#2229）。既定オフ。アクセラレーターは表示メニュー内で唯一
# 未使用の &F（&O は menu-view-toolbar が既に使用）。
menu-toggle-held-filter-scope = 保持フィルターを操作にも適用(&F)
# 列ヘッダー右クリックの列幅オートフィット（#1499）
menu-view-col-autofit = この列の幅を内容に合わせる(&F)
menu-view-col-autofit-all = すべての列の幅を内容に合わせる(&A)
menu-view-preview = プレビュー(&P)
menu-view-info-pane = 詳細ペイン(&1)
menu-view-preview-window = プレビューを別窓で表示(&3)
menu-view-preview-window-topmost = プレビューの別窓を常に最前面に表示(&4)
menu-preview-encoding = 文字コードを指定して再表示(&C)…
menu-preview-load-full = 本文をすべて読み込む(&W)
menu-preview-load-excluded = このファイルを読み込む(&L)
menu-preview-rotate-left = 左へ 90 度回転(&L)
menu-preview-rotate-right = 右へ 90 度回転(&R)
menu-preview-flip-horizontal = 左右反転(&H)
menu-preview-flip-vertical = 上下反転(&V)
menu-preview-zoom-actual = 等倍で表示(&A)
menu-preview-zoom-fit = 全体を表示(&F)
menu-preview-copy-image = 画像をコピー(&C)
menu-preview-copy-text = 選択範囲をコピー(&Y)
menu-preview-prev = 前のファイル(&P)
menu-preview-next = 次のファイル(&N)
menu-preview-slideshow = スライドショー(&S)
menu-archive-encoding = 書庫の文字コードを指定(&Z)…
menu-archive-password = 書庫のパスワードを入力(&Y)…
menu-view-refresh-context = 最新の情報に更新(&E)
menu-tools = ツール(&T)
menu-find-empty-folders = 空フォルダーを検索(&E)
menu-folder-size = フォルダーサイズを計算(&Z)
# ディスク使用量（#1481）。ツールメニューで空いている O を使う（U はユーザーコマンド）。
menu-folder-size-on-disk = ディスク使用量を計算(&O)
# ファイルタイプサマリー（#1467）。ツールメニューで空いているニーモニックは Y。
menu-file-type-summary = ファイルタイプサマリー(&Y)...
menu-export-list = ファイル一覧をエクスポート(&L)...
menu-file-verify = ファイルの検証(&V)...
# チェックサムファイル（#1391）。ツールメニューで空いているニーモニックは H と F。
menu-create-checksum = チェックサムファイルの作成(&H)...
menu-verify-checksum = チェックサムファイルで検証(&F)...
menu-convert-text = 文字コード・改行コードの変換(&P)...
menu-rotate-image-left = 画像ファイルを左へ回転(&5)
menu-rotate-image-right = 画像ファイルを右へ回転(&6)
# 似た名前のフォルダーへの仕分け（#1368）。ツールメニューで空いているニーモニックは Q。
menu-sort-similar = 似た名前のフォルダーへ仕分け(&1)...
menu-compare-files = 差分ツールで比較(&C)
menu-find-duplicates = 重複ファイルを検索(&D)...
menu-open-terminal = ターミナルをここで開く(&T)
menu-open-terminal-admin = 管理者としてターミナルを開く(&A)
menu-open-in-explorer = エクスプローラーで開く(&X)
# 安全な取り外し（#1495）。ツールメニューで空いているニーモニックは R。
menu-eject-drive = ドライブの安全な取り外し(&R)
menu-mount-as-drive = ドライブ文字としてマウント(&M)...
menu-mount-as-drive-submenu = ドライブ文字としてマウント(&Y)
menu-unmount-drive = マウント解除(&W)
# ネットワークドライブ（#1378）。ツールメニューで K と G は空き。
menu-map-network-drive = ネットワークドライブの割り当て(&K)...
menu-disconnect-network-drive = ネットワークドライブの切断(&G)
menu-file-extract = 展開(&U)...
menu-file-split = ファイルの分割(&S)...
menu-file-join = ファイルの結合(&J)...
menu-file-unblock = ブロックの解除(&I)
menu-user-commands = ユーザーコマンド(&U)...
# 通知履歴の一覧（#1411）。ツールメニューで空いているニーモニックは N。
menu-notifications = 通知履歴(&N)...
# ジョブ一覧（#2019）。ツールメニューで空いているニーモニックは B。
menu-job-list = ジョブ一覧(&B)...
menu-operation-log = 操作ログ(&Q)...
menu-settings = 設定(&S)
menu-settings-open = 設定を開く(&O)...
menu-settings-export = 設定を書き出す(&E)...
menu-settings-import = 設定を読み込む(&I)...
menu-help = ヘルプ(&H)
menu-help-shortcuts = キーボードショートカット一覧(&K)
menu-help-about = バージョン情報(&A)

status-processing = 処理中... ({$count})
status-key-prefix-pending = { $keys } — 次のキーを待っています（Esc で取消）
status-preparing = 準備中...
status-items = {$count} 項目
# 自動更新の一時停止中だけ出す（#1375）。一覧が古いまま止まっていることの唯一の常設表示。
status-auto-update-paused = 自動更新 停止中
status-nav-sync = 同期中
status-tree-locked = ツリー ロック中
status-items-filtered = {$visible} / {$total} 項目
# 即時フィルターを保持中だけ出す（#1347）。フォルダーを移っても同じ照合語が効いていることを示す。
status-held-filter = 保持: {$query}
# 保持フィルターが操作にも効いている設定（#2229）のときだけ出す（`status-held-filter` の代わり）。
status-held-filter-scoped = 保持: {$query}（操作にも適用）
status-selection = {$count} 個選択 ({$size})
status-selection-simple = {$count} 個選択
# フォルダーサイズ計算（#39）。「選択の合計」ではなく「直前に計算した結果」なので、選択が
# 動いても消えない。-partial は読めなかった枝や辿らなかったリンクがあったときの但し書き。
status-folder-size = フォルダーサイズ {$size}
status-folder-size-partial = フォルダーサイズ {$size}（一部読み取れず）
status-folder-size-computing = フォルダーサイズ 計算中... {$size}
# 保持フィルター（#1347）のマスク付きで測ったとき（#2229）。配下は照合語に一致したファイルだけの合計。
status-folder-size-masked = フォルダーサイズ {$size}（マスク {$mask}）
status-folder-size-masked-partial = フォルダーサイズ {$size}（マスク {$mask}・一部読み取れず）
status-folder-size-masked-computing = フォルダーサイズ 計算中... {$size}（マスク {$mask}）
# ディスク使用量の計算（#1481）。上の各文言の {$size} を、論理サイズと占有サイズの組へ差し替える。
# ハードリンクの重複を除いたときは dedup 版を使う。
folder-size-with-allocated = {$size}（ディスク上 {$allocated}）
folder-size-with-allocated-dedup = {$size}（ディスク上 {$allocated}・ハードリンク重複 {$links} 件を除く）
# ステータスバーとドライブバー（ドロップダウン項目 / ツールチップ）で共有（#680, #881）。
status-disk = 空き {$free} / 全体 {$total}
# ドライブバーのツールチップ（#881）。$capacity は整形済みの status-disk 文字列。
drive-bar-tooltip = {$drive}  —  {$capacity}
# ローカルドライブのツールチップ（#3378）。$fs はファイルシステム名（NTFS・exFAT など）。
drive-bar-tooltip-fs = {$drive}  —  {$fs}  —  {$capacity}
omnibar-filter-placeholder = フィルター (例: *.jpg size:>1MB m/…/)
omnibar-tree-filter-placeholder = ツリーを絞り込み (例: proj *.d m/…/)
omnibar-command-placeholder = コマンド
omnibar-search-placeholder = 検索
omnibar-mark-placeholder = マークするパターン (*.txt、-D、m/…/、size:>1MB なども可)
# タブ一覧ポップアップ（#1392）: 2 ペイン時の行の接頭辞と、閉じたタブの記録の接頭辞。
omnibar-tabs-placeholder = タブ
omnibar-tabs-pane-left = 左
omnibar-tabs-pane-right = 右
omnibar-tabs-closed = 閉じたタブ
# 場所へ移動（#1425）: プレースホルダーと、行の出どころを示す接頭辞。
omnibar-go-placeholder = 場所へ移動（登録フォルダー・ピン・ドライブ・定番フォルダー・履歴）
omnibar-go-group-registered = 登録
omnibar-go-group-pinned = ピン
omnibar-go-group-drive = ドライブ
omnibar-go-group-builtin = 定番
omnibar-go-group-history = 履歴
# パス編集のスキーム入力補助（#1493）: ドロップダウンの行に `sftp://  —  説明` の形で出す説明。
address-scheme-sftp = SSH ファイル転送
address-scheme-ftp = FTP（平文）
address-scheme-ftps = FTP over TLS
address-scheme-webdav = WebDAV（平文 HTTP）
address-scheme-davs = WebDAV（HTTPS）
address-scheme-s3 = Amazon S3 / S3 互換（HTTPS）
address-scheme-s3http = S3 互換（平文 HTTP）
address-scheme-seafile = Seafile（HTTPS）
address-scheme-seafilehttp = Seafile（平文 HTTP）
address-scheme-mega = MEGA
# パターンマークの書式エラー（#1487）
toast-mark-pattern-missing = マークするパターンが指定されていません
toast-mark-preset-none = プリセットが登録されていません
toast-mark-restore-none = 復元できるマークがありません
toast-mark-range-no-anchor = 範囲の起点のマークが見つかりません
# 同種マーク（#1459 M2）。カーソル行が無い・`..` のとき
toast-mark-similar-no-cursor = カーソル行がありません
# インクリメンタルサーチの検索専用操作（#2293）: 全マーク・マークサーチトグルの断り。
toast-isearch-mark-none = 一致する項目がありません
toast-isearch-no-marks = マークした項目がありません
# 二段ストロークの 2 打目が未定義（#1351）
toast-key-sequence-undefined = { $keys } には何も割り当てられていません
# 逆ペインへのマーク転写（#1459 M3）
toast-mark-copy-needs-dual = マークの転写には 2 ペイン表示が必要です
toast-mark-copy-synthetic-view = 実フォルダーでない一覧は写せません
toast-mark-copy-none = 写すマークがありません
toast-mark-copy-marked = 転写先で { $count } 件をマークしました
# パターンマークの条件トークン（#1459）。黙って条件なしへ倒すと全件へマークが走るため断る。
toast-mark-pattern-unreadable-token = 値を読めない条件があります: { $tokens }
toast-mark-pattern-unsupported-token = マークの条件には使えません: { $tokens }
toast-mark-pattern-awaiting-metadata = メタデータ取得後にマークします…
# 名前のパターン（m/…/）の書式エラー（#1444）。読み方が 1 つなので、マークの確定（G）と
# 検索の確定（S）が同じ打ち間違いに同じことを言う。
toast-name-pattern-unterminated-regex = 正規表現を m/…/ で閉じてください
toast-name-pattern-empty-regex = 正規表現が空です
toast-name-pattern-invalid-regex = 正規表現の誤り: {$reason}
# パンくずのシェブロンから開くフライアウト（#825）。無効項目として並べる 2 つで、
# 「開いたのに何も無い」「上限で切った」を黙らせないためにある。
breadcrumb-flyout-empty = サブフォルダーはありません
breadcrumb-flyout-truncated = 他 {$count} 件は表示していません
cascade-dest-here = このフォルダーへ
cascade-dest-loading = 読み込み中…
cascade-dest-error = サブフォルダーを読み込めませんでした
nav-history-truncated = 他 {$count} 件は表示していません
clipboard-history-items = { $others ->
    [0] {$name}
   *[other] {$name} ほか {$others} 件
}
clipboard-history-kind-copy = コピー
clipboard-history-kind-cut = 切り取り
clipboard-history-row = {$time}  {$items}（{$kind}）
clipboard-history-empty = クリップボード履歴はありません
search-result-name = 検索: {$term}
flatten-result-name = サブフォルダーを含む: {$name}
# タグ集約ビュー（tag://{id}, #1318）のタブ名／パンくず表示。
tag-view-name = タグ: {$name}
# 一時タグ（#1769）の自動採番名。n はセッション内カウンター。
tag-temporary-default-name = 作業セット { $n }
# 一時タグを場所・選択肢として出すときの表示名（ツリー・タブ・パンくず, #1769）。
tag-temporary-label = { $name }（一時）
error-transfer-into-view = 検索結果やタグの一覧へはコピー/移動できません
error-dest-root-relative-no-drive = \ で始まる宛先は、このダイアログの最初の場所があるドライブに置かれますが、その場所はドライブ上にありません。C:\フォルダー のようにドライブから入力してください。
error-dest-relative-no-folder = 名前だけで入力した宛先は、このダイアログの最初の場所のフォルダーに置かれますが、その場所はドライブ上のフォルダーではありません。C:\フォルダー のように完全なパスを入力してください。
error-dest-drive-relative = D:フォルダー のようにドライブ文字の後ろに \ がない宛先には対応していません。D:\フォルダー のように入力してください。
error-root-not-transferable = ドライブやクラウドサービスのルートはコピーまたは移動できません
error-root-not-deletable = ドライブやクラウドサービスのルートは削除できません
error-synced-root-not-deletable = 「同期フォルダー」からは削除できません。フォルダー自体を削除する場合は、実際の場所から操作してください。
error-synced-root-not-movable = 「同期フォルダー」からは移動できません（コピーはできます）。フォルダー自体を移動する場合は、実際の場所から操作してください。
error-source-fs-unavailable = 転送元の場所を開けませんでした。接続やサインインの状態を確認してください
# 横断集約一覧で FS を解決できない行があるとき（#2115）。件数と先頭の名前を載せる
error-source-rows-unresolvable = 「{$name}」の場所を開けませんでした（解決できない行: {$count} 件）。接続やサインインの状態を確認してください
# Shell 一覧（shell:Desktop 等）・ごみ箱の選択を転送の出所にできないとき（#2408）
error-source-recycle-bin-items = ごみ箱の項目はこの操作の対象にできません。先に元に戻してください
error-source-rows-not-filesystem = 「{$name}」はファイルシステム上の場所ではないため操作できません（{$count} 件）
# 別名でコピー / 移動（#1473）は 1 件だけを対象にする。複数のワイルドカード変換は第 2 段階。
error-transfer-as-single-only = 別名でコピー / 移動は 1 件だけ選んで実行してください
error-filtered-transfer-no-match = 選択した項目に、保存したフィルターの条件に一致するものがありません
error-filtered-transfer-unreadable-token = この保存したフィルターには値を読めない条件があります: { $tokens }。設定の「フィルター › プリセット」で直してから実行してください
error-filtered-transfer-no-condition = この保存したフィルターには、対象を絞る条件がありません
error-filtered-transfer-unsupported-token = この保存したフィルターの { $tokens } は条件付きの操作には使えません。条件から外してから実行してください
# 除外してコピー / 移動（#1406）。
error-exclude-pattern-path = パスの区切りを含むパターンは使えません（名前だけを指定してください）: { $pattern }
error-excluded-transfer-all-excluded = 選んだ項目はすべて除外パターンに一致したため、何も転送しません
# 条件付き削除（#2240）。ごみ箱の一覧やピン留めの一覧は書き込み可能な実体の場所ではない。
error-filtered-delete-unsupported-location = ごみ箱やピン留めの一覧では条件付き削除を使えません
# フォルダーの中身を引き上げ（#1439）はフォルダーだけを対象にする。
error-lift-folders-only = フォルダーの中身を引き上げるには、フォルダーだけを選んでください
error-lift-scattered = 別々のフォルダーの項目は一緒に引き上げできません

# コピー / 移動の実行前確認（#1484）。既定では出ず、設定で有効にしたときだけ出る。
confirm-transfer-copy-title = コピーの確認
confirm-transfer-move-title = 移動の確認
confirm-transfer-copy-one = 「{ $name }」を「{ $dest }」へコピーします。よろしいですか？
confirm-transfer-move-one = 「{ $name }」を「{ $dest }」へ移動します。よろしいですか？
confirm-transfer-copy = { $count } 件を「{ $dest }」へコピーします。よろしいですか？
confirm-transfer-move = { $count } 件を「{ $dest }」へ移動します。よろしいですか？

# 保持フィルターのマスク付き転送の確認本文の末尾に足す注記（#2229）。
confirm-transfer-mask-note = フォルダーの中は、マスク「{$mask}」に一致するファイルだけが対象です。一致しないファイルとファイルの無いフォルダーは運ばれません。

# フォルダーの中身を引き上げの実行前確認（#1439）。設定に関わらず常に出す（破壊的操作）。
confirm-lift-title = 引き上げの確認
confirm-lift-one = 「{ $name }」の中身を「{ $dest }」へ移動し、空になったフォルダーを削除します。よろしいですか？
confirm-lift = { $count } 件のフォルダーの中身を「{ $dest }」へ移動し、空になったフォルダーを削除します。よろしいですか？

# 複製の実行前確認（#1924）。コピーのトグル（before_copy）で出す。宛先は常に同じフォルダー
# なので書かない。1 件のときは名前入力ダイアログが承認を兼ねるので、これは出ない。
confirm-duplicate-title = 複製の確認
confirm-duplicate = { $count } 件を複製します。よろしいですか？

# コマンドパレット（#42）のコマンド表示名
cmd-file-open = 開く
cmd-file-properties = 属性の変更
cmd-file-new-window = 新しいウィンドウ
cmd-file-exit = 終了
cmd-edit-copy = コピー
cmd-edit-move = 移動
cmd-edit-copy-keep-folders = 階層を保ってコピー
cmd-edit-move-keep-folders = 階層を保って移動
cmd-edit-copy-flatten = 階層を畳んでコピー
cmd-edit-move-flatten = 階層を畳んで移動
cmd-edit-copy-as = 別名でコピー
cmd-edit-move-as = 別名で移動
cmd-edit-copy-filtered = 条件付きコピー
cmd-edit-move-filtered = 条件付き移動
cmd-edit-copy-excluding = 除外してコピー
cmd-edit-move-excluding = 除外して移動
cmd-edit-delete-filtered = 条件付き削除（保存したフィルター）
cmd-edit-lift-contents = フォルダーの中身を引き上げ
cmd-clipboard-copy = クリップボードにコピー
cmd-clipboard-cut = クリップボードに切り取り
cmd-copy-path = フルパスのコピー
cmd-copy-name = 名前のコピー
cmd-copy-parent-path = フォルダーパスのコピー
cmd-copy-path-quoted = 引用符付きフルパスのコピー
cmd-copy-path-forward-slash = スラッシュ形式のコピー
cmd-copy-path-double-backslash = 二重バックスラッシュ形式のコピー
cmd-copy-path-extended = 長いパス形式のコピー
cmd-copy-path-short = 8.3 形式のコピー
cmd-copy-dir-tree = フォルダー構造のコピー（相対パス）
cmd-clipboard-paste = クリップボードから貼り付け
cmd-paste-into-folder = 選択フォルダーへ貼り付け
cmd-clipboard-paste-history = クリップボード履歴から貼り付け
cmd-edit-delete = 削除
cmd-edit-delete-permanent = 完全に削除
cmd-edit-rename = 名前の変更
cmd-batch-rename = 一括リネーム
cmd-create-shortcut = ショートカットの作成
cmd-bulk-create = ファイル一括作成
cmd-create-link = リンクの作成
cmd-edit-restore = 復元
cmd-edit-restore-all = すべて復元
cmd-edit-empty-recycle-bin = ごみ箱を空にする
cmd-go-recycle-bin = ごみ箱を開く
cmd-go-virtual-trash = 仮想ごみ箱を開く
cmd-edit-undo = 元に戻す
cmd-edit-redo = やり直し
cmd-edit-undo-history = 取り消し履歴
cmd-dir-new = 新しいフォルダー
cmd-dir-new-with-selection = 選択項目を新しいフォルダーへ移動
cmd-register-folder = 登録フォルダーの切替
cmd-show-registered-folders = 登録フォルダーの一覧
cmd-file-new = 新しいファイル
cmd-file-edit = 編集
cmd-file-info = プロパティ
cmd-file-duplicate = 複製
cmd-file-execute = 実行
cmd-file-view = ビューアーで開く
cmd-file-compress = 圧縮
cmd-file-extract = 展開
cmd-file-split = ファイルの分割
cmd-file-join = ファイルの結合
cmd-file-timestamp = タイムスタンプの変更
cmd-file-unblock = ブロックの解除
cmd-pin-folder = ピン留めの切替
cmd-transfer-registered-copy = 登録フォルダーへコピー
cmd-transfer-registered-move = 登録フォルダーへ移動
cmd-transfer-cascade-copy = 登録フォルダーの階層から選んでコピー
cmd-transfer-cascade-move = 登録フォルダーの階層から選んで移動
cmd-view-refresh = 更新
cmd-view-auto-update = 自動更新の一時停止
cmd-view-nav-sync = ナビゲーション同期（両ペインの移動を追従）
cmd-view-tree = ツリー表示の切替
cmd-tree-reveal-current = ツリーを現在のフォルダーまで展開
cmd-tree-collapse-all = ツリーをすべて折りたたむ
cmd-tree-collapse-others = ツリーを現在のフォルダー以外折りたたむ
cmd-tree-filter = ツリーを絞り込む
cmd-tree-lock = ツリーをロック（選択してもフォルダーを開かない）
cmd-view-toolbar = ツールバーの表示切替
cmd-view-status-bar = ステータスバーの表示切替
cmd-view-folder-bar = フォルダーバーの表示切替
cmd-view-grid = グリッド/詳細表示の切替
cmd-view-icon-size-medium = 中アイコン (96px)
cmd-view-icon-size-large = 大アイコン (144px)
cmd-view-icon-size-extra-large = 特大アイコン (192px)
cmd-view-sort-name = 名前で並べ替え
cmd-view-sort-size = サイズで並べ替え
cmd-view-sort-modified = 更新日時で並べ替え
cmd-view-sort-created = 作成日時で並べ替え
cmd-view-sort-type = 種類で並べ替え
cmd-view-sort-date-taken = 撮影日時で並べ替え
cmd-view-sort-dimensions = 画像サイズで並べ替え
cmd-view-sort-title = タイトルで並べ替え
cmd-view-sort-artist = アーティストで並べ替え
cmd-view-sort-album = アルバムで並べ替え
cmd-view-sort-pages = ページ数で並べ替え
cmd-view-sort-ascending = 昇順に並べ替え
cmd-view-sort-descending = 降順に並べ替え
cmd-view-sort-next-role = 次の並べ替え基準へ
cmd-view-sort-prev-role = 前の並べ替え基準へ
cmd-view-sort-menu = 並べ替えの基準を選ぶ
cmd-view-group-menu = グループ化の基準を選ぶ
cmd-view-sort-then-name = 次に名前で並べ替え
cmd-view-sort-then-size = 次にサイズで並べ替え
cmd-view-sort-then-modified = 次に更新日時で並べ替え
cmd-view-sort-then-created = 次に作成日時で並べ替え
cmd-view-sort-then-type = 次に種類で並べ替え
cmd-view-sort-then-date-taken = 次に撮影日時で並べ替え
cmd-view-sort-then-dimensions = 次に画像サイズで並べ替え
cmd-view-sort-then-title = 次にタイトルで並べ替え
cmd-view-sort-then-artist = 次にアーティストで並べ替え
cmd-view-sort-then-album = 次にアルバムで並べ替え
cmd-view-sort-then-pages = 次にページ数で並べ替え
cmd-view-sort-clear-secondary = 第 2・第 3 の並べ替え基準を外す
sort-menu-then = 次の基準で並べ替え
sort-menu-metadata = メタデータ
cmd-view-group-none = グループ化しない
cmd-view-group-name = 名前でグループ化
cmd-view-group-type = 種類でグループ化
cmd-view-group-modified = 更新日時でグループ化
cmd-view-group-created = 作成日時でグループ化
cmd-view-group-size = サイズでグループ化
cmd-view-group-date-taken = 撮影日時でグループ化
cmd-view-group-dimensions = 画像サイズでグループ化
cmd-view-group-title = タイトルでグループ化
cmd-view-group-artist = アーティストでグループ化
cmd-view-group-album = アルバムでグループ化
cmd-view-group-pages = ページ数でグループ化
cmd-view-show-hidden = 隠しファイルの表示切替
cmd-view-flatten-subfolders = サブフォルダーを含めて表示
cmd-view-suspend-global-hide = 常時非表示パターンの一時解除
cmd-filter-preset = プリセットで絞り込み
cmd-toggle-held-filter = フィルターの保持を切り替え
cmd-toggle-held-filter-scope = 保持フィルターを操作にも適用するかを切り替え
cmd-view-preview = プレビューの表示切替
cmd-view-info-pane = 詳細ペインの表示切替
cmd-view-preview-window = プレビューの別窓表示の切替
cmd-view-preview-window-topmost = プレビュー別窓の常に最前面の切替
cmd-view-switch-side-pane-tab = サイドペインのタブ切替（詳細／プレビュー）
cmd-preview-encoding = プレビューの文字コードを指定
cmd-preview-load-full = プレビュー本文をすべて読み込む
cmd-preview-load-excluded = 除外したファイルをプレビューに読み込む
cmd-preview-rotate-left = プレビュー画像を左へ回転
cmd-preview-rotate-right = プレビュー画像を右へ回転
cmd-preview-flip-horizontal = プレビュー画像を左右反転
cmd-preview-flip-vertical = プレビュー画像を上下反転
cmd-preview-zoom-actual = プレビュー画像を等倍で表示
cmd-preview-zoom-fit = プレビュー画像を全体表示
cmd-preview-copy-image = プレビュー画像をコピー
cmd-preview-copy-text = プレビューの選択範囲をコピー
cmd-preview-next = プレビューを次のファイルへ送る
cmd-preview-prev = プレビューを前のファイルへ戻す
cmd-preview-slideshow = スライドショーの開始 / 停止
cmd-archive-encoding = 書庫のファイル名の文字コードを指定
cmd-archive-password = 書庫のパスワードを入力
cmd-view-reset-props = このフォルダーの表示設定を既定に戻す
# ビュー内プレースホルダー（#897）
placeholder-loading = 読み込み中…
placeholder-empty-folder = このフォルダーは空です
placeholder-no-filter-match = フィルターに一致する項目はありません
placeholder-filter-awaiting-metadata = メタデータを読み込み中…
placeholder-no-search-results = 検索条件に一致する項目はありません
placeholder-no-device-storage = 端末のストレージが見つかりません。端末がロックされていれば解除し、USB の用途を聞かれたら「ファイル転送」を選んでから、［最新の情報に更新］（既定は F5）で読み込み直してください
placeholder-no-network-hosts = ネットワーク上のコンピューターが見つかりません。ネットワーク探索が無効になっている可能性があります。アドレスバーに \\サーバー名 と入力すると直接開けます
placeholder-listing-error = 一覧を取得できませんでした: { $reason }
# プレビューペイン（#795）
preview-loading = 読み込み中…
preview-excluded = 除外パターンに一致するため、自動では読み込みません。右クリックの「このファイルを読み込む」で表示できます。
preview-truncated = …（以下省略。右クリックの「本文をすべて読み込む」で続きを表示します）
preview-truncated-full = …（以下省略。ファイルが大きすぎるため、これ以上はプレビューに表示できません。全文はビューアー（V）で開いてください）
preview-meta-unsupported = この形式はプレビューに対応していません
preview-meta-too-large = ファイルが大きいためプレビューを省略しました
preview-meta-failed = プレビューを生成できませんでした
preview-meta-handler-unresponsive = この形式のプレビューを担うプログラムが応答しないため、表示を打ち切りました
preview-meta-archive-password-required = 「{$name}」はパスワードで保護されています。表示メニュー › 書庫の「書庫のパスワードを入力」で鍵を預けると読めます
preview-meta-archive-password-incorrect = 「{$name}」の預かっているパスワードが違います。表示メニュー › 書庫の「書庫のパスワードを入力」で入れ直してください
# プレビュー本文内検索（#1362）
preview-find-placeholder = 本文内を検索
preview-find-no-matches = 見つかりません
# プレビュー詳細情報／複数選択／フォルダー（#796）
preview-details-type = 種類
preview-details-size = サイズ
preview-details-modified = 更新日時
preview-details-attributes = 属性
# 文字コードの表示と手動指定（#1361）
preview-details-encoding = 文字コード
preview-encoding-auto = 自動判別（{ $encoding }）
# 書庫のファイル名の文字コード指定（#1502）
archive-encoding-target = { $name } のファイル名
archive-encoding-default = 既定（{ $code_page }）
archive-encoding-default-short = 既定
preview-attr-readonly = 読み取り専用
preview-attr-hidden = 隠し
preview-attr-system = システム
preview-attr-none = —
preview-multi = {$count} 個を選択 · 合計 {$size}
info-tab-details = 詳細
info-tab-preview = プレビュー
info-title-multi = {$count} 個を選択
info-row-location = 場所
info-row-created = 作成日時
info-row-count = 項目数
info-row-total-size = 合計サイズ
info-row-tags = タグ
info-row-link-type = リンクの種類
info-row-link-target = リンク先
info-row-link-state = リンクの状態
info-row-hard-links = ハードリンク数
info-row-other-names = 別の名前
info-link-symbolic = シンボリックリンク
info-link-junction = ジャンクション
info-link-target-missing = リンク先が見つかりません
info-link-target-unchecked = リンク先を確認できません
info-row-streams = 代替ストリーム
info-stream-value = {$name}（{$size}）
info-other-names-more = ほか {$count} 件
info-tags-none = タグなし
info-tag-add = +
preview-folder-items = {$count} 項目
cmd-search = 検索
cmd-settings-open = 設定
cmd-settings-export = 設定を書き出す
cmd-settings-import = 設定を読み込む
cmd-window-center = ウィンドウを中央へ
cmd-notifications = 通知履歴
cmd-job-list = ジョブ一覧
cmd-operation-log = 操作ログ
cmd-smb-connect = SMB 接続
cmd-smb-connections = SMB 接続の一覧
cmd-sftp-connect = SFTP 接続
cmd-ftp-connect = FTP 接続
cmd-webdav-connect = WebDAV 接続
cmd-s3-connect = S3 接続
cmd-seafile-connect = Seafile 接続
cmd-mega-connect = MEGA 接続
cmd-m365-login = Microsoft 365 にログイン
cmd-m365-logout = Microsoft 365 からログアウト
cmd-onedrive-login = OneDrive にログイン
cmd-onedrive-logout = OneDrive からログアウト
cmd-google-drive-login = Google Drive にログイン
cmd-google-drive-logout = Google Drive からログアウト
cmd-dropbox-login = Dropbox にログイン
cmd-dropbox-logout = Dropbox からログアウト
cmd-box-login = Box にログイン
cmd-box-logout = Box からログアウト
cmd-pcloud-login = pCloud にログイン
cmd-pcloud-logout = pCloud からログアウト
cmd-cloud-manage = クラウド接続の管理
cmd-connection-manage = 接続の管理
cmd-nav-up = 上へ
cmd-nav-back = 戻る
cmd-nav-forward = 進む
cmd-nav-history-list = 履歴の一覧
cmd-nav-go-to-place = 場所へ移動
cmd-nav-prev-drive = 前のドライブへ
cmd-nav-next-drive = 次のドライブへ
cmd-edit-select-all = すべて選択
cmd-mark-pattern = パターンでマーク
cmd-mark-pattern-preset = プリセットでマーク
cmd-mark-pattern-toggle = 直前パターンのマークを切り替え
cmd-mark-invert = マークを反転
cmd-mark-restore = マークを復元
cmd-mark-to-end = カーソル以降をマーク
cmd-mark-to-start = カーソル以前をマーク
cmd-cursor-first = 先頭へ移動
cmd-cursor-last = 末尾へ移動
cmd-extend-to-first = 先頭まで範囲選択
cmd-extend-to-last = 末尾まで範囲選択
cmd-mark-range-from-last = 直前のマーク位置から範囲マーク
cmd-mark-same-extension = 同じ拡張子をマーク
cmd-mark-same-basename = 同じベース名をマーク
cmd-mark-copy-to-other = マークを逆ペインへ写す
cmd-mark-copy-from-other = 逆ペインのマークを写す
cmd-compare-mark = フォルダー比較でマーク
cmd-folder-sync = フォルダーの同期
cmd-find-empty-folders = 空フォルダーを検索
cmd-search-saved-filter = 保存したフィルターで検索
cmd-folder-size = フォルダーサイズを計算（配下を合計）
cmd-folder-size-on-disk = ディスク使用量を計算（占有サイズ・ハードリンクは 1 回）
cmd-file-type-summary = ファイルタイプサマリー（拡張子別の件数・サイズ）
cmd-export-list = ファイル一覧をエクスポート（CSV / TSV）
cmd-file-verify = ファイルの検証（ハッシュ計算・照合・デジタル署名）
cmd-create-checksum = チェックサムファイルの作成（.sha256 / .sha1 / .md5 / .sfv）
cmd-verify-checksum = チェックサムファイルで一括検証
cmd-convert-text = テキストファイルの文字コード・改行コードを一括変換（.bak 退避付き）
cmd-rotate-image-left = 画像ファイルを左へ回転
cmd-rotate-image-right = 画像ファイルを右へ回転
cmd-sort-similar = 似た名前のサブフォルダーへ名前の類似度で自動仕分け（コピー / 移動）
cmd-compare-files = 差分ツールで比較
cmd-find-duplicates = 重複ファイルを検索（内容の一致で判定）
cmd-open-terminal = ターミナルをここで開く
cmd-open-terminal-admin = 管理者としてターミナルをここで開く
cmd-open-in-explorer = エクスプローラーで開く
cmd-eject-drive = 現在のドライブを安全に取り外す
cmd-mount-as-drive = 現在のフォルダーをドライブ文字としてマウント
cmd-unmount-drive = 現在のドライブのマウントを解除
cmd-map-network-drive = ネットワークドライブを割り当て
cmd-disconnect-network-drive = 現在のネットワークドライブを切断
cmd-user-commands = ユーザーコマンド
cmd-tag-items = タグを付ける（数字キーで選ぶ）
cmd-clear-tags = タグをすべて外す
cmd-new-temporary-tag = 新しい一時タグにまとめる
cmd-pane-sync-to-other = 逆ペインをこのペインに合わせる
cmd-pane-sync-from-other = このペインを逆ペインに合わせる
cmd-pane-swap = 左右ペインの表示内容を交換
# ペイン分割とペインへの送り出し（#1496）。表示メニューとコマンドパレットに出す。
cmd-view-single-pane = シングルペイン表示
cmd-view-dual-pane = デュアルペイン表示
cmd-pane-open-in-other = もう一方のペインで開く
cmd-pane-focus-other = 反対側のペインへフォーカス
cmd-pane-focus-left = 左ペインへフォーカス
cmd-pane-focus-right = 右ペインへフォーカス
cmd-shortcuts-help = キーボードショートカット一覧

# キーボードでのみ実行するコマンドの表示名（#906）。メニューバー・コマンドパレットには
# 出さないが、ショートカット一覧が「どのキーが何をするか」を示すために必要。
cmd-edit-rename-inline = 名前の変更（その場編集）
cmd-select-toggle = 選択の切替（次の項目へ）
cmd-select-all-toggle = すべてマーク／すべて解除
cmd-nav-goto = 指定場所へ移動
cmd-nav-root = ドライブのルートへ移動
cmd-omnibar-edit = アドレスバーにフォーカス
cmd-tab-new = 新しいタブ
cmd-tab-close = タブを閉じる
cmd-tab-prev = 前のタブ
cmd-tab-next = 次のタブ
cmd-tab-open-in-new-tab = 新しいタブで開く
cmd-tab-duplicate = タブを複製
cmd-tab-move-to-other-pane = タブを反対のペインへ移動
cmd-tab-copy-to-other-pane = タブを反対のペインへ複製
cmd-tab-toggle-lock = タブのロックを切り替え
cmd-tab-rename = タブ名を変更
cmd-tab-close-others = 他のタブを閉じる
cmd-tab-close-left = 左のタブをすべて閉じる
cmd-tab-close-right = 右のタブをすべて閉じる
cmd-tab-reopen-closed = 閉じたタブを開き直す
cmd-tab-set-save = タブセットを保存…
cmd-tab-set-open = タブセットを開く（置き換え）…
cmd-tab-set-append = タブセットを追加で開く…
cmd-tab-set-delete = タブセットを削除…
cmd-tab-list = タブの一覧
cmd-tab-move-left = タブを左へ移動
cmd-tab-move-right = タブを右へ移動
cmd-tab-select-1 = 1 番目のタブへ
cmd-tab-select-2 = 2 番目のタブへ
cmd-tab-select-3 = 3 番目のタブへ
cmd-tab-select-4 = 4 番目のタブへ
cmd-tab-select-5 = 5 番目のタブへ
cmd-tab-select-6 = 6 番目のタブへ
cmd-tab-select-7 = 7 番目のタブへ
cmd-tab-select-8 = 8 番目のタブへ
cmd-tab-select-last = 最後のタブへ
cmd-tree-info = フォルダー情報
cmd-tree-attributes = フォルダーの属性変更
cmd-tree-timestamp = フォルダーのタイムスタンプ変更

# コマンドバー（#677）
cmd-overflow = その他のコマンド

# フォルダーバー（登録フォルダー常設バー、#1431）
folder-bar-overflow = その他の登録フォルダー
# ファイルをドラッグ中、カーソル脇に出す文言（フォルダーバー #1431、タブバー・一覧・ツリー #2745）。
# %1 はシェルがフォルダー名（タグ付与ではタグ名）に置き換える（Fluent の変数ではない）。
drop-desc-move = %1 へ移動
drop-desc-copy = %1 へコピー
drop-desc-link = %1 にショートカットを作成
# ツリーのタグノードへのドロップ（#1770）。転送ではなくタグの付与。
drop-desc-tag = タグ「%1」を付ける
# ピン留めセクション内のピンの並べ替え（#1899）。転送ではないので「移動」と書かない。
drop-desc-reorder = ここへ並べ替え
# キー名は書かない（register-folder は [keybindings] で付け替えられる）。
folder-bar-empty-hint = 登録フォルダーはありません。フォルダーを登録するとここに並びます。

# ショートカット一覧ダイアログ（#906）。
# 一覧の中身は束縛テーブルとコマンドレジストリから組み立てるので、ここにあるのは
# 「器」の文言（見出し・列名・フォーカス注記）と、束縛テーブルに載らない特殊キーの説明だけ。
shortcut-help-title = キーボードショートカット
shortcut-help-column-keys = キー
shortcut-help-column-action = 動作
shortcut-help-hint = 割り当ては config.toml の [keybindings] で変更できます。
# 動作列で「説明」と「どこにフォーカスがあるとき効くか」を並べる組版。約物は言語ごとに違うので、
# 括弧まで含めてここで決める（コード側で直書きしない）。
shortcut-entry-note = {$description}（{$note}）
# [keybindings] がユーザー定義コマンド（#1344）を名指しした行。表示名は設定を読まないと
# 分からないので、パレットにも併記されるエイリアスで示す。
shortcut-user-command = ユーザーコマンド: {$alias}
shortcut-category-navigation = ナビゲーション
shortcut-category-file-ops = ファイル操作
shortcut-category-selection = 選択・マーク
shortcut-category-view = 表示
shortcut-category-tab = タブ
shortcut-category-misc = その他
shortcut-scope-list = 一覧にフォーカス時
shortcut-scope-tree = ツリーにフォーカス時
shortcut-scope-address-bar = アドレスバー入力中
shortcut-scope-list-group = 一覧をグループ表示中
shortcut-scope-preview = プレビューにフォーカス時
shortcut-scope-preview-find = プレビューの検索入力中
shortcut-scope-preview-image = プレビューで画像を表示中
shortcut-special-group-collapse = グループを折りたたむ（見出しへフォーカス）
shortcut-special-group-expand = グループを展開（先頭の項目へフォーカス）
shortcut-special-open = 開く（フォルダーは移動、ファイルは実行）
shortcut-special-parent = 親フォルダーへ移動
shortcut-special-cycle-focus = フォーカスを循環切り替え
shortcut-special-tree-move = 上下のノードへ移動
shortcut-special-tree-expand = フォルダーを展開／子フォルダーへ移動
shortcut-special-tree-collapse = フォルダーを折りたたみ／親フォルダーへ移動
shortcut-special-preview-find = プレビューの本文内を検索
shortcut-special-preview-find-step = 次 / 前の候補へ
shortcut-special-preview-rotate = 画像を左 / 右へ 90 度回転
shortcut-special-filter = 即時フィルター（現在の一覧を絞り込む。ツリーにフォーカスがあるときはツリーを絞り込む）
shortcut-special-filter-hold = 即時フィルターを保持（フォルダーを移動しても維持。入力中に Shift+Enter）
shortcut-special-search = 検索モード（search:// の結果一覧へ）
shortcut-special-palette = コマンドパレット
shortcut-special-incremental-search = インクリメンタルサーチ（同じ文字で次のマッチへ）
shortcut-special-incremental-search-back = 逆方向インクリメンタルサーチ
shortcut-special-isearch-move = 前 / 次の一致へ移動
shortcut-special-isearch-mark-all = 一致する項目をすべてマーク
shortcut-special-isearch-match-mode = 前方一致 / 部分一致を切り替え
shortcut-special-isearch-marked-only = マークした項目だけを対象にする（切り替え）
shortcut-scope-isearch = インクリメンタルサーチ中
shortcut-special-exit-confirm = 終了確認ダイアログを表示
shortcut-special-word-delete = 直前のパスセグメントを削除

# バージョン情報ダイアログ（#1183）。製品名 "NextFiler" は固有名なのでカタログに置かない。
# $profile（Debug / Release）は cargo のプロファイル名、$arch（x86_64 / aarch64）は
# ターゲット名なので、いずれも訳さずそのまま差し込む。$license は Cargo.toml の
# `license`（SPDX 識別子）で、これも名前なので訳さない（#1838）。
about-title = バージョン情報
about-version = バージョン {$version}
about-build = {$profile} ビルド（{$arch}）
about-repository = リポジトリ: {$url}
about-license = ライセンス: {$license}
about-open-repository = リポジトリを開く

status-m365-connected = Microsoft 365: {$user}
status-m365-connected-anonymous = Microsoft 365: 接続済み
status-reauth-required = 再認証が必要です
file-type-dir = ファイルフォルダー
file-type-file = {$ext} ファイル
file-type-file-generic = ファイル
file-date-unknown = ----

# グループ表示（#880）のグループ見出し
group-header-count = ({$count})
group-name-digits = 0-9
group-name-symbols = 記号
group-name-other = その他
group-date-today = 今日
group-date-yesterday = 昨日
group-date-this-week = 今週
group-date-last-week = 先週
group-date-this-month = 今月
group-date-this-year = 今年
group-date-older = それ以前
group-date-unknown = 日時不明
group-size-empty = 0 バイト
group-size-small = 小 (1 MB 未満)
group-size-medium = 中 (128 MB 未満)
group-size-large = 大 (1 GB 未満)
group-size-huge = 巨大 (1 GB 以上)
group-metadata-none = 値なし
group-dimensions-small = 小 (VGA 以下)
group-dimensions-medium = 中 (フル HD 以下)
group-dimensions-large = 大 (4K 以下)
group-dimensions-huge = 特大 (4K 超)
group-pages-one = 1 ページ
group-pages-few = 2〜10 ページ
group-pages-many = 11〜100 ページ
group-pages-lots = 101 ページ以上

op-duplicate-title = 複製
op-duplicate-count-label = 複製数
# 操作の名詞（エラーの題名・ジョブ履歴の種別。#2020）。進行形は progress-operation-* が持つ。
op-apply-viewprops-title = 表示設定の適用
op-find-duplicates-title = 重複ファイルの検索
op-filtered-delete-scan-title = 条件付き削除の対象の確認
op-copy-title = コピー先...
op-move-title = 移動先...
op-compare-content-title = 内容の比較
op-fetch-for-diff-title = 差分ツールへ渡すファイルの取得
op-fetch-for-edit-title = 編集のためのファイルの取得
op-fetch-for-open-title = 開くためのファイルの取得
op-edit-write-back-title = 編集したファイルの書き戻し
op-resolve-shortcut-title = ショートカットを開く

dialog-property-title = 属性の変更: {$filename}
dialog-property-readonly = 読み取り専用
dialog-property-hidden = 隠しファイル
dialog-property-system = システム
dialog-property-archive = アーカイブ
dialog-property-not-indexed = インデックスを作成しない
dialog-property-compressed = 圧縮
dialog-property-encrypted = 暗号化
common-ok = OK
common-cancel = キャンセル
common-close = 閉じる

dialog-compare-title = フォルダー比較でマーク
dialog-compare-other-pane = 逆ペイン: {$path}
dialog-compare-missing = 逆ペインに無い項目
dialog-compare-newer = 逆ペインより新しい項目
dialog-compare-size-differs = サイズが異なる項目
dialog-compare-exists = 逆ペインにもある項目
dialog-compare-same-name-size = 同名で同サイズのファイル
dialog-compare-content-equal = 内容が一致するファイル（読み取りあり）

dialog-timestamp-title = タイムスタンプ変更
dialog-timestamp-created = 作成日時を変更
dialog-timestamp-modified = 更新日時を変更
dialog-timestamp-accessed = アクセス日時を変更
dialog-timestamp-mode-absolute = 日時を指定
dialog-timestamp-mode-relative = 日時をずらす
dialog-timestamp-shift-hint = 年:月:日 時:分:秒（時刻だけなら 時:分:秒）。符号は組ごとに付きます。例: -0:0:1 -1:0:0 ＝ 1 日と 1 時間前
dialog-timestamp-shift-invalid = ずらす量の書き方が正しくありません。年:月:日 時:分:秒 の形で、各組とも 3 つの数を : で区切って入力してください。
dialog-timestamp-unrepresentable = この日時は設定できません。UTC で 1601-01-01 0:00 より前か、夏時間の切り替えでこの地域に存在しない時刻です。
dialog-attr-target-multiple = {$count} 個の項目

# ファイルタグ（#641 / #1317）
dialog-tags-title = タグの管理
dialog-tags-label-name = 名前
dialog-tags-label-color = 色
dialog-tags-temporary = 一時タグ（終了時に破棄）
dialog-tags-btn-add = 追加
dialog-tags-btn-update = 更新
dialog-tags-btn-delete = 削除
dialog-tags-btn-close = 閉じる
dialog-tags-delete-confirm-title = タグの削除
dialog-tags-delete-confirm = タグ「{ $name }」を削除します。{ $count } 件のアイテムからこのタグが外れます。よろしいですか？
dialog-tags-confirm-demote-title = 一時タグへの変更
dialog-tags-confirm-demote = 「{ $name }」を一時タグにすると、このタグと { $count } 件の付与は保存されなくなり、アプリの終了時に消えます。よろしいですか？
dialog-tags-sweep-confirm-title = 見つからない付与の掃除
dialog-tags-sweep-confirm = 実体が見つからないアイテムの付与が { $count } 件あります。これらのタグを落とします。よろしいですか？
dialog-tag-rules-title = タグの自動付与ルール
dialog-tag-rules-label-tag = 付けるタグ
dialog-tag-rules-label-condition = 条件（例: *.bak size:>1MB）
dialog-tag-rules-label-under = 場所（この配下だけ）
dialog-tag-rules-check-enabled = このルールを有効にする
dialog-tag-rules-hint = 名前は m/…/ で正規表現、* ? があれば全体一致、なければ部分一致（; で複数）。content: / empty: / tag: は不可。
dialog-tag-rules-btn-add = 追加
dialog-tag-rules-btn-update = 更新
dialog-tag-rules-btn-delete = 削除
dialog-tag-rules-btn-close = 閉じる
dialog-tag-rules-list-item = { $tag } ← { $condition }
dialog-tag-rules-list-item-disabled = { $rule }（無効）
dialog-tag-rules-under-suffix = @{ $under }
dialog-tag-rules-need-a-tag = 先にタグを作成してください（「タグの管理...」）。
dialog-tag-rules-needs-a-condition = 条件も場所も指定されていません。このままではすべての項目に一致します。
dialog-tag-rules-dropped-tokens = 次の条件は自動付与ルールでは使えないため取り除きます: { $tokens }。（ファイルの中身や配下の走査が必要な条件、タグ自身を参照する条件、検索の範囲を決める条件（in: / exclude:）は使えません。）
tag-color-red = 赤
tag-color-orange = オレンジ
tag-color-yellow = 黄
tag-color-green = 緑
tag-color-blue = 青
tag-color-purple = 紫
tag-color-gray = グレー

dialog-registered-folders-title = 登録フォルダー
dialog-registered-folders-btn-go = 移動
dialog-registered-folders-btn-move = 移動
dialog-registered-folders-btn-copy = コピー
dialog-registered-folders-btn-delete = 削除
dialog-registered-folders-btn-up = ↑
dialog-registered-folders-btn-down = ↓
dialog-registered-folders-btn-close = 閉じる
dialog-registered-folders-btn-cascade = 階層から選ぶ…

toolbar-up = 上へ
toolbar-copy = コピー
toolbar-move = 移動
toolbar-delete = 削除
toolbar-rename = 名前変更
toolbar-mkdir = 新規フォルダー
toolbar-unpack = 展開

op-run-title = 実行
op-compress-title = 圧縮
op-compress-format-label = 形式
op-compress-level-label = 圧縮レベル
# 圧縮レベルの段階名（#1454）。弱い順。「格納」は ZIP / 7z だけに出る（tar 系で圧縮しないのは
# TAR 形式そのものなので、選択肢としては出さない）。
op-compress-level-store = 無圧縮（格納）
op-compress-level-fastest = 最速
op-compress-level-fast = 高速
op-compress-level-normal = 標準
op-compress-level-good = 高圧縮
op-compress-level-best = 最高圧縮
op-compress-password-label = パスワード
op-compress-separate = 選択項目ごとに個別のアーカイブを作成する（名前は各項目名から）
op-extract-title = 展開
# 新規フォルダー作成ダイアログのチェックボックス（#1412）。選択があるときだけ現れる。
op-create-dir-move-selection = 選択項目をこのフォルダーへ移動する
# 新規フォルダー作成ダイアログのチェックボックス（#1483）。選択の有無に依らず常に現れる。
# 「移動」を避けているのは、すぐ上の行が選択項目の移動を指しているため。
op-create-dir-enter-created = 作成後にこのフォルダーを開く
# 展開先ダイアログのチェックボックス（#1364）。書庫単位の展開でだけ現れる。
op-extract-skip-single-root = 中身が単一のフォルダーなら、その階層を作らない

# コピー / 移動の宛先入力ダイアログの「衝突時」コンボ（#2017）。その転送 1 回だけに効く。
op-transfer-conflict-label = 衝突時
op-transfer-conflict-ask = 確認する
op-transfer-conflict-overwrite = 上書き
op-transfer-conflict-skip = スキップ
op-transfer-conflict-keep-both = 両方残す
op-transfer-conflict-newer = 新しい方を残す
op-transfer-verify = コピー後に検証する(&V)
op-transfer-verify-move = 出所を消す前に検証する(&V)
# 別名でコピー / 移動（#1473）で宛先入力ダイアログに並ぶ「名前」の行。
op-transfer-as-name-label = 名前

# リンク作成の宛先入力ダイアログに並ぶ行（#1342）
op-link-mode-label = 種類
op-link-mode-symbolic = シンボリックリンク
op-link-mode-hard = ハードリンク / ジャンクション
op-link-relative = 相対パスで作成（シンボリックリンクのみ）

# 単体リネームの補助（#2676）
op-rename-assist-button = 補助(&A)...
op-rename-assist-date = 今日の日付を挿入
op-rename-assist-datetime = 今の日時を挿入
op-rename-assist-paste-whole = 元の名前を貼り付け（全体）
op-rename-assist-paste-stem = 元の名前を貼り付け（拡張子以外）
op-rename-assist-paste-ext = 元の名前を貼り付け（拡張子のみ）
op-rename-assist-strip-copy = 「コピー」や (2) などの語尾を除去
op-rename-assist-strip-leading-digits = 先頭の数字を除去
op-rename-assist-strip-trailing-digits = 末尾の数字を除去

# 暗号化書庫のパスワード入力（#1397）
archive-password-title = パスワードの入力
archive-password-prompt = 「{$name}」はパスワードで保護されています。
archive-password-retry-prompt = パスワードが違います。「{$name}」のパスワードを入力し直してください。
archive-password-entry-prompt = 「{$name}」のパスワードを入力してください。
archive-password-label = パスワード

# 除外してコピー / 移動の入力ダイアログ（#1406）
dialog-exclude-title-copy = 除外してコピー
dialog-exclude-title-move = 除外して移動
dialog-exclude-label = 除外するパターン
dialog-exclude-hint = ; で区切って複数指定。名前にワイルドカードで一致し、末尾に / を付けるとフォルダーだけに一致します（例: *.tmp;node_modules/）。

op-split-title = ファイルの分割
op-split-size-label = 分割サイズ
# プリセットの分割サイズに括弧付きで添える注記（例: 「1440 KB (フロッピー)」）。
# パーサーは「(」以降を読み飛ばすので、訳を変えても値は変わらない。
split-size-note-floppy = フロッピー
split-size-note-mail = メール添付
split-size-note-cd = CD-R
split-size-note-fat32 = FAT32 上限
op-join-title = ファイルの結合
op-restore-title = 復元
op-discard-virtual-trash-title = 仮想ごみ箱から完全に削除
op-create-file = ファイル作成
op-create-from-template = テンプレートから作成
op-create-files-from-template = ファイル一括作成
shellnew-generic-type = {$ext} ファイル
shellnew-item-name = 新しい{$kind}
op-change-attributes = 属性変更
op-update-timestamps = タイムスタンプ変更
op-unblock = ブロックの解除

error-io = 入出力エラーが発生しました: {$message}
error-io-title = 入出力エラー
error-permission-denied = アクセス権限がありません: {$message}
error-permission-denied-title = アクセス権限がありません
error-path-not-found = パスが見つかりません: {$message}
error-path-not-found-title = パスが見つかりません
error-already-exists = 既に存在します: {$message}
error-already-exists-title = 既に存在します
error-server-renamed = {$requested}: この名前が直前に使われたため、サーバーは項目を {$actual} と名付けました。項目はその名前でサーバー上に残っています。
error-server-renamed-title = サーバーが別の名前を付けました
error-invalid-path = 無効なパスです: {$message}
error-invalid-path-title = 無効なパスです
error-unsupported-scheme = このスキームには対応していません: {$scheme}
error-unsupported-url = この URL は開けません: {$url}
error-sharing-link-not-in-account = この共有リンクの項目は自分の Dropbox にありません。開けるのは自分が作成した共有リンクだけです: {$url}
error-sharing-link-no-children = 共有リンクの配下は名前で指定できません。共有リンクを開いてから、一覧で項目を選んでください: {$name}
error-volume-label-not-found = ボリュームラベル「{$label}」のドライブが見つかりません。
error-volume-label-ambiguous = ボリュームラベル「{$label}」のドライブが複数あります（{$roots}）。
error-alias-subpath-unsupported = エイリアス「{$alias}」の登録先には、続くパスを付けられません。
error-location-alias-not-found = エイリアス「{$alias}」は見つかりません。
error-location-alias-not-found-root-hint = エイリアス「{$alias}」は見つかりません。ドライブの直下を指すときは「\」で始めてください。
error-operation-cancelled = 操作がキャンセルされました。
error-authentication = 認証エラー: {$message}
error-authentication-cancelled = 認証がキャンセルされました
# トークンが無効・期限切れ（#1652）。以前は error-authentication に "Unauthorized" という
# 英語リテラルを差し込んでおり、ja でも「認証エラー: Unauthorized」と出ていた。
error-unauthorized = 認証の期限が切れました。もう一度ログインしてください。
error-scope-insufficient = {$service} の権限（スコープ）が不足しています。一度ログアウトしてから再度ログインし、すべての権限を許可してください。
error-filesystem-retired = {$endpoint} は切断または削除されました。操作を続けるには接続し直してください。
error-credentials-not-configured = {$service} の認証情報（client_id / client_secret）が登録されていません。設定ダイアログの「{$service}」で登録してください。
error-credentials-not-configured-dropbox = Dropbox の App key（client_id）が登録されていません。Dropbox App Console で作ったアプリの App key を、設定ダイアログの「詳細設定 › 設定一覧」の dropbox.client_id（または config.toml の [dropbox] client_id）に設定し、NextFiler を再起動してください。
error-device-not-connected = デバイス {$name} が接続されていません。USB ケーブルでつなぎ、端末側で「ファイル転送」を選んでください。
error-no-media-in-drive = ドライブ {$name} にディスクがありません。ディスクを挿入してください。
error-device-busy = デバイス {$name} は別の転送の途中のため、今は読み取れません。転送が終わってから、もう一度試してください。
error-device-unresponsive = デバイス {$name} が応答しません。他のアプリで端末を開いていれば閉じてから、もう一度試してください。それでも開けないときは、端末のロックを解除し、USB の用途を選べる端末なら「ファイル転送」から別の項目に切り替えて戻してください。選べないときや、それでも直らないときは USB ケーブルを抜き差ししてください。
error-device-storage-unavailable = デバイス {$name} のストレージが見えません。端末のロックを解除し、USB の用途を聞かれたら「ファイル転送」を選んでください。
error-connection-not-registered = {$endpoint} にはまだ接続していません（接続先や資格情報が保存されていない場合を含みます）。［ネットワーク］メニューから接続してください。
error-connection-ambiguous = {$endpoint} には接続が {$count} 件保存されています。アドレスにユーザー名（S3 ではアクセスキー ID）を含めて、どの接続を使うか指定してください。
cloud-google-drive-credentials-title = Google Drive 認証情報
cloud-box-credentials-title = Box 認証情報
cloud-dropbox-credentials-title = Dropbox 認証情報
auth-dialog-title = {$service} ログイン
auth-dialog-message = ブラウザーで認証を完了してください
auth-dialog-description = お使いのブラウザーで {$service} のログイン画面が開きます。認証が完了するまでこの画面を閉じないでください。
# OAuth のコールバックでブラウザーへ返すページ（#1658・#1659）。値は**プレーンテキスト**で書く
# ——HTML は infrastructure/auth/oauth_callback_page.rs だけが持ち、ここの値はエスケープして
# 差し込む。title は <title> と見出しで共用する（1 枚の中でロケールが割れないように）。
# 結果ごとに 1 枚ある。同意を拒否したときも、リクエストを読めなかったときもここへ来るので、
# そのすべてがブラウザーへ答えを返す（#1659）。
auth-callback-success-title = 認証が完了しました
auth-callback-success-message = NextFiler に戻ってください。
# 利用者が同意を拒否した場合。失敗ではないので、やり直しを促さず中立に書く。
auth-callback-denied-title = 認証をキャンセルしました
auth-callback-denied-message = ログインしていません。NextFiler に戻ってください。
# コールバックは届いたが認可コードが無かった場合（サービス側のエラー、または読めないリクエスト）。
auth-callback-failed-title = 認証を完了できませんでした
auth-callback-failed-message = ログインしていません。NextFiler に戻ってやり直してください。
# どの結果でも共用するので、キー名は特定の結果に寄せない。
auth-callback-close-hint = このタブは手動で閉じても安全です。
menu-network = ネットワーク(&N)
menu-microsoft365-login = Microsoft 365 ログイン(&M)
menu-microsoft365-logout = Microsoft 365 ログアウト(&M)
menu-onedrive-personal-login = OneDrive (個人) ログイン(&P)
menu-onedrive-personal-logout = OneDrive (個人) ログアウト(&P)
menu-google-drive-login = Google Drive ログイン(&G)
menu-google-drive-logout = Google Drive ログアウト(&G)
menu-dropbox-login = Dropbox ログイン(&D)
menu-dropbox-logout = Dropbox ログアウト(&D)
menu-box-login = Box ログイン(&B)
menu-box-logout = Box ログアウト(&B)
menu-pcloud-login = pCloud ログイン(&L)
menu-pcloud-logout = pCloud ログアウト(&L)
error-archive = アーカイブエラーが発生しました: {$message}
archive-nested-too-large = 内側のアーカイブが大きすぎて開けません（上限 {$limit} MB）: {$name}
error-archive-entry-too-large = アーカイブ内の項目が読み取りの上限を超えています: {$name}
error-archive-format-unsupported = 展開に対応していない形式です: {$name}。書庫を開いて中身をコピーすれば取り出せます。
error-archive-password-required = この書庫はパスワードで保護されています: {$name}
error-archive-password-incorrect = パスワードが違います: {$name}
error-archive-integrity-failed = 書庫の中身を復元できませんでした。壊れている可能性があります: {$name}
error-archive-password-unsupported-format = この形式はパスワードに対応していません: {$format}
error-split-too-many-parts = 分割サイズ {$size} ではファイルが多くなりすぎます。もっと大きなサイズ（例: 10MB）を指定してください
error-split-parts-missing = 連番の一部が見つかりません: {$name}
error-split-parts-ambiguous = 同じ名前のパートが複数あり、どれを読むべきか決められません: {$name}
error-config = 設定エラーが発生しました: {$message}
error-sharepoint = SharePointエラーが発生しました: {$message}
error-onedrive = OneDriveエラーが発生しました: {$message}
error-google-drive = Google Driveエラーが発生しました: {$message}
error-google-drive-not-downloadable = この項目はダウンロードできる本体データを持ちません。Google フォームやサイトなど書き出しに対応していない形式は Drive 上にしか実体が無いため、Drive の外へ持ち出すことはできません。ブラウザーで開いて確認してください。
error-google-drive-not-downloadable-named = 「{$name}」はダウンロードできる本体データを持ちません。Google フォームやサイトなど書き出しに対応していない形式は Drive 上にしか実体が無いため、Drive の外へ持ち出すことはできません。ブラウザーで開いて確認してください。
error-google-drive-export-too-large = この項目は書き出せる大きさを超えています。Google ドキュメント等の書き出しは 10 MB までに制限されています。ブラウザーで開いてダウンロードしてください。
error-google-drive-export-too-large-named = 「{$name}」は書き出せる大きさを超えています。Google ドキュメント等の書き出しは 10 MB までに制限されています。ブラウザーで開いてダウンロードしてください。
error-dropbox = Dropboxエラーが発生しました: {$message}
error-box = Boxエラーが発生しました: {$message}
error-pcloud = pCloudエラーが発生しました: {$message}
error-mega = MEGAエラーが発生しました: {$message}
error-unknown = 不明なエラーが発生しました: {$message}
error-internal = 内部エラーが発生しました: {$message}
error-invalid-file-name = 無効なファイル名です: {$name}
# 異常名（末尾ピリオド／スペース・裸の予約デバイス名）はごみ箱へ送れない（#1706）。
# 恒久削除なら消せるので、次の一手をそのまま示す。**モーダルで出す**（当時のトーストは幅 320 論理 px の
# 単一行で、実機では「Shift+Delete」の途中で切れて次の一手が読めなかった。#2772 で折り返すようになった）。
error-untrashable-name = 次の項目はごみ箱へ送れません: {$names}
    Shift+Delete で完全に削除できます（元に戻せません）。
# 仮想ごみ箱の上限を超える削除（#1434）。何も削除していない。
error-virtual-trash-too-large = 次の項目は仮想ごみ箱の上限（{ $limit }）を超えるため削除しませんでした: { $names }。完全に削除するには Shift+Delete を使ってください。
# 削除を要求したのに残った項目（#1706）。原因は 1 つに決まらないので「消えていない」だけを言う。
error-items-not-deleted = 次の項目は削除されませんでした: {$names}
    既に削除されているか、ほかのアプリが使用中の可能性があります。
# 削除がアクセス拒否で残り、Windows の昇格確認（#1450）でも消えなかった項目。原因は昇格の不足とは
# 限らない（管理者にも拒否を与える ACL もある。#1348 と同じ理由）ので断定せず、確かな事実
# （アクセスが拒否された）と、管理者の権限が要る場所だった場合の打ち手を分けて言う。
error-items-not-deleted-access-denied = 次の項目は削除されませんでした: {$names}
    アクセスが拒否されました。管理者の権限が必要な場所では、Windows の確認で［続行］を選ぶと削除できます。
# シェルを通らない（昇格できない）書き込みが、ローカルの場所でアクセス拒否になった場合（#2343）。
# 原因は昇格の不足とは限らない（管理者にも拒否を与える ACL もある）ので、確かな事実と、管理者の権限が
# 要る場所だった場合の打ち手を分けて言う。作成・属性・日時・リンク・異常名の削除など操作を問わず出るので
# 「書き込めない」とは言わず、打ち手も特定のアプリを名指さない（日時の編集やハードリンク、シェルで指せない
# 名前はエクスプローラーでも扱えない）。
error-write-access-denied = {$path} へのアクセスが拒否されました。
    管理者の権限が必要な場所では、NextFiler はこの操作を昇格して行えません。管理者の権限で実行できる別の方法で行ってください。
# 削除できなかった項目を開いているアプリを Restart Manager が名指しできた場合（#1348）。
# Restart Manager が返すのは「開いているプロセス」であって削除できない原因そのものではない
# （アクセス拒否はACL起因のこともある。#1348 self-review M2）ので、原因を断定しない言い方にする。
error-items-not-deleted-in-use = 次の項目は削除されませんでした: {$names}
    次のアプリが開いています:
    {$apps}
    アプリを閉じると削除できる場合があります。
# 自前 Win32 経路（異常名の削除・改名、上書き用の作成）が共有違反コードで失敗し、Restart
# Manager が保持者を名指しできた場合（#1348）。アクセス拒否は原因を断定できないので対象外
# （`restart_manager::is_sharing_code`。#1348 self-review M2）。
error-file-in-use = {$name} はほかのアプリが使用中です: {$apps}
    アプリを閉じてから、もう一度実行してください。
# コピー / 移動 / 複製で転送できなかった項目（#1720）。動詞はタイトルが持っているので本文では
# 名乗らない（同じ型を 3 つの入口が返す）。名前が原因のときは次の一手が確定するので示す。
error-items-not-transferred = 次の項目は転送できませんでした: {$names}
    名前の末尾のピリオド / スペースを外すか、予約デバイス名（CON など）を避けると扱えるようになります。既に無くなっている場合もあります。
# 属性変更の部分失敗（#2668）。原因が複数ありうるので、最初の失敗の原因だけを添える。
error-attributes-not-changed = 次の項目の属性を変更できませんでした: {$names}。原因: {$cause}
error-attributes-not-changed-mixed = 次の項目の属性を変更できませんでした: {$names}。最初に失敗した項目の原因: {$cause}
# タイムスタンプ変更の部分失敗（#2672）。原因が複数ありうるので、最初の失敗の原因だけを添える。
error-timestamps-not-changed = 次の項目の日時を変更できませんでした: {$names}。原因: {$cause}
error-timestamps-not-changed-mixed = 次の項目の日時を変更できませんでした: {$names}。最初に失敗した項目の原因: {$cause}
# フォルダー同期で、元の名前を宛先に置けず運ばなかった項目（#3234）。名前は同期の起点からの相対パス。最初の項目の原因だけを添える。
error-items-not-synced = 次の項目は同期できませんでした: {$names}。原因: {$cause}
error-items-not-synced-mixed = 次の項目は同期できませんでした: {$names}。最初に失敗した項目の原因: {$cause}
error-text-undecodable = {$encoding} として読めないバイト列を含んでいます。変換元の文字コードを指定し直してください
error-text-unmappable = {$target} で表せない文字「{$ch}」を含んでいます
error-text-file-too-large = {$limit_mib} MiB を超えるファイルは変換できません
error-image-rotate-failed = {$name} を回転できませんでした。ファイルが壊れているか、他のプログラムが使用している可能性があります
error-image-rotate-link = {$name} はリンクのため回転できません。リンクはそのまま残しています
error-text-not-converted = 次のファイルを変換できませんでした: {$names}。原因: {$cause}
error-text-not-converted-mixed = 次のファイルを変換できませんでした: {$names}。最初に失敗したファイルの原因: {$cause}
error-image-not-rotated = 次の画像を回転できませんでした: {$names}。原因: {$cause}
error-image-not-rotated-mixed = 次の画像を回転できませんでした: {$names}。最初に失敗した画像の原因: {$cause}
# 暗号化の解除がアクセス拒否で失敗（#2668）。ACL の拒否も同じコードで届くので原因を断定しない。
error-decrypt-key-unavailable = 暗号化を解除できません（圧縮するときも先に暗号化の解除が要ります）。この項目を暗号化したユーザーの証明書（EFS の鍵）がこのアカウントに無いか、書き込みの権限がありません。鍵が無い場合は、管理者として実行しても解除できません。
# 転送は終わったのにアクセス権の調整だけが失敗した（#1583）。上の「転送できなかった」とは
# 起きたことが正反対（宛先に在るが権限が違う）なので分ける——同じ案内を出すと、運べている
# ものを運び直させることになる。
error-acl-not-adjusted = 次の項目のアクセス権を調整できませんでした: {$names}
    項目そのものは転送済みです。アクセス権は転送前のまま（Windows の既定の扱い）になっているので、必要ならエクスプローラーのプロパティから確認してください。
# 宛先側が原因のとき（#1720）。直す対象が転送元ではなくフォルダー名なので、上とは分ける
# ——同じ案内を出すと、何ともない転送元の名前を見て同じ操作を繰り返すことになる。
error-unaddressable-destination = 次のフォルダーへは転送できません: {$name}
    フォルダー名の末尾のピリオド / スペースを外すか、予約デバイス名（CON など）を避けてください。
error-title-default = エラー
error-unsupported = サポートされていない操作です。
# 検索（search://）を実行できない理由（#652）。理由の選択は presentation 側で行い、選んだ文を
# そのまま差し込む（AppError はキーを 1 つしか持てないため）。
# トーストは幅 320 論理 px に折り返す（最大 8 行）ので、いずれも読み切れる短さ（全角 18 文字程度）に収めること。
error-search-unsupported = {$message}
search-unsupported-cloud-content = クラウドでは内容検索を使えません
# ごみ箱はシェル越しに 1 段だけ列挙する（#1586）。中身も更新日時も取れないため、内容・
# 更新日時・空フォルダーの条件は答えを出せない。
search-unsupported-recycle-condition = ごみ箱ではこの条件で検索できません
search-everything-no-reply = Everything が応答しませんでした。検索は完了していません。もう一度実行するか、設定 > 検索 > 索引 で Everything をオフにしてください。
search-unsupported-base = この場所では検索できません
# 複数フォルダー基点検索（`in:`、#1400）を引き受けない場所（クラウド・ごみ箱）。
search-unsupported-in-location = この場所では検索フォルダー（in:）を指定できません
# `in:` の要素がクラウド等の URL だった（`resolve_local_roots` の `RootError::NotLocal`）。
search-unsupported-in-not-local = 検索フォルダー（in:）にはローカルのフォルダーだけを指定できます: { $root }
# クラウドで除外（`exclude:`）と内容検索を同時に指定した（#1400）。
search-unsupported-cloud-exclude-content = クラウドでは除外パターン（exclude:）と内容検索を同時に使えません
error-overwrite-unsupported = 保存先が上書きに対応していないため、{$name} を上書きできません。別名でコピー／移動するか、宛先の項目を先に削除してください。
# FAT / FAT32 の宛先に 4 GB 以上のファイルを置こうとした（#3375）。
error-file-too-large-for-fs = 「{$name}」は 4 GB 以上のため、{$fs} の宛先には置けません
# 列挙に対応しないシェル名前空間の項目（#1572）。トーストは折り返して読ませる（8 行を超えた分は省略される）ので、省略で消えてよい
# 項目名を後ろに置く（理由が先に読めるようにする）。
error-shell-enum-unsupported = 内容を表示できません: {$name}
# ごみ箱の項目を開こうとした（#1672）。項目名は載せない——渡ってくるのは `$R02NTE6` という
# 内部表現で、それを見せないことが主旨のため。
error-recycle-bin-item-not-openable = ごみ箱の項目は開けません。先に元に戻してください。
error-restore-failed = ごみ箱から戻せなかった項目があります（{$count} 件）。元の場所が失われている可能性があります。
error-recycle-bin-delete-failed = ごみ箱で見つからなかった項目があります（{$count} 件）。ほかのアプリで先に削除された可能性があります。
error-external-open = 外部アプリで開けませんでした（{$scheme}）。対応するアプリがインストールされているか確認してください。
error-elevation-failed = 管理者として起動できませんでした（{$message}）。
error-elevation-untrusted = 管理者として起動できるターミナルが見つかりませんでした。見つかった実行ファイルは管理者以外でも差し替えられる場所にあるため、昇格には使いません。
error-external-open-unavailable = このファイルを開くための URL を取得できませんでした。
# 拡張子を載せない: 次の一手（関連付けを設定する）は拡張子によらず同じで、対象は常に
# カーソル行の 1 件だから（#1886）。
error-edit-action-unavailable = このファイルを編集できるアプリが関連付けられていません。
error-shortcut-target-not-found = ショートカットの参照先が見つかりません: {$path}
error-symlink-target-not-found = シンボリックリンク「{$name}」のリンク先が見つかりません。
error-symlink-target-unreadable = シンボリックリンク「{$name}」のリンク先を確認できませんでした。
error-link-privilege-required = シンボリックリンクの作成には開発者モードの有効化か管理者権限が必要です。
error-hardlink-across-volumes = ハードリンクは元のファイルと同じボリューム内でのみ作成できます。
error-link-replaces-source = リンク先そのものをリンクで置き換えることはできません: {$name}
error-link-replace-kept-aside = リンクでの置き換えが失敗し、既存の「{$name}」を元の名前へ戻せませんでした。既存は「{$kept_as}」という名前で残っています。原因: {$cause}
error-link-replace-kept-aside-link-left = リンクでの置き換えが失敗し、既存の「{$name}」を元の名前へ戻せませんでした。既存は「{$kept_as}」という名前で残っています。元の名前「{$name}」には作成したリンクが残っています（消せなかった理由: {$link_cause}）。このリンクは「元に戻す」で消せます。置き換えを止めた原因: {$cause}
error-link-replace-kept-aside-link-left-no-undo = リンクでの置き換えが失敗し、既存の「{$name}」を元の名前へ戻せませんでした。既存は「{$kept_as}」という名前で残っています。元の名前「{$name}」には作成したリンクが残っています（消せなかった理由: {$link_cause}）。置き換えを止めた原因: {$cause}
error-link-replace-kept-aside-link-maybe-left = リンクでの置き換えが失敗し、既存の「{$name}」を元の名前へ戻せませんでした。既存は「{$kept_as}」という名前で残っています。元の名前「{$name}」には作成したリンクが残っている可能性があります（消せなかった理由: {$link_cause}。残っているかは確認できませんでした）。残っていれば「元に戻す」で消せます。置き換えを止めた原因: {$cause}
error-link-replace-kept-aside-link-maybe-left-no-undo = リンクでの置き換えが失敗し、既存の「{$name}」を元の名前へ戻せませんでした。既存は「{$kept_as}」という名前で残っています。元の名前「{$name}」には作成したリンクが残っている可能性があります（消せなかった理由: {$link_cause}。残っているかは確認できませんでした）。置き換えを止めた原因: {$cause}
error-link-undo-replaced = 元に戻すで、次のリンクは別の項目に置き換わっていたため削除しませんでした: {$replaced}
error-link-undo-held = 元に戻すで、次のリンクは残っているかを確認できなかったため削除せずに残しました。接続が戻ってから、もう一度「元に戻す」を実行すると削除できます: {$held}
error-link-undo-replaced-and-held = 元に戻すで、次のリンクは別の項目に置き換わっていたため削除しませんでした: {$replaced}。次のリンクは残っているかを確認できなかったため削除せずに残しました。接続が戻ってから、もう一度「元に戻す」を実行すると削除できます: {$held}
error-smb-connection = SMB接続エラー: {$message}
error-smb-connection-title = SMB接続エラー
error-smb-auth = 認証に失敗しました: {$server}
error-smb-auth-title = SMB認証エラー
error-smb-timeout = 接続がタイムアウトしました: {$server}
error-smb-timeout-title = SMBタイムアウト
error-network-unreachable = サーバー { $server } に接続できません（応答がありません）。ネットワーク接続とサーバーの電源を確認してください。

# AppError の payload（`{$message}` など）へ差し込む詳細文（#1652）。
#
# payload は本文へ**素のまま**差し込まれる（`error-authentication = 認証エラー: {$message}`、
# `error-search-unsupported = {$message}` に至っては本文まるごと）ので、開発者が書く文言を
# 直書きすると en ロケールでも日本語が出る。ここを通せば payload に残るのは OS／外部由来の
# 翻訳できない文字列（`e.to_string()`、API のエラー JSON）だけになる。
# 縛りは `tests/error_message_i18n_test.rs`。
error-detail-migemo-loader-start-failed = 辞書の読み込みを開始できませんでした
error-detail-not-signed-in = 未認証です
error-detail-token-refresh-failed = トークンのリフレッシュに失敗しました。再ログインしてください。
error-detail-token-refresh-unavailable = トークンを更新するためにサインインサービスへ接続できませんでした。ネットワーク接続を確認してから、もう一度お試しください。（{$message}）
error-detail-no-refresh-token = リフレッシュトークンがありません
error-detail-background-refresh-failed = バックグラウンドリフレッシュ失敗: {$message}
error-detail-browser-launch-failed = ブラウザーの起動に失敗しました
error-detail-auth-timeout = タイムアウト
error-detail-nested-archive-name = 内側アーカイブ名を取得できません: {$path}
error-detail-temp-dir-create-failed = 一時ディレクトリの作成に失敗: {$message}
error-detail-temp-file-create-failed = 一時ファイルの作成に失敗: {$message}
error-detail-nested-archive-extract-failed = 内側アーカイブの展開に失敗: {$message}
error-detail-no-folder-name = フォルダー名がありません
error-detail-archive-write-encrypted = 暗号化されたエントリを含む書庫には書き込めません
error-detail-archive-write-zip64 = 4 GiB を超える、または 65535 件以上の書庫（ZIP64）には書き込めません
error-detail-archive-write-layout = この形式の書庫（自己解凍・分割）には書き込めません
error-detail-archive-write-replace-failed = 書庫を書き換えられませんでした。他のプログラムが使用している可能性があります
error-detail-archive-write-corrupt = 書庫が壊れているため書き込めません: {$message}
error-detail-archive-write-batch-ended = 操作が先に終わったため、書庫への書き込みを完了できませんでした
error-detail-archive-move-into-itself = 書庫自身（またはそれを含むフォルダー）をその書庫の中へは移動できません
error-detail-move-onto-itself = 移動元と移動先が同じです
error-detail-exe-path-unavailable = 実行ファイルのパスを取得できない: {$message}
error-detail-jump-list-update-failed = ジャンプリストの更新に失敗: {$message}
error-detail-job-panicked = ジョブが異常終了しました: {$message}
error-detail-git-status-failed = git status を実行できない
error-detail-shortcut-create-failed = ショートカット作成失敗: {$message}
error-detail-smb-access-denied = アクセス権がありません: {$path}
error-detail-smb-server-unreachable = サーバーに接続できません: {$path}
error-detail-smb-session-disconnected = セッションが切断されました: {$path}
error-detail-smb-share-not-found = 共有名が見つかりません: {$path}
error-detail-smb-network-unreachable = ネットワークに到達できません: {$path}
error-detail-smb-not-authenticated = 共有名が見つからないか、認証されていません: {$path}
error-detail-smb-gen-failure = 接続できませんでした。直前に接続に失敗した接続先へは、しばらく接続できないことがあります（資格情報を指定するか、1 分ほど待ってから再試行してください）: {$path}
error-detail-smb-other = SMBエラー (Win32={$code}): {$path}
error-detail-unexpected-state = 想定外の内部状態になりました（{$detail}）
error-detail-location-mismatch = この場所はここでは扱えません（{$detail}）
error-detail-fs-no-write = この場所は書き込みに対応していません
error-detail-fs-no-read = この場所は読み取りに対応していません
error-detail-fs-no-compress = この場所は圧縮に対応していません
error-detail-fs-no-extract = この場所は展開に対応していません
error-detail-fs-no-links = この場所はリンクの作成に対応していません
error-detail-fs-no-link-over-folder = この場所ではフォルダーをリンクに置き換えられません
error-detail-fs-no-permanent-delete = この場所は完全削除に対応していません
error-detail-fs-no-trash-restore = この場所はごみ箱からの復元に対応していません
error-detail-tags-unavailable = タグを使用できません: {$path}
error-detail-service-not-signed-in = {$service} は未設定または未サインインです
error-detail-archive-provider-missing = このアーカイブを開けるプロバイダーがありません: {$path}
error-detail-archive-entry-not-found = アーカイブ内に見つかりません: {$path}
error-detail-archive-invalid-cab = 有効な CAB ファイルではありません
error-detail-archive-name-collision = {$name} を読み取れません: アーカイブ内の名前が変換後に重複しています
error-detail-archive-unsupported-extension = 対応していない拡張子です: {$ext}
error-detail-archive-unknown-extension = このアーカイブの拡張子を判別できません
error-detail-archive-damaged = アーカイブが壊れているか、読み取れません（{$detail}）
error-detail-archive-source-changed = 圧縮中に {$path} が変更されました
error-detail-source-replaced-during-retry = 再試行中にファイルが別のものに置き換えられました
error-detail-write-incomplete = データを最後まで書き込めませんでした（{$detail}）
error-detail-refuse-overwrite = 既存のファイルを読み取れないか保全できないため、上書きしませんでした: {$path}
error-detail-path-no-parent = パスに親フォルダーがありません
error-detail-path-no-name = パスにファイル名がありません
error-detail-reparse-not-removed = リンク先が空でない可能性があるため、ここではこのリンクを削除しません
error-detail-junction-network = ジャンクションのリンク先にネットワークパスは指定できません
error-detail-compress-encrypt-exclusive = 圧縮と暗号化は同時に設定できません
error-detail-recycle-bin-failed = ごみ箱の操作に失敗しました: {$message}
error-detail-shell-failed = Windows シェルの操作に失敗しました（{$detail}）
error-detail-replace-failed = ファイルを置き換えられませんでした（{$detail}）
error-detail-watch-failed = フォルダーを監視できません: {$path}（{$message}）
error-detail-name-empty = 名前が空です
error-detail-name-forbidden-chars = 使用できない文字が名前に含まれています: {$name}
error-detail-name-control-chars = 制御文字が名前に含まれています: {$name}
error-detail-name-trailing = 名前の末尾を空白やピリオドにはできません: {$name}
error-detail-name-reserved = この名前は Windows で予約されています: {$name}
error-detail-folder-path-empty = フォルダーのパスが空です
error-detail-folder-path-control-chars = 制御文字がフォルダーのパスに含まれています: {$path}
error-detail-folder-path-slash = フォルダーのパスにスラッシュ (/) は使用できません: {$path}
error-detail-folder-path-component = パスの {$part} の部分が無効です: {$reason}
error-detail-migemo-no-entries = Migemo 辞書に項目がありません: {$path}
error-detail-migemo-too-large = Migemo 辞書が大きすぎるため読み込みません（{$limit} MB 超）: {$path}
error-detail-remote-edit-snapshot-unreadable = 書き戻すコピーを読み直せませんでした
error-detail-upload-cancelled = アップロードをキャンセルしました
error-detail-upload-interrupted = アップロードが途中で終了しました ({$detail})
error-detail-client-start-failed = 接続の準備ができませんでした ({$detail})
error-detail-server-response-invalid = サーバーの応答を解釈できませんでした ({$detail})
error-detail-server-operation-failed = サーバーが失敗を返しました ({$detail})
error-detail-connection-failed = 接続に失敗しました ({$detail})
error-detail-credentials-rejected = サーバーがサインイン情報を拒否しました。この接続に入力した内容を確認してください ({$detail})
error-detail-proxy-auth-required = このコンピューターとサーバーの間にあるプロキシが認証を求めています ({$detail})
error-detail-credentials-unusable = この接続には使用できるサインイン情報がありません。接続を編集して入力してください
error-detail-username-required = ユーザー名が必要です。この接続の設定で入力してください
error-detail-connect-timeout = {$host} への接続がタイムアウトしました。ホスト名、ポート、ネットワークを確認してください
error-detail-server-timeout = サーバーが時間内に応答しませんでした
error-detail-host-not-resolved = ホスト名を解決できませんでした: {$host}。この接続の設定を確認してください
error-detail-tls-failed = 安全な接続に失敗しました。サーバーの証明書が信頼されていない可能性があります ({$detail})
error-detail-private-key-load-failed = 秘密鍵を読み込めませんでした。ファイルとパスフレーズを確認してください: {$message}
error-detail-ssh-agent-unavailable = 使用できる SSH エージェントがありません。Pageant などの SSH エージェントを起動してください ({$detail})
error-detail-ssh-agent-list-failed = SSH エージェントから鍵を読み取れませんでした: {$message}
error-detail-ssh-agent-empty = SSH エージェントに鍵がありません。ssh-add で追加してください
error-detail-ssh-agent-sign-failed = SSH エージェントが鍵 {$name} で署名できませんでした: {$message}
error-detail-ssh-agent-keys-rejected = サーバーが SSH エージェントの鍵をすべて拒否しました (試行: {$count} 個)
error-detail-ssh-agent-timeout = SSH エージェントが応答しませんでした。起動していてロックされていないことを確認してください
error-detail-host-key-unknown = このサーバーのホスト鍵はまだ信頼されていません: {$fingerprint}
error-detail-host-key-mismatch = このサーバーのホスト鍵が変わりました。接続が傍受されている可能性があります。保存済み: {$stored}。提示された鍵: {$presented}
error-detail-timestamp-out-of-range = サーバーはこの日時を保存できません
error-detail-fs-no-set-time = この場所では更新日時を変更できません
error-detail-existence-unconfirmed = {$parent} の一部を読み取れないため、{$path} が存在するかどうかを確認できませんでした
error-detail-copy-onto-itself = {$path} をそれ自体へコピーまたは移動することはできません
error-detail-copy-into-itself = {$path} をその内側へコピーまたは移動することはできません
error-detail-not-a-file = この場所はファイルではないため読み取れません
error-detail-folder-not-empty = フォルダーが空ではありません: {$path}
error-detail-s3-clock-skew = このコンピューターの時計がずれているため、サーバーが要求を拒否しました。時計を合わせてください ({$detail})
error-detail-s3-wrong-region = サーバーがこの接続のリージョンを拒否しました。リージョンを確認してください ({$detail})
error-detail-s3-bucket-elsewhere = バケットは別のリージョンにあります。この接続のエンドポイントとリージョンを確認してください ({$detail})
error-detail-s3-object-and-prefix = {$path} は S3 上でオブジェクトとフォルダーの両方として存在します。コピー、移動、削除の前にどちらかの名前を変更してください
error-detail-s3-no-bucket-ops = ここではバケット自体の作成、削除、名前変更、移動、書き込みはできません。バケットの管理には AWS コンソールまたは CLI を使用してください
error-detail-seafile-no-library-ops = ここではライブラリを作成、削除、名前変更、移動できません。Seafile の Web 画面で管理してください
error-detail-seafile-colon-name = コロン (:) を含む名前は Seafile ではコピーまたは移動できません
error-detail-seafile-quota = Seafile のストレージ容量を超えています ({$detail})
error-detail-landed-remains-delete = 既存の項目を削除できなかったため、転送した項目はサーバー上に {$name} として残っています: {$cause}
error-detail-landed-remains-rename = 指定の名前に変更できなかったため、項目はサーバー上に {$name} として残っています: {$cause}
error-detail-webdav-redirected = サーバーが要求をリダイレクトしました。フォルダーの末尾のスラッシュ、またはこの接続のベース URL とスキームを確認してください ({$detail})
error-detail-device-failed = デバイスが操作を完了しませんでした ({$detail})
error-detail-device-item-unreadable = デバイス上の項目を読み取れませんでした。デバイスのロックが解除されていることを確認してください ({$detail})
error-detail-running-instance-unreachable = 起動中の NextFiler ウィンドウと通信できませんでした
error-detail-update-check-failed = 更新の確認に失敗しました ({$detail})
error-detail-upload-failed = アップロードに失敗しました（{$detail}）
error-detail-download-failed = ダウンロードに失敗しました（{$detail}）
error-detail-invalid-timestamp = この場所にはこの日時を設定できません
error-detail-cloud-no-web-url = この項目には Web アドレスがありません
error-detail-cloud-not-web-url = Web アドレスではありません: {$url}
error-detail-restore-parent-not-restored = {$name} を復元できません: 先に親フォルダーを復元してください
error-detail-restore-parent-moved = {$name} を復元できません: 元のフォルダーが移動されています
error-detail-restore-failed = {$name} を復元できません（{$detail}）
error-detail-restore-in-progress = 復元はまだ完了していません。しばらくしてから確認してください: {$path}
error-detail-graph-name-has-slash = {$service} では名前にスラッシュ (/) を含む項目を扱えません: {$name}
error-detail-graph-cross-drive = ドライブをまたぐコピーと移動には対応していません
error-detail-graph-no-write-at-root = ドライブのルートにはファイルを書き込めません
error-detail-graph-search-needs-term = 検索語または検索する内容を入力してください
error-detail-graph-drive-not-found = ドライブが見つかりません: {$name}
error-detail-token-file-unreadable = 保存されたサインイン情報を読み取れませんでした。もう一度サインインしてください（{$message}）
error-detail-credential-encrypt-failed = 資格情報を暗号化できませんでした: {$message}
error-detail-credential-decrypt-failed = 保存された資格情報を復号できませんでした: {$message}
error-detail-mega-credentials-rejected = MEGA がメールアドレス、パスワード、または 2 要素認証コードを拒否しました
error-detail-mega-storage-quota = MEGA のストレージ容量を超えています。空き容量を増やすかプランを変更してください（{$detail}）
error-detail-mega-transfer-quota = MEGA の転送量の上限を超えています（{$detail}）
error-detail-mega-transfer-quota-wait = MEGA の転送量の上限を超えています。{$seconds} 秒後にもう一度お試しください（{$detail}）
error-detail-mega-blocked = リソースまたはアカウントが MEGA によってブロックされています（{$detail}）
error-detail-mega-integrity = データの整合性を確認できませんでした（{$detail}）
error-detail-mega-proof-of-work = MEGA が要求する作業証明を完了できませんでした。しばらくしてからもう一度お試しください
error-detail-mega-node-undecryptable = この項目を復号できませんでした（ノード {$node}）
error-detail-mega-no-rubbish-bin = このアカウントにはごみ箱がありません
error-detail-mega-landed-rename-failed = 転送した項目はサーバーに残っていますが（ノード {$node}）、名前の変更に失敗しました: {$cause}
error-detail-mega-landed-trash-failed = 転送した項目はサーバーにありますが、既存のファイル（ノード {$node}）をごみ箱へ移動できませんでした: {$cause}
error-detail-path-not-folder = フォルダーではありません: {$path}
error-detail-fs-no-set-attributes = この場所ではファイル属性を変更できません
error-detail-name-dots = {$name} は名前に使用できません
error-detail-sign-in-failed = サインインに失敗しました（{$detail}）
error-detail-tenant-id-invalid = {$key} の Microsoft テナント ID が正しくありません。テナント ID（GUID）、ドメイン名、または common / organizations / consumers を設定してください。
error-detail-not-a-file-write = この場所はファイルではないため書き込めません
error-detail-mega-session-invalid = 保存された MEGA のセッションを使用できません。もう一度サインインしてください（{$detail}）

# Dialogs
confirmation-title = 確認
exit-confirmation-message = 終了しますか？
confirmation-delete-single = "{$name}" を削除してもよろしいですか？
confirmation-delete-multiple = 以下の {$count} 件を削除してもよろしいですか？
# 完全削除（#862）。ごみ箱を経由しないため取り消せないことを明示する。
confirmation-title-delete-permanent = 完全に削除
confirmation-delete-permanent-single = "{$name}" をごみ箱に移さず完全に削除します。この操作は元に戻せません。
confirmation-delete-permanent-multiple = 以下の {$count} 件をごみ箱に移さず完全に削除します。この操作は元に戻せません。
# 条件付き削除（#2240）。削除確認の設定に関わらず常に出す。
confirmation-delete-filtered = { $count } 個のファイルをごみ箱へ移動します（保存したフィルター「{ $name }」: { $query } に一致）。フォルダーは削除しません。{ $skipped ->
    [0] {""}
   *[other] { " " }読み取れなかったフォルダーとリンク { $skipped } か所は対象に含めていません。
}
# 一覧の桁あふれ（#2240）。対象一覧を切り詰めたとき、末尾の行として足す。
confirmation-delete-more = …ほか {$count} 件
confirmation-overwrite-title = 上書き確認
confirmation-overwrite-message =
    コピー先には "{$name}" が既に存在します。
    どちらを残すか選んでください。
confirmation-overwrite-source = コピー元
confirmation-overwrite-dest = コピー先（既存）
confirmation-overwrite-section-named = {$label}: {$name}
confirmation-overwrite-size = サイズ: {$value}
confirmation-overwrite-modified = 更新日時: {$value}
confirmation-overwrite-marker-newer = 新しい
confirmation-overwrite-marker-larger = 大きい
confirmation-overwrite-marked = {$text}（{$marker}）
confirmation-overwrite-apply-to-all = 以降の同名ファイルにも適用する
confirmation-overwrite-overwrite = 上書き(&O)
confirmation-overwrite-skip = スキップ(&S)
confirmation-overwrite-keep-both = 両方残す(&B)
label-overwrite-button = 上書きボタン
label-skip-button = スキップボタン

progress-dialog-title-default = ファイル操作
progress-dialog-cancelling = キャンセル処理中...
# 進捗ダイアログの転送速度・残り時間（#904）。速度は総バイト量が分かる転送でのみ出す。
progress-speed = {$size}/秒
progress-eta = 残り {$time}
progress-rate-line = {$speed}　{$eta}
duration-hours-minutes = 約 {$hours} 時間 {$minutes} 分
duration-minutes = 約 {$minutes} 分
duration-minutes-seconds = 約 {$minutes} 分 {$seconds} 秒
duration-seconds = 約 {$seconds} 秒
# 総バイト数の走査中に速度の代わりに出す（#1234）。
progress-calculating-size = サイズを計算中...
# 条件付きの転送が対象を集めている間、速度の代わりに出す（#2577）。
progress-collecting-items = 対象を集めています…（{ $found } 件）
# 運ぶ前と後に、タグの付いたファイルが在るかを調べている間、速度の代わりに出す（#3484）。
progress-checking-tags = タグの付いたファイルを確認しています…（{ $done } / { $total } 件）
progress-operation-copy = コピー中...
progress-operation-move = 移動中...
# 保持フィルターのマスク付き転送（#2229）。進捗ダイアログの動詞（`$operation`）にマスクを添える。
progress-operation-masked = {$operation}（マスク {$mask}）
progress-operation-lift = 引き上げ中...
progress-operation-delete = 削除中...
progress-operation-delete-permanent = 完全に削除中...
progress-operation-filtered-delete-scan = 削除の対象を確認中...
progress-operation-shortcut = ショートカット作成中...
progress-operation-link = リンクを作成中...
progress-operation-unblock = ブロックを解除中...
# ショートカットの既定ファイル名の接尾辞（Explorer 準拠。「<元名> - ショートカット.lnk」）。
shortcut-name-suffix = {" "}- ショートカット
# 右ボタンドラッグのドロップ時メニュー（#590, Explorer 準拠）。
drag-menu-copy = ここにコピー
drag-menu-move = ここに移動
drag-menu-shortcut = ショートカットをここに作成
drag-menu-cancel = キャンセル
progress-operation-undo = 取り消し中...
progress-operation-redo = やり直し中...
progress-operation-batch-rename = 一括リネーム中...
progress-operation-create-dir = フォルダー作成中...
progress-operation-bulk-create = ファイル一括作成中...
progress-operation-create-file = ファイル作成中...
progress-operation-create-from-template = テンプレートから作成中...
progress-operation-paste-as-file = クリップボードからファイルを作成中...
progress-operation-rename = 名前変更中...
progress-operation-compress = 圧縮中...
progress-operation-extract = 展開中...
progress-operation-split = 分割中...
progress-operation-join = 結合中...
progress-operation-restore-all = すべて復元中...
# ジョブ一覧（#2019）が読む対象の要約（#2018）。進捗ダイアログには出さない。
op-target-many = { $name } ほか { $count } 件
op-target-to-dest = { $target } → { $dest }

# 一括リネームダイアログ（#935・親 #43）
batch-rename-title = 一括リネーム
batch-rename-preset-label = プリセット:
batch-rename-preset-save = 保存
batch-rename-preset-delete = 削除
batch-rename-preset-overwrite-confirm = プリセット「{ $name }」は既にあります。上書きしますか?
batch-rename-preset-delete-confirm = プリセット「{ $name }」を削除しますか?
# 名前テンプレートから大文字小文字までを固定順で同時に掛ける合成モデル（#1386）
batch-rename-name-label = 名前:
batch-rename-search-label = 検索:
batch-rename-replace-label = 置換:
# 連番（#937 / #1386）。{counter} トークンの既定値
batch-rename-counter-label = 連番:
batch-rename-seq-start = 開始:
batch-rename-seq-step = 増分:
batch-rename-seq-width = 桁数:
# 既存数値の桁揃え（#937 / #1386）
batch-rename-pad-label = 桁揃え:
batch-rename-pad-enable = 数値の桁を揃える
batch-rename-pad-auto = 自動（最大桁に合わせる）
batch-rename-pad-target = 対象:
batch-rename-pad-target-all = すべて
batch-rename-pad-target-first = 先頭
batch-rename-pad-target-last = 末尾
batch-rename-pad-target-nth = n 番目
# 大文字小文字変換（#938）。英語版はラジオの文言自体を変換後の見た目（UPPERCASE / lowercase /
# Title Case）にしているが、日本語には大小の別が無いのでそれができない。説明的な文言を使う。
batch-rename-case-label = 変換:
batch-rename-case-none = 変更しない
batch-rename-case-upper = すべて大文字
batch-rename-case-lower = すべて小文字
batch-rename-case-title = タイトルケース
batch-rename-include-extension = 拡張子も対象にする
# 名前テンプレートが元の名前を使わない（連番だけ等）ときは拡張子が消えるので、文言で明示する（#937 / #1386）。
batch-rename-replace-extension = 拡張子も置き換える
# 検索モード（#936）
batch-rename-mode-label = モード:
batch-rename-mode-fixed = 固定文字列(&P)
batch-rename-mode-wildcard = ワイルドカード(&W)
batch-rename-mode-regex = 正規表現(&X)
batch-rename-ignore-case = 大文字小文字を区別しない
batch-rename-invalid-pattern = 検索パターンが不正です: {$detail}
batch-rename-col-old = 対象名
batch-rename-col-new = 新しい名前
batch-rename-col-status = 状態
batch-rename-status-ok = 変更
batch-rename-status-unchanged = 変更なし
batch-rename-status-duplicate = 名前が重複
batch-rename-status-exists = 既存と衝突
batch-rename-status-invalid = 無効な名前
batch-rename-status-pending = 読み込み中
batch-rename-status-missing = 値なし（スキップ）
batch-rename-summary = 変更 {$changed} 件 / 衝突 {$conflicts} 件
batch-rename-summary-with-skipped = 変更 {$changed} 件 / スキップ {$skipped} 件 / 衝突 {$conflicts} 件
batch-rename-summary-loading = 読み込み中…
batch-rename-invalid-date-format = 日時の書式が不正です: {$format}
batch-rename-invalid-token = トークンの書式が不正です: {$token}
batch-rename-insert-metadata = 差し込み(&M)...
# 名前行のボタン。置換行の (&M) と別のアクセスキーにする。
batch-rename-insert-metadata-name = 差し込み(&N)...
batch-rename-token-name = 元の名前
batch-rename-token-name-part = 元の名前の一部（1〜8 文字目）
batch-rename-token-ext = 拡張子
batch-rename-token-counter = 連番
batch-rename-token-counter-hex = 連番（16 進）
batch-rename-token-taken = 撮影日時
batch-rename-token-taken-ymdhm = 撮影日時（年-月-日_時分）
batch-rename-token-width = 幅
batch-rename-token-height = 高さ
batch-rename-token-title = タイトル
batch-rename-token-artist = アーティスト
batch-rename-token-album = アルバム
batch-rename-token-pages = ページ数
batch-rename-token-created = 作成日時
batch-rename-token-created-ymd = 作成日（年-月-日）
batch-rename-token-modified = 更新日時
batch-rename-token-modified-ymd = 更新日（年-月-日）
batch-rename-token-parent = 親フォルダー名
batch-rename-token-grandparent = その上のフォルダー名
batch-rename-execute = 実行(&R)
batch-rename-cancel = キャンセル
progress-remaining-jobs = {" "}（残り {$count} 件）
progress-operation-verifying = { $operation }（検証中）
# サブツリーへのビュー設定一括適用（#485・Dolphin ApplyViewPropsJob 相当）
progress-operation-apply-viewprops = ビュー設定を適用中...
apply-viewprops-progress = {$count} 個のフォルダーを処理中...
# ブロックの解除（Zone.Identifier 削除）ジョブが対象を集めている間の進捗（#1373）。
unblock-progress-collecting = 対象を集めています... ({$count} 件)
menu-view-apply-viewprops = このフォルダー以下すべてに表示設定を適用(&S)
confirm-apply-viewprops-title = 表示設定の一括適用
confirm-apply-viewprops-message = このフォルダー以下のすべてのサブフォルダーに、現在の表示設定（表示モード・ソート・列・隠しファイル）を適用します。各サブフォルダーの個別設定は上書きされます。よろしいですか？
# ブロックの解除の確認。選択にフォルダーが含まれるときだけ出す（#1373）
confirm-unblock-title = ブロックの解除
confirm-unblock-message = 選択した {$count} 件から Mark of the Web（Zone.Identifier）を取り除きます。フォルダーは配下をすべて再帰的に処理し、中のファイルとサブフォルダーもブロックが解除されます（ジャンクションやシンボリックリンクの中には入りません）。続行しますか？
confirm-edit-many-title = 複数のファイルを編集
confirm-edit-many-message = { $count } 件のファイルをエディターで開きます。よろしいですか？
confirm-remote-edit-upload-title = 変更を書き戻す
confirm-remote-edit-upload-message = 「{ $name }」の変更を { $location } へ書き戻します（上書き）。よろしいですか？
confirm-remote-edit-upload-message-here = 「{ $name }」の変更を元の場所へ書き戻します（上書き）。よろしいですか？
confirm-user-command-many-title = 外部コマンドの繰り返し実行
confirm-user-command-many-message = { $count } 個のプロセスを起動します。よろしいですか？

# フォルダー個別の表示設定を捨てて既定へ戻す（#1492・一括適用の逆向き）
menu-view-reset-props = このフォルダーの表示設定を既定に戻す(&D)
toast-view-props-reset = このフォルダーの表示設定を既定に戻しました
toast-view-props-none = このフォルダーには個別の表示設定がありません
toast-view-props-reset-failed = 表示設定を既定に戻せませんでした（設定を保存できません）

# Errors and generic labels
error-title-with-op = {$opname} - エラー
op-unknown = 操作({$op_type})
error-dialog-show-failed = ダイアログの表示に失敗しました: {$message}
error-property-change-title = 属性変更エラー
error-failed-to-create = {$name}の作成に失敗しました: {$message}
error-get-module-handle-failed = GetModuleHandleWに失敗しました: {$message}
error-load-cursor-failed = LoadCursorWに失敗しました: {$message}
error-load-icon-failed = LoadIconWに失敗しました: {$message}
error-create-window-failed = CreateWindowExWに失敗しました: {$message}
label-ok-button = OKボタン
label-cancel-button = キャンセルボタン
label-edit-control = Editコントロール
label-datetime-picker = DateTimePicker
label-checkbox = チェックボックス

# ステータスバー検索
status-search = 検索: {$query}
# 検索中だけの操作（#2293）: 一致方式・マークサーチのトグルで検索中の表示にタグを差し込む。
status-search-tagged = 検索 [{$tags}]: {$query}
status-search-tag-substring = 部分一致
status-search-tag-marked = マークのみ
status-search-tag-separator = ・

# ディレクトリのファイルサイズ表示
file-size-dir = <DIR>

# List View Columns
label-col-name = 名前
label-col-size = サイズ
label-col-type = 種類
label-col-modified = 更新日時
label-col-created = 作成日時
label-col-status = 状態
label-col-zone = ゾーン
label-col-tags = タグ
label-col-date-taken = 撮影日時
label-col-dimensions = 画像サイズ
label-col-title = タイトル
label-col-artist = アーティスト
label-col-album = アルバム
label-col-pages = ページ数
label-col-location = 場所

# クラウド同期状態の値（System.StorageProviderState）
sync-status-online-only = オンライン時に使用可能
sync-status-available = このデバイスで使用可能
sync-status-always-available = このデバイスで常に使用可能
sync-status-pending = 同期保留中
sync-status-excluded = 除外 (非同期)

# Zone.Identifier（Mark of the Web）の URL セキュリティゾーン（#1373）
zone-local-machine = ローカル コンピューター
zone-intranet = ローカル イントラネット
zone-trusted = 信頼済みサイト
zone-internet = インターネット
zone-restricted = 制限付きサイト
zone-unknown = 不明なゾーン

# マウスジェスチャの軌跡チップ（#1436）。割り当てコマンドの見出しと、未割り当てのときの値。
gesture-tip-command = コマンド
gesture-tip-unassigned = （未割り当て）

# アイテム状態オーバーレイ（#479）。インフォチップの見出しと、バッジ 1 個ぶんの意味。
overlay-tip-label = 状態
overlay-state-modified = 変更あり
overlay-state-added = 追加
overlay-state-removed = 削除
overlay-state-conflict = 衝突
overlay-state-untracked = 未追跡

# New internal errors
error-serialize-failed = シリアライズに失敗しました。
error-mutex-poison-history = 履歴の共有データ(Mutex)が破損しています。
error-mutex-poison-registered = 登録フォルダーの共有データ(Mutex)が破損しています。

# シングルインスタンス IPC の転送失敗ダイアログ（#487）
ipc-forward-failed-title = NextFiler
ipc-forward-failed-message = 起動中の NextFiler にリクエストを送信できませんでした。

# #3418: window title when the user data folder is overridden (shows the folder).
window-title-separate-user-data = { $app } — 利用者データ: { $path }
# #3418: a second launch of the same executable folder on another user data folder stops.
exe-folder-in-use-message = このフォルダーの NextFiler が、別の利用者データのフォルダーで既に動いています。先にそちらを閉じるか、別のフォルダーに置いた NextFiler から起動してください。

# SharePoint login error dialogs
error-sp-login-title = SharePointログインエラー

# OneDrive login error dialogs
error-odp-login-title = OneDrive (個人) ログインエラー

# OneDrive Personal status bar
status-odp-connected = OneDrive (個人): {$user}
status-odp-connected-anonymous = OneDrive (個人): 接続済み

# Google Drive ログインエラーダイアログ
error-gd-login-title = Google Drive ログインエラー

# Google Drive ステータスバー
status-gd-connected = Google Drive: {$user}
status-gd-connected-anonymous = Google Drive: 接続済み

# Dropbox ログインエラーダイアログ
error-dropbox-login-title = Dropbox ログインエラー

# Dropbox ステータスバー
status-dropbox-connected = Dropbox: {$user}
status-dropbox-connected-anonymous = Dropbox: 接続済み

# Box ログインエラーダイアログ
error-box-login-title = Box ログインエラー
error-pcloud-login-title = pCloud ログインエラー

# Box ステータスバー
status-box-connected = Box: {$user}
status-box-connected-anonymous = Box: 接続済み

# pCloud ステータスバー
status-pcloud-connected = pCloud: {$user}
status-pcloud-connected-anonymous = pCloud: 接続済み

# SMB接続ダイアログ
menu-smb-connect = SMB共有に接続(&S)...
smb-connect-dialog-title = SMB共有フォルダーへの接続
smb-connect-dialog-server = サーバー:
smb-connect-dialog-share = 共有名:
smb-connect-dialog-use-credentials = 認証情報を指定する
smb-connect-dialog-username = ユーザー名:
smb-connect-dialog-password = パスワード:
smb-connect-dialog-domain = ドメイン:
smb-connect-dialog-save-credentials = 認証情報を保存する
smb-connect-dialog-connect = 接続
smb-connect-dialog-error-empty-server = サーバー名を入力してください
smb-connect-dialog-error-empty-share = 共有名を入力してください
smb-connect-dialog-error-empty-username = ユーザー名を入力してください
smb-connect-dialog-error-empty-password = パスワードを入力してください
smb-connect-dialog-error-connect-failed = 接続に失敗しました: { $message }

# SFTP 接続ダイアログ
sftp-connect-dialog-title = SFTP サーバーへ接続
sftp-connect-dialog-host = ホスト:
sftp-connect-dialog-port = ポート:
sftp-connect-dialog-user = ユーザー名:
sftp-connect-dialog-auth-method = 認証方式:
sftp-connect-dialog-auth-password = パスワード
sftp-connect-dialog-auth-key = 秘密鍵ファイル
sftp-connect-dialog-auth-agent = SSH エージェント
sftp-connect-dialog-password = パスワード:
sftp-connect-dialog-key-file = 秘密鍵:
sftp-connect-dialog-passphrase = パスフレーズ:
sftp-connect-dialog-save-credentials = 資格情報を保存する
sftp-connect-dialog-connect = 接続
sftp-connect-dialog-error-empty-host = ホスト名を入力してください
sftp-connect-dialog-error-invalid-port = 有効なポート番号 (1-65535) を入力してください
sftp-connect-dialog-error-empty-user = ユーザー名を入力してください
sftp-connect-dialog-error-empty-password = パスワードを入力してください
sftp-connect-dialog-error-empty-key = 秘密鍵ファイルを選択してください
menu-sftp-connect = SFTP サーバーへ接続(&F)...
sftp-tofu-title = SFTP ホスト鍵の確認
sftp-tofu-unknown-host = ホスト '{ $host }' の真正性を確認できません。
    鍵のフィンガープリント: { $fingerprint }
    接続を続行してもよろしいですか？
sftp-tofu-mismatch = 警告: ホスト '{ $host }' の鍵が変更されています。
    中間者攻撃の可能性があります。
    記録済み: { $stored }
    提示:     { $fingerprint }
    新しい鍵を信頼して続行しますか？
# 「未登録のホスト／証明書」の確認（SFTP・FTPS・WebDAV）に、保存済みの信頼記録を読めなかった
# とき、または読めなかった記録の退避が残っているあいだだけ付け足す（#2875）。
tofu-trust-store-preserved = 注意: 読めなかった信頼記録を別のファイルへ退避しています。退避先にしか記録の無いサーバーは初回接続として扱うため、以前信頼したサーバーなら鍵が変わっていても検出できません。
    退避先: { $path }
    このファイルを削除するまで、この注意を表示します。
tofu-trust-store-not-writable = 注意: 保存済みの信頼記録を読めなかったため、このセッションではすべてのサーバーを初回接続として扱っています。以前信頼したサーバーなら、鍵が変わっていても検出できません。
    ファイルには手を付けていません。このセッションで信頼しても保存されません。
tofu-host-key-not-saved = ホスト鍵を保存できませんでした: { $message }

    このセッションの間だけ信頼して接続を続けます。NextFiler を再起動した後は、もう一度確認を求めます。
tofu-cert-not-saved = 証明書を保存できませんでした: { $message }

    このセッションの間だけ信頼して接続を続けます。NextFiler を再起動した後は、もう一度確認を求めます。
tofu-cert-accepted-by-windows-not-saved = 証明書を記録できませんでした: { $message }

    この証明書は Windows で検証できるため、記録が無くても接続できます。今回の指紋はこのセッションの間だけ保持され、NextFiler を再起動した後の比較には使われません。
tofu-cert-self-signed = 自己署名
tofu-cert-name-unknown = （不明）
sftp-connect-error-title = SFTP 接続エラー
sftp-connect-error-failed = 接続に失敗しました: { $message }

# WebDAV 接続ダイアログ
webdav-connect-dialog-title = WebDAV サーバーへ接続
webdav-connect-dialog-host = ホスト:
webdav-connect-dialog-port = ポート:
webdav-connect-dialog-path = ベースパス:
webdav-connect-dialog-user = ユーザー名:
webdav-connect-dialog-password = パスワード:
webdav-connect-dialog-anonymous = 認証なしで接続する
webdav-connect-dialog-use-tls = HTTPS を使う (推奨)
webdav-connect-dialog-plain-warning = ⚠ 平文 HTTP は暗号化されません
webdav-connect-dialog-save-credentials = 資格情報を保存する
webdav-connect-dialog-connect = 接続
webdav-connect-dialog-error-empty-host = ホスト名を入力してください
webdav-connect-dialog-error-invalid-port = 有効なポート番号 (1-65535) を入力してください
webdav-connect-dialog-error-empty-user = ユーザー名を入力してください (または「認証なしで接続する」を選んでください)
webdav-connect-dialog-error-empty-password = パスワードを入力してください
menu-webdav-connect = WebDAV サーバーへ接続(&W)...
webdav-tofu-title = WebDAV サーバー証明書の確認
webdav-tofu-unknown-cert = サーバー '{ $host }' の証明書を、このホスト名用として Windows で検証できません。まだ信頼されていません。
    対象: { $subject }
    発行者: { $issuer }
    証明書のフィンガープリント: { $fingerprint }
    この証明書を信頼して接続を続けますか?
webdav-tofu-mismatch = 警告: サーバー '{ $host }' の証明書が変更されています!
    中間者攻撃の可能性があります。新しい証明書は、このホスト名用として Windows で検証できません。
    対象: { $subject }
    発行者: { $issuer }
    記録済み: { $stored }
    提示された: { $fingerprint }
    新しい証明書を信頼して接続を続けますか?
webdav-connect-error-title = WebDAV 接続エラー
webdav-connect-error-failed = 接続に失敗しました: { $message }

# FTP / FTPS 接続ダイアログ
ftp-connect-dialog-title = FTP サーバーへ接続
ftp-connect-dialog-host = ホスト:
ftp-connect-dialog-port = ポート:
ftp-connect-dialog-user = ユーザー名:
ftp-connect-dialog-password = パスワード:
ftp-connect-dialog-anonymous = 匿名接続 (anonymous)
ftp-connect-dialog-use-tls = FTPS (TLS) を使う（推奨）
ftp-connect-dialog-plain-warning = ⚠ 平文 FTP は通信が暗号化されません
ftp-connect-dialog-save-credentials = 資格情報を保存する
ftp-connect-dialog-connect = 接続
ftp-connect-dialog-error-empty-host = ホスト名を入力してください
ftp-connect-dialog-error-invalid-port = 有効なポート番号 (1-65535) を入力してください
ftp-connect-dialog-error-empty-user = ユーザー名を入力してください（または匿名接続を選択してください）
ftp-connect-dialog-error-empty-password = パスワードを入力してください
menu-ftp-connect = FTP サーバーへ接続(&T)...
ftp-tofu-title = FTPS サーバー証明書の確認
ftp-tofu-unknown-cert = サーバー '{ $host }' の証明書を、このホスト名用として Windows で検証できません。まだ信頼されていません。
    対象: { $subject }
    発行者: { $issuer }
    証明書のフィンガープリント: { $fingerprint }
    この証明書を信頼して接続を続行しますか？
ftp-tofu-mismatch = 警告: サーバー '{ $host }' の証明書が変更されています。
    中間者攻撃の可能性があります。新しい証明書は、このホスト名用として Windows で検証できません。
    対象: { $subject }
    発行者: { $issuer }
    記録済み: { $stored }
    提示:     { $fingerprint }
    新しい証明書を信頼して続行しますか？
ftp-connect-error-title = FTP 接続エラー
ftp-connect-error-failed = 接続に失敗しました: { $message }

# SMB接続管理ダイアログ
menu-smb-connections = 接続済みSMB共有の管理(&A)...
smb-connections-dialog-title = SMB共有の管理
smb-connections-dialog-col-server = サーバー
smb-connections-dialog-col-share = 共有名
smb-connections-dialog-col-status = 状態
smb-connections-dialog-status-connected = 接続中
smb-connections-dialog-status-disconnected = 切断
smb-connections-dialog-btn-new = 新しい接続...
smb-connections-dialog-btn-reconnect = 再接続
smb-connections-dialog-btn-remove = 切断・削除
smb-connections-dialog-error-reconnect-failed = 再接続に失敗しました: { $message }
smb-connections-dialog-error-remove-failed = 削除に失敗しました: { $message }
unc-path-missing-share-title = パスが不正です
unc-path-missing-share = 共有名を含めて入力してください（例: \\server\share）
unc-connect-failed = SMB接続に失敗しました: { $message }

# 設定ダイアログ
dialog-settings-title = 設定
settings-apply = 適用
settings-apply-failed = 設定を保存できませんでした: {$message}
dialog-settings-category-general = 全般
dialog-settings-category-language = 言語
dialog-settings-category-view = 表示
dialog-settings-category-filter = フィルター
dialog-settings-category-find = 検索
dialog-settings-category-movement = 移動
dialog-settings-category-mark = マーク
dialog-settings-category-jobs = ジョブ
dialog-settings-category-external-apps = 外部アプリ
dialog-settings-category-customize = カスタマイズ
dialog-settings-category-layout = レイアウト
dialog-settings-category-list = 一覧
dialog-settings-category-appearance = 外観
dialog-settings-category-theme = テーマ
dialog-settings-category-font = フォント
dialog-settings-category-bookmarks = 登録フォルダー
dialog-settings-category-google-drive = Google Drive
settings-google-drive-description = ご自身の Google Cloud プロジェクトで発行したデスクトップアプリ用 OAuth クライアントの client_id / client_secret を登録してください。
settings-google-drive-client-id-label = client_id
settings-google-drive-client-secret-label = client_secret
settings-google-drive-export-description = Google ドキュメント等は Drive 上にしか実体が無いため、ほかの場所へコピーするときは選んだ形式へ変換して書き出します。CSV / TSV は先頭のシートだけになります。
settings-google-drive-export-document-label = ドキュメント
settings-google-drive-export-spreadsheet-label = スプレッドシート
settings-google-drive-export-presentation-label = スライド
settings-google-drive-export-drawing-label = 図形描画
dialog-settings-category-box = Box
settings-box-description = ご自身の Box Developer Console で作成した OAuth 2.0 アプリの client_id / client_secret を登録してください。リダイレクト URI に http://localhost:48485 を追加してください（ポートまで完全一致が必要です）。
settings-box-client-id-label = client_id
settings-box-client-secret-label = client_secret
dialog-settings-category-cloud = ネットワーク
dialog-settings-category-cloud-general = サービス
settings-cloud-description = 各クラウドサービスの有効/無効を切り替えます。無効にしたサービスは左ペインのツリーから非表示になります。
settings-language-label = 言語
# このカタログの言語の、その言語での名前。［言語］パネルに並ぶ。1 行で書く（`i18n::self_name` はカタログを
# 解析せずに行を読む）。
language-self-name = 日本語
settings-display-dual-pane = デュアルペイン表示
settings-display-tree-view = ツリービュー表示
settings-display-tree-sections = フォルダーツリーに表示する項目
settings-display-toolbar = ツールバーを表示する
settings-display-status-bar = ステータスバーを表示する
settings-display-dim-inactive-pane = 非アクティブペインを減光する
settings-display-alternating-rows = 詳細表示で 1 行おきに背景色を変える
settings-display-natural-sort = ファイル名の連番を数値として比較する（自然順）
settings-display-filter-clear-on-go-up = 即時フィルター中の「上へ」でまずフィルターを解除する
settings-display-auto-fit-columns = 詳細表示の全列を常に内容の幅に合わせる
settings-display-auto-hide-columns = ペインの幅が足りないときは優先度の低い列から自動で隠す
settings-display-preview-advance-across-folders = プレビューの送りを隣のフォルダーへ続ける
settings-display-preview-slideshow-interval = スライドショーの間隔（秒。既定 { $default }。空欄で既定）
dialog-settings-category-preview = プレビュー
settings-preview-excludes-desc = 選んでも自動では読み込まないファイルのパターン（1 行に 1 件）。「\\*」でネットワーク上のすべて、「L:\*」でドライブ丸ごと、「*.pdf」で拡張子ごと。区切りか「:」を含めば場所、含まなければ名前として扱います。
dialog-settings-category-editor = エディター
settings-editor-description = E キーでファイルを開くエディターを指定します。空欄なら Windows の関連付け（edit 動詞）に従います。実行ファイルのパスの後ろに引数も書けます（開くファイルのパスは末尾に自動で追加されます）。
settings-editor-command-label = エディター
settings-editor-browse = 参照...
settings-editor-browse-title = エディターを選択
settings-editor-multiple-label = チェックで複数選択しているときの動作（まとめて渡せるのはエディターを指定したときだけです）
settings-editor-multiple-focused = カーソル行の 1 件だけを開く
settings-editor-multiple-together = チェックしたすべてを 1 回で開く
settings-editor-multiple-separate = チェックしたすべてを 1 件ずつ開く
settings-editor-threshold-label = この件数以上を開くときは確認する（既定 { $default } 件。0 で確認しない）
dialog-settings-category-open = 開くアプリ
settings-open-description = Enter キーやダブルクリック、X キーでファイルを開くときに使うアプリを、ファイル名のパターンごとに指定します。Windows の関連付けは変更しません——ここに一致する行があるときだけ、そのアプリで開きます。実行ファイルのパスの後ろに引数も書けます（開くファイルのパスは末尾に自動で追加されます）。
settings-open-rules-label = ファイル名パターン別の振り分け（上の行から順に判定し、最初に一致した行のアプリで開きます。その行に 2 つ以上のアプリを書くと選択メニューが出ます。どれにも一致しなければ Windows の関連付けで開きます）
dialog-settings-category-viewer = ビューアー
settings-viewer-description = V キーで選択中のファイルを開く「閲覧専用アプリ」を登録します。実行ファイルのパスの後ろに引数も書けます（開くファイルのパスは末尾に自動で追加されます）。
settings-viewer-rules-label = 拡張子別の振り分け（上の行から順に判定し、最初に一致した行のアプリで開きます。その行に 2 つ以上のアプリを書くと選択メニューが出ます）
settings-viewer-rules-unset = (未設定)
settings-viewer-command-label = どれにも一致しないときのビューアーアプリ
settings-viewer-browse = 参照...
settings-viewer-browse-title = ビューアーアプリを選択
dialog-settings-category-diff = 差分ツール
settings-diff-description = 「差分ツールで比較」で 2 つのファイル（またはフォルダー）を渡す外部ツールを指定します。実行ファイルのパスの後ろに引数も書けます（比較する 2 つのパスは左・右の順に末尾へ自動で追加されます）。
settings-diff-command = 差分ツールのコマンド
settings-diff-browse = 参照...
settings-diff-browse-title = 差分ツールを選択
settings-diff-hint = 未設定のときは WinMerge を自動検出します。
settings-diff-detected = 検出: { $path }
settings-diff-not-detected = 検出: 見つかりません
settings-executable-browse-filter-exe = 実行ファイル
settings-executable-browse-filter-all = すべてのファイル
dialog-settings-category-user-commands = ユーザーコマンド
settings-user-commands-description = ユーザーコマンドのランチャーに並べる外部コマンドを登録します。並び順がそのままランチャーの並びになります。右クリックメニューにも出せます。
settings-user-commands-threshold-label = この回数以上を起動するときは確認する（既定 { $default } 回。0 で確認しない）
settings-user-commands-btn-add = 追加...
settings-user-commands-btn-edit = 編集...
settings-user-commands-unnamed = (名前未設定)
dialog-settings-category-keybindings = キーバインド
dialog-settings-category-advanced = 詳細設定
dialog-settings-category-config-list = 設定一覧
settings-keybindings-filter = 絞り込み:
settings-keybindings-col-command = コマンド
settings-keybindings-col-keys = キー
settings-keybindings-col-default = 既定
settings-keybindings-keys-of = 「{ $name }」のキー
settings-keybindings-btn-add = 追加...
settings-keybindings-btn-remove = 削除
settings-keybindings-btn-reset = 既定に戻す
settings-keybindings-btn-reset-all = すべて既定に戻す
settings-keybindings-note = OK で保存すると、再起動せずにすぐ反映されます。
settings-keybindings-scope-list = （一覧だけ）
settings-keybindings-scope-tree = （ツリーだけ）
dialog-settings-category-command-bar = コマンドバー
settings-command-bar-filter = 検索:
settings-command-bar-btn-add-primary = 帯に追加
settings-command-bar-btn-add-overflow = 「…」に追加
settings-command-bar-layout = 並び（境界の下が「…」メニュー）:
settings-command-bar-btn-up = 上へ
settings-command-bar-btn-down = 下へ
settings-command-bar-btn-remove = 削除
settings-command-bar-btn-separator = 区切り線を挿入
settings-command-bar-btn-reset = 既定に戻す
settings-command-bar-note = OK で保存すると、再起動せずにすぐ反映されます。
settings-command-bar-boundary-row = ▼ ここから下は「…」メニュー ▼
settings-command-bar-separator-row = ──── 区切り線 ────
settings-config-list-filter = 絞り込み:
settings-config-list-col-key = キー
settings-config-list-col-value = 値
settings-config-list-col-state = 状態
settings-config-list-btn-apply = 値を設定
settings-config-list-btn-reset = 既定に戻す
settings-config-list-btn-open = パネルを開く
settings-config-list-state-default = 既定
settings-config-list-state-set = 設定済み
settings-config-list-state-edited = 編集中
settings-config-list-default = （既定: { $value }）
settings-config-list-unset = （未設定）
settings-config-list-count = { $count } 件
settings-config-list-kind-bool = 種類: 真偽値（true / false）
settings-config-list-kind-int = 種類: 整数（{ $min } ～ { $max }）
settings-config-list-kind-str = 種類: 文字列
settings-config-list-kind-enum = 候補: { $values }
settings-config-list-kind-literal = 種類: TOML の値（例: ["a", "b"]）
settings-config-list-kind-table = 種類: 表の配列
settings-config-list-hint-owner = このキーは「{ $category }」のパネルで編集します。
settings-config-list-hint-table = 専用の画面で編集します。
settings-config-list-reject-number = 整数で入力してください。
settings-config-list-reject-range = { $min } ～ { $max } の範囲で入力してください。
settings-config-list-reject-candidate = 候補にない値です。
settings-config-list-reject-read-only = このキーはここでは編集できません。
settings-config-list-reject-literal = TOML の値として読めません: { $reason }
settings-config-list-reject-invalid = この値は受け付けられません: { $reason }
settings-config-list-reject-dropped = 値が設定に残りませんでした（読み込みの途中で捨てられました）。
settings-config-list-reject-ignored = この値は無効なため、設定しても既定の動作になります。
keybinding-edit-title = キーの割り当て
keybinding-edit-command = コマンド: { $name }
keybinding-edit-first = 1 打目:
keybinding-edit-second = 2 打目（任意）:
keybinding-edit-clear = クリア
keybinding-edit-scope = 効く場所:
keybinding-scope-both = 一覧とツリーの両方
keybinding-scope-list-only = 一覧だけ
keybinding-scope-tree-only = ツリーだけ
keybinding-scope-list-intrinsic = 一覧（一覧専用のコマンド）
keybinding-scope-tree-intrinsic = ツリー（ツリー専用のコマンド）
keybinding-edit-prompt = 割り当てるキーを押してください。2 打目を入れると、2 つのキーを続けて押す割り当てになります。
keybinding-edit-reserved = このキーは割り当てられません（インクリメンタルサーチ・入力モードの切り替え・ウィンドウ操作に使われる予約キーです）。
keybinding-edit-escape-second = Esc は 2 打目に使えません（2 つ続けて押す入力の取り消しに使います）。
keybinding-edit-unsupported = このキーは割り当てられません。
keybinding-edit-replaces = 現在 { $names } に割り当てられています。OK で置き換えます。
keybinding-edit-replaces-item = 「{ $name }」（{ $keys }）
keybinding-edit-replaces-separator = 、
keybinding-edit-already = このキーはすでにこのコマンドに割り当てられています。
keybinding-edit-free = このキーは空いています。OK で割り当てます。
launch-rule-edit-title-add = 振り分けの追加
launch-rule-edit-title-edit = 振り分けの編集
launch-rule-edit-label-patterns = 対象のファイル名
launch-rule-edit-label-command = 起動するアプリ（1 行に 1 つ）
launch-rule-edit-browse-title = 振り分け先のアプリを選択
launch-rule-edit-error-required = 対象のファイル名と起動するアプリは必須です
launch-rule-edit-hint-example = 例: *.log;*.txt
launch-rule-edit-hint-mask = ワイルドカード * と ? を含む書き方はファイル名全体に対するマスクで、セミコロンで区切って複数書けます。
launch-rule-edit-hint-substring = 含まない書き方は名前の一部として照合します（区切りは効きません。即時フィルターと同じ書き方です）。m/…/ は正規表現です。
launch-rule-edit-hint-multiple = 起動するアプリは 1 行に 1 つ書きます。2 つ以上書くと、開くときにどれで開くかを選ぶメニューが出ます。
user-command-edit-title-add = ユーザーコマンドの追加
user-command-edit-title-edit = ユーザーコマンドの編集
user-command-edit-label-name = 表示名
user-command-edit-label-alias = エイリアス（省略可。コマンドパレットとキー割当で使う英単語名）
user-command-edit-label-program = 実行ファイル
user-command-edit-label-steps = 手順（内蔵コマンド名を空白区切り。実行ファイルの代わり）
user-command-edit-label-args = 引数（マクロが使えます）
user-command-edit-label-workdir = 作業ディレクトリ（省略可）
user-command-edit-label-patterns = 表示する対象のファイル名（省略可。例: *.png;*.jpg）
user-command-edit-label-when = 表示する条件（省略可。例: type:image size:<10MB）
user-command-edit-dropped-tokens = 次の条件は外部コマンドの表示条件では使えないため無視されます: { $tokens }。（ファイルの中身や配下の走査が必要な条件、タグを参照する条件、検索の範囲を決める条件（in: / exclude:）は使えません。）このまま保存しますか？
user-command-edit-unreadable-tokens = 表示する条件に値を読めない条件があります: { $tokens }。書き方を直してください（例: size:<10MB / after:2026-01-01 / type:image）
user-command-edit-label-per-item = チェック項目 1 件ごとに繰り返し実行する
user-command-edit-label-context-menus = 右クリックメニューに表示（省略可）
user-command-scope-item = 項目の上
user-command-scope-background = 余白の上
user-command-scope-tree = フォルダーツリー
user-command-scope-tab = タブの上
user-command-edit-browse-title = 実行ファイルを選択
user-command-edit-error-required = 表示名は必須です
user-command-edit-error-program-or-steps = 実行ファイルか手順のどちらか一方を書いてください
user-command-edit-error-steps-with-launch-options = 手順の登録には引数・作業ディレクトリ・項目ごとの実行を使えません
user-command-alias-malformed = エイリアスは英小文字・数字とハイフンで書いてください（例: win-merge）
user-command-alias-builtin = そのエイリアスは内蔵コマンドが使っています
user-command-alias-duplicate = そのエイリアスは別のユーザーコマンドが使っています
user-command-alias-out-of-band = エイリアスを付けられる登録の上限を超えています
user-command-step-unknown = 手順の { $name } は内蔵コマンドではありません
user-command-step-not-runnable = 手順の { $name } は名前で実行できません
user-command-edit-macro-legend = 使えるマクロ（引用符は自動で付きます）:
user-command-macro-full-path = カーソル項目のフルパス
user-command-macro-name = カーソル項目の名前
user-command-macro-dir = カレントフォルダー
user-command-macro-marked = チェック項目すべて
user-command-macro-other-pane = 逆ペインのフォルダー
user-command-macro-other-full-path = 逆ペイン項目のフルパス
user-command-macro-other-name = 逆ペイン項目の名前
user-command-macro-other-stem = 逆ペイン項目の名前（拡張子なし）
user-command-macro-other-marked = 逆ペインのチェック項目すべて
user-command-macro-input = 実行時に入力した文字列
user-command-macro-app-dir = NextFiler のフォルダー
user-command-edit-macro-legend-env = %NAME% — 環境変数の値
dialog-settings-category-watch = 自動更新
settings-watch-description = 表示中のフォルダーを監視して、外部での作成・削除・名前の変更を自動で反映します。空欄の項目は既定のまま動きます。一時的に止めるだけなら、表示メニューの「自動更新を一時停止」を使ってください（保存されません）。
settings-watch-debounce-label = 変更をまとめる時間（ミリ秒。空欄で既定。{ $min }〜{ $max }）
settings-watch-max-items-label = この項目数以上のフォルダーでは自動更新しない（空欄と 0 で制限なし）
settings-watch-excludes-label = 監視しないフォルダー（1 行に 1 つ。* と ? が使えます。書いたフォルダーとその配下すべてが対象外になります）
settings-watch-close-tab-label = 表示中のフォルダーがなくなったら、そのタブを閉じる（オフのときは最寄りの親フォルダーへ移動します）
toast-tab-closed-folder-gone = { $name } がなくなったため、タブを閉じました
toast-tab-locked = このタブはロックされているため閉じられません。
toast-tab-move-last = ペインの最後のタブは移動できません

dialog-settings-category-navigation = カーソル
settings-navigation-wrap-cursor = 一覧の端で↑↓を押すと反対の端へ回り込む
settings-navigation-side-arrow-go-up = 左ペインの←・右ペインの→で親フォルダーへ移動する
settings-navigation-root-backspace-drives = 親の無い場所で Backspace を押すとドライブ一覧へ移動する
settings-navigation-blank-dblclick-go-up = 一覧の余白をダブルクリックしたら親フォルダーへ移動する
dialog-settings-category-tab = タブ
settings-tab-new-tab-label = 新規タブで開く場所
settings-tab-new-tab-current = 現在のフォルダー
settings-tab-new-tab-home = ホーム
settings-tab-new-tab-find-existing = 同じフォルダーのタブがあれば新規タブを作らず切り替える
settings-tab-new-tab-position-label = 新規タブを追加する位置
settings-tab-new-tab-position-end = 末尾（既定）
settings-tab-new-tab-position-adjacent = アクティブタブの右隣
settings-tab-close-focus-label = タブを閉じたあとにアクティブにするタブ
settings-tab-close-focus-right = 右のタブ（既定）
settings-tab-close-focus-left = 左のタブ
settings-tab-close-focus-first = 先頭のタブ
settings-tab-close-focus-last = 末尾のタブ
settings-tab-close-focus-recent = 直前にアクティブだったタブ
settings-tab-remember-drive-dirs = ドライブを切り替えたとき、前回そのドライブで開いていたフォルダーへ戻る

dialog-settings-category-startup = 起動
settings-startup-label = 起動時に開く場所
settings-startup-restore = 前回のセッションを復元する
settings-startup-folder = 指定したフォルダーを開く
settings-startup-home = ホームを開く
settings-startup-browse = 参照...
settings-startup-register-check = Windows へのサインイン時に NextFiler を起動する
settings-startup-tray-check = 閉じる・最小化でタスクトレイに格納する（トレイアイコンを表示）
settings-startup-hotkey-label = 前面化するグローバルホットキー
settings-startup-hotkey-note = Ctrl または Alt と組み合わせます（Shift だけでは登録できません）。Backspace で解除します。インクリメンタルサーチの修飾キー＋英字（既定では Ctrl+Shift+英字）は使えません。
settings-startup-hotkey-invalid-modifier = Ctrl または Alt が必要です（Shift だけでは他のアプリの文字入力を奪います）。このままでは登録されません。
settings-startup-hotkey-invalid-reserved = この組み合わせは予約されています（インクリメンタルサーチの修飾キー＋英字・Alt+F4 など）。このままでは登録されません。
settings-startup-hotkey-invalid-key = このキーは設定に書けません（テンキー・記号キーなど）。このままでは登録されません。
settings-startup-register-failed = スタートアップの登録を変更できませんでした: {$message}
dialog-settings-category-explorer-integration = エクスプローラー統合
settings-explorer-integration-description = エクスプローラーでフォルダー・ドライブ・フォルダーの余白を右クリックしたときのメニューに「NextFiler で開く」を追加します。選ぶとその場所を NextFiler の新しいタブで開きます（起動していなければ起動します）。登録は現在のユーザーだけで、管理者権限は要りません。Windows 11 では「その他のオプションを確認」の中に並びます。NextFiler の実行ファイルを移したときは、ここでもう一度「OK」を押すと新しい場所で登録し直します。
settings-explorer-integration-enabled = エクスプローラーの右クリックメニューに追加する
settings-explorer-integration-failed = エクスプローラーの右クリックメニューの登録を変更できませんでした: {$message}
shell-context-menu-verb = NextFiler で開く

dialog-settings-category-file-operations = ファイル操作
dialog-settings-category-file-operations-acl = アクセス権
dialog-settings-category-file-operations-timestamps = タイムスタンプ
dialog-settings-category-file-operations-parallel = 並列実行
dialog-settings-category-file-operations-verify = 検証
dialog-settings-category-file-operations-attention = 注意喚起
dialog-settings-category-file-operations-virtual-trash = 仮想ごみ箱
settings-file-operations-description = コピーと移動でアクセス権（NTFS のアクセス許可）をどう扱うかを選びます。既定はどちらも Windows と同じ扱いです。設定を変えると、転送し終えたあとで運んだ項目のアクセス許可を書き換えます。効くのはローカルドライブだけ（同じドライブ内でも、ドライブ間でも）で、クラウドやネットワーク上の場所では無視されます。別のドライブへ移動した項目は、移動元のアクセス権を保持する設定を選ばない限り、移動先フォルダーのアクセス許可になります。
settings-file-operations-copy-acl-label = コピー先・複製先のアクセス権
settings-file-operations-copy-acl-inherit = 運び先フォルダーから継承する（Windows と同じ）
settings-file-operations-copy-acl-preserve = コピー元のアクセス権を保持する
settings-file-operations-move-acl-label = 移動先のアクセス権
settings-file-operations-move-acl-keep = 移動元のアクセス権を保持する（同じドライブ内のみ・Windows と同じ）
settings-file-operations-move-acl-reinherit = 移動先フォルダーから継承し直す
settings-file-operations-move-acl-preserve = 別のドライブへの移動でも移動元のアクセス権を保持する
settings-file-operations-preserve-dir-timestamps = コピー・移動でフォルダーの更新日時を保持する
settings-file-operations-preserve-dir-timestamps-description = 運んだフォルダーの更新日時を、コピー元・移動元と同じ日時に戻します。オフのときは中身を書き込んだ時刻になります。既にあるフォルダーへ混ぜて運んだ場合は、そのフォルダー自身の更新日時も出所の日時になります。クラウドや接続先では、日時の変更に対応している場合だけ反映されます。
settings-timestamps-tolerance-label = 更新日時の許容誤差（秒）
settings-timestamps-tolerance-description = 更新日時の差がこの秒数以内なら「同じ日時」として扱います。空欄なら 2 秒、0 で厳密に比べます。USB メモリ（FAT / exFAT）や書庫の中は日時を 2 秒きざみでしか持てず、クラウドとの往復でも秒未満が丸められるため、中身が同じファイルでも毎回「新しい」と出てしまうのを防ぎます。効くのは「フォルダー比較でマーク」「フォルダーの同期」「上書き確認ダイアログの新しい方の印」で、無人モードの「新しい方を残す」には効きません。
settings-parallel-check = 関係のないドライブどうしの操作を同時に実行する
settings-parallel-description = オンにすると、コピー・移動・複製・圧縮・展開のうち、出所も宛先も互いに別のドライブ（またはネットワーク共有・クラウドのアカウント）にあるものを同時に実行します。同じドライブに触れる操作は今までどおり順番に実行されます。SSD どうしやネットワーク越しでは速くなることがありますが、HDD では読み書きヘッドの移動が増えてかえって遅くなるため、既定ではオフです。ドライブの種類は自動では判別しません。
settings-verify-check = コピー後に検証する（既定）
settings-verify-move-check = 移動で出所を消す前に検証する（既定）
settings-verify-description = コピーが終わった後で、出所と宛先を読み直して SHA-256 で照合します。一致しなかった項目は、完了時に表示される一覧に出ます。宛先入力ダイアログで、1 回ごとにオン・オフを切り替えられます。時間はおおむね読み直しの分だけ増えるため、既定ではオフです。移動を検証するかは 2 つ目のチェックで決まり、ドライブやクラウドをまたぐ移動では、コピー → 照合のあと、一致した項目だけ出所を削除します。同じドライブ内の移動は中身を書き直さないので、照合しません。
settings-attention-flash-check = 窓が前面に無いとき、タスクバーのボタンを点滅させる
settings-attention-restore-check = 最小化されていたら元のサイズに戻す
settings-attention-description = ファイル操作がすべて終わったとき、または上書きの確認や書庫のパスワードなど操作の途中で応答を待つときに、窓へ注意を向けさせます。点滅は窓を前面にすると止まります。窓ごとに判定し、内蔵コマンドの連続実行は最後のステップが終わったときに知らせます。既定ではどちらもオフです。
settings-virtual-trash-description = ごみ箱の無い保存先（ネットワーク共有・リムーバブルドライブ・SFTP/FTP・WebDAV・S3 など）で削除した項目をいったん退避し、取り消しで戻せるようにします。変更は以後の削除から効きます。
settings-virtual-trash-days-label = 保持日数
settings-virtual-trash-days-description = 空欄は既定の { $default } 日です。0 にすると仮想ごみ箱を使わず、ごみ箱の無い保存先の削除は従来どおり恒久削除になります。最大 { $max } 日。期限を過ぎた分は、次に退避するときに消えます。
settings-virtual-trash-max-label = 1 回の削除で退避できる上限（MB）
settings-virtual-trash-max-description = 空欄は既定の { $default } MB です（1〜{ $max } MB）。合計がこれを超える削除は何も消さずに止まり、Shift+Delete（恒久削除）を案内します。
dialog-settings-category-confirm-automation = 確認
dialog-settings-category-confirm-before = 操作前
dialog-settings-category-unmarked = 未マーク時
dialog-settings-category-confirm-unattended = 無人モード
settings-confirm-before-description = 操作を始める前に確認を出すかを、操作の種類ごとに選びます。
settings-confirm-before-copy = コピーを始める前に確認する
settings-confirm-before-move = 移動を始める前に確認する
settings-confirm-before-delete = 削除（ごみ箱へ送る）の前に確認する
settings-confirm-before-delete-permanent = 恒久削除（ごみ箱を経由しない）の前に確認する
settings-confirm-before-ask-destination = コピー / 移動の前に宛先を確認する（反対ペインが初期値）
settings-confirm-before-checks-description = 削除の 2 つは既定でオンです。オフにすると確認なしで消えます。コピーと移動の確認は、ドラッグ＆ドロップと貼り付けにも出ますが、取り消しの戻し転送には出ません。複数選んだときの複製に出るのは、コピーの確認だけです。
settings-confirm-before-unmarked-label = マークが 1 つも無いまま操作キーを押したとき
settings-confirm-before-unmarked-operate = カーソル位置の項目を対象にする（既定）
settings-confirm-before-unmarked-mark = カーソル位置の項目をマークする（操作はしない）
settings-confirm-before-unmarked-nothing = 何もしない
settings-confirm-before-unmarked-description = コピー・移動・削除・圧縮・展開など、マークした項目を対象にする操作に効きます。「マークする」を選ぶと、1 回目でマークが付き、もう一度押すと実行されます。カーソル位置の 1 件だけを見る操作（開く・編集など）と、ツリーのノードを対象にする操作は変わりません。
settings-confirm-automation-description = 同じ名前の項目に当たったときに確認するかを選びます。既定はこれまでどおり、当たるたびに確認します。
settings-confirm-automation-unattended-label = 無人モード（同じ名前の項目に当たったときの既定動作）
settings-confirm-automation-unattended-off = 確認する（既定）
settings-confirm-automation-unattended-overwrite = 確認せずに上書きする
settings-confirm-automation-unattended-skip = 確認せずにスキップする
settings-confirm-automation-unattended-keep-both = 確認せずに両方残す
settings-confirm-automation-unattended-newer = 確認せずに新しい方を残す
settings-confirm-automation-unattended-description = 「確認する」以外を選ぶと、コピーと移動の途中で上書きの確認ダイアログを出さず、選んだ動作でそのまま流します。運び先に同じ名前のフォルダーがあるときは中身を混ぜ、判断は同じ名前のファイル 1 つずつに働きます。取り消し（元に戻す）の戻し転送は、この設定にかかわらず確認します。「両方残す」で付く名前は、パソコンの中どうしでは Windows が決め、クラウドや接続先では「~1」を付けます。「新しい方を残す」で更新日時が分からない項目はスキップします。
dialog-settings-category-icons = アイコン
settings-icons-description = アイコンの取得方法を選びます。「簡易」は名前の拡張子と属性だけからアイコンを引くのでファイルの中身を読みに行かず、ネットワーク越しでも待たされません。そのかわり、ショートカットの矢印などの重ね表示は付かず、実行ファイルは埋め込みのアイコンではなく共通のアイコンになります。
settings-icons-mode-label = 取得方法
settings-icons-mode-normal = 通常（実体から取得する）
settings-icons-mode-network-simple = ネットワークのパスだけ簡易にする
settings-icons-mode-simple = 常に簡易にする
settings-icons-timeout-label = 1 件の取得がこの時間を超えたら、そのドライブ・共有のアイコンを以後は簡易にする（ミリ秒。空欄と 0 で無効。{ $min }〜{ $max }）
settings-icons-extensions-label = 常に簡易にする拡張子（1 行に 1 つ。exe でも .exe でも書けます）
dialog-settings-category-migemo = インクリメンタルサーチ
settings-isearch-match-substring = ファイル名の途中にも一致させる（部分一致）
settings-migemo-description = ローマ字入力のまま日本語のファイル名をインクリメンタルサーチできるようにします（kessan → 決算資料.xlsx）。辞書は同梱していないため、別途入手したファイルを指定してください。指定しない間は英字だけで照合します。
settings-migemo-enabled = migemo を使う
settings-migemo-dict-label = 辞書ファイル
settings-migemo-browse = 参照...
settings-migemo-browse-title = migemo 辞書ファイルを選択
settings-migemo-browse-filter-all = すべてのファイル
settings-migemo-status-disabled = 状態: 辞書は未設定です（英字だけで照合します）
settings-migemo-status-loading = 状態: 辞書を読み込んでいます...
settings-migemo-status-ready = 状態: 辞書を読み込みました（読み { $count } 件）
settings-migemo-status-failed = 状態: 辞書を読み込めませんでした（{ $reason }）
dialog-settings-category-search = 索引
settings-search-everything-check = ローカルフォルダーの検索に Everything を使う
settings-search-everything-status-running = 状態: Everything { $version } が起動しています
settings-search-everything-status-missing = 状態: Everything は起動していません。検索は従来どおりフォルダーを走査します。
settings-search-everything-description = voidtools Everything が起動していれば、ローカルフォルダー配下の検索はフォルダーを走査せず Everything の索引から答えます（大きなドライブほど速くなります）。結果は同じです。Everything が索引しない場所（ネットワークドライブ・除外フォルダー）や索引で表せない条件（content: / empty:folders / `;` や `[` を含むワイルドカード / m/…/ の正規表現）は自動的に走査へ切り替わります。
settings-theme-label = テーマ
settings-theme-system = システム
settings-theme-light = ライト
settings-theme-dark = ダーク
# 描画効果の手動制御（#1421）
settings-theme-effects-label = 描画効果
settings-theme-effects-backdrop = 半透明の背景（Mica・Acrylic）を使う
settings-theme-effects-animations = アニメーションを使う
settings-theme-effects-description = チェックを外すと背景を不透明にし、ホバーの色変化やタブの回転を止めます。描画が乱れる環境やリモートデスクトップでの逃げ道です。チェックしたままでも、ハイコントラストや Windows のアニメーション設定には従います。
settings-font-family-label = フォント名
settings-font-size-label = フォントサイズ
settings-bookmarks-btn-add = 追加
settings-bookmarks-cascade = 階層メニューで展開
settings-bookmarks-alias = エイリアス:
settings-bookmarks-alias-title = エイリアス
settings-bookmarks-alias-invalid = 空白と \ / : は使えません。先頭に $ と ~ も使えません（64 文字まで）。アドレス欄で /名前 と打つと開きます。
settings-bookmarks-alias-duplicate = 同じエイリアスが別の登録フォルダーにあります（大文字と小文字は区別しません）。
settings-bookmark-show-folder-bar = フォルダーバーを表示する

# パターンマークのプリセット（#1487）
dialog-settings-category-mark-presets = プリセット
settings-mark-presets-name-label = 名前
settings-mark-presets-pattern-label = パターン
settings-mark-presets-btn-save = 保存
settings-mark-presets-hint = ここで登録したパターンは「プリセットでマーク」で呼び出せます。名前を打って「保存」で追加し、同じ名前なら上書きします。並び順がそのままメニューの並び順です。
settings-mark-presets-syntax = 書式は [スイッチ] パターン。-D フォルダーのみ / -F ファイルのみ / -U マークを外す / -! マークを反転 / -- スイッチの終わり。m/…/ で正規表現（大文字小文字は無視。区別するには (?-i)）。

# 保存可能フィルター（#1451）
dialog-settings-category-saved-filters = プリセット
settings-saved-filters-name-label = 名前
settings-saved-filters-query-label = 条件
settings-saved-filters-hint = ここで登録した条件は「プリセットで絞り込み」「保存したフィルターで検索」「条件付きコピー／移動／削除」から呼び出せます。名前を打って「保存」で追加し、同じ名前なら上書きします。並び順がそのまま一覧の並び順です。
settings-saved-filters-syntax = 条件式は即時フィルター／検索と同じ書き方です（例: *.jpg size:>=1MB after:2026-01-01）。書式が正しいかは呼び出したときに判定します。

# 常時非表示パターン（#1457）
dialog-settings-category-global-hide = 常時非表示
settings-global-hide-description = ここに書いた名前に一致するファイル・フォルダーを、どのフォルダーでも一覧とツリーから外します。名前全体に一致したものだけが対象です（desktop.ini は xdesktop.ini.bak を外しません）。一時的にすべて見たいときは、表示メニューの「常時非表示パターンを一時解除」を使ってください（保存されません）。
settings-global-hide-patterns-label = 常時非表示にする名前（1 行に 1 つ。* と ? が使えます。大小文字は区別しません）

# 設定の書き出しと読み込み（#1504）
dialog-settings-category-settings-transfer = バックアップ
settings-transfer-description = 設定一式（config.toml・ファイルタグ・タブセット）を 1 つの zip にまとめて持ち出し、別のマシンや復旧時に読み込めます。キーの割り当ては config.toml に含まれます。クラウドや接続の認証情報は、このマシンでしか復号できないため含まれません。書き出すのは保存済みの設定です（このダイアログでの変更は、先に「OK」で保存してください）。
settings-transfer-export-button = 書き出し...
settings-transfer-import-button = 読み込み...
settings-transfer-location-label = 設定ファイルの場所
settings-transfer-export-title = 設定の書き出し
settings-transfer-import-title = 設定の読み込み
settings-transfer-filter-archive = 設定アーカイブ (*.zip)
settings-transfer-export-done = 設定を書き出しました。
    { $path }
settings-transfer-import-confirm = 現在の設定を、選んだアーカイブの内容で置き換えます。

    収録: { $files }
    書き出し: { $exported }（NextFiler { $version }）

    置き換える前の内容は、同じ場所に .preimport を付けた名前で 1 世代だけ残ります。続行しますか？
settings-transfer-import-runnable-header = このアーカイブは次のプログラムと場所も設定します。NextFiler がこれらを自動で実行したり開いたりするので、入手元を信頼できる場合だけ読み込んでください：
settings-transfer-runnable-open-rule = 開くアプリ
settings-transfer-runnable-viewer = ビューアー
settings-transfer-runnable-editor = エディター
settings-transfer-runnable-diff = 比較ツール
settings-transfer-runnable-user-command = ユーザーコマンド
settings-transfer-runnable-migemo-dictionary = Migemo 辞書（起動時に読み込み）
settings-transfer-runnable-network-location = ネットワーク上の場所（起動時に開く）
settings-transfer-import-runnable-more = …ほか { $count } 件
settings-transfer-import-sign-in-header = このアーカイブはクラウドのサインイン先のアプリも変更します。この後サインインすると、そのアプリにストレージへのアクセスを許可することになります。次の一覧に Google Drive や Box があれば、そのサービスは読み込み直後にサインアウトされます。ほかのサービスは次回起動時に切り替わり、サインインし直しが必要になることがあります。入手元を信頼できる場合だけ読み込んでください：
settings-transfer-import-done = 設定を読み込みました。再起動しなくても、すぐ反映されます。
settings-transfer-error-title = 設定の書き出し / 読み込み
settings-transfer-error-nothing-to-export = 書き出せる設定ファイルが見つかりませんでした。
settings-transfer-error-destination-is-settings = 書き出し先が設定ファイルそのものです。別の名前を指定してください（このまま書き出すと、控えたい設定を上書きしてしまいます）。
    { $path }
settings-transfer-error-unreadable-content = アーカイブに入っている { $file } を読めませんでした。設定は変更していません。
settings-transfer-error-not-archive = 選んだファイルは、NextFiler の設定アーカイブとして読み込めません。書き出しで作った zip を選んでください。
settings-transfer-error-unsupported-format = このアーカイブは、より新しい版の NextFiler で書き出されています。読み込むには NextFiler を更新してください。
settings-transfer-error-backup-failed = 読み込み前の設定を退避できなかったため、中断しました。設定は変更されていません。
    { $path }
settings-transfer-error-io = ファイルの読み書きに失敗しました。
    { $path }

# 場所を指定して移動ダイアログタイトル
op-goto-title = 場所を指定して移動

# シェル仮想フォルダーのフォールバック表示名
shell-network = ネットワーク
shell-recycle-bin = ごみ箱

# ツリービューノードのラベル
tree-home = ホーム
tree-section-pinned = ピン留め
tree-section-tags = タグ
tree-section-drives = ドライブ
tree-section-cloud = クラウドドライブ
tree-section-synced = 同期フォルダー
tree-section-wsl = WSL
tree-section-devices = デバイス
tree-sharepoint = SharePoint
tree-onedrive = OneDrive
tree-google-drive = Google Drive
tree-dropbox = Dropbox
tree-box = Box
tree-pcloud = pCloud
tree-onedrive-personal = OneDrive Personal
tree-onedrive-business = OneDrive Business

# ホーム画面（home://, #681）。ドライブ／ピン留めの見出しは tree-section-* を共有する。
home-section-recent = 最近のファイル
# カードが 1 枚も無いとき（読み終わってピンも Recent も空）に中央へ出す文言。
# 収集中は placeholder-loading を出す（区別しないと数秒間これが出て嘘になる）。
home-empty = 表示できる項目がありません

# クラウドログイン確認ダイアログ
login-confirm-title = ログインが必要です
login-confirm-message = { $service } にログインしていません。ログインしますか？

# SharePoint サイト登録ダイアログ
sharepoint-site-dialog-title = SharePoint サイトの追加
sharepoint-site-url-label = サイト URL:
sharepoint-site-name-label = 表示名（任意）:
sharepoint-site-dialog-error-empty-url = SharePoint サイトの URL を入力してください。

# クラウドストレージ接続先管理ダイアログ
menu-cloud-manage = 接続先の管理(&C)...
cloud-connections-dialog-title = クラウドストレージ接続先の管理
cloud-connections-col-service = サービス
cloud-connections-col-label = 名前
cloud-connections-col-path = パス / URL
cloud-connections-btn-add = 追加
cloud-connections-btn-edit = 編集
cloud-connections-btn-delete = 削除
cloud-connection-edit-title-add = 接続先を追加
cloud-connection-edit-title-edit = 接続先を編集
cloud-connection-edit-label-url = URL:
cloud-connection-edit-label-name = 表示名（省略可）:
cloud-connections-service-sharepoint = SharePoint
cloud-connections-service-onedrive = OneDrive
cloud-connections-service-google-drive = Google Drive
cloud-connections-service-dropbox = Dropbox
cloud-connections-service-box = Box
cloud-connections-service-other = その他
cloud-connection-edit-error-invalid-url = このURLはクラウドストレージの場所として認識できません。SharePoint・OneDrive・Dropbox の URL か、gdrive://・box://・pcloud:// のパスを入力してください。NextFiler で開けるフォルダーは「登録フォルダーの切替」でも追加できます。
cloud-connection-edit-error-empty-url = URL を入力してください。
cloud-connection-edit-error-duplicate = この場所はすでに登録フォルダーにあります。

# 接続の管理ダイアログ（SFTP / FTP / WebDAV / S3、#1329）
menu-connection-manage = 接続の管理(&N)...
connections-dialog-title = 接続の管理
connections-col-protocol = プロトコル
connections-col-endpoint = 接続先
connections-col-status = 状態
connections-status-connected = 接続中
connections-status-disconnected = 未接続
connections-btn-new = 新規
connections-btn-edit = 編集
connections-btn-disconnect = 切断
connections-btn-forget = 削除
connections-new-sftp = SFTP...
connections-new-ftp = FTP / FTPS...
connections-new-webdav = WebDAV...
connections-new-s3 = S3 / S3 互換...
connections-new-seafile = Seafile...
connections-new-mega = MEGA...
connections-forget-confirm-title = 保存済み接続の削除
connections-forget-confirm-message = 「{$endpoint}」を削除します。接続設定・保存された資格情報・ホスト鍵／サーバー証明書の信頼記録がすべて消えます。この操作は元に戻せません。削除しますか？
connections-error-forget-failed = 保存済み接続を削除できませんでした: {$message}

# フォルダー同期（#940）
progress-operation-sync-scan = 差分を調べています...
progress-operation-sync-apply = フォルダーを同期中...
sync-scan-progress = 差分 {$count} 件を検出...
toast-sync-needs-dual = フォルダーの同期には 2 ペイン表示が必要です
toast-sync-synthetic-view = 実フォルダーでない一覧は同期できません
toast-sync-shell-location = シェル経由の場所は同期できません
toast-sync-target-not-writable = 同期先に書き込めないため同期できません
toast-sync-no-differences = 差分はありません
toast-sync-overlapping = 同期元と同期先が同じ場所、または入れ子になっています
sync-preview-title = フォルダーの同期
sync-preview-paths = {$source}  →  {$target}
sync-preview-mode = モード:
sync-preview-mode-update = 更新（新しい・無いものだけ）
sync-preview-mode-mirror = ミラー（右を左に合わせる）
sync-preview-col-action = 操作
sync-preview-col-path = パス
sync-preview-col-size = サイズ
sync-preview-col-reason = 理由
sync-preview-op-copy = → コピー
sync-preview-op-overwrite = → 上書き
sync-preview-op-copy-back = ← コピー
sync-preview-op-overwrite-back = ← 上書き
sync-preview-op-delete = 削除
sync-preview-op-none = （何もしない）
sync-preview-op-keep-untrashable = 残す（ごみ箱不可）
# 行ごとの上書きで既定と違う操作になった行の印（#1383）。
sync-preview-manual-mark = {" "}*
sync-preview-reason-source-only = 左のみ
sync-preview-reason-target-only = 右のみ
sync-preview-reason-content = 内容が違う
sync-preview-reason-size = サイズが違う
sync-preview-reason-source-newer = 左が新しい
sync-preview-reason-target-newer = 右が新しい
sync-preview-reason-same = 同一
sync-preview-options = 比較:
sync-preview-opt-ignore-date = 日付を無視(&I)
sync-preview-opt-content = 内容も比較（再走査）(&C)
sync-preview-row-forward = → 右へ(&T)
sync-preview-row-reverse = ← 左へ(&L)
sync-preview-row-skip = 除外(&X)
sync-preview-row-default = 既定に戻す(&D)
sync-preview-folder = フォルダー
sync-preview-summary = コピー {$copies} 件 / 削除 {$deletes} 件
sync-preview-summary-back = {" "}／ 右→左 {$count} 件
sync-preview-skipped-links = {" "}（リンク {$count} 件は対象外）
sync-preview-unreadable = {" "}／ {$count} 個のフォルダーを読めず未走査
sync-preview-unreadable-files = {" "}／ {$count} 件のファイルは読めず内容未比較
sync-preview-untrashable = {" "}／ {$count} 件はごみ箱へ送れないため残す
sync-preview-overwrite-no-copy = {" "}／ {$count} 件は仮想ごみ箱が無効のため複製なしで上書き
sync-preview-execute = 実行(&R)

# フォルダーサイズ計算（#39）
toast-folder-size-no-target = サイズを計算する項目が選択されていません

# ファイルタイプサマリー（#1467）。空の表を閉じるだけの操作にしないため、
# 数えるものが無いときはダイアログを出さずにこれで返す。
toast-file-type-summary-none = 集計できる項目がありません
toast-export-list-none = 書き出せる項目がありません
toast-export-list-done = { $count } 件を { $file } に書き出しました
toast-export-list-partial = { $count } 件を { $file } に書き出しました（読めなかったフォルダーが { $unreadable } 個あり、その中身は含まれていません）

# ファイル検証（#643 / 署名は #1240）
progress-operation-hash-files = ファイルを検証しています...
progress-operation-fetch-for-diff = 差分ツールへ渡すファイルを取得しています...
progress-operation-fetch-for-edit = 編集のためにファイルを取得しています...
progress-operation-fetch-for-open = 開くためにファイルを取得しています...
progress-operation-write-back = 編集したファイルを書き戻しています...
toast-file-verify-no-files = 検証できるファイルが選択されていません（フォルダーは対象外です）
file-verify-title = ファイルの検証
op-create-checksum-title = チェックサムファイルの作成
op-verify-checksum-title = チェックサムファイルで検証
op-analyze-text-title = 文字コードの判定
op-convert-text-title = 文字コードの変換
op-rotate-images-title = 画像の回転
file-verify-col-file = ファイル
# 一覧にはハッシュ値とデジタル署名が同居するため、列は「項目 / 値」という中立な見出しにする。
file-verify-col-item = 項目
file-verify-col-value = 値
# 読めなかったファイルの行で項目欄に出す記号。約物は言語ごとに違うため
# コードではなくカタログに置く（acc-detail-separator と同じ理由）。
file-verify-no-algorithm = {"—"}
file-verify-error = 計算できませんでした: {$message}
file-verify-summary = {$files} 個のファイルを計算しました
file-verify-summary-failed = {" "}／ {$count} 個は読み取れませんでした
# 署名の件数内訳（#1240）。「要確認」には失効・改変のほか、判定が付かなかったものも入る。
file-verify-summary-signature-trusted = {" "}／ 署名 {$count} 個が有効
file-verify-summary-signature-problem = {" "}／ 署名 {$count} 個は要確認
file-verify-summary-signature-unsigned = {" "}／ {$count} 個は未署名
# 署名を検証していないとき。何も書かないと「署名が無い」と読まれる。
file-verify-summary-signature-skipped = {" "}／ 署名の検証はローカルのファイルのみです
# 一覧の項目名（#1240）
file-verify-item-signature = デジタル署名
file-verify-item-signature-kind = 署名の種類
file-verify-item-signer = 署名者
file-verify-item-issuer = 発行元
file-verify-item-timestamp = タイムスタンプ
# 信頼判定（#1240）。「有効／無効」の二値には畳まない——取るべき行動が判定ごとに違う。
file-verify-signature-trusted = ✓ 有効です
file-verify-signature-none = 署名されていません
file-verify-signature-not-applicable = この形式は署名の対象外です
file-verify-signature-malformed = ✗ 署名を読み取れません
file-verify-signature-bad-digest = ✗ 署名された後にファイルが変更されています
file-verify-signature-untrusted-root = ✗ ルート証明書が信頼されていません
file-verify-signature-distrusted = ✗ 信頼しないように設定されています
file-verify-signature-expired = ✗ 証明書の有効期限が切れています
file-verify-signature-revoked = ✗ 証明書が失効しています
file-verify-signature-revocation-unknown = ✗ 失効しているかどうかを確認できませんでした
file-verify-signature-not-trusted = ✗ 信頼されていません
file-verify-signature-unknown = ✗ 検証できませんでした（{$code}）
file-verify-signature-error = 検証できませんでした: {$message}
# カタログ署名はファイルに付いて回らないため、別のマシンへコピーすると未署名になる。
file-verify-signature-catalog = カタログ署名（ファイル自体には埋め込まれていません）
# 検証中にファイルが差し替わった場合。ハッシュと署名で見た実体が違う可能性があるため、
# どちらの結果も出さない。
file-verify-changed-during-check = 検証中にファイルが変更されたため、結果を確定できません
# 実体の目印そのものを撮れなかった場合。「変わっていない」とは言えないので同じ扱いにするが、
# 理由が違う（変わったのではなく確かめられなかった）ので文言を分ける。
file-verify-identity-unknown = 検証中にファイルが変更されていないことを確認できませんでした
file-verify-expected-label = 期待する値:
# 期待値の照合結果。「読み取れません」と「一致しません」は別の意味——前者は貼り付けの
# 誤り、後者は内容が違うことを指す。混ぜると改ざんと貼り間違いの区別が付かなくなる。
file-verify-verdict-match = ✓ {$name} の {$algorithm} と一致しました
file-verify-verdict-match-multiple = ✓ 選択中の {$count} 個のファイルの {$algorithm} と一致しました
file-verify-verdict-mismatch = ✗ どのファイルの {$algorithm} とも一致しません
# 照合できなかった対象がある場合（読み取り失敗、または期待値のアルゴリズムを計算していない）。
# 「一致しません」と断定すると、未検証の側が実は一致していた可能性を潰してしまう。
file-verify-verdict-mismatch-partial = ✗ 照合できた対象の {$algorithm} とは一致しません（{$count} 個は未検証）
file-verify-verdict-unverifiable = 照合できた対象がありません（{$count} 個は未検証）
file-verify-verdict-unrecognized = ハッシュ値として読み取れません（MD5 は 32 桁、SHA-1 は 40 桁、SHA-256 は 64 桁の 16 進数）
file-verify-copy = コピー(&C)
file-verify-copy-all = すべてコピー(&A)
# チェックサムファイル（#1391）
progress-operation-create-checksum = チェックサムファイルを作成中...
progress-operation-verify-checksum = チェックサムファイルで検証中...
progress-operation-analyze-text = 文字コードを判定中...
progress-operation-convert-text = 文字コードを変換中...
progress-operation-rotate-images = 画像を回転中...
checksum-create-title = チェックサムファイルの作成
checksum-create-targets = {$count} 個のファイル
checksum-create-format-label = 形式:
checksum-create-mode-label = 作り方:
checksum-create-mode-combined = 1 つのファイルにまとめる(&O)
checksum-create-mode-per-file = ファイルごとに作る(&E)
checksum-create-name-label = ファイル名(&N):
toast-checksum-no-files = 対象のファイルがありません（フォルダーは対象外です）
toast-checksum-create-unsupported = このフォルダーにはチェックサムを作成できません
toast-checksum-create-link = リンクは対象にできません: {$name}
toast-checksum-verify-unsupported = この場所ではチェックサムファイルで検証できません
toast-checksum-created = {$count} 個のチェックサムファイルを作成しました
# SFV は「;」で始まる行をコメントとして読み飛ばす（#1391）。トーストは折り返す（最大 8 行）が、読み切れる長さに短く。
toast-checksum-sfv-unrepresentable = 「;」で始まる名前は SFV で書けません
# SFV にはエスケープが無く、「\」は区切り・改行は行の切れ目・末尾の空白は削れて読まれる（#2628）。
toast-checksum-sfv-backslash-newline = 「\」か改行を含む名前は SFV で書けません
toast-checksum-sfv-trailing-space = 末尾が空白の名前は SFV で書けません
# どの形式にも「/」のエスケープは無く、区切りとして割られて読まれる（#2644）。
toast-checksum-slash = 「/」を含む名前はチェックサムファイルに書けません
toast-checksum-per-file-unplaceable = 「:」か「\」を含むファイルはファイルごとに作れません
toast-checksum-combined-name-invalid = この出力名は使えません（「/」「\」「:」など）
checksum-verify-title = チェックサムファイルで検証
checksum-verify-col-status = 結果
checksum-verify-col-source = チェックサム
checksum-verify-col-file = ファイル
checksum-verify-col-algorithm = 方式
checksum-verify-status-match = ✓ 一致
checksum-verify-status-mismatch = ✗ 不一致
checksum-verify-status-missing = 見つかりません
checksum-verify-status-unreadable = 読み取れません: {$message}
checksum-verify-status-unreadable-plain = 読み取れません
checksum-verify-status-unresolvable = 場所を解決できません
checksum-verify-status-ambiguous = 同じ名前の項目が複数あり、決められません
checksum-verify-source-read-failed = チェックサムファイルを読み取れません: {$message}
checksum-verify-source-too-large = チェックサムファイルとしては大きすぎます
checksum-verify-source-no-entries = 読み取れる行がありません（SHA-256 / SHA-1 / MD5 / SFV に対応）
checksum-verify-summary = 一致 {$matched}・不一致 {$mismatch}・見つかりません {$missing}・読み取れません {$unreadable}
checksum-verify-summary-unresolvable = ・場所を解決できません {$count}
checksum-verify-summary-unreadable-lines = {" "}／ 読み取れない行 {$count}
checksum-verify-copy = 結果をコピー(&C)
text-convert-title = 文字コード・改行コードの変換
text-convert-col-name = ファイル
text-convert-col-encoding = 文字コード
text-convert-col-eol = 改行
text-convert-col-sample = 冒頭
text-convert-col-status = 状態
text-convert-source-label = 選択行の変換元(&S):
text-convert-source-detected = 判定どおり
text-convert-target-label = 変換先(&T):
text-convert-eol-label = 改行(&L):
text-convert-eol-keep = 変更しない
text-convert-eol-none = なし
text-convert-eol-mixed = 混在
text-convert-keep-backup = 変換前のファイルを .bak として残す(&B)
text-convert-status-convert = 変換する
text-convert-status-unchanged = 変更なし
text-convert-status-binary = 対象外（バイナリ）
text-convert-status-undetectable = 対象外（判定不能）
text-convert-status-too-large = 対象外（大きすぎる）
text-convert-status-unreadable = 対象外（読めない: {$reason}）
text-convert-summary = 変換 {$convert} 件・変更なし {$unchanged} 件・対象外 {$excluded} 件
toast-text-convert-unsupported = このフォルダーでは変換できません
toast-text-convert-no-files = 変換するファイルがありません
toast-text-converted = {$count} 件を変換しました
toast-image-rotate-no-images = 回転できる画像（JPEG・PNG・BMP）がありません
toast-image-rotate-unsupported = 回転できるのはローカルのフォルダーだけです
toast-image-rotate-link = リンクは回転できません: {$name}
toast-image-rotated = 画像を {$count} 件回転しました
toast-image-rotated-reencoded = 再エンコードで {$count} 件回転しました
toast-image-rotate-skipped-format = {$count} 件は対象外の形式です
confirm-image-reencode-title = 画像の回転
confirm-image-reencode-message = {$count} 件の JPEG は寸法の都合で無劣化では回転できません。{"\u000A"}再エンコードして回転しますか？ 画質がわずかに落ち、元に戻せません。
toast-text-convert-nothing = 変換が必要なファイルはありません
toast-text-convert-backup-kept = 書き込みに失敗: {$name}{ $others ->
    [0] {""}
   *[other] { " " }ほか {$others} 件
} を残しました

# 似た名前のフォルダーへの自動仕分け（#1368）
similar-sort-title = 似た名前のフォルダーへ仕分け
similar-sort-target-label = 仕分け先の候補:
similar-sort-target-current = このフォルダーのサブフォルダー（{$count} 個）: {$place}
similar-sort-target-opposite = 反対側のペインのサブフォルダー（{$count} 個）: {$place}
similar-sort-op-label = 操作:
similar-sort-op-move = 移動
similar-sort-op-copy = コピー
similar-sort-col-name = 名前
similar-sort-col-dest = 仕分け先
similar-sort-col-score = 一致度
similar-sort-no-candidate = （候補なし）
similar-sort-summary = {$count} 件を {$folders} 個のフォルダーへ仕分けます（候補なし {$none} 件）
similar-sort-run = 実行
toast-similar-sort-tree = 一覧で項目を選んでから実行してください
toast-similar-sort-unsupported = この場所では仕分けできません
toast-similar-sort-no-folders = 仕分け先になるフォルダーがありません
toast-similar-sort-no-candidates = 似た名前のフォルダーが見つかりません

# 重複ファイル検索（#879）
progress-operation-find-duplicates = 重複ファイルを探しています...
duplicate-scan-progress = {$count} 個のファイルを調べています...
toast-duplicates-none = 重複するファイルは見つかりませんでした
# 条件付きコピー / 移動・保持フィルター付きの転送で、運ぶものが無く終わったとき（#2577）。
toast-transfer-nothing-matched = 条件に一致するファイルはありませんでした
# 条件付き削除（#2240）。一致するものが無かったときは確認の代わりにこれを出す。
toast-filtered-delete-none = 保存したフィルターに一致するファイルはありませんでした{ $skipped ->
    [0] {""}
   *[other] { " " }（読み取れなかったフォルダーとリンク { $skipped } か所は調べていません）
}
duplicate-title = 重複ファイル
duplicate-root = 対象: {$path}
duplicate-root-reference = 基準 {$count} 個の複製を探した場所: {$path}
duplicate-reference-marker = （基準）{" "}
duplicate-col-group = 組
duplicate-col-name = 名前
duplicate-col-location = 場所
duplicate-col-size = サイズ
duplicate-summary = {$groups} 組 / {$files} 個が重複しています（各組 1 個だけ残すと {$size} 空きます）
duplicate-summary-reference = {$groups} 組 / {$files} 個が一致しています（基準を残して複製を消すと {$size} 空きます）
# 読めなかったもの・対象外にしたものは必ず添える。伏せると「配下の重複は全部出ている」と
# 受け取られる（sync-preview-unreadable / sync-preview-skipped-links と同じ考え方）。
duplicate-summary-unreadable-files = {" "}／ {$count} 個のファイルは読み取れませんでした
duplicate-summary-unreadable-dirs = {" "}／ {$count} 個のフォルダーを読めず未走査
duplicate-summary-skipped-links = {" "}（リンク {$count} 件は対象外）
duplicate-selection-none = 削除するファイルを選んでください
duplicate-selection = {$count} 個を選択中（{$size}）
duplicate-select-extras = 各組の 1 個目以外を選択(&F)
duplicate-select-non-reference = 基準以外を選択(&R)
duplicate-clear-selection = 選択を解除(&N)
duplicate-delete = 削除(&D)
# 走査前のオプションダイアログ（#1466）。
duplicate-options-title = 重複ファイルを検索
duplicate-options-roots = 検索する場所: {$places}
duplicate-options-reference = 基準: {$names}（{$count} 個）
duplicate-options-search-in = 探す場所: {$path}
duplicate-options-mode-all = すべての重複を探す(&A)
duplicate-options-mode-reference = 選んだファイルの複製を探す(&S)
duplicate-options-filter-label = 絞り込み(&F):
duplicate-options-filter-hint = 例: *.jpg;*.png size:>1MB after:2024-01-01 — 空欄ならすべてのファイル
duplicate-options-error-dropped-tokens = 重複検索の絞り込みには使えない条件があります: {$tokens}。（ファイルの中身を読む条件・サブフォルダーを辿る条件、タグを参照する条件、検索範囲を指定する条件（in: / exclude:）は使えません。）
duplicate-options-error-unreadable-tokens = 値を読めない条件があります: {$tokens}。書き方を直してください（例: size:<10MB / after:2026-01-01 / type:image）

# 更新チェック（#803）
toast-update-available = 新しいバージョン {$version} があります（クリックで開く）

# 設定ファイルの読み込み失敗（#1290）
# トーストは幅固定で折り返し、8 行を超えると省略記号になるため、読み切れる長さに短く保つこと。
# 失敗の詳細（missing field ... など）は warn ログ側にある。
toast-config-load-failed = 設定を読み込めず既定で起動（クリックで開く）

# タスクバーのジャンプリスト（#799）
jump-list-pinned = ピン留め
jump-list-recent = 最近使った場所

# 常駐運用（#1441）: タスクトレイのメニューとホットキーの通知
tray-menu-open = 開く
tray-menu-new-window = 新しいウィンドウ
tray-menu-exit = 終了
# トーストは幅固定で折り返すので、読み切れる長さに短く。理由の詳細は warn ログに残る。
toast-hotkey-register-failed = ホットキー {$chord} を登録できません（他のアプリが使用中）
toast-hotkey-invalid = 設定のホットキー「{$value}」は使えません
toast-tray-icon-failed = トレイアイコンを表示できません（トレイへの格納は無効のまま）

# スクリーンリーダーが読み上げるアクセシブル名（#802）。いずれも画面には描かれず、支援技術が
# 「今どのコントロールにフォーカスがあるか」を言うためだけに存在する。自前描画のバー・ビューは
# 描画されないウィンドウテキストとして持ち、アドレスバーはウィンドウテキストが可視のパスその
# ものなので動的アノテーションで持つ。
acc-name-file-list = ファイル一覧
acc-name-folder-tree = フォルダーツリー
acc-name-command-bar = コマンドバー
acc-name-drive-bar = ドライブ
acc-name-folder-bar = 登録フォルダー
acc-name-tab-bar = タブ
# タブバーの横スクロール用シェブロンの名前（#1257）。最小幅でも帯に収まらない枚数のときだけ
# 存在する。
acc-name-tab-scroll-left = タブを左へスクロール
acc-name-tab-scroll-right = タブを右へスクロール
# 詳細ペインのタグ欄のボタンの名前（#2612）。チップ本体はタグ名がそのまま名前になる。
acc-name-info-tag-add = タグを追加
acc-name-info-tag-remove = {$name} を外す
acc-name-breadcrumb = パス
acc-name-address-bar = アドレス
acc-name-preview-pane = プレビュー
# サイドペインの名前は映しているタブで切り替わる（#2618）。［詳細］の間はこちら。
acc-name-info-pane = 詳細ペイン
# UI Automation プロバイダーが公開する列ヘッダー帯の名前（#1223）。個々の見出しは列ラベル
# （label-col-*）を流用するので、ここで名前を付けるのはそれらを束ねる帯のほう。
acc-name-column-header = 列ヘッダー
# 自前描画のポップアップメニュー（#853）そのものの名前。標準メニューを置き換えたことで
# OS が付けていた名前が無くなるため、ウィンドウタイトルとしてここを与える。
acc-name-menu = メニュー
# 行の既定アクション（Enter / ダブルクリック）として報告する名前。
acc-action-open = 開く
# 自前描画バーの項目の既定アクション（#1222）。支援技術が「この項目に何ができるか」を
# 言うために読み、そのまま実行の入口にもなる。
acc-action-press = 押す
acc-action-switch = 切り替える
acc-action-navigate = 移動する
acc-action-expand = 展開する
# グループ見出し（#1292）の既定アクション。展開中の見出しに対する側。
acc-action-collapse = 折りたたむ
# パンくずのシェブロン（#825）。押すとその階層の子フォルダーがフライアウトで開く。名前だけで
# 「どの階層の下を見るのか」が分かるよう、セグメント名を含める。
acc-name-breadcrumb-chevron = {$name} のサブフォルダー
# 行の補足情報（種類・サイズ・更新日時）を 1 つの読み上げ文へ連結する区切り。句読点は言語ごとに
# 違うため、コードではなくカタログに置く。
acc-detail-separator = {"、"}
# S3 / S3 互換ストレージ（#407）
s3-connect-dialog-title = S3 ストレージへ接続
s3-connect-dialog-endpoint = エンドポイント:
s3-connect-dialog-port = ポート:
s3-connect-dialog-region = リージョン:
s3-connect-dialog-path = バケット / パス:
s3-connect-dialog-access-key = アクセスキー ID:
s3-connect-dialog-secret-key = シークレットアクセスキー:
s3-connect-dialog-use-tls = HTTPS を使う (推奨)
s3-connect-dialog-plain-warning = ⚠ 平文 HTTP は暗号化されません
s3-connect-dialog-save-credentials = 資格情報を保存する
s3-connect-dialog-connect = 接続
s3-connect-dialog-error-empty-endpoint = エンドポイントを入力してください (例: s3.ap-northeast-1.amazonaws.com)
s3-connect-dialog-error-invalid-port = 有効なポート番号 (1-65535) を入力してください
s3-connect-dialog-error-empty-access-key = アクセスキー ID を入力してください
s3-connect-dialog-error-empty-secret-key = シークレットアクセスキーを入力してください
menu-s3-connect = S3 ストレージへ接続(&3)...
s3-connect-error-title = S3 接続エラー
s3-connect-error-failed = 接続に失敗しました: { $message }
# Seafile（#2537）
seafile-connect-dialog-title = Seafile へ接続
seafile-connect-dialog-server = サーバー:
seafile-connect-dialog-port = ポート:
seafile-connect-dialog-username = ユーザー名 (メール):
seafile-connect-dialog-password = パスワード:
seafile-connect-dialog-otp = 2 段階認証コード (任意):
seafile-connect-dialog-use-tls = HTTPS を使う (推奨)
seafile-connect-dialog-plain-warning = ⚠ 平文 HTTP は暗号化されません
seafile-connect-dialog-save-credentials = 資格情報を保存する
seafile-connect-dialog-connect = 接続
seafile-connect-dialog-error-empty-server = サーバーを入力してください (例: seafile.example.com)
seafile-connect-dialog-error-invalid-port = 有効なポート番号 (1-65535) を入力してください
seafile-connect-dialog-error-empty-username = ユーザー名 (メールアドレス) を入力してください
seafile-connect-dialog-error-empty-password = パスワードを入力してください
menu-seafile-connect = Seafile に接続(&E)...
seafile-connect-error-title = Seafile 接続エラー
seafile-connect-error-failed = 接続に失敗しました: { $message }
seafile-connect-error-otp-required = このアカウントは 2 段階認証を使っています。2 段階認証コードを入力して、もう一度接続してください。
mega-connect-dialog-title = MEGA へ接続
mega-connect-dialog-email = メールアドレス:
mega-connect-dialog-password = パスワード:
mega-connect-dialog-otp = 2 段階認証コード (任意):
mega-connect-dialog-save-credentials = ログイン状態を保存する (セッションを保存)
mega-connect-dialog-connect = 接続
mega-connect-dialog-error-empty-email = MEGA アカウントのメールアドレスを入力してください
mega-connect-dialog-error-empty-password = パスワードを入力してください
menu-mega-connect = MEGA に接続(&K)...
mega-connect-error-title = MEGA 接続エラー
mega-connect-error-failed = 接続に失敗しました: { $message }
mega-connect-error-otp-required = このアカウントは 2 段階認証を使っています。2 段階認証コードを入力して、もう一度接続してください。
mega-connect-error-rejected = メールアドレス、パスワード、または 2 段階認証コードが正しくありません。
seafile-error-encrypted-library = 暗号化ライブラリ「{ $name }」は開けません (解錠には未対応です)
# 転送で運ばれなかった項目の一覧（#1904）。コピーと移動で見出しを分けるのは、
# 移動では「運ばれなかった＝出所に残っている」という含みが増えるため。
transfer-report-title-copy = コピーされなかった項目
transfer-report-title-copy-verify = コピー・検証で問題のあった項目
transfer-report-title-move-verify = 移動・検証で問題のあった項目
transfer-report-title-move = 移動されなかった項目
transfer-report-col-name = 名前
# 出所には親フォルダーを出す。一覧にはトップレベル以外（配下の葉）も並ぶため、
# 名前だけでは同名の項目を見分けられない。
transfer-report-col-location = 出所
transfer-report-col-reason = 理由
transfer-report-reason-skipped = スキップ
transfer-report-reason-failed = 失敗
# 「運ばれたかどうかが分からない」。スキップと畳まないのは、こちらが断定できないため。
transfer-report-reason-unknown = 不明
# 同じフォルダーの中の別の項目が失敗して転送が止まり、一度も試していない（#2632）。
# 「失敗」と畳まないのは、この項目自体には問題が無いため。
transfer-report-reason-not-attempted = 未試行
transfer-report-reason-verify-mismatch = 検証で不一致
transfer-report-reason-verify-unreadable = 検証できず
transfer-report-reason-not-verified = 未検証（サーバー内コピー）
transfer-report-reason-verify-mismatch-move = 検証で不一致（出所を残しました）
transfer-report-reason-verify-unreadable-move = 検証できず（出所を残しました）
transfer-report-reason-not-verified-move = 未検証（出所を残しました）
transfer-report-summary = { $count } 件が運ばれませんでした。再試行する項目にチェックを付けてください。
transfer-report-summary-verify = { $count } 件に問題がありました。再試行する項目にチェックを付けてください。
transfer-report-summary-verify-move = { $count } 件に問題がありました。これらの出所は消さずに残してあります（フォルダー内の 1 件でも問題があれば、そのフォルダー全体を残します）。再試行する項目にチェックを付けてください。
transfer-report-retry = 再試行(&R)
# シェルへ渡す前に外した／渡せなかった項目の理由。
transfer-report-detail-not-queued = 転送を開始できませんでした
transfer-report-detail-same-name = 同じ転送の別の項目と同じ名前です
transfer-report-detail-other-kind = 宛先に同じ名前の別の種類の項目（ファイルかフォルダー）があります
# コピーエンジンが COPYENGINE_E_FILE_TOO_LARGE を返した（#3375）。
transfer-report-detail-too-large = 宛先のファイル システムには大きすぎるファイルです
# 使用中コードの失敗で、Restart Manager が保持者を名指しできた場合（#1348）。
transfer-report-detail-in-use = {$reason}（開いているアプリ: {$apps}）

# 一覧の CSV/TSV エクスポート（#1366）。
op-export-list-title = ファイル一覧のエクスポート
progress-operation-export-list = ファイル一覧をエクスポート
op-copy-dir-tree-title = フォルダー構造のコピー
progress-operation-copy-dir-tree = フォルダー構造をコピー
export-list-progress-collecting = 集めています... ({$count} 件)
export-list-col-name = 名前
export-list-col-path = パス
export-list-col-extension = 拡張子
export-list-col-size = サイズ
export-list-col-modified = 更新日時
export-list-col-created = 作成日時
export-list-col-attributes = 属性
export-list-title = ファイル一覧のエクスポート
export-list-target-checked = 対象: チェックした { $count } 項目
export-list-target-all = 対象: 表示中の { $count } 項目
export-list-format-label = 形式:
export-list-bom = UTF-8 の BOM を付ける（Excel で開く場合）
export-list-columns-label = 出力する列:
export-list-recursive = サブフォルダーの中身も含める
export-list-recursive-unavailable = この一覧ではフォルダーの中を辿れない項目があります
export-list-recursive-search = 検索結果ではサブフォルダーの中身を含められません（ヒットした項目と重複するため）
export-list-save-title = ファイル一覧の保存先
export-list-filter-csv = CSV ファイル
export-list-filter-tsv = TSV ファイル

# ファイルタイプサマリー（#1467）。今の一覧（または選択項目）の拡張子別の内訳。
file-type-summary-title = ファイルタイプサマリー
file-type-summary-col-kind = 種類
file-type-summary-col-group = グループ
file-type-summary-col-count = 件数
file-type-summary-col-size = サイズ
file-type-summary-col-share = 割合
file-type-summary-kind-folder = フォルダー
file-type-summary-kind-no-extension = 拡張子なし
file-type-summary-selection-only = 選択項目のみ(&S)
file-type-summary-total = 全 { $count } 件 / 合計 { $size }
# フォルダーがあるときは必ず但し書きを添える。無いとフォルダーの中身ごと数えた合計に見える。
file-type-summary-total-with-folders =
    全 { $count } 件 / 合計 { $size }（フォルダー { $folders } 件は配下を数えていません）
# 拡張子グループ（`FileTypeGroup`）。サマリーの「グループ」列に出る。
file-type-group-executable = 実行
file-type-group-image = 画像
file-type-group-audio = 音声
file-type-group-video = 動画
file-type-group-document = 文書
file-type-group-archive = 書庫
file-type-group-folder = フォルダー

# 通知履歴の一覧（#1411）。自動消去されたトーストをセッション内の直近 50 件まで見返す。
notification-history-title = 通知履歴
notification-history-col-time = 時刻
notification-history-col-kind = 種別
notification-history-col-message = 内容
notification-history-summary = 直近の { $count } 件を新しい順に表示しています。
# 0 件は件数ではなく専用の文言を出す。「まだ何も出ていない」と「壊れて出せていない」の
# 区別が付かないため。
notification-history-empty = 表示された通知はまだありません。

# 操作ログ（#1449）。再起動をまたいで残るファイル操作の記録を検索・エクスポートする。
operation-log-title = 操作ログ
operation-log-search-label = 検索(&S):
operation-log-col-time = 時刻
operation-log-col-operation = 種別
operation-log-col-origin = 経緯
operation-log-col-outcome = 結果
operation-log-col-target = 対象
operation-log-origin-forward = 通常
operation-log-origin-undo = 取り消し
operation-log-origin-redo = やり直し
# 要約の無い操作（削除など）の対象。先頭の項目名と残りの件数。
operation-log-target-many = { $first } ほか { $count } 件
operation-log-detail-destination = 宛先: { $path }
operation-log-detail-items = 対象（{ $count } 件）:
operation-log-detail-truncated = ほか { $count } 件は記録していません（1 件の操作に残すのは先頭の { $limit } 件までです）。
operation-log-summary = { $count } 件の操作を新しい順に表示しています。
operation-log-summary-filtered = { $total } 件のうち { $shown } 件が一致しました。
# 0 件は件数ではなく専用の文言を出す（通知履歴と同じ理由）。
operation-log-empty = 記録された操作はまだありません。
operation-log-no-match = 一致する操作はありません。
operation-log-export = エクスポート(&E)...
operation-log-export-title = 操作ログのエクスポート
operation-log-export-filter = テキスト ファイル
operation-log-export-done = { $count } 件を { $path } へ書き出しました。
operation-log-export-failed = 書き出せませんでした: { $error }

# 取り消し履歴の一覧（#1463）。履歴の途中の操作を選んで取り消す。
undo-history-title = 取り消し履歴
undo-history-col-time = 時刻
undo-history-col-operation = 操作
undo-history-col-target = 対象
undo-history-col-location = 場所
undo-history-col-status = 状態
undo-history-status-ready = 取り消せます
undo-history-status-not-reversible = 取り消せません
undo-history-status-blocked = 新しい操作と重なる
# $count は先頭の名前を含む合計。残りの件数を受ける op-target-many とは違う（#2980）。
undo-history-more = { $first } など 計 { $count } 件
undo-history-empty = 取り消せる操作はありません
undo-history-summary-none = 取り消す操作を選んでください（複数選択できます）
undo-history-summary-ready = 選んだ { $count } 件を新しい順に取り消します
undo-history-summary-not-reversible = 「{ $operation }」は取り消せません
undo-history-summary-blocked = 「{ $operation }」を取り消すには、同じ項目を変更した新しい操作「{ $by }」も選んでください
undo-history-summary-blocked-irreversible = 「{ $operation }」より新しい「{ $by }」は取り消せない操作のため、「{ $operation }」は取り消せません
undo-history-button-undo = 取り消す
# 仮想ごみ箱の復元画面（#2714）。
virtual-trash-title = 仮想ごみ箱
virtual-trash-col-time = 削除日時
virtual-trash-col-name = 名前
virtual-trash-col-location = 元の場所
virtual-trash-col-status = 状態
virtual-trash-status-ready = 戻せます
virtual-trash-status-partial = 一部のみ削除
virtual-trash-status-unresolvable = 元の場所が不明
virtual-trash-status-unreadable = 記録を読めません
virtual-trash-empty = 仮想ごみ箱に退避された項目はありません
virtual-trash-summary-none = 項目を選んでください（複数選択できます）
virtual-trash-summary-ready = 選んだ { $count } 件を元の場所へ戻します
virtual-trash-summary-partial = 選んだ { $count } 件を戻します。「一部のみ削除」のフォルダーは元の場所に残ったフォルダーと結合し、退避側も残します
virtual-trash-summary-unrestorable = 選んだ項目のうち { $count } 件は元の場所が分からないため戻せません（完全に削除はできます）
virtual-trash-button-restore = 元に戻す
virtual-trash-button-discard = 完全に削除
virtual-trash-button-empty = すべて空にする
virtual-trash-button-open-folder = フォルダーを開く
virtual-trash-error-restore-title = 仮想ごみ箱から戻せませんでした: { $names }

# トーストの種別（`ToastKind`）。一覧の「種別」列に出る。
notification-kind-info = 情報
notification-kind-success = 成功
notification-kind-warning = 警告
notification-kind-error = エラー

# ジョブ完了時アクション（#1460）。進捗ダイアログで選び、全窓のファイル操作ジョブが終わったら
# 取り消せるカウントダウンの後に 1 回だけ実行する。
finish-action-label = 完了時:
finish-action-none = 何もしない
finish-action-sleep = スリープ
finish-action-hibernate = 休止状態
finish-action-shutdown = シャットダウン
finish-action-countdown-title = すべてのジョブが完了しました
finish-action-countdown =
    すべてのジョブが完了しました。{ $seconds } 秒後に「{ $action }」を実行します。
    PC を使い続けるときは［キャンセル］を押してください。
finish-action-countdown-paused =
    応答を待っている画面があるため、カウントダウンを止めています。
    その画面を閉じると、{ $seconds } 秒後に「{ $action }」を実行します。
finish-action-execute-now = 今すぐ実行
finish-action-failed = 「{ $action }」を実行できませんでした: { $detail }
finish-action-orphaned = ジョブの途中でウィンドウが閉じられたため、完了時アクションの予約を取り消しました（そのジョブがいつ終わるかを数えられなくなったため）。
finish-action-unavailable = ジョブの途中で閉じられたウィンドウがあるため、完了時アクションは予約できません。NextFiler を再起動すると予約できます。
finish-action-cancelled-window-closed = カウントダウンを出していたウィンドウが閉じられたため、「{ $action }」の予約を取り消しました。

# ジョブ一覧（#2019）。実行中・待機中のファイル操作ジョブを投入順に出し、選んだ 1 件を止める。
# モードレスなので、開いたまま一覧が更新され続ける。
job-list-title = ジョブ一覧
job-list-col-operation = 種別
job-list-col-target = 対象
job-list-col-submitted = 投入時刻
job-list-col-status = 状態
# 完了したジョブは registry から消えるので一覧に残らない（#450）。「中止しています」は状態の 2 値
# ではなく別の軸——中止を頼んでもワーカーがそのジョブを取り出すまで待機中のままなので、これを
# 出さないと中止ボタンが押しても何も起きないボタンになる（#2019）。
job-list-status-queued = 待機中
job-list-status-running = 実行中
job-list-status-cancelling = 中止しています
job-list-summary = 実行中・待機中のジョブが { $count } 件あります。
# 0 件は件数ではなく専用の文言を出す（通知履歴と同じ判断）。
job-list-empty = 実行中・待機中のジョブはありません。
job-list-cancel-selected = ジョブを中止
# 完了の区画（#2020）。
job-list-col-finished = 完了時刻
job-list-col-outcome = 結果
job-list-completed-header = 完了したジョブ（直近 { $count } 件）
job-list-completed-empty = このセッションで完了したジョブはまだありません。
job-list-outcome-succeeded = 成功
job-list-outcome-incomplete = 一部未転送
job-list-outcome-failed = 失敗
job-list-outcome-cancelled = 中止
job-list-detail-unfinished = 運ばれなかった項目（{ $count } 件）:
job-list-detail-unfinished-verify = コピー・検証で問題のあった項目（{ $count } 件）:
job-list-detail-unfinished-verify-move = 移動・検証で問題のあった項目（{ $count } 件）:
job-list-detail-more = … ほか { $count } 件
