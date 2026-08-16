//! ファイル名の検証（#1706 で「作成時」と「既存項目」に分けた）。
//!
//! # 2 つの検証は目的が違う
//!
//! - [`validate_new_file_name`][]: **利用者がこれから作る名前**。Windows が扱いづらい名前
//!   （末尾ピリオド / スペース・予約デバイス名）は、打ち間違いの可能性が高いので弾く。
//! - [`validate_existing_path_component`][]: **既に在る項目**を照会・操作するときのパス。
//!   ディスク上に実在する以上、名前の形を理由に弾いてはいけない——弾くと一覧に見えている
//!   項目が照会も操作もできなくなる（#1706 の症状そのもの）。
//!
//! 分けないと「異常名を作らせない」と「異常名を救済する」が同じ 1 つの関数の中で衝突する。

use crate::domain::error::AppError;
use std::path::Path;

/// 既に在る項目のパス成分として通してよいか（#1706）。
///
/// 見るのは**その名前が Win32 のパスとして成立しない**ものだけ——空・禁止文字・制御文字。
/// 末尾ピリオド / スペースと予約デバイス名は、実在する以上ここでは通す
/// （操作側が [`crate::infrastructure::win32_path::is_shell_addressable`] で経路を選ぶ）。
pub fn validate_existing_path_component(name: &str) -> Result<(), AppError> {
    validate_path_syntax(name)
}

/// Win32 のパス成分として成立しない形を弾く（両方の検証の共通部分）。
fn validate_path_syntax(name: &str) -> Result<(), AppError> {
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

    Ok(())
}

/// これから作る名前として妥当か（作成・リネーム先・複製先・書き込み先ディレクトリ）。
///
/// 実在する異常名を**操作する**ときにこれを使ってはいけない（#1706）。用途の違いは
/// モジュールのドキュメントを参照。
pub fn validate_new_file_name(name: &str) -> Result<(), AppError> {
    validate_path_syntax(name)?;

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

/// ディレクトリパスを検証します（再帰的な作成を許可するため \ と / を許可します）。
pub fn validate_dir_path(path_str: &str) -> Result<(), AppError> {
    // 1. 空文字列チェック
    if path_str.is_empty() {
        return Err(AppError::InvalidFileName(
            "Directory path cannot be empty".to_string(),
        ));
    }

    // 2. 制御文字チェック (0x00-0x1F)
    if path_str.chars().any(|c| (c as u32) < 0x20) {
        return Err(AppError::InvalidFileName(format!(
            "Directory path contains control characters: {}",
            path_str
        )));
    }

    // 3. スラッシュ (/) は禁止（バックスラッシュ \ のみを想定）
    if path_str.contains('/') {
        return Err(AppError::InvalidFileName(format!(
            "Directory path cannot contain forward slashes (/): {}",
            path_str
        )));
    }

    // 4. 各コンポーネントのバリデーション
    let path = Path::new(path_str);
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) => {
                let name_str = name.to_string_lossy();
                validate_new_file_name(&name_str).map_err(|e| {
                    if let AppError::InvalidFileName(msg) = e {
                        AppError::InvalidFileName(format!(
                            "Invalid component in path '{}': {}",
                            name_str, msg
                        ))
                    } else {
                        e
                    }
                })?;
            }
            std::path::Component::Prefix(_)
            | std::path::Component::RootDir
            | std::path::Component::CurDir
            | std::path::Component::ParentDir => {
                // ドライブレター(C:)、ルート(\)、カレント(.)、親(..)は、
                // コンポーネント単体としてのバリデーション（validate_file_name）からは除外する
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_file_names() {
        assert!(validate_new_file_name("test.txt").is_ok());
        assert!(validate_new_file_name("新しいファイル.rs").is_ok());
        assert!(validate_new_file_name("file-123_abc").is_ok());
        assert!(validate_new_file_name("...test").is_ok()); // 先頭のドットはOK
    }

    #[test]
    fn test_empty_file_name() {
        assert!(validate_new_file_name("").is_err());
    }

    #[test]
    fn test_forbidden_characters() {
        assert!(validate_new_file_name("test/file").is_err());
        assert!(validate_new_file_name("test\\file").is_err());
        assert!(validate_new_file_name("test:file").is_err());
        assert!(validate_new_file_name("test*file").is_err());
        assert!(validate_new_file_name("test?file").is_err());
        assert!(validate_new_file_name("test\"file").is_err());
        assert!(validate_new_file_name("test<file").is_err());
        assert!(validate_new_file_name("test>file").is_err());
        assert!(validate_new_file_name("test|file").is_err());
    }

    #[test]
    fn test_control_characters() {
        assert!(validate_new_file_name("test\x01file").is_err());
        assert!(validate_new_file_name("test\x1Ffile").is_err());
    }

    #[test]
    fn test_trailing_space_or_dot() {
        assert!(validate_new_file_name("test ").is_err());
        assert!(validate_new_file_name("test.").is_err());
    }

    #[test]
    fn test_reserved_names() {
        assert!(validate_new_file_name("CON").is_err());
        assert!(validate_new_file_name("con").is_err());
        assert!(validate_new_file_name("AUX.txt").is_err());
        assert!(validate_new_file_name("COM1").is_err());
        assert!(validate_new_file_name("LPT9.bak").is_err());

        // 予約名を含むが予約名そのものではない場合はOK
        assert!(validate_new_file_name("CONTACT").is_ok());

        assert!(validate_new_file_name("CON ").is_err());
        assert!(validate_new_file_name("CON.").is_err());
        assert!(validate_new_file_name("AUX .txt").is_err());
    }

    /// 既存項目の検証は**名前の形を理由に弾かない**（#1706）。
    ///
    /// ここが `validate_new_file_name` と同じだと、ディスク上に実在して一覧にも出ている項目が
    /// 照会（`get_item`）も一覧（`list_directory`）もできなくなる——救済しようとしている症状
    /// そのものを検証で作ってしまう。
    #[test]
    fn existing_components_allow_abnormal_names() {
        for name in [
            "dot.", "space ", "CON", "con", "AUX", "COM1", "CON.", "CON ",
        ] {
            assert!(
                validate_existing_path_component(name).is_ok(),
                "{name:?} は既存項目として通ること"
            );
            assert!(
                validate_new_file_name(name).is_err(),
                "{name:?} は新規作成では引き続き弾くこと"
            );
        }
    }

    /// パスとして成立しない形は**どちらの検証でも**弾く。
    #[test]
    fn existing_components_still_reject_impossible_names() {
        for name in [
            "", "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\x01b",
        ] {
            assert!(
                validate_existing_path_component(name).is_err(),
                "{name:?} はパスとして成立しないので弾くこと"
            );
        }
    }

    #[test]
    fn test_validate_dir_path() {
        // 有効な再帰パス（バックスラッシュのみ）
        assert!(validate_dir_path("a\\b\\c").is_ok());
        assert!(validate_dir_path("dir1\\dir2\\dir3").is_ok());
        assert!(validate_dir_path("new folder\\sub").is_ok());

        // スラッシュは無効
        assert!(validate_dir_path("a/b/c").is_err());
        assert!(validate_dir_path("dir/name").is_err());

        // 無効な文字
        assert!(validate_dir_path("dir:name").is_err());
        assert!(validate_dir_path("dir*name").is_err());

        // コンポーネントが予約名
        assert!(validate_dir_path("dir\\CON\\sub").is_err());

        // 末尾のドット/スペース
        assert!(validate_dir_path("dir\\sub \\end").is_err());
        assert!(validate_dir_path("dir\\sub.\\end").is_err());
    }
}
