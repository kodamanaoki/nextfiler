#![warn(clippy::undocumented_unsafe_blocks)]

use crate::domain::{
    error::AppError,
    file_system::{
        DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, RestoreOutcome,
        SearchableFileSystem, ShellActionFileSystem,
    },
    virtual_path::{NETWORK_SHELL_PARSING_NAME, SearchQuery, is_recycle_bin_root_parsing_name},
};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_DateCreated, PKEY_DateModified, PKEY_FileAttributes, PKEY_Size,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToFileTime;
use windows::Win32::System::SystemServices::{
    SFGAO_COMPRESSED, SFGAO_ENCRYPTED, SFGAO_FILESYSTEM, SFGAO_FLAGS, SFGAO_FOLDER, SFGAO_HIDDEN,
    SFGAO_SYSTEM,
};
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_FASTPROPERTIESONLY, IPropertyStore};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFObject, IEnumShellItems, IShellFolder, IShellFolder2, IShellItem,
    IShellItem2, SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORUI,
};
use windows::core::{Interface, PCWSTR};

/// `IShellItem::GetAttributes` へ渡すマスク。**この FS が実際に消費するビットだけ**を要求する。
///
/// 全ビット（`0xFFFFFFFF`）を要求してはならない。`SFGAO_VALIDATE` のようにシェルのキャッシュを
/// 無効化する問い合わせビットや、`SFGAO_HASSUBFOLDER` のように解決が高価なビットが混ざるうえ、
/// `GetAttributes` は**マスクに含めたビットしか返さない**ため、マスクを広げること自体が
/// 「使わないビットが `attributes` に紛れ込む」経路になる（#1564）。
const SFGAO_QUERY_MASK: u32 = SFGAO_ATTRIBUTE_MASK | SFGAO_CLASSIFY_ONLY_MASK;

/// [`sfgao_to_file_attributes`] が `FILE_ATTRIBUTE_*` へ写すビット。等式は
/// `the_attribute_mask_covers_exactly_the_bits_the_conversion_consumes` で縛る。
const SFGAO_ATTRIBUTE_MASK: u32 =
    SFGAO_FOLDER.0 | SFGAO_HIDDEN.0 | SFGAO_SYSTEM.0 | SFGAO_ENCRYPTED.0 | SFGAO_COMPRESSED.0;

/// **判定にだけ使い、[`FileItem::attributes`](crate::domain::file_system::FileItem::attributes)
/// へは決して写さないビット**（#1580）。
///
/// `SFGAO_FILESYSTEM` は「実体がファイルシステム上にある」という名前空間側の事実で、
/// 対応する `FILE_ATTRIBUTE_*` は存在しない。[`page_like_namespace_folder`] の足切りに使う。
const SFGAO_CLASSIFY_ONLY_MASK: u32 = SFGAO_FILESYSTEM.0;

/// シェルの `SFGAO_*` を [`FileItem::attributes`](crate::domain::file_system::FileItem::attributes)
/// の契約である `FILE_ATTRIBUTE_*` へ写す（#1564）。
///
/// **両者はビット値が衝突している**。`SFGAO_CANMOVE == 0x2` は `FILE_ATTRIBUTE_HIDDEN == 0x2` と
/// 同じ値で、ごみ箱の項目は全件が「移動可能」＝ `0x2` が立つ。SFGAO を生のまま `attributes` へ
/// 入れると `FileItem::is_hidden()` が全件 true になり、隠しファイル非表示（#835）のフィルターで
/// 一覧が丸ごと消える。これがごみ箱が常に 0 項目だった原因。
///
/// **同名・同義に見えても、意味が違うものは写さない。** 写さないと決めたもの:
///
/// - `SFGAO_LINK`（`.lnk` ショートカット）は `FILE_ATTRIBUTE_REPARSE_POINT` ではない。写すと
///   再帰走査の reparse ガード（#1402）が誤爆する。
/// - `SFGAO_READONLY` は `FILE_ATTRIBUTE_READONLY` ではない。シェルの契約では、フォルダーに
///   対する `SFGAO_READONLY` は「その中に新規項目を作れない」という名前空間上の能力であり、
///   Microsoft のドキュメントも両者を混同しないよう明記している。写すと実体が読み取り専用で
///   ない項目まで属性欄（`PreviewController::attributes_text`）に「読み取り専用」と出る。
///   実ファイル属性は [`ShellItemProperties::real_attributes`]（`PKEY_FileAttributes`）から取り、
///   [`merge_attributes`] で合流させる（#1571）。
fn sfgao_to_file_attributes(sfgao: u32) -> u32 {
    const PAIRS: [(
        SFGAO_FLAGS,
        windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
    ); 5] = [
        (SFGAO_FOLDER, FILE_ATTRIBUTE_DIRECTORY),
        (SFGAO_HIDDEN, FILE_ATTRIBUTE_HIDDEN),
        (SFGAO_SYSTEM, FILE_ATTRIBUTE_SYSTEM),
        (SFGAO_ENCRYPTED, FILE_ATTRIBUTE_ENCRYPTED),
        (SFGAO_COMPRESSED, FILE_ATTRIBUTE_COMPRESSED),
    ];

    PAIRS.iter().fold(0, |attrs, (src, dest)| {
        if sfgao & src.0 != 0 {
            attrs | dest.0
        } else {
            attrs
        }
    })
}

/// `GetFileAttributesW` の失敗値。`PKEY_FileAttributes` にもこの値がそのまま出てくる（実測:
/// メディアの入っていない DVD ドライブと、到達できない NAS ドライブ）。全ビットが立っているので
/// [`FileItem::attributes`](crate::domain::file_system::FileItem::attributes) へ入れると隠し扱い・
/// reparse 扱い・ディレクトリ扱いが同時に成立する——#1564 と同じ形の事故になる。
const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;

/// **実属性ではなく名前空間側（SFGAO）の答えを正とする属性ビット**（#1571）。
///
/// `PKEY_FileAttributes` が返すのは実体の属性そのもので、シェルが一覧でその項目をどう扱うかとは
/// 別物。ボリュームのルートが決定的な反例で、`C:` の実属性は **`0x16`（HIDDEN|SYSTEM|DIRECTORY）**
/// （実測）。これを写すと隠しファイル非表示（#835）のときに PC からドライブが丸ごと消える。
/// Explorer も PC のドライブを隠さない。
///
/// `DIRECTORY` を含めるのも同じ理由で、実体を持たない名前空間の項目でもシェルが「フォルダー」と
/// 言うならそう載せる。**ここは「NextFiler が中へ入れるか」ではない**——それを決めるのは
/// [`classify_shell_item`] で、`SFGAO_FOLDER` が立っていても一覧にならない項目はある（#1580）。
/// 両者が食い違っても実害が無いのは、`attributes` の `DIRECTORY` を読む消費者が 1 つも無いから
/// （読まれるのは `HIDDEN` / `REPARSE_POINT` と属性ダイアログ・属性欄の表示だけ）。
///
/// ここへ入れたビットは PKEY から取らないので、**SFGAO 側が必ず供給できなければならない**。
/// その等式は `namespace_owned_bits_are_all_supplied_by_sfgao` で縛る。
const NAMESPACE_OWNED_ATTRIBUTES: u32 =
    FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;

/// シェル項目から読み出した値プロパティ（#1571）。取得できなければ既定値のまま
/// （サイズ 0 / 日時なし / 実属性なし）で、これは #1564 時点の挙動と同じ。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ShellItemProperties {
    size: u64,
    last_modified: Option<SystemTime>,
    /// 作成日時（#1500）。`PKEY_DateCreated` から取る。
    ///
    /// **`GetValue` が 1 回増えるが実測では計測できる差にならない**。547 件のフォルダーを
    /// `list_directory` した best-of-5 が 4 プロパティで 19.34ms / 3 プロパティ（この値を
    /// 読まない版）で 19.30ms、同じ 4 プロパティ版の実行間ばらつきが 19.3〜21.4ms
    /// （2026-08-17 実測）。開くのは変わらず 1 回で、支配項はストアを開くほうにある。
    created: Option<SystemTime>,
    /// `PKEY_FileAttributes` の生値（[`INVALID_FILE_ATTRIBUTES`] を含む）。**ここで濾さない**——
    /// 何を `attributes` へ載せるかの判断は [`merge_attributes`] 1 か所に集める。手前で濾すと、
    /// 判断が COM を触る関数の中に隠れて純粋関数のテストから届かなくなる。
    real_attributes: Option<u32>,
}

/// SFGAO 由来の属性と実属性を合流させる（#1571）。**`FileItem::attributes` に何が載るかを
/// 決めるのはこの関数だけ**。
///
/// 実属性側から取るのは [`NAMESPACE_OWNED_ATTRIBUTES`] 以外のビット——`READONLY`・`ARCHIVE`・
/// `REPARSE_POINT` など、シェルの `SFGAO_*` では表せないものがここで初めて入る。
/// [`INVALID_FILE_ATTRIBUTES`] は値が無かったものとして扱う。
fn merge_attributes(sfgao: u32, real_attributes: Option<u32>) -> u32 {
    let from_namespace = sfgao_to_file_attributes(sfgao);
    match real_attributes {
        Some(real) if real != INVALID_FILE_ATTRIBUTES => {
            from_namespace | (real & !NAMESPACE_OWNED_ATTRIBUTES)
        }
        _ => from_namespace,
    }
}

/// 実属性に REPARSE_POINT が立つ項目の reparse tag（#2407）。それ以外は 0。
///
/// シェルのプロパティストアに tag は無い。`tag == 0` は再帰走査の判定
/// （[`FileItem::is_opaque_reparse_point`] / [`FileItem::is_link_reparse_point`]）で
/// 保守側＝飛ばす側に倒れるので、載せないと重複除去ファイル（`0x80000013`）が
/// **フォルダーサイズ**（ファイルは `is_link_reparse_point` で飛ばす）の合計から落ちる。ShellFS が
/// 実フォルダーを列挙するのは、Physical へ書き換わらない `shell:Desktop`（名前空間ルート）・
/// ごみ箱・ごみ箱基点の検索の上で選んだフォルダーを、ジョブがタブの FS のまま降りるとき。
/// 同じ経路の重複検索・コピーも tag で候補へ入るようになるが、ShellFS は `open_read` を
/// 持たないので中身を読む段で失敗する（#2408）。
///
/// 照会はローカルの単項目取得（`FindFirstFileW` 1 回）。**UI スレッドから呼ばれる
/// `get_item` でも走る**ので、[`needs_reparse_tag_lookup`] が真の行（REPARSE 付き・実パス）に
/// 限る。照会に失敗したら 0（保守側）。
fn reparse_tag_of(path: &Path, attributes: u32) -> u32 {
    if !needs_reparse_tag_lookup(path, attributes) {
        return 0;
    }
    crate::infrastructure::local_filesystem::query::get_item(path)
        .map(|item| item.reparse_tag)
        .unwrap_or(0)
}

/// [`reparse_tag_of`] が照会する価値のある行か（#2407）。**I/O を触らない**。
///
/// 実属性に REPARSE_POINT が無い行（一覧のほとんど。ごみ箱は数千行になる）と、解析名が
/// 絶対パスでない名前空間項目（`::{…}`）は照会しない。この足切りを外しても照会結果は
/// 0 のままで値の上では区別できないため、`only_reparse_rows_with_a_real_path_are_looked_up`
/// で直接縛る。
fn needs_reparse_tag_lookup(path: &Path, attributes: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && path.is_absolute()
}

/// [`page_like_namespace_folder`] を測る価値があるかの足切り（#1580）。**COM を触らない**。
///
/// `SFGAO_FILESYSTEM` が立つ項目——実フォルダー・ドライブ・ごみ箱の中身——はここで落ちるので、
/// 一覧の大多数は追加の COM 呼び出しをまったく踏まない。
fn needs_page_like_probe(sfgao: u32) -> bool {
    sfgao & SFGAO_FOLDER.0 != 0 && sfgao & SFGAO_FILESYSTEM.0 == 0
}

/// Shell の解析名（`::{…}` / `shell:…`）が**ファイルシステム上の実体**を指すか（#2298）。
///
/// PC・コントロールパネル・ネットワーク・ライブラリは `SFGAO_FILESYSTEM` を持たず偽、
/// `shell:Downloads` / `shell:SendTo` のように実フォルダーへ解決するものは真。
/// **解決できない解析名は偽**（呼び出し側はこれを「実フォルダーでない」として断る）。
///
/// UI スレッドから同期で呼ばれる（メニューの出し分け・コマンドの入口）。実測（2026-09-27）で
/// 解決は 0.1〜26ms。COM 未初期化のスレッド（テスト）からも呼べるよう自前で [`ComScope`] を持つ
/// （UI スレッドでは `S_FALSE` で参照カウントが 1 増減するだけ）。
///
/// [`ComScope`]: crate::infrastructure::com_scope::ComScope
pub fn shell_location_is_filesystem(parsing_name: &str) -> bool {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    // SAFETY: COM は直上の `ComScope` で初期化済み（既に別モードで初期化済みのスレッドでも
    //         そのまま使える）。
    let Some(item) = (unsafe { parse_shell_item(parsing_name) }) else {
        return false;
    };
    // SAFETY: item は解析に成功した有効な IShellItem COM オブジェクト。
    unsafe {
        item.GetAttributes(SFGAO_FILESYSTEM)
            .is_ok_and(|attrs| attrs.0 & SFGAO_FILESYSTEM.0 != 0)
    }
}

/// `parsing_name` を解析して `IShellItem` を得る（[`shell_location_is_filesystem`] と
/// [`shell_location_filesystem_path`] の共通ヘルパー）。解決できなければ `None`。
///
/// # Safety
/// 呼び出し元が COM を初期化済みであること（`ComScope`）。
unsafe fn parse_shell_item(parsing_name: &str) -> Option<IShellItem> {
    let wide: Vec<u16> = parsing_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` は null 終端 UTF-16 文字列で、呼び出しの間生きている。呼び出し元の契約により
    //         COM は初期化済み。
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok() }
}

/// Shell の解析名（`::{…}` / `shell:…`）が指す場所が**ファイルシステム上の実フォルダーに
/// 対応する**なら、その絶対パスを返す（#2299）。
///
/// `SFGAO_FILESYSTEM` を持たない場所（PC・コントロールパネル等）は `None`。持っていても
/// **`IShellItem::GetParent` が失敗する場所（名前空間のルート）は `None`**——`shell:Desktop` は
/// 実パス `C:\Users\<u>\Desktop` を返すが、親を持たず一覧には PC・ごみ箱等が並ぶ（2026-09-28 実測、
/// 113 件 vs 実フォルダー 74 件）ため正規化してはならない。`shell:ThisPCDesktopFolder`
/// （親=デスクトップ）は親を持つのでここを通る。
///
/// 除外するのはルートだけで、「一覧が実フォルダーと一致するか」は見ない。`shell:Fonts`
/// （Shell ではファミリー単位 153 件・実フォルダーはファイル 402 件）や `shell:History` も、
/// PC 配下の CLSID 連結形（`::{20D04FE0-…}\::{374DE290-…}` ＝ダウンロード）も実パスを返す
/// （2026-09-28 実測）。ライブラリの項目（`…\Documents.library-ms`）は FILESYSTEM ビットが
/// 無いので `None`。
///
/// COM 未初期化のスレッドからも呼べるよう自前で [`ComScope`] を持つ。
///
/// [`ComScope`]: crate::infrastructure::com_scope::ComScope
pub fn shell_location_filesystem_path(parsing_name: &str) -> Option<PathBuf> {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    // SAFETY: COM は直上の `ComScope` で初期化済み。
    let item = unsafe { parse_shell_item(parsing_name) }?;
    // SAFETY: item は解析に成功した有効な IShellItem COM オブジェクト。
    let attrs = unsafe { item.GetAttributes(SFGAO_FILESYSTEM) }.ok()?;
    if attrs.0 & SFGAO_FILESYSTEM.0 == 0 {
        return None;
    }
    // SAFETY: item は有効な IShellItem。戻り値は使わず、成否だけを見る（親の有無の判定）。
    unsafe { item.GetParent() }.ok()?;
    // SAFETY: item は有効な IShellItem。GetDisplayName が返す PWSTR は CoTaskMemAlloc
    //         確保済みで、[`pwstr_to_os_string`] が解放する。
    let display = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    // SAFETY: 上記 GetDisplayName の契約どおりの PWSTR。
    let path = PathBuf::from(unsafe { pwstr_to_os_string(display) });
    if path.is_absolute() { Some(path) } else { None }
}

/// `shell:` 形式の別名が名前空間の場所（ごみ箱・PC 等）を指すなら、シェル自身の解析名
/// （`::{CLSID}` 形）を返す（#2416）。
///
/// `shell:RecycleBinFolder` はごみ箱の一覧を開くが、文字列のままでは
/// [`is_recycle_bin_root_parsing_name`] のような**解析名で照合する判定**が偽になり、復元・
/// ごみ箱内の削除・ごみ箱基点の検索が効かなかった。遷移の合流点で正規形へ揃えれば、判定を
/// 別名ごとに増やさずに済み、パスを鍵にする他の消費者（ビュー設定・ツリー選択）とも同一性が揃う。
///
/// 返すのは次の全てを満たすときだけ（それ以外は `None`＝そのまま開く）:
///
/// - 入力が `shell:` で始まる。`::{…}` で来る経路（ツリー・メニュー・ジャンプリスト）は既に
///   正規形なので COM を引かない。
/// - `SIGDN_DESKTOPABSOLUTEPARSING` が `::{` で始まる。`shell:Desktop` は実パス
///   （`C:\Users\<u>\Desktop`）を返すので対象外で、名前空間のルートとして ShellFS のまま開く
///   （[`shell_location_filesystem_path`] がルートを除外するのと同じ理由）。
/// - 入力と異なる。
///
/// 実測（2026-10-03）: `shell:RecycleBinFolder` / `shell:recyclebinfolder` /
/// `shell:::{645FF040-…}` → `::{645FF040-5081-101B-9F08-00AA002F954E}`、
/// `shell:MyComputerFolder` → `::{20D04FE0-…}`、`shell:Libraries` → `::{031E4825-…}`、
/// `shell:ControlPanelFolder` → `::{26EE0668-…}\0`。
///
/// COM 未初期化のスレッドからも呼べるよう自前で [`ComScope`] を持つ。
///
/// [`ComScope`]: crate::infrastructure::com_scope::ComScope
pub fn shell_location_namespace_parsing_name(parsing_name: &str) -> Option<String> {
    if !parsing_name.starts_with("shell:") {
        return None;
    }
    let _com = crate::infrastructure::com_scope::ComScope::new();
    // SAFETY: COM は直上の `ComScope` で初期化済み。
    let item = unsafe { parse_shell_item(parsing_name) }?;
    // SAFETY: item は有効な IShellItem。GetDisplayName が返す PWSTR は CoTaskMemAlloc
    //         確保済みで、[`pwstr_to_os_string`] が解放する。
    let display = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }.ok()?;
    // SAFETY: 上記 GetDisplayName の契約どおりの PWSTR。
    let canonical = unsafe { pwstr_to_os_string(display) }.into_string().ok()?;
    (canonical.starts_with("::{") && canonical != parsing_name).then_some(canonical)
}

/// `SFGAO_FOLDER` が立っているのに、**一覧として見せる中身を持たない**名前空間フォルダーか
/// （コントロールパネルのアプレット。#1580）。
///
/// # なぜ属性では決められないのか
///
/// 実測（開発機・2026-08-15。`SFGAO_VALIDATE` 以外の全 32 ビットを問い合わせた値）:
///
/// | 項目 | SFGAO | 列挙 |
/// | --- | --- | --- |
/// | 電源オプション | `0xA0000004` | 0 件 |
/// | プログラムと機能 | `0xA0000004` | 167 件 |
///
/// **両者は全ビットが一致する。** `SFGAO_BROWSABLE` / `FILESYSTEM` / `STORAGE` の組でも、
/// 既定 verb の登録（`HKCR\CLSID\{...}\Shell\Open\Command`。実測で全件なし）でも分けられない。
/// Explorer はこれらを実行しておらず、**ナビゲートしてアプレット自身のビューを枠内に描いている**
/// ——つまり真似すべき「Explorer の規則」は存在せず、NextFiler が他所のビューを載せられない以上、
/// 既定 verb で開くほうが利用者の意図に近い、というのがここでの判断。
///
/// # 何で決めているか
///
/// **「詳細列が名前 1 本だけ」かつ「列挙が 0 件」**。実測:
///
/// | 項目 | 列数 | 列挙 |
/// | --- | ---: | ---: |
/// | 電源オプション / 自動再生 / 既定のプログラム / 資格情報マネージャー | 1 | 0 |
/// | コントロール パネル（ルート） | 1 | 9 |
/// | プログラムと機能 / デバイスとプリンター / Windows ツール / PC | 18 / 6 / 3 / 9 | >0 |
/// | ごみ箱 / ライブラリ / 実フォルダー（空・非空とも） | 64 以上 | 0 も >0 も |
///
/// 列数だけではコントロール パネルのルート（1 列だが 9 件）を巻き込み、列挙件数だけでは
/// **空の実フォルダーと空のごみ箱**を巻き込む。両方を課して初めて分かれる。
///
/// 列見出しは `GetDetailsOf` に `pidl = NULL` を渡して得るフォルダー実装の静的な情報で、
/// 中に何が入っているかに依存しない（空の実フォルダーでも 64 列）。だから**空のごみ箱を
/// 誤爆しない**——ごみ箱は空でも列を持ち、2 列目の問い合わせで先に落ちる。
///
/// # なぜ列を先に見るのか（性能ではなく要件）
///
/// 列挙は名前空間によっては**非常に遅い**。実測（開発機・2026-08-15）:
///
/// | 項目 | 列の問い合わせ | 列挙 |
/// | --- | ---: | ---: |
/// | ネットワーク（`::{F02C1A0D-…}`） | 3.0ms | **2.24 秒**（結果は 0 件） |
/// | ギャラリー | 19.5ms | 108.7ms |
/// | ごみ箱 | 0.03ms | 3.7ms |
///
/// [`FileSystem::get_item`] は UI スレッドからも呼ばれる（#1571 / #881 系）。ネットワークは
/// **非ファイルシステムのフォルダーで、しかもこの機では列挙が 0 件**なので、列挙を先に測る実装
/// にすると 2 秒以上 UI が止まったうえに**ページ扱いになって Explorer が開く**——退行が 2 つ同時に
/// 出る。列を先に見て短絡することがそれを両方防いでいるので、この順序は最適化ではなく要件。
/// 順序は `the_listing_is_not_measured_once_columns_settle_it` で縛る。
///
/// # Safety
/// `item` は有効な `IShellItem` で、COM は初期化済みでなければならない。
unsafe fn page_like_namespace_folder(item: &IShellItem) -> bool {
    // SAFETY: 呼び出し側の契約（有効な IShellItem・COM 初期化済み）。
    let has_columns = unsafe { has_details_columns(item) };
    // **順序が要件**（上の「なぜ列を先に見るのか」を参照）。列で決まるなら列挙は測らない。
    has_columns_and_listing_mean_a_page(has_columns, || {
        // SAFETY: 呼び出し側の契約（有効な IShellItem・COM 初期化済み）。
        unsafe { lists_nothing(item) }
    })
}

/// 2 つの観測から答えを合成する（#1580）。**COM を触らないのでここだけは真理値表で縛れる**——
/// 部品それぞれが正しいことを実 COM で測っても、合成を間違えれば意味が無い（門番は効く単位に置く）。
///
/// | 列 | 列挙 | 例 | 答え |
/// | --- | --- | --- | --- |
/// | 無 | 0 件 | 電源オプション | ページ |
/// | 無 | 1 件以上 | コントロール パネル（ルート） | フォルダー |
/// | 有 | 0 件 | 空のごみ箱・空のライブラリ・空の実フォルダー | フォルダー |
/// | 有 | 1 件以上 | プログラムと機能・PC | フォルダー |
fn has_columns_and_listing_mean_a_page(
    has_columns: bool,
    lists_nothing: impl FnOnce() -> bool,
) -> bool {
    !has_columns && lists_nothing()
}

/// 名前でない詳細列を持つか（#1580）。**中に何が入っているかに依存しない**——`GetDetailsOf` に
/// `pidl = NULL` を渡して聞くのは列見出しで、フォルダー実装の静的な情報だから。
///
/// これが「空のごみ箱を誤爆しない」根拠。ごみ箱は空でもここで `true` を返して先に落ちる。
/// 実測（開発機・2026-08-15）の列数: ごみ箱・ライブラリ・実フォルダー 64 以上 /
/// プログラムと機能 18 / PC 9 / コントロール パネル・アプレット 1。
///
/// # Safety
/// `item` は有効な `IShellItem` で、COM は初期化済みでなければならない。
unsafe fn has_details_columns(item: &IShellItem) -> bool {
    // SAFETY: 呼び出し側の契約。
    let Ok(folder) = (unsafe { item.BindToHandler::<_, IShellFolder>(None, &BHID_SFObject) })
    else {
        // 測れない。**判断できないときはナビゲートできる側に倒す**——現行の挙動
        // （`SFGAO_FOLDER` ならディレクトリ）から変えない。
        return true;
    };
    let Ok(folder2) = folder.cast::<IShellFolder2>() else {
        return true;
    };

    let mut details = Default::default();
    // SAFETY: 有効な IShellFolder2。列 1（2 本目）を聞き、あれば一覧として見せるものを持つ。
    unsafe { folder2.GetDetailsOf(std::ptr::null(), 1, &mut details) }.is_ok()
}

/// **`list_directory` と同じ列挙経路**で 1 件も返らないか（#1580）。同じ経路で測るから、
/// ここで「空」と判定した項目はナビゲートさせても必ず空になる。
///
/// # Safety
/// `item` は有効な `IShellItem` で、COM は初期化済みでなければならない。
unsafe fn lists_nothing(item: &IShellItem) -> bool {
    // SAFETY: 呼び出し側の契約。
    let Ok(children) = (unsafe { item.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) })
    else {
        // 列挙ハンドラーへバインドできない（#1572 の `0x80070490` 側）。一覧にはならない。
        return true;
    };
    let mut buf = [None; 1];
    let mut fetched = 0;
    // SAFETY: 有効な IEnumShellItems。1 件取れるかどうかだけ見る（全件は数えない）。
    !(unsafe { children.Next(&mut buf, Some(&mut fetched)) }.is_ok() && fetched == 1)
}

/// シェル項目の `FileType` を決める（#1564 / #1580）。**判定はこの関数 1 か所**——
/// `list_directory` と `get_item` で答えが割れると、一覧から踏んだときと
/// アドレス欄へ直打ちしたときで挙動が変わる。
///
/// # Safety
/// `item` は有効な `IShellItem` で、COM は初期化済みでなければならない。
unsafe fn classify_shell_item(item: &IShellItem, sfgao: u32) -> FileType {
    if sfgao & SFGAO_FOLDER.0 == 0 {
        // フォルダーでないものは実行経路へ（`.lnk`・インターネット オプション等）。
        return FileType::ShellNamespace;
    }
    // SAFETY: 呼び出し側の契約。足切りを通った項目だけ COM を追加で踏む。
    if needs_page_like_probe(sfgao) && unsafe { page_like_namespace_folder(item) } {
        return FileType::ShellNamespace;
    }
    FileType::Directory
}

/// シェル項目の値プロパティ（サイズ・更新日時・実ファイル属性）を 1 回のプロパティストアで読む
/// （#1571）。
///
/// # なぜ [`GPS_FASTPROPERTIESONLY`] でなければならないか
///
/// `GPS_DEFAULT` は値を持たない項目に対して**実体へ問い合わせに行く**。開発機の PC（3 件）で
/// 実測すると、到達できない NAS ドライブ 1 件だけで **513ms** ブロックした（`GPS_FASTPROPERTIESONLY`
/// では同じ 3 件が 0ms）。列挙はワーカースレッドで走るが、[`FileSystem::get_item`] は UI スレッド
/// からも呼ばれるため、遅いハンドラーを踏む経路をここに作ってはならない（#881 系）。
///
/// # なぜプロパティストアを 1 回だけ開くのか
///
/// `IShellItem2::GetUInt64` / `GetFileTime` / `GetUInt32` はプロパティごとに内部でストアを開く。
/// ごみ箱 547 件の実測で、ストアを 1 回開いて 3 回 `GetValue` する形が 44ms、個別 getter が 64ms。
/// 加えて個別 getter はフラグを選べないので、上記の遅延を避けられない。
///
/// **コストを決めているのは `GetValue` の回数ではなくストアを開く回数**（#1500 で 4 回目を
/// 足したときの実測は [`ShellItemProperties::created`] 参照）。プロパティを足すときは
/// この関数の中へ入れること。
///
/// # Safety
/// `item` は有効な `IShellItem` で、COM は初期化済みでなければならない。
unsafe fn read_item_properties(item: &IShellItem) -> ShellItemProperties {
    // SAFETY: 呼び出し側の契約により `item` は有効な COM オブジェクトで COM は初期化済み。
    //         `cast` / `GetPropertyStore` は失敗を `Result` で返すため、値を持たない名前空間
    //         （コントロールパネル等）でも既定値へ落ちるだけ。`PROPVARIANT` は RAII で解放される。
    unsafe {
        let Ok(item2) = item.cast::<IShellItem2>() else {
            return ShellItemProperties::default();
        };
        let Ok(store) = item2.GetPropertyStore::<IPropertyStore>(GPS_FASTPROPERTIESONLY) else {
            return ShellItemProperties::default();
        };

        let value = |key: &windows::Win32::Foundation::PROPERTYKEY| {
            store.GetValue(key).ok().filter(|v| !v.is_empty())
        };

        let size = value(&PKEY_Size)
            .and_then(|v| u64::try_from(&v).ok())
            .unwrap_or(0);

        let last_modified = value(&PKEY_DateModified)
            .and_then(|v| PropVariantToFileTime(&v, PSTF_UTC).ok())
            .and_then(filetime_to_system_time);

        let created = value(&PKEY_DateCreated)
            .and_then(|v| PropVariantToFileTime(&v, PSTF_UTC).ok())
            .and_then(filetime_to_system_time);

        let real_attributes = value(&PKEY_FileAttributes).and_then(|v| u32::try_from(&v).ok());

        ShellItemProperties {
            size,
            last_modified,
            created,
            real_attributes,
        }
    }
}

/// 「ネットワーク」フォルダーへ補う既知サーバー名の供給元（#2561）。
type NetworkHostsSupplier = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

pub struct ShellFileSystem {
    network_hosts: Option<NetworkHostsSupplier>,
}

impl Default for ShellFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellFileSystem {
    pub fn new() -> Self {
        Self {
            network_hosts: None,
        }
    }

    /// シェルの「ネットワーク」フォルダーの列挙結果へ、`supplier` が返す既知サーバーを
    /// `\\HOST` 行として補う（#2561）。他の場所の列挙では呼ばれない。
    pub fn with_network_hosts(supplier: NetworkHostsSupplier) -> Self {
        Self {
            network_hosts: Some(supplier),
        }
    }

    /// `path` の列挙結果 `items` へ、ネットワークフォルダーなら既知サーバーを補う（#2561）。
    /// COM を使わない縫い目で、`list_directory` はシェル列挙の直後にここを通す。
    fn supplement_listing(&self, path: &Path, items: Vec<FileItem>) -> Vec<FileItem> {
        match self.network_hosts.as_ref() {
            Some(supplier) if is_network_node(path) => {
                crate::infrastructure::known_network_hosts::merge_network_hosts(items, &supplier())
            }
            _ => items,
        }
    }
}

/// `path` がシェルの「ネットワーク」フォルダー自身か。
fn is_network_node(path: &Path) -> bool {
    path.to_str().is_some_and(|s| {
        s.trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(NETWORK_SHELL_PARSING_NAME)
    })
}

/// Shell API が CoTaskMemAlloc で確保した PWSTR を UTF-16 コードユニット列として読み取り、
/// CoTaskMemFree で解放する。**変換はここでは行わない。**
///
/// # なぜ `String` を返さないか（#1789）
///
/// Windows のファイル名は UTF-16 コードユニット列であって、**妥当な UTF-16 である必要が無い**
/// （#1563）。以前はここが `String::from_utf16_lossy` まで済ませていたため、`SIGDN_*` の
/// **どの表示名も一律に**未対サロゲートを `U+FFFD` へ潰していた。表示名は潰れても構わないが、
/// 解析名（`SIGDN_DESKTOPABSOLUTEPARSING`）は
/// [`FileItem::path`](crate::domain::file_system::FileItem::path) になる——**一覧の同一性の
/// 基準**なので、潰すと実在しないパスを指し、未対サロゲートだけが違う 2 項目が同じ行になる。
///
/// だから**用途ごとの変換は呼び出し側**に置き、ここは「読み取って解放する」だけを担う。
/// 表示名は [`pwstr_to_string`]、解析名は [`pwstr_to_os_string`] を通す。
///
/// # Safety
/// - `pwstr` は Shell API（GetDisplayName など）が返した CoTaskMemAlloc 確保済みの
///   null 終端 UTF-16 文字列ポインタでなければならない。
/// - `pwstr` が null の場合は空の列を返し、解放は行わない。
/// - 呼び出し後 `pwstr` は解放済みとなるため、同一ポインタを再利用してはならない。
unsafe fn pwstr_to_wide(pwstr: windows::core::PWSTR) -> Vec<u16> {
    if pwstr.is_null() {
        return Vec::new();
    }
    let mut len = 0;
    // SAFETY: pwstr が非 null であることを確認済み。Shell API が CoTaskMemAlloc で確保した
    //         null 終端 UTF-16 配列を指しており、ポインタ加算は null 終端まで有効範囲内。
    unsafe {
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: pwstr.0 は有効な len 要素の UTF-16 配列を指している。
    let units = unsafe { std::slice::from_raw_parts(pwstr.0, len) }.to_vec();
    // SAFETY: pwstr は CoTaskMemAlloc で確保されたポインタなので CoTaskMemFree で解放する。
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _)) };
    units
}

/// **表示専用**の読み取り（lossy）。名前の列・ダイアログ・ログに出す文字列に使う。
///
/// 同一性の判定や API へ渡すパスにこれを使ってはならない（#1789）——そちらは
/// [`pwstr_to_os_string`]。
///
/// # Safety
/// [`pwstr_to_wide`] と同じ。
unsafe fn pwstr_to_string(pwstr: windows::core::PWSTR) -> String {
    // SAFETY: 呼び出し元が pwstr の契約を保証している。
    String::from_utf16_lossy(&unsafe { pwstr_to_wide(pwstr) })
}

/// **無損失**の読み取り。[`FileItem::path`](crate::domain::file_system::FileItem::path) に
/// 載せる解析名はこちら（#1789）。
///
/// # Safety
/// [`pwstr_to_wide`] と同じ。
unsafe fn pwstr_to_os_string(pwstr: windows::core::PWSTR) -> std::ffi::OsString {
    use std::os::windows::ffi::OsStringExt;

    // SAFETY: 呼び出し元が pwstr の契約を保証している。
    std::ffi::OsString::from_wide(&unsafe { pwstr_to_wide(pwstr) })
}

impl FileSystem for ShellFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 解析名は `list_directory` が無損失で返すようになった（#1789）ので、受け取る側も
        // `OsStr` から直接ワイド化する。`String` を経由すると、ここへ戻ってきた行のパスの
        // 未対サロゲートが `U+FFFD` に化けて実在しない場所を解決しにいく。
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        // ログとエラー表示だけに使う lossy 形（同一性には使わない）。
        let path_str = path.to_string_lossy();

        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。Shell API
        //         （SHCreateItemFromParsingName, BindToHandler, Next, GetDisplayName）は
        //         COM 初期化済みスレッドで呼ぶ必要がある。列挙はジョブのワーカースレッドで
        //         走るが、そこは `ComScope` で STA 初期化済み（`JobManager` が各スレッドで
        //         取得する）。UI スレッドから直接呼ばれる場合も起動時に初期化済み。
        //         各 GetDisplayName が返す PWSTR は pwstr_to_string に渡し、
        //         解放まで一括して安全に処理する。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    AppError::PathNotFound(format!("Failed to parse shell path: {}", e))
                })?;

            // 列挙ハンドラーへバインドできない項目がある（#1572）。**`BHID_SFObject` →
            // `IShellFolder::EnumObjects` へ切り替えても結果は変わらない**——デスクトップ配下
            // 120 件超で両経路の可否と件数が完全に一致し、片方だけ通る名前空間は 1 件も
            // 無かった（実測 2026-08-12）。だから第 2 経路は持たず、ここで非対応と決める。
            //
            // 生の COM メッセージは利用者の次の一手にならないので `AppError::Io` では包まず、
            // 表示名だけを載せた `ShellEnumUnsupported`（トースト）にする。HRESULT は診断用に
            // ログへ残す。
            let enum_items: IEnumShellItems =
                item.BindToHandler(None, &BHID_EnumItems).map_err(|e| {
                    log::warn!(
                        "BindToHandler(BHID_EnumItems) failed for {}: {} (0x{:08X})",
                        path_str,
                        e.message(),
                        e.code().0
                    );
                    AppError::ShellEnumUnsupported(
                        self.get_display_name_of_item(&item)
                            .unwrap_or_else(|| path_str.to_string()),
                    )
                })?;

            let mut items = Vec::new();
            let mut child_item = [None; 1];
            let mut fetched = 0;

            while enum_items.Next(&mut child_item, Some(&mut fetched)).is_ok() && fetched == 1 {
                if let Some(ref child) = child_item[0] {
                    // ごみ箱の項目は `SIGDN_NORMALDISPLAY` が**削除前のフルパス**を返す（実測）。
                    // 名前列に出したいのはファイル名だけなので `SIGDN_PARENTRELATIVEFORUI` を使う。
                    // PC 等の他の名前空間では両者が同じ文字列（`Local Disk (C:)`）になることを
                    // 実測で確認済み。返さない名前空間に備えて `SIGDN_NORMALDISPLAY` へ落とす。
                    //
                    // SAFETY: GetDisplayName が成功した場合、返る PWSTR は CoTaskMemAlloc
                    //         確保の null 終端 UTF-16 文字列。失敗時は null()。
                    //         pwstr_to_string が null チェック・変換・解放を担う。
                    let name = pwstr_to_string(
                        child
                            .GetDisplayName(SIGDN_PARENTRELATIVEFORUI)
                            .or_else(|_| child.GetDisplayName(SIGDN_NORMALDISPLAY))
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    // 解析名は `FileItem::path` になる＝**一覧の同一性の基準**なので、
                    // `OsString` で無損失に受ける（#1789）。表示名の `name` と違い、ここを
                    // lossy にすると未対サロゲート（#1563）を持つ項目が実在しないパスを指し、
                    // サロゲートだけが違う 2 項目が同じ行に潰れる。
                    //
                    // SAFETY: 上記 name と同じ条件（解析名用の SIGDN_DESKTOPABSOLUTEPARSING）。
                    let parsing_name = pwstr_to_os_string(
                        child
                            .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    let mut sfgao = SFGAO_FLAGS(0);
                    if let Ok(attrs) = child.GetAttributes(SFGAO_FLAGS(SFGAO_QUERY_MASK)) {
                        sfgao = attrs;
                    }

                    // SAFETY: `child` は列挙が返した有効な IShellItem（外側の unsafe ブロック内）。
                    let file_type = classify_shell_item(child, sfgao.0);

                    // サイズ・更新日時・作成日時（#1500）・実ファイル属性（#1571）。値を持たない
                    // 名前空間では既定値（0 / None / None / 実属性なし）に落ちる。
                    let props = read_item_properties(child);

                    // `FileItem::attributes` の契約は FILE_ATTRIBUTE_* なので必ず変換する。
                    // SFGAO を生で入れると `SFGAO_CANMOVE`(0x2) が隠し扱いになる（#1564）。
                    let attributes = merge_attributes(sfgao.0, props.real_attributes);
                    let path = PathBuf::from(parsing_name);
                    let reparse_tag = reparse_tag_of(&path, attributes);
                    items.push(
                        FileItem::new(
                            name,
                            path,
                            file_type,
                            props.size,
                            props.last_modified,
                            attributes,
                        )
                        .with_created(props.created)
                        .with_reparse_tag(reparse_tag),
                    );
                }
            }

            sink.push_batch(self.supplement_listing(path, items));
            Ok(())
        }
    }

    fn exists(&self, path: &Path) -> bool {
        // `String` を経由しない（#1789 / #1563）。
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
        //         SHCreateItemFromParsingName は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let res: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None);
            res.is_ok()
        }
    }

    fn filesystem_location(&self, path: &Path) -> Option<PathBuf> {
        shell_location_filesystem_path(path.to_str()?)
    }

    fn namespace_parsing_name(&self, path: &Path) -> Option<PathBuf> {
        shell_location_namespace_parsing_name(path.to_str()?).map(PathBuf::from)
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        Some(self)
    }

    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        Some(self)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // `String` を経由しない（#1789 / #1563）。
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());

        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
        //         SHCreateItemFromParsingName は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    AppError::PathNotFound(format!("Failed to parse shell path: {}", e))
                })?;

            let name = self.get_display_name_of_item(&item).unwrap_or_default();

            let mut sfgao = SFGAO_FLAGS(0);
            if let Ok(attrs) = item.GetAttributes(SFGAO_FLAGS(SFGAO_QUERY_MASK)) {
                sfgao = attrs;
            }

            // SAFETY: `item` は解析に成功した有効な IShellItem（外側の unsafe ブロック内）。
            let file_type = classify_shell_item(&item, sfgao.0);

            let props = read_item_properties(&item);

            // `list_directory` と同じ理由で FILE_ATTRIBUTE_* へ変換する（#1564 / #1571）。
            let attributes = merge_attributes(sfgao.0, props.real_attributes);
            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                file_type,
                props.size,
                props.last_modified,
                attributes,
            )
            .with_created(props.created)
            .with_reparse_tag(reparse_tag_of(path, attributes)))
        }
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        // `String` を経由しない（#1789 / #1563）。返す表示名は lossy でよいが、**引く鍵**は
        // 無損失でなければ別の項目を引く。
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
        //         SHCreateItemFromParsingName は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let item: IShellItem =
                match SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) {
                    Ok(item) => item,
                    Err(_) => return None,
                };
            self.get_display_name_of_item(&item)
        }
    }
}

impl ShellFileSystem {
    /// IShellItem から表示名を取得して String に変換する。
    ///
    /// # Safety
    /// `item` は有効な IShellItem COM オブジェクトでなければならない。
    /// COM は初期化済みでなければならない。
    unsafe fn get_display_name_of_item(&self, item: &IShellItem) -> Option<String> {
        // SAFETY: item は有効な IShellItem COM オブジェクト。GetDisplayName が返す PWSTR は
        //         CoTaskMemAlloc 確保の null 終端 UTF-16 文字列（失敗時は null()）。
        let pswz_name = unsafe {
            item.GetDisplayName(SIGDN_NORMALDISPLAY)
                .unwrap_or(windows::core::PWSTR::null())
        };
        if pswz_name.is_null() {
            return None;
        }
        // SAFETY: pswz_name が非 null であることを確認済み。CoTaskMemAlloc 確保の
        //         null 終端 UTF-16 文字列なので、pwstr_to_string に渡して安全に変換・解放する。
        Some(unsafe { pwstr_to_string(pswz_name) })
    }

    fn shell_execute(
        &self,
        path: &Path,
        verb: Option<windows::core::PCWSTR>,
        window: Option<isize>,
        show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
    ) -> Result<(), AppError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::core::PCWSTR;

        // `String` を経由しない（#1789 / #1563）。`show_properties` が
        // `local_filesystem::shell_action` 側で既にそうしているのと同じ理由で、解析名も
        // 実体パスも未対サロゲートを保ったまま渡す。
        let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        let hwnd = window.map(|w| HWND(w as *mut _));

        // SAFETY: `path_wide` は null 終端 UTF-16 文字列。verb が Some の場合も
        //         `windows::core::w!()` マクロで生成した static な null 終端文字列。
        //         ShellExecuteW は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let result = ShellExecuteW(
                hwnd,
                verb.unwrap_or(PCWSTR::null()),
                PCWSTR(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                show_cmd,
            );

            if result.0 as usize <= 32 {
                return Err(AppError::Io(std::io::Error::other(format!(
                    "ShellExecuteW failed with error code: {:?}",
                    result.0
                ))));
            }
        }
        Ok(())
    }
}

/// ごみ箱を基点にした検索（#1586）。
///
/// この FS が引き受けるのは**ごみ箱だけ**で、他のシェル名前空間（PC / ネットワーク /
/// コントロールパネル）は従来どおり「この場所では検索できません」のまま。ごみ箱を特別扱い
/// するのは、そこが**シェルを通してしか元の名前を見られない唯一の場所**だから——実体は
/// `C:\$Recycle.Bin\…\$R0AK2OO.txt` のような難読名で、ローカル FS で走査しても目的の
/// ファイルは名前で見つけられない（#1564 の実測表）。
///
/// # なぜ再帰せず平坦に列挙するのか
///
/// **復元できる単位はごみ箱直下の項目だけ**（`undelete` verb は削除された 1 エントリに
/// 対する操作で、その中身のファイルには存在しない）。削除されたフォルダーの中まで降りると
/// 「一覧に出るのに戻せない」項目が並び、#1326 が潰した「押せるのに実らない」状態を
/// 作り直すことになる。Explorer のごみ箱の検索も平坦。
impl SearchableFileSystem for ShellFileSystem {
    /// **ごみ箱そのもの**を基点とし、かつ**平坦な列挙だけで答えを出せる条件**のときだけ真。
    ///
    /// 配下（`::{645FF040-…}\DeletedFolder`）は引き受けない。**この形は現状どこからも作られず
    /// シェルも解決しない**（#1604 の実測。`the_shell_does_not_resolve_a_path_below_the_bin`）
    /// が、引き受けないのは形の話ではなく**復元できる単位がごみ箱直下だけ**だから——
    /// `undelete` verb を持つのは直下のエントリで、削除されたフォルダーの中身は個別に戻せない。
    /// 将来シェルが配下の解析名を返すようになっても、ここが素通しなら「一覧に出るのに戻せない」
    /// 項目を並べることになる（PR#1603 のレビュー指摘）。判定は
    /// [`is_recycle_bin_root_parsing_name`] に集約する。
    ///
    /// 引き受けない条件と、その理由:
    ///
    /// - `content:` — シェル項目に読み取り経路（`open_read`）が無い。
    /// - `empty:folders` — 「実質空」は配下の再帰的な構成を見ないと決まらない。
    ///
    /// `after:`（`modified_since`）は **#1571 で引き受けるようになった**。#1564 の時点では
    /// `last_modified` が常に `None` で、[`SearchMatcher`](crate::domain::virtual_path::SearchMatcher)
    /// が「更新日時が取れない項目は条件を満たすと確認できない」として全件落とすため、
    /// 引き受けると**黙って 0 件**になっていた。いまは `PKEY_DateModified` から値が入る
    /// （[`read_item_properties`]）ので、拒否していた根拠そのものが無くなった。
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        // ここは `String` 経由のままでよい（#1789）。突き合わせる相手が ASCII の解析名
        // （`::{645FF040-…}`）1 つだけなので、未対サロゲートを含むパスは潰れても潰れなくても
        // 一致しない＝答えが変わらない。同一性の判定ではなく**形の判定**である。
        if !is_recycle_bin_root_parsing_name(&base.to_string_lossy()) {
            return false;
        }
        query.content.is_empty() && !query.empty_folders
    }

    /// ごみ箱を 1 段だけ列挙して sink へ流す。
    ///
    /// 条件の照合は呼び出し元（`SearchFileSystem` の `FilteringSink`）が
    /// [`SearchMatcher`](crate::domain::virtual_path::SearchMatcher) で行う契約なので、ここは
    /// 絞らずそのまま渡す。`list_directory` と同じ 1 回のバッチで返る（実測 3300 件超で
    /// 0.3 秒, #1564）。
    fn search(
        &self,
        base: &Path,
        _query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.list_directory(base, sink, cancel)
    }
}

impl ShellActionFileSystem for ShellFileSystem {
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            None,
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    }

    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            Some(windows::core::w!("edit")),
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
        )
    }

    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        // `properties` verb は `ShellExecuteW` では起動できない（`SE_ERR_NOASSOC`, #1514）。
        // 実体はローカル FS と共有する。あちらは解析名を PIDL に解決してから
        // `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` で開くので、ここのパス形
        // （`SIGDN_DESKTOPABSOLUTEPARSING` の解析名）のまま渡してよい。
        crate::infrastructure::local_filesystem::shell_action::show_properties(path, window)
    }

    fn restore_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>) {
        // 実体はローカル FS と共有する純粋なパスベース処理（IContextMenu の undelete verb, #563）。
        crate::infrastructure::local_filesystem::shell_action::restore_items(paths, window)
    }

    fn restore_all_items(&self, window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
        // 対象はごみ箱そのもので、この FS が今どこを開いているかには依らない（#1326）。
        crate::infrastructure::local_filesystem::shell_action::restore_all_items(window)
    }

    fn empty_recycle_bin(&self, window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
        crate::infrastructure::local_filesystem::shell_action::empty_recycle_bin(window)
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // 実体はローカル FS と共有する純粋なパスベース処理（IContextMenu の delete verb, #1600）。
        crate::infrastructure::local_filesystem::shell_action::delete_recycle_bin_items(
            paths, window,
        )
    }
}

/// 実際のシェル名前空間を叩くテスト（#1572）。
///
/// この FS の列挙経路（`SHCreateItemFromParsingName` → `BindToHandler` → `Next`）は、
/// 従来ひとつもテストで踏まれていなかった。#1564 も #1572 も、実機で直接 API を叩くまで
/// 何が起きているか分からなかったのはそのため。ここで踏むのは COM の実装なので、
/// **どの Windows にもある名前空間**（PC）と、**名前空間に依存しない失敗**（通常ファイル・
/// 実在しない CLSID）だけを対象にする。
#[cfg(test)]
mod live_shell_tests {
    use super::*;
    use crate::domain::file_system::collect_directory;
    use crate::infrastructure::com_scope::ComScope;

    /// PC（`::{20D04FE0-...}`）。ドライブが 1 つも無い Windows は無いので必ず 1 件以上返る。
    const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

    /// #1572 の起票時に「列挙できない」とされていた文字列。**シェルに存在しない CLSID** で、
    /// `SHCreateItemFromParsingName` が `E_INVALIDARG` で失敗する（＝列挙ハンドラーの手前で
    /// 終わる）。本物のコントロールパネルは `::{26EE0668-A00A-44D7-9371-BEB064C98683}` で、
    /// そちらは 9 件を普通に列挙できる。実在しない解析名がテスト fixture に混ざっていると、
    /// この取り違えが再発する（→ `filesystem_router.rs` の fixture コメント）。
    const NONEXISTENT_CLSID: &str = "::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}";

    #[test]
    fn shell_fs_does_not_supplement_other_locations() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _com = ComScope::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let fs = ShellFileSystem::with_network_hosts(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            vec!["nas".to_string()]
        }));
        let items = collect_directory(&fs, Path::new(THIS_PC)).expect("PC は列挙できる");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "ネットワーク以外で supplier が呼ばれた"
        );
        assert!(
            items
                .iter()
                .all(|i| !i.path.to_string_lossy().starts_with(r"\\")),
            "補完行が混ざった"
        );
    }

    #[test]
    fn this_pc_enumerates_at_least_one_drive() {
        let _com = ComScope::new();
        let items = collect_directory(&ShellFileSystem::new(), Path::new(THIS_PC))
            .expect("PC は列挙できる");
        assert!(!items.is_empty(), "PC の子（ドライブ）が 1 件も返らない");
    }

    #[test]
    fn plain_file_is_reported_as_not_enumerable() {
        let _com = ComScope::new();
        // 通常ファイルは `IShellItem` としては解析できるが、列挙ハンドラーへはバインドできない
        // （実測 0x80004005）。生の COM メッセージを載せた `Io` ではなく、非対応として扱う。
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("not_a_folder.txt");
        std::fs::write(&file, b"x").expect("write");

        let err =
            collect_directory(&ShellFileSystem::new(), &file).expect_err("ファイルは列挙できない");
        assert!(
            matches!(err, AppError::ShellEnumUnsupported(_)),
            "非対応として扱う（得られたのは {err:?}）"
        );
        // 文言に載るのは表示名。解析名（フルパス）をそのまま出さない。
        //
        // 拡張子まで固定してはならない。`SIGDN_NORMALDISPLAY` は Explorer の「登録されている
        // 拡張子は表示しない」設定に従うので、既知の拡張子（`.txt`）は環境によって落ちる
        // （既定は非表示、この開発機は表示）。固定するとその設定でテストが割れる。
        let AppError::ShellEnumUnsupported(name) = err else {
            unreachable!()
        };
        assert!(
            name.starts_with("not_a_folder") && !name.contains('\\'),
            "表示名が載る（得られたのは {name:?}）"
        );
    }

    /// サイズ・更新日時・実ファイル属性が実 API で載ることを確かめる（#1571）。
    ///
    /// 基点を**ごみ箱にしない**のは、ごみ箱が空なら 1 件も検証しないまま緑になるから
    /// （CI は `windows-latest` なので常に空）。一時フォルダーなら中身を自分で決められる。
    /// ごみ箱そのものの値は実機検証で確かめる。
    #[test]
    fn listing_carries_size_modified_and_real_attributes() {
        let _com = ComScope::new();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("sized.bin");
        std::fs::write(&file, vec![0_u8; 4096]).expect("write");
        // 読み取り専用は `SFGAO_READONLY` からは決して写さないと決めた属性（#1565）。ここに
        // 立つなら、値は実属性（`PKEY_FileAttributes`）から来たことになる。
        let mut perms = std::fs::metadata(&file).expect("metadata").permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).expect("set readonly");

        let items = collect_directory(&ShellFileSystem::new(), dir.path())
            .expect("通常のフォルダーはシェル経由でも列挙できる");
        // 表示名は Explorer の「登録されている拡張子は表示しない」設定に従うため、拡張子まで
        // 固定してはならない（`plain_file_is_reported_as_not_enumerable` と同じ理由）。
        let item = items
            .iter()
            .find(|i| i.name.starts_with("sized"))
            .unwrap_or_else(|| panic!("置いたファイルが返らない: {items:?}"));

        assert_eq!(item.size, 4096, "サイズが入る");
        let modified = item.last_modified.expect("更新日時が入る");
        let age = SystemTime::now()
            .duration_since(modified)
            .expect("更新日時は現在より過去");
        assert!(age.as_secs() < 600, "たった今書いたファイルの日時になる");

        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        assert_eq!(
            item.attributes & FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_READONLY,
            "実属性（読み取り専用）が入る"
        );
        assert!(!item.is_hidden(), "隠しではない");
        assert_ne!(item.attributes, INVALID_FILE_ATTRIBUTES);

        // `get_item` も同じ経路を通る（列挙側だけ直すと片肺になる）。
        let single = ShellFileSystem::new().get_item(&file).expect("get_item");
        assert_eq!(single.size, item.size);
        assert_eq!(single.last_modified, item.last_modified);
        assert_eq!(single.attributes, item.attributes);

        // TempDir の後始末が読み取り専用で失敗しないよう戻す。
        let mut perms = std::fs::metadata(&file).expect("metadata").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&file, perms).expect("clear readonly");
    }

    /// 実フォルダーの列挙が reparse tag を載せる（#2407）。一覧と `get_item` の両方で。
    ///
    /// プロパティストアは tag を持たないので、載らないと `tag == 0` が走査の判定で保守側
    /// （飛ばす側）へ倒れ、重複除去ファイルが `shell:Desktop` やごみ箱で選んだフォルダーの
    /// フォルダーサイズから落ちる。リンク系の tag（AF_UNIX）とジャンクションは
    /// 実 tag が載ったうえで今までどおり飛ばす側に残ることも見る（tag を一律に透過扱いへ
    /// 倒す取り違えはここで落ちる）。合成 tag のファイルは読むと 1920 なので内容は読まない。
    ///
    /// 落ちる条件: [`reparse_tag_of`] を外す、または一覧／単項目のどちらかだけで呼ぶ。
    #[test]
    fn listing_carries_the_reparse_tag_of_real_items() {
        use crate::tests::links::{make_junction, set_reparse_tag};
        let _com = ComScope::new();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let dedup = dir.path().join("dedup.bin");
        let unix = dir.path().join("afunix.bin");
        let target = dir.path().join("target");
        let junction = dir.path().join("junction");
        std::fs::write(&dedup, b"x").expect("dedup file");
        std::fs::write(&unix, b"x").expect("afunix file");
        std::fs::create_dir(&target).expect("target dir");
        set_reparse_tag(&dedup, 0x8000_0013);
        set_reparse_tag(&unix, 0x8000_0023);
        make_junction(&junction, &target);

        let fs = ShellFileSystem::new();
        let items =
            collect_directory(&fs, dir.path()).expect("一時フォルダーはシェル経由でも列挙できる");
        // 表示名は拡張子の表示設定に従うので前方一致で探す（上のテストと同じ理由）。
        let find = |prefix: &str| {
            items
                .iter()
                .find(|i| i.name.starts_with(prefix))
                .unwrap_or_else(|| panic!("{prefix} が一覧に無い: {items:?}"))
                .clone()
        };
        let check = |d: &FileItem, u: &FileItem, j: &FileItem, via: &str| {
            assert!(d.is_reparse_point(), "{via}: 実属性の REPARSE_POINT は載る");
            assert_eq!(d.reparse_tag, 0x8000_0013, "{via}");
            assert!(!d.is_opaque_reparse_point(), "{via}: 重複除去は走査が運ぶ");
            assert_eq!(u.reparse_tag, 0x8000_0023, "{via}");
            assert!(u.is_opaque_reparse_point(), "{via}: AF_UNIX は飛ばす");
            assert_eq!(j.reparse_tag, 0xA000_0003, "{via}");
            assert!(
                j.is_link_reparse_point(),
                "{via}: ジャンクションへは降りない"
            );
        };
        check(
            &find("dedup"),
            &find("afunix"),
            &find("junction"),
            "list_directory",
        );
        let get = |p: &Path| fs.get_item(p).expect("get_item");
        check(&get(&dedup), &get(&unix), &get(&junction), "get_item");
    }

    /// 作成日時（#1500）が `PKEY_DateCreated` から入り、**更新日時の写しではない**こと。
    ///
    /// 値の突き合わせ相手は `std::fs::Metadata::created()` で、シェルのプロパティストアとは
    /// 別経路。**更新日時を 10 年前へ書き換えて両者を離してある**のが要点で、`props.created` を
    /// `props.last_modified` で埋める取り違えはここで落ちる。作って書くだけでは作成日時と
    /// 更新日時が同じ秒に収まり、取り違えても値が一致して**変異が緑で通る**（実測）。
    ///
    /// 基点を一時フォルダーにする理由は上のテストと同じ（ごみ箱は CI で常に空）。
    #[test]
    fn listing_carries_the_creation_time_from_the_property_store() {
        let _com = ComScope::new();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("created.bin");
        std::fs::write(&file, b"x").expect("write");

        // 更新日時だけを大きく過去へずらす（作成日時は触らない）。
        let long_ago = SystemTime::now() - std::time::Duration::from_secs(10 * 365 * 24 * 60 * 60);
        crate::infrastructure::local_filesystem::crud::update_timestamps(
            &file,
            None,
            Some(long_ago),
            None,
            None,
        )
        .expect("更新日時の書き換え");

        let truth = std::fs::metadata(&file)
            .expect("metadata")
            .created()
            .expect("NTFS は作成日時を持つ");

        let items = collect_directory(&ShellFileSystem::new(), dir.path()).expect("列挙");
        let item = items
            .iter()
            .find(|i| i.name.starts_with("created"))
            .unwrap_or_else(|| panic!("置いたファイルが返らない: {items:?}"));

        // プロパティストアは秒精度へ丸めることがあるので、突き合わせは 2 秒の窓で行う
        // （10 年の差が付いているので、更新日時の写しかどうかを見分けるには十分に狭い）。
        let shell_created = item.created.expect("作成日時が入る");
        let diff = shell_created
            .duration_since(truth)
            .or_else(|_| truth.duration_since(shell_created))
            .expect("どちらか向きの差は取れる");
        assert!(
            diff.as_secs() <= 2,
            "作成日時が別 API の答えとずれている: {diff:?}"
        );
        assert_ne!(
            item.created, item.last_modified,
            "作成日時が更新日時の写しになっている"
        );

        // `get_item` も同じ経路を通る（列挙側だけ直すと片肺になる）。
        let single = ShellFileSystem::new().get_item(&file).expect("get_item");
        assert_eq!(single.created, item.created);
    }

    /// **PC のドライブは実属性を載せてはいけない**（#1571）。`C:` の実属性は
    /// `0x16`（HIDDEN|SYSTEM|DIRECTORY）で、メディアの無い DVD ドライブと到達できない NAS は
    /// `0xFFFFFFFF` を返す（どちらも実測 2026-08-13）。素通しすると隠しファイル非表示のときに
    /// PC からドライブが消える。
    #[test]
    fn drives_never_carry_hidden_or_the_failure_value() {
        let _com = ComScope::new();
        let items = collect_directory(&ShellFileSystem::new(), Path::new(THIS_PC))
            .expect("PC は列挙できる");
        assert!(!items.is_empty(), "PC の子（ドライブ）が 1 件も返らない");
        for item in &items {
            assert!(!item.is_hidden(), "{:?} が隠し扱いになっている", item.name);
            assert_ne!(
                item.attributes, INVALID_FILE_ATTRIBUTES,
                "{:?} に GetFileAttributesW の失敗値が載っている",
                item.name
            );
        }
    }

    /// 比較マーク・一括適用が断る Shell（PC）と、受け付ける Shell（`shell:Personal`＝ドキュメント）を
    /// 分けるビット（#2298）。解決できない解析名は「実体でない」側へ倒れる。
    #[test]
    fn filesystem_bit_splits_namespaces_from_real_folders() {
        assert!(!shell_location_is_filesystem(THIS_PC));
        assert!(!shell_location_is_filesystem(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}"
        ));
        assert!(shell_location_is_filesystem("shell:Personal"));
        assert!(!shell_location_is_filesystem(NONEXISTENT_CLSID));
    }

    /// 実フォルダーへ解決する場所だけ絶対パスを返す（#2299）。`shell:Desktop` は
    /// `SFGAO_FILESYSTEM` が立つが名前空間のルート（`GetParent` が失敗する）なので除外する
    /// ——ここを外すと、一覧が実フォルダーと一致しない場所（PC・ごみ箱等が並ぶ）まで
    /// Physical へ正規化されてしまう。
    #[test]
    fn filesystem_location_resolves_known_folders_but_not_the_desktop_root() {
        let resolved =
            shell_location_filesystem_path("shell:Downloads").expect("Downloads は実フォルダー");
        assert!(resolved.is_absolute());
        assert!(
            resolved.is_dir(),
            "{resolved:?} は実在するディレクトリのはず"
        );

        assert!(
            shell_location_filesystem_path("shell:Desktop").is_none(),
            "デスクトップは名前空間のルートなので正規化してはならない"
        );
        assert!(shell_location_filesystem_path(THIS_PC).is_none());
        assert!(shell_location_filesystem_path(RECYCLE_BIN).is_none());
        assert!(shell_location_filesystem_path("shell:Libraries").is_none());
        assert!(shell_location_filesystem_path(NONEXISTENT_CLSID).is_none());
        assert!(
            shell_location_filesystem_path(
                r"::{031E4825-7B94-4DC3-B131-E946B44C8DD5}\Documents.library-ms"
            )
            .is_none(),
            "ライブラリの項目は複数の実フォルダーの合成で FILESYSTEM ビットを持たない"
        );

        // 除外はルートだけ。一覧の形が Shell と違う場所も、PC 配下の CLSID 連結形も実パスへ解決する。
        // `WINDIR` は `C:\WINDOWS`、Shell は `C:\Windows` と綴りが割れるので大小を畳んで比べる。
        let fonts = shell_location_filesystem_path("shell:Fonts")
            .expect("フォントは実フォルダー（ファイル単位の一覧）へ正規化する");
        let windir = std::env::var("WINDIR").expect("WINDIR");
        assert!(
            fonts
                .to_string_lossy()
                .eq_ignore_ascii_case(&format!(r"{windir}\Fonts")),
            "{fonts:?}"
        );
        assert_eq!(
            shell_location_filesystem_path(
                r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{374DE290-123F-4565-9164-39C4925E467B}"
            ),
            Some(resolved.clone()),
            "PC 配下のダウンロードは shell:Downloads と同じ実パス"
        );

        // ShellFileSystem::filesystem_location（FileSystem トレイト経由）でも同じ答えになる。
        let fs = ShellFileSystem::new();
        assert_eq!(
            fs.filesystem_location(Path::new("shell:Downloads")),
            shell_location_filesystem_path("shell:Downloads")
        );
    }

    /// `shell:` の別名が名前空間の場所を指すなら `::{CLSID}` 形へ写す（#2416）。ごみ箱の別名が
    /// ごみ箱の解析名と**一致**しなければ、`is_recycle_bin` に乗る復元・削除・検索が効かない。
    #[test]
    fn namespace_parsing_name_maps_shell_aliases_to_the_clsid_form() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

        for alias in [
            "shell:RecycleBinFolder",
            "shell:recyclebinfolder",
            "shell:::{645FF040-5081-101B-9F08-00AA002F954E}",
        ] {
            let canonical = shell_location_namespace_parsing_name(alias);
            assert!(
                canonical
                    .as_deref()
                    .is_some_and(is_recycle_bin_root_parsing_name),
                "{alias} はごみ箱の解析名へ写るはず（得られたのは {canonical:?}）"
            );
        }
        assert!(
            shell_location_namespace_parsing_name("shell:MyComputerFolder")
                .is_some_and(|s| s.eq_ignore_ascii_case(THIS_PC)),
        );

        // 実パスを返す場所（名前空間のルート・実フォルダー）は対象外。
        assert_eq!(shell_location_namespace_parsing_name("shell:Desktop"), None);
        assert_eq!(
            shell_location_namespace_parsing_name("shell:Downloads"),
            None
        );
        // 既に正規形の入力は COM を引かずにそのまま（`shell:` で始まらない）。
        assert_eq!(
            shell_location_namespace_parsing_name(RECYCLE_BIN_PARSING_NAME),
            None
        );
        assert_eq!(
            shell_location_namespace_parsing_name("shell:NoSuchKnownFolder2416"),
            None
        );

        // FileSystem トレイト経由でも同じ答えになる。
        let fs = ShellFileSystem::new();
        assert_eq!(
            fs.namespace_parsing_name(Path::new("shell:RecycleBinFolder")),
            shell_location_namespace_parsing_name("shell:RecycleBinFolder").map(PathBuf::from)
        );
    }

    #[test]
    fn nonexistent_clsid_fails_at_parse_not_at_enumeration() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let path = Path::new(NONEXISTENT_CLSID);

        assert!(!fs.exists(path), "存在しない CLSID は exists() が false");
        let err = collect_directory(&fs, path).expect_err("列挙できない");
        // 列挙ハンドラーのバインド失敗（`ShellEnumUnsupported`）ではなく、解析名の解決で終わる。
        // #1572 の起票時の切り分け（「解析は成功するのにバインドだけ失敗する」）はここで否定される。
        assert!(
            matches!(err, AppError::PathNotFound(_)),
            "解析名の解決で失敗する（得られたのは {err:?}）"
        );
    }

    /// コントロールパネル（カテゴリ表示）。9 カテゴリを列挙できる（#1572）。
    const CONTROL_PANEL: &str = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";
    /// ごみ箱。列を持つので、**空でも**ページ扱いにはならない（#1580）。
    const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
    /// 「電源オプション」アプレット。`SFGAO_FOLDER` が立つのに列挙は成功して 0 件（#1580）。
    const POWER_OPTIONS_APPLET: &str =
        "::{26EE0668-A00A-44D7-9371-BEB064C98683}\\2\\::{025A5937-A6BE-4686-A844-36FE4BEC8B6D}";
    /// 「プログラムと機能」。アプレットと **SFGAO が 1 ビットも違わない**のに 167 件返る（#1580）。
    const PROGRAMS_AND_FEATURES: &str =
        "::{26EE0668-A00A-44D7-9371-BEB064C98683}\\8\\::{7B81BE6A-CE2B-4676-A29E-EB907A5126C5}";

    /// 一覧として中身を持たないアプレットは、ナビゲーションではなく実行経路へ流す（#1580）。
    ///
    /// カテゴリ配下の解析名（`\2\::{025A5937-...}`）は Windows のエディションによっては
    /// 解決できないので、**解決できた環境でだけ**検証する。開発機では必ず踏む。
    #[test]
    fn a_control_panel_applet_is_not_navigable() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let path = Path::new(POWER_OPTIONS_APPLET);
        if !fs.exists(path) {
            eprintln!("skip: この環境では {POWER_OPTIONS_APPLET} を解決できない");
            return;
        }

        let item = fs.get_item(path).expect("解決できるなら get_item も通る");
        assert_eq!(
            item.file_type,
            FileType::ShellNamespace,
            "アプレットをディレクトリ扱いすると空フォルダーが開く"
        );

        // 一覧経路（`list_directory`）と直打ち経路（`get_item`）で答えが割れてはならない。
        let parent = Path::new("::{26EE0668-A00A-44D7-9371-BEB064C98683}\\2");
        let listed = collect_directory(&fs, parent).expect("カテゴリは列挙できる");
        let same = listed
            .iter()
            .find(|i| i.path == path)
            .expect("カテゴリの子に居る");
        assert_eq!(same.file_type, FileType::ShellNamespace);
    }

    /// 中身を持つ名前空間フォルダーは巻き込まない（#1580）。
    ///
    /// 「プログラムと機能」は**アプレットと SFGAO が完全に一致する**——ここが緑であることが、
    /// 判定が属性以外の材料で行われている証拠になる。
    #[test]
    fn namespace_folders_with_contents_stay_navigable() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();

        for parsing in [CONTROL_PANEL, RECYCLE_BIN, THIS_PC, PROGRAMS_AND_FEATURES] {
            let path = Path::new(parsing);
            if !fs.exists(path) {
                eprintln!("skip: この環境では {parsing} を解決できない");
                continue;
            }
            let item = fs.get_item(path).expect("解決できるなら get_item も通る");
            assert_eq!(
                item.file_type,
                FileType::Directory,
                "{parsing} はナビゲートできなければならない"
            );
        }
    }

    /// **空の実フォルダーを巻き込まない**（#1580）。「列挙して 0 件」だけで判定すると必ず壊れる。
    #[test]
    fn an_empty_real_folder_stays_navigable() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let dir = tempfile::TempDir::new().expect("temp dir");

        let item = fs.get_item(dir.path()).expect("実フォルダーは解決できる");
        assert_eq!(item.file_type, FileType::Directory);
        assert!(
            collect_directory(&fs, dir.path())
                .expect("列挙できる")
                .is_empty(),
            "この検証は中身が空であってこそ意味がある"
        );
    }

    /// **「空のごみ箱」を誤爆しない根拠を、ごみ箱を空にせずに確かめる**（#1580）。
    ///
    /// 判定の 2 つの部品のうち、件数に依存しないのは列の有無だけ。ここが `true` である限り、
    /// ごみ箱は中身が 0 件になってもディレクトリのままになる。件数側（`lists_nothing`）で
    /// 検証しようとすると**ごみ箱を空にしないと踏めない**——実機で消せない前提を置かずに、
    /// 静的な側だけを突く。
    #[test]
    fn containers_that_can_legitimately_be_empty_keep_their_columns() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();

        for parsing in [RECYCLE_BIN, CONTROL_PANEL, THIS_PC] {
            let path = Path::new(parsing);
            if !fs.exists(path) {
                eprintln!("skip: この環境では {parsing} を解決できない");
                continue;
            }
            let wide: Vec<u16> = parsing.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: null 終端 UTF-16。COM は `ComScope` で初期化済み。
            let item: IShellItem =
                unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
                    .expect("解決できる");

            // SAFETY: 解析に成功した有効な IShellItem。
            let has_columns = unsafe { has_details_columns(&item) };
            if parsing == CONTROL_PANEL {
                // コントロール パネルのルートは**名前 1 列しか無い**（実測）。列だけで判定すると
                // ここを巻き込む——だから件数との併用が要る、という反例そのもの。
                assert!(!has_columns, "コントロール パネルは名前 1 列のはず");
            } else {
                assert!(
                    has_columns,
                    "{parsing} は列を持つので空でも一覧として開ける"
                );
            }
        }
    }

    /// 「ネットワーク」（`::{F02C1A0D-…}`）は**非ファイルシステムのフォルダーで、列挙が 0 件に
    /// なりうる**（実測: この開発機で 0 件・所要 2.24 秒）——#1580 の判定が壊れるとしたらここ。
    ///
    /// 列を持つので `has_details_columns` の段で決まり、遅い列挙は踏まない。**この 1 件で
    /// 「退行しない」と「UI を止めない」の両方**を押さえている。
    #[test]
    fn the_network_node_is_settled_by_its_columns() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let network = Path::new("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}");
        if !fs.exists(network) {
            eprintln!("skip: この環境では「ネットワーク」を解決できない");
            return;
        }
        let wide: Vec<u16> = network
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: null 終端 UTF-16。COM は `ComScope` で初期化済み。
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
            .expect("解決できる");

        // SAFETY: 解析に成功した有効な IShellItem。COM は `ComScope` で初期化済み。
        let has_columns = unsafe { has_details_columns(&item) };
        assert!(
            has_columns,
            "列で決まらないと、遅い列挙を UI スレッドで踏むうえページ扱いになる"
        );

        let started = std::time::Instant::now();
        let item = fs.get_item(network).expect("解決できる");
        let elapsed = started.elapsed();
        assert_eq!(
            item.file_type,
            FileType::Directory,
            "ネットワークはナビゲートできる"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "get_item が {elapsed:?} かかった（列挙を踏んでいる疑い）"
        );
    }

    /// アプレット側は列を持たない（#1580）。上のテストと対になる。
    #[test]
    fn a_control_panel_applet_has_no_columns_to_show() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        if !fs.exists(Path::new(POWER_OPTIONS_APPLET)) {
            eprintln!("skip: この環境では {POWER_OPTIONS_APPLET} を解決できない");
            return;
        }
        let wide: Vec<u16> = POWER_OPTIONS_APPLET
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: null 終端 UTF-16。COM は `ComScope` で初期化済み。
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
            .expect("解決できる");

        // SAFETY: 解析に成功した有効な IShellItem。
        assert!(!unsafe { has_details_columns(&item) });
        // SAFETY: 同上。列挙も 0 件——2 つ揃って初めてページ扱いになる。
        assert!(unsafe { lists_nothing(&item) });
    }

    /// 追加した COM 呼び出しが列挙を重くしていないこと（#1571 で列挙コストを実測したのと同じ理由）。
    ///
    /// 上限は**桁**を見るためのもの。「すべてのコントロール パネル項目」は大半がアプレットで、
    /// 判定が `BindToHandler` を 2 回踏む最悪ケースにあたる。
    #[test]
    fn classification_does_not_make_listing_slow() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let all_items = Path::new("::{26EE0668-A00A-44D7-9371-BEB064C98683}\\0");
        if !fs.exists(all_items) {
            eprintln!("skip: この環境では「すべてのコントロール パネル項目」を解決できない");
            return;
        }

        let started = std::time::Instant::now();
        let items = collect_directory(&fs, all_items).expect("列挙できる");
        let elapsed = started.elapsed();
        eprintln!("{} 件の列挙と分類に {elapsed:?}", items.len());
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "{} 件の列挙に {elapsed:?} かかった",
            items.len()
        );
    }

    /// **行は自分の項目だけを名指す**（#1789）。解析名を lossy で組むと成り立たない契約。
    ///
    /// # なぜ 3 件を 1 回の列挙で見るのか
    ///
    /// 判定したいのは「潰れていない」ではなく**同一性**なので、#1563 の教訓どおり
    /// **2 件以上を同時に**扱わないと測れない——1 件だけなら「両側とも同じ lossy 変換を通る
    /// から一致する」で通ってしまう。未対サロゲートだけが違う 2 件を送り、**各行がちょうど
    /// 1 件、しかも自分自身と一致する**ことを見る。通常名の 1 件は対照で、無損失化が普通の
    /// 行の綴りを変えていないことを押さえる。
    ///
    /// 列挙は 1 回で済ませる。ごみ箱の列挙は**利用者のごみ箱の中身に比例**して高くつく
    /// （#1571 で 8170 件、`crate::tests::recycle_bin` の値段の節）ので、3 件ぶんテストを
    /// 分けると同じ列挙を 3 回踏む。
    ///
    /// # 未対サロゲートを**拡張子**に置く理由
    ///
    /// ごみ箱の `$R` 名は元の名前から**拡張子だけ**を引き継ぐ。名前本体に置くと `$R` パスに
    /// 残らず、この経路を測れない（#1785 と同じ材料の作り方）。
    #[test]
    fn a_recycle_bin_row_names_exactly_its_own_item() {
        use crate::infrastructure::local_filesystem::LocalFileSystem;
        use crate::infrastructure::path_identity::same_path;
        use crate::tests::recycle_bin::{self, Recycled};
        use std::os::windows::ffi::OsStringExt;

        /// 拡張子の先頭に置く未対サロゲート。**この 2 つの違いだけ**で 2 件を作る。
        const LONE: [u16; 2] = [0xD83D, 0xD83C];

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();

        let mut sources = Vec::new();
        for (i, unit) in LONE.iter().enumerate() {
            let mut wide: Vec<u16> = format!("nextfiler_row_identity_{i}.")
                .encode_utf16()
                .collect();
            wide.push(*unit);
            wide.extend("txt".encode_utf16());
            let file = dir.path().join(std::ffi::OsString::from_wide(&wide));
            std::fs::write(&file, b"x").expect("write");
            sources.push(file);
        }
        // 対照。通常名の行が無損失化で変わらないことを同じ列挙で見る。
        let plain = dir.path().join("nextfiler_row_identity_plain.txt");
        std::fs::write(&plain, b"x").expect("write");
        sources.push(plain);

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), &sources);
        result.expect("ごみ箱へ送れる");
        let trash_paths = trash.trash_paths();
        assert_eq!(trash_paths.len(), sources.len(), "ごみ箱内パスの捕捉漏れ");

        // 前提: `$R` 名が拡張子を引き継いでいる。ここが崩れると以降は #1789 を測れていない。
        for (src, trashed) in sources.iter().zip(&trash_paths) {
            assert_eq!(
                src.extension(),
                trashed.extension(),
                "$R 名が拡張子を引き継いでいない（{trashed:?}）——本テストは #1789 を測れていない"
            );
        }

        let rows = collect_directory(&ShellFileSystem::new(), Path::new(RECYCLE_BIN))
            .expect("ごみ箱を列挙できる");

        for (src, trashed) in sources.iter().zip(&trash_paths) {
            let hits: Vec<&FileItem> = rows
                .iter()
                .filter(|r| same_path(&r.path, trashed))
                .collect();
            assert_eq!(
                hits.len(),
                1,
                "{} の行が {} 件（行のパスが実体と綴りごと一致しない／複数行へ潰れている）: 実体={:?}",
                src.display(),
                hits.len(),
                trashed
            );
            // 潰れているかは**コードユニット列**で見る。`to_string_lossy()` は生のままの
            // 未対サロゲートを `U+FFFD` へ写すので、そちらで判定すると**正しい行を「潰れて
            // いる」と読む**（実際にこの取り違えを踏んだ）。挿入された置換文字だけが
            // `0xFFFD` というコードユニットとして現れる。
            assert!(
                !crate::infrastructure::path_identity::wide(&hits[0].path).contains(&0xFFFD),
                "行のパスに置換文字が入っている（上流が lossy で組んでいる）: {:?}",
                hits[0].path
            );
        }

        // **この FS 自身が、自分の返した行のパスを受け取れること**（#1789）。
        //
        // 無損失にしただけでは「行は正しいが開けない」に化ける。`exists` / `get_item` /
        // `get_display_name` / `shell_execute` は行のパスをそのまま受け取る側（ツリーの追随・
        // プロパティ・開く）なので、ここも `OsStr` から直接ワイド化していなければならない。
        let fs = ShellFileSystem::new();
        let raw_row = &trash_paths[0];
        assert!(
            fs.exists(raw_row),
            "自分が返した行のパスを解決できない: {raw_row:?}"
        );
        let item = fs
            .get_item(raw_row)
            .unwrap_or_else(|e| panic!("行のパスから項目を取れない（{raw_row:?}）: {e:?}"));
        assert!(
            same_path(&item.path, raw_row),
            "get_item が別の綴りを返した: {:?}",
            item.path
        );
        assert!(
            fs.get_display_name(raw_row).is_some(),
            "行のパスから表示名を引けない: {raw_row:?}"
        );

        // 対照。**潰した綴りは解決できない**——だからこそ上の 2 つは `String` を経由しては
        // ならない。この 1 行が無いと、ワイド化を lossy へ戻す変異が検知されない（実測）。
        let folded = PathBuf::from(raw_row.to_string_lossy().into_owned());
        assert_ne!(
            crate::infrastructure::path_identity::wide(&folded),
            crate::infrastructure::path_identity::wide(raw_row),
            "前提: 潰した綴りを作れている"
        );
        assert!(
            !fs.exists(&folded),
            "潰した綴りが解決できてしまう——この対照では #1789 を測れていない: {folded:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_network_node_matches_only_the_network_parsing_name() {
        assert!(is_network_node(Path::new(NETWORK_SHELL_PARSING_NAME)));
        assert!(is_network_node(Path::new(&format!(
            r"{NETWORK_SHELL_PARSING_NAME}\"
        ))));
        assert!(!is_network_node(Path::new(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
        )));
        assert!(!is_network_node(Path::new(r"\\NAS")));
    }

    fn fs_supplying(hosts: &'static [&'static str]) -> ShellFileSystem {
        ShellFileSystem::with_network_hosts(Arc::new(move || {
            hosts.iter().map(|h| h.to_string()).collect()
        }))
    }

    fn shell_row(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.into(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 補う側の配線（#2561）。ここが外れても `merge_network_hosts` 単体のテストは緑のまま。
    #[test]
    fn network_listing_is_supplemented_with_known_hosts() {
        let fs = fs_supplying(&["nas"]);
        for node in [
            NETWORK_SHELL_PARSING_NAME.to_string(),
            format!(r"{NETWORK_SHELL_PARSING_NAME}\"),
        ] {
            let items = fs.supplement_listing(Path::new(&node), vec![shell_row("PC1", r"\\PC1")]);
            let paths: Vec<_> = items.iter().map(|i| i.path.clone()).collect();
            assert_eq!(
                paths,
                vec![PathBuf::from(r"\\PC1"), PathBuf::from(r"\\nas")],
                "{node}"
            );
        }
    }

    #[test]
    fn other_listings_and_unsupplied_fs_are_left_as_is() {
        let rows = || vec![shell_row("C:", r"C:\")];
        let supplied = fs_supplying(&["nas"]);
        let this_pc = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        assert_eq!(
            supplied
                .supplement_listing(Path::new(this_pc), rows())
                .len(),
            1
        );
        let plain = ShellFileSystem::new();
        assert_eq!(
            plain
                .supplement_listing(Path::new(NETWORK_SHELL_PARSING_NAME), rows())
                .len(),
            1
        );
    }

    /// `sfgao_to_file_attributes` の結果を `FileItem` に載せて隠し判定を通す。
    /// 変換を挟まず SFGAO を生で載せていた頃の挙動と比較できるようにしてある。
    fn item_with(sfgao: u32) -> FileItem {
        FileItem::new(
            "x".into(),
            PathBuf::from("x"),
            FileType::ShellNamespace,
            0,
            None,
            sfgao_to_file_attributes(sfgao),
        )
    }

    /// 開発機のごみ箱（3323 件）と PC を実際に列挙して得た SFGAO の実測値。
    /// `GetAttributes` へ `0xFFFFFFFF` を渡した生の値なので、マスクを絞る前の最悪ケースを含む。
    mod measured {
        /// ごみ箱の中のフォルダー: FILESYSTEM|FOLDER|FILESYSANCESTOR|HASPROPSHEET|CANDELETE|CANMOVE
        pub const RECYCLED_FOLDER: u32 = 0x7000_0062;
        /// ごみ箱の中のファイル: FILESYSTEM|STREAM|HASPROPSHEET|CANDELETE|CANMOVE
        pub const RECYCLED_FILE: u32 = 0x4040_0062;
        /// ごみ箱そのもの: FOLDER|DROPTARGET|HASPROPSHEET|CANRENAME|CANLINK
        pub const RECYCLE_BIN_ROOT: u32 = 0x2000_0154;
        /// PC の下の C: ドライブ
        pub const DRIVE_C: u32 = 0xF080_015D;
    }

    #[test]
    fn recycle_bin_items_are_not_hidden() {
        // #1564 の本体。SFGAO_CANMOVE(0x2) が FILE_ATTRIBUTE_HIDDEN(0x2) と同じ値なので、
        // 生の SFGAO を載せると実測 3323 件が全て隠し判定になり一覧が 0 項目になっていた。
        for (label, sfgao) in [
            ("ごみ箱内フォルダー", measured::RECYCLED_FOLDER),
            ("ごみ箱内ファイル", measured::RECYCLED_FILE),
            ("ごみ箱そのもの", measured::RECYCLE_BIN_ROOT),
            ("C: ドライブ", measured::DRIVE_C),
        ] {
            assert!(
                !item_with(sfgao).is_hidden(),
                "{label}(SFGAO=0x{sfgao:08X}) は隠しではない"
            );
        }
        // 一覧に並ぶ 2 形状は生の値だと確かに隠し扱いになる（症状の再現条件）。
        // ごみ箱そのものは CANMOVE ではなく CANLINK(0x4) を持つので、化ける先はシステム属性。
        const {
            assert!(
                measured::RECYCLED_FOLDER & 0x2 != 0 && measured::RECYCLED_FILE & 0x2 != 0,
                "ごみ箱の項目は SFGAO_CANMOVE を持つ（変換が無いと隠し扱いになる）"
            );
            assert!(
                measured::RECYCLE_BIN_ROOT & 0x2 == 0 && measured::RECYCLE_BIN_ROOT & 0x4 != 0,
                "ごみ箱そのものが持つのは CANLINK で、化ける先はシステム属性"
            );
        }
    }

    #[test]
    fn capability_bits_do_not_leak_into_attributes() {
        // SFGAO の「できること」ビットは FILE_ATTRIBUTE のどのビットにも写さない。
        for (label, sfgao) in [
            ("SFGAO_CANCOPY", 0x1_u32),
            ("SFGAO_CANMOVE", 0x2),
            ("SFGAO_CANLINK", 0x4),
            ("SFGAO_STORAGE", 0x8),
            ("SFGAO_CANRENAME", 0x10),
            ("SFGAO_CANDELETE", 0x20),
            ("SFGAO_HASPROPSHEET", 0x40),
            ("SFGAO_DROPTARGET", 0x100),
            ("SFGAO_GHOSTED", 0x8000),
            ("SFGAO_STREAM", 0x40_0000),
            ("SFGAO_FILESYSANCESTOR", 0x1000_0000),
            ("SFGAO_FILESYSTEM", 0x4000_0000),
            ("SFGAO_HASSUBFOLDER", 0x8000_0000),
        ] {
            assert_eq!(
                sfgao_to_file_attributes(sfgao),
                0,
                "{label} は属性ビットを立てない"
            );
        }
    }

    #[test]
    fn shell_link_does_not_become_a_reparse_point() {
        // SFGAO_LINK は `.lnk` ショートカットであって reparse point ではない。写すと
        // 再帰走査の reparse ガード（#1402）が誤爆する。
        const SFGAO_LINK: u32 = 0x1_0000;
        assert!(!item_with(SFGAO_LINK).is_reparse_point());
        assert_eq!(sfgao_to_file_attributes(SFGAO_LINK), 0);
    }

    #[test]
    fn shell_readonly_does_not_become_a_file_attribute() {
        // SFGAO_READONLY はフォルダーに対しては「その中に新規項目を作れない」という
        // 名前空間上の能力で、FILE_ATTRIBUTE_READONLY とは別物（シェルの契約）。
        // 写すと `PreviewController::attributes_text` が 0x1 を拾って、実体が読み取り専用で
        // ない項目まで「読み取り専用」と表示する。
        const SFGAO_READONLY_BIT: u32 = 0x4_0000;
        assert_eq!(sfgao_to_file_attributes(SFGAO_READONLY_BIT), 0);
        // 問い合わせマスクからも外れている（残っていると変換対象との等式が崩れる）。
        assert_eq!(SFGAO_QUERY_MASK & SFGAO_READONLY_BIT, 0);
    }

    #[test]
    fn attribute_bits_are_mapped_to_their_file_attribute_counterparts() {
        // 期待値は windows crate の定数ではなく生の数値で書く（両者が同じ表から来ると
        // ビットを取り違えても等式が成立してしまう）。
        assert!(item_with(SFGAO_HIDDEN.0).is_hidden(), "HIDDEN");
        assert_eq!(sfgao_to_file_attributes(SFGAO_SYSTEM.0), 0x4);
        assert_eq!(sfgao_to_file_attributes(SFGAO_FOLDER.0), 0x10);
        assert_eq!(sfgao_to_file_attributes(SFGAO_COMPRESSED.0), 0x800);
        assert_eq!(sfgao_to_file_attributes(SFGAO_ENCRYPTED.0), 0x4000);
        // 併存しても取りこぼさない。
        assert_eq!(
            sfgao_to_file_attributes(SFGAO_FOLDER.0 | SFGAO_HIDDEN.0 | SFGAO_SYSTEM.0),
            0x10 | 0x2 | 0x4
        );
    }

    /// 変換対象のビットが 1 つ残らず問い合わせマスクに入っていること。
    ///
    /// `GetAttributes` は**マスクに含めたビットしか返さない**ので、マスクから漏れたビットは
    /// 変換側が対応していても永遠に立たない。#1580 で判定専用のビット
    /// （[`SFGAO_CLASSIFY_ONLY_MASK`]）が加わったため「マスク＝変換対象」の等式は使えなくなった
    /// ——**緩めた分は下の 2 本（判定専用ビットは属性へ写らない / 3 つのマスクの関係）で縛る**。
    #[test]
    fn the_attribute_mask_covers_exactly_the_bits_the_conversion_consumes() {
        let mapped_bits: u32 = (0..32)
            .map(|b| 1_u32 << b)
            .filter(|&bit| sfgao_to_file_attributes(bit) != 0)
            .fold(0, |acc, bit| acc | bit);
        assert_eq!(
            mapped_bits, SFGAO_ATTRIBUTE_MASK,
            "SFGAO_ATTRIBUTE_MASK(0x{SFGAO_ATTRIBUTE_MASK:08X}) と変換対象(0x{mapped_bits:08X}) が食い違う"
        );
    }

    /// 判定専用ビットが `FileItem::attributes` へ漏れないこと（#1580）。
    ///
    /// マスクを広げること自体が「使わないビットが属性に紛れ込む」経路だった（#1564）。
    /// 広げたビットを 1 つずつ変換に通し、**何も生まないこと**を確かめる。
    #[test]
    fn classify_only_bits_never_reach_the_attributes() {
        for bit in (0..32).map(|b| 1_u32 << b) {
            if SFGAO_CLASSIFY_ONLY_MASK & bit == 0 {
                continue;
            }
            assert_eq!(
                sfgao_to_file_attributes(bit),
                0,
                "判定専用のはずの 0x{bit:08X} が属性へ写っている"
            );
        }
        assert_ne!(
            SFGAO_CLASSIFY_ONLY_MASK, 0,
            "判定専用ビットが空になっている"
        );
    }

    /// 問い合わせマスクは 2 つの用途の和で、しかも**重なりが無い**こと（#1580）。
    /// 重なると「属性へ写るのに判定専用」という矛盾した分類になる。
    #[test]
    fn the_query_mask_is_the_disjoint_union_of_its_two_purposes() {
        assert_eq!(
            SFGAO_QUERY_MASK,
            SFGAO_ATTRIBUTE_MASK | SFGAO_CLASSIFY_ONLY_MASK
        );
        assert_eq!(
            SFGAO_ATTRIBUTE_MASK & SFGAO_CLASSIFY_ONLY_MASK,
            0,
            "属性用と判定用のビットが重なっている"
        );
    }

    /// 2 つの観測の合成（#1580）。実 COM 側で部品を測っても、**合成を間違えれば直らない**。
    ///
    /// 「列が無い」だけで決めるとコントロール パネルのルート（名前 1 列だが 9 件）を、
    /// 「0 件」だけで決めると空のごみ箱・空のライブラリを、それぞれ実行経路へ落とす。
    #[test]
    fn a_page_needs_both_no_columns_and_nothing_to_list() {
        // 電源オプション: 列が無く 0 件。ここだけがページ。
        assert!(has_columns_and_listing_mean_a_page(false, || true));
        // コントロール パネル（ルート）: 列は無いが 9 件ある。
        assert!(!has_columns_and_listing_mean_a_page(false, || false));
        // 空のごみ箱 / 空のライブラリ: 0 件でも列を持つ。
        assert!(!has_columns_and_listing_mean_a_page(true, || true));
        // プログラムと機能 / PC。
        assert!(!has_columns_and_listing_mean_a_page(true, || false));
    }

    /// 列があると分かった時点で列挙は測らない（#1580）。ごみ箱のように件数の多い名前空間で
    /// 1 件でも引くと、一覧の 1 項目ごとに余計な列挙が走る。
    #[test]
    fn the_listing_is_not_measured_once_columns_settle_it() {
        let mut measured = false;
        assert!(!has_columns_and_listing_mean_a_page(true, || {
            measured = true;
            true
        }));
        assert!(!measured, "列があるのに列挙を測っている");
    }

    /// 足切り（`needs_page_like_probe`）の真理値表（#1580）。実測値で固定する。
    ///
    /// **電源オプションとプログラムと機能は同じ値**なので、この純粋関数では区別できない——
    /// それが分かることこそがこのテストの意味で、区別は
    /// [`page_like_namespace_folder`] の実 COM 側でしか付かない。
    /// 照会は REPARSE 付き・実パスの行だけ（#2407）。外すと一覧の全行・UI スレッドの
    /// `get_item` に `FindFirstFileW` が 1 回ずつ増えるが、結果の tag は 0 のままで他の
    /// テストでは区別できない。
    #[test]
    fn only_reparse_rows_with_a_real_path_are_looked_up() {
        const REPARSE: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0;
        let real = Path::new(r"C:\Users\u\Desktop\f.bin");
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1\$Rabc.bin");
        let namespace = Path::new("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
        assert!(needs_reparse_tag_lookup(real, REPARSE));
        assert!(
            needs_reparse_tag_lookup(bin, REPARSE | 0x20),
            "ごみ箱の行も実パス"
        );
        assert!(
            !needs_reparse_tag_lookup(real, 0x20),
            "REPARSE 無しは照会しない"
        );
        assert!(
            !needs_reparse_tag_lookup(namespace, REPARSE),
            "名前空間項目は照会しない"
        );
        assert!(!needs_reparse_tag_lookup(
            Path::new("shell:Desktop"),
            REPARSE
        ));
    }

    #[test]
    fn only_non_filesystem_folders_are_probed() {
        // 実測（開発機・2026-08-15。`SFGAO_VALIDATE` 以外の全ビット）。
        const POWER_OPTIONS: u32 = 0xA000_0004;
        const PROGRAMS_AND_FEATURES: u32 = 0xA000_0004;
        const CONTROL_PANEL_ROOT: u32 = 0xA000_0024;
        const RECYCLE_BIN_ROOT: u32 = 0x2000_0154;
        const REAL_FOLDER: u32 = 0x7080_017F;
        const REAL_FILE: u32 = 0x4040_0177;

        // 名前空間側のフォルダーは測りに行く。
        assert!(needs_page_like_probe(POWER_OPTIONS));
        assert!(needs_page_like_probe(PROGRAMS_AND_FEATURES));
        assert!(needs_page_like_probe(CONTROL_PANEL_ROOT));
        assert!(needs_page_like_probe(RECYCLE_BIN_ROOT));

        // ファイルシステム上の項目は COM を 1 回も追加で踏まない。
        assert!(!needs_page_like_probe(REAL_FOLDER), "実フォルダー");
        assert!(!needs_page_like_probe(REAL_FILE), "実ファイル");
        // フォルダーでなければそもそも対象外。
        assert!(
            !needs_page_like_probe(0x0000_0004),
            "インターネット オプション"
        );

        // 同値なので、属性だけを材料にする限りこの 2 つは永遠に同じ答えになる。
        assert_eq!(
            POWER_OPTIONS, PROGRAMS_AND_FEATURES,
            "SFGAO で分けられるようになったら判定を見直せる合図"
        );
    }

    // ─── ごみ箱を基点にした検索の能力宣言（#1586）──────────────────────────
    //
    // `supports_search` は純粋な判定（COM を触らない）ので、実装そのものをここで突く。
    // バックエンド側（`search_filesystem.rs`）はこの答えにどう従うかだけをテストする。

    use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
    use crate::infrastructure::com_scope::ComScope;

    fn bin_path() -> PathBuf {
        PathBuf::from(RECYCLE_BIN_PARSING_NAME)
    }

    /// **ごみ箱配下の解析名（`::{645FF040-…}\<名前>`）は、シェル自身が解決しない**
    /// （#1604 の実測, 2026-08-13。`SHCreateItemFromParsingName` が `E_FAIL`）。
    ///
    /// [`RECYCLE_BIN_PARSING_NAME`] の doc と
    /// [`VirtualPath::is_recycle_bin`](crate::domain::virtual_path::VirtualPath::is_recycle_bin)
    /// が「配下を見なくてよい」根拠にしている前提そのもの。**この等式が落ちたとき**（＝配下形が
    /// 解決するようになったとき）が、ルート一致で足りるかを見直す合図になる。#1572 の教訓
    /// （実在しない解析名を根拠に置くと、モック越しでは緑のまま誤った主張が残る）で、ここだけは
    /// 実 API を叩いて確かめる。名前の実在には依存しない——ごみ箱に実在する `$R…` 名を渡しても
    /// 同じく失敗する。
    #[test]
    fn the_shell_does_not_resolve_a_path_below_the_bin() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        assert!(fs.exists(&bin_path()), "ごみ箱そのものは解決する");
        assert!(
            !fs.exists(&bin_path().join("DeletedFolder")),
            "ごみ箱配下の解析名は解決しない（この形は生成側にも無い）"
        );
    }

    #[test]
    fn only_the_recycle_bin_is_searchable_through_the_shell() {
        let fs = ShellFileSystem::new();
        let q = SearchQuery::new("report");
        assert!(fs.supports_search(&bin_path(), &q));
        // GUID の大小文字で判定が変わらない（config から小文字で戻る経路がある）。
        assert!(fs.supports_search(&PathBuf::from(RECYCLE_BIN_PARSING_NAME.to_lowercase()), &q));

        // **ごみ箱の中のフォルダーは引き受けない**（PR#1603 レビュー P2）。そこを基点にすると
        // 列挙されるのは削除フォルダーの中身で、`undelete` を持たない＝戻せない。この形は
        // 現状シェルが解決しないので到達しないが（#1604）、解決するようになったときに
        // 素通しにならないよう形の側でも閉じておく。
        assert!(!fs.supports_search(
            &PathBuf::from(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder")),
            &q
        ));
        // 末尾の区切りだけの違いはルートとして扱う。
        assert!(fs.supports_search(&PathBuf::from(format!(r"{RECYCLE_BIN_PARSING_NAME}\")), &q));

        // 他のシェル名前空間（PC / ネットワーク）は引き受けない。引き受けると、全ドライブを
        // シェル越しに走査する検索が黙って走る。
        assert!(!fs.supports_search(
            &PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            &q
        ));
        assert!(!fs.supports_search(
            &PathBuf::from("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"),
            &q
        ));
        // `$Recycle.Bin` の実体を開いていてもシェル名前空間ではない。
        assert!(!fs.supports_search(&PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21"), &q));
    }

    /// 平坦な列挙では答えが出せない条件は引き受けない。
    #[test]
    fn conditions_that_need_more_than_a_flat_listing_are_declined() {
        let fs = ShellFileSystem::new();
        for text in ["report content:needle", "report empty:folders"] {
            assert!(
                !fs.supports_search(&bin_path(), &SearchQuery::parse_omnibar_text(text)),
                "`{text}` は平坦な列挙では答えを出せない"
            );
        }
        // 名前と種類は項目名だけで判定できるので通す。
        assert!(fs.supports_search(
            &bin_path(),
            &SearchQuery::parse_omnibar_text("report type:image")
        ));
        // `after:` は #1571 で列挙が更新日時を載せるようになったので通す。拒否していたのは
        // 「更新日時が無い項目は `SearchMatcher` が落とす＝黙って 0 件」だったため。
        assert!(fs.supports_search(
            &bin_path(),
            &SearchQuery::parse_omnibar_text("report after:2020-01-01")
        ));
    }

    /// `after:` を引き受けてよい根拠——更新日時を載せた項目は条件で残る（#1571）。
    ///
    /// 逆に日時の無い項目は `SearchMatcher` が落とす。**この非対称が `supports_search` の
    /// 判断そのもの**なので、両方向を 1 つのテストで固定する。
    #[test]
    fn the_matcher_keeps_items_that_carry_a_timestamp() {
        let with_time = |t: Option<SystemTime>| {
            FileItem::new(
                "report.txt".into(),
                PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R0AK2OO.txt"),
                FileType::File,
                0,
                t,
                0,
            )
        };
        let query = SearchQuery::parse_omnibar_text("report after:2020-01-01");
        // 2020-01-01 より後（2024-01-01 相当）の更新日時なら残る。
        let after_2020 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_704_067_200);
        assert!(
            query.matcher().matches(&with_time(Some(after_2020))),
            "更新日時が入っていれば `after:` で残る"
        );
        assert!(
            !query.matcher().matches(&with_time(None)),
            "更新日時の無い項目は `after:` を満たすと確認できないため除外される"
        );
    }

    // ─── サイズ・更新日時・実ファイル属性（#1571）────────────────────────────

    /// `PKEY_FileAttributes` の失敗値をそのまま載せない。全ビットが立っているので、載せると
    /// その項目は隠し・reparse・ディレクトリを同時に名乗る（#1564 と同じ形の事故）。
    ///
    /// この値は空想ではない——メディアの入っていない DVD ドライブと、到達できない NAS ドライブが
    /// 実際に `0xFFFFFFFF` を返した（実測 2026-08-13, `GPS_DEFAULT`）。
    #[test]
    fn the_failure_value_of_get_file_attributes_is_not_carried() {
        let merged = merge_attributes(measured::DRIVE_C, Some(INVALID_FILE_ATTRIBUTES));
        assert_eq!(
            merged,
            sfgao_to_file_attributes(measured::DRIVE_C),
            "0xFFFFFFFF は無かったものとして扱う"
        );
        let item = FileItem::new(
            "x".into(),
            PathBuf::from("x"),
            FileType::Directory,
            0,
            None,
            merged,
        );
        assert!(!item.is_hidden(), "隠し扱いにならない");
        assert!(!item.is_reparse_point(), "reparse 扱いにならない");
    }

    /// **ボリュームのルートの実属性は隠し・システム**（`C:` は実測 `0x16`）。実属性をそのまま
    /// 載せると、隠しファイル非表示（#835）のときに PC からドライブが消える。隠し・システム・
    /// ディレクトリは名前空間側（SFGAO）の答えを正とする。
    #[test]
    fn a_drive_root_does_not_become_hidden_from_its_real_attributes() {
        const REAL_ATTRIBUTES_OF_C: u32 = 0x16;
        const {
            assert!(
                REAL_ATTRIBUTES_OF_C & FILE_ATTRIBUTE_HIDDEN.0 != 0
                    && REAL_ATTRIBUTES_OF_C & FILE_ATTRIBUTE_SYSTEM.0 != 0,
                "実測値そのものが隠し＋システムを含む（この前提が崩れたらテストの意味が無い）"
            );
        }
        let item = FileItem::new(
            "ローカル ディスク (C:)".into(),
            PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\C:"),
            FileType::Directory,
            0,
            None,
            merge_attributes(measured::DRIVE_C, Some(REAL_ATTRIBUTES_OF_C)),
        );
        assert!(!item.is_hidden(), "ドライブは隠しにならない");
    }

    /// SFGAO では表せない属性は実属性側から入る。ここが #1565 のレビューで「実際の filesystem
    /// attribute が必要な項目はここから取る」と合意した経路そのもの。
    #[test]
    fn attributes_the_shell_cannot_express_come_from_the_real_attributes() {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

        // ごみ箱内のフォルダーの実測値（`GetFileAttributesW` と 547/547 一致した側の値）。
        let merged = merge_attributes(
            measured::RECYCLED_FOLDER,
            Some(FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT),
        );
        assert!(
            merged & FILE_ATTRIBUTE_REPARSE_POINT != 0,
            "reparse point は実属性から入る"
        );
        assert!(
            merged & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
            "ディレクトリは SFGAO_FOLDER 側から入る"
        );

        let merged = merge_attributes(
            measured::RECYCLED_FILE,
            Some(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE),
        );
        assert_eq!(
            merged & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE),
            FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE,
            "読み取り専用・アーカイブは実属性から入る"
        );
        // SFGAO_READONLY は依然として写さない（#1565）。実属性が無ければ立たない。
        assert_eq!(
            merge_attributes(measured::RECYCLED_FILE | 0x4_0000, None) & FILE_ATTRIBUTE_READONLY,
            0,
            "SFGAO_READONLY は読み取り専用属性ではない"
        );
    }

    /// 実属性が取れない項目（コントロールパネル等、実測で 3 プロパティとも値なし）は
    /// #1564 時点の挙動と同じになる。
    #[test]
    fn items_without_real_attributes_keep_the_namespace_only_result() {
        for sfgao in [
            measured::RECYCLED_FOLDER,
            measured::RECYCLED_FILE,
            measured::RECYCLE_BIN_ROOT,
            measured::DRIVE_C,
        ] {
            assert_eq!(
                merge_attributes(sfgao, None),
                sfgao_to_file_attributes(sfgao)
            );
        }
    }

    /// [`NAMESPACE_OWNED_ATTRIBUTES`] に入れたビットは実属性側から取らないので、**SFGAO 側が
    /// 供給できなければどこからも立たない**。片方だけ増やすと黙って穴が開くため等式で縛る。
    #[test]
    fn namespace_owned_bits_are_all_supplied_by_sfgao() {
        let suppliable: u32 = (0..32)
            .map(|b| 1_u32 << b)
            .fold(0, |acc, bit| acc | sfgao_to_file_attributes(bit));
        assert_eq!(
            NAMESPACE_OWNED_ATTRIBUTES & !suppliable,
            0,
            "SFGAO から供給されないビット(0x{:08X}) を実属性側から除外している",
            NAMESPACE_OWNED_ATTRIBUTES & !suppliable
        );
    }
}
