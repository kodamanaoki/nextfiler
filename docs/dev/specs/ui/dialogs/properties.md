# プロパティ / タイムスタンプ変更ダイアログ 詳細仕様

選択アイテムの情報表示・属性編集・タイムスタンプ変更に関するダイアログの仕様。
制御は `src/presentation/windows/window_state/file_ops_properties.rs` の `FilePropertiesController` が担う。

---

## 1. 3 つの導線

ファイル情報・属性・タイムスタンプは、それぞれ別のキーと処理経路に分かれている。

| キー | 動作 | 経路 | 実体 |
| --- | --- | --- | --- |
| **I** | ファイル情報表示 | `handle_show_file_properties` → `show_path_properties` | Windows シェルの**ネイティブ**プロパティシート |
| **A** | 属性の一括変更 | `handle_show_properties` | 独自の `PropertyDialog`（3 状態属性チェックボックス） |
| **T** | タイムスタンプの一括変更 | `handle_update_timestamp` | 独自の `TimestampDialog`（3 日時ピッカー） |

フォルダーツリーにフォーカスがあるときは、**同じキーが別コマンドへ解決される**（`Scope::Tree`）。
`I` は `handle_show_tree_properties`、`A` は `handle_show_tree_attributes`（#1620）、`T` は
`handle_update_tree_timestamp`（#1527）で、いずれも対象はツリーで選択中のノード 1 件。

> 各キーは [キーボードショートカット](../../operations/keyboard.md) の「ファイル操作」に対応する。

リストの A / T はいずれも**複数選択**（`get_selected_file_items`、選択なしはフォーカス行 1 件）を対象とし、
変更は JobManager 経由で非同期に適用され、**統一 Undo 履歴（#541）**に載る（#939）。非対応 FS では
該当項目が無効化され、まったく対応しない FS では toast を出してダイアログを開かない。

---

## 2. ファイル情報表示（I キー）

`show_path_properties` は、ファイルシステムが `as_shell_actionable()` を返す場合に
`ShellActionFileSystem::show_properties(path, hwnd)` を呼び、**Windows 標準のプロパティシート**
（エクスプローラーと同じダイアログ）を表示する。

- ローカルファイルシステムなど、シェル操作可能な FS でのみ機能する
- 表示内容・タブ構成は OS のプロパティシートに準ずる（全般・セキュリティ・詳細など）

### 2.1 起動 API（`ShellExecuteEx` + IDList）

プロパティシートは **`ShellExecuteW` では開けない**（#1514）。`properties` verb はコンテキスト
メニューハンドラー（`IContextMenu`）経由でしか起動できず、その経路に入るにはアイテムの IDList が
必要という Win32 の仕様による。同一環境での実測でも `ShellExecuteW(hwnd, "properties", …)` は
**31（`SE_ERR_NOASSOC`）** を返し、`ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` はプロパティ
シートの表示まで成功した。

実装は `infrastructure/local_filesystem/shell_action.rs` の `show_properties` 1 か所で、
`ShellFileSystem`（ごみ箱等のシェル名前空間）もここへ委譲する。

- `fMask = SEE_MASK_INVOKEIDLIST` / `hwnd` は呼び出し元ウィンドウ / `nShow = SW_SHOW`
- アイテムは `lpFile` の文字列ではなく **`SHParseDisplayName` で解決した PIDL**（`lpIDList`）で
  指定する。この関数にはローカルの実体パスと、`ShellFileSystem` が持つシェルの**解析名**
  （`::{CLSID}\…`）の両方が入ってくるため、パス形に依存しない指定にして 1 経路で扱う
- PIDL は呼び出し後に `CoTaskMemFree` で解放する

通常の `execute`（実行）・`edit`（編集）は従来どおり `ShellExecuteW` のまま。verb を差し替えたのは
プロパティだけである。リモートファイルの編集（#1458）で終了を追う `shell_edit_tracked`
（`local_filesystem/shell_action.rs`）だけは `ShellExecuteExW`（`SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI`）で、
`hProcess` を返して編集アプリの終了を待てるようにしている。

### 2.2 どの FS で開くか（入口ごと）

**対象がどこに置かれているか**で FS を決める（#1123。かつては入口を問わず
`services.file_system` ＝ `LocalFileSystem` 固定で、クラウド上の項目でもローカルの
`ShellExecuteW` に URL / ID が渡って失敗していた）。実行 `X` の分岐（#857）と同じ考え方。

| 入口 | 関数 | FS の決め方 | 渡すパス |
| --- | --- | --- | --- |
| 一覧 **I**（`IDM_FILE_INFO`） | `handle_show_file_properties` | そのペインの現在 FS（`Pane::get_current_fs`） | `FileItem.path` |
| ツリー **I**（`IDM_TREE_INFO`） | `handle_show_tree_properties` | 選択ノードの `VirtualPath` を `Navigator::resolve_fs` で解決 | `VirtualPath::fs_boundary_path()` |
| IPC `ShowItemProperties` | `handle_show_arg_properties` | `virtual_path_from_arg`（#1078）で解いてから `resolve_fs` | 同上 |

ツリーはペインの現在地と独立に別 FS のノードを指せるため、アクティブペインの FS ではなく
ノード自身のパスから解決する。`Navigator` はスキームだけで FS を選ぶので、どのペインの
ルーターを使っても結果は変わらない。

シェル能力を持たない FS（クラウド / 接続型 / アーカイブ内）では**無反応にせず** toast
（`toast-properties-unsupported`）で非対応を知らせ、FS の解決失敗・プロパティシートの起動失敗は
`ErrorPresenter` へ載せる（severity に応じてトーストかモーダル）。

---

## 3. 属性変更ダイアログ（A キー）

`src/presentation/dialogs/property_dialog.rs` の `PropertyDialog`。選択項目のファイル属性を
**3 状態チェックボックス**（`BS_AUTO3STATE`）で一括変更する独自ダイアログ（#939）。

- タイトルに対象名（単一なら実名、複数なら「N 個の項目」）を表示
- 編集対象の属性（チェックボックス 7 種）:
  - 読み取り専用（`FILE_ATTRIBUTE_READONLY`）
  - 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）
  - システム（`FILE_ATTRIBUTE_SYSTEM`）
  - アーカイブ（`FILE_ATTRIBUTE_ARCHIVE`）
  - インデックスを作成しない（`FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`, #1464）
  - 圧縮（`FILE_ATTRIBUTE_COMPRESSED`, #1464）
  - 暗号化（`FILE_ATTRIBUTE_ENCRYPTED`, #1464）
- **圧縮と暗号化は排他**。NTFS では両方を同時に付けられないので、片方を「付与」にすると相方の表示が
  「解除」へ倒れ、付与を取りやめると倒す前の状態へ戻る（試しに付けただけで相方が「解除」に残ると、
  OK で暗号化済みの項目を復号してしまう）。結果も `AttributeChange::exclusive()` で同じ規則に揃える
  （表示の連動に頼らない）。
  「変更しない」のまま残すと、暗号化済みの項目へ圧縮を付けた新属性が `C | E` になり FS 側が拒否する。
- 各チェックボックスの 3 状態: **中間（変更しない）／チェック（付与）／未チェック（解除）**。
  複数選択の一括変更に合わせ、初期状態はすべて中間（触った属性だけ変える）。
- `show(target_label, font)` は付与/解除マスク（`AttributeChange { set_mask, clear_mask }`）を
  `Option` で返す。全属性が中間なら空（`is_empty()`）で、その場合は何もしない。

### 3.1 適用フロー（非同期ジョブ・Undo 対応）

```text
PropertyDialog.show() で付与/解除マスクを確定
  → 各対象の新属性 = (現在属性 | set_mask) & !clear_mask を UI スレッドで算出（旧属性は Undo 用に捕捉）
  → OperationRecord::SetAttributes を Forward 文脈で Undo 履歴へ登録
  → JobManager::request_change_attributes(entries: Vec<(path, 新属性, mask = set_mask | clear_mask)>, fs)
  → ChangeAttributesJob を Exclusive レーンに投入（進捗通知＋キャンセル対応）
  → ワーカースレッドで各 entry に fs.as_writable().set_attributes_masked(...) を実行
```

属性ビットを持つのはローカル FS のみのため（`supports_attribute_change()` が `true` なのはローカルだけ、
`local_filesystem.rs`）、`WritableFileSystem::supports_attribute_change()` が
`false` の FS（クラウド・接続型・S3・書庫内）では toast を出してダイアログを開かない。Undo は各項目を旧属性へ、
Redo は新属性へ書き戻す（削除を伴わないため部分失敗でも冪等的で安全）。

**失敗した項目は飛ばして残りを続行する**（#2668）。ジョブは失敗をパスごとに集め、1 件でもあれば
`AppError::AttributesNotChanged`（失敗した項目名＋最初の失敗の原因。原因が揃わなければ——OS の
コードやパスが違えば——「最初に失敗した項目の原因」と書く）をモーダルで返す。対象が 1 件だけなら
包まず元のエラーをそのまま返す（どの項目かは利用者に分かっており、`Unsupported` はトーストのまま）。
Undo 記録は従来どおり適用できた項目だけ。
キャンセルは即座に打ち切るが、それまでに失敗があれば集計の通知を優先する。暗号化の解除
（`DecryptFileW`）のアクセス拒否は `AppError::DecryptKeyUnavailable` にする——他ユーザーが暗号化した
項目は EFS の鍵が無く、`WriteAccessDenied` の「管理者権限」の案内では直らないため（ACL の拒否も同じ
コードで届くので文言は断定しない。Home の開発機では EFS が使えず実機未実測）。暗号化済みの項目へ
圧縮を付ける手順も先に復号する（`plan_steps`）ので、圧縮を頼んでもこのエラーが出うる。

**書き戻すのは「その操作が変えたビット」だけ**（#1464）。ジョブは `(パス, 値, mask)` を運び、
ローカル FS は適用時点の実属性を読み直して `(cur & !mask) | (値 & mask)` を書く。mask は順方向が
`set_mask | clear_mask`、Undo / Redo が `旧属性 ^ 新属性`。新属性も Undo 記録も一覧の `FileItem`
（列挙した時点の値）から作るので、絶対値で書くと**古い値が触っていない属性を巻き戻す**——圧縮・暗号化は
実処理を伴うので、「隠しを付けた」操作の Undo が、その後に外部で掛けた暗号化を黙って外すことになる。

**圧縮と暗号化は `SetFileAttributesW` では変わらない**——両ビットを渡しても成功を返して何も起きない
（実測, #1464）。ローカル FS の `set_attributes`（`local_filesystem::crud`）は現在の属性を読み、
差分から手順を組んで（`ntfs_attributes::plan_steps`）圧縮は `FSCTL_SET_COMPRESSION`、暗号化は
`EncryptFileW` / `DecryptFileW` で変える。読み取り専用の項目は先に `R` を外して最後に戻し、
暗号化への切り替えでは圧縮解除を挟まない（`EncryptFileW` が自分で解凍する）。フォルダーへの圧縮・
暗号化はフォルダー自身の属性で、配下へは再帰しない（後から作る子に継承される）。

- 圧縮に対応しないボリューム（FAT / exFAT / ReFS、圧縮を報告しない共有先など。SMB 越しかどうかでなく
  共有先のファイルシステムで決まる——開発機の NAS `L:` は `FILE_FILE_COMPRESSION` を報告しない）や、
  EFS の無い Windows Home での暗号化は
  `ERROR_INVALID_FUNCTION`(1) / `ERROR_NOT_SUPPORTED`(50) で失敗し、`AppError::Unsupported` として
  ジョブの失敗に出る。**ボリュームの能力はダイアログで問い合わせない**——SMB では UI スレッドを
  数十秒止めうるうえ、`GetVolumeInformationW` の暗号化フラグは Home でも立つ（実測）ので判定にならない。
- **API の成功だけでは完了扱いにしない**。`EncryptFileW` は読み取り専用の子を含むフォルダーに対して成功を
  返して暗号化しない（公式仕様。`DecryptFileW` にも同じ形の条件がある）ので、C / E を変えたら実属性を読み
  直し、要求と違えば元へ戻して `Unsupported` にする（成功扱いだとジョブが適用済みとして履歴へ載せる）。
- 途中で止まった項目は、実際の属性を読み直して元の属性へ戻す（best-effort）。暗号化済みの項目へ
  圧縮を付ける手順は「復号 → 圧縮」で、圧縮できないボリュームでは復号だけが済んで止まる。ジョブはこの
  項目を適用済みに数えず Undo にも載らないので、戻さなければ平文のまま残る。
- **既知の制約**: 新属性も Undo 記録も一覧の値から作る。一覧を取った後に外部で暗号化された項目へ圧縮を
  付けると、順方向は（排他の mask で）復号してから圧縮するが、記録の旧値に暗号化が無いので Undo は
  解凍だけを行い、暗号化は戻らない。
- リンク（リパースポイント）の圧縮・暗号化は拒否する（`Unsupported`）。どちらの API もリンク先の実体を
  開くので、リンク自体を対象にする方針（#1402）と食い違い、一覧に出ているのとは別の項目を変えてしまう。

途中キャンセル・部分失敗のときは、ジョブが「実際に適用できたパス」を完了通知へ載せ、履歴にはその
subset だけが 1 操作として積まれる（`ForwardBulkChange`）。適用されなかった項目は Undo/Redo の対象に
ならない。詳細は [Undo/Redo](../../../architecture/undo_redo.md) を参照。

### 3.2 対象の決め方（リストとツリー）

対象と FS を決める部分だけが入口ごとに分かれ、そこから先（能力照会・ダイアログ・ジョブ投入・Undo
登録）は `apply_attribute_change` に合流する（#1620。タイムスタンプ側の [§4.2](#42-対象の決め方リストとツリー)
と同じ形で、疑似ノードを弾く `tree_target` も共有する）。

**合流点はそこで能力照会と対象の確定までを行い、ダイアログは投函して開く**（#1940）。
`apply_attribute_change` は `&mut WindowState` を握っており、`run_modal_loop` はその借用と重なる。
ダイアログ表示・ジョブ投入・Undo 登録は配送先の `open_attribute_change`（`&mut WindowState` を
引数に取らない）が持つ。

| 入口 | 対象 | FS |
| --- | --- | --- |
| リスト（`IDM_FILE_PROPERTIES`） | 選択項目（無選択ならフォーカス行）。`..` は除外 | アクティブペインの現在 FS |
| ツリー（`IDM_TREE_ATTRIBUTES`） | 選択ノード 1 件 | ノードの `VirtualPath` から解決（#1123） |

ツリー側は対象パスと FS を**同じ `VirtualPath` から**導く。FS へ渡すのは `fs_boundary_path()`
（#1545 / #963 / #870）。セクション見出しとクラウド疑似ルートは実体を持たないため、能力照会の
手前で落として警告トーストを出す。

**実ドライブのルート（`C:\`）も対象外**とし、同じ警告トーストで返す（#1620）。疑似ルート判定は
通ってしまう（実在するローカルパスなので）ため、この入口が別に落としている。理由は 2 つあり、
どちらも実測にもとづく:

- 旧属性を取れない。`get_item` の実装は `FindFirstFileW` 一本で、Win32 の仕様としてルート
  ディレクトリは検索できない（`FindFirstFileW(r"C:\")` は `ERROR_FILE_NOT_FOUND`）。ツリーには
  実ドライブのノードが並ぶので、旧属性の唯一の供給元が落ちるこの経路を入口で塞ぐ。
- 書けても書かせない。`GetFileAttributesW(r"C:\")` は `0x16`（`HIDDEN | SYSTEM | DIRECTORY`）を
  返す。これを編集させるとドライブ自身の隠し/システム属性を書き換えることになり、「ドライブの
  実属性は素通ししない」（#1571）という方針に反する。

エラー通知ではなく非対応トーストで返すのは、これが失敗ではなく仕様上の対象外だからである。

**ツリー入口は旧属性を FS から読み直す**。ダイアログは現在の属性を初期値に取らない（3 状態の初期値は
常に「変更しない」）ので、`get_item` を呼ぶのは Undo の `old_attributes` のためだけで、対応 FS
（＝ローカル）に限って問い合わせる。取得に失敗したら通知してダイアログを開かない——ツリーには
`FileItem` が無く、ここが旧属性の唯一の供給元だからである。0 を積んで進むと、属性側の旧値を見ない
`is_undoable`（#1621。ビット集合に「空」を表す値が無いため）が可逆と判定し、`Z` が**全属性クリアを
書き戻す**。日時側の「黙った no-op」と違い能動的な破壊になる。

---

## 4. タイムスタンプ変更ダイアログ（T キー）

`src/presentation/dialogs/timestamp_dialog.rs` の `TimestampDialog`。作成/更新/アクセスの
**3 日時を個別に**編集する独自ダイアログ（#939）。日時の決め方は**絶対指定**と**相対シフト**の
2 モードで、上端のラジオで選ぶ（#1465。[§4.4](#44-相対シフト時計ズレ補正)）。

- 3 行構成。各行 = 「変更する」チェックボックス + `DateTimeField`
  - `DateTimeField`（`components/date_time_field.rs`）は自前描画の日時入力欄（#996）。
    値・書式・選択フィールドを自分で持ち、配色は `dialog_theme` のパレットから取るため
    ダークテーマへ追随する（Win32 `SysDateTimePick32` は `DarkMode_*` のテーマクラスが無く、
    `WM_CTLCOLOR*` も `NM_CUSTOMDRAW` も使えないため暗色化できなかった）
  - 書式は `"yyyy-MM-dd HH:mm:ss"`。←→ でフィールド送り、↑↓／ホイール／右端のスピンボタンで増減、
    数字キーで直接入力（桁が埋まると次のフィールドへ送る）、Home/End で下限/上限。
    TAB・ENTER・ESC はダイアログマネージャへ渡す
  - 年月を動かすと日は月末へ丸める（3/31 → 4/30、うるう年の 2/29 → 2/28）
  - チェックした行のみ適用対象。入力欄はチェック時だけ有効化される（相対シフトでは日時そのものを
    指定しないので、モードが「日時をずらす」の間は**チェックしていても無効**）
- 初期値はフォーカス中アイテムの各日時（更新日時は `last_modified`、作成/アクセス日時は
  3 種対応 FS でのみ `read_timestamps` で読み取る。取得できない場合は現在時刻）
- `show(initial, support, font)` は `TimestampChangeSpec` を `Option` で返す。絶対指定なら
  `Absolute`（「チェックした種別のみ `Some`」の `FileTimestamps`）、相対シフトなら
  `Relative`（チェックした種別の集合 `TimestampKinds` とシフト量 `TimestampShift`）

### 4.1 適用フロー（非同期ジョブ・Undo 対応）

```text
TimestampDialog.show() で変更のしかた（TimestampChangeSpec）を確定
  → 旧日時（変更する種別のみ）を read_timestamps / last_modified で捕捉（Undo 用）
  → 新日時を決める（絶対指定はその値、相対シフトは「その項目の旧日時 + シフト量」）
  → OperationRecord::UpdateTimestamps を Forward 文脈で Undo 履歴へ登録
  → JobManager::request_update_timestamps(entries: Vec<(path, FileTimestamps)>, fs, hwnd)
  → UpdateTimestampsJob を Exclusive レーンに投入（進捗通知＋キャンセル対応）
  → ワーカースレッドで各 entry に fs.as_writable().update_timestamps(...) を実行
```

ダイアログを開く手前（能力照会・対象の決定）と、確定後の展開・投入は
`apply_timestamp_change` / `submit_timestamp_change` に分かれている。**モードによって分かれるのは
新日時の作り方だけ**で、旧日時の捕捉・履歴の登録・ジョブ投入はどちらも同じ道を通る。

3 種すべて未チェック（＝変更なし）の場合は何もせず early return する。相対シフトでは**シフト量が 0**
のときも同じ扱い。Undo は各項目の旧日時（変更した種別のみ）へ、Redo は新日時へ書き戻す。相対シフトでも
記録するのは絶対値の新旧日時なので、Undo / Redo の形はモードで変わらない。

**失敗した項目は飛ばして残りを続行する**（#2672）。ジョブは失敗をパスごとに集め、1 件でもあれば
`AppError::TimestampsNotChanged`（失敗した項目名＋最初の失敗の原因。原因が揃わなければ「最初に失敗した
項目の原因」と書く）をモーダルで返す。対象が 1 件だけなら包まず元のエラーをそのまま返す。
Undo 記録は適用できた項目だけ。キャンセルすると次の項目へは進まない（処理中の 1 件は止まらない）が、
それまでに失敗があれば集計の通知を優先する。接続そのものを失ったら（`is_connection_lost`）残りは試さず、
変更できなかった項目に含める（続行すると残り全件が 1 件ずつ再接続・再認証を試みる）。
名前は投入側が運ぶ表示名（クラウドのフラット ID パスでは `file_name` が ID になるため）。

**旧日時を捕捉できなかった項目を含む操作は、記録は残るが Undo できない**（#1621）。Undo は旧日時を絶対値で
書き戻すため、変更した種別の旧値が無いとその種別は据え置きになり、3 種とも欠ければ成功扱いの no-op
（＝「取り消した」と見えて値が戻らない）になる。旧値は `read_timestamps` を実装する FS（ローカル、および ZIP 書庫〔#1477。`archive_filesystem/writable.rs`〕）以外では
`FileItem.last_modified` が唯一の供給元なので、Google Drive が `modifiedTime` を返さない項目で空になりうる。
1 件でも欠けたら操作ごと不可とし、`Z` は「取り消せません」と返す。対象が 1 件のツリー入口は、旧日時を
取れない時点で操作を始めない（#1527）。属性側は旧値が必ず実測値（列挙 / `get_item` の
`dwFileAttributes`、全属性を落としても `FILE_ATTRIBUTE_NORMAL`）になるため同じ判定を置いていない
——実測値を取れない経路を作らないことが前提で、ツリー入口も取得失敗なら始めない（[§3.2](#32-対象の決め方リストとツリー)）。詳細は
[Undo/Redo](../../../architecture/undo_redo.md) を参照。

reparse point（ジャンクション / シンボリックリンク）に対しては**リンク自体**の日時を読み書きする。
ガードは `local_filesystem::crud` 側（`FILE_FLAG_OPEN_REPARSE_POINT`, #1402）にあるので、入口が
増えても効く。

### 4.2 対象の決め方（リストとツリー）

対象と FS を決める部分だけが入口ごとに分かれ、そこから先（能力照会・ダイアログ・ジョブ投入・Undo
登録）は `apply_timestamp_change` に合流する（#1527）。属性側の [§3.2](#32-対象の決め方リストとツリー)
と同じく、**合流点は能力照会と対象の確定まで**で、ダイアログ以降は投函先の `open_timestamp_change`
が持つ（#1940）。

| 入口 | 対象 | FS |
| --- | --- | --- |
| リスト（`IDM_FILE_TIMESTAMP`） | 選択項目（無選択ならフォーカス行）。`..` は除外 | アクティブペインの現在 FS |
| ツリー（`IDM_TREE_TIMESTAMP`） | 選択ノード 1 件 | ノードの `VirtualPath` から解決（#1123） |

ツリー側は対象パスと FS を**同じ `VirtualPath` から**導く。FS へ渡すのは `fs_boundary_path()` で、
表示・ログ用の `to_path_buf()`（接続型では正規 URL、アーカイブでは `書庫.zip\内部パス`）を渡すと
#870 の取り違えになる（#1545 / #963）。セクション見出しとクラウド疑似ルートは実体を持たないため、
能力照会の手前で落として警告トーストを出す。

### 4.3 FileSystem 側の対応（能力照会）

`WritableFileSystem` の能力照会でダイアログのフィールド活性を制御する（#939）:

| ファイルシステム | `timestamp_change_support()` | 実装 |
| --- | --- | --- |
| ローカル | `All`（作成/更新/アクセス） | `CreateFileW` + `SetFileTime`（`local_filesystem/crud.rs`） |
| Google Drive | `ModifiedOnly`（更新日時のみ） | `PATCH /files/{id}` `{ "modifiedTime": ... }` |
| Box | `ModifiedOnly`（更新日時のみ） | `PUT /files\|folders/{id}` `{ "content_modified_at": ... }`（#1847。`web_link` だけは `Unsupported`） |
| pCloud | `ModifiedOnly`（更新日時のみ） | 自分自身への `copyfile`（`fileid` / `tofolderid=<親>` / `toname=<自分の名前>` / `mtime`。`noover` は付けない。`ctime` に `stat` の作成日時を渡し直して作成日時を保つ。fileid は変わらない。#2534、[pCloud 仕様](../../filesystem/pcloud.md)） |
| SFTP | `ModifiedOnly`（更新日時のみ） | `SSH_FXP_SETSTAT`（#1828） |
| FTP / FTPS | `ModifiedOnly`（更新日時のみ） | `MFMT`（#1828。**任意拡張**なので後述） |
| ZIP 書庫の中 | `ModifiedOnly`（更新日時のみ） | 書庫のエントリの更新日時（DOS 日時 / 拡張フィールド）を書き換える（`archive_filesystem/writable.rs`、#1477。書き込み可なのは物理書庫の ZIP だけ） |
| OneDrive / SharePoint / Dropbox / WebDAV / S3 / Seafile / MEGA / WPD | `None`（非対応） | ダイアログの日時フィールドを全無効化 |

**FS 名と宣言の対応を並べた一覧は、文書側ではこの表だけにする**（#1862）。ほかの節・ほかの
文書は名前を並べ直さずここへリンクする。#1828（SFTP / FTP）と #1847（Box）で 2 回続けて、
散在した写しのほうが取り残された——直した本人が触った節だけが更新され、離れた写しが
実装と逆のことを言い続けた。この表と実装の一致は `tests/timestamp_support_doc_test.rs` が
宣言側から測って突き合わせる。

接続型（SFTP / FTP）の宣言は**プロトコルごと**に持つ（`ConnectionProvider::timestamp_change_support()`。
共通の `ConnectionFileSystem` はそれを素通しする）。機構が別々で、共通層で一律に決められないため。

- **SFTP** … `SSH_FXP_SETSTAT`。ファイルにもフォルダーにも効く。プロトコルの属性は更新日時と
  アクセス日時しか持たない（作成日時が無い）ので `ModifiedOnly`。`ACMODTIME` フラグは
  **両方を対で送る**仕様のため、更新日時だけを変えるときも現在のアクセス日時を読んで詰め直す
  （省くと 1970-01-01 が書き込まれる）。日時は 32 ビット符号なし秒なので、1970 年より前と
  2106 年以降は**送る前にエラー**にする（丸めると別の日時が入る）。
  次の 2 つは**送らずに失敗**させる——更新日時だけを変えるという約束を守れないため:
  - **シンボリックリンク、および種別を確定できない項目**。v3 に `lsetstat` が無く `SETSTAT` は
    リンクを辿るので、送るとリンクではなく**リンク先の実体**の日時が変わる
    （[reparse point はリンク自体](#4-タイムスタンプ変更ダイアログt-キー)という規約に反する）。
    種別ビットは `permissions` に入っているため、**それを返さないサーバーではリンクかどうか
    判定できない**。「リンクではない」と言い切れないものは送らない。
  - **サーバーが日時を返さない項目**。現在のアクセス日時を詰め直せず、送れば 1970-01-01 に
    潰れる。`ACMODTIME` は 1 ビットなので、落ちるときは 2 つ揃って落ちる。
- **FTP / FTPS** … `MFMT`（UTC の `YYYYMMDDHHMMSS`）。**サーバー任意の拡張**で、対応しない
  サーバーは 500 / 502 を返す（これは `Unsupported` として報告する）。対応していてもフォルダーを
  拒むサーバーがある。「送ってみるまで分からない」ので能力宣言では閉じず、失敗として扱う。
- **WebDAV** … `getlastmodified` は保護プロパティ（RFC 4918 §15.7）で書き換えられないため `None`。

`All` 未満の FS では未対応の日時フィールド（作成/アクセス）が無効化され、`None` の FS では T キーが
toast を出してダイアログを開かない。作成/更新/アクセス日時の読み取り（初期値・Undo 旧値）は
`WritableFileSystem::read_timestamps()`（ローカルは `std::fs::symlink_metadata(resolved_item_path(path))`、
`local_filesystem/crud.rs`）で行う。

### 4.4 相対シフト（時計ズレ補正）

デジカメの時計ズレのように、**元の日時を基準に一定量だけずらす**指定（#1465）。上端のラジオで
「日時を指定」（従来どおりの絶対指定・既定）と「日時をずらす」を選ぶ。ずらす量は 3 種に共通の
1 つで、**どの日時をずらすかは従来どおりチェックボックスが決める**。

構文の解釈と適用は `src/domain/timestamp_shift.rs` の `TimestampShift` だけが持つ。

```text
[±]Y:M:D [±]H:M:S    2 群 = 日付部 + 時刻部
[±]H:M:S             1 群 = 時刻部のみ
```

- 符号は**群ごと**に付き、省略すれば `+`。各群は必ず 3 要素で、`1:30` のような省略形は読まない
  （「1 分 30 秒」と「1 時間 30 分」のどちらに倒しても半分の利用者が黙って別の量をずらす）
- 1 群を時刻部と読むのは、時計ズレ補正でずらしたいのがほぼ時分秒だからで、Directory Opus の
  Time Shifting とも一致する（`+1:30:00` = 1 時間 30 分進める、`-0:0:1 0:0:0` = 1 日戻す）
- 年・月・日は**暦の加算**、時・分・秒は**絶対時間の加算**。年月を動かした先に日が無ければ月末へ
  丸める（`DateTimeField` の上下キーと同じ規約）。「1 日戻す」は 24 時間ではなく前日の同じ時刻
- 夏時間のある地域では、**壁時計を経由するのは暦の成分を実際に動かすときだけ**。2 回来る 1 時間へ
  着地したら早いほうを採り、存在しない 1 時間へ着地したらその項目を外す。年月日が 0 のシフト
  （時刻部だけの指定）は元の瞬間をそのまま基準にする——解き直すと、2 回来る 1 時間の後半に居た
  瞬間が前半へ 1 時間巻き戻り、「30 分進める」が「30 分戻す」になる。開発機のタイムゾーン（日本）
  では夏時間が無くこの分岐を通らないので、検証用のタイムゾーンを型で差し込んでテストしている
- 入力欄の初期値 `0:0:0 0:0:0` は**書式の見本を兼ねる**。読めない綴りで OK を押すとメッセージを
  出して**ダイアログを閉じない**（種別を 1 つもチェックしていなければ、押しても何も起きないので
  綴りは読まない）

**元の日時を求められない項目は、その項目ごと対象から外し、件数をトーストで知らせる。** 外す条件は
2 つあり、どちらも「変更する種別のうち 1 つでも」で判定する（[§4.1](#41-適用フロー非同期ジョブundo-対応)
の `submit_timestamp_change`）:

- 旧日時が無い。`read_timestamps` を実装する FS（ローカル・ZIP 書庫）以外では `FileItem.last_modified` が
  唯一の供給元で、Google Drive が `modifiedTime` を返さない項目では空になる
- シフト結果が表現できる範囲（1601〜9999 年）を外れる。書き込めても日時ピッカーで表示・編集できず、
  Undo するまで手が出せなくなる

種別ごとに落とさず**項目ごと**に落とすのは、「作成日時だけずれて更新日時は元のまま」という中途半端な
結果が黙って残るのを避けるため（#1621 が嫌った黙った no-op と同じ形）。一方で、ツリー入口（#1527）の
ように「1 件でも欠けたら始めない」にはしない——リスト入口は対象が複数あるので、旧日時を取れた項目まで
巻き込んで止めるのは行き過ぎになる。可逆性の判定（#1621）が操作全体を不可にしつつ記録は残すのと同じ按分。

---

## 5. 関連ドキュメント

- [キーボードショートカット](../../operations/keyboard.md)
- [ファイル操作ジョブ](../../../architecture/file_operation_jobs.md) — `UpdateTimestampsJob` の実行モデル
- [プログレスダイアログ](progress.md)
