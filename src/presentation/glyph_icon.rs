//! Segoe Fluent Icons グリフを HICON へ描画するヘルパー。
//!
//! UI アイコンを SVG ラスタライズではなくフォントグリフとして描く。テキスト色を
//! そのまま適用できるため、テーマ切替（[`ColorTokens`](crate::presentation::theme::ColorTokens)）
//! と DPI スケールに追従する。全グリフ等幅・中央配置のためボタン内センタリングも容易。
//!
//! Windows 11 標準の `"Segoe Fluent Icons"` を優先し、未搭載環境（Windows 10）では
//! コードポイント互換の `"Segoe MDL2 Assets"` へフォールバックする。
//!
//! GDI のテキスト描画はアルファチャンネルを書かないため、白グリフを黒地へグレースケール
//! （ClearType ではなく `ANTIALIASED_QUALITY`）で描き、各ピクセルの被覆率をアルファに、
//! RGB を指定色へ置換して 32bpp アイコンを合成する。

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_NORMAL, GetDC, GetTextFaceW, HBITMAP, HFONT,
    HGDIOBJ, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows::core::PCWSTR;

/// ファイラーで使う Fluent グリフ（PUA コードポイント）。
///
/// Segoe Fluent Icons / Segoe MDL2 Assets 共通のコードポイント。
pub mod glyph {
    pub const COPY: u16 = 0xE8C8;
    /// クリップボードへ切り取り（`Cut`＝はさみ）。クリップボード切り取り（#872）。
    pub const CUT: u16 = 0xE8C6;
    /// クリップボードから貼り付け（`Paste`＝クリップボード）。#873。
    pub const PASTE: u16 = 0xE77F;
    /// フォルダーへ移動。
    pub const MOVE: u16 = 0xE8DE;
    pub const DELETE: u16 = 0xE74D;
    pub const RENAME: u16 = 0xE8AC;
    /// 新規フォルダー作成。
    pub const NEW_FOLDER: u16 = 0xE8F4;
    /// ショートカット作成（`Link`＝鎖）。選択項目への `.lnk` を作る（#882）。
    pub const LINK: u16 = 0xE71B;
    pub const UP: u16 = 0xE74A;
    /// 履歴を戻る（`Back`）。コマンドバーのナビゲーションボタン（#1038）。
    pub const BACK: u16 = 0xE72B;
    /// 履歴を進む（`Forward`）。[`BACK`] と対。
    pub const FORWARD: u16 = 0xE72A;
    /// 履歴の一覧（`History`）。ナビゲーション履歴の一覧ポップアップ（#1389）。
    pub const HISTORY: u16 = 0xE81C;
    /// オーバーフロー（`More`）。コマンドバーの「…」ボタン（#677）。
    pub const MORE: u16 = 0xE712;
    /// グリッド/大アイコン表示（`Tiles`）。詳細⇄グリッド切替ボタン（#535）。
    pub const GRID: u16 = 0xE15C;
    /// 隠しファイル表示トグル（`View`）。詳細一覧に隠し項目を表示/非表示（#835）。
    pub const SHOW_HIDDEN: u16 = 0xE890;
    /// 下向きシェブロン（`ChevronDown`）。DriveBar のドロップダウン記号（#832）。
    pub const CHEVRON_DOWN: u16 = 0xE70D;
    /// 上向きシェブロン（`ChevronUp`）。[`CHEVRON_DOWN`] と対。自前ポップアップメニューが
    /// 画面に収まらないときのスクロール矢印（#853）。
    pub const CHEVRON_UP: u16 = 0xE70E;
    /// 左向きシェブロン（`ChevronLeft`）。タブバーの横スクロール（#1257）。
    pub const CHEVRON_LEFT: u16 = 0xE76B;
    /// 右向きシェブロン（`ChevronRight`）。[`CHEVRON_LEFT`] と対。
    pub const CHEVRON_RIGHT: u16 = 0xE76C;
    /// 開く（`OpenFile`）。コンテキストメニューの「開く」（#678）。
    pub const OPEN: u16 = 0xE8E5;
    /// 展開（`Download`＝線へ向かう下矢印）。書庫の中から取り出す「展開...」（#1364）。
    ///
    /// [`OPEN`] を使い回さないのは、同じコンテキストメニューに「開く」が並ぶため——同じ絵柄が
    /// 2 つ出ると、どちらがどちらか絵で見分けられなくなる。
    pub const EXTRACT: u16 = 0xE896;
    /// プロパティ（`Info`）。コンテキストメニューの「プロパティ」（#678）。
    pub const PROPERTIES: u16 = 0xE946;
    /// 更新（`Refresh`）。コンテキストメニューの「最新の情報に更新」（#678）。
    pub const REFRESH: u16 = 0xE72C;
    /// ピン留め（`Pin`）。コンテキストメニューのピン留め追加/解除（#678）。
    pub const PIN: u16 = 0xE718;
    /// お気に入りフォルダー（`FavoriteStar`）。登録フォルダーのトグル（#678）。
    pub const FAVORITE_FOLDER: u16 = 0xE734;
    /// 元に戻す/復元（`Undo`）。ごみ箱からの「元に戻す」（#678）。
    pub const RESTORE: u16 = 0xE7A7;
    /// 進行中（`Sync`＝循環矢印）。ビュー内プレースホルダーの「読み込み中」（#897）。
    pub const SYNC: u16 = 0xE895;
    /// フォルダー（`FolderFill`）。ビュー内プレースホルダーの「空フォルダー」（#897）。
    pub const FOLDER: u16 = 0xE838;
    /// 左右 2 分割のパネル。「もう一方のペインで開く」（#1714）。
    ///
    /// **どちらの側も塗り分けない中立な絵柄を選んである。** 「もう一方」はアクティブペインの
    /// 反対側で、左右どちらになるかは実行時に決まる。片側を強調した絵柄（`0xE746` など）は
    /// 半分の場合に嘘になる。
    pub const DUAL_PANE: u16 = 0xE90C;
    /// 検索（`Search`＝虫めがね）。ビュー内プレースホルダーの「該当なし」（#897）。
    pub const SEARCH: u16 = 0xE721;
    /// エラー（`StatusErrorFull`）。ビュー内プレースホルダーの列挙失敗（#897）と
    /// Error トーストの種別グリフ（#1108）。
    pub const ERROR: u16 = 0xE783;
    /// 情報（`InfoSolid`）。Info トーストの種別グリフ（#1108）。
    pub const INFO: u16 = 0xF167;
    /// 成功（`CompletedSolid`）。Success トーストの種別グリフ（#1108）。
    pub const SUCCESS: u16 = 0xEC61;
    /// 注意（`Warning`）。Warning トーストの種別グリフ（#1108）。
    pub const WARNING: u16 = 0xE7BA;
    /// 稲妻（`LightningBolt`）。glyph を持たないコマンドをコマンドバーへ置いたときの仮グリフ
    /// （#2604。F3/F4 で個別グリフが揃うまでの代用）。
    pub const LIGHTNING_BOLT: u16 = 0xE945;
    /// ターミナル（`CommandPrompt`）。「ターミナルをここで開く」（#877）。
    pub const TERMINAL: u16 = 0xE756;
    /// 追加（`Add`＝＋）。タブバー右端の新規タブボタン（#679）。
    pub const ADD: u16 = 0xE710;
    /// チェックマーク（`CheckMark`）。自前ポップアップメニューのチェック項目（#853）。
    /// 標準メニューの `MF_CHECKED` が描いていた印を、アイコン列の同じ位置へ自前で置く。
    pub const CHECK: u16 = 0xE73E;
    /// 施錠（`Lock`）。タブロック（#1395）中のタブで × ボタンの位置に描く（閉じられないことの
    /// 印）。タブロックとツリーのロック（#1898）のコマンドグリフも兼ねる。
    pub const LOCK: u16 = 0xE72E;

    // ---- コマンドのグリフ（#2606） ----------------------------------------------------------
    //
    // 任意のコマンドをコマンドバーへ置けるようにする（#2604）ための割り当て。どのコマンドへ
    // どれを当てたかは `command_registry` の `glyph` が単一ソース。名前は絵柄ではなく意味で付ける。
    //
    // **Segoe MDL2 Assets にも在るコードポイントだけを使う。** Windows 10 では
    // [`icon_face`](super::icon_face) が MDL2 へ落ちるため、Fluent にしか無いグリフ
    // （`PageAdd` U+EA1A・`FolderSearch` U+EE1A など）は空白になる。
    // `registry_glyphs_exist_in_both_icon_fonts` が両フォントで見張るが、測れるのは**テストを
    // 流した機に入っている MDL2**（開発機は Windows 11 同梱版）までで、Windows 10 同梱の旧版に
    // 同じグリフが在ることは実測していない。
    //
    // 右クリックメニューが同じコマンドへ既に絵を当てているもの（属性の変更＝[`PROPERTIES`]、
    // エクスプローラーで開く＝[`FOLDER`]、ごみ箱を空にする＝[`DELETE`]）は、それに合わせて
    // 新しい定数を作らない。メニューとバーで同じコマンドの絵が食い違わないようにするため。

    /// 元に戻す（`Undo`）。[`RESTORE`] と同じ絵柄——ごみ箱からの復元も「元に戻す」の一種で、
    /// 右クリックメニュー（#678）が既にこの絵を使っている。
    pub const UNDO: u16 = 0xE7A7;
    /// やり直し（`Redo`）。[`UNDO`] と対。
    pub const REDO: u16 = 0xE7A6;
    /// すべて選択（`SelectAll`）。
    pub const SELECT_ALL: u16 = 0xE8B3;
    /// パターン・プリセットでマーク（`MultiSelect`）。
    pub const MARK: u16 = 0xE762;
    /// 移動先を指定して開く（`Go`＝斜め上の矢印）。「場所へ移動」。
    pub const GO_TO: u16 = 0xE8AD;
    /// 左右ペインの入れ替え（`Switch`＝逆向きの 2 本の矢印）。
    pub const SWAP: u16 = 0xE8AB;
    /// 新しいウィンドウ（`OpenInNewWindow`）。
    pub const NEW_WINDOW: u16 = 0xE8A7;
    /// 新しいファイル（`Document`）。ファイル一括作成も同じ絵（同じ動詞の変種）。
    ///
    /// 「＋」付きの `PageAdd`（U+EA1A）は MDL2 に無いため使わない。
    pub const NEW_FILE: u16 = 0xE8A5;
    /// 編集（`Edit`＝ペン）。
    pub const EDIT: u16 = 0xE70F;
    /// 実行（`Play`）。
    pub const EXECUTE: u16 = 0xE768;
    /// ビューアーで開く（`ReadingMode`＝開いた本）。
    ///
    /// 隠しファイル表示の [`SHOW_HIDDEN`]（`View`＝目）とは別の絵にしてある。
    pub const VIEWER: u16 = 0xE736;
    /// 複製（`SaveCopy`）。
    pub const DUPLICATE: u16 = 0xEA35;
    /// 圧縮（`ZipFolder`）。
    pub const COMPRESS: u16 = 0xF012;
    /// タイムスタンプの変更（`DateTime`）。
    pub const TIMESTAMP: u16 = 0xEC92;
    /// ブロックの解除（`Unlock`）。インターネットから来たファイルの印を外す。
    pub const UNBLOCK: u16 = 0xE785;
    /// フォルダーの同期（`SyncFolder`）。
    pub const SYNC_FOLDER: u16 = 0xE8F7;
    /// 絞り込み（`Filter`＝漏斗）。プリセット・保存したフィルター・ツリーの絞り込みで共用。
    pub const FILTER: u16 = 0xE71C;
    /// ファイルの検証（`CheckList`）。
    pub const VERIFY: u16 = 0xE9D5;
    /// チェックサムファイルの作成（`Certificate`）。
    pub const CHECKSUM: u16 = 0xEB95;
    /// チェックサムファイルで一括検証（`DocumentApproval`）。
    pub const VERIFY_CHECKSUM: u16 = 0xF28B;
    /// テキストの文字コード・改行の変換（`Font`＝「AA」）。
    pub const TEXT_ENCODING: u16 = 0xE8D2;
    /// フォルダーサイズの計算（`PieSingle`）。占有サイズ版も同じ絵。
    pub const SIZE: u16 = 0xEB05;
    /// ファイルタイプサマリー（`AreaChart`）。
    pub const SUMMARY: u16 = 0xE9D2;
    /// 一覧のエクスポート（`Export`）。
    pub const EXPORT: u16 = 0xEDE1;
    /// ドライブの取り外し（`Eject`）。
    pub const EJECT: u16 = 0xF847;
    /// ネットワークドライブの割り当て（`MapDrive`）。
    pub const MAP_DRIVE: u16 = 0xE8CE;
    /// ネットワークドライブの切断（`DisconnectDrive`）。[`MAP_DRIVE`] と対。
    pub const DISCONNECT_DRIVE: u16 = 0xE8CD;
    /// ユーザーコマンド（`LightningBolt`）。
    pub const USER_COMMANDS: u16 = 0xE945;
    /// タグを付ける（`Tag`）。
    pub const TAG: u16 = 0xE8EC;
    /// 登録フォルダーの一覧（`FavoriteList`）。[`FAVORITE_FOLDER`] と対。
    pub const FAVORITE_LIST: u16 = 0xE728;
    /// タブの一覧（`TaskView`）。
    pub const TAB_LIST: u16 = 0xE7C4;
    /// 保存（`Save`）。タブセットの保存。
    pub const SAVE: u16 = 0xE74E;
    /// タブセットを開く（`Set`＝重なった角丸の枠）。
    pub const TAB_SET: u16 = 0xF5ED;
    /// 自動更新の一時停止（`Pause`）。
    pub const PAUSE: u16 = 0xE769;
    /// ツリーを現在のフォルダーまで展開（`Location`）。
    pub const REVEAL: u16 = 0xE81D;
    /// ツリーをすべて折りたたむ（`CollapseContent`）。
    pub const COLLAPSE_ALL: u16 = 0xF165;
    /// ツリーを現在のフォルダー以外折りたたむ（`CollapseContentSingle`）。
    pub const COLLAPSE_OTHERS: u16 = 0xF166;
    /// 並べ替えの基準を選ぶ（`Sort`）。
    pub const SORT: u16 = 0xE8CB;
    /// グループ化の基準を選ぶ（`GroupList`）。
    pub const GROUP: u16 = 0xF168;
    /// プレビューの表示切替（`Preview`）。
    pub const PREVIEW: u16 = 0xE8FF;
    /// 設定（`Settings`＝歯車）。
    pub const SETTINGS: u16 = 0xE713;
    /// キーボードショートカット一覧（`KeyboardShortcut`）。
    pub const SHORTCUTS: u16 = 0xEDA7;
    /// 通知履歴（`Ringer`＝ベル）。
    pub const NOTIFICATIONS: u16 = 0xEA8F;
    /// 操作ログ（`ReportDocument`）。
    pub const LOG: u16 = 0xE9F9;
    /// ジョブ一覧（`Processing`＝歯車 2 つ）。
    pub const JOBS: u16 = 0xE9F5;
    /// SMB 接続の一覧（`Network`）。
    pub const NETWORK: u16 = 0xE968;
    /// 接続の管理（`Connect`）。
    pub const CONNECTIONS: u16 = 0xE703;
    /// クラウド接続の管理（`Cloud`）。
    pub const CLOUD: u16 = 0xE753;
}

/// フォントが最も鮮明に描画される推奨ピクセルサイズ。これ以外は滲む。
const CRISP_SIZES: [i32; 4] = [16, 20, 24, 32];

/// `px` を最も近い推奨サイズ（16/20/24/32）へ丸める。
pub fn round_size(px: i32) -> i32 {
    CRISP_SIZES
        .iter()
        .copied()
        .min_by_key(|&s| (s - px).abs())
        .unwrap_or(24)
}

thread_local! {
    /// ピクセルサイズごとのアイコンフォント。破棄はプロセス終了に委ねる（数個で固定）。
    static FONT_CACHE: RefCell<HashMap<i32, HFONT>> = RefCell::new(HashMap::new());
    /// 利用可能なアイコンフォント面名（初回のみ判定）。
    static ICON_FACE: RefCell<Option<&'static str>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `face` 面・指定高さのアイコンフォントを生成する。
unsafe fn create_font(face: &str, height: i32) -> HFONT {
    let face_w = wide(face);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face_w.as_ptr()),
        )
    }
}

/// 利用可能なアイコンフォント面を判定する。`"Segoe Fluent Icons"` が GDI により
/// 別フォントへ差し替えられた場合は `"Segoe MDL2 Assets"` を採用する。
fn detect_icon_face() -> &'static str {
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return MDL2_FACE;
        }
        let font = create_font(FLUENT_FACE, -16);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let installed = selected_face_is(hdc, FLUENT_FACE);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        ReleaseDC(None, hdc);

        if installed { FLUENT_FACE } else { MDL2_FACE }
    }
}

/// Windows 11 標準のアイコンフォント面名。
pub(crate) const FLUENT_FACE: &str = "Segoe Fluent Icons";
/// Windows 10 でのフォールバック先（コードポイント互換）。
pub(crate) const MDL2_FACE: &str = "Segoe MDL2 Assets";

/// `hdc` に選択中のフォントが `face` そのものか（GDI が別フォントへ差し替えていないか）。
unsafe fn selected_face_is(hdc: windows::Win32::Graphics::Gdi::HDC, face: &str) -> bool {
    let mut name = [0u16; 64];
    let n = unsafe { GetTextFaceW(hdc, Some(&mut name)) } as usize;
    // n は終端 NUL を含む文字数。要求フォントがそのまま返れば搭載済み。
    let end = n.saturating_sub(1).min(name.len());
    String::from_utf16_lossy(&name[..end]) == face
}

/// `face` 面に `glyph` のグリフが在るか。`face` が搭載されていなければ `None`（測れない）。
#[cfg(test)]
pub(crate) fn face_has_glyph(face: &str, glyph: u16) -> Option<bool> {
    use windows::Win32::Graphics::Gdi::{GGI_MARK_NONEXISTING_GLYPHS, GetGlyphIndicesW};

    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let font = create_font(face, -16);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let result = if selected_face_is(hdc, face) {
            let mut index = [0u16; 1];
            let n = GetGlyphIndicesW(
                hdc,
                PCWSTR([glyph, 0].as_ptr()),
                1,
                index.as_mut_ptr(),
                GGI_MARK_NONEXISTING_GLYPHS,
            );
            // 失敗（GDI_ERROR）は測れなかった扱い。無いグリフは 0xFFFF で返る。
            (n == 1).then_some(index[0] != 0xFFFF)
        } else {
            None
        };
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        ReleaseDC(None, hdc);
        result
    }
}

fn icon_face() -> &'static str {
    ICON_FACE.with(|c| {
        if let Some(f) = *c.borrow() {
            return f;
        }
        let f = detect_icon_face();
        *c.borrow_mut() = Some(f);
        f
    })
}

/// `size_px` の文字セル高を持つアイコンフォントを返す（サイズごとにキャッシュ）。
///
/// グリフをそのまま `DrawTextW` で描きたい呼び出し側（パンくずのシェブロン #676 など、
/// 1 回の描画で同じグリフを何度も置く箇所）向け。HICON を都度生成せずに済む。
/// 返る `HFONT` はキャッシュの所有物なので、**呼び出し側は破棄してはならない**。
pub fn icon_font(size_px: i32) -> HFONT {
    FONT_CACHE.with(|cache| {
        if let Some(&f) = cache.borrow().get(&size_px) {
            return f;
        }
        // 負の高さ = 文字セル高（≒ボタン内に収まる）をピクセル指定。
        let font = unsafe { create_font(icon_face(), -size_px) };
        cache.borrow_mut().insert(size_px, font);
        font
    })
}

/// `codepoint` のグリフを `canvas_px` 四方・`color` 色の HICON として描画する。
///
/// `canvas_px` は HICON のキャンバス寸法で、DPI 換算後のサイズをそのまま渡す
/// （ボタンに対する相対サイズが DPI に追従する）。実際のグリフ描画フォントは
/// 内部で推奨サイズ（16/20/24/32）へ丸め、キャンバス中央へ配置する。こうして
/// キャンバス寸法（＝DPI 追従）とフォント描画寸法（＝滲み回避）を分離する。
/// 呼び出し側は返った HICON の破棄（`DestroyIcon`）に責任を持つ。
pub fn render_hicon(codepoint: u16, canvas_px: i32, color: COLORREF) -> Option<HICON> {
    if canvas_px <= 0 {
        return None;
    }
    let glyph_px = round_size(canvas_px);
    unsafe { render_hicon_inner(codepoint, canvas_px, glyph_px, color) }
}

/// `codepoint` のグリフを `canvas` 四方の 32bpp トップダウン DIB へ白でグレースケール描画し、
/// その HBITMAP と画素バッファ（BGRA）先頭ポインタを返す。
///
/// 描画結果は全チャネルに被覆率（グレー階調）が入った状態。呼び出し側が用途に応じて
/// アルファ／RGB を組み立て、返った HBITMAP の破棄（`DeleteObject`）に責任を持つ。返る
/// `bits` は HBITMAP が生存する間のみ有効（DC からは切り離し済みだが DIB のメモリは残る）。
unsafe fn draw_glyph_dib(codepoint: u16, canvas: i32, glyph: i32) -> Option<(HBITMAP, *mut u8)> {
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return None;
        }

        // トップダウン 32bpp DIB。ゼロ初期化 = 黒地・アルファ 0。
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: canvas,
                biHeight: -canvas,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let dib: HBITMAP = match dib {
            Ok(h) if !h.is_invalid() && !bits.is_null() => h,
            _ => {
                let _ = DeleteDC(mem_dc);
                return None;
            }
        };

        let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let font = icon_font(glyph);
        let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));

        // 白グリフを黒地へグレースケール描画（被覆率がグレー階調として現れる）。
        // DT_CENTER|DT_VCENTER でキャンバス（canvas）中央へグリフ（glyph）を配置。
        let _ = SetBkMode(mem_dc, TRANSPARENT);
        let _ = SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));
        let mut rect = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: canvas,
            bottom: canvas,
        };
        let mut text = [codepoint, 0];
        DrawTextW(
            mem_dc,
            &mut text,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        // DIB を DC から切り離す（メモリは HBITMAP 側に残る）。以降 bits は有効。
        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteDC(mem_dc);

        Some((dib, bits as *mut u8))
    }
}

unsafe fn render_hicon_inner(
    codepoint: u16,
    canvas: i32,
    glyph: i32,
    color: COLORREF,
) -> Option<HICON> {
    unsafe {
        let (dib, bits) = draw_glyph_dib(codepoint, canvas, glyph)?;

        // 被覆率をアルファに、RGB を指定色へ置換して BGRA を組み立てる（ストレートα）。
        let pixel_count = (canvas * canvas) as usize;
        let px = std::slice::from_raw_parts_mut(bits, pixel_count * 4);
        let (r, g, b) = (
            (color.0 & 0xFF) as u8,
            ((color.0 >> 8) & 0xFF) as u8,
            ((color.0 >> 16) & 0xFF) as u8,
        );
        for chunk in px.as_chunks_mut::<4>().0 {
            // グレースケールのため全チャネル等値。いずれかを被覆率として採る。
            let coverage = chunk[0];
            chunk[0] = b;
            chunk[1] = g;
            chunk[2] = r;
            chunk[3] = coverage;
        }

        // アルファチャネルで形状が決まるよう、AND マスクは全 0（不透明）。
        let sz = canvas as u32;
        let mask_data = vec![0u8; (sz.div_ceil(16) * 2 * sz) as usize];
        let h_mask = windows::Win32::Graphics::Gdi::CreateBitmap(
            canvas,
            canvas,
            1,
            1,
            Some(mask_data.as_ptr() as *const _),
        );

        let icon = if h_mask.is_invalid() {
            None
        } else {
            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: h_mask,
                hbmColor: dib,
            };
            CreateIconIndirect(&info).ok()
        };

        if !h_mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(h_mask.0));
        }
        let _ = DeleteObject(HGDIOBJ(dib.0));

        icon
    }
}

/// `codepoint` のグリフを `canvas_px` 四方・`color` 色のメニュー用 HBITMAP として描画する。
///
/// `MENUITEMINFO::hbmpItem` へ渡すと OS が `AlphaBlend`（乗算済みα前提）で描画するため、
/// [`render_hicon`] のストレートαではなく **乗算済みα** の 32bpp DIB を返す。テキスト色は
/// テーマ追従色（`text_primary`）を渡すことでライト/ダーク双方で視認性が保たれる。
///
/// 呼び出し側は返った HBITMAP の破棄（`DeleteObject`）に責任を持つ。メニューは表示中のみ
/// ビットマップを参照するため、`TrackPopupMenu` の戻り後（＝メニュー閉鎖後）に破棄してよい。
pub fn render_menu_bitmap(codepoint: u16, canvas_px: i32, color: COLORREF) -> Option<HBITMAP> {
    if canvas_px <= 0 {
        return None;
    }
    let glyph_px = round_size(canvas_px);
    unsafe {
        let (dib, bits) = draw_glyph_dib(codepoint, canvas_px, glyph_px)?;

        // 乗算済みα: 各チャネルを被覆率で減衰させ、α に被覆率を入れる。
        let pixel_count = (canvas_px * canvas_px) as usize;
        let px = std::slice::from_raw_parts_mut(bits, pixel_count * 4);
        let (r, g, b) = (
            (color.0 & 0xFF) as u16,
            ((color.0 >> 8) & 0xFF) as u16,
            ((color.0 >> 16) & 0xFF) as u16,
        );
        for chunk in px.as_chunks_mut::<4>().0 {
            // グレースケールのため全チャネル等値。いずれかを被覆率として採る。
            let coverage = chunk[0] as u16;
            chunk[0] = (b * coverage / 255) as u8;
            chunk[1] = (g * coverage / 255) as u8;
            chunk[2] = (r * coverage / 255) as u8;
            chunk[3] = coverage as u8;
        }

        Some(dib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_size_snaps_to_nearest_crisp_value() {
        assert_eq!(round_size(16), 16);
        assert_eq!(round_size(18), 16);
        assert_eq!(round_size(19), 20);
        assert_eq!(round_size(22), 20);
        assert_eq!(round_size(23), 24);
        assert_eq!(round_size(28), 24);
        assert_eq!(round_size(29), 32);
        // 高 DPI のキャンバス寸法（200%→48px、300%→72px）はグリフフォントを
        // 上限 32px へ丸める。キャンバス自体は DPI 換算サイズのまま確保され、
        // グリフはその中央へ配置されるため（render_hicon）、滲みを避けつつ
        // ボタンに対する相対サイズは DPI に追従する。
        assert_eq!(round_size(48), 32);
        assert_eq!(round_size(72), 32);
    }

    #[test]
    fn render_menu_bitmap_rejects_nonpositive_size() {
        assert!(render_menu_bitmap(glyph::COPY, 0, COLORREF(0x00FF_FFFF)).is_none());
        assert!(render_menu_bitmap(glyph::COPY, -8, COLORREF(0x00FF_FFFF)).is_none());
    }

    #[test]
    fn render_menu_bitmap_is_premultiplied_and_tinted() {
        use windows::Win32::Graphics::Gdi::GetBitmapBits;

        // 白（0x00FFFFFF = BGR 全 255）でグリフを描く。乗算済みαでは各色チャネルが
        // α（被覆率）を超えてはならず、白のため被覆のある画素は color==alpha になる。
        let size = 16;
        let hbmp = render_menu_bitmap(glyph::COPY, size, COLORREF(0x00FF_FFFF))
            .expect("valid glyph/size must yield a bitmap");

        let mut buf = vec![0u8; (size * size * 4) as usize];
        // SAFETY: hbmp は 32bpp・size×size の DIB。buf はその全画素分を確保済み。
        let copied = unsafe {
            GetBitmapBits(
                hbmp,
                buf.len() as i32,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
            )
        };
        // SAFETY: 本テストが所有する HBITMAP を解放する。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        assert_eq!(
            copied as usize,
            buf.len(),
            "GetBitmapBits must fill the buffer"
        );

        let mut any_opaque = false;
        for px in buf.as_chunks::<4>().0 {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            // 乗算済み不変条件: どの色チャネルも α を超えない。
            assert!(
                b <= a && g <= a && r <= a,
                "premultiplied invariant violated"
            );
            if a > 0 {
                any_opaque = true;
                // 白ティントのため被覆画素では color==alpha（減衰なし）。
                assert_eq!((b, g, r), (a, a, a), "white tint must keep color == alpha");
            }
        }
        assert!(any_opaque, "glyph must produce at least one opaque pixel");
    }
}
