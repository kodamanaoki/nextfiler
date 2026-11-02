use windows::core::PCWSTR;

/// Converts a string into a NUL-terminated UTF-16 vector
pub fn to_pcwstr(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

/// A helper for converting a string into a PCWSTR (mind the lifetime)
pub fn as_pcwstr(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}
