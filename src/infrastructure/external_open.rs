//! 外部アプリ／既定ブラウザーで URI を開く（#857）。
//!
//! ローカル実体を持たないクラウド上のファイルを、Office URI スキーム
//! （`ms-excel:ofe|u|…`、[`crate::domain::office_uri`]）やその Web URL で開くための
//! 最小ヘルパー。ファイルパスの実行はシェル能力（`ShellActionFileSystem`）の担当で、
//! こちらは **URI 専用**。
//!
//! Office URI が区切りに使うパイプ `|` は `ShellExecuteW` をそのまま通り、登録ハンドラー
//! （`protocolhandler.exe "%1"`）へ届く（実機で確認済み）。URI 側を細工する必要はない。

use crate::domain::error::AppError;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

/// `uri` を既定のハンドラーで開く。
///
/// `window` は所有ウィンドウ（エラーダイアログの親）。スキーム未登録
/// （＝デスクトップ Office 未インストール等）では `ShellExecuteW` が 32 以下を返すため、
/// [`AppError::ExternalOpenFailed`] にしてスキーム名を添えて返す。呼び出し側は
/// トーストで通知し、無反応にしないこと。
pub fn open_uri(uri: &str, window: Option<isize>) -> Result<(), AppError> {
    log::info!("open_uri: {uri}");

    let uri_wide: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = window.map(|w| HWND(w as *mut _));

    // SAFETY: `uri_wide` は null 終端 UTF-16 で、呼び出し中は生存している。
    //         hwnd は呼び出し元のウィンドウハンドル（None 可）。
    let result = unsafe {
        ShellExecuteW(
            hwnd,
            PCWSTR::null(),
            PCWSTR(uri_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    if result.0 as usize <= 32 {
        return Err(AppError::ExternalOpenFailed(scheme_of(uri)));
    }
    Ok(())
}

/// エラー表示用に URI からスキーム名（`ms-excel` / `https` 等）を取り出す。
/// スキームを判別できなければ URI 全体を返す（表示が空になるのを避ける）。
fn scheme_of(uri: &str) -> String {
    match uri.split_once(':') {
        Some((scheme, _)) if !scheme.is_empty() => scheme.to_string(),
        _ => uri.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_of_extracts_scheme() {
        assert_eq!(scheme_of("ms-excel:ofe|u|https://x/a.xlsx"), "ms-excel");
        assert_eq!(scheme_of("https://example.com/a.pdf"), "https");
        // スキームを持たない文字列はそのまま（表示が空にならないように）。
        assert_eq!(scheme_of("no-scheme"), "no-scheme");
        assert_eq!(scheme_of(":leading-colon"), ":leading-colon");
    }
}
