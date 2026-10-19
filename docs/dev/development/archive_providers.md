# Archive Providers — アーキテクチャと追加ガイド

## アーキテクチャ概要

NextFiler はアーカイブファイルをディレクトリと同様にナビゲートできる。
この仕組みは `ArchiveProvider` トレイトを中心とするプロバイダーパターンで実現されている。

### レイヤー構成

```text
Domain
  ArchiveProvider (trait)          src/domain/archive_provider.rs
  ArchiveEntry (struct)
  ArchiveFileSystemFactory (trait)
  ArchiveEditor (trait)            書庫内の編集の口（#1477。現状は ZIP だけが持つ）
  ArchiveEditPlan (struct)         1 回の書き換えで行う編集（削除・改名・複製・日時変更・追加）
  ArchiveAddition (struct)         追加する 1 エントリ
  ArchiveAddSource (enum)          追加するエントリの中身（一時ファイル・空・フォルダー）

Infrastructure
  ArchiveFileSystem                src/infrastructure/archive_filesystem.rs
    └── ArchiveProvider に処理を委譲。FileSystem トレイトとして公開。
  ArchiveFileSystem の書き込み側   src/infrastructure/archive_filesystem/writable.rs
    └── `WritableFileSystem` の実装（#1477）。書き込みバッチを計画へ積み、editor で適用する。
  zip_edit (module)                src/infrastructure/zip_edit.rs（pub(crate)）
    └── ZIP の編集合成器（#1477）。`ArchiveEditor` は `ZipArchiveProvider` が実装する。
  archive_wiring                   src/infrastructure/archive_wiring.rs
    └── 対応する全形式の provider 一覧と書庫 FS の生成器を、同じエンコーディング・鍵の
        預かり所から組む（#1972）。
  ZipArchiveProvider               src/infrastructure/zip_provider.rs
  RarArchiveProvider               src/infrastructure/rar_provider.rs
  SevenZArchiveProvider            src/infrastructure/sevenz_provider.rs
  TarArchiveProvider               src/infrastructure/tar_provider.rs
  GzArchiveProvider                src/infrastructure/gz_provider.rs
  XzArchiveProvider                src/infrastructure/xz_provider.rs
  ZstArchiveProvider               src/infrastructure/zst_provider.rs
  Lz4ArchiveProvider               src/infrastructure/lz4_provider.rs
  CabArchiveProvider               src/infrastructure/cab_provider.rs
  IsoArchiveProvider               src/infrastructure/iso_provider.rs
  LzhArchiveProvider               src/infrastructure/lzh_provider.rs
  ArchiveSource                    src/infrastructure/local_filesystem/archive_source.rs
    └── 書庫ファイルの読み口（Read + Seek）。全プロバイダー（rar は切断検出だけ。エントリ
        走査は unrar がパスから開く）と作成・展開側（local_filesystem/archive.rs）が共有する。
        後述「書庫ファイルの読み口」。

Application
  FileSystemRouter                 src/application/navigator/filesystem_router.rs
    └── スキーム→FS の解決は SchemeProvider レジストリ（#691）へ委譲する。
    └── プロバイダー一覧は src/infrastructure/archive_wiring.rs の `archive_wiring()` が組む。
        src/main.rs はそれを呼ぶだけで、結果は `SharedServices::new` へ渡り、
        build_scheme_providers 経由で ArchiveSchemeProvider へ渡される。
  ArchiveSchemeProvider            src/application/navigator/scheme_provider.rs
    └── Arc<dyn ArchiveProvider> のリストと ArchiveFileSystemFactory を保持し、
        VirtualPath::Archive を担当する。拡張子でプロバイダーを選択（find_archive_provider）。
```

### データフロー

ユーザーがアーカイブファイルを開いたとき:

1. `FileSystemRouter::resolve` が `SchemeProvider` を先頭一致で評価し、`VirtualPath::Archive`
   を `ArchiveSchemeProvider` が引き受ける。
2. `ArchiveSchemeProvider::find_archive_provider` がアーカイブファイル名の拡張子（`supports()`）
   から `ArchiveProvider` を選択する。
3. `ArchiveFileSystemFactory::create` で `ArchiveFileSystem` を生成する。
4. `Navigator` が `ArchiveFileSystem` を通じてエントリを列挙・表示する。
5. アーカイブ内を移動する際も `ArchiveFileSystem::list_directory` を呼ぶ（プロバイダーへ委譲）。
   同一アーカイブ内の移動では FS を作り直さず `ctx.current` が持つ現在の FS を再利用する。

> [!IMPORTANT]
> この再利用は **「現在地がある」ことが前提**で、`ResolveContext::current` が `None`
> （`Navigator` 生成時＝まだどこにも居ない）なら必ず開き直す。生成時の解決に開始パス自身を
> 「現在地」として渡すと、パスだけを見る再利用条件が成立し、まだそのアーカイブの FS では
> ない `local_fs` がそのまま `current_fs` になる。そのタブは以後アーカイブ内をローカル FS で
> 見に行き、必ず「アーカイブ内にパスが存在しません」になる（#1199）。生成時の解決は
> `FileSystemRouter::resolve_initial()` を使うこと。
>
> アーカイブを**開始パスにしたタブ**は、argv / IPC（#1199）・ジャンプリストの
> `archive://` 項目（#799）・セッション復元と、いずれも通常の入口から作られる。

`SchemeProvider` はもう 1 つ `is_archive_file()` を持つ。argv / IPC のパスを分解するとき
（[`from_physical_resolving_archives`](../specs/filesystem/path_handling.md#33-物理パスからのアーカイブ成分の解決--from_physical_resolving_archives-issue-1199)）に
「この成分の先へアーカイブとして入ってよいか」を**実体で**確かめるための述語で、物理は
`local_fs`、アーカイブ内エントリは親アーカイブを開いて `get_item()` の種別を引く。判定順は
`is_enterable_archive_item()`（ディレクトリ判定 → 拡張子）に一本化してあり、`list_directory`
が `FileType` を決める順序と同じ。**拡張子を先に見ると、ZIP 内の `assets.zip/` のような
ディレクトリを実在しないネストアーカイブとして扱ってしまう。**

アーカイブ内アーカイブ（ネスト、#526）の場合は、親アーカイブの `FileSystem` を再帰的に開いて
内側アーカイブのバイトを読み出し、**元のファイル名のまま**一時ディレクトリへ書き出してから
プロバイダーを選択する（拡張子で decoder を選ぶ tar / gz 系のため）。一時ディレクトリは
`ArchiveFileSystemFactory::create` の `temp_guards` として生成先の `FileSystem` が保持する。
`create` は同時に **その書庫の同一性**（`identity` 引数。ネストのときだけ物理パスと別物）も
受け取る——書庫ごとの鍵をその一時パスへ繋ぐためで、詳しくは後述の「暗号化された書庫」を参照。

この読み出しには**サイズ上限がある**（`MAX_NESTED_ARCHIVE_BYTES` = 256 MiB、#1094）。ネストの
段ごとに独立して効き、超えるものは進入せずエラーになる。読み出しは `open_read()` ではなく
`open_read_bounded(limit + 1)` で行い、戻り長が上限を超えたら超過と判定する（超えていなければ
戻り長がそのまま全量なので、読み直しはしない）。`open_read()` を使うと `read_entry()` が
エントリ全体を `Vec<u8>` へ展開してから返すため、呼び出し側で切り詰めても手遅れになる。
書き出し側（`spill_to_temp`）でも同じ上限を独立に効かせ、一時ディスクの消費も抑える。

### 書庫ファイルの読み口（ArchiveSource）

**書庫ファイルは `std::fs::File` ではなく `ArchiveSource::open(archive_path, cancel)` で開く**
（`src/infrastructure/local_filesystem/archive_source.rs`。#2074 / #2082 / #2088）。`Read + Seek` を
実装しているので、`zip::ZipArchive::new` や各ストリーム復号器へは `File` と同じように渡せる。
閲覧側のプロバイダーと、作成側の圧縮元（zip / 7z は #2082、tar 系は #2089）・展開側の書庫・
`ArchiveProvider` の外にある設定一式の読み込み（`settings_archive`、#2121）・書庫内の編集
（`zip_edit.rs` の書庫と追加元、#2710）がこの 1 つの読み口に乗っており、**乗せられる形式で素の
`File::open` を使って書庫を読む箇所は残っていない**。新しい形式も同じにする。`AppError` を持たない呼び出し元は `archive_source::failure_or`
（`failure_or_io` の戻りの型を固定しない本体）で同じ分類規則を自分のエラー型に載せる。

例外は **rar のエントリ走査**（`unrar::Archive::new` / `with_password`）だけ。

書庫内の編集（`src/infrastructure/zip_edit.rs`）は #2710 までこの例外に数えていた。編集は書庫全体を
読み直して一時ファイルへ書き直すので、大きな書庫を NAS 上で編集すると途中の瞬断で操作ごと失敗して
いた（書庫は変わらない）。今は EOCD の検査・`ZipArchive::new`・バイト範囲の写しのすべてが
`ArchiveSource` を読み、瞬断は再開される。zip の失敗は閲覧側と同じ `zip_failure_or_io` で分類する。
書き出し（一時ファイルへの書き込みと `ReplaceFileW`）の瞬断は再開しない。

rar のエントリ走査は **パスから直接開く** API しか
公開していないため乗っていない（エントリ走査では `cancel` を使わない。provider の `impl` 直前の
コメント）。unrar の走査中の NAS の瞬断は再開されない。一方、rar の切断検出
`ensure_not_truncated`（#2150）の読み口は `ArchiveSource` に載っており、瞬断が再開され、`cancel` は
その再開待ちの打ち切りに効く（`ArchiveSource::recover`。#2122。走査そのものを途中で止める口ではない）。
lzh も #2149 までは同じ例外に数えていたが、`delharc::parse_file` は
`File::open` → `LhaDecodeReader::new(Read)` の便利関数にすぎず、`LhaDecodeReader::new` 自体は
任意の `Read` を受け取る（`Seek` は要らない）ので、`open_lzh_with` で `ArchiveSource` に載せて
tar と同じ形にした（開くのは `new` と同じ読み方の `begin_new`。#2161 の項）。
**新しい形式で「パスから開く便利関数しか無い」と見えたら、その中身が
`Read` を受け取るコンストラクタの薄い包みでないかを先に読むこと。** rar は
libunrar が OS のエラーコードを `ERAR_EOPEN` / `ERAR_EREAD` に畳んで捨てるため、
`RarArchiveProvider::classify` が `UnrarError::code` でファイル側（`EOpen` / `EClose` /
`EWrite` / `ECreate`）を `Io`（種別 `Other`、`raw_os_error()` は `None`）に、それ以外
（`BadArchive` / `BadData` / `UnknownFormat` …）を `ArchiveError` に振り分ける（#2141。
**`ERead` は `ArchiveError` 側**——libunrar は読み取りの失敗 `RARX_READ` と書庫側の異常でも立つ
`RARX_FATAL`（分割ボリュームの次巻が RAR でない・未知の暗号化バージョン）を同じ `ERAR_EREAD` に
畳むので識別できない。走査中の瞬断は rar では「書庫が壊れている」に見えたまま。
`GetLastError` を戻った直後に読めば値は残っていることが多いが、libunrar が `\\?\` 前置で
`CreateFile` を掛け直してから戻るので契約ではなく、採らない）。
新しい形式のクレートも `Read`（＋必要なら `Seek`）を受け取る入口が無いなら同じ例外になるが、その場合は
provider にその旨をコメントで残し、この段落の例外に足すこと。

素の `File::open` 等が provider の非テスト行に戻らないことは `tests/archive_source_open_scan_test.rs`
が走査で縛る（#2122。対象は `*_provider.rs` / `iso_provider/` / `local_filesystem/archive.rs` /
直下の `*_edit.rs` と `*_edit/` 配下（`tests.rs` を除く。#2710）を glob で導出する）。

理由は 3 つ。

1. **一過性のネットワークエラーを開き直して再開する。** NAS（SMB）上の書庫を読むと、途中の
   `read` が `ERROR_UNEXP_NET_ERR`（os error 59）を返すことがある（開発機の Buffalo NAS で実測。
   同じ NAS で `reopen` + `seek` すれば全件読めるので、切断ではなく瞬断）。`File` は失敗した
   ハンドルを使い続けるしかないが、`ArchiveSource` は `is_transient_network_error` に当たる
   コードなら開き直して論理位置へ `seek` し、同じ操作をやり直す。回数・間隔の利用者向けの規則は
   [commands.md の「展開」](../specs/operations/commands.md#展開) に書いてある（ここには重複して
   書かない）。**開き直した先が同じファイルかはパスでなく同一性で確かめる**（#2102。初回ハンドルの
   `SourceFileId` と照合し、違えば一過性扱いをやめて中断する。同一性が取れない FS では照合しない）。
2. **失敗の出所を記録する。** std は os error 59 を `ErrorKind::Uncategorized` に落とすので、
   種類だけでは「書庫が壊れている」と「環境側の失敗」を区別できない。読み口は自分自身の失敗を
   `SourceFailure`（`Rc<RefCell<Option<io::Error>>>` の複製ハンドル）に記録し、呼び出し側が
   **出所**で分類できるようにする（下記）。
3. **キャンセルトークンの口になる。** `cancel` を渡すと、再開前の待ちを刻みごとに見て止められる
   （#2090。詳細は「新しい圧縮形式を追加する手順」の `cancel` の段落）。止められた読み口は
   開き直さず**元の I/O 失敗**（`Io(59)` 等）を返す——`OperationCancelled` に相当する
   `io::Error` は無い（`Interrupted` は `with_retry` / `io::copy` / `write_entry` が再試行する
   種別なので使えない）。その失敗を「取り消し」として出すのは**境界の仕事**で、閲覧側は
   `ArchiveFileSystem::list_directory` / `open_read_bounded`（#2090 / #2108）、ジョブ側は
   `archive::compress_items` / `extract_items`（#2126）が、provider・形式側の `Err` を
   トークン確認のうえ `OperationCancelled` へ畳む。間の `map_err(AppError::Io)` や復号器の
   分類（`failure_or_io`）にこの規則を書き写す必要はない。展開本文の `write_entry`・展開先側 I/O の
   `extract_entry`・検証の `drain_for_verification` が自分でも見ているのは、早期停止と鍵の
   尋ね直しの抑止のため。

**デコーダーの失敗は `SourceFailure` を先に見てから分類する。** 読み口が再開を使い切ると、上に乗る
復号器（`zip` / `sevenz-rust2` / `cab` / `hadris-iso` / 各ストリーム復号器）はその I/O 失敗を自分の
エラー型に包んで返す。それを文字列に潰して `AppError::ArchiveError` へ落とすと、環境側の失敗が
「書庫が壊れている」「パスワードが違う」に化ける。型は次の 2 つで、合流点は
`archive_source::failure_or_io` の 1 つ（`zip_failure_or_io` / `sevenz_failure_or_io` はそこへの
委譲で、形式固有の `classify` を渡すだけの入口）:

```rust
let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
let failure = source.failure();          // 読み口を復号器へ渡す前に複製ハンドルを取る
let archive = SomeCrate::open(source)    // 読み口の所有権はクレートへ移る
    .map_err(|e| failure_or_io(&failure, e, |e| AppError::ArchiveError(e.to_string().into())))?;
// 既に AppError になっている結果（read_prefix など）には io_or_recorded を掛ける
io_or_recorded(&failure, read_prefix(reader, limit))
```

- `failure_or_io(&failure, e, classify)` — 記録があれば `AppError::Io(記録)`、無ければ `classify(e)`。
- `io_or_recorded(&failure, result)` — `Result<T, AppError>` に同じ規則を掛ける。

**開けた後も記録は要る**（PR#2085 レビュー P2）。ZIP の `by_index_raw` / `by_index`、7z の
`for_each_entries`、cab の `read_file` はエントリごとに読み口を `seek` / `read` するので、そこで
再開を使い切った失敗も復号器のエラー型で来る。開く箇所だけ通して以降を素通しにすると、列挙は
「該当エントリを黙って飛ばす」、取り出しは「entry not found」「壊れている」に化ける。

**「壊れた 1 件を飛ばす」箇所は、読み口の失敗だけは飛ばさない。** 一覧は壊れたエントリ 1 件で
書庫全体を出せなくしないが、飛ばす前に `SourceFailure` を見て記録があれば `Err(Io)` で抜ける
（`zip_provider` / `iso_provider` の `skip_or_io`）。飛ばすと NAS の瞬断が「不完全な一覧」
「存在しない」に化ける。この箇所は**一覧の入口だけでなく、親へ降りる経路（`open_dir_at`）と
参照解決（Rock Ridge CL の `as_dir_ref`）まで数える**——`.ok()` で `AppError` を `Option` に潰して
いる箇所を grep すると漏れが見える（#2088 セルフレビューが 2 か所拾った）。

**読み口を所有する API を 2 回試すなら、共有ハンドルで 1 回の open に乗せる。** `IsoImage::open` /
`UdfVolume::open` のように読み口を値で受け取る API を UDF → ISO 9660 の順で試すとき、素朴に
差し替えると空振りのたびに開き直す。`Rc<RefCell<dyn Read + Seek>>` の複製を渡せば open も
`SourceFailure` も 1 つで両試行を覆う（`iso_provider` の `SharedSource`。同時に借りる者が
いないことは呼び出し構造で担保する）。

**作成側の圧縮元も同じ読み口で、tar 系はヘッダーと本文を同じハンドルから採る**（#2089）。tar の
ヘッダー（size / mtime / mode）は `ArchiveSource::metadata()`（開いているハンドル自身の metadata）
から取る（7z は `ArchiveEntry::from_path` がパスから metadata を取り、zip はエントリごとの
metadata を持たない）。`fs::metadata(path)` → `open(path)` の 2 操作に分けると、その間に対象が原子的に置き換え
られた（同期ソフトや temp+rename の保存）とき、旧ファイルの size を持つヘッダーと新ファイルの
本文が組み合わさり、`tar::Builder::append_data` はそれを検査しないので壊れた書庫が `Ok` で
出来上がる（PR#2101 レビュー P2）。**展開先への書き出しは `ExtractOutput`（`extract_output.rs`）**
で、展開先がネットワークパスのときだけ `FILE_FLAG_NO_BUFFERING` の同期書きにして `write` の
成功をサーバー到達の証拠とし、一過性のネットワークエラーを成功済みの位置から書き直す（#2081。
ローカル宛てのキャッシュ書きでは成功が到達を意味しないので再開しない）。provider が展開を
自前で書くことは無い（書き出しの合流点は `archive.rs` の `extract_entry` 1 つ）。

**テストは読み口を差し替えて失敗を差し込む。** `archive_source::testing::Script`（`pub(crate)`）に
書庫のバイト列を渡し、`schedule_read_failure(at_or_after, code)` で失敗を予定してから
`ArchiveSource::with_opener(script, Duration::ZERO, None)` で読み口にする。そのため provider は
**開く処理（`ArchiveSource::open` を呼ぶ側）と、読み口を受け取って走査・復号する処理を分けて
おく**（`zip_provider::open_archive_with` / `zst_provider::decode_prefix<O: SourceOpener>` /
`tar_provider::open_tar_with` と、それが返す書庫を受け取る `*_in`）。置く定型は 2 本で、`gz_provider.rs` の末尾 2 テストが手本:

| テスト | 落ちる条件 |
| --- | --- |
| 再開し切れなければ `Io` で返る（`MAX_RETRIES` を超える回数を予定し、`AppError::Io` の `raw_os_error` が予定したコード） | 復号器のエラーを文字列に潰して `ArchiveError` へ落としている |
| 一過性の 1 回なら再開して復号できる（復号結果が一致し、`with_opener` へ渡す前に取った `script.opens.clone()` が 2） | 再開せずに最初の失敗で抜けている |

### 暗号化された書庫（#1397）

パスワード付きの ZIP / 7z / rar は、書庫 1 つ単位の鍵を `ArchivePassword`
（`src/application/archive_password.rs`）が預かる。構造は `ArchiveEncoding`（#1502。
`ZipArchiveProvider` の項を参照）とまったく同じで、**閲覧側の provider と展開側
（`ExtractJob`）へ同じ `Arc` を配る**（`infrastructure::archive_wiring`）。展開のために 1 度
入れた鍵でそのまま一覧もプレビューも読めるのはこの形のため。鍵は設定ファイルへ書かない
（セッション限り）。rar は閲覧のみの形式なので配られるのは閲覧側だけ（#2151）。

> [!IMPORTANT]
> **プロンプトを出すのは利用者が明示的に始めた 4 経路だけである。**
>
> - 展開コマンド（`ExtractJob` → `JobUiDelegate::ask_archive_password`）
> - 書庫から外へのコピー／移動（`CopyJob` / `MoveJob` → `cross_fs_copy_items` →
>   `FileSystem::open_read_with_password`、#2187）。`ArchiveFileSystem` だけがこの入口で鍵を尋ねる
>   （`open_read` / `open_read_bounded` は従来どおり黙って失敗する）。ジョブは
>   `JobContext::archive_password`（`JobManager` が持つ、閲覧側と同じ `Arc`）と `ctx.ui` を
>   `JobArchivePassword` に束ねて渡す——展開と同じ調達先。provider は預かり所からしか鍵を受け
>   取らないので、入力値を**一時的に預けて開き直し**、通れば `accept`、通らなければ捨てる。
>   尋ねるのは**エントリごとに 2 回まで**（初回 + 尋ね直し 1 回。7z ヘッダー平文と RAR4 は誤鍵と
>   破損を区別できず、provider 経路には展開側の「尋ね直した鍵か」フラグが無い。ZIP / rar5 も同じ
>   上限で打ち切り、続きはもう一度コピーすればよい）。**1 周目は他の入口が預けていた鍵を既に
>   使っている**（展開側が 1 周目を鍵なしで試すのと違う）ので、その周に鍵が使われていて
>   拒否されたなら最初から尋ね直し（`retry = true`。調達先に覚えている値を返させず捨てさせる）
>   ——`retry = false` で尋ねると同じ鍵の無駄な 1 周が尋ね直しの枠を食う。**鍵が使われた周の
>   `ArchiveError` も拒否と同じ**——RAR4 の `-p` は誤鍵を検証値で弾けず `BadData` →
>   `ArchiveError` にしかならない（#2151）ので、即終了にすると打ち間違いが「書庫が壊れている」で
>   終わって尋ね直せない。鍵が使われていない周の `ArchiveError` は本物の失敗で尋ねない。中断は
>   `ArchivePasswordRequired` でジョブを終える。ネストした書庫は provider が受け取る一時パスを
>   `ArchivePassword::identity_for` で同一性へ読み替えて預ける（#1972 の別名）。委譲ラッパー
>   （`SearchFileSystem` / `TagAggregateFileSystem`）は `open_read_bounded` と同じく転送する。
>   移動は今日 UI が書庫からの移動を弾く（`sources_writable_or_warn`）ので到達しないが、
>   コピーと対の同じ行なので揃えてある。フォルダー同期は `None`（尋ねない）。
> - `archive://` を開こうとして「鍵が要る」で失敗したナビゲーション
>   （`DirectoryListingController::handle_list_dir_complete` の合流点）
> - 明示コマンド「書庫のパスワードを入力」（`IDM_ARCHIVE_PASSWORD` →
>   `ArchivePasswordController::open_entry`、#2177）。表示メニュー／コマンドパレット／書庫の中の
>   右クリックから、**いま居る書庫**（多段ネストなら最内殻。`identity_of` の同一性）か、物理
>   フォルダーで**選択した 1 件の書庫**に鍵を預ける。展開とナビゲーションに届かない形——中身だけ
>   暗号化されていて一覧は通るので `archive://` を開く合流点の失敗側に落ちず、展開ジョブも無い
>   `-p` の rar——に、コピーを始めずに鍵を預ける入口（#2187 まではこれが唯一だった）で、ZIP / 7z
>   の中身だけ暗号化でも展開せずにプレビューを読める。鍵を受け付ける形式かは provider の
>   `accepts_password` に訊く（UI に拡張子を書き写さない。`archive_wiring` のテストが zip / 7z /
>   rar の 3 つと過不足なく一致することを固定）。通る鍵か確かめずに預ける（列挙側と同じ規律）
>   ので、間違えていればプレビューが「預かっているパスワードが違います」を出し、同じコマンドで
>   上書きする。預けた後は一覧を描き直さず（名前は変わらない）、その書庫の中に居るなら
>   プレビューの同一性判定（`preview_shown`）を落として描き直す。決着の後始末は列挙側と同じ
>   台帳（下記 `ArchivePromptState`）を通す。
>
> **provider（`read_entry` / `list_entries`）は尋ねない。** 預かっている鍵があれば使い、
> 無ければ `AppError::ArchivePasswordRequired` で返すだけである。そこで尋ねると、プレビュー・
> 内容検索・ネストした書庫への進入といった**利用者が始めていない走査**からモーダルが飛び出す。
> どれもワーカースレッドから `read_entry` を引くので、「今どのフォルダーを見ているか」とは
> 無関係に、何件でも、予告なく出うる。
>
> ナビゲーション側で尋ねられるのは**失敗したタブがそのペインのアクティブである間だけ**。
> 開き直しに使う `NavigationController::navigate_to_path` が動かすのはアクティブタブで、
> 失敗した `tab_idx` を指定して投げ直す入口が無いため、切り替えた後に尋ねると
> **別のタブが元タブの行き先へ飛ぶ**（PR#1649 レビュー P2）。
>
> **同じ書庫について尋ねるのは 1 回だけである**（#1961）。失敗はペインごとに独立して届き、
> 起動時の固定フォルダーは左右とも同じ場所を開く（#1472）ので、デュアルペインで暗号化書庫を
> 指すと同じ書庫の要求が 2 件積まれる。しかも 2 件は**同時**で、1 枚目のモーダルループが
> `DispatchMessageW` で 2 件目をその場で配送するため、預かり所を見るだけでは間に合わない
> （1 枚目はまだ鍵を預けていない）。`ArchivePromptState`
> （`DirectoryListingController`）が尋ね始めた書庫を控え、開いている間に届いた同じ書庫の
> 要求は**後続として積んで**、答えが出てからまとめて捌く——鍵が入れば開き直し、中断なら
> 失敗の表示。**知らせる（メッセージボックス／トースト）のは尋ねた 1 件だけ**で、後続は
> 一覧のプレースホルダーだけを立てる。
>
> プロンプトが決着したあとに届いた同じ書庫の失敗も、同じ問いを立て直さない。**決着した瞬間に
> 走っていた列挙**（`ArchivePromptState::mark_settled` がそのジョブを控える）は、決着より前の
> 鍵で走り切っているだけで、答えに間に合わなかったにすぎない。**鍵が入力された回だけでなく、
> 中断された回にも控える**——中断で控え忘れると、遅着分が同じ問いをもう一度立て、エラーの
> 知らせも 2 回になる。扱いは結末ごとに分かれる:
>
> - 鍵が入力された → 今の預かりで**開き直す**
> - 中断された → **尋ね直さず表示だけ**（利用者は既に「要らない」と答えており、知らせるのも
>   中断したその 1 回きり）
>
> 無限に回らないのはジョブの同一性による: 開き直しは新しいジョブを投入するので控えには
> 載っておらず、それがまた「鍵が要る」で戻れば今度は尋ねる。
>
> **判定に預かりの値を使ってはいけない。** 列挙が実際にどの鍵で走ったかは UI から見えないので、
> 答えの後に預かりを読むと「たった今預けられた鍵で失敗した」と誤読し、その正しい鍵を捨てて
> もう一度尋ねることになる（PR#1971 レビュー P1）。
>
> 同じ理由で、**通らなかった鍵を捨てるのは尋ねる直前**（`open_archive_password`）であって、
> 失敗を見た時点（`begin_password_prompt` の投函）ではない。投函時に捨てると、左右の再列挙が
> 前後してずれた回に、遅れて戻った側の失敗が**先に答えられた正しい鍵まで巻き添えで消す**。

> [!IMPORTANT]
> **`exists()` は「確かに無い」と「読めなかった」を分ける（`Result<bool, AppError>`、#2127）。**
> `ArchiveSchemeProvider::resolve` は `try_exists(internal_path)` が `Ok(false)` のときだけ
> `AppError::PathNotFound` にし、`Err`（読み口が再開を使い切った `Io`・`ArchivePasswordRequired`）は
> 理由ごと上げる。provider の `exists` は `cancel` を受けたときだけ `OperationCancelled` も返すが、
> `ArchiveFileSystem::try_exists` はトークンを渡さない（`None`）ので、`resolve` 経由では出ない。provider が失敗を `Ok(false)` に畳むと、NAS の瞬断が
> 「パスが見つかりません」に化け、ヘッダー暗号化 7z の子パスでは**列挙まで辿り着けず、尋ねる
> 経路ごと消える**（`bool` だった頃に実際に起きていた）。
>
> **ルートは書庫を開く前に `Ok(true)` と答える**（gz / xz / zst / lz4 / cab / iso は元からその
> 順序で、zip / 7z / tar は #1397 で揃えた）。ルートが在るかは書庫ファイルそのものの話で、
> **読めるかどうかは列挙の仕事**。
>
> この穴は `list_entries` を直接突く検査では見えない（あちらは正しく
> `ArchivePasswordRequired` を返していた）。境界は `exists` にある。

鍵が要るかどうかがどこで分かるかは**形式によって違う**。ここが Issue の言う「形式により
暗号化範囲が異なる」の実体で、閲覧の見え方もそれに従う。

| 形式 | 名前・サイズ | 中身 | 鍵なしで開いたとき |
| --- | --- | --- | --- |
| ZIP | 常に平文（中央ディレクトリ） | 暗号化 | **一覧は出る**。中身を読むときだけ失敗する |
| 7z（ヘッダー暗号化） | 暗号化 | 暗号化 | 開けない。一覧も出ない |
| 7z（中身のみ暗号化） | 平文 | 暗号化 | 一覧は出る。中身を読むときだけ失敗する |
| rar（ヘッダー暗号化 `-hp`） | 暗号化 | 暗号化 | 開けない。一覧も出ない（#2151） |
| rar（中身のみ暗号化 `-p`） | 平文 | 暗号化 | 一覧は出る。中身を読むときだけ失敗する。鍵は明示コマンドで預ける（下記） |

rar は展開対象外（閲覧のみの形式）なので、鍵を尋ねる経路のうち展開ジョブは通らない。ヘッダー
暗号化の rar は `archive://` を開く合流点でプロンプトが出て、`RarArchiveProvider` が
`Archive::with_password`（`RARSetPassword`）で渡す。中身だけ暗号化した rar は一覧が通ってしまい
その合流点に届かないので、鍵を入れる入口は明示コマンド「書庫のパスワードを入力」（#2177）と、
書庫から外へのコピー（#2187。`-p` の rar から中身を取り出す唯一の手段でもある）の 2 つ——ZIP なら
展開で入れた鍵がプレビューに効くが、rar には展開の入口が無い。

鍵が無いまま中身を読んだときの見え方は入口ごとに違う（#2177 で実測）:

- **プレビュー**: `PreviewJob` は失敗をメタ表示（`MetaReason`）へ落とすが、`root_cause()` が
  `ArchivePasswordRequired` / `ArchivePasswordIncorrect` のときだけ理由を運び
  （`MetaReason::ArchivePasswordRequired` / `ArchivePasswordIncorrect`）、明示コマンドを案内する。
  それ以外の失敗は従来どおり `DecodeFailed`（「プレビューを生成できませんでした」）。**RAR4 の
  中身だけ暗号化に誤鍵を渡した失敗は `ArchiveError`**（下の `RarArchiveProvider` の項）なので、
  預かっている鍵が間違っていてもプレビューは汎用の失敗文言になる——このときも明示コマンドで
  上書きできる。
- **書庫から外へのコピー**（`ctx.src_fs.open_read_with_password`）: ジョブの中から鍵を尋ねる
  （上の 4 経路の 2 つ目、#2187）。中断すればジョブの失敗として「この書庫はパスワードで保護されて
  います」、尋ね直しでも通らなければ ZIP / 7z / rar5 は「パスワードが違います」、RAR4 の `-p` は
  provider の失敗のまま（`ArchiveError`。誤鍵を検証値で弾けない）が出る。#2187 までは尋ねずに
  「保護されています」の失敗で終わっていた。
- **ネストした書庫への進入**: `resolve` が失敗してナビゲーションのメッセージボックスになる
  （#1972 の「外側が鍵を要求する形」と同じ境界）。
- **内容検索・サムネイル**: 黙って飛ばす（尋ねない規約）。グリッドのサムネイル（#1445）は #2636 以降
  `FileSystem::read_many_bounded` で読む（書庫 FS は `ArchiveProvider::read_entries_bounded` へ委譲する）ので、
  鍵が無ければ `ArchivePasswordRequired` を受けてアイコンのまま（預けた鍵があればそれで読む）。

ZIP のメタデータは `by_index_raw`（復号を一切試みない入口）で読む。`by_index` は暗号化フラグが
立ったエントリで**中身に触れる前に**「鍵が要る」を返すため、そちらを使うと名前もサイズも平文で
入っているのに**パスワード付き ZIP の一覧が丸ごと出せなくなる**。

エラーは鍵の問題だけ別の型に載せる（`AppError::ArchivePasswordRequired` /
`ArchivePasswordIncorrect`）。汎用の `ArchiveError` に混ぜると、呼び出し側が「鍵が足りない」と
「書庫が壊れている」を区別できず、尋ね直す経路に乗せられない。

#### 鍵の符号化（#2178）

鍵は利用者の入力（UTF-8 の `&str`）だが、形式の入口へ渡す**バイト列**の符号化は形式ごとに違う。

| 形式 | 入口へ渡す形 | 根拠 |
| --- | --- | --- |
| 7z | `sevenz_rust2::Password::new(&str)`（UTF-16LE） | 仕様が UTF-16LE を定めている |
| rar | ANSI コードページのバイト列（`code_page::encode(GetACP())`。表せなければ `Incorrect`） | `RARSetPassword(char*)` を libunrar が `CP_ACP` で読む（#2151。下の rar の項） |
| ZIP | **候補を順に試す**（閲覧・展開）／ANSI コードページ（作成） | 仕様が符号化を定めておらず、**作成側のツール依存**（下記） |

ZIP の暗号化（ZipCrypto / AES）は鍵をバイト列として扱い、仕様は文字の符号化を定めていない。
非 ASCII の鍵で何が渡るかは作成側のツールごとで、鍵 `秘密` で実測すると（日本語 Windows、
ACP = OEMCP = 932）:

| ツール | 読む | 作る |
| --- | --- | --- |
| 7-Zip 26.01（CLI・GUI） | ACP（`ZipHandler.cpp`: `UnicodeStringToMultiByte2(…, CP_ACP)`。Unix 由来の書庫を UTF-8 で読む分岐は `#if 0`） | 非 ASCII を拒否（`ZipHandlerOut.cpp`: `if (!IsSimpleAsciiString(password)) return E_INVALIDARG;`。「パラメーターが間違っています」） |
| Explorer（zipfldr、ZipCrypto のみ） | ACP | 不可 |
| Windows 同梱 `tar.exe`（bsdtar 3.8.8） | ACP | ACP |
| Info-ZIP unzip 6.00（Git 同梱、UTF-8 ロケール） | UTF-8（ロケールのバイト列） | — |

Windows 上の実装は測った限りすべて ANSI コードページ、UTF-8 なのは Unix ロケールのツール
（WinRAR / Bandizip は未測）。したがって:

- **閲覧・展開**は `zip_utils::password_candidates` の候補を順に試す。順は **書庫のコードページ
  （`ArchiveEncoding::code_page_for`、UTF-8 フラグ無しのエントリ名と同じ値）→ この機の ANSI
  コードページ → UTF-8** で、同じバイト列になるものと表せない文字を含むものは落とす。ZIP が
  符号化を定めていない 2 つ——フラグ無しの名前と鍵——は作成側のツールが同じ環境で同じ符号化に
  するので同じ値で読み、他国の書庫で名前のコードページを上書きすれば鍵もそれで試す。設定が
  既定（初回起動時の `GetACP`）なら先頭 2 つは畳まれて ACP → UTF-8 の 2 候補。
- **作成**（`write_zip`）は `zip_utils::password_bytes`＝ANSI コードページ（同じ機の 7-Zip /
  Explorer / bsdtar が開ける側）。表せない文字（絵文字など）を含む鍵は UTF-8 で暗号化する
  ——rar と違って `char*` の入口ではないので拒まない。NextFiler 自身（候補の UTF-8）と Unix の
  ツールでは開ける。best-fit で似た文字へ落とすことはどちらの向きでもしない（黙って別の鍵になる）。

> [!IMPORTANT]
> **候補を順に試す側は、検証値をたまたま通った誤候補を最終回答にしない。** `by_index_decrypt`
> が構築時に見るのは AES で 2 バイト・ZipCrypto で 1 バイトのパスワード検証値だけで、誤った候補を
> それぞれ 1/65536・1/256 で受理し、末尾（CRC / 認証コード）で初めて落ちる。そこで #1397 の
> 「鍵は認証済みなので破損」で終えると、次の候補なら開けた書庫を「壊れている」にする。規則は
> 3 つ: **末尾で落ちた候補の次にまだ候補があればそれも試す**／全候補が検証値で落ちたときだけ
> 「パスワードが違います」／検証値を通った候補が末尾で落ちて他に無いときだけ破損
> （閲覧側 `read_entry_with_candidates`・展開側 `resolve_zip_key`）。
>
> 展開は**暗号化エントリごとに通った候補を控え、本展開はそれを使う**。本展開で候補を選び直しては
> いけない——そこで検証値をすり抜けた別の候補を掴むと、事前検査が塞いだ部分出力がそのまま戻る。
> **書庫全体で 1 つに固定してもいけない**（PR#2179 レビュー P2）：ZIP の鍵はエントリ単位で、既存の
> 書庫へ別のツール・別の環境で追記すると、同じ綴りの鍵でも既存エントリが CP932・追記分が UTF-8
> という正当な書庫ができる。最初に通った候補で固定すると後続はその候補しか試されず、正しい鍵を
> 入れ直しても「違います」が決定的に繰り返す。エントリごとに決めれば 0 バイトのエントリ
> （ZipCrypto では CRC が 0・検証値が `0x00` で末尾照合が誤候補を弾けない）も問題にならない——
> 検証値を通った候補で復号した 0 バイトは正しい中身そのもの。直前のエントリで通った候補は次の
> エントリでも先に試す（同じ書庫の中では同じ符号化が続くのが普通）。
>
> 閲覧側の `read_entry_bounded`（プレビュー）は途中までしか読まないので、すり抜けた誤候補の化けた
> 中身が返りうる（圧縮方式に依らず、末尾まで読まない限り検出できない）。防ぐには末尾まで読む
> （＝上限の意味が無くなる）しかなく、確率と「候補が 2 つ以上あるのは非 ASCII の鍵だけ」から
> 払っていない。
>
> ZipCrypto の書庫は `zip` クレートでは作れない（書き出しが `pub(crate)`）ので、このすり抜けを
> 決定的に作るテストの材料は `tests::zip_fixtures::build_zipcrypto_zip`（生のバイナリ）と、誤鍵で
> 検証値が通る／落ちる暗号化ヘッダーを探す `zipcrypto_prefix_slipping_through` /
> `zipcrypto_prefix_rejecting`。

**ネストした書庫も自分の鍵を持てる**（#1972）。内側は一時ファイルへ書き出してから開くため、
provider が受け取る物理パスは実行のたびに変わる一時パスで、そこへ鍵を預けても次の開き直しには
効かない。そこで引き当てのキーを**書庫の同一性**（`domain::archive_identity::ArchiveIdentity`。
物理の根と、その中を辿る成分列を**別々に**持つ）にし、一時パスはその**別名**として
`ArchivePassword::alias` に登録して繋ぐ。

**根と中で比較規則が違う。** 根は Windows のパスなので大文字小文字を畳むが、書庫の中の
名前は**区別する**——ZIP のエントリ名は書庫の中の文字列で、provider は完全一致で列挙・
検索するので、同じ `outer.zip` の中に `secret.zip` と `SECRET.ZIP` が両方在って別々に開ける。

provider 側の契約は変わらない——**受け取った物理パスでそのまま引けばよい**。別名を登録するのは
書き出した当人（`ArchiveFileSystemFactoryImpl::create` が `identity` 引数を受け取る）で、登録の
生存期間はその書庫を読む `FileSystem` と同じ。新しい形式を足すときに意識することは無いが、
**provider と生成器へ同じ `ArchivePassword` を配る**必要はある（`infrastructure::archive_wiring`
が本番・テスト共通の組み立て点）。

エンコーディング（`ArchiveEncoding`）のほうは**ネスト対象外のまま**である。上書きの単位は
利用者が指せる物理書庫で、根の復号結果として内側の名前ごと変わる。

作成側（パスワード付き書庫を**作る**）は #1397 の P2 で、この節の対象ではない。

### 書き込み（#1477）

`ArchiveFileSystem` が `as_writable()` で `Some` を返すのは、**物理書庫で、かつ provider が
`ArchiveProvider::editor()` で `ArchiveEditor` を返すとき**だけである。現状 editor を持つのは ZIP
（`ZipArchiveProvider`）だけで、ネストした書庫（一時コピーを開いたもの。書き換えても元の書庫へ戻らない）と、
7z / RAR / tar 系 / 単体圧縮 / CAB / ISO / LZH は従来どおり読み取り専用（`None`）。`as_compressible()`
は常に `None`。`test_read_only_operations_return_none` が「editor を持たない形式は読み取り専用のまま」を守る。

書き込み系コマンド（削除・名前の変更・新規フォルダー・貼り付けなど）は、この `as_writable()` が
`None` であることを見て**実行前に**塞がれる（メニューは淡色、キー割当からの実行は警告トースト）。
規則と対象コマンドの一覧は
[commands.md の「読み取り専用の場所」](../specs/operations/commands.md#読み取り専用の場所) にある。
判定は能力（`as_writable()`）だけを見て「アーカイブかどうか」では分岐しないので、ZIP が書き込み可に
なったときも UI 側は何も変えずに書き込みコマンドが通った。

#### `ArchiveEditor` と `ArchiveEditPlan`

`src/domain/archive_provider.rs` の `ArchiveEditor` が書き換えの口である。呼び出し側（FS 側の
`archive_filesystem/writable.rs`）は、追加・削除・改名・更新日時の変更を `ArchiveEditPlan` にまとめて
渡し、editor（`zip_edit.rs`）は書庫全体を同じフォルダーの一時ファイルへ書き直して、`ReplaceFileW` で
原子的に置き換える（ACL・属性・作成日時は保たれる）。`writable.rs` に `ReplaceFileW` の呼び出しは無い。
他のプログラムが書庫を開いていると置き換えに失敗し、書庫は変わらない。
アクセス拒否（一時ファイルを作れないフォルダー・読み取り専用属性の書庫）は他の直接 API の書き込みと
同じ専用の文言で伝える（[elevation.md §6](../specs/operations/elevation.md#6-シェルを通らない操作)。#2710）。

書庫 FS は、書き込みに関わる次の能力も持つ。

- `name_equivalence()` は `Exact`（書庫内の照合は大小を区別する。provider の照合が厳密一致のため）。
- `backing_file()` は物理書庫だけ `Some`（ネストした書庫は `None`）。
- 書き込みバッチは**スレッドごと**に持つ（`writable.rs`）。同じ `ArchiveFileSystem` の `Arc` を
  Concurrent レーンの編集の書き戻しと Exclusive レーンのコピーが共有するため。
- 書庫内の copy / move のネイティブ転送（`copy_items` / `move_items`）と `set_attributes` は
  `Unsupported`（転送は `cross_fs_copy_items` が受け持つ）。

コピー・移動の転送と日時の一括変更は **1 回の書き換えにまとめる**。名前の変更（一括リネームを含む）・複製・削除・新規作成は操作 1 回（一括リネームと複製は 1 件）ごとに書庫を書き直すので、大きな書庫では時間がかかる。転送ジョブは宛先 FS の
`WritableFileSystem::begin_write_batch` / `commit_write_batch` で挟まれ（`cross_fs_copy_items`、
`UpdateTimestampsJob`）、書庫はその間の追加を仮置きして commit でまとめて確定する。commit が失敗したら
成功扱いの項目は失敗へ戻り、移動の出所は消えない。バッチの外の書き込み（編集の書き戻し・分割・
チェックサム・文字コード変換）は `flush` で 1 回ずつ確定する。

#### ZIP の実装方針（`src/infrastructure/zip_edit.rs`）

**触らないエントリは元のバイト範囲のまま新しい書庫へ写す**。zip crate の `raw_copy_file` は、UTF-8
フラグの無い CP932 名などのエントリ名を作り直してしまい、既存の名前が変わる。そこで中央ディレクトリ
とローカルヘッダー・圧縮データを元のバイト列のままコピーし、新しく足す・改名したエントリだけを
UTF-8 名（フラグ付き）で書く。既存の名前も圧縮データも 1 バイトも変わらない。

次の書庫は**操作の開始時に**日本語のエラーで断る（途中まで書いて失敗させない）:

- 暗号化エントリを含む
- ZIP64（4 GiB 超・65535 件以上）
- 自己解凍などの先頭データ付き、分割書庫
- 壊れて見える書庫（ブロックの範囲が重なる、読めたエントリ数が EOCD の記録と合わない＝生の名前が
  同名で重複していて `ZipArchive` が畳んだ場合など）

#### 他の形式に足すとき

`ArchiveProvider::editor()` が `Some` を返す実装を足せば、FS・UI・ジョブ側は変えずに書き込み可になる。
ただし形式の性質に注意する。tar 系は**ランダムアクセスが無い**ので、変更のたびに全エントリを読み直して
書き直す形になる（圧縮 tar は展開しながら）。ZIP のように「触らない部分をバイト範囲のまま写す」
ことはできず、書き直しの前後でメタデータが保たれるかを形式ごとに確かめること。暗号化・分割・
先頭データ付きなど、安全に書き直せない書庫は ZIP と同じく操作の開始時に断る。

### 作成側（圧縮・展開）との関係

このページが扱うのは**閲覧と書庫内の編集（ZIP）**である。アーカイブの**作成と展開**は別系統で、
`LocalFileSystem` の `CompressibleFileSystem` 実装（`src/infrastructure/local_filesystem/archive.rs`）が
担当する。形式の識別も別で、読み側が「どのプロバイダーが `supports()` を返したか」でしか
形式を表さないのに対し、作成側は `ArchiveFormat`（`src/domain/archive_format.rs`）という
enum を持つ（#866）。目的が違うため統合していない——閲覧できる `.rar` / `.iso` / `.lzh` などは
書き込み手段が無く、`ArchiveFormat` には載らない。

作成・展開できるのは ZIP / 7z / TAR / TAR+gzip / TAR+bzip2 / TAR+xz / TAR+zstd の 7 形式で、
一覧は [commands.md の「圧縮」](../specs/operations/commands.md#圧縮) を参照。形式を
足すときは `ArchiveFormat` のマクロ呼び出しに 1 行足し、`compress_items` と `extract_items` の
`match` を埋める（`ALL` も UI の選択肢もそこから生成される）。**読み側のプロバイダーが無い形式を
作成側だけに足さないこと**——`archive.rs` のラウンドトリップテストが `ArchiveFormat::ALL` を
回して、書いたものを対応するプロバイダーで読み戻せることを検証しているため、コンパイルが
通らなくなる。マクロの `| "別名"` に足す別名拡張子も**閲覧側が引き受ける綴りだけ**にすること
（`every_format_extension_is_also_accepted_by_the_browsing_provider` が両側を突き合わせている）。

**展開（`extract_items`）はプロバイダーへ委譲していない**（#1275）。プロバイダーの `read_entry`
はエントリごとに書庫を開き直して線形に探すので、閲覧の 1 件取り出しには妥当でも、全件展開に
使うとエントリ数の 2 乗で効く（`.tar.gz` や 7z ソリッドでは毎回ストリーム全体を復号し直す）。
展開側は各形式のクレートを直接使い、**書庫を 1 回開いて先頭から順に**書き出す。結果として、
閲覧だけできる `.rar` / `.iso` / `.lzh` / `.cab` / 単体圧縮は展開コマンドの対象外
（`AppError::UnsupportedArchiveFormat`）で、従来どおり `archive://` として開いて中身をコピー
する経路で扱う。これらまで展開したくなったら、`ArchiveProvider` に**先頭から全エントリを
順に流す**入口を足すのが筋で、`read_entry` を回すのでは足りない。

系統は別だが、**書庫ファイルを読む口だけは共有している**——展開側の書庫も圧縮側の元ファイルも
閲覧側と同じ `ArchiveSource` で開き、zip / 7z の展開は失敗の分類も同じ `failure_or_io` を通る
（tar 系の展開と圧縮元の読み取りは `failure_or_io` を通さず `AppError::Io` へ直接落とすが、
出所の区別が要る分類を持たないので結果は同じ。前述「書庫ファイルの読み口」）。

---

## 各プロバイダーの概要

### ZipArchiveProvider

- **対応拡張子**: `.zip`
- **依存クレート**: `zip`
- **特記事項**: macOS メタデータ（`__MACOSX/`）を自動的に除外する。
  コンストラクタ引数を取るプロバイダーの 1 つで、`ZipArchiveProvider::new(encoding)` に
  `Arc<ArchiveEncoding>`（`src/application/archive_encoding.rs`）を渡す（エンコーディングを受けるのは
  ZIP と LZH。鍵の `ArchivePassword` を受けるのは ZIP の `.with_password(..)` / 7z の
  `SevenZArchiveProvider::new(password)` / rar の `RarArchiveProvider::new(password)`）。**1 つのコードページ
  ではなく解決器を持つ**のは、書庫ごとの上書き（#1502）があるため——復号に使う値は
  「どの書庫を開いているか」で決まるので、`list_*` / `exists` / `read_entry` の各呼び出しで
  受け取った書庫パスを使って**呼び出しごとに 1 度**（エントリごとではなく）引く。
  上書きが無いときの既定は設定 `zip_filename_encoding`（初回起動時に `GetACP()` を保存。
  [configuration.md 1.3](../specs/operations/configuration.md#13-zip_filename_encoding-の初回確定)）で、
  `main.rs` が供給する。`ZipArchiveProvider::with_code_page(cp)` は固定値で作るテスト用の近道、
  `Default` 実装は `CP_UTF8`（65001）を仮定するテスト・後方互換用。
  同じ `ArchiveEncoding` は**展開コマンドも使う**（`LocalFileSystem::with_zip_encoding`。#1283）。
  展開はプロバイダーを経由せず `zip` クレートを直接使うが、名前の復号だけは
  `zip_utils::decode_entry_name` を共有し、コードページも同じ 1 か所から引くので、一覧と
  展開結果の名前が一致する。
  ファイル名の文字コードを書庫の中に持たない形式なので、
  `ArchiveProvider::uses_filename_code_page()` を `true` で上書きする（もう 1 つは
  `LzhArchiveProvider`。指定 UI の出し分けはこの申告を見る。拡張子を UI 側へ書き写さない）。
  `filename_code_page_default()` は既定のまま `None` ＝設定値をそのまま既定にする。ZIP は
  世界中の道具が作るので、閲覧者の環境の ACP が最も当たりやすい。

### RarArchiveProvider

- **対応拡張子**: `.rar`
- **依存クレート**: `unrar`
- **特記事項**: `unrar` クレートは libunrar のラッパー。`unrar` バイナリへの依存はない。
  **唯一 `read_entry_bounded` で「先頭 N バイト」を返せない形式**（`unrar` は展開結果を `Vec<u8>`
  で一括にしか返さず、データコールバックから中断する手段も公開していない）。ヘッダー申告の
  展開サイズで事前に判定し、上限を超えるエントリはエラーにする。判定が健全なのは libunrar が
  出力を申告値（`DestUnpSize`）でクランプするため。結果として、上限を超える RAR エントリの
  プレビューはメタ表示に、その中の `.lnk` / `.url` は従来経路へフォールバックする。
- **libunrar の利用はプロセス内で直列（#2451）**: libunrar のエラー状態はプロセスに 1 つ
  （vendor の `global.hpp` の `ErrHandler`）で、`RAROpenArchiveEx` は rar でないと判定したときに
  その時点のグローバル値から `OpenResult` を決める（`dll.cpp`）。並走する走査の失敗（誤鍵の
  `RARX_BADPWD` など）が混ざり、ただの `.rar` が `ArchivePasswordIncorrect` や `Io` で返っていた。
  書庫を開く入口 2 つ（`open_for_listing` / `open_for_processing`）が `static UNRAR` を取り、
  書庫を閉じるまで持つ（`ensure_not_truncated` の前に手放す）。**libunrar を呼ぶコードを足すときは
  必ずこの 2 つを通す。** 代償として、別の書庫どうしでも rar の操作はすべて 1 本に並ぶ——書庫からの
  コピー（`open_read` はエントリごとに `read_entry`）・フォルダーサイズ・ネスト書庫の取り出しも
  含み、NAS 上の rar の読み取りが止まっている間はローカルの rar の一覧・プレビューも待つ。
  **錠の待ちは `cancel` を見ない**（キャンセルが効くのは錠を得た後）。
- **失敗は `UnrarError::code` で分類する（#2141）**: unrar の読み口（エントリ走査）は
  `ArchiveSource` に乗らないので `SourceFailure` の記録は無く、`classify` がファイル側のコード
  （`EOpen` / `EClose` / `EWrite` / `ECreate`）を
  `Io`、鍵のコード（`MissingPassword` / `BadPassword`）を `ArchivePasswordRequired` /
  `ArchivePasswordIncorrect`（#2151）、それ以外を `ArchiveError` にする。`ERead` は `RARX_READ` と
  `RARX_FATAL`（書庫側の異常でも立つ）の合流なので `ArchiveError` 側。OS のエラーコードは
  libunrar が捨てるので `Io` でも `raw_os_error()` は `None`（上の「例外は rar」の段落）。
- **暗号化書庫の鍵は `ArchivePassword` から `Archive::with_password` で渡す（#2151）**: 書庫を
  開く入口は `open_for_listing` / `open_for_processing` の 2 本だけで、どちらも預かりを引いてから
  開く。鍵が要ると分かる時点は `when` で変わる——ヘッダー暗号化書庫は `RAROpenArchiveEx` が
  （コールバック未設定＝`SilentOpen`）HEAD_CRYPT の手前で止まって**成功**し、最初の
  `RARReadHeaderEx` が `MissingPassword@Read`（誤鍵は `BadPassword@Read`）、中身だけ暗号化した
  書庫は本文を読む `@Process` で立つ。分類は `code` だけを見る。**RAR4 の中身暗号化に誤鍵を
  渡した失敗は `BadData`** で、鍵のせいにしない——RAR4 はパスワード検証値を持たず、復号結果の
  CRC 不一致にしかならないので壊れた書庫と区別できない（#1397 の「正しい鍵で壊れた書庫を
  『パスワードが違います』にすると同じ鍵を入れ続ける限り終わらない」の規則）。RAR5 は検証値を
  持ち `BadPassword` で返る。閲覧のみの形式なので展開側の配線は無く、中身だけ暗号化した rar の
  鍵は明示コマンド「書庫のパスワードを入力」で預ける（#2177。上の「暗号化された書庫」）。
  **鍵は ACP のバイト列にしてから渡す**（`code_page::encode(GetACP())`）。`unrar` クレートの
  `with_password` は `&[u8]` を `CString` にして `RARSetPassword(char*)` へ渡し、libunrar は
  それを `CharToWide`＝`MultiByteToWideChar(CP_ACP, …)` で読む（ワイド版の入口
  `UCM_NEEDPASSWORDW` はクレートが公開していない）。UTF-8 のまま渡すと ASCII 以外の鍵が
  読み替えられて別の鍵になり、正しい鍵で「パスワードが違います」を繰り返す。7z はクレートが
  仕様どおり UTF-16LE にするので変換不要、zip は符号化が作成側ツール依存なので候補を順に試す
  （上の「鍵の符号化」）。ACP に表せない文字（絵文字など）を含む鍵は
  `char*` の入口では渡しようがなく、best-fit で似た文字に落とすと黙って別の鍵になるので、
  変換せず **`ArchivePasswordIncorrect` として返す**（PR#2176 レビュー P2）。ナビゲーション側は
  入力値を検証前に預け、`ArchivePasswordIncorrect` のときだけ尋ね直す直前に預かりを捨てる
  （`open_archive_password`）。`ArchiveError` にするとその破棄経路に乗らず、正しい鍵が ASCII の
  書庫で 1 度絵文字入りに打ち間違えた値がセッション中その書庫に貼り付いて、正しい鍵を入れ直せ
  なくなる。本当に ACP に無い文字を鍵に持つ書庫はこの入口からは開けない（文言は「パスワードが
  違います」で理由は出ない。理由は `warn` ログ）。
- **本文の途中で切れた書庫は自前のブロック走査で検出する（#2150）**: libunrar はエントリ本文の
  途中でファイルが終わると `UnexpEndArcMsg` で `RARX_WARNING` を立てるだけで、`RARReadHeaderEx` は
  `ERAR_END_ARCHIVE` を返し、`unrar` クレートはそれを正常終了（`None`）に畳む。そのままだと
  `list_entries` が切断位置までの部分一覧を `Ok`、`exists` が切断以降を `Ok(false)`（「確かに
  無い」＝タグ掃除 / Undo の根拠）で返す。警告は公開 API に出ないので、`ensure_not_truncated` が
  libunrar と同じ規則（`NextBlockPos > ArcSize`）を RAR4 / RAR5 のヘッダーサイズと本文サイズ
  （RAR4 `HEAD_SIZE` + `PACK_SIZE`（`LHD_LARGE` の上位 32 bit 込み）、RAR5 `vint HeadSize` +
  `vint DataSize`）だけで再現し、**一覧の完了・`exists` の `Ok(false)`・`read_entry` の
  「見つからない」の直前**で呼ぶ（見つかった側の `Ok(true)` は開かない）。切れていれば
  `ArchiveError`、書庫を読めなければ `Io`。**この読み口は `ArchiveSource`**（#2122）なので、
  unrar のエントリ走査と違って NAS の瞬断はここで再開される。コストはエントリ数に比例する（ヘッダーごとの
  seek + 小さな read をもう 1 周。クレートがブロック位置を出さないので避けられない）。libunrar の
  走査が正常終了した後にだけ呼ぶのでヘッダー CRC の検査は libunrar 任せ（RAR4 でヘッダーの途中で
  切れた書庫は先に `BadData` で止まる。RAR5 は `ReadHeader50` が CRC より先に `UnexpEndArcMsg` で
  `ERAR_END_ARCHIVE` にするので、ヘッダー途中の切断もここが唯一の観測点）。
  **検出できない限界**: (1) ブロック境界ちょうどで切れた書庫（ENDARC だけが欠けた形）は libunrar
  同様に RAR 1.5 の ENDARC 無し書庫と区別が付かない。(2) **分割ボリュームは渡された巻しか見ない**
  ——`unrar` クレートは `UCM_CHANGEVOLUMEW` で次巻へ続けて走査するので、2 巻目以降が本文途中で
  切れていれば従来どおり部分一覧の `Ok` / `Ok(false)` になる（次巻名の解決が要るので未対応）。
  (3) 暗号化ヘッダー（RAR4 `MHD_PASSWORD`、RAR5 の暗号化ヘッダー）と、先頭に signature が無い
  ファイル（SFX 前置を含む）は判定しない。RAR5 の fixture `tests/fixtures/rar5_single.rar` は
  `unrar` 0.5.8 クレート同梱 `data/solid.rar` の複製（1 エントリ・solid）。
- **一括読み `read_entries_bounded` は書庫を 1 パスで走査する（#2640）**: 要るエントリは `read`、
  それ以外は `skip`。libunrar はソリッド書庫の `RAR_SKIP` を出力なしの展開で処理する（vendor の
  `dll.cpp` `ProcessFile`。非ソリッドはシークだけ）ので、既定実装（1 件ずつ）だと読むたびに先頭から
  展開し直して O(N²) になる。**上限は 1 件読みと同じ**——申告展開サイズが `limit` を超えるエントリは
  `read` せず `ArchiveEntryTooLarge` を届けて `skip` する（ソリッドの `skip` は展開するが出力を溜めない）。
  失敗の規則は 7z に揃える: 開けない・ヘッダー・鍵・I/O・取り消し・`skip` の失敗は未着の全添字へ。
  **1 エントリの本文の破損（`ArchiveError`）だけはその要求に閉じ、書庫を開き直して残りを続ける**
  ——クレートの `read` は失敗するとカーソルごと消費するので、同じ走査は続けられない。開き直しは毎回
  少なくとも 1 件を決着させるので回数は要求件数で抑えられ、ソリッドで壊れたエントリより後ろは開き直した
  走査の `skip` がその破損で失敗して全件へ届く。走査を終えて残った要求は `ensure_not_truncated` を
  通してから「見つからない」にする。錠（`UNRAR`）は 1 パスの間ずっと持ち、**`on_entry` も錠の中で
  呼ぶ**——コールバックから rar の操作へ再入するとデッドロックするので、届いた値は控えるだけにする。

### SevenZArchiveProvider

- **対応拡張子**: `.7z`
- **依存クレート**: `sevenz-rust2`
- **先頭だけの読み（`read_entry_bounded` / `read_entries_bounded`）は要るブロックだけを復号する**（#2636）。
  `ArchiveReader::for_each_entries` は全ブロックを順に復号するので使わず、`Archive::read` を 1 回だけ行い、
  `stream_map.file_block_index` で要るエントリのブロックを引いて `BlockDecoder` で 1 ブロックずつ復号する。
  エントリは callback が渡す `&ArchiveEntry` を `archive.files` 内の同一性（`ptr::eq`）で引く。
  **`BlockDecoder::for_each_entries` は読み残しを捨てない**ので、同じブロックの後ろにまだ要るエントリが
  あれば、上限超過分と要らないエントリを `io::sink()` へ読み捨ててから進む（捨てないと後続が
  エラーにならずにずれたバイト列で返る）。最後の要るエントリを読んだらそのブロックを打ち切る。

### TarArchiveProvider

- **対応拡張子**: `.tar`, `.tar.gz`, `.tgz`, `.tar.bz2`, `.tbz2`, `.tar.xz`, `.txz`, `.tar.zst`, `.tar.lz4`, `.tlz4`
- **依存クレート**: `tar`, `flate2`, `bzip2`, `xz2`, `zstd`, `lz4_flex`
- **特記事項**: 複合拡張子（`.tar.gz` 等）を処理するため `supports()` をオーバーライドしている。
  デフォルト実装の `path.extension()`（末尾の単純拡張子のみ）ではなく、ファイル名全体
  （`path.file_name()`）に対して各拡張子の `ends_with` を試す実装になっている。
- **エントリ境界でキャンセルを見る（#2109）**: 逐次形式なので一覧も `exists` も `read_entry` も
  目的のエントリまで（一覧なら末尾まで）本文を読み飛ばす。走査ループ（`list_entries_in` /
  `list_directory_in` / `exists_in` / `read_entry_in`）は各エントリの先頭で `check_cancellation` を
  呼び、**ループを抜けた後にももう 1 回呼ぶ**（最終本文の読み飛ばし中に立ったトークンは次の
  `next()` が `None` を返すのでループ本体では見えない。PR#2110 レビュー P2、`exists_in` は #2141）。
  開く処理（`open_tar`）と分けてあるのは、読み口を差し替えたテストから呼ぶため。
- **失敗は読み口の記録を先に見て分類する（#2120）**: `open_tar_with` が `(tar::Archive, SourceFailure)` を
  返し、走査ループの `map_err` はすべて `tar_failure_or_io`（`failure_or_io` への委譲）を通す。
  `read_entry_in` の本文読み（`read_prefix`）は `io_or_recorded`。`exists_in` も同じ規則で
  `Result<bool, AppError>` を返す（#2127。`bool` だった頃は失敗を `false` に畳んでいた）。
  `tar` と各復号器は読み口の `io::Error` を包まずに返すが、`to_string()` で `ArchiveError` に潰すと
  `raw_os_error` が落ちて NAS の瞬断が「書庫が壊れている」に化ける。

### GzArchiveProvider

- **対応拡張子**: `.gz`, `.bz2`（ただし `.tar.gz` / `.tar.bz2` は除外）
- **依存クレート**: `flate2`, `bzip2`
- **特記事項**: 単体の `.gz` / `.bz2` ファイルは内部に 1 エントリのみ持つ「シングルエントリアーカイブ」として扱う。
  `.tar.gz` は `TarArchiveProvider` が担当するため除外される。

### XzArchiveProvider

- **対応拡張子**: `.xz`（ただし `.tar.xz` は除外）
- **依存クレート**: `xz2`
- **特記事項**: 単体の `.xz` ファイルをシングルエントリアーカイブとして扱う。`.tar.xz` は `TarArchiveProvider` が担当。

### ZstArchiveProvider

- **対応拡張子**: `.zst`（ただし `.tar.zst` は除外）
- **依存クレート**: `zstd`
- **特記事項**: 単体の `.zst` ファイルは内部に 1 エントリのみ持つ「シングルエントリアーカイブ」として扱う。
  `.tar.zst` は `TarArchiveProvider` が担当するため除外される。`GzArchiveProvider` と同仕様。

### Lz4ArchiveProvider

- **対応拡張子**: `.lz4`（ただし `.tar.lz4` は除外）
- **依存クレート**: `lz4_flex`
- **特記事項**: 単体の `.lz4` ファイルは内部に 1 エントリのみ持つ「シングルエントリアーカイブ」として扱う。
  `.tar.lz4` は `TarArchiveProvider` が担当するため除外される。`ZstArchiveProvider` と同仕様。
  展開後サイズは LZ4 フレームヘッダーを直接解析して取得する（Magic 4 バイト確認 → FLG バイトの C.Size フラグ（bit3）確認 → 立っていれば続く 8 バイトを LE 整数として読む）。lz4 CLI はデフォルトで content_size をヘッダーに書き込まないため、書き込まれていない場合は `0` を返す。

### CabArchiveProvider

- **対応拡張子**: `.cab`
- **依存クレート**: `cab`
- **特記事項**: Microsoft Cabinet 形式。複数エントリを内包できる。

### IsoArchiveProvider

- **対応拡張子**: `.iso`
- **依存クレート**: `hadris-iso` / `hadris-udf`
- **特記事項**: 光ディスクイメージをディレクトリツリーとして列挙する。
  ISO は同じ内容を**複数の名前空間**で持てるため、どれを見るかを `IsoView::open` が
  1 か所で決めて一覧・存在確認・読み取りの全経路へ配る（経路ごとに選ぶと、一覧に出た名前で
  開けないという食い違いが出る）。優先順は
  **UDF → Rock Ridge → Joliet → ISO 9660 の生名**。

  **UDF が頭なのは Windows がそう振る舞うから**（#1856）。UDF を持つ ISO では、ISO 9660 側に
  何が書かれていても Windows は UDF の名前を出す（IMAPI2FS で `Fs=4/5/7` の 3 種を作り
  `Mount-DiskImage` の列挙と突き合わせて実測）。UDF 名は Joliet の 64 文字上限も受けない。
  **UDF だけを持つ ISO は、UDF を読まないと開くことすらできない**——`IsoImage::open` は
  LBA 16 に `CD001` を要求するのに対し、UDF のボリューム認識シーケンスはそこに `BEA01` を
  置くため `InvalidData` で落ちる。`IsoView::open` は UDF として開けなければ黙って ISO 9660 へ
  落ちる（UDF を持たない ISO が大半で、そこでの失敗は「無い」という答えそのもの。
  `parse_vrs` は LBA 16 から 16 セクターしか走査しないので空振りは安い）。

  Rock Ridge が Joliet より上なのは、`NM` が全エントリに入るのが普通で Joliet の
  64 文字上限も受けないため。この 3 つは `hadris-iso` の `RootDirs::best_choice()` と同じ
  順位だが、こちらは**条件を書き下す**。あちらの順位は公開されていない係数表
  （`EntryType::usefulness`）で決まるので、`Ord` に委ねると上流が係数を変えたときに黙って
  別の名前空間へ移る。同じ理由で `hadris-optical` の `OpenPolicy::PreferUdf` にも乗らない。

  **Joliet の検出は上流の欠陥を自前で迂回している**（#1842）。`hadris-iso` は SVD の
  エスケープシーケンス欄を `JolietLevel::escape_sequence()`——32 バイトを**スペース埋め**で
  返す——と丸ごと比較するが、実際の ISO は同じ欄を **NUL 埋め**で書く（Windows の IMAPI2FS
  製で `25 2f 45 00 00 …` を実測）。よって一致せず Joliet は常に見落とされ、名前が 8.3 に
  化けて**非 ASCII は `______~1.TXT` のように復元不能**になっていた。`find_joliet_root` は
  `read_volume_descriptors()` から SVD を自分で拾い、先頭 3 バイトだけを見る
  `JolietLevel::from_escape_sequence()` で判定する。上流が直れば `best_choice()` の側が
  先に当たるので、この迂回は自然に使われなくなる。

  検出できた場合も名前は **UCS-2BE** なので、`String::from_utf8_lossy` では読めない
  （`\0L\0o\0n\0g…` になる）。`decode_joliet_name` で復号する。壊れ方が 2 つあるのは
  この 2 層のためで、テストは**エスケープ欄の埋め方だけを変えた 2 つの ISO** で同じ姿に
  なることを見る。

  **UDF は `hadris-udf` に「ボリュームを開くところまで」だけを任せる**（#1856）。VRS →
  Anchor Volume Descriptor Pointer → ボリューム記述子列 → File Set Descriptor の解決と、
  記述子の型・タグ検証・FID の切り出しはあちらのもので、**ディレクトリの走査と ICB の
  読み取りは `iso_provider/udf.rs` が持つ**。クレートの一覧（`UdfDir` / `read_file`）に
  乗らない理由が 3 つあり、どれも ICB を自分で 1 回読めば同時に解ける。

  1. `UdfDirEntry` は**更新日時を持たない**。ISO 9660 側は日時を出しているので、そのまま
     乗ると `ISO 9660 + UDF` の ISO で日付列が消える。
  2. **先頭だけを読む口が無い**（`read_file` は全量）。`read_entry_bounded` の契約
     ——「上限を超える分は展開しない」（#1091）——を満たせない。
  3. `dir::decode_filename` が CS0 圧縮 ID 16（UTF-16BE）を 1 コードユニットずつ
     `char::from_u32` に掛けるので、**サロゲートペアが黙って落ちる**（`emoji-😀.txt` が
     `emoji-.txt` になるのを実測）。生バイトは `UdfDirEntry` に残らないため、クレートの
     一覧に乗る限り外からは直せない。

  クレート側の一覧は種別とサイズを埋めるためだけに子の ICB を読み直すので（Known
  Limitations の「one extra seek per file」）、自前で走査すればその重複も無くなる。
  **ただしルート直下だけは例外**——ルートの ICB は File Set Descriptor にあるのに
  `UdfVolume` が公開していないので、`IsoView::open` は ECMA-167 4/14.4.3 の「ルートの親 FID は
  ルート自身を指す」規約に頼ってクレートの `root_dir()` を 1 度だけ通る。そのぶんルート直下は
  二重に読む（ルート 500 件で 1.0〜1.3 ms・通常のルートで 11〜15 µs の実測）。避けるには
  ボリューム記述子列の走査と partition map の解決を自前で持つことになる。

  **UDF のフィクスチャだけはリポジトリに実物を置く**（`tests/fixtures/udf_only.iso` /
  `udf_iso9660.iso`。IMAPI2FS 製で `FileSystemsToCreate` が `4` と `5`）。Joliet 側のように
  その場で書き出さないのは、**読む側と同じ系統のコードで書くと自己整合してしまう**ため。
  1 本 1.1 MB あるがほとんどが 0 なので、git のオブジェクトは 2 本あわせて 8 KB 弱に収まる
  （実測 5,217 + 2,083 バイト）。優先順の検査は
  **2 つの名前空間が別の答えを返すことを先に確かめる**——同じ答えなら、順序を入れ替える
  変異が素通りする。

### LzhArchiveProvider

- **対応拡張子**: `.lzh`, `.lha`
- **依存クレート**: `delharc`（`lhx` feature 有効）
- **特記事項**: LZH / LHA 形式。複数エントリを内包できる。
  ZIP と並んで**エンコーディングを受け取るプロバイダー**で、`LzhArchiveProvider::new(encoding)`
  に ZIP と同じ `Arc<ArchiveEncoding>` を渡す（#1633）。LZH ヘッダーは ZIP の UTF-8 フラグに
  相当するものを持たず、エントリ名の文字コードは外から与えるしかないため
  `uses_filename_code_page()` が `true`。
  **既定は設定 `zip_filename_encoding` ではなく CP932**（`LZH_DEFAULT_CODE_PAGE`）で、
  `filename_code_page_default()` がそれを申告する。実在する LZH はほぼ日本語圏の道具で
  作られており、閲覧者の ACP が 1252 でも CP932 が当たる。優先順は
  **書庫ごとの上書き → 形式の既定 → 設定**（`ArchiveEncoding::code_page_for_format`）。
  復号そのものと**先行バイト範囲**は `infrastructure/code_page.rs` を共有する。パス区切りを
  復号前のバイト列の上で探すため、どのバイトが 2 バイト文字の先行バイトかを
  `GetCPInfo` から取ってコードページに追随させる（CP932 は `0x81–0x9F` / `0xE0–0xFC`、
  GBK / UHC / Big5 は `0x81–0xFE`）。ここを固定にすると、2 バイト目が `0x5C` / `0x2F` の
  文字を含む名前でパスが誤分割される。
  展開・作成は非対応（`ArchiveFormat` に無い）なので、指定が効くのは一覧の表示だけ。
- **読み口は `ArchiveSource`（#2149）**: `delharc::parse_file` ではなく `open_lzh_with` が
  `LhaDecodeReader::default()` + `begin_new(source)` で開く（`new` と同じ `LhaHeader::read` +
  復号器の構築。`new` でない理由は次の項）。失敗は読み口の記録を先に見て分類する（`lzh_failure_or_io`、
  `tar_failure_or_io` と同じ `failure_or_io` への委譲）。**`LhaError::Io` の variant では振り分けない**
  ——`delharc` は書庫が途中で切れていると EOF を自前で `LhaError::Io(UnexpectedEof)` に合成する
  （`stub_io::read_exact` / `bitstream`）ので、読み口の記録が無い `Io` は書庫側（`ArchiveError`）。
  本文読み（`read_prefix`）も `std::io::Read for LhaDecodeReader` が `LhaError` を `io::Error` に畳んで
  返すため、`AppError::Io` を記録の有無で `ArchiveError` に直す（`lzh_read_failure_or_io`）。
  lzh でないファイル・途中で切れた書庫は `ArchiveError`、開けない書庫は `raw_os_error` 付きの `Io`。
- **空の書庫は「エントリ 0 件」として開く（#2161）**: 終端バイト `0x00` だけの lzh は実在する
  ——LHA for UNIX の `lha a`（`lhadd.c` の `cmd_add`）は入力を 1 件も読めなくても
  `write_archive_tail`（`putc(0x00)`）を書いて書庫を作る（`cmd_delete` は `new_archive_size <= 1`
  を「空」として書庫ごと消すので、0 バイトも 1 バイトも同じ「空」）。`LhaHeader::read` は先頭
  バイトが `0x00` でも EOF でも `Ok(None)` を返し、`LhaDecodeReader::new` はそれを
  `HeaderParse("a header is missing")` にするが、同じ読み方の `begin_new` は `Ok(false)` を返す。
  `open_lzh_with` はこの `bool` を `OpenedLzh::has_header` に持ち、走査ループ（`entries_in` /
  `exists_in` / `read_entry_in`）は `while has_header` で一度も回らず、`end_of_walk`（取り消しの検査）だけを
  通って `list_entries` が `Ok(vec![])`、`exists(子)` が `Ok(false)`、`read_entry` が
  「見つからない」（zip の空書庫と同じ）。**エラー文字列の照合で判定しない**——`Ok(false)` の意味は
  公開 API の仕様だが、メッセージの文面は版で変わりうる。**0 バイトの lzh も空の書庫**（`end_of_walk`
  が終端バイト無しの EOF を正常終端として受け入れているのと同じ読み方。分けるなら読み口の累計
  `consumed` が 0 か 1 かで分けられるが、分ける根拠が無い）。先頭が `0x00` 以外のゴミは従来どおり
  `ArchiveError`（`a_non_lzh_file_is_an_archive_error`）。
  **「空」と言えるのは終端マーカー（または EOF）の後ろに何も無いときだけ**——`begin_new` は先頭
  バイトが `0x00` なら後続が何バイトあっても `Ok(false)` を返すので、そのまま空と答えると
  ゼロ埋めされたコピー途中の `.lzh`（`CopyFile` は宛先の長さを先に確保し、未書き込み領域は 0 で
  読める）が「確かに空」＝ `exists(子)` の `Ok(false)`（タグ掃除 / Undo の「確かに無い」の根拠）に
  なる（#2139 / #2162 で潰した「判別できないときは不在に倒す」の同型）。`open_lzh_with` は
  ヘッダーが無かったときだけ読み口を 1 バイト探り（`ensure_nothing_follows`。`Ok(false)` の後の
  `into_inner` は `UnsupportedDecoder(take(0))` から読み口を返すので panic しない）、何か返れば
  `ArchiveError`（`a_zero_filled_lzh_is_not_an_empty_archive`）。`lha a` が作る空の書庫は 1 バイト
  ちょうど、0 バイトは EOF なので正規の 2 形はこの関門を通る。**本文の途中の終端バイト以降の
  ゴミは検出しない**（走査中の `0x00` を delharc は正常終端と読み、`end_of_walk` は「累計 >= 本文の
  終端」しか見ない）——ゼロ埋めされたコピー途中のファイルは書き込み済みの先頭数件だけが見え、残りは
  「確かに無い」になる。#2161 以前からの穴で、`ArchiveSource::metadata().len()`（開いたハンドル
  自身の長さ）と「終端バイトの位置 + 1」の比較を `end_of_walk` に足せば塞げる（未起票）。
- **エントリ境界でキャンセルを見る**: `next_file` は前のエントリの本文を読み飛ばしてから次の
  ヘッダーを読む逐次形式なので、tar と同じく走査ループ（`entries_in` / `exists_in` /
  `read_entry_in`）の各エントリ先頭で `check_cancellation` を呼び、**ループを抜けた後**は `end_of_walk`（内部で
  `check_cancellation`。次の項）で見る（最終本文の読み飛ばし中に立ったトークンは
  `next_file` が `Ok(false)` を返すのでループ本体では見えない。#2109 と同じ穴）。
- **本文の途中で切れた書庫は読み口の消費バイト数で検出する（#2159）**: `delharc` の `next_file` は
  前の本文を `discard_to_end` で EOF まで読むだけで `Take` の残量を見ず、続く `LhaHeader::read` は
  EOF を `Ok(None)`＝正常な終端と読む。そのままだと `list_entries` が切断位置までの部分一覧を
  `Ok`、`exists` が切断以降を `Ok(false)`（「確かに無い」＝タグ掃除 / Undo の根拠）で返す
  （rar #2150 と同形）。読み口を `read` が返したバイト数を数える `Counted` で包み
  （`open_lzh_with`。走査に要る 4 点は `OpenedLzh`＝復号器・失敗の記録・累計バイト数・先頭ヘッダーの有無）、
  各ヘッダーを読んだ直後の累計 + `header.compressed_size` を「本文の終端」として控え
  （`body_end_of`）、`next_file` が `Ok(false)` を返した直後の `end_of_walk` で累計がそこに届いて
  いなければ `ArchiveError`。rar と違い**追加 I/O は無い**（`LhaHeader::read` は要求量ちょうど
  `read_exact` し、復号器の `new` は先読みしないので、どの level・圧縮法でも等式が成立する。
  level 1 は `delharc` が拡張ヘッダー分を引いた後の `compressed_size` を `Take` に渡すので同じ）。
  `end_of_walk` は取り消しの検査も兼ねた**走査の終端の唯一の合流点**で、否定側の答え（一覧の
  完了・`exists` の `Ok(false)`・`read_entry` の「見つからない」）の直前にだけ置く。見つかった側
  （`exists_in` の `Ok(true)`・`read_entry_in` の本文読み）は通さない——一致したヘッダーが読めた
  ことが前の本文が揃っていた証拠で、切れた書庫でも切断より前に在るエントリの `exists` は
  `Ok(true)`（一致したエントリ自身の本文が切れていても「在る」。`read_entry` が同じエントリを
  読んで初めて `ArchiveError`）。
  **検出できない限界**: 本文の終端ちょうどで切れた（終端バイト `0x00` だけ欠けた）書庫は、
  終端マーカーを書かない正常な書庫と区別できない（`delharc` も EOF を終端と読む）。ヘッダーの
  途中で切れた形は `delharc` の `UnexpectedEof` 合成で先に `ArchiveError` になる（上の #2149）。
- **`exists` は一致した時点で読むのをやめる（#2160）**: tar の `exists_in` と同形の `exists_in` が
  ファイル一致またはディレクトリ接頭辞一致（暗黙ディレクトリは `starts_with("subdir/")` で走査中に
  決まる）で `Ok(true)` を返し、一致したエントリの本文も次のヘッダーも読まない
  （`exists_stops_reading_at_the_first_match` が消費バイト数の等式で固定）。#2159 までは
  `list_all_entries` で末尾まで走査してから `any` で探していたので、1 件目で一致しても書庫全体を
  読み、NAS 上の大きな lzh でタブ復元・タグ掃除・Undo の存在確認が一覧と同じコストだった。
  `list_directory` は全件が要るので引き続き `list_all_entries`。

---

## 新しい圧縮形式を追加する手順

例として `.xar` 形式を追加する場合を示す。

### 1. プロバイダーファイルを作成する

`src/infrastructure/xar_provider.rs` を新規作成する。

```rust
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io, io_or_recorded,
};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub struct XarArchiveProvider;

/// `xar` の失敗を `ArchiveError` へ落とす（`failure_or_io` の `classify`）。
fn archive_error(e: xar::Error) -> AppError {
    AppError::ArchiveError(e.to_string().into())
}

/// 書庫を開く。読み口は `ArchiveSource`、失敗の記録（`SourceFailure`）も呼び出し元へ返す。
fn open_archive<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<(xar::Archive<ArchiveSource<'a>>, SourceFailure), AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_archive_with(source)
}

/// 読み口を受け取る側。テストは失敗を差し込んだ読み口（`testing::Script`）をここへ渡す。
fn open_archive_with<'a, O: SourceOpener>(
    source: ArchiveSource<'a, O>,
) -> Result<(xar::Archive<ArchiveSource<'a, O>>, SourceFailure), AppError> {
    let failure = source.failure();
    let archive = xar::Archive::new(source).map_err(|e| failure_or_io(&failure, e, archive_error))?;
    Ok((archive, failure))
}

impl ArchiveProvider for XarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["xar"]
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (archive, failure) = open_archive(archive_path, cancel)?;
        // TODO: archive を走査して ArchiveEntry を組み立てる。エントリごとの読み取りの失敗も
        //       `failure_or_io(&failure, e, archive_error)` を通す（開けた後も記録は要る）。
        todo!()
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        // TODO: internal_path 直下のエントリのみ返す
        todo!()
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // TODO: エントリの存在確認。ルートは開かずに Ok(true)、読めなかったら Err（Ok(false) に畳まない）
        todo!()
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        // TODO: エントリ内容の読み取り（ビューアー表示・ネストアーカイブ展開に使用）
        todo!()
    }

    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;
        // TODO: archive から entry_path の Read（xar クレートのエントリ型）を取る。
        //       取れるなら `read_prefix(reader, limit)` に渡すだけでよく、結果は既に AppError
        //       なので `io_or_recorded` で読み口の記録を先に見る:
        //       io_or_recorded(&failure, read_prefix(reader, limit))
        todo!()
    }
}
```

**書庫は `ArchiveSource::open` で開き、失敗は `SourceFailure` を先に見て分類する。** 上の例の
`open_archive` / `open_archive_with` / `archive_error` がその型で、`std::fs::File` を直接クレートへ
渡してはいけない理由と、開けた後のエントリ読み取り・「壊れた 1 件を飛ばす」箇所での扱いは前述の
[書庫ファイルの読み口](#書庫ファイルの読み口archivesource) にある。

**`cancel` は読み口へそのまま渡す（#2090）**。`ArchiveSource::open(archive_path, cancel)` に
渡すと、NAS の一過性エラーからの再開待ちを止められる。`Some` で来るのは一覧
（`ArchiveFileSystem::list_directory`）と、`FileSystem::open_read_bounded` 経由の `read_entry_bounded`
のうちトークンを持つ呼び出し元——内容検索（`SearchFileSystem::walk`）と重複検索の先頭ハッシュ
（`DuplicateScanJob::hash_file`）——と、サムネイルの一括読み（`FileSystem::read_many_bounded` →
`ArchiveProvider::read_entries_bounded`、#2636）である（#2108）。`exists` / `get_item` / `read_entry`（無制限の
`open_read`）は `FileSystem` 側にトークンの口が無く、プレビュー・ネスト進入（UI スレッド）・
リンク解決は口があっても出所にトークンが無いため `None` で来る。
位置指定で読める形式（zip の中央ディレクトリ、7z / cab のヘッダー、iso のディレクトリレコード、
単体圧縮のヘッダー・フッター）では、provider 側でトークンを見て自前で中断する必要はない。

**ストリームを末尾まで読み切る逐次形式だけは、エントリ境界で自分でも見る（#2109）**。tar 系は
次のエントリへ進むために前のエントリの本文を読み飛ばす（＝外側の復号器を通す）ので、一覧だけでも
全量を復号する。読み口のトークンは一過性エラーからの再開待ちにしか効かず、読み口が失敗しない限り
キャンセルは届かないため、`TarArchiveProvider` の走査ループ（`*_in`）は各エントリの先頭で
`transfer_utils::check_cancellation(cancel)?` を呼んで `AppError::OperationCancelled` で抜ける
（`exists` も同じく `Err(OperationCancelled)`、#2127）。lzh も同じ逐次形式（`next_file` が前の本文を
読み飛ばす）なので、`LzhArchiveProvider` の `entries_in` / `exists_in` / `read_entry_in` が同じ形で見る（#2149 / #2160）。粒度はエントリ 1 件で、巨大な 1 件の
本文を読み飛ばしている途中では止まらない。合流点 `ArchiveFileSystem::list_directory` は provider の `Err` をトークン
確認のうえ `OperationCancelled` に畳むので、provider が直接この型を返しても同じに乗る。

**`read_entry_bounded` は必ず実装する（#1091 / #1094）**。プレビュー・リンクファイル解決・
内容検索は「先頭 N バイトだけ」を、ネストしたアーカイブへの進入は「上限までの全量」を
この入口から取る。一方 `read_entry` は上限を持たず、高圧縮率のエントリで大量の
メモリを消費させられる。ヘッダーの申告サイズによる事前ガードは成立しない（zip は申告を見ずに
読み切り、単体圧縮の列挙サイズは `0` や 2^32 の剰余）ため、**展開量そのもの**を抑える必要がある。
トレイトの既定実装はエラーを返すだけで `read_entry` へはフォールバックしない（bounded 化を
忘れた provider が黙って防御を無効化しないため）ので、実装しないとそれらの機能がこの形式で
使えなくなる。

実装の型は 3 つ:

| 形式 | 実装 |
| --- | --- |
| エントリの `Read` が取れる（zip / gz 系 / tar / lzh / cab / 単体圧縮） | `read_prefix(reader, limit)` に渡す |
| エントリの先頭 `limit` バイトだけを自前で読める（iso） | ISO 9660 は `read_entry_prefix` が extent を辿って `min(申告サイズ, limit)` ぶんだけ確保して読み、UDF（`iso_provider/udf.rs`、#1856）も `limit` までを返す。`ArchiveEntryTooLarge` は返さない |
| エントリを逐次コールバックで受け取る（7z の `BlockDecoder::for_each_entries`） | 対象の `Read` から `take(limit)` して打ち切る。ソリッドなら先行エントリは `io::sink()` へ捨てて位置を合わせる。要るブロックだけを復号する（[SevenZArchiveProvider](#sevenzarchiveprovider)） |
| 一括でしか読めない（rar） | 申告サイズで事前に判定する。**ただしその申告がライブラリ側で強制されることを確認すること**（libunrar は出力を申告値でクランプする）。先頭だけを返せないなら `AppError::ArchiveEntryTooLarge` を返す（#1094。汎用の `ArchiveError` に混ぜると呼び出し側が「上限超過」を破損等と区別できず、用途ごとの文言へ変換できない） |

**複数エントリの一括読み `read_entries_bounded`（#2636）。** 既定実装は `read_entry_bounded` の繰り返しで、
非ソリッド形式はこれで足りる。**ソリッド形式は上書きして書庫を 1 パスで読むこと**——1 件ずつ先頭から
復号し直すと N 件で O(N²) になる（#1445 の実測で可視 34 件に 93 秒）。各添字にちょうど 1 回届けるのが
契約。書庫全体の失敗（開けない・読み口の失敗・取り消し）は未着の全添字へ同じ分類で届けるが、
1 ブロックの破損はそのブロックの要求にだけ届けて次のブロックへ進む（非ソリッドは 1 エントリ 1 ブロック
なので、壊れた 1 件で他の件を落とさない）。上書きしているのは 7z と rar（#2640）。未着の添字へ失敗を
配る補助 `fail_undelivered` は `domain::archive_provider` にあり、両者が共有する。

**`list_directory` の実装パターン（他プロバイダーと共通）:**

1. `list_entries` で全エントリを取得する。
2. `internal_path` に一致する直下エントリのみに絞り込む。
3. `HashSet` で重複排除（暗黙的ディレクトリ）する。
4. ディレクトリ優先・名前順でソートして返す。

`ZipArchiveProvider` や `TarArchiveProvider` の実装を参照のこと。

### 2. モジュールを登録する

`src/infrastructure.rs` に追加する:

```rust
pub mod xar_provider;
```

### 3. プロバイダーを登録する

プロバイダーのリストは `src/infrastructure/archive_wiring.rs` の `archive_wiring()` が組む
（#1972。本番とテストが同じ関数を通る）。`src/main.rs` はそれを呼ぶだけで、戻りの一覧は
`SharedServices::new` へ渡り、`build_scheme_providers` 経由で `ArchiveSchemeProvider` に届く。
`archive_wiring()` の `vec!` に追加する:

```rust
// src/infrastructure/archive_wiring.rs（archive_wiring() の中）
use crate::infrastructure::xar_provider::XarArchiveProvider;

let providers: Vec<Arc<dyn ArchiveProvider>> = vec![
    Arc::new(ZipArchiveProvider::new(encoding.clone()).with_password(password.clone())),
    Arc::new(SevenZArchiveProvider::new(password.clone())),
    Arc::new(TarArchiveProvider),
    Arc::new(RarArchiveProvider::new(password.clone())),
    Arc::new(GzArchiveProvider),
    Arc::new(XzArchiveProvider),
    Arc::new(ZstArchiveProvider),
    Arc::new(Lz4ArchiveProvider),
    Arc::new(CabArchiveProvider),
    Arc::new(IsoArchiveProvider),
    Arc::new(LzhArchiveProvider::new(encoding)),
    Arc::new(XarArchiveProvider), // 追加
];
```

プロバイダーは `supports()` が真を返した**先頭のもの**が選ばれる。`TarArchiveProvider` のように
複合拡張子を扱うプロバイダーと、`GzArchiveProvider` のように単体拡張子を扱うプロバイダーが
競合する場合は、`supports()` の側で除外条件を書いて排他にする（現行の順序に依存しない）。

### 4. ファイルタイプ判定に拡張子を追加する（必須）

**この手順を省略すると、Enter キーを押してもアーカイブとして認識されず、OS の関連付けダイアログが開く。**

`src/domain/archive_provider.rs` の `is_archive_extension()` 関数に拡張子を追加する（物理ファイルシステムとアーカイブ内エントリの双方がこの関数を共有して `FileType::Archive` 判定を行う）:

```rust
pub fn is_archive_extension(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        // ... 既存の拡張子 ...
        || lower.ends_with(".xar")  // 追加
}
```

この関数は「アーカイブ拡張子か否か」の `bool` を返すだけで、**どの拡張子でマッチしたかは区別しない**。
`||` の連鎖なので**記述順は判定結果に影響しない**（実際、既存の実装では `.tar` が `.tar.gz` より前にある）。

複合拡張子（`.tar.xar` など）は、後半が単体としても列挙されていれば（この例なら `.xar`）
追加不要で、単体非対応の場合のみ明示的に列挙する。どのプロバイダーが担当するかの排他は
この関数ではなく、各プロバイダーの `supports()` オーバーライドで決まる
（`TarArchiveProvider` が複合拡張子を拾い、`GzArchiveProvider` 等が `.tar.*` を除外する）。

### 5. Cargo.toml に依存クレートを追加する

```toml
[dependencies]
xar = "x.y.z"  # 実際の xar クレート名・バージョンに合わせる
```

### 6. テストを書く

#### ユニットテスト（プロバイダーファイル内）

`src/infrastructure/xar_provider.rs` の `#[cfg(test)]` ブロックに追加する:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    #[test]
    fn test_xar_provider_integration() {
        // テストフィクスチャを使う
        let provider = XarArchiveProvider;
        let entries = provider.list_entries(&fixture_path("test.xar"), None).unwrap();
        assert!(!entries.is_empty());
    }
}
```

フィクスチャは相対パスではなく `env!("CARGO_MANIFEST_DIR")` 起点で組み立てること
（カレントディレクトリに依存しない）。`RarArchiveProvider` のテストを参照。

**読み口を差し替えたテストを 2 本置く**（「再開し切れなければ `Io` で返る」「一過性の 1 回なら
再開して読める」）。書庫のバイト列を `archive_source::testing::Script` に渡し、
`schedule_read_failure` で失敗を予定してから `ArchiveSource::with_opener(script, Duration::ZERO, None)`
で読み口にして `open_archive_with` へ渡す。手本と落ちる条件は前述の
[書庫ファイルの読み口](#書庫ファイルの読み口archivesource) の表。

#### テストフィクスチャの用意

依存クレートで書き出せる形式（ZIP / 7z / tar 系 / gz / xz / zst / lz4）は、テスト内で
`tempfile::tempdir()` にアーカイブを生成する方式を採る。リポジトリにバイナリを置かずに済み、
期待値もテストから読める。新しい形式もこちらを優先すること。

生成できない（または生成が煩雑な）形式だけ、実ファイルを `tests/fixtures/` に置く。
現在フィクスチャを持つのは以下の 3 形式（`.iso` は UDF 用の 2 本を含む）:

```
tests/fixtures/test.rar            # 基本的なファイル・ディレクトリ構成（RAR4）
tests/fixtures/implicit_dirs.rar   # 暗黙的ディレクトリを含む構成（RAR4）
tests/fixtures/rar5_single.rar     # RAR5・1 エントリ（unrar クレート同梱 data/solid.rar の複製、#2150）
tests/fixtures/rar5_encrypted_headers.rar  # RAR5・ヘッダー暗号化・鍵 password（同 data/comment-hpw-password.rar の複製、#2151）
tests/fixtures/rar4_encrypted_files.rar    # RAR4・中身のみ暗号化・鍵 unrar（同 data/crypted.rar の複製、#2151）
tests/fixtures/rar5_solid_multi.rar  # RAR5・ソリッド・4 エントリ（libarchive の test_read_format_rar5_multiple_files_solid.rar.uu を uudecode、BSD-2-Clause、#2640）
tests/fixtures/rar4_solid.rar        # RAR4・ソリッド・2 エントリ（rarfile の test/files/rar3-solid.rar、ISC、#2640）
tests/fixtures/test.lzh
tests/fixtures/test.iso
tests/fixtures/udf_only.iso        # UDF のみ（#1856）
tests/fixtures/udf_iso9660.iso     # UDF と ISO 9660 の両方（#1856）
```

既存の生成ヘルパーは `src/infrastructure/sevenz_provider.rs` の `make_test_7z` と
`tests/archive_filesystem_test.rs` の `make_test_zip` / `make_inner_tar_gz` を参照のこと。
`.iso` は上の一覧に実ファイルがあるが、Joliet の検証だけは
`src/infrastructure/iso_provider.rs` の `build_iso` が `hadris-iso` の書き出しでその場から
作る——**2 つの ISO の違いがエスケープシーケンス欄の埋め方 1 バイト列だけ**という対照は、
実ファイルを 2 つ置くより生成して 1 か所を書き換えるほうが読める。

#### 統合テスト（任意）

`tests/archive_filesystem_test.rs` に `ArchiveFileSystem` との組み合わせテストを追加できる。

### 7. 動作確認

```bash
cargo check
cargo test xar       # 新しいテストのみ実行
cargo clippy --all-targets -- -D warnings
```

---

## パス正規化のルール

各プロバイダーで共通して守るべきパス規則:

| 規則 | 詳細 |
|------|------|
| 区切り文字 | アーカイブ内パスは常に `/` を使用する（`\` を `/` に変換する） |
| 末尾スラッシュ | `list_directory` に渡すパスから末尾 `/` を除去してから比較する |
| ルート | 空文字列または `"."` がルートを表す |
| 暗黙的ディレクトリ | ファイルパスから親ディレクトリを推定し、`is_dir: true` のエントリとして返す |
| 重複排除 | `HashSet<String>` で同じ名前のエントリが重複しないようにする |

## 更新日時のルール

`ArchiveEntry::last_modified` は `SystemTime`（UTC 基準の一時点）である。格納形式が持つ日時の
基準に応じて変換方法を選ぶ:

| 元データ | 例 | 変換 |
|------|------|------|
| **MS-DOS 形式**（タイムゾーン情報を持たない現地時刻） | ZIP / RAR / CAB / LZH(level 0/1) | `infrastructure::dos_time` のヘルパーを使い、**現地時刻として**解釈する |
| UTC 基準 | 7z(Windows FILETIME) / tar・gz(Unix エポック秒) / LZH(level 2/3) | そのまま `SystemTime` へ |
| オフセット付き | ISO 9660（GMT オフセットフィールド） | オフセットを適用してから `SystemTime` へ |
| 日時を持たない | xz / zst / lz4 / bz2 | `std::fs::metadata` から取得 |

MS-DOS 形式を UTC とみなすと、表示側 (`item_model`) が `DateTime<Local>` へ再変換する分だけ
タイムゾーンオフセットぶん進んで見える（#1154）。DST の折り返し規約も `dos_time` に集約して
あるので、新しいプロバイダーで同じ変換を書き起こさないこと。

回帰テストは CI が単一タイムゾーンでしか回らないことを踏まえ、「UTC で何時か」ではなく
**「入力の壁時計 == `DateTime<Local>` に戻した壁時計」**で検証する。

## テスト戦略

- **ユニットテスト**: 各プロバイダーファイル内の `#[cfg(test)]` ブロック。`tempfile::tempdir()` に生成したアーカイブ、または `tests/fixtures/` の実ファイルを使用する（上記「テストフィクスチャの用意」を参照）。
- **統合テスト**: `tests/archive_filesystem_test.rs`。`ArchiveFileSystem` + プロバイダーの組み合わせ、ネストアーカイブを検証する。
- **モック**: `src/tests/mocks/archive_mock.rs` の `MockArchiveProvider` / `MockFactory` はドメイン・アプリケーション層のテスト（`filesystem_router.rs` のスキーム解決テストなど）で使用する。

CI は `windows-latest` のみで動作するため、Win32 API に依存しない純粋なアーカイブ操作のテストはすべてのプラットフォームで実行可能である。
