//! `CreateFileW` が返したハンドルを、スコープを抜けるどの経路でも必ず `CloseHandle` する
//! RAII 包み（#2182）。
//!
//! `authenticode.rs` の `FileHandle` と `zone_identifier.rs` の `OwnedHandle` に同じ形が
//! 重複していたものを 1 つに寄せた。**今後 `CreateFileW` を直に呼ぶ箇所で寿命を型に預ける
//! ときはここを使う**（手動 `CloseHandle` を残している既存箇所は挙動不変のため据え置き）。
//!
//! # 前提
//!
//! - 受け取るのは **`CreateFileW` の `Result` を `?` / `.ok()?` で通した有効なハンドル**だけ。
//!   `windows` クレートの `CreateFileW` は `INVALID_HANDLE_VALUE` を `Err` に写して返すので、
//!   `Ok` 側を渡す限り無効値はここへ来ない（[`OwnedHandle::new`] の `debug_assert!` はその
//!   前提を検査用ビルドで固定するもので、実行時の防御ではない）。
//! - 対象は `CloseHandle` で閉じるハンドルに限る。`CryptCATAdminAcquireContext2` のように
//!   専用の解放 API を持つものは各モジュールの包み（`CatAdminHandle` 等）のまま。
//! - `std::os::windows::io::OwnedHandle` を使わないのは、`windows::Win32::Foundation::HANDLE`
//!   との相互変換（`from_raw_handle` の unsafe と呼び出しごとの `HANDLE(h.as_raw_handle())`）
//!   が利用側に散るため。ここでは `HANDLE` をそのまま出し入れする。

use windows::Win32::Foundation::{CloseHandle, HANDLE};

/// 自分で開いた有効なハンドル。`Drop` で `CloseHandle` する。
pub struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// `CreateFileW` の `Ok` 側を包む。無効値（NULL / `INVALID_HANDLE_VALUE`）は前提違反。
    pub fn new(handle: HANDLE) -> Self {
        debug_assert!(
            !handle.is_invalid(),
            "OwnedHandle には有効なハンドルだけを渡す"
        );
        Self(handle)
    }

    /// Win32 API へ渡す生のハンドル。所有権は移らない（呼び出し側で閉じない）。
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: 保持しているのは自分で開いた有効なハンドルで、以後どの経路でも使わない。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::win32_path;
    use windows::Win32::Foundation::{ERROR_SHARING_VIOLATION, GENERIC_READ};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING,
    };
    use windows::core::PCWSTR;

    /// `path` を共有なし（`FILE_SHARE_MODE(0)`）で開く。既に誰かが開いていれば
    /// `ERROR_SHARING_VIOLATION` で失敗する——これを「ハンドルが閉じたか」の観測に使う。
    fn open_exclusive(wide: &[u16]) -> windows::core::Result<HANDLE> {
        // SAFETY: `wide` は NUL 終端 UTF-16 として呼び出し中は生存する。
        unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
    }

    /// `Drop` が `CloseHandle` を呼ぶことを、共有違反の有無で観測する。`Drop` から
    /// `CloseHandle` を消す変異では 2 回目の排他オープンが共有違反のまま失敗する。
    #[test]
    fn drop_closes_the_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("held.txt");
        std::fs::write(&path, b"x").unwrap();
        let wide = win32_path::existing_item_wide(&path);

        let held = OwnedHandle::new(open_exclusive(&wide).unwrap());
        let while_held = open_exclusive(&wide).expect_err("排他で保持中は 2 回目が失敗する");
        assert_eq!(while_held.code(), ERROR_SHARING_VIOLATION.to_hresult());

        drop(held);
        let after_drop = open_exclusive(&wide).expect("Drop で閉じた後は開き直せる");
        drop(OwnedHandle::new(after_drop));
    }
}
