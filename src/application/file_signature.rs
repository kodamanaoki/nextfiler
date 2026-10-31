//! Types that represent the result of verifying a digital signature (Authenticode), and the entry
//! for requesting verification (#1240).
//!
//! The implementation is `infrastructure::authenticode` (calling `WinVerifyTrust` directly), and no
//! Win32 types are brought in here. The job (`application`) knows only [`SignatureVerifier`], and
//! the concrete implementation is injected by `presentation` (the same shape as `PreviewResolver`).
//! That tests can plug in a stub is also due to this separation.
//!
//! **Local files only.** `WinVerifyTrust` requires a real file path, so clouds, items inside
//! archives and connection-type FSs are out of scope (the hash of #643 goes through every FS via
//! `open_read`). The decision is expressed not by "whether the target path is local" but by
//! **whether the caller passes this verifier** -- deciding by how the path looks would mix up an
//! item inside an archive (which looks like an absolute path).

use crate::domain::error::AppError;
use std::path::Path;
use std::time::SystemTime;

/// The trust decision of a signature.
///
/// **Do not show the HRESULT of `WinVerifyTrust` to the UI as it is.** It is not a valid/invalid
/// binary either -- "no signature", "the signature is broken" and "the root is not trusted" each
/// call for a different action from the user (the same reason as separating "cannot be read" and
/// "does not match" in #643: do not round a weak fact into a strong claim).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureTrust {
    /// The signature is valid and the certificate chain is also trusted.
    Trusted,
    /// No signature is attached.
    NoSignature,
    /// This format is outside the scope of Authenticode (it cannot have a signature).
    NotApplicable,
    /// There is a signature but it cannot be read / it is broken.
    Malformed,
    /// The file was modified after signing (digest mismatch).
    BadDigest,
    /// The root of the certificate chain is not trusted (self-signed, an in-house CA, etc.).
    UntrustedRoot,
    /// It is explicitly configured as not trusted.
    ExplicitDistrust,
    /// The certificate has expired (and a timestamp did not rescue it).
    Expired,
    /// The certificate has been revoked.
    Revoked,
    /// Revocation information could not be obtained (= it is unknown whether it has been revoked).
    RevocationUnavailable,
    /// A rejection that is none of the above, such as the chain cannot be built or the purpose does
    /// not match.
    NotTrusted,
    /// An HRESULT that fits none of the above. The value is carried along and shown in the UI (if
    /// it were swallowed, only "I don't know why it is bad" would remain).
    Other(i32),
}

impl SignatureTrust {
    /// Whether the signature itself exists.
    ///
    /// A predicate that separates "none" from "present but problematic"; the UI shows the former
    /// **only for formats that can be signed** ([`is_normally_signed`]).
    pub fn has_signature(self) -> bool {
        !matches!(self, Self::NoSignature | Self::NotApplicable)
    }
}

/// The signature verification result for one file.
///
/// `chain` is the display names in the order signer -> intermediate CA -> root. Empty if there is
/// no signature. `timestamp` is the countersignature of the signing time (the timestamp), and
/// `None` if none is attached (**it is not "the time of signing"** -- a signature without a
/// timestamp can no longer be verified once the certificate expires, so its presence or absence is
/// itself information).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureReport {
    pub trust: SignatureTrust,
    pub chain: Vec<String>,
    pub timestamp: Option<SystemTime>,
    /// Whether it was verified by the signature of the **catalog** rather than a signature embedded
    /// in the file.
    ///
    /// Windows system binaries and drivers are signed only by catalogs. The reason it is meaningful
    /// to tell the user is that **a catalog signature does not travel with the file** -- if it is
    /// copied to another machine the same file becomes "not signed". For the purpose of verifying a
    /// distributed file it cannot be treated the same as an embedded signature.
    pub catalog: bool,
}

/// A mark that points at the file's actual entity.
///
/// **Size and modification time cannot identify the entity.** If it is replaced by a file of the
/// same size and the modification time is restored, they match (this also happens with a copy that
/// preserves times). The volume serial number and the file ID always change on replacement, and the
/// change time (`ChangeTime`) advances even with **the operation of writing back the modification
/// time itself**, so only by holding both can we say "is it still the same entity".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    /// The volume serial number. Held so as not to confuse the same ID on a different drive.
    pub volume: u64,
    /// The 128-bit file ID. **It always changes on replacement (delete -> create, rename).**
    pub file_id: [u8; 16],
    pub size: u64,
    pub last_write: i64,
    /// The change time. Even if the modification time is written back with `SetFileTime`, **this
    /// advances**, so "overwrite the contents and restore the date" can also be detected.
    pub change_time: i64,
}

/// The entry for requesting signature verification of a file.
///
/// **Must not be called from the UI thread.** It goes out to the network for revocation checks (CRL
/// / OCSP), so the implementation can block for seconds (the same trap as #1198 / #1206 / #1214).
/// Calls are limited to the job thread of `JobManager`.
pub trait SignatureVerifier: Send + Sync {
    fn verify(&self, path: &Path) -> Result<SignatureReport, AppError>;

    /// Takes a mark of the entity. `None` if it cannot be taken (= cannot be matched).
    ///
    /// It is placed on the same trait as signature verification because **the reason this mark is
    /// needed is signature verification itself**. The hash is taken from the stream of
    /// `FileSystem::open_read`, and the signature from the file `WinVerifyTrust` reopened from the
    /// path, so if it is replaced between the two, results for different entities line up in one
    /// row. The caller takes it before and after and matches them.
    fn identity(&self, path: &Path) -> Option<FileIdentity>;
}

/// Whether it is a format that normally carries an Authenticode signature (decided by extension).
///
/// **What this decision controls is only whether to say "not signed"; the detection of the
/// signature itself does not depend on the extension.** If a signature is actually attached, a
/// result is given with any extension. Showing "not signed" every time for photos and text is true,
/// but it is noise that is of no use for verification, and the OS property sheet too shows the
/// "Digital Signatures" tab only for files that have a signature.
pub fn is_normally_signed(name: &str) -> bool {
    // Executables, installers, scripts, packages. Only the ones that are received as distributed
    // files and whose signature presence is directly a basis for judgment are listed.
    const SIGNED_EXTENSIONS: &[&str] = &[
        "exe",
        "dll",
        "sys",
        "ocx",
        "cpl",
        "scr",
        "efi",
        "msi",
        "msp",
        "msm",
        "cab",
        "cat",
        "appx",
        "appxbundle",
        "msix",
        "msixbundle",
        "ps1",
        "psm1",
        "psd1",
        "vbs",
        "js",
        "wsf",
    ];
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    SIGNED_EXTENSIONS.contains(&ext.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only "no signature" and "out of scope" have no signature. **All the rest are on the "has a
    /// signature" side** -- if mixed up, a modified file (`BadDigest`) would be displayed as "not
    /// signed", and the fact most worth conveying would vanish.
    #[test]
    fn only_missing_and_inapplicable_lack_a_signature() {
        for trust in [SignatureTrust::NoSignature, SignatureTrust::NotApplicable] {
            assert!(!trust.has_signature(), "{trust:?}");
        }
        for trust in [
            SignatureTrust::Trusted,
            SignatureTrust::Malformed,
            SignatureTrust::BadDigest,
            SignatureTrust::UntrustedRoot,
            SignatureTrust::ExplicitDistrust,
            SignatureTrust::Expired,
            SignatureTrust::Revoked,
            SignatureTrust::RevocationUnavailable,
            SignatureTrust::NotTrusted,
            SignatureTrust::Other(-1),
        ] {
            assert!(trust.has_signature(), "{trust:?}");
        }
    }

    #[test]
    fn executables_and_installers_are_normally_signed() {
        for name in [
            "setup.exe",
            "SETUP.EXE",
            "driver.sys",
            "package.msi",
            "update.cab",
            "tool.ps1",
            "app.msix",
        ] {
            assert!(is_normally_signed(name), "{name}");
        }
    }

    /// Things without an extension and data files are out of scope. **If this turns true, "not
    /// signed" lines up for every single photo.**
    #[test]
    fn data_files_are_not_normally_signed() {
        for name in [
            "photo.jpg",
            "notes.txt",
            "archive.zip",
            "README",
            "",
            ".gitignore",
        ] {
            assert!(!is_normally_signed(name), "{name}");
        }
    }
}
