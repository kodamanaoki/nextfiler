//! File name validation (#1706 split it into "at creation" and "existing item").
//!
//! # The two validations have different purposes
//!
//! - [`validate_new_file_name`][]: **a name the user is about to create**. Names that Windows
//!   handles poorly (a trailing period / space, a reserved device name) are likely typos, so they
//!   are rejected.
//! - [`validate_existing_path_component`][]: the path used to query or operate on an **item that
//!   already exists**. Since it really exists on disk, it must not be rejected because of the
//!   shape of its name — rejecting it would make an item visible in the list impossible to query
//!   or operate on (the very symptom of #1706).
//!
//! Without the split, "do not let abnormal names be created" and "rescue abnormal names" would
//! collide inside one function.

use crate::domain::error::{AppError, ErrorDetail};
use std::path::Path;

/// Whether the name may pass as a path component of an item that already exists (#1706).
///
/// Only names that **do not hold together as a Win32 path** are checked — empty, forbidden
/// characters, control characters. A trailing period / space and a reserved device name pass here
/// because the item really exists (the operation side picks the route with
/// [`crate::infrastructure::win32_path::is_shell_addressable`]).
pub fn validate_existing_path_component(name: &str) -> Result<(), AppError> {
    validate_path_syntax(name)
}

/// Rejects shapes that do not hold together as a Win32 path component (the part common to both
/// validations).
fn validate_path_syntax(name: &str) -> Result<(), AppError> {
    // 1. Empty string check
    if name.is_empty() {
        return Err(AppError::InvalidFileName(ErrorDetail::key(
            "error-detail-name-empty",
        )));
    }

    // 2. Forbidden character check: \ / : * ? " < > |
    let forbidden_chars = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    if name.chars().any(|c| forbidden_chars.contains(&c)) {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-name-forbidden-chars",
            vec![("name", name.to_string())],
        )));
    }

    // 3. Control character check (0x00-0x1F)
    if name.chars().any(|c| (c as u32) < 0x20) {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-name-control-chars",
            vec![("name", name.to_string())],
        )));
    }

    Ok(())
}

/// Whether the name is valid as a name about to be created (creation, rename target, copy target,
/// write target directory).
///
/// Do not use this when **operating on** an abnormal name that really exists (#1706). For the
/// difference in use, see the module documentation.
pub fn validate_new_file_name(name: &str) -> Result<(), AppError> {
    validate_path_syntax(name)?;

    // 4. Trailing space and dot check
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-name-trailing",
            vec![("name", name.to_string())],
        )));
    }

    // 5. System reserved name check (CON, PRN, AUX, NUL, CONIN$, CONOUT$, COM1-9 / LPT1-9 including
    //    the superscript digits)
    //
    // **The decision lives in one place, `domain::file_name`** (#1479 review P2). While the list
    // was kept here, the names that NextFiler builds (the folded name of a flatten copy) went
    // through a separate route that skipped this check, so spellings that the generating side
    // lets through but this check rejects could be produced (`CON.txt` when the separator is `.`).
    if crate::domain::file_name::is_reserved_device_name(name) {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-name-reserved",
            vec![("name", name.to_string())],
        )));
    }

    Ok(())
}

/// Validates a directory path (`\` and `/` are allowed so that recursive creation is permitted).
pub fn validate_dir_path(path_str: &str) -> Result<(), AppError> {
    // 1. Empty string check
    if path_str.is_empty() {
        return Err(AppError::InvalidFileName(ErrorDetail::key(
            "error-detail-folder-path-empty",
        )));
    }

    // 2. Control character check (0x00-0x1F)
    if path_str.chars().any(|c| (c as u32) < 0x20) {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-folder-path-control-chars",
            vec![("path", path_str.to_string())],
        )));
    }

    // 3. Slash (/) is forbidden (only the backslash \ is expected)
    if path_str.contains('/') {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-folder-path-slash",
            vec![("path", path_str.to_string())],
        )));
    }

    // 4. Validation of each component
    let path = Path::new(path_str);
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) => {
                let name_str = name.to_string_lossy();
                validate_new_file_name(&name_str).map_err(|e| {
                    if let AppError::InvalidFileName(msg) = e {
                        let args = vec![("part", name_str.to_string().into()), ("reason", msg)];
                        AppError::InvalidFileName(ErrorDetail::Localized {
                            key: "error-detail-folder-path-component",
                            args,
                        })
                    } else {
                        e
                    }
                })?;
            }
            std::path::Component::Prefix(_)
            | std::path::Component::RootDir
            | std::path::Component::CurDir
            | std::path::Component::ParentDir => {
                // The drive letter (C:), root (\), current (.) and parent (..) are excluded from
                // the validation of a single component (validate_file_name)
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
        assert!(validate_new_file_name("...test").is_ok()); // a leading dot is OK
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
        // Console and superscript-digit device names go through the same rule (#3252)
        assert!(validate_new_file_name("CONIN$.txt").is_err());
        assert!(validate_new_file_name("COM¹.txt").is_err());
        assert!(validate_new_file_name("COM0.txt").is_ok());

        // A name that contains a reserved name but is not one itself is OK
        assert!(validate_new_file_name("CONTACT").is_ok());

        assert!(validate_new_file_name("CON ").is_err());
        assert!(validate_new_file_name("CON.").is_err());
        assert!(validate_new_file_name("AUX .txt").is_err());
    }

    /// The validation of an existing item **does not reject because of the shape of the name**
    /// (#1706).
    ///
    /// If this were the same as `validate_new_file_name`, an item that really exists on disk and
    /// is shown in the list could be neither queried (`get_item`) nor listed (`list_directory`) —
    /// the validation would create the very symptom we are trying to rescue.
    #[test]
    fn existing_components_allow_abnormal_names() {
        for name in [
            "dot.", "space ", "CON", "con", "AUX", "COM1", "CON.", "CON ",
        ] {
            assert!(
                validate_existing_path_component(name).is_ok(),
                "{name:?} must pass as an existing item"
            );
            assert!(
                validate_new_file_name(name).is_err(),
                "{name:?} must still be rejected for new creation"
            );
        }
    }

    /// Shapes that do not hold together as a path are rejected by **both validations**.
    #[test]
    fn existing_components_still_reject_impossible_names() {
        for name in [
            "", "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\x01b",
        ] {
            assert!(
                validate_existing_path_component(name).is_err(),
                "{name:?} does not hold together as a path, so it must be rejected"
            );
        }
    }

    #[test]
    fn test_validate_dir_path() {
        // Valid recursive paths (backslashes only)
        assert!(validate_dir_path("a\\b\\c").is_ok());
        assert!(validate_dir_path("dir1\\dir2\\dir3").is_ok());
        assert!(validate_dir_path("new folder\\sub").is_ok());

        // Slashes are invalid
        assert!(validate_dir_path("a/b/c").is_err());
        assert!(validate_dir_path("dir/name").is_err());

        // Invalid characters
        assert!(validate_dir_path("dir:name").is_err());
        assert!(validate_dir_path("dir*name").is_err());

        // A component is a reserved name
        assert!(validate_dir_path("dir\\CON\\sub").is_err());

        // Trailing dot / space
        assert!(validate_dir_path("dir\\sub \\end").is_err());
        assert!(validate_dir_path("dir\\sub.\\end").is_err());
    }
}
