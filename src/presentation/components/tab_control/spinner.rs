//! 読み込み中スピナー（#679）の幾何とアニメーション可否。
//!
//! ディレクトリを列挙している間（`Tab::in_flight_listing`, #533）、タブのアイコンを Win11 の
//! ProgressRing 風の回転する円弧へ差し替える。ここには Win32 の描画から切り離した計算だけを
//! 置き、コマ送り（`WM_TIMER`）と描画は [`renderer`](super::renderer) 側が受け持つ。

use crate::presentation::constants::layout::{TAB_SPINNER_INSET, TAB_SPINNER_THICKNESS};
use windows::Win32::Foundation::RECT;

/// 1 コマあたりの回転角（度）。
const STEP_DEGREES: f32 = 24.0;

/// 1 回転にかかるコマ数。`TAB_SPINNER_INTERVAL_MS`（100ms）× 15 ＝ 1.5 秒／回転。
pub(crate) const PHASE_COUNT: u32 = (360.0 / STEP_DEGREES) as u32;

/// 円弧が占める角度（度）。リングの残りは描かない。
pub(crate) const SWEEP_DEGREES: f32 = 90.0;

/// コマ番号から円弧の開始角（度）を求める。GDI+ の規約で 3 時方向が 0 度・正の値が時計回り。
///
/// コマ番号は際限なく増えるので、ここで 1 回転ぶんへ畳む（呼ぶ側に剰余を書かせない）。
pub(crate) fn arc_start_degrees(phase: u32) -> f32 {
    (phase % PHASE_COUNT) as f32 * STEP_DEGREES
}

/// アイコン矩形の中へリングを収めた矩形。
///
/// GDI+ の円弧は線の**中心**がパスに乗るので、線幅の半分が矩形の外へはみ出す。インセットで
/// その余地を確保する（[`AaCanvas::draw_arc`](crate::presentation::gdiplus::AaCanvas::draw_arc)
/// 側でも半幅ぶん内側へ寄せるため、ここは見た目の余白として効く）。
pub(crate) fn ring_rect(icon_rect: &RECT, dpi: u32) -> RECT {
    let inset = TAB_SPINNER_INSET * dpi as i32 / 96;
    RECT {
        left: icon_rect.left + inset,
        top: icon_rect.top + inset,
        right: icon_rect.right - inset,
        bottom: icon_rect.bottom - inset,
    }
}

/// リングの線幅（px）。
pub(crate) fn thickness(dpi: u32) -> f32 {
    (TAB_SPINNER_THICKNESS * dpi as i32 / 96).max(1) as f32
}

/// クライアント領域のアニメーションが有効か（`SPI_GETCLIENTAREAANIMATION`）。
///
/// ユーザーが「Windows でアニメーションを表示する」を切っている、または「視覚効果を減らす」を
/// 選んでいるときは false。回転を止めるだけで、スピナー自体は静止画として描く（読み込み中で
/// あることは伝える）。取得に失敗したら有効側へ倒す — 既定は有効なので、そちらのほうが
/// 期待外れになりにくい。
pub(crate) fn client_area_animation_enabled() -> bool {
    let mut enabled = windows::core::BOOL::from(true);
    let ok = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut _ as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || enabled.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_full_cycle_returns_to_the_start() {
        assert_eq!(arc_start_degrees(0), 0.0);
        assert_eq!(arc_start_degrees(PHASE_COUNT), 0.0);
        // 途中のコマは 1 回転ぶん進めても同じ角度。
        for phase in 0..PHASE_COUNT {
            assert_eq!(
                arc_start_degrees(phase),
                arc_start_degrees(phase + PHASE_COUNT)
            );
        }
    }

    /// 1 回転のあいだ角度は単調に増え、360 度を跨がない。
    #[test]
    fn the_angle_advances_within_a_single_turn() {
        let mut previous = -1.0f32;
        for phase in 0..PHASE_COUNT {
            let angle = arc_start_degrees(phase);
            assert!(angle > previous, "phase={phase} で戻った");
            assert!(angle < 360.0, "phase={phase} が 1 回転を超えた");
            previous = angle;
        }
    }

    /// コマ番号が u32 の端まで来ても剰余で畳まれる（タイマーは止まるまで数え続ける）。
    #[test]
    fn a_huge_phase_is_folded_into_one_turn() {
        let angle = arc_start_degrees(u32::MAX);
        assert!((0.0..360.0).contains(&angle));
    }

    #[test]
    fn the_ring_sits_inside_the_icon_rect() {
        let icon = RECT {
            left: 8,
            top: 8,
            right: 24,
            bottom: 24,
        };
        let ring = ring_rect(&icon, 96);
        assert_eq!(ring.left, icon.left + TAB_SPINNER_INSET);
        assert_eq!(ring.right, icon.right - TAB_SPINNER_INSET);
        assert_eq!(
            ring.right - ring.left,
            ring.bottom - ring.top,
            "正方のアイコン矩形からは正円になる"
        );
    }

    #[test]
    fn the_ring_scales_with_dpi() {
        let icon = RECT {
            left: 16,
            top: 16,
            right: 48,
            bottom: 48,
        };
        let ring = ring_rect(&icon, 192);
        assert_eq!(ring.left, 16 + TAB_SPINNER_INSET * 2);
        assert_eq!(thickness(192), (TAB_SPINNER_THICKNESS * 2) as f32);
        // 低 DPI へ丸めても線が消えない。
        assert!(thickness(96) >= 1.0);
    }
}
