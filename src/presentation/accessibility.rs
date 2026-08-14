//! 支援技術（スクリーンリーダー）へコントロールの名前を出すための共通処理（#802）。
//!
//! Nextfiler のバー類（コマンドバー・ドライブバー・タブバー・パンくず）とビュー本体は
//! すべて自前描画の独自ウィンドウクラスで、生成時のウィンドウテキストが空だった。MSAA/UIA は
//! 名前を持たないクライアント領域を「名前なしのウィンドウ」としか報告できないため、ナレーターは
//! フォーカスがどこへ移ったかを言えなかった。
//!
//! 名前の載せ方は 2 通りあり、**ウィンドウテキストを画面に描くかどうか**で使い分ける。
//!
//! - [`set_accessible_name`]: 自前描画のコントロール向け。`SetWindowTextW` を呼ぶだけ。これらの
//!   ウィンドウプロシージャはウィンドウテキストを一切描画しないので、見た目は変わらず名前だけが
//!   載る。`DefWindowProcW` が返す標準クライアントオブジェクトがそのまま名前として返す。
//! - [`annotate_accessible_name`]: **標準コントロール向け**。アドレスバーの `COMBOBOX` のように
//!   ウィンドウテキストが可視の内容そのものである場合、`SetWindowTextW` は表示を壊す。動的
//!   アノテーション（`IAccPropServices`）で、表示に触れず名前プロパティだけを上書きする。
//!
//! 通常のダイアログは対象外。`ControlBuilder` が STATIC ラベル → 入力欄の順に生成しており、
//! 「直前の兄弟 STATIC を名前にする」という MSAA 既定の対応付けが既に成立している。
//!
//! 帯に**名前**を付けるのがここ、帯の中の**項目**を公開するのが [`bar`]（#1222）。

pub mod bar;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{CAccPropServices, IAccPropServices, Name_Property_GUID};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, GetWindowTextLengthW, GetWindowTextW, OBJID_CLIENT, SetWindowTextW,
};
use windows::core::{HSTRING, PCWSTR};

/// 自前描画のコントロールへアクセシブル名を載せる。
///
/// ウィンドウテキストを描画しないウィンドウクラス専用。描画するクラスに使うと表示が変わる
/// （その場合は [`annotate_accessible_name`]）。
pub fn set_accessible_name(hwnd: HWND, name: &str) {
    let text = HSTRING::from(name);
    unsafe {
        let _ = SetWindowTextW(hwnd, &text);
    }
}

/// [`set_accessible_name`] で載せた名前を読み戻す。
///
/// 自前のプロバイダー（MSAA / UIA）がコンテナ自身の名前を返すときに使う。名前の載せ方と読み方を
/// 同じ場所に置くことで、載せ方を変えたときに読む側が取り残されないようにする。
/// [`annotate_accessible_name`] で付けた名前はウィンドウテキストではないので、こちらでは読めない。
pub fn accessible_name(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

/// 標準コントロールのアクセシブル名を、表示テキストに触れずに上書きする。
///
/// `IAccPropServices` の動的アノテーションは、指定した HWND のクライアントオブジェクトに対して
/// 名前プロパティだけを差し替える。ウィンドウテキストが可視の内容（アドレスバーの現在パス等）で
/// あるコントロールに、ラベル用の STATIC を増やさずに名前を与えるための唯一の手段。
///
/// COM 初期化済みの UI スレッドから呼ぶ前提。サービスの生成に失敗しても名前が付かないだけなので、
/// 呼び出し側の処理は続行できるよう `bool` で成否だけ返す。
pub fn annotate_accessible_name(hwnd: HWND, name: &str) -> bool {
    let text = HSTRING::from(name);
    unsafe {
        let services: IAccPropServices =
            match CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER) {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("IAccPropServices の生成に失敗しました: {e:?}");
                    return false;
                }
            };
        services
            .SetHwndPropStr(
                hwnd,
                OBJID_CLIENT.0 as u32,
                CHILDID_SELF,
                Name_Property_GUID,
                PCWSTR(text.as_ptr()),
            )
            .inspect_err(|e| log::warn!("アクセシブル名のアノテーションに失敗しました: {e:?}"))
            .is_ok()
    }
}
