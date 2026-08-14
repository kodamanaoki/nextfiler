//! Windows レジストリ読み取りの共有ラッパ（#1071）。
//!
//! 読み取り専用（`KEY_READ`）に限った薄いラッパで、`RegOpenKeyExW` / `RegQueryValueExW` を直に
//! 書くときの定型 —— UTF-16 への詰め替え、`RegCloseKey` の閉じ忘れ、「型とサイズを問い合わせて
//! から本読みする」2 段構え —— をここへ集約する。読めない・型が違う場合は一律 `None` を返し、
//! 呼び出し側は「読めなければ既定へ落とす」形で書ける（レジストリの欠落は異常ではない）。
//!
//! **値の型は必ず検査する。** レジストリの値は任意の型で登録できるため、`REG_SZ` のつもりで
//! `REG_BINARY` を UTF-16 として読むと文字化けした文字列がそのまま画面や CLSID 解決へ流れる。
//! 各 `read_*` は期待する型に合わなければ読まずに `None` を返す。
//!
//! 書き込みは扱わない。本アプリがレジストリへ書く場面が無く、`KEY_READ` に閉じておく方が
//! 事故の余地が小さいため。

use windows::Win32::System::Registry::{
    HKEY, KEY_READ, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{PCWSTR, PWSTR};

/// `HKEY` の RAII ラッパ。`Drop` で確実に閉じる（早期 return が多いので手で閉じると漏れる）。
pub struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl RegKey {
    /// `root\subkey` を読み取り専用で開く。開けなければ `None`。
    pub fn open(root: HKEY, subkey: &str) -> Option<Self> {
        let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut hkey = HKEY::default();
            RegOpenKeyExW(root, PCWSTR(w.as_ptr()), Some(0), KEY_READ, &mut hkey)
                .is_ok()
                .then_some(RegKey(hkey))
        }
    }

    /// 値の有無だけを見る（`ShellNew` の `NullFile` / `Command` は中身に意味が無い）。
    pub fn value_exists(&self, name: &str) -> bool {
        self.query(name, None).is_some()
    }

    /// `REG_SZ` / `REG_EXPAND_SZ` を文字列として読む。`name` が空文字ならキーの既定値。
    ///
    /// 前後の空白を落とし、空文字になる場合は `None`（値はあるが中身が無い状態を、呼び出し側で
    /// 「読めなかった」と同じに扱わせる）。
    pub fn read_string(&self, name: &str) -> Option<String> {
        let (ty, size) = self.query(name, None)?;
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            return None;
        }
        let mut buf = vec![0u8; size as usize + 2];
        let (_, read) = self.query(name, Some(&mut buf))?;
        let units: Vec<u16> = buf[..read as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        let s = String::from_utf16_lossy(&units[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    /// `REG_DWORD` を `u32` として読む。型か長さが合わなければ `None`。
    ///
    /// `REG_DWORD` はリトルエンディアン固定（`REG_DWORD_LITTLE_ENDIAN` と同値）なので、
    /// バイト列をそのまま `from_le_bytes` で組み立てる。
    pub fn read_dword(&self, name: &str) -> Option<u32> {
        const LEN: usize = std::mem::size_of::<u32>();
        let (ty, size) = self.query(name, None)?;
        if ty != REG_DWORD || size as usize != LEN {
            return None;
        }
        let mut buf = [0u8; LEN];
        let (_, read) = self.query(name, Some(&mut buf[..]))?;
        (read as usize == LEN).then(|| u32::from_le_bytes(buf))
    }

    /// `REG_BINARY` をバイト列として読む。
    pub fn read_binary(&self, name: &str) -> Option<Vec<u8>> {
        let (ty, size) = self.query(name, None)?;
        if ty != REG_BINARY || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let (_, read) = self.query(name, Some(&mut buf))?;
        buf.truncate(read as usize);
        Some(buf)
    }

    /// `RegQueryValueExW` の共通部分。`buf` が `None` なら型とサイズだけを問い合わせる。
    fn query(&self, name: &str, buf: Option<&mut [u8]>) -> Option<(REG_VALUE_TYPE, u32)> {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ty = REG_VALUE_TYPE::default();
        let mut size = buf.as_ref().map_or(0, |b| b.len() as u32);
        let ptr = buf.map(|b| b.as_mut_ptr());
        unsafe {
            let res = RegQueryValueExW(
                self.0,
                PCWSTR(w.as_ptr()),
                None,
                Some(&mut ty),
                ptr,
                Some(&mut size),
            );
            (res == ERROR_SUCCESS).then_some((ty, size))
        }
    }
}

/// `root\subkey` 直下のサブキー名を列挙する。開けない場合は空。
pub fn enum_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let Some(key) = RegKey::open(root, subkey) else {
        return Vec::new();
    };
    // レジストリのキー名長上限は 255 文字。終端ぶんを足して固定長で回す。
    const NAME_MAX: usize = 256;
    let mut out = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buf = [0u16; NAME_MAX];
        let mut len = NAME_MAX as u32;
        let res = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if res.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE};

    /// テストが読む先。どの Windows NT にも在るキーで、`CurrentBuild` が `REG_SZ`、
    /// `InstallDate` が `REG_DWORD`。値そのもの（ビルド番号・インストール日時）は環境依存
    /// なので主張せず、**型の扱い**だけを検証する。
    const NT_CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    #[test]
    fn open_returns_none_for_missing_key() {
        assert!(RegKey::open(HKEY_LOCAL_MACHINE, r"SOFTWARE\NoSuchKey\Nextfiler\Test").is_none());
    }

    #[test]
    fn value_exists_distinguishes_present_and_absent() {
        let key = RegKey::open(HKEY_LOCAL_MACHINE, NT_CURRENT_VERSION).expect("NT のキーは在る");
        assert!(key.value_exists("CurrentBuild"));
        assert!(!key.value_exists("NextfilerNoSuchValue"));
    }

    /// 期待する型で読めること、そして**型が違えば読まずに `None` を返す**こと。後者が無いと
    /// `REG_DWORD` の 4 バイトを UTF-16 文字列として拾うような読み方が通ってしまう。
    #[test]
    fn read_accessors_enforce_value_type() {
        let key = RegKey::open(HKEY_LOCAL_MACHINE, NT_CURRENT_VERSION).expect("NT のキーは在る");

        let build = key
            .read_string("CurrentBuild")
            .expect("REG_SZ として読める");
        assert!(!build.is_empty());
        assert_eq!(
            key.read_dword("CurrentBuild"),
            None,
            "REG_SZ を DWORD で読まない"
        );

        assert!(
            key.read_dword("InstallDate").is_some(),
            "REG_DWORD として読める"
        );
        assert_eq!(
            key.read_string("InstallDate"),
            None,
            "REG_DWORD を文字列で読まない"
        );
        assert_eq!(
            key.read_binary("CurrentBuild"),
            None,
            "REG_SZ をバイト列で読まない"
        );
    }

    /// 存在しない値は型を問わず `None`。
    #[test]
    fn missing_value_reads_as_none() {
        let key = RegKey::open(HKEY_LOCAL_MACHINE, NT_CURRENT_VERSION).expect("NT のキーは在る");
        assert_eq!(key.read_string("NextfilerNoSuchValue"), None);
        assert_eq!(key.read_dword("NextfilerNoSuchValue"), None);
        assert_eq!(key.read_binary("NextfilerNoSuchValue"), None);
    }

    /// 空の値名でキーの**既定値**が読めること。`preview_resolver` の CLSID 解決はこの規約に
    /// 乗っているため（`HKCR\.ext` の既定値 = ProgID、`shellex\{...}` の既定値 = CLSID）、
    /// ここが崩れるとプレビューハンドラーが一切引けなくなる。
    ///
    /// どの拡張子が既定値を持つかは環境依存なので特定のキーは指定せず、「HKCR の拡張子キーの
    /// うち既定値を持つものが在る」ことだけを主張する。
    #[test]
    fn read_string_reads_key_default_value() {
        let with_default = enum_subkeys(HKEY_CLASSES_ROOT, "")
            .into_iter()
            .filter(|k| k.starts_with('.'))
            .filter_map(|k| RegKey::open(HKEY_CLASSES_ROOT, &k)?.read_string(""))
            .next();
        let progid = with_default.expect("HKCR の拡張子キーに既定値(ProgID)を持つものが在る");
        assert!(!progid.is_empty());
    }

    /// 列挙は開けたキーで結果を返し、開けないキーでは空（`Err` を投げず既定へ落ちる）。
    #[test]
    fn enum_subkeys_returns_empty_for_missing_key() {
        assert!(
            !enum_subkeys(HKEY_CLASSES_ROOT, "").is_empty(),
            "HKCR 直下は非空"
        );
        assert!(enum_subkeys(HKEY_CLASSES_ROOT, "NoSuchKey\\Nextfiler\\Test").is_empty());
    }
}
