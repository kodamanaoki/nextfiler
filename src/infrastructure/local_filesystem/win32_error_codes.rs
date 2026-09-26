/// SEVERITY_ERROR | FACILITY_ITF — シェル操作キャンセル
pub const HRESULT_SHELL_CANCELLED: u32 = 0x80270000;
/// ERROR_CANCELLED をHRESULTでラップした値
pub const HRESULT_USER_CANCELLED: u32 = 0x800704C7;

/// `IFileOperationProgressSink` の Post イベントが握る、共有違反・アクセス拒否の
/// 転送元・転送先を示す `COPYENGINE_E_*`（#1348）。[`crate::infrastructure::restart_manager`]
/// と [`crate::infrastructure::local_filesystem::transfer`] の両方が同じ意味で使うので、
/// ここへ 1 か所だけ置く（重複すると片方だけ直しても検査が緑になる）。
pub const COPYENGINE_E_SHARING_VIOLATION_SRC: u32 = 0x8027_0027;
pub const COPYENGINE_E_SHARING_VIOLATION_DEST: u32 = 0x8027_0028;
pub const COPYENGINE_E_ACCESS_DENIED_SRC: u32 = 0x8027_0021;
pub const COPYENGINE_E_ACCESS_DENIED_DEST: u32 = 0x8027_0022;

/// HRESULTがユーザーによるキャンセル操作を示すか判定する
pub fn is_cancelled(code: u32) -> bool {
    code == HRESULT_SHELL_CANCELLED || code == HRESULT_USER_CANCELLED
}

/// `IFileOperationProgressSink` の Post イベント 1 件が語る、その項目の顛末（#1904）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostItemVerdict {
    /// 宛先へ届いた。
    Transferred,
    /// **届かなかったが、失敗ではない**——シェルが方針どおり飛ばした（`COPYENGINE_S_*`）。
    Skipped,
    /// 失敗した。
    Failed,
    /// まだ決まっていない。`COPYENGINE_S_PENDING`（エラー UI が出ている最中など）で、
    /// **同じ項目にもう 1 件イベントが続く**（実測。`transfer_outcome_probe`）。
    Pending,
}

/// `COPYENGINE_S_PENDING`。**成功コードなのに何も終わっていない**ので独立して見る。
const COPYENGINE_S_PENDING: u32 = 0x0027_000B;

/// Post イベントの `(hr, 実宛先が付いてきたか)` から、その項目の顛末を判定する（#1904）。
///
/// # なぜ定数表と照合しないのか
///
/// `COPYENGINE_S_*` は 13 個、`COPYENGINE_E_*` は 77 個ある（`windows` 0.62.2 の定義数）。
/// 列挙して当てにいくと、**表に無いコードが来た日に黙って誤分類する**——スキップの新しい
/// 綴りが「運べた」側へ落ちれば、運ばれなかった項目が一覧から消える。判定材料は
/// 2 つで足りる:
///
/// - **重大度**: `hr` が失敗なら失敗。
/// - **実宛先の有無**: `hr` が成功でも `psinewlycreated` が来ないなら、宛先には何も無い。
///
/// 実測（`transfer_outcome_probe`。日本語 Windows 11）:
///
/// | 事象 | `hr` | 定数名 | 実宛先 |
/// | --- | --- | --- | --- |
/// | 成功 | `0x00000000` | `S_OK` | あり |
/// | `FOFX_KEEPNEWERFILE` で既存が新しい | `0x00270005` | `COPYENGINE_S_USER_IGNORED` | 無し |
/// | 宛先が排他ロック | `0x80270028` | `COPYENGINE_E_SHARING_VIOLATION_DEST` | 無し |
/// | エラー UI 表示中 | `0x0027000B` | `COPYENGINE_S_PENDING` | 無し |
///
/// **キャンセルは失敗として返す。** 呼び出し側が [`is_cancelled`] で別扱いにできるよう、
/// ここでは「届かなかった」ことだけを言う。
pub fn classify_post_item(hr: u32, has_dest: bool) -> PostItemVerdict {
    if hr == COPYENGINE_S_PENDING {
        return PostItemVerdict::Pending;
    }
    // 重大度ビット。`HRESULT` の最上位が立っていれば失敗。
    if hr & 0x8000_0000 != 0 {
        return PostItemVerdict::Failed;
    }
    if has_dest {
        PostItemVerdict::Transferred
    } else {
        PostItemVerdict::Skipped
    }
}

/// [`windows::core::Error`] から Win32 のエラーコード（`GetLastError` 相当）を取り出す。
/// `HRESULT_FROM_WIN32` の形（`0x8007xxxx`）でなければ [`None`]。
///
/// **`Error::code()` が返すのは HRESULT であって Win32 のエラーコードではない。** windows-rs の
/// API 失敗は `Error::from_win32` ＝ `HRESULT_FROM_WIN32(GetLastError())` を通るので、
/// [`ERROR_PATH_NOT_FOUND`](windows::Win32::Foundation::ERROR_PATH_NOT_FOUND) は `3` ではなく
/// `0x80070003` として届く。`code().0 as u32` を `3` と比べる書き方は**永久に偽**になり、
/// 分岐が丸ごと死んだまま検査も通ってしまう（#1673。生 HRESULT が
/// `os error -2147024893` として利用者のモーダルに出た）。
///
/// 取り出しをこの 1 本に集約しているのは、同じ判定を複数箇所に割ると**片方だけ直しても
/// 検査が緑になる**ため。[`windows::core::Error`] を受け取る形にしてあるので、呼び出し側が
/// HRESULT を素のまま比較する余地が残らない。
pub fn win32_code(error: &windows::core::Error) -> Option<u32> {
    let hresult = error.code().0 as u32;
    if hresult & 0xFFFF_0000 == 0x8007_0000 {
        Some(hresult & 0xFFFF)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    };
    use windows::core::HRESULT;

    /// `u32` の HRESULT からエラーを組む。`HRESULT` は `i32` なのでテスト側の見た目を
    /// 実際の値（`0x80070003`）に寄せるためのもの。
    fn error_from(hresult: u32) -> windows::core::Error {
        windows::core::Error::from_hresult(HRESULT(hresult as i32))
    }

    #[test]
    fn test_is_cancelled_shell_cancelled() {
        assert!(is_cancelled(HRESULT_SHELL_CANCELLED));
    }

    #[test]
    fn test_is_cancelled_user_cancelled() {
        assert!(is_cancelled(HRESULT_USER_CANCELLED));
    }

    #[test]
    fn test_is_cancelled_returns_false_for_other_codes() {
        assert!(!is_cancelled(0x00000000)); // S_OK
        assert!(!is_cancelled(0x80004005)); // E_FAIL
        assert!(!is_cancelled(0x80070005)); // E_ACCESSDENIED
    }

    /// HRESULT でラップされた Win32 エラーから下位コードが取れること。
    #[test]
    fn win32_code_unwraps_hresult_from_win32() {
        assert_eq!(
            win32_code(&error_from(0x80070003)),
            Some(ERROR_PATH_NOT_FOUND.0)
        );
        assert_eq!(
            win32_code(&error_from(0x80070002)),
            Some(ERROR_FILE_NOT_FOUND.0)
        );
        assert_eq!(
            win32_code(&error_from(0x80070005)),
            Some(ERROR_ACCESS_DENIED.0)
        );
    }

    /// **生の Win32 エラーコードを HRESULT として渡しても当たらない。** この非該当こそが
    /// #1673 の穴で、`err_code == 3` と書いていた側は逆に「`0x80070003` が当たらない」形で
    /// 死んでいた。両方向を測っておかないと、どちらかの向きに戻す変異が緑で通る。
    #[test]
    fn win32_code_rejects_bare_win32_codes() {
        assert_eq!(win32_code(&error_from(ERROR_PATH_NOT_FOUND.0)), None);
        assert_eq!(win32_code(&error_from(ERROR_FILE_NOT_FOUND.0)), None);
    }

    /// FACILITY_WIN32 以外の HRESULT は Win32 コードを持たない。`0x80270000`
    /// （FACILITY_ITF のシェルキャンセル）を `0x0000` として扱うと、キャンセルが
    /// `ERROR_SUCCESS` に化ける。
    #[test]
    fn win32_code_is_none_for_other_facilities() {
        assert_eq!(win32_code(&error_from(0x80004005)), None); // E_FAIL
        assert_eq!(win32_code(&error_from(HRESULT_SHELL_CANCELLED)), None);
    }

    // ─── Post イベントの顛末（#1904）──────────────────────────────────────

    /// 実測した 4 つの組み合わせをそのまま固定する。**値は
    /// `transfer_outcome_probe` が実機で採ったもの**で、`windows` 0.62.2 の定数表と
    /// 突き合わせて名前を確定してある。
    #[test]
    fn classify_post_item_matches_the_measured_codes() {
        // 成功（S_OK ＋ 実宛先あり）。
        assert_eq!(
            classify_post_item(0x0000_0000, true),
            PostItemVerdict::Transferred
        );
        // COPYENGINE_S_USER_IGNORED。FOFX_KEEPNEWERFILE で既存が新しかった項目。
        assert_eq!(
            classify_post_item(0x0027_0005, false),
            PostItemVerdict::Skipped
        );
        // COPYENGINE_E_SHARING_VIOLATION_DEST。宛先が排他ロックされていた項目。
        assert_eq!(
            classify_post_item(0x8027_0028, false),
            PostItemVerdict::Failed
        );
        // COPYENGINE_S_PENDING。エラー UI が出ている最中で、まだ何も決まっていない。
        assert_eq!(
            classify_post_item(0x0027_000B, false),
            PostItemVerdict::Pending
        );
    }

    /// **成功コードでも実宛先が無ければ「運ばれていない」。** ここが `hr.is_err()` だけで
    /// 判定していた現行の穴で、`COPYENGINE_S_USER_IGNORED`（成功コード）のスキップが
    /// 「運べた」側へ落ち、一覧から丸ごと消えていた。
    #[test]
    fn a_success_code_without_a_destination_is_not_a_transfer() {
        for hr in [
            0x0000_0000, // S_OK
            0x0027_0001, // COPYENGINE_S_YES
            0x0027_0003, // COPYENGINE_S_NOT_HANDLED
            0x0027_0005, // COPYENGINE_S_USER_IGNORED
            0x0027_000A, // COPYENGINE_S_ALREADY_DONE
        ] {
            assert_eq!(
                classify_post_item(hr, false),
                PostItemVerdict::Skipped,
                "実宛先が無い成功コード 0x{hr:08X} はスキップであること"
            );
        }
    }

    /// **失敗は実宛先の有無で揺れない。** 失敗側を `has_dest` で分岐させる変異を入れると、
    /// エラーなのに宛先が付いてきた項目（部分的に書けたファイル）が「運べた」に化ける。
    #[test]
    fn a_failure_stays_a_failure_even_with_a_destination() {
        for hr in [
            0x8027_0000_u32, // COPYENGINE_E_USER_CANCELLED
            0x8027_0021,     // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0028,     // COPYENGINE_E_SHARING_VIOLATION_DEST
            0x8000_4005,     // E_FAIL（COPYENGINE 以外の失敗も同じ扱い）
        ] {
            assert_eq!(classify_post_item(hr, true), PostItemVerdict::Failed);
            assert_eq!(classify_post_item(hr, false), PostItemVerdict::Failed);
        }
    }

    /// `COPYENGINE_S_PENDING` を素の成功コードとして扱うと、**保留のイベントで確定して
    /// しまう**——同じ項目に続く本当の結末（実測ではこの後に `COPYENGINE_E_USER_CANCELLED`
    /// が来た）を見ないまま「スキップ」で一覧に載る。実宛先の有無に関わらず保留。
    #[test]
    fn pending_is_not_folded_into_skipped() {
        assert_eq!(
            classify_post_item(COPYENGINE_S_PENDING, false),
            PostItemVerdict::Pending
        );
        assert_eq!(
            classify_post_item(COPYENGINE_S_PENDING, true),
            PostItemVerdict::Pending
        );
    }
}
