# WPD（MTP/PTP デバイス）アクセス機能 詳細仕様

NextFiler における、USB でつないだスマートフォン・デジタルカメラ（MTP/PTP）へのアクセス機能の詳細仕様（#1401）。
実装は `src/infrastructure/wpd_filesystem.rs` と `wpd_filesystem/`、「デバイス」セクションは
`src/infrastructure/devices_root_filesystem.rs`。

> [!IMPORTANT]
> WPD は他の接続型（SFTP / FTP）と次の点が違う。
>
> 1. **保存する接続も資格情報も無い。** デバイスはつながっていれば OS が列挙するので、解決のたびに列挙して名前で引く。
> 2. **オブジェクトはパスでなく ID で指す。** 名前からの解決は 1 段ずつの列挙になり、デバイスとの往復が高くつくのでキャッシュする（[§4](#4-パス--オブジェクト-id-の解決)）。
> 3. **「既存オブジェクトの中身を差し替える」操作が無い。** 上書きは「古いものを退避名へ改名してから書き、確定したら退避を消す」（[§5](#5-書き込みと上書き)）。

実機（実際の端末）の動作は自動テストの対象外で、手動で確かめる（[§9](#9-テスト)）。

---

## 1. 位置づけ

シェル名前空間（エクスプローラーの「PC」配下に出る端末）を経由しない。シェル項目から中身を読み書きする経路が
`ShellFileSystem` に無く、MTP の解析名（`\\?\usb#…`）が `\` を含んで親の計算も崩れるため、WPD COM API を直接呼ぶ。

接続型 FS 基盤③（`ConnectionFileSystem<P>` + `ConnectionProvider`、[基盤の要約](../../development/filesystem_requirements.md)）に載せる。

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `WpdProvider` | `wpd_filesystem/provider.rs` | `ConnectionProvider` 実装。1 プロバイダー＝1 デバイス（PnP ID）。パス→ID のキャッシュ（`ObjectIdCache`）を持つ |
| `WpdSession` | `wpd_filesystem/com.rs` | 開いたデバイス 1 本ぶんの COM 操作。COM の型はこのファイルの外へ出さない |
| `ObjectIdCache` / `ObjectSource` | `wpd_filesystem/object_tree.rs` | デバイス内パス→オブジェクト ID の解決とキャッシュ。COM に触らず、列挙は `ObjectSource` 越し |
| `WpdReader` / `WpdWriter` | `wpd_filesystem/transfer.rs` | 転送ストリームの `Read` / `Write` 橋渡し |
| `WpdDevices` / `connected_devices` / `assign_names` | `wpd_filesystem/devices.rs` | 接続中デバイスの列挙・名前付け・`wpd://` の解決 |
| `build_devices_children` | `devices_root_filesystem.rs` | 「デバイス」セクション（`devices://`）の子 |

---

## 2. URL とデバイス名

```
wpd://<デバイス名>/<ストレージ>/<フォルダー>/…
```

`VirtualPath::Wpd { device, path }`。`device` は URL のホスト部、`path` はデバイス内パス（必ず `/` 始まり・`/` 区切り、ルートは `/`）。

- ポートも認証も無いので、接続型の `RemoteFamily` には入れず **`REMOTE_SCHEMES` に載せない**。パーサー（`parse_wpd`）が独自の接頭辞として扱う。
  スキーム名の綴りは大文字小文字を区別しない。
- `wpd://dev` と `wpd://dev/` はどちらもデバイスのルート。デバイス名が空の `wpd://` は不正な URL として他の分岐に任せる。
- デバイス名・パスの各セグメントはパーセント符号化して書き出し、解析でデコードする（空白・日本語・括弧を含みうる）。
- デバイス名の照合は**大文字小文字を無視**する（`VirtualPath` の等値比較も `WpdDevices::resolve` も ASCII の大文字小文字を区別しない）。
- ルート（`/`）の親は `devices://`（「デバイス」セクション見出し）。ルート `/` の表示名はデバイス名、それ以外は末尾の区間。

### 2.1 デバイス名の付け方

URL のホスト部には利用者向けの名前（OS が返す**フレンドリ名**）を使う——アドレスバーで読めて手で打て、履歴にもそのまま残るため。
`assign_names` が列挙結果に名前を付ける。

- 並びは **PnP ID 順**。PnP ID は端末のシリアル番号を含むので、同じ 2 台がつながっている限り、抜き差ししても同じ側に同じ名前が付く。
- 名前は**そのときつながっている顔ぶれ**で決まる。同名の端末が後から加わる・外れると既存の端末の名前が変わり、開いていたタブ・履歴の `wpd://名前/…` は別の端末を指しうる。`WpdDevices::resolve` は名前が変わった端末の `ConnectionFileSystem` を作り直す（古い名前の FS を使い回すと、一覧の各行が古い名前＝別の端末の場所を名乗る）。
- 名前の中の `/` と `\` は `_` にする（パスの区切りと読まれるため）。前後の空白は落とす。空になったら `Device`。
- 同じ名前（大文字小文字を区別しない）が続いたら、2 台目以降に ` (2)`, ` (3)` … を付ける。番号付きの名前が別の端末の実名と重なる場合は次の番号へ進む。

---

## 3. 「デバイス」セクション（`devices://`）

ツリーの見出し「デバイス」（表示順は WSL の直後）。実装はセクション記述子（`scheme_registry`）の 1 件で、`SectionRootFileSystem` が `build_devices_children` を子の供給元として使う。

- 子は接続中の各デバイスで、行き先は `wpd://<デバイス名>/` の正規 URL（`FileItem::path` がそのまま完全なロケーション）。
- **0 台でも見出しを出す**（WSL・同期フォルダーは該当が無いと出ないのと違う）。デバイスは起動後に抜き差しされ、見出しが入口になるため。
- 列挙（`connected_devices`）は OS の PnP 一覧を読むだけでデバイスとは通信しないので UI スレッドから呼べる。失敗はログに残して空を返す。
- **ツリーの子は起動時の列挙**（`build_tree_roots`）から始まり、抜き差しのたびに差分で付け外される（§3.1）。**一覧（`devices://` を開く）はその都度列挙する。**
- 祖先チェーンは `parent()` を辿るだけで `devices://` → `wpd://dev/` → … とつながる。

### 3.1 抜き差しの自動反映（#2758）

- 窓ごとに `RegisterDeviceNotificationW` で `GUID_DEVINTERFACE_WPD` のインターフェースの到着・取り外しを登録する（`WM_CREATE` で登録、`WM_DESTROY` で解除）。
  `WM_DEVICECHANGE` の `DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE` のうち WPD のインターフェース通知だけを拾う（`wpd_device_controller.rs`）。
- 通知を受けたら前回の列挙と今回の列挙を **PnP ID で**突き合わせる（`diff_device_snapshots`）。差は「抜けた」「名前がずれた（同名の端末の増減で ` (2)` の付け替わりが起きる）」「加わった」の 3 種。端末とは通信せず、OS の PnP 一覧を読むだけである。
- ツリーの「デバイス」の子は差分で付け外す（`TreeController::refresh_devices_section`）。変わらない端末のノードは作り直さないので、展開は畳まれない。並びは PnP ID 順。
- タブの処置:

| 状況 | アクティブタブ | 背面タブ |
| --- | --- | --- |
| `devices://` を開いている | 読み直す | 触らない（切り替え時に再列挙される） |
| 抜かれた端末を開いている | 読み直す。`AppError::DeviceNotConnected`（F5 と同じ扱いでトースト） | 触らない（切り替え時に再列挙される） |
| 開いていた端末が戻った | 読み直す（戻った端末の中身が出る） | 触らない |
| 名前がずれた端末を開いている | 端末に追従し、URL を新しい名前の同じ場所へ書き換えて遷移する | 列挙せずに URL を新しい名前へ据え直す |

- タブがどの端末を開いているかは URL の名前でなく、**タブが掴んでいる FS の PnP ID** で決める（`WpdDevices::device_id_of`）。抜いた端末のタブは URL を変えずに残り、その間に同じ名前を別の端末が引き継ぎうるため。
  別の端末が同じ名前でつながっても、そのタブは読み直さない（それはタブの端末ではない）。FS から端末が分からないタブ（起動時の復元で解決できなかったもの）だけは、名前で突き合わせる。
- 列挙に失敗したら何もしない（前回の列挙も据え置く）。失敗を 0 台と読むと全台を「抜けた」と扱ってしまう。
- アクティブタブが一覧の列挙中なら、読み直しは捨てずに控え、その列挙が（成否を問わず）終わってから流す（`WpdDeviceController::resume_deferred`）。抜いた直後に挿し直すと、戻ったことによる読み直しが先の列挙に重なるため。進行中の列挙は利用者の移動のこともあるので差し替えない。
- 対象外: `wpd://` を基点にした検索結果のタブ、抜いた端末の接続プールの破棄、履歴（戻る／進む）の URL。名前がずれた後に履歴で戻ると、その名前を今持っている端末へ行く。

---

## 4. パス → オブジェクト ID の解決

WPD のオブジェクトは MTP のオブジェクトハンドル由来の不透明な ID で指す。`/内部共有ストレージ/DCIM` を ID へ引くには、ルート（ID `DEVICE`）から
1 段ずつ子を列挙して名前で照合する。この規則は `ObjectIdCache`（`object_tree.rs`）が持つ。

| 規則 | 内容 |
| --- | --- |
| ルート直下 | 機能オブジェクト（ストレージ）だけを見せる。ストレージはフォルダーとして降りられる |
| 最長接頭辞 | キャッシュにある最長の接頭辞から先だけを列挙で引く |
| 列挙済みフォルダーの不在 | 子を全件列挙して記録したフォルダーに無い名前は、列挙し直さず `PathNotFound`。コピーで新しい名前を書くたびに宛先（DCIM なら数千件）を引き直さないため |
| `list_dir` | **常に列挙し直し**、記録を差し替える（前回あって今回無い子は配下ごと捨てる）。端末側の変化は一覧の再読み込みで見える |
| 古い ID | 解決の途中でキャッシュ由来の ID の子を引けなかったら、その接頭辞以下を捨ててルートから 1 回だけ引き直す。解決し終えた ID が古かった場合は `with_object` が `PathNotFound` を見て 1 回だけ引き直す。不在で失敗した操作は何も起こしていないので書き込みでも繰り返してよい |
| 開き直し | `connect`（デバイスを開いたとき）に**記録をすべて捨てる**。MTP のオブジェクトハンドルはセッションをまたいで保たれる保証が無く（Android は接続ごとに振り直す）、抜き差し前の ID が実在する別のオブジェクトを指しうる——その場合は操作が成功してしまい、`PathNotFound` による引き直しの合図が出ない。抜き差しで古いセッションは切断エラーになり、プールが開き直すので必ずここを通る |
| 作成・改名・削除 | 作成・改名の直後は 1 件を記録し、削除・改名元はその配下ごと捨てる |
| 区切り | `/` と `\` を区切りとして受け、空要素は捨てる |

名前はオブジェクトの `WPD_OBJECT_ORIGINAL_FILE_NAME`（実名）。ストレージ（機能オブジェクト）は `WPD_OBJECT_NAME` しか持たないのでそちらへ落ち、
どちらも無ければ ID を名前にする。サイズはファイルだけ、日時は `WPD_OBJECT_DATE_MODIFIED`（端末のローカル時刻を UTC へ直す。0 は「値なし」）。

デバイスのルート `/` の `stat` はデバイスと通信せずディレクトリを返す。

---

## 5. 書き込みと上書き

`open_write` は `WpdWriter` を返す。

- `size_hint` があればその長さで作成を始め、デバイスへ直接書く。申告より多く書くと `InvalidInput`、少ないまま確定しようとすると `UnexpectedEof`（確定しない）。
- `size_hint` が無い（エクスポート経路）ときは**一時ファイルに溜め**、`flush` の時点で長さを確定させてから送る。
- **`flush` で確定する**（`Commit`）。共通層は転送後に必ず `flush` を呼ぶので、デバイス側のエラーはそこで返る。
  **`flush` されずに drop されたら確定せず破棄する**（キャンセル・途中失敗。作りかけを残さない。FTP の `FtpWriter` が drop でも確定を試みるのと逆）。
- キャンセル（`cancellation_token`）は `ErrorKind::Other` で中断する（`write_all` が再試行する `Interrupted` は使わない）。
- 上書きは**古いものを退避名（`aside_name`: `<名前>.nextfiler-<PID>.bak`）へ改名してから本来の名前で書き、確定したら退避を消す**（`Replacement::Aside`）。端末によっては同じフォルダーに同名のオブジェクトを作らせない（実機 A208SH = Android の MTP で実測: 同名で作り始めると書き込みが `E_FAIL` で拒まれ、元のファイルだけが残った）ため、古いものが同じ名前で居るうちに作り始めてはいけない。
  - 書き込みが失敗・キャンセルされたら（`flush` 無しの drop を含む）退避名を元の名前へ戻し、パス → ID の記録も元のオブジェクトへ戻す（戻さないと、親が列挙済みのまま名前だけ消えていて、元のファイルを不在と答える）。戻せなければ親の「列挙済み」を外す。退避を消せなかったときは警告ログだけで成功を返す（新しい中身は正しい名前で確定している。`.bak` が残る）。
  - 改名を受け付けない端末（`Unsupported`）では、同名を許す端末とみなして「同名で作って確定してから古いものを消す」に降りる（`Replacement::Alongside`）。
  - **どちらの道でも、新しい中身が確定する前に元のファイルを消さない。** 一時名で書いて「旧を消してから改名」する形は、改名を拒む端末で元を消してから失敗するので採らない（セルフレビューで指摘）。
  - アプリが退避の途中で落ちると `.bak` が残る（名前から元が分かる）。
- **同名がフォルダー（・ストレージ）なら、書く前に `AlreadyExists` で止める**（`existing_file`）。旧の削除は再帰削除なので、通すとファイルを書いた後にフォルダーを中身ごと消してしまう（SFTP・ローカルはディレクトリを書き込みで開く時点で失敗して止まる）。
- `create_file` は空ファイルを作る。既存のファイルなら上書きと同じ順序（旧を退避 → 作成 → 退避を削除。失敗なら退避を戻す）で置き換える。`create_dir` と改名は既存の同名があれば `AlreadyExists`（同名を許す端末では 2 つでき、パスで引けるのは片方だけになる。許さない端末では端末のエラーになる）。
- ストレージ直下（デバイスのルート。ストレージの並び）には作成できない（`Unsupported`）。

---

## 6. 操作ごとの扱い

| 操作 | 扱い |
| --- | --- |
| 読み取り | `IPortableDeviceResources::GetStream`（`WPD_RESOURCE_DEFAULT`）のストリームを `WpdReader` で包み、`SessionLease` で 1 本占有する。切断（`NotConnected`）ならセッションをプールへ戻さない |
| 改名 | `WPD_OBJECT_ORIGINAL_FILE_NAME` の書き換え。続けて表示名（`WPD_OBJECT_NAME`）も揃える（拒まれても無視）。デバイスが実名の書き換えを拒めば `Unsupported`。プロパティ単位の失敗も `VT_ERROR` から拾う |
| 削除 | `IPortableDeviceContent::Delete` は項目単位で拒んでも呼び出し全体は `S_FALSE`（windows-rs では `Ok`）で返るので、結果の集合の `VT_ERROR` を読んで失敗を返す（`item_codes` / `first_item_error`）。デバイスにごみ箱は無い。通常の削除は `ConnectionFileSystem` の既定どおり仮想ごみ箱へ退避される（取り消し可）。デバイス上の削除そのものはフォルダーなら配下ごとで、再帰削除を受け付けないデバイスでは配下を先に 1 件ずつ消す。ストレージそのものは `Unsupported` |
| 空フォルダーの削除（`remove_empty_dir`） | 子が 1 つでもあれば消さない（`DirectoryNotEmpty`）。ストレージは `Unsupported` |
| コピー・移動 | **ネイティブ転送を opt-in しない**（`supports_native_transfer` は `false`）。`IPortableDeviceContent::Copy` / `Move` に対応するデバイスは少なく Android の MTP は受け付けないため、同一デバイス内も共通層のクロス FS ストリーミング（copy=download+upload、move=copy+delete）に任せる |
| 日時変更 | 非対応（`timestamp_change_support` は既定の `None`）。プロパティダイアログの日時フィールドは無効になる（[プロパティ](../ui/dialogs/properties.md)の対応表） |
| 一覧の並び | フォルダー優先＋名前昇順（大文字小文字無視）。他の接続型と同じ |

---

## 7. エラー写像

`map_hresult`（`com.rs`）が WPD の HRESULT を `AppError` へ写す。

| HRESULT | `AppError` |
| --- | --- |
| `ERROR_NOT_FOUND` / `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` | `PathNotFound`（キャッシュの ID が古かったときもこれになり、引き直しの合図になる） |
| プロパティ単位の `ERROR_NOT_FOUND`（名前の 2 つが揃って） | **名前の読めないオブジェクト**（`WpdObjectKind::Unreadable`、`is_unreadable`）。一覧には出さない。本当に消えたハンドルか、画面ロック中で読めないだけの実在物かは区別できないので、**不在の根拠にしない**——これを含む列挙ではその親を「列挙済み」にせず、名前が見つからなくても読めない子が残っていれば `PathNotFound` でなく判定不能の `Io` を返し（`try_exists` が実在物を不在と答えない）、`object()` も `Io` を返す。実機 A208SH の画面ロック中に DCIM の子 5 件で実測（ID と種別だけが返り、並べると名前の代わりに ID が出て、開くと `ERROR_DEVICE_UNREACHABLE` まで待たされた。ロック解除と抜き差しの後は同じ 5 件が名前付きで返った） |
| `E_NOTIMPL` / `ERROR_NOT_SUPPORTED` | `Unsupported` |
| `ERROR_ALREADY_EXISTS` / `ERROR_FILE_EXISTS` | `AlreadyExists` |
| `E_ACCESSDENIED` / `ERROR_ACCESS_DENIED` | `PermissionDenied` |
| 切断（`E_WPD_DEVICE_NOT_OPEN` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_DEVICE_NOT_CONNECTED` / `ERROR_DEV_NOT_EXIST` / `ERROR_GEN_FAILURE` / `ERROR_NOT_READY` / `ERROR_SEM_TIMEOUT` / `ERROR_DEVICE_UNREACHABLE`） | `Io(ErrorKind::NotConnected)`（`ERROR_BUSY` は切断ではないので含めない）——接続プールの「1 回だけ再接続」と、検索・ジョブの「残りを打ち切る」判定（`is_connection_lost`）に乗る |
| 上記以外 | `Io` |

デバイスが**つながっていない**（名前で引けない、または PnP ID を開けない）ときは `AppError::DeviceNotConnected`（`error-device-not-connected`）。
「デバイス {name} が接続されていません。USB ケーブルでつなぎ、端末側で「ファイル転送」を選んでください。」を**トースト**（`Recoverable`）で出す。
`ConnectionNotRegistered`（接続ダイアログへ誘導）と分けるのは、利用者の次の一手が違うため——WPD に保存する接続は無く、ケーブルをつなぎ直すしかない。
`connect` で開けないとき `PathNotFound` / `Io` を `DeviceNotConnected` へ寄せるのは、`PathNotFound` のままだと `try_exists` が「その場所は無い」と表明してしまうため。

ただし `connect` で開けない理由が**占有中・応答なし**（`ERROR_BUSY` / `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT`）なら `AppError::DeviceUnresponsive`（`error-device-unresponsive`、#2760）。
ケーブルはつながっているので「つないでください」とは案内せず、「デバイス {name} が応答しません。他のアプリで端末を開いていれば閉じてから、もう一度試してください。それでも開けないときは、端末のロックを解除して USB ケーブルを抜き差ししてください。」を**トースト**（`Recoverable`）で出す。
最後の一文は、詰まった MTP が抜き差しまで戻らないこと（§10）への案内で、ロックそのものが原因という意味ではない（下の実測）。
未接続と同じく検索・ジョブの「残りを打ち切る」判定（`is_connection_lost`）に乗る。
写像は `WpdSession::open`（`open_error`）で行う——`map_hresult` を通した後では、未接続と応答なしがどちらも `Io(NotConnected)` になって区別できない。
この文言になるのは、**セッションを開くとき**（`connect`。読み取り中に切断を検知して接続プールが 1 回だけ開き直すときと、切断で捨てたセッションの代わりを次の操作で開くときを含む）が占有中・応答なしの HRESULT で失敗したときだけ。
開いた後の操作そのものが画面ロックで `ERROR_DEVICE_UNREACHABLE` になったときは従来どおり `Io(NotConnected)`（入出力エラーとして出る。書き込みは開き直さずにそのまま返る）。
**画面ロックではこの文言にならない**（実機 A208SH、#2760 で実測）。アンロック中につないでからロックしても、ロックしたまま抜き差ししても `Open` は数 ms で成功した。前者は一覧も読め、後者は端末直下が 0 項目（ストレージが見えない）でエラーにならない。
デバイスのルートの列挙が 0 件のときは、一覧のプレースホルダー `NoDeviceStorage`（`placeholder-no-device-storage`）で案内する（#2766）。エラーにしないのは、移動が失敗すると F5 で読み直す道が無くなるため。ロックを解除し（USB の用途選択で「ファイル転送」）F5 を押すと、接続プールの再接続を経てストレージが並ぶことを実機 A208SH で実測した（アクセス許可ダイアログは出ず、USB の用途選択が出た）。ロックしたまま挿し直したときは、§3.1 の抜き差しの自動反映でアクティブタブが読み直されるので、F5 を待たずにこの案内が出る。解除の後の読み直しは F5（［最新の情報に更新］）に任せる。用途の選び直しで到着の通知が来るかは未実測。カード未挿入の PTP カメラのように正当に空のルートもあるので、文言は「空です」とも原因とも言い切らない。ストレージ配下の空フォルダーは従来どおり「空です」。
`Open` が占有中・応答なしの HRESULT を返す経路（他のアプリの占有など）は実機で未実測。
NextFiler 自身の並行要求（§10 の、2 本目のセッションを開くときに 1 本目が転送中）で `Open` が `ERROR_BUSY` になる場合も同じ文言になる——これも未実測。

---

## 8. スレッドと COM

ジョブスレッド・UI スレッドとも STA で、接続プールのセッションはスレッドをまたいで貸し出される。デバイスは **`PortableDeviceFTM`**（free-threaded marshaler を集約した実装）で生成する。
FTM のオブジェクトはどのアパートメントからでもプロキシ無しで直接呼べるので、`WpdSession` を別スレッドへ渡してよい（`unsafe impl Send`）。
`PortableDevice`（アパートメント・スレッドの既定の実装）で生成すると、作ったアパートメント以外からの呼び出しが `RPC_E_WRONG_THREAD` になる。

- **FTM でも、生成したアパートメントが消えると使えなくなる**（実機 A208SH で実測）。当初は呼び出しごとに `ComScope`（STA）を取って外していたため、COM 未初期化の作業スレッド（一覧の取得）では開いた直後にその STA が畳まれ、以後の呼び出しが `E_INVALIDARG`（0x80070057）になった。COM の利用者が他にいないプロセス（テスト）では解放時に ACCESS_VIOLATION で落ちた。
- そこで WPD のオブジェクトは**プロセスの MTA** に住まわせる。MTA は `CoIncrementMTAUsage` で一度だけ保持して解放しない（`keep_process_mta`）。デバイスは使い捨ての MTA スレッドで開いて返す（`WpdSession::open`。STA のジョブスレッドで開くと、そのスレッドが終わった後にプールから貸し出されたセッションが使えない）。各呼び出しの入口は `mta_scope`（`ComScope::new_mta`）——未初期化のスレッドだけを MTA に入れ、STA のスレッド（ジョブ・UI）はそのまま使う（FTM なので STA からも直接呼べる）。
- `WpdSession` の Drop では COM を初期化しない。初期化して Drop の末尾で外すと、フィールドの解放がその後に走り、未初期化のスレッドでは外した後の解放になる。
- デバイスは読み書きで開き、アクセス拒否なら読み取り専用で開き直す（PTP のカメラ等、書き込みアクセスを拒むデバイスがある）。クライアントの `SECURITY_QUALITY_OF_SERVICE` は `SECURITY_IMPERSONATION`
  （既定の匿名レベルだとドライバーが呼び出し元を識別できず、一部の操作を拒む）。
- **WPD の操作に上限は掛かっていない。** `IPortableDevice::Open` にタイムアウトを渡す口が無く、`connect` はプールの `timeout` を使わない。端末が画面ロック中などで応答を止めたときに待つのはドライバー任せ。プールに残すセッションは 2 本（MTP は 1 デバイスへの要求を直列に処理する）。
- `WpdDevices::resolve` はこの時点でデバイスを開かない（プールの遅延接続）。PnP ID ごとに `ConnectionFileSystem` を使い回す。

---

## 9. テスト

- COM に触らない層を fake で回す: `ObjectSource`（偽のツリーで ID 解決・キャッシュ・不在・古い ID の引き直し、`object_tree.rs`）と
  `UploadDevice` / `UploadStream`（偽のデバイスで確定・破棄・上書き・サイズ不足、`transfer.rs`）。
- 名前付け（`assign_names`）、`wpd://` の解析・書き出し・親子（`virtual_path/tests.rs`）、`devices://` の子（`devices_root_filesystem.rs`）、HRESULT の写像（`com.rs`）は純粋な単体テスト。
- **実機（実際のスマホ・カメラ）の動作は手動検証**。自動テストは端末の有無に依存しない（`connected_devices` の件数は環境依存なので主張しない）。

---

## 10. 既知の制約とスコープ外

- **端末の画面ロック中は応答が絞られる**（実機 A208SH）。名前の読めないオブジェクトが列挙に混じり、実在のフォルダーも `ERROR_DEVICE_UNREACHABLE`（0x80070141）で一覧できなくなった。エクスプローラーでも同じで、ロックを解除して抜き差しするまで戻らなかった。
- **同じ端末への同時の要求は `ERROR_BUSY`（0x800700AA）で拒まれうる**（実機 A208SH で、別プロセスの 2 本の転送を並行させて実測）。プールは 1 セッションを 1 スレッドへしか貸さないが、セッションが 2 本あれば一覧と転送は並行しうる。拒まれた操作は失敗として返る（再試行はしない）。実機テストは `--test-threads=1` で直列に回す。
- **抜き差しはツリーと `devices://` へ自動で反映される**（§3.1）。ただし、つないだままの端末側で増えた項目は、一覧の再読み込みまで見えない（端末の変更は監視しない）。
  `wpd://` を基点にした検索結果のタブも、抜き差しでは追従しない。
- 接続管理ダイアログ（保存接続が無いので不要）・サムネイル・ネイティブ Copy/Move・日時変更は対象外。
- 書き込みは `size_hint`（出所の一覧の大きさ）を申告して直接書くので、出所が一覧と違う長さを返すと失敗する（多ければ `InvalidInput`、少なければ確定しない）。WPD→WPD で `WPD_OBJECT_SIZE` を返さない端末（大きさ 0）を出所にしたときもこれになる。
- 登録フォルダー（エイリアス）はデバイス内のパスを URL に継げる（`location_alias`）。
