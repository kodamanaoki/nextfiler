//! ビュー内プレースホルダー（#897）— 行が 1 件も無いときに「なぜ空なのか」を中央へ描く。
//!
//! 一覧が 0 件のとき、従来は背景一色で「空フォルダー」「列挙中」「エラー」「フィルター 0 件」の
//! 区別が付かなかった。ここでは Fluent グリフ＋一行メッセージを行領域の中央へ描いて区別する。
//!
//! 状態の出どころは 2 系統ある:
//!
//! - [`ViewPlaceholder`][]: コントローラーが列挙のライフサイクル（開始/完了/失敗）に応じて
//!   [`ItemListView::set_placeholder`](super::ItemListView::set_placeholder) で伝える。
//! - フィルター 0 件: [`ItemModel::is_filtered`][] から**ビュー側で導出**する。即時フィルター（#642）
//!   はビュー内で完結する操作で、コントローラーを経由せずモデルの可視件数が変わるため。
//!
//! 描画するかどうかの判定は [`resolve`] に純関数として切り出してある（Win32 非依存でテスト可能）。

use super::*;

use crate::domain::error::ErrorDetail;
use crate::domain::file_system::FileType;
use crate::presentation::glyph_icon;
use windows::Win32::Graphics::Gdi::DT_CALCRECT;

/// コントローラーがビューへ伝える「一覧が空である理由」（#897）。
///
/// 実際に描くかどうかは行数次第で、[`resolve`] が最終判断する。項目が 1 件でもあれば
/// どの値でもプレースホルダーは描かれない。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ViewPlaceholder {
    /// 未設定 / 通常表示。0 件でも何も描かない。
    #[default]
    None,
    /// 列挙中（ストリーミングの初回バッチ未着）。初回バッチ到着・完了・失敗のいずれかで解除される。
    Loading,
    /// 列挙が完了して中身が 0 件だった（通常のフォルダー）。
    EmptyFolder,
    /// 検索（`search://`）が完了してヒット 0 件だった。
    NoSearchResults,
    /// シェルの「ネットワーク」の列挙が完了して 0 件だった（#1489）。ネットワーク探索が無効
    /// （Public プロファイル等）だと Explorer でも空になるので、「空です」でなく理由の候補と
    /// `\\サーバー名` を直接開く道を案内する。
    NoNetworkHosts,
    /// `wpd://` のデバイスのルートの列挙が 0 件で完了した。画面ロック中に挿した Android 端末は
    /// ストレージを見せない（#2766、実測）。カード無しの PTP カメラなど正当に空もあるので、
    /// 「空です」でも断定でもなく、候補と次の一手（ロック解除・「ファイル転送」・F5）を案内する。
    NoDeviceStorage,
    /// 列挙が失敗した。要因は `AppError` の**メッセージキーと引数**で持つ（#1652）。
    ///
    /// 解決済みの文字列を持たないのは、**この値が再描画のたびに読まれる**から。文字列で
    /// 持つと、言語を切り替えても古い言語のまま貼り付いたままになる（`AppError` そのものを
    /// 持てないのは `io::Error` が `Clone + PartialEq` を満たさないため）。
    Error {
        key: &'static str,
        args: Vec<(&'static str, ErrorDetail)>,
    },
}

/// 実際に描くプレースホルダーの種別。[`resolve`] の判定結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaceholderVisual {
    Loading,
    EmptyFolder,
    NoSearchResults,
    NoNetworkHosts,
    NoDeviceStorage,
    /// 即時フィルター（#642）が有効で該当 0 件。ビュー側で導出する唯一の種別。
    NoFilterMatch,
    /// 即時フィルターがメタデータを読むのに走査が済んでいない（#2572）。「該当なし」と言い切らない。
    FilterAwaitingMetadata,
    Error,
}

/// 描くべきプレースホルダーを決める（#897）。
///
/// `content_count` は `..`（ParentDir）を除いた可視行数、`filtered` は即時フィルターが有効か、
/// `requested` はコントローラーが設定した状態。
///
/// 優先順位は「事実 → 進行中 → 失敗 → 絞り込み → 確定した空」の順:
///
/// 1. 1 件でも中身があれば描かない（何が起きていても一覧が見えている方が優先）。
/// 2. `Loading` は他に勝つ。列挙中に「該当なし」「空です」と言い切ってはいけない。
/// 3. `Error` はフィルターより優先。失敗した事実の方が利用者にとって重要。
///    `awaiting_metadata`（フィルターがメタデータを読むのに走査が未完、#2572）は `Error` の次で
///    `NoFilterMatch` より優先。未走査の項目は隠れているだけなので「該当なし」と言い切らない。
/// 4. `filtered` は `EmptyFolder` / `NoSearchResults` より優先。フィルターで隠しているだけの
///    フォルダーを「空です」と説明すると誤解を招く。
pub(super) fn resolve(
    content_count: usize,
    filtered: bool,
    awaiting_metadata: bool,
    requested: &ViewPlaceholder,
) -> Option<PlaceholderVisual> {
    if content_count > 0 {
        return None;
    }
    match requested {
        ViewPlaceholder::Loading => return Some(PlaceholderVisual::Loading),
        ViewPlaceholder::Error { .. } => return Some(PlaceholderVisual::Error),
        _ => {}
    }
    if filtered && awaiting_metadata {
        return Some(PlaceholderVisual::FilterAwaitingMetadata);
    }
    if filtered {
        return Some(PlaceholderVisual::NoFilterMatch);
    }
    match requested {
        ViewPlaceholder::EmptyFolder => Some(PlaceholderVisual::EmptyFolder),
        ViewPlaceholder::NoSearchResults => Some(PlaceholderVisual::NoSearchResults),
        ViewPlaceholder::NoNetworkHosts => Some(PlaceholderVisual::NoNetworkHosts),
        ViewPlaceholder::NoDeviceStorage => Some(PlaceholderVisual::NoDeviceStorage),
        // None（未設定）は「まだ何も要求されていない」なので沈黙する。Loading/Error は上で処理済み。
        _ => None,
    }
}

/// [`resolve`] をモデル越しに呼ぶ。
///
/// `model` が `None`（新規タブなど一度も列挙が成功していないビュー）は「中身 0 件・フィルター
/// 無し」として扱う。**ここでモデル無しを描画対象外にしてはならない**: 新しいタブで最初の
/// 列挙が失敗すると `set_model` が一度も呼ばれず、説明の無い空白になる（実機で確認）。
pub(super) fn resolve_for_model(
    model: Option<&dyn ItemModel>,
    requested: &ViewPlaceholder,
) -> Option<PlaceholderVisual> {
    let content = model.map_or(0, content_row_count);
    let filtered = model.is_some_and(|m| m.is_filtered());
    // 全キー走査（`filter_awaits_metadata`）は中身が 0 件でフィルター中のときだけ要る。
    // 描画のたびに全件を舐めない（#2572）。
    let awaiting = content == 0 && filtered && model.is_some_and(|m| m.filter_awaits_metadata());
    resolve(content, filtered, awaiting, requested)
}

/// `..`（ParentDir）を除いた可視行数。
///
/// `..` は [`sort_in_display_order`](crate::application::item_model::sort_in_display_order) で
/// 常に先頭へ置かれ、フィルターでも落ちない（#642）ため、先頭 1 件だけ見れば O(1) で判る
/// （ステータスバーの件数表示と同じ手）。
pub(super) fn content_row_count(model: &dyn ItemModel) -> usize {
    // グループ表示（#880）中は、畳んだぶんを含む総件数で数える。可視件数で数えると、
    // 全グループを畳んだだけで「このフォルダーは空です」が出てしまう（見出しは描かれている）。
    let spans = model.group_spans();
    if !spans.is_empty() {
        // `..` はどのグループにも属さないので、この合計に含まれない。
        return spans.iter().map(|s| s.total).sum();
    }
    let count = model.count();
    let has_parent = model
        .item_at(0)
        .map(|item| item.file_type == FileType::ParentDir)
        .unwrap_or(false);
    count.saturating_sub(has_parent as usize)
}

/// 種別に対応する Fluent グリフ。コードポイントは [`glyph_icon::glyph`] を単一の真実源とする。
fn glyph_for(visual: PlaceholderVisual) -> u16 {
    use glyph_icon::glyph;
    match visual {
        // 循環矢印。アニメーションはしない（静止画で十分な短時間の表示）。
        PlaceholderVisual::Loading | PlaceholderVisual::FilterAwaitingMetadata => glyph::SYNC,
        PlaceholderVisual::EmptyFolder => glyph::FOLDER,
        // 検索・絞り込みのどちらも「探したが無い」なので同じ虫めがね。
        PlaceholderVisual::NoSearchResults
        | PlaceholderVisual::NoFilterMatch
        | PlaceholderVisual::NoNetworkHosts
        | PlaceholderVisual::NoDeviceStorage => glyph::SEARCH,
        PlaceholderVisual::Error => glyph::ERROR,
    }
}

/// 種別に対応するローカライズ済み本文。`Error` の要因だけ `requested` から取る。
fn text_for(visual: PlaceholderVisual, requested: &ViewPlaceholder) -> String {
    match visual {
        PlaceholderVisual::Loading => crate::fl!("placeholder-loading"),
        PlaceholderVisual::EmptyFolder => crate::fl!("placeholder-empty-folder"),
        PlaceholderVisual::NoSearchResults => crate::fl!("placeholder-no-search-results"),
        PlaceholderVisual::NoFilterMatch => crate::fl!("placeholder-no-filter-match"),
        PlaceholderVisual::FilterAwaitingMetadata => {
            crate::fl!("placeholder-filter-awaiting-metadata")
        }
        PlaceholderVisual::NoNetworkHosts => crate::fl!("placeholder-no-network-hosts"),
        PlaceholderVisual::NoDeviceStorage => crate::fl!("placeholder-no-device-storage"),
        PlaceholderVisual::Error => {
            // 要因は**ここで**解決する（#1652）。設定で言語を切り替えると再描画が走るので、
            // 解決済みの文字列を持ち回らないかぎり外側と一緒に追随する。
            let reason = match requested {
                ViewPlaceholder::Error { key, args } => {
                    crate::presentation::error_notification::ErrorPresenter::localize_parts(
                        key, args,
                    )
                }
                _ => String::new(),
            };
            crate::infrastructure::i18n::tr_args("placeholder-listing-error", &[("reason", reason)])
        }
    }
}

// ---- 描画寸法（96 DPI 基準の論理ピクセル値）----
/// グリフのキャンバス寸法。`glyph_icon::round_size` で描画フォントは 32px へ丸められる。
const GLYPH_SIZE: i32 = 32;
/// グリフと本文の間隔。
const GLYPH_TEXT_GAP: i32 = 8;
/// 本文の最大幅。これを超えると折り返す（長いエラー要因を 1 行で横に伸ばさない）。
const TEXT_MAX_WIDTH: i32 = 320;
/// 本文の左右に最低限確保する余白（ビューが極端に狭いとき用）。
const TEXT_MIN_PADDING: i32 = 8;

/// プレースホルダーを描く対象のビューか。
///
/// ツリーはルートが常に居るビューで「空フォルダー」の概念を持たないので、原則として描かない。
/// 例外は絞り込み中（#1447）で、一致が 0 件だとルートごと消えて説明の無い空白になるため、
/// 一覧と同じ「フィルターに一致する項目はありません」を出す。
fn draws_in_mode(mode: ViewMode, model: Option<&dyn ItemModel>) -> bool {
    mode != ViewMode::Tree || model.is_some_and(|m| m.is_filtered())
}

/// 行が空のときにプレースホルダーを行領域の中央へ描く（#897）。
///
/// `paint` から行描画の直後・同じクリップ内で呼ぶ。ツリー（左ペイン）は絞り込み中（#1447）
/// だけ描き、それ以外は List / Grid のみ描く。ヘッダー高が 0 の Grid ではクライアント全体が
/// 中央基準になる。
pub(super) fn draw(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    width: i32,
    height: i32,
) {
    if !draws_in_mode(state.mode, state.model.as_deref()) {
        return;
    }
    let Some(visual) = resolve_for_model(state.model.as_deref(), &state.placeholder) else {
        return;
    };

    let top = state.metrics.header_height;
    let area_h = height - top;
    if width <= 0 || area_h <= 0 {
        return;
    }

    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    let glyph_px = scale(GLYPH_SIZE);
    let gap = scale(GLYPH_TEXT_GAP);
    let text_w = scale(TEXT_MAX_WIDTH).min(width - 2 * scale(TEXT_MIN_PADDING));
    // ビューが極端に狭いときは本文を諦めてグリフだけ描く（負幅で DrawTextW を呼ばない）。
    let text = text_for(visual, &state.placeholder);
    let mut buf: Vec<u16> = text.encode_utf16().collect();

    unsafe {
        // 本文の高さを実測する（折り返し後の行数ぶん）。DT_CALCRECT は描画せず矩形だけ返す。
        let text_h = if text_w > 0 && !buf.is_empty() {
            let mut calc = RECT {
                left: 0,
                top: 0,
                right: text_w,
                bottom: 0,
            };
            DrawTextW(
                hdc,
                &mut buf,
                &mut calc,
                DT_CENTER | DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX,
            );
            calc.bottom - calc.top
        } else {
            0
        };

        let block_h = glyph_px + if text_h > 0 { gap + text_h } else { 0 };
        // 中央へ。ブロックが行領域より高い場合でも上端は行領域内に留める。
        let block_top = top + ((area_h - block_h) / 2).max(0);

        SetTextColor(hdc, state.palette.placeholder_text);

        // グリフ（アイコンフォントを一時的に選択して描く）。HFONT はキャッシュの所有物なので
        // 破棄せず、元のフォントへ戻すだけにする。
        let glyph_font = glyph_icon::icon_font(glyph_icon::round_size(glyph_px));
        let old_font = SelectObject(hdc, glyph_font.into());
        let mut glyph_buf = [glyph_for(visual), 0];
        let mut glyph_rect = RECT {
            left: 0,
            top: block_top,
            right: width,
            bottom: block_top + glyph_px,
        };
        DrawTextW(
            hdc,
            &mut glyph_buf,
            &mut glyph_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);

        // 本文（ビューの標準フォントのまま）。
        if text_h > 0 {
            let text_top = block_top + glyph_px + gap;
            let mut rect = RECT {
                left: (width - text_w) / 2,
                top: text_top,
                right: (width - text_w) / 2 + text_w,
                bottom: text_top + text_h,
            };
            DrawTextW(
                hdc,
                &mut buf,
                &mut rect,
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 判定（[`resolve`]）は要因の中身を見ないので、代表として権限エラーを 1 つ置く。
    fn error_placeholder() -> ViewPlaceholder {
        ViewPlaceholder::Error {
            key: "error-permission-denied",
            args: vec![("message", ErrorDetail::Raw("denied".to_string()))],
        }
    }

    /// メタデータ条件のフィルターで走査が未完のとき、0 件を「該当なし」と言い切らない（#2572）。
    #[test]
    fn metadata_wait_is_not_reported_as_no_match() {
        assert_eq!(
            resolve(0, true, true, &ViewPlaceholder::None),
            Some(PlaceholderVisual::FilterAwaitingMetadata)
        );
        assert_eq!(
            resolve(0, true, true, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
        assert_eq!(
            resolve(0, true, true, &error_placeholder()),
            Some(PlaceholderVisual::Error)
        );
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::None),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        assert_eq!(resolve(1, true, true, &ViewPlaceholder::None), None);
    }

    /// 中身が 1 件でもあれば、どの状態でもプレースホルダーは出さない。
    #[test]
    fn resolve_stays_silent_while_items_are_visible() {
        for requested in [
            ViewPlaceholder::None,
            ViewPlaceholder::Loading,
            ViewPlaceholder::EmptyFolder,
            ViewPlaceholder::NoSearchResults,
            ViewPlaceholder::NoNetworkHosts,
            ViewPlaceholder::NoDeviceStorage,
            error_placeholder(),
        ] {
            assert_eq!(resolve(1, false, false, &requested), None, "{requested:?}");
            assert_eq!(
                resolve(1, true, false, &requested),
                None,
                "{requested:?}（フィルター中）"
            );
        }
    }

    /// デバイスのルートの 0 件は案内になり、フィルター中は「該当なし」が勝つ。1 件あれば沈黙（#2766）。
    #[test]
    fn resolve_no_device_storage_yields_to_filter_and_items() {
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::NoDeviceStorage),
            Some(PlaceholderVisual::NoDeviceStorage)
        );
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::NoDeviceStorage),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        assert_eq!(
            resolve(0, true, true, &ViewPlaceholder::NoDeviceStorage),
            Some(PlaceholderVisual::FilterAwaitingMetadata)
        );
        assert_eq!(
            resolve(1, false, false, &ViewPlaceholder::NoDeviceStorage),
            None
        );
    }

    /// 未設定（`None`）のまま 0 件になっても沈黙する。列挙前の初期状態で
    /// 「空です」と言い切らないための既定。
    #[test]
    fn resolve_stays_silent_when_nothing_requested() {
        assert_eq!(resolve(0, false, false, &ViewPlaceholder::None), None);
    }

    /// `Loading` は他のどの状態にも勝つ。列挙中に「該当なし」「空です」を出さない。
    #[test]
    fn resolve_prefers_loading_over_filter_and_empty() {
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
        // フィルター中でも Loading が勝つ。
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
    }

    /// `Error` はフィルターより優先する（失敗の事実の方が重要）。
    #[test]
    fn resolve_prefers_error_over_filter() {
        let err = error_placeholder();
        assert_eq!(
            resolve(0, false, false, &err),
            Some(PlaceholderVisual::Error)
        );
        assert_eq!(
            resolve(0, true, false, &err),
            Some(PlaceholderVisual::Error)
        );
    }

    /// フィルターが有効なら「空フォルダー」ではなく「該当なし」を出す。隠しているだけの
    /// フォルダーを「空です」と説明しないため。
    #[test]
    fn resolve_prefers_filter_over_settled_empty() {
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::EmptyFolder),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::NoSearchResults),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        // フィルター非適用なら要求どおり。
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::EmptyFolder),
            Some(PlaceholderVisual::EmptyFolder)
        );
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::NoSearchResults),
            Some(PlaceholderVisual::NoSearchResults)
        );
    }

    /// フィルターが有効なら、コントローラーが何も設定していなくても「該当なし」を出す
    /// （即時フィルターはコントローラーを経由しないビュー内操作のため）。
    #[test]
    fn resolve_derives_filter_no_match_without_controller() {
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::None),
            Some(PlaceholderVisual::NoFilterMatch)
        );
    }

    /// モデル未設定のビューでもプレースホルダーを出すこと（実機で見つけた回帰）。
    ///
    /// 新しいタブで最初の列挙が失敗すると `set_model` は一度も呼ばれない。ここでモデル無しを
    /// 描画対象外にすると、そのタブは説明の無い空白になり「なぜ空か」が伝わらない。
    #[test]
    fn resolve_for_model_reports_error_even_without_model() {
        let err = error_placeholder();
        assert_eq!(
            resolve_for_model(None, &err),
            Some(PlaceholderVisual::Error)
        );
        assert_eq!(
            resolve_for_model(None, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
        // 未設定（None）のままなら、モデル無しでも沈黙する（起動直後に文字を出さない）。
        assert_eq!(resolve_for_model(None, &ViewPlaceholder::None), None);
    }

    /// `..` だけの一覧は「中身 0 件」。ステータスバーと同じ数え方であること。
    #[test]
    fn content_row_count_excludes_parent_dir() {
        use crate::application::item_model::{FileItemModel, sort_in_display_order};
        use crate::domain::FileItem;

        let mk = |name: &str, ft: FileType| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                ft,
                0,
                None,
                0,
            )
        };

        // `..` のみ = 中身 0 件。
        let model = FileItemModel::new(vec![mk("..", FileType::ParentDir)]);
        assert_eq!(content_row_count(&model), 0);

        // `..` + 1 件 = 中身 1 件。
        let mut items = vec![mk("..", FileType::ParentDir), mk("a.txt", FileType::File)];
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(content_row_count(&model), 1);

        // `..` を持たない一覧（ドライブ一覧等）はそのまま。
        let model = FileItemModel::new(vec![mk("C:", FileType::Directory)]);
        assert_eq!(content_row_count(&model), 1);

        // 完全に空。
        let model = FileItemModel::new(Vec::new());
        assert_eq!(content_row_count(&model), 0);
    }

    /// 全グループを畳んでも「このフォルダーは空です」を出さないこと（#880）。
    ///
    /// 折りたたみは可視 index から項目を落とす実装なので、`count()` で数えると全部畳んだ瞬間に
    /// 中身 0 件になる。見出しは描かれていてフォルダーも空ではないので、畳んだぶんを含む
    /// 総件数で数える必要がある。
    #[test]
    fn collapsing_every_group_does_not_look_like_an_empty_folder() {
        use crate::application::item_model::{FileItemModel, SortRole, sort_in_display_order};
        use crate::domain::FileItem;

        let mk = |name: &str| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let mut items = vec![
            FileItem::new(
                "..".to_string(),
                std::path::PathBuf::from(".."),
                FileType::ParentDir,
                0,
                None,
                0,
            ),
            mk("apple.txt"),
            mk("banana.txt"),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        assert_eq!(content_row_count(&model), 2);

        for g in (0..model.group_spans().len()).rev() {
            model.toggle_group_collapsed(g);
        }
        assert_eq!(model.count(), 1, "可視は `..` だけになる（前提の確認）");
        assert_eq!(
            content_row_count(&model),
            2,
            "畳んでも中身の件数は変わらない＝空フォルダー扱いにしない"
        );
        assert_eq!(
            resolve_for_model(Some(&model), &ViewPlaceholder::None),
            None,
            "プレースホルダーは出さない"
        );
    }

    /// `..` だけのフォルダーへフィルターを掛けても中身 0 件のままで、フィルター由来の
    /// メッセージになること（`..` はフィルターで落ちないので count() は 1 のまま）。
    #[test]
    fn filtered_folder_with_only_parent_dir_reports_no_match() {
        use crate::application::item_model::{FileItemModel, sort_in_display_order};
        use crate::domain::FileItem;

        let mk = |name: &str, ft: FileType| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                ft,
                0,
                None,
                0,
            )
        };
        let mut items = vec![mk("..", FileType::ParentDir), mk("a.txt", FileType::File)];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("zzz"));

        // `..` は残るので count() は 1 だが、中身は 0 件。
        assert_eq!(model.count(), 1);
        assert_eq!(content_row_count(&model), 0);
        assert_eq!(
            resolve(
                content_row_count(&model),
                model.is_filtered(),
                false,
                &ViewPlaceholder::None
            ),
            Some(PlaceholderVisual::NoFilterMatch)
        );
    }
    /// ツリーは絞り込み中（#1447）に一致 0 件のときだけ「一致する項目はありません」を描く。
    /// ツリーを常に対象外へ戻すと、一致が無い入力でツリーが説明の無い空白になる。
    #[test]
    fn tree_draws_placeholder_only_while_filtered() {
        use crate::application::tree_item_model::TreeItemModel;
        use std::path::PathBuf;

        let root = FileItem::new(
            "work".to_string(),
            PathBuf::from(r"C:\work"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let mut tree = TreeItemModel::new(vec![root]);
        assert!(
            !draws_in_mode(ViewMode::Tree, Some(&tree)),
            "未絞り込みのツリーは描かない"
        );
        assert!(!draws_in_mode(ViewMode::Tree, None));

        tree.set_filter(Some("zzz"));
        assert!(draws_in_mode(ViewMode::Tree, Some(&tree)));
        assert_eq!(tree.count(), 0, "前提: 一致 0 件");
        assert_eq!(
            resolve_for_model(Some(&tree), &ViewPlaceholder::None),
            Some(PlaceholderVisual::NoFilterMatch),
        );

        assert!(draws_in_mode(ViewMode::List, None), "一覧は従来どおり描く");
    }
}
