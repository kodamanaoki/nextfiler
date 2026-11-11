# Glossary

The English term for each Japanese term used in NextFiler's UI, documents and comments. It is the
reference for translating documents and comments into English (#2593,
[English Migration Policy](development/english_policy.md)) and for writing new English text.

- **UI terms** are bound to the catalogs by `tests/glossary_test.rs`: each row names one or more catalog
  keys whose Japanese values contain the Japanese term and whose English values contain the English
  term,
  and no English catalog value may contain a word from the *Do not use* column. Changing a UI term
  therefore means changing `assets/i18n/en/nextfiler.ftl` and this table in the same PR.
  Matching ignores case and access keys (`&`).
- **Development terms** do not appear in the UI. They are the words that documents and comments
  use for the design; the *In code* column names the identifier when there is one.

When a concept is missing, add it here in the same PR that first needs it.

---

## UI terms

| Japanese | English | Catalog key | Do not use | Notes |
| --- | --- | --- | --- | --- |
| ペイン | pane | `cmd-view-dual-pane` | | *Single pane* / *dual pane* view. |
| 詳細ペイン | details pane | `menu-view-info-pane` | | |
| プレビュー | preview | `dialog-settings-category-preview` | | The pane is *Preview Pane* in the View > Preview and Details menu. |
| タブ | tab | `dialog-settings-category-tab` | | |
| ツリー | tree | `cmd-view-tree` | | |
| ファイル一覧 | file list | `acc-name-file-list` | | The list of items in a pane. |
| 定番フォルダー | standard folders | `omnibar-go-placeholder` | built-in folders | The well-known folders (Desktop, Documents, Downloads, …) offered by *Go to place*. In code: `BuiltinFolder`. |
| アドレスバー | address bar | `cmd-omnibar-edit` | omnibar, location bar, path bar | *Omnibar* is the code name only. |
| フォルダーバー | folder bar | `menu-view-folder-bar` | | Shows the bookmarks. |
| ドライブ | drive | `acc-name-drive-bar` | | |
| ステータスバー | status bar | `menu-view-status-bar` | | |
| ツールバー | toolbar | `menu-view-toolbar` | | |
| ホーム | Home | `tree-home` | | The start view, a proper name. |
| 登録フォルダー | bookmark | `dialog-settings-category-bookmarks`, `cmd-register-folder`, `acc-name-folder-bar`, `omnibar-go-placeholder` | registered folder | Code and the spec file still say *registered folders* (`registered_folders.md`). |
| ピン留め | Pinned | `tree-section-pinned` | sidebar | The tree section; *Add to Pinned*. |
| 同期フォルダー | synced folder | `tree-section-synced` | sync root, synced root | *Sync root* is the Windows API term; use it only when talking about that API. |
| タグ | tag | `label-col-tags` | | |
| 一時タグ | temporary tag | `cmd-new-temporary-tag` | | Discarded on exit. |
| マーク | mark | `cmd-mark-invert` | | Not the same as the selection (選択, *selection*): marks persist while the cursor moves. |
| ジョブ | job | `cmd-job-list` | | A file operation running in the background. |
| ジョブ一覧 | Job List | `job-list-title` | | The window that lists running, queued and completed jobs (#2019). |
| 注意喚起 | attention | `dialog-settings-category-file-operations-attention` | | Flashing the taskbar button or restoring a minimized window when a window's jobs end or a job waits for input (#2669). The concept is the *attention request*. |
| ごみ箱 | Recycle Bin | `shell-recycle-bin` | trash can, wastebasket | The Windows Recycle Bin, a proper name. A cloud service's own bin is that service's *trash*. |
| 仮想ごみ箱 | Virtual Trash | `virtual-trash-title` | | NextFiler's own bin for locations without a Recycle Bin. |
| 完全に削除 | permanently delete | `op-discard-virtual-trash-title` | | |
| 元に戻す | Undo | `cmd-edit-undo` | | In the Recycle Bin and Virtual Trash the same Japanese means *Restore*. |
| やり直し | Redo | `cmd-edit-redo` | | |
| 書庫 | archive | `file-type-group-archive` | compressed file | A ZIP, 7z, … file. |
| 圧縮 | compress | `cmd-file-compress` | | |
| 展開 | extract | `cmd-file-extract` | unpack, decompress | For an archive. For a tree node the same Japanese means *expand*. |
| 一括リネーム | batch rename | `cmd-batch-rename` | | |
| 名前の変更 | rename | `cmd-edit-rename` | | |
| 接続 | connect | `smb-connect-dialog-connect` | | *Connection* for the noun. |
| 資格情報 | credentials | `sftp-connect-dialog-save-credentials` | | |
| 秘密鍵 | private key | `sftp-connect-dialog-auth-key` | | An SSH key file. |
| SSH エージェント | SSH agent | `sftp-connect-dialog-auth-agent` | | OpenSSH's agent or Pageant, which signs for NextFiler. |
| ホスト鍵 | host key | `sftp-tofu-title` | | The SSH server's public key, pinned on first use. |
| サーバー証明書 | server certificate | `ftp-tofu-title` | | The TLS certificate of an FTPS or WebDAV server, pinned on first use by its fingerprint. |
| 匿名接続 | anonymous connection | `ftp-connect-dialog-anonymous` | | FTP login as `anonymous` without a password of one's own. |
| ログイン | sign in | `cmd-box-login` | login, log in, logout, log out | ログアウト is *sign out*. Japanese uses ログイン for cloud services and サインイン for Windows; English uses *sign in* for both. |
| インクリメンタルサーチ | incremental search | `dialog-settings-category-migemo` | type-ahead | |
| 検索 | search | `cmd-search` | | |
| 絞り込み | filter | `settings-keybindings-filter` | | |
| 即時フィルター | instant filter | `shortcut-special-filter` | immediate filter | The filter typed into a pane that narrows the current list while it is open. Some catalog values still say *quick filter*. |
| フィルターの保持 | held filter | `cmd-toggle-held-filter` | | An instant filter kept across folders. |
| 無人モード | unattended | `dialog-settings-category-confirm-unattended` | | *Unattended mode* in prose: the default action taken without asking on a name conflict (#1448). |
| その場編集 | edit in place | `cmd-edit-rename-inline` | | *In-place editing* in prose: renaming in the list itself. |
| コマンドバー | command bar | `dialog-settings-category-command-bar`, `acc-name-command-bar` | | |
| マスク | mask | `confirm-transfer-mask-note` | | A file-name pattern (`*.txt`). A held filter applied to an operation becomes its mask. |
| 除外 | exclude | `sync-preview-row-skip` | | |
| 並べ替え | sort | `cmd-view-sort-name` | | |
| グループ化 | group | `cmd-view-group-name` | | |
| 隠しファイル | hidden files | `menu-view-show-hidden` | | |
| キーバインド | key bindings | `dialog-settings-category-keybindings` | keymap, key assignment, default assignment | *Hotkey* is only the global hotkey of resident mode. One entry is a *binding* (*default binding*, *no binding*), not an *assignment*; the bare noun cannot be listed under *Do not use* because tag assignments keep it (see 割り当て under Development terms). |
| キーボードショートカット | keyboard shortcuts | `shortcut-help-title` | | |
| ショートカットの作成 | create shortcut | `cmd-create-shortcut` | | ショートカット alone is a `.lnk` file; for keys say *keyboard shortcut*. |
| ユーザーコマンド | user command | `cmd-user-commands` | custom command | |
| エイリアス | alias | `settings-bookmarks-alias-title` | | |
| コマンドパレット | command palette | `shortcut-special-palette` | | |
| ビューアー | viewer | `dialog-settings-category-viewer` | | |
| エディター | editor | `dialog-settings-category-editor` | | |
| 差分ツール | diff tool | `dialog-settings-category-diff` | | |
| ネットワークドライブ | network drive | `cmd-map-network-drive` | mapped drive | |
| プロパティ | properties | `cmd-file-info` | | |
| 設定 | settings | `dialog-settings-title` | preferences | |
| 既定 | default | `settings-keybindings-col-default` | | |
| 項目 | item | `file-verify-col-item` | | A file or a folder. |
| 新しいフォルダー | new folder | `cmd-dir-new` | | |

---

## Development terms

| Japanese | English | In code | Notes |
| --- | --- | --- | --- |
| 仮想パス | virtual path | `VirtualPath` | The path abstraction over every file system. |
| 疑似ルート | pseudo root | `VirtualPath::Physical` holding a scheme-like path (`home://`, `pinned://`, `cloud://`, …) | Home and the tree sections — places that are not a folder on disk. Shell places such as This PC are `VirtualPath::Shell`, not pseudo roots. |
| 疑似 FS | pseudo file system | `src/infrastructure/*_root_filesystem.rs` | The read-only file system behind a pseudo root. |
| 合成ビュー | synthetic view | `VirtualPath::is_synthetic_view` (`Search`, `TagQuery`) | Search results and tag views: a list that is not a folder. Pseudo roots are not synthetic views. |
| 接続型 FS | connection file system | `ConnectionFileSystem` | SFTP, FTP, WebDAV, … — file systems that hold a session. |
| 出所 | source | `src`, `src_fs` | Where a transfer reads from. |
| 宛先 | destination | `dest` | Where a transfer writes to. |
| 着地 / 着地点 | landing | `landing` | Where an item actually ended up, which can differ from the planned destination (renamed, merged). |
| 入口 | entry point | | A path by which the user reaches a behavior (a command, a key, a menu, a drop). |
| 合流点 | merge point | | The place where all entry points meet; the right place for a fix or a check. |
| 経路 | route | | A code path. Do not say *path* for it; *path* is a file path. |
| 割り当て（キー・マウスジェスチャー・修飾キー付きダブルクリック） | binding | `Binding`, `BINDINGS`, `DEFAULT_GESTURE_BINDINGS`, `[mouse_gestures.bindings]`, `[navigation.double_click]` | An entry that maps a key, a gesture or a modified double-click to a command (#2934). Not *assignment*, which is kept for tag assignments, drive assignment (`subst` / `net use`) and Open with (assignment by extension). The verb stays *assign* (*Not assigned*). |
| ジョブレーン | job lane | `JobLane` | |
| オーナードロー | owner-draw | | A control that NextFiler paints itself. |
| モーダルループ | modal loop | | A message loop nested inside a dialog or menu. |
| 投函 | post | `PostMessageW` | As opposed to *send* (`SendMessageW`). |
| 退避 | set aside | | Moving something out of the way so it can be restored. |
| 部分失敗 | partial failure | | |
| 恒久削除 | permanent deletion | | Deletion that cannot be undone. |
| 取り残し | stale paint | | Pixels left over from an earlier draw. |
| 実機検証 | in-app verification | | Checking a change in the running application. |
| 実測 | measurement | | What was observed, as opposed to what the documentation or the Issue says. |
| 変異検証 | mutation check | | Breaking the code on purpose to see that a test fails. |
| 空回り | vacuous | | A check that passes because it checks nothing. |
| 縛る / 固定する | bind / pin | | A test that *binds* a behavior fails when the behavior changes. |
| 器 | container | | Something that holds other items or other values: a folder, a library, a wrapper type. |
| 記述子 | descriptor | | A value that describes how something is shown or handled, such as a column or a section. |
| 台帳 | ledger | | A record kept in order so that later steps can look up what was done or what is in progress, such as the undo history. |
| 門 | gate | | A check placed at the single place every route passes, so that a route that bypasses it fails a test. |
| 降下 | descent | | Walking down from a selected folder to the items under it during a transfer. |
| 引換券 | claim ticket | | A guard that carries an in-progress mark with a request or a result and lowers the mark when it is dropped. |
| 取り消し印 | cancel mark | | A flag set when work is detached or canceled so that a computation still running can see it and stop. |
| 前向き操作 | forward operation | | The operation the user performed, as opposed to its reverse operation. |
| 逆操作 | reverse operation | | The operation that undoes a recorded forward operation. |
| 再適用 | re-application | | Running a recorded forward operation again on Redo. |
| 可逆 / 非可逆 | reversible / irreversible | `is_undoable` | Whether the reverse operation of a record is defined and allowed. |
| 実績 | results | | What a job reports it actually did, item by item, as opposed to what was planned. |
| 完了通知 | completion notification | `CompletePayload` | The message a job sends to the UI thread when it ends. |
| 不透明な locator | opaque locator | `is_opaque_sharing_location` | A location that is kept exactly as given and has no parent or children, such as a sharing link. |
| 読み口 | reader | `ArchiveSource` | The one object through which the bytes of an archive file are read (`Read + Seek`), shared by browsing, creating and extracting. |
| 集中コピー / 集中移動 | flatten copy / flatten move | `TransferPlacement::Flatten`, `Descend::Flatten` | A transfer that puts every item directly under the destination and folds the folders it came from into its name (`2024\a.txt` → `2024_a.txt`). AFxW's 集中複写. |
| 階層再現コピー | hierarchy-preserving copy | `TransferPlacement::KeepFolders` | A transfer that recreates under the destination the folders an item came from. PPx's `-keepdir`. |
| 引き上げ | lift | `Descend::Lift` | Moving the children of a folder up into its parent and removing the folder that became empty. |
| 所在 | location | `RelativeLocation` | Where an item of a list sits: relative to the place the list was taken from (a search result's folder), or an absolute location with its own root (#1772). 場所 is also *location*; 所在 is specifically `RelativeLocation`. |
| 境界パス | boundary path | `VirtualPath::fs_boundary_path` | The string a `VirtualPath` hands to its file system: a local path, an archive's internal path, a `/`-separated server path for the connection file systems, or the canonical URL for the cloud kinds (`gdrive://{id}`, a SharePoint URL, …). |
| 門番 | gatekeeper | | A check inside one function that refuses what must not pass, as opposed to a *gate*, which every route must pass. |
| 退避先 / 退避単位 | set-aside destination / set-aside unit | `virtual_trash_jobs.rs` | Where an item that was set aside now lives, and the folder that holds one deletion's worth of set-aside items (`<root>\<timestamp>\`) in the Virtual Trash. |
| 降下集約 | descent aggregation | `Descend::Flatten` | Expanding the folders marked for a flatten copy / flatten move into the files under them before the transfer is grouped. |
| 畳む | fold | `folded_prefix` | In a flatten copy / flatten move: turning the folders an item came from into a prefix of its name (`2024\a.txt` → `2024_a.txt`). The result is the *folded name*. Elsewhere 畳む is translated by what it does: *deduplicate*, *merge into*, *case-fold*. |
| 後始末 | cleanup | | The step after a job's main work that removes what it left behind, such as the source folders a move emptied. The Virtual Trash's purge of expired set-aside units (掃除) is also *cleanup*. |
| 控え / 控える | note | | Information a job keeps aside to use later, such as the identity of a link right after creation or the landing of an item. |
| 預かり所 | custodian | `ArchivePassword` | The single object that holds the keys of encrypted archives for the whole application. |
| 安定 ID | stable ID | `FileItemModel::source_index` | The index of an item in the model's append-only arena; unlike the display index it does not shift when items are inserted, removed or re-sorted. |
| 表示 index | display index | | The position of an item in the list as shown, after sorting, filtering and grouping. |
| 差分更新 | differential update | | Applying a change to a list item by item (insert, remove, update) instead of rebuilding it. |
| 背景ソート | background sort | | Sorting a large listing on a worker thread before it reaches the UI thread (#540). |
| 自然順 | natural order | | Sorting that compares runs of digits as numbers (`img2` before `img10`). |
| 世代ガード | generation guard | | A counter checked when a late result arrives, so that a result of an earlier request is dropped. |
| 同一性キー | identity key | `identity_key_of` | The string that identifies an item (for tags, history, …), as opposed to the canonical URL used to navigate to it. |
| 埋め草 | stand-in | `UnresolvedFileSystem` | The file system a tab holds when its location could not be resolved, so that it can report why. Elsewhere 埋め草 is translated by what it is, such as *filler* for a placeholder value. |
| 背面タブ | background tab | | A tab that is not the active one in its pane. |
| タグ追従 | tag following | `TagFollowPlan` | Moving tag assignments along with a file operation, so that a moved or renamed item keeps its tags. |
| 付け替え | re-pointing | `TagKeyChange::Moved` | Moving an assignment from an old key to a new one. |
| 照合キー | collation key | | A key built once from a name so that names compare by it instead of by their raw text. |
| 相手 | counterpart | | The item with the same name in the other pane, in a folder comparison or folder sync. |
| 昇格 | elevation | | Running a file operation with administrator rights after the UAC prompt, as the shell does for a protected location. |
| 異常名 | abnormal name | `validation.rs` | A name the ordinary Win32 namespace rewrites or cannot reach, such as one with a trailing period or space (`dotdir.`); it is reached only through `\\?\`. |
| 捕捉 / 捕捉漏れ | capture / missed capture | `Uncaptured` | Recording, from the shell's Post callbacks, what happened to each item of a shell operation (where a transferred item landed, where a deleted item went); a missed capture is an item whose callback did not arrive. |
| 取りこぼし | miss | | An item a job meant to process that is still not done at the end (it still exists, or was not transferred). The job reports the misses by name as its failure (`ItemsNotTransferred`, `ItemsNotDeleted`, …). |
| 顛末 | outcome | | How one item of a shell operation ended, decided from its last Post event. |
| 一過性のネットワークエラー | transient network error | `is_transient_network_error` | A network failure that a retry after a short wait is expected to clear; reading and writing resume instead of failing. |
| 瞬断 | momentary drop | | A network connection that drops for a moment and comes back, the typical cause of a transient network error. |
| 書き口 | writer | `ExtractOutput` | The one object through which extraction writes a file, resuming at the acknowledged position after a transient network error. The counterpart of the *reader*. |
| 単一ルート | single root | `SingleRootProbe` | An archive whose entries all sit under one top-level folder, which extraction can strip. |
| 取得コピー | fetched copy | `fetched_copy_zone` | The local temporary copy of a remote file made so that an application can open it. |
| 偽装名 | disguised name | `RISKY_FINAL_EXTENSIONS` | A file name that hides its real type, such as a double extension (`invoice.pdf.exe`) or a bidirectional control character (#1372, #1987). |
| 帯 | band | | A group of keys or values treated together: the `Ctrl`+letter band of the key bindings, the elapsed-time bands of the list colors. |
| 段 | tier | | A layer of the key bindings by modifier: the unmodified tier, the `Shift` tier, the `Ctrl` tier, the `Alt` tier. In the operation history, 段 is a *step*: one entry that one Undo or Redo consumes. |
| レーン | lane | `intercept_ctrl_in_view`, `intercept_exact_in_view` | One of the separate routes by which a key reaches the key bindings, such as the exact-match lane. Jobs have their own *job lane*. |
| 横取り | intercept | `intercept_ctrl_in_view`, `intercept_exact_in_view` | A view taking a key before the key bindings see it. |
| 素通し | pass-through | `key_mapping::is_pass_through_key` | A key handed on unchanged to the control's default behavior. |
| 常駐運用 | resident operation | `[resident]` | Storing the window in the system tray instead of closing it, and bringing it back with a global hotkey (#1441). |
| 振り分け | dispatch | `[viewer] rules`, `open_rules` | Choosing which application opens an item by its pattern. |
| 材料 | material | | The input something is built or decided from: what a step keeps so that a later step can restore or write something back (what a cloud trash record holds for Undo), or the bytes a hash is computed from. A test's 材料の裏取り (checking the premise it is built on) is a *premise check*. |
| 囮 | decoy | | Something placed next to the target so that a test fails if the code acts on the wrong one: a neighboring test item, or a mock that answers only the wrong request. |
| 受け皿 | catcher | | Something placed in advance to receive what arrives later: a slot that a write fills with the id of the item it created, or a mock handler for the requests of one kind. |
| 退避路 | fallback route | | The route taken when the preferred one cannot be used, such as a full re-fetch when an incremental update cannot catch up. |
| 手放す / 配った先 | release / where it was handed out | `retire` | A connection file system giving up a connection (on disconnect or re-registration), and the holders of the `Arc` it had already handed out, which must no longer be able to operate on it. |
| 付与表 | assignment table | `TagManager` | The table in `tags.toml` that maps an item's key to the tags assigned to it. |
| 窓口 | gateway | `ArchiveReadCoordinator`, `ReplaceOps` | The single entry point every caller goes through for one kind of operation, such as the process-wide entry for reading archive entries for thumbnails. |
| 起動先 | launch target | | The program a launcher starts (a terminal, an external application, a user command). |
| 番兵 | sentinel | | A value placed to mark the end or the absence of something, so that a check can tell it from a real value. |
| 被覆 | coverage | `everything_search::coverage` | Whether Everything's index covers the whole base of a search, which decides whether the search may be answered from it. |
| 世代 | generation | `.bak` | One of the kept copies of the settings file, written before an overwrite so that a broken save can be rolled back. Not the *generation guard*. |
| フラット id 系 / パスベース | flat-id kinds / path-based kinds | `CloudProvider` | Cloud services that address an item by an id with no path (Google Drive, Box) versus by a path (Dropbox). |
| 基準タブ | reference tab | | The tab a tab command acts on: the tab that was right-clicked, or the active tab when run as a command. |
| 照合語 | matching word | | The text typed into an instant filter, matched against item names. |
| 余白メニュー | margin menu | | The right-click menu of the empty area of the tree or the list (not of an item). |
| 反対ペイン / 逆ペイン | opposite pane | | The pane that is not the active one in a dual-pane view. UI labels say *other pane* (*Move Tab to Other Pane*). |
| 預ける | deposit | `ArchivePassword` | Handing the key of an encrypted archive to the custodian for the rest of the session. |
| 基準点 | reference point | | In navigation sync, the pair of locations that later moves are replayed relative to. |
| 逃がす / 迂回 | divert / diversion | `PreparedDispatch` | Opening a navigation in another tab because the current tab is locked. |
| 現在地 | current location | `navigator.get_current_path()` | The folder (or pseudo place) a pane's active tab is showing. |
| 追随 / 追従 | following / follow | `sync_tree_with_current_path` | One view tracking another without being asked: the tree selecting the current location, a tab picking up a reconnected user. Not *tag following*, which moves tag assignments. |
| 実階層 | real hierarchy | | The tree's ordinary drive → folder nodes, as opposed to the same folder appearing under a section (Pinned, Synced folders). |
| セクション見出し | section heading | `drives://`, `cloud://`, `pinned://` | A top-level tree node that groups other nodes and is not itself a folder. |
| 預かり | custody | `ArchivePassword` | The keys the custodian currently holds. |
| 区間 | stage | | One of the phases of the window-state borrow around a modal dialog: before opening, during the modal loop (no borrow), after closing. |
| 後続 | follower | | A request queued behind the one currently prompting for the same archive key. |
| 武装 | arming / arm | `arm_pinned_drag` | Readying a drag of a pinned item so that a drop inside the section reorders instead of moving the real folder. |
| 天井 | ceiling | `is_archive_root` | The top of a file system's own jurisdiction, such as an archive root: above it is another file system, so a walk up for an existing ancestor stops there. |
| 横断集約一覧 | cross-FS aggregated listing | `is_cross_fs_listing` | A list whose rows point at real items on several file systems, such as the Pinned section (`pinned://`) or a tag view; operations resolve the file system per row. |
| 最後の砦 | last line of defense | | The final check that refuses an operation even when every entry point before it missed the case, such as the writability check at submission. |
| 任意選択 Undo | selective Undo | `undo_controller::selective` | Undoing an entry picked from the history list instead of the top one; its *blockers* (阻害元, `undo_blockers`) are the later entries whose items overlap with it. |
| 専用経路 | dedicated route | `CompletionRoute::Dedicated` | A job whose result is carried by a dedicated `AppMessage` variant to the controller that waits for it, so the generic completion handling ignores its completion notification. |
| 任意行 | optional row | `ExtraRowKind` | A row of the file-operation dialog that only some operations show (conflict policy, verification, link kind, …), laid out below the fixed rows. |
| 状態の保存 | state storage | `config_catalog::EXCLUDED` | A `config.toml` key that records the window's or the user's last state (history, tree expansion, last chosen format) rather than a setting, so the All Settings list does not show it. |
| 巡回 | cycle | | The order in which `Tab` or the arrow keys move the focus through a dialog's controls. |
| 陽性対照 / 対照 | positive control / control | | In a test, the case that must pass (or must be refused) so that the test proves it can tell the difference, next to the case under test. |
| 越境 | boundary crossing | | Continuing past the end of the current folder into the neighboring folder (preview advance, slideshow). |
| 送り | advance | | Moving the preview or the slideshow to the next or previous item. |
| 焼く / 焼き直し | bake / re-bake | | Registering an icon (with its tag colors) in an image list, and registering it again after the colors change. |
| 落ち着く | settle | | A step of a command sequence reaching the state where the next step can run; for a window, having no job or command sequence in progress. |
| スプリング遷移 | spring transition | | Entering a folder by holding a drag over it. |
| 据え直す | relocate | | Moving open tabs to the new path of the same place, such as a UNC path after its drive letter is removed. |
| 孤児 | orphan | `finish_action::Ledger` | A window destroyed while it was still processing; its remaining jobs can no longer be counted, so the finish action is withdrawn. |
| 完了時アクション | finish action | `FinishAction` | A power operation (sleep, hibernate, shut down) reserved to run once every window has settled (#1460). |
| 地色ベール | background-color veil | `inactive_dim_alpha` | The translucent layer that dims the inactive pane. |
| 副キー | secondary key | | A later key of a multi-level sort, used when the earlier keys are equal. |
| スプリングローディング | spring-loaded navigation | `SPRING_TIMER_ID` | Holding a drag over a folder until it opens: the tree expands the node (#590) and the list makes a *spring transition* into the folder (#902). |
| ラバーバンド | rubber band | `item_list_view::rubber_band` | The rectangle dragged out from an empty part of the list; the items it intersects are selected and marked (#838). |
| ハイライト選択 | highlighted selection | | The rows drawn as selected in the item view, as opposed to the marks (マーク, *mark*). |
| 起点 / アンカー | anchor | `SelectionManager::anchor`, `SelectionManager::mark_anchor` | The fixed end of a range selection extended with `Shift` (`anchor`). The *mark anchor* (`mark_anchor`) is the stable ID of the row marked last, which *Mark range from last mark* uses as the start of its range (#1346). |
| チェック集合 | check set | `SelectionManager::check_epoch` | The set of marked items held by the item view; its version (`check_epoch`) advances on every write. |
| 表示段 / 梯子 | display tier / ladder | `Ladder` | One step of the view's size order that `Ctrl`+wheel moves along (Details → Medium → Large → Extra Large), and that order itself. |
| 据え付け口 | install point | `install_metrics` | The single function through which new column metrics reach the item view, so that a change of columns is always noticed (#1829). |
| 凍結ドラッグソース | frozen drag source | `FrozenDragSource` | The drag source kept unchanged after a spring transition replaced the list under it, so that the drop still carries the original items (#902). |
| マークの控え | note of the marks | | The marks saved before a file operation (such as a drag) so that *Restore marks* can bring them back (#1394); a drag that carried nothing discards it (#2463). |
| 島 | island | | An opaque surface laid on the Mica or Acrylic backdrop, such as the field of the breadcrumb and the address bar or a menu on its translucent backing (#2609). |
| 隔離 | quarantine | `handler_session` | Refusing to run a preview handler (by CLSID) again while an earlier call of it has not come back, and showing the fallback instead. |
| タブ列 | tab strip | | The row of tabs inside the tab bar, as opposed to the new-tab button and the chevron next to it. |
| 端送り | edge scrolling | | Scrolling the tab bar while a drag is held near its edge (#1257). |
| 滞留 | dwell | | A file drag staying over a tab; after a while it switches to that tab. |
| ヘッダー帯 | header band | `header_band_height` | The band at the top of the main window that stacks the address bar row, the toolbar row (#1505) and the folder bar row (#1431); the Mica backdrop is extended over it. |
| マークサーチ | mark search | `marked_only` | An incremental search that hits only marked items, toggled with `Shift+Space` (#2293). |
| 空きキー | free key | `free_keys_are_documented` | A chord with no default binding in any tier, listed in table 1 of the keyboard spec; pressing it runs no command. Whether it then reaches the control depends on the key and the view (an unbound letter is consumed in the list and passed through in the tree). |
| 束縛表 | binding table | `BINDINGS` | The table of default key bindings. Merged with `[keybindings]` it becomes the *effective binding table*. |
| 昇格（書庫内パス） | promotion | `resolve_native_archive_path` | Resolving a hand-typed native path that runs through an archive file (`C:\work\src.zip\docs`) into an archive-internal path (#1212). Not UAC *elevation*. |
| 掃き出し | sweep | `SweptTempDir`, `sweep_bin_complaint` | In tests, taking back out of the user's real Recycle Bin whatever a test sent there, and failing when anything remains (#1929). |
| 残骸 | leftovers | `reap_orphans` | What a test run that was killed before its `Drop` ran leaves behind (temporary directories, items in the Recycle Bin); the next run's *reaper* (掃除役) collects them. |
| 足場 | scaffold | | Test-only setup that stands in for the parts of the program a test does not exercise, such as a mock window state. |
| 縫い目 / 継ぎ目 | seam | | A point where a test can replace a dependency (a trait, a function pointer, a thread-local) without changing the code under test (被テスト). |
