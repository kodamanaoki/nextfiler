use crate::domain::error::AppError;

/// Windows のファイル名バリデーションルールに基づき、ファイル名を検証します。
pub fn validate_file_name(name: &str) -> Result<(), AppError> {
    // 1. 空文字列チェック
    if name.is_empty() {
        return Err(AppError::InvalidFileName(
            "File name cannot be empty".to_string(),
        ));
    }

    // 2. 禁止文字チェック: \ / : * ? " < > |
    let forbidden_chars = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    if name.chars().any(|c| forbidden_chars.contains(&c)) {
        return Err(AppError::InvalidFileName(format!(
            "File name contains forbidden characters: {}",
            name
        )));
    }

    // 3. 制御文字チェック (0x00-0x1F)
    if name.chars().any(|c| (c as u32) < 0x20) {
        return Err(AppError::InvalidFileName(format!(
            "File name contains control characters: {}",
            name
        )));
    }

    // 4. 末尾のスペースとドットのチェック
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(AppError::InvalidFileName(format!(
            "File name cannot end with a space or a dot: {}",
            name
        )));
    }

    // 5. システム予約名のチェック (CON, PRN, AUX, NUL, COM1-9, LPT1-9)
    // 名前が予約名そのもの、または「予約名 + .拡張子」である場合に弾く
    let reserved_names = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    // ファイル名（またはディレクトリ名）から、最初のドットより前を取得
    let stem = if let Some(dot_pos) = name.find('.') {
        name[..dot_pos].trim_end()
    } else {
        name.trim_end()
    };

    if reserved_names.iter().any(|&r| stem.eq_ignore_ascii_case(r)) {
        return Err(AppError::InvalidFileName(format!(
            "File name is a reserved system name: {}",
            name
        )));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_file_names() {
        assert!(validate_file_name("test.txt").is_ok());
        assert!(validate_file_name("新しいファイル.rs").is_ok());
        assert!(validate_file_name("file-123_abc").is_ok());
        assert!(validate_file_name("...test").is_ok()); // 先頭のドットはOK
    }

    #[test]
    fn test_empty_file_name() {
        assert!(validate_file_name("").is_err());
    }

    #[test]
    fn test_forbidden_characters() {
        assert!(validate_file_name("test/file").is_err());
        assert!(validate_file_name("test\\file").is_err());
        assert!(validate_file_name("test:file").is_err());
        assert!(validate_file_name("test*file").is_err());
        assert!(validate_file_name("test?file").is_err());
        assert!(validate_file_name("test\"file").is_err());
        assert!(validate_file_name("test<file").is_err());
        assert!(validate_file_name("test>file").is_err());
        assert!(validate_file_name("test|file").is_err());
    }

    #[test]
    fn test_control_characters() {
        assert!(validate_file_name("test\x01file").is_err());
        assert!(validate_file_name("test\x1Ffile").is_err());
    }

    #[test]
    fn test_trailing_space_or_dot() {
        assert!(validate_file_name("test ").is_err());
        assert!(validate_file_name("test.").is_err());
    }

    #[test]
    fn test_reserved_names() {
        assert!(validate_file_name("CON").is_err());
        assert!(validate_file_name("con").is_err());
        assert!(validate_file_name("AUX.txt").is_err());
        assert!(validate_file_name("COM1").is_err());
        assert!(validate_file_name("LPT9.bak").is_err());

        // 予約名を含むが予約名そのものではない場合はOK
        assert!(validate_file_name("CONTACT").is_ok());

        // 拡張子付きや末尾スペース付きの予約名
        assert!(validate_file_name("CON.txt").is_err());
        assert!(validate_file_name("con.bak").is_err());
        assert!(validate_file_name("CON ").is_err());
        assert!(validate_file_name("CON.").is_err());
        assert!(validate_file_name("AUX .txt").is_err());
    }
}
