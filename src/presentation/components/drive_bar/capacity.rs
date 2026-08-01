//! DriveBar（#881）の空き容量表示。
//!
//! 表示先は 2 か所:
//!
//! - **ドロップダウン項目**: 各ドライブに「空き / 全体」を併記し、ドライブを切り替えなくても
//!   容量を比べられるようにする（ステータスバー #680 は現在ドライブぶんしか出せない）。
//!   ポップアップメニューは項目ごとのツールチップを持てないため、`\t` 区切りの右寄せ列で表す。
//! - **島（フィールド）のツールチップ**: 選択中ドライブの容量。折りたたみ時に hover で読める。
//!
//! 問い合わせ（`GetDiskFreeSpaceExW`）は常時ポーリングせず、ドロップダウンを開いた時と
//! hover 開始時にだけ走る（Issue #881 の「ナビゲーション時・ジョブ完了時に更新」に相当する
//! ユーザー操作の節目）。取得できないドライブ（メディア無し・切断済みマップドライブ等）は
//! 容量を出さずドライブ名だけにフォールバックする。

use super::state::DriveBarState;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::utils::{disk_free_total, format_disk_free_total};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// ドライブ 1 台の容量文言（「空き 120.5 GB / 全体 465.8 GB」）。取得失敗は `None`。
///
/// 呼び出し元が複数ドライブを回す場合は、全体を
/// [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
/// で包むこと。未準備のリムーバブル/リモートドライブでダイアログが出たりブロックする。
pub(crate) fn drive_capacity_text(drive: &str) -> Option<String> {
    let (free, total) = disk_free_total(std::path::Path::new(drive))?;
    Some(format_disk_free_total(free, total))
}

/// ドロップダウン項目の表示文字列（純粋）。
///
/// `AppendMenuW` の `MF_STRING` は `\t` 以降をアクセラレータ列として**右寄せ**するため、
/// ドライブ名と容量が縦に揃う。容量を取れないドライブはドライブ名のみ（`\t` を入れると
/// 空の右列ぶん余白が空くだけになる）。
pub(crate) fn menu_item_text(drive: &str, capacity: Option<&str>) -> String {
    match capacity {
        Some(cap) => format!("{drive}\t{cap}"),
        None => drive.to_string(),
    }
}

/// 島のツールチップ文字列（純粋）。容量を取れないときは**空文字**。
///
/// 空にするとツールチップ自体が出ない。容量が無ければ島のラベル（ドライブ名）と同じ内容しか
/// 残らず、hover のたびに同じ文字列を出すだけのノイズになるため。
pub(crate) fn tooltip_text(drive: &str, capacity: Option<&str>) -> String {
    match capacity {
        Some(cap) => crate::fl!("drive-bar-tooltip", drive = drive, capacity = cap),
        None => String::new(),
    }
}

/// 選択中ドライブの容量をツールチップへ張り直す（矩形は島のクライアント全体）。
///
/// 未選択・ツールチップ生成失敗時は何もしない。`GetDiskFreeSpaceExW` を 1 回だけ呼ぶので、
/// hover 開始・選択変更・リサイズといった節目から呼んでよい。
pub(crate) fn refresh_tooltip(state: &DriveBarState, window: HWND) {
    let Ok(mut slot) = state.tooltip.try_borrow_mut() else {
        return;
    };
    let Some(tooltip) = slot.as_mut() else {
        return;
    };
    let Some(drive) = state.selected_drive() else {
        return;
    };

    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(window, &mut rect);
    }
    let capacity = drive_capacity_text(&drive);
    tooltip.set_tool(0, rect, &tooltip_text(&drive, capacity.as_deref()));
}

/// 島に紐づくツールチップ（ツール 1 個）を作る。失敗時は `None`（容量表示だけが落ちる）。
pub(crate) fn create_tooltip(parent: HWND, target: HWND) -> Option<Tooltip> {
    Tooltip::new(parent, target, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_item_puts_capacity_in_the_right_aligned_column() {
        // `\t` 以降が右寄せ列。ドライブ名と容量の間に区切りを自前で入れない。
        assert_eq!(
            menu_item_text("C:\\", Some("空き 120.5 GB / 全体 465.8 GB")),
            "C:\\\t空き 120.5 GB / 全体 465.8 GB"
        );
    }

    #[test]
    fn menu_item_without_capacity_is_the_bare_drive() {
        // メディア無しの光学ドライブ・切断済みマップドライブ。`\t` を付けると空の右列ぶん
        // 余白が空くだけなので付けない。
        assert_eq!(menu_item_text("E:\\", None), "E:\\");
    }

    #[test]
    fn tooltip_is_empty_without_capacity() {
        // 空文字はツールチップを出さないことを意味する（島のラベルと同内容の重複を避ける）。
        assert!(tooltip_text("E:\\", None).is_empty());
    }

    #[test]
    fn tooltip_interpolates_both_drive_and_capacity() {
        // 差し込みを見るので i18n を実際に読み込む（未初期化だと message-id がそのまま返り、
        // 引数が落ちていても気付けない）。
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });

        // 実行環境の言語（en/ja）で語順・区切りが変わるため、文面ではなく**両引数が現れること**を
        // 見る。容量は整形済みの不透明な文字列として渡るのでセンチネルで足りる。
        let text = tooltip_text("C:\\", Some("<capacity>"));
        assert!(text.contains("C:\\"), "ドライブ名が落ちている: {text}");
        assert!(text.contains("<capacity>"), "容量が落ちている: {text}");
    }
}
