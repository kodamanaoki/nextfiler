use windows::core::PCWSTR;

/// 文字列を NULL 終端の UTF-16 ベクタに変換する
pub fn to_pcwstr(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

/// 文字列を PCWSTR に変換するためのヘルパー（生存期間に注意）
pub fn as_pcwstr(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}
