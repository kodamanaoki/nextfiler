use std::io;
use thiserror::Error;

/// The detail text carried by [`AppError`] (#1652).
///
/// **Do not localize at the moment the error is created.** A language change is applied
/// immediately without a restart (`i18n::change_language`), and a job runs on a worker thread, so
/// there is a window in which a switch happens between creation and display. If it is resolved at
/// creation, only the outer message ends up in the new language while the detail text stays in the
/// old language (a review finding on PR #1655). So it is **carried as the key and arguments, and
/// resolved at display time**.
///
/// The presentation layer resolves it (`ErrorPresenter::localize`). The domain depends on no other
/// layer, so it cannot call i18n from here (`guide.md` 1.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorDetail {
    /// A message written by a developer. It holds only the catalog key and the arguments
    /// substituted into it.
    ///
    /// **The arguments are [`ErrorDetail`] too** (#2363). In a wrapper type that substitutes the
    /// message of another error (a partial failure that has a `cause`, and so on,
    /// [`AppError::as_detail`]), the argument itself can be a message to translate, so holding it
    /// as an already resolved string would leave the nested side unresolvable at display time.
    Localized {
        key: &'static str,
        args: Vec<(&'static str, ErrorDetail)>,
    },
    /// A string that cannot be translated. A message that comes from the OS or an external API
    /// (`e.to_string()`, an error JSON), or something that is not a target of translation in the
    /// first place, such as a path or an item name.
    Raw(String),
}

impl ErrorDetail {
    /// A catalog key that takes no arguments.
    pub fn key(key: &'static str) -> Self {
        Self::Localized {
            key,
            args: Vec::new(),
        }
    }

    /// A catalog key with arguments. Pass the variable parts (such as a message from the OS) here.
    /// The arguments are not a target of translation, so they are carried as
    /// [`ErrorDetail::Raw`].
    pub fn key_with(key: &'static str, args: Vec<(&'static str, String)>) -> Self {
        Self::Localized {
            key,
            args: args
                .into_iter()
                .map(|(name, value)| (name, Self::Raw(value)))
                .collect(),
        }
    }

    /// A translated sentence that carries one untranslated technical token in `{$detail}` (#2972).
    ///
    /// For a failure the user cannot act on beyond reporting it, such as a malformed record inside
    /// an archive or an unexpected server response. The sentence goes through the catalog; `token`
    /// stays in English because it is a diagnostic for a bug report, and translating every one of
    /// them would only add wording to each catalog without telling the user anything more.
    ///
    /// This is the only way English prose written in this repository may stay in a payload, so
    /// searching for this name lists all of it (`tests/error_message_i18n_test.rs`).
    pub fn with_diagnostic(key: &'static str, token: impl Into<String>) -> Self {
        Self::Localized {
            key,
            args: vec![("detail", Self::Raw(token.into()))],
        }
    }

    /// Wraps this detail in an `io::Error` of the given kind, for the failures that have to travel
    /// as an `io::Error` (`Read` / `Write`, or code that dispatches on `kind()`). See [`IoDetail`].
    pub fn into_io(self, kind: io::ErrorKind) -> io::Error {
        io::Error::new(kind, IoDetail(self))
    }
}

/// An [`ErrorDetail`] carried inside an `io::Error` (#2972).
///
/// [`AppError::Io`] holds an `io::Error`, and many callers dispatch on its `kind()`, so moving the
/// wording to another variant would silently change those branches. An `io::Error` can carry any
/// error type, so the key travels inside it and `message_args` takes it back out at the one place
/// that hands `Io` to the catalog.
#[derive(Debug)]
pub struct IoDetail(pub ErrorDetail);

impl std::fmt::Display for IoDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for IoDetail {}

/// The `{$message}` of [`AppError::Io`]: what the `io::Error` carries if it carries a key,
/// otherwise the text of the OS or library error.
///
/// An `AppError` wrapped with `io::Error::other` (a `Write` implementation has nothing else to
/// return) counts as well. `from_io` restores those, but a `?` through `From<io::Error>` does not,
/// and flattening one to text would show the raw key of its detail.
fn io_message(error: &io::Error) -> ErrorDetail {
    let inner = error.get_ref();
    if let Some(detail) = inner.and_then(|inner| inner.downcast_ref::<IoDetail>()) {
        return detail.0.clone();
    }
    if let Some(app) = inner.and_then(|inner| inner.downcast_ref::<AppError>()) {
        return app.as_detail();
    }
    error.to_string().into()
}

/// Rebuilds an `io::Error` for a second recipient (`io::Error` is not `Clone`): the kind, and the
/// same `{$message}` as the original.
pub fn duplicate_io_error(error: &io::Error) -> io::Error {
    match io_message(error) {
        ErrorDetail::Raw(text) => io::Error::new(error.kind(), text),
        detail => detail.into_io(error.kind()),
    }
}

impl From<String> for ErrorDetail {
    fn from(text: String) -> Self {
        Self::Raw(text)
    }
}

impl From<&str> for ErrorDetail {
    fn from(text: &str) -> Self {
        Self::Raw(text.to_string())
    }
}

/// Called from the `Display` of [`AppError`] that `thiserror` generates. It does **not resolve**
/// here — the domain cannot call i18n, and `Display` is for logs.
///
/// Therefore `Localized` prints the key. **Never show `e.to_string()` to a user** (the raw key
/// would appear on screen). Text meant for users must always go through
/// `ErrorPresenter::localize`.
///
/// **The arguments are printed together** (`key [name=value, …]`). If they were dropped, the
/// diagnostic information would vanish on routes that report a failure only in a log —
/// `jump_list` handles a jump-list update failure with the single line
/// `log::debug!("… {error}")`, so dropping `("message", <Win32 error>)` would leave **no way to
/// trace what happened** (a review finding on PR #1655). Back when it was resolved with `fl!`,
/// this value was in the body, so this was a diagnostic regression caused by lazy resolution.
impl std::fmt::Display for ErrorDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Localized { key, args } => {
                write!(f, "{key}")?;
                let mut separator = " [";
                for (name, value) in args {
                    write!(f, "{separator}{name}={value}")?;
                    separator = ", ";
                }
                if !args.is_empty() {
                    write!(f, "]")?;
                }
                Ok(())
            }
            Self::Raw(text) => write!(f, "{text}"),
        }
    }
}

#[derive(Error, Debug)]
pub enum AppError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    #[error("Path not found: {0}")]
    PathNotFound(String),

    #[error("File already exists: {0}")]
    AlreadyExists(String),

    /// The requested name was taken concurrently and the server gave the item another name instead
    /// of refusing (#2975). **The item remains on the server as `actual`.**
    ///
    /// It is a separate variant from [`AppError::AlreadyExists`] because its wording says what is
    /// left behind. Code that treats a taken name as a race has to match both.
    #[error("Server renamed {requested} to {actual}")]
    ServerRenamed { requested: String, actual: String },

    #[error("Authentication error: {0}")]
    AuthenticationError(ErrorDetail),
    #[error("Authentication cancelled")]
    AuthenticationCancelled,
    /// The credentials needed for authentication (client_id / client_secret and so on) are not
    /// registered. `0` is the target service name (e.g. "Google Drive").
    ///
    /// This is for the client_id / client_secret of a cloud service (OAuth). A connection file
    /// system uses [`AppError::ConnectionNotRegistered`] (#2720).
    #[error("Credentials not configured: {0}")]
    CredentialsNotConfigured(String),
    /// In a connection file system (SFTP/FTP/WebDAV/S3/Seafile), there is no connection profile
    /// for that endpoint, or no credentials are saved (#2720). `0` is the endpoint notation
    /// `scheme://host:port` (the user name is not included).
    ///
    /// "No profile" and "no credentials" are merged into one because the user's next step
    /// (connect from the Network menu) is the same.
    #[error("Connection not registered: {0}")]
    ConnectionNotRegistered(String),
    /// Several connections are saved for the same endpoint, and the address cannot decide which
    /// one (S3 / Seafile; #2720).
    #[error("Ambiguous connection: {endpoint} has {count} saved connections")]
    ConnectionAmbiguous { endpoint: String, count: usize },
    /// The `wpd://` device (a phone or camera) is not connected right now (#1401). `0` is the
    /// device name.
    ///
    /// It is separate from [`AppError::ConnectionNotRegistered`] because **the user's next step
    /// differs**. That one leads to the connection dialog, but WPD has no saved connection, so the
    /// only thing to do is reconnect the cable (and choose "File transfer" again on the device).
    /// Once connected, a retry succeeds, so it is a toast (`Recoverable`).
    #[error("Device not connected: {0}")]
    DeviceNotConnected(String),
    /// A local listing failed with `ERROR_NOT_READY` on a removable or optical drive (#3000).
    /// `0` is the drive root as displayed (e.g. `D:\`). Inserting a disk makes the same
    /// operation work, so it is a toast (`Recoverable`) rather than a modal.
    #[error("No media in drive: {0}")]
    NoMediaInDrive(String),
    /// The `wpd://` device is connected but cannot be opened (#2760). It is occupied
    /// (`ERROR_BUSY`) or not responding (`ERROR_DEVICE_UNREACHABLE`, `E_WPD_DEVICE_IS_HUNG`,
    /// `ERROR_SEM_TIMEOUT`). `0` is the device name. A screen lock does not make opening fail (the
    /// open succeeds; measured on a real device). A read (listing, metadata, starting a download)
    /// on an opened device that fails with `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG`,
    /// also after the pool's one reopening, gives this too (#3331): once the device had jammed
    /// (it happened while its screen was locked), a fresh session, unlocking and the WPD reset
    /// command did not recover it, and only a replug did (measured on a real device).
    ///
    /// It is separate from [`AppError::DeviceNotConnected`] because **the user's next step
    /// differs**. The cable is connected. Close other apps; if that does not help, unlock the
    /// device and replug it. A retry can succeed, so it is a toast (`Recoverable`).
    #[error("Device not responding: {0}")]
    DeviceUnresponsive(String),
    /// The `wpd://` device is in the middle of another transfer and refused a read (listing,
    /// metadata, starting a download) with `ERROR_BUSY`, and retrying after a short wait did not
    /// get through either (#2759). `0` is the device name. What kept being refused on a real
    /// device was starting a download in another session while there was a download stream whose
    /// reading had been stopped (wpd.md §7.1).
    ///
    /// It is separate from [`AppError::DeviceUnresponsive`] because **the user's next step
    /// differs**. The device is healthy and it gets through once the transfer ends (no replugging
    /// needed). It is a toast (`Recoverable`). It is not a disconnection, so it is not put under
    /// [`is_connection_lost`](crate::domain::connection_provider::is_connection_lost).
    #[error("Device busy: {0}")]
    DeviceBusy(String),
    /// The `wpd://` device is connected and its session is healthy, but its root shows no storage
    /// at all, so a path below it cannot be looked up (#3341). `0` is the device name. On a real
    /// phone this is the USB use "Charge only" (or a locked screen at plug-in): the device stays
    /// enumerated with the same PnP ID and lists 0 storages without an error.
    ///
    /// It is separate from [`AppError::PathNotFound`] because **the folder is not known to be
    /// gone** (the existence check of #1310 would move the tab away, and it would stay at the root
    /// when the storage comes back), and from [`AppError::DeviceUnresponsive`] because **the
    /// user's next step differs**: unlock the device and choose "File transfer" (no replugging).
    /// It is a toast (`Recoverable`). It is not a disconnection, so it is not put under
    /// [`is_connection_lost`](crate::domain::connection_provider::is_connection_lost).
    #[error("Device storage not visible: {0}")]
    DeviceStorageUnavailable(String),
    #[error("Unauthorized: token is invalid or expired")]
    Unauthorized,
    /// This file system has already been invalidated by a disconnect or removal (#1593). `0` is
    /// the target endpoint (e.g. `"davs://nas.local:5006"`).
    ///
    /// It is separate from [`AppError::ConnectionNotRegistered`] because **the user's next step
    /// differs**. That one is "not connected yet" = a state that should lead to the connection
    /// dialog, and navigation sees it and falls back to the connection flow. This one is "just
    /// let go of it" = there is nowhere to lead to, and it appears when a running job that still
    /// holds an already distributed `Arc` comes to touch it during cleanup. To avoid the fallback
    /// misfiring and **opening the connection dialog right after a disconnect**, the two are
    /// distinguished by type.
    #[error("File system retired: {0}")]
    FileSystemRetired(String),
    /// The [`FileSystem`](crate::domain::FileSystem) of that location has not been resolved yet
    /// (#1802). `0` is the reason resolution failed (not signed in, not connected, and so on).
    ///
    /// Unlike [`AppError::FileSystemRetired`], it represents a state that **has never been
    /// connected**. This is what happens when a cloud / connection tab that was open at the last
    /// exit is restored without signing in.
    ///
    /// # The behavior seen by the user is the same as the inner one
    ///
    /// [`message_key`](Self::message_key) / [`message_args`](Self::message_args) /
    /// [`severity`](Self::severity) **delegate to the inner error**. If the wording differed from
    /// typing the same location directly into the address bar, it would create the same kind of
    /// mismatch as this very case (#1802): "it says something different only when opened from a
    /// tab". A decision that branches on the variant (`presence_from_app_error` and the like) must
    /// also look through [`root_cause`](Self::root_cause).
    ///
    /// This wrapper exists because the placeholder FS must **return the same failure many times
    /// with ownership** (`AppError` holds `Io(io::Error)`, so it cannot be `Clone`d). It remains
    /// in the log as `Unresolved(...)`, so it can be told afterwards that "it was held without
    /// going through resolution".
    #[error("Location is unresolved: {0}")]
    Unresolved(std::sync::Arc<AppError>),
    /// The scope (permissions) of the authorized access token is insufficient.
    /// A silent refresh does not resolve it; it requires forced re-consent (sign out → sign in
    /// again). `0` is the target service name (e.g. "Google Drive").
    #[error("Authorization scope insufficient: {0}")]
    AuthorizationScopeInsufficient(String),

    #[error("Invalid path: {0}")]
    InvalidPath(ErrorDetail),

    /// A location shaped like `scheme://` but not supported by any scheme (#1302).
    /// `0` is the scheme part including the `://` (e.g. `"dropbox://"`).
    ///
    /// It is separate from [`AppError::InvalidPath`], and from [`AppError::InvalidFileName`] (the
    /// result of reaching the local FS), because **the user's next step differs**. It is not that
    /// "the spelling of the path is bad" but that "that entry point does not exist", so fixing the
    /// spelling does not help. It is a type so that no message is shown that ignores the fact the
    /// input was a URL.
    #[error("Unsupported scheme: {0}")]
    UnsupportedScheme(String),

    /// A URL that is `http://` / `https://` but cannot be interpreted as any of the supported
    /// clouds (SharePoint / OneDrive / Dropbox) (#1302). `0` is the whole URL entered.
    ///
    /// It is separate from [`AppError::UnsupportedScheme`] because https itself is supported, so
    /// saying "This scheme is not supported: https://" would be contrary to fact. The difference
    /// that support is decided by the URL (the host), not by the scheme, is made into the type
    /// as is.
    #[error("Unsupported URL: {0}")]
    UnsupportedUrl(String),

    /// An attempt was made to refer, **by name**, to something under an opaque sharing link
    /// (`/:f:/s/…` / `/:f:/g/…` / `1drv.ms/…`) (#1808). `0` is the spelling of the child that was
    /// entered.
    ///
    /// A sharing link is "a locator to that one item", not a path URL to which children can be
    /// appended. A concatenated value keeps being judged a sharing link whatever its spelling, so
    /// the FS sends it to `/shares/{id}` as **"another sharing URL"** rather than as a resolved
    /// item (the counterpart of `parent()` returning `None`, #1796).
    ///
    /// It is separate from [`AppError::UnsupportedUrl`] and [`AppError::PathNotFound`] because
    /// **the user's next step differs**. The spelling of the URL or the name is not bad, so
    /// retyping does not help. What to guide the user to is "open the sharing link first, then
    /// choose an item from the list" — a row in the list has Graph's `webUrl`, and from there you
    /// can enter what is under it.
    #[error("Sharing links have no addressable children: {0}")]
    SharingLinkHasNoChildren(String),

    /// There is no drive with the volume label pointed to by `/$label` (#1461). `0` is the label.
    #[error("No drive has the volume label: {0}")]
    VolumeLabelNotFound(String),

    /// Several drives match `/$label` (#1461). Which one is meant cannot be decided, so the first
    /// one is not silently picked; the candidate roots (in the `"E:\\"` form) are attached and
    /// the user chooses.
    #[error("Several drives have the volume label {label}: {roots:?}")]
    VolumeLabelAmbiguous { label: String, roots: Vec<String> },

    /// A path followed an alias to a location that cannot take a trailing path (a URL-type cloud
    /// and the like) (#1461). `0` is the alias name.
    #[error("Alias target cannot take a sub path: {0}")]
    AliasSubpathUnsupported(String),

    /// No registration or built-in name matches an input shaped like an alias (#2706). In a
    /// destination dialog that involves writing, it stops here instead of falling to root-relative.
    /// `0` is the alias name (including the `~`).
    #[error("No folder alias matches: {0}")]
    LocationAliasNotFound(String),

    /// The item the sharing link points to is **not in your own account** (#1806). `0` is the
    /// URL of the sharing link.
    ///
    /// The `path_lower` returned by Dropbox's `sharing/get_shared_link_metadata` appears only when
    /// "the link target is in the authenticated user's Dropbox **and** the creator of the link is
    /// that user". A sharing link created by someone else has no place in your own path space, so
    /// there is no route at all to translate it into `…/home/{path}`.
    ///
    /// It is separate from [`AppError::UnsupportedUrl`] because **the spelling of the URL is
    /// correct**. Retyping does not help, so what to guide the user to is "open it in the
    /// browser", not "check the URL".
    #[error("Shared link is not in your account: {0}")]
    SharingLinkNotInAccount(String),

    #[error("Invalid file name: {0}")]
    InvalidFileName(ErrorDetail),

    /// An item whose name cannot be sent to the Recycle Bin was about to be deleted as a
    /// Recycle Bin delete (#1706). `0` is the name of the target (built with
    /// [`summarize_names`]).
    ///
    /// The Recycle Bin is a shell feature, and a name with a trailing period / space and a bare
    /// reserved device name cannot make an `IShellItem` = cannot be handed to the shell
    /// (measured). It is returned as a type so as **not to silently fall back to permanent
    /// deletion** — doing an irreversible deletion after asking "Move to the Recycle Bin?" would
    /// be doing something different from the question the user answered.
    ///
    /// # A modal (`Blocking`), not a toast
    ///
    /// It may look as if it fits the classification "has a next step = toast", but **it does not
    /// go in a toast**. The toast at the time was a single line 320 logical px wide with
    /// `DT_END_ELLIPSIS`, and on a real device it was cut off at "Cannot send to the Recycle Bin
    /// (Shift+Delete", so **the all-important next step and the target name could not be read**
    /// (confirmed in the in-app verification of #1706; the toast has wrapped since #2772). Worse,
    /// the symptom is "some of the selected items do not disappear", which makes the user repeat
    /// the same operation without noticing. It is shown in a container that fits the information
    /// to be conveyed.
    #[error("Cannot move to the recycle bin: {0}")]
    UntrashableName(String),

    /// Stopped **without deleting anything** because the total size of the items to be set aside
    /// into the Virtual Trash (#1434) exceeds the limit. `names` is the names of the targets
    /// (built with [`summarize_names`]) and `limit` is the display string of the limit. The next
    /// step (Shift+Delete) goes in the body, so it is a modal, like
    /// [`AppError::UntrashableName`].
    #[error("Items exceed the virtual trash limit ({limit}): {names}")]
    VirtualTrashTooLarge { names: String, limit: String },

    /// Some of the items requested for deletion **remained undeleted** (#1706 / a review finding
    /// on PR#1721). `0` is the names of the remaining items (built with [`summarize_names`]).
    ///
    /// A shell delete stacks several items into a single `IFileOperation`, so **if even one item
    /// was stacked, `PerformOperations()` succeeds**. If the items that could not be stacked are
    /// discarded, the caller treats everything as deleted (and it goes into the history too), and
    /// all the user is left with is "I deleted it but it is still there".
    ///
    /// The cause is not stated because the reason an item could not be stacked is not a single
    /// one — the entity vanishing before the delete (equivalent to [`AppError::PathNotFound`]) and
    /// `DeleteItem` being refused by a lock or permissions arrive in the same form. **All that is
    /// certain is "this was not deleted"**, so only that is said.
    ///
    /// Since the items are at least partly deleted, what the user does next is decided by looking
    /// at the list. The wording must reliably reach the user in a container that can hold it, so
    /// it is a modal, like [`AppError::UntrashableName`].
    #[error("Some items were not deleted: {0}")]
    ItemsNotDeleted(String),

    /// The case of [`AppError::ItemsNotDeleted`] where the shell returned access denied and the
    /// items were not deleted even after the elevation retry (Windows' "Administrator permission
    /// is required" prompt) (#1450). It is not necessarily a lack of elevation (some ACLs deny
    /// even administrators), so the wording does not assert the cause. When the holder could be
    /// named, [`AppError::ItemsNotDeletedInUse`] takes precedence.
    #[error("Some items were not deleted (administrator permission required): {0}")]
    ItemsNotDeletedAccessDenied(String),

    /// In a write that does not go through the shell (`docs/dev/specs/operations/elevation.md`
    /// §6), a local location was access denied (#2343). The content is the display string of the
    /// target path. NextFiler cannot elevate. The cause is not necessarily a lack of elevation
    /// (some ACLs deny even administrators), so the wording does not assert it. It is not used for
    /// network locations (elevating would not fix it). It is not used for denied reads — only at
    /// write sites does infrastructure's `local_filesystem::write_denied` create it.
    #[error("Write access denied: {0}")]
    WriteAccessDenied(String),

    /// Among the same "was not deleted" defects as [`AppError::ItemsNotDeleted`], the case where
    /// the Restart Manager **could name who is holding it** (#1348). `names` is the names of the
    /// items that were not deleted ([`summarize_names`]), and `apps` is a string made by joining
    /// "file name: list of holders" per item with newlines (one item's worth is folded by
    /// [`crate::domain::file_system::format_lock_holders`]).
    ///
    /// If the holder cannot be named (the query failed, the code does not apply, or there are
    /// zero holders), this type is not used and, as before, it falls to
    /// [`AppError::ItemsNotDeleted`] — showing only the dedicated wording without being able to
    /// state the cause would arrive with the "name of the app that should be using it" left
    /// blank, which is rather unhelpful.
    #[error("Some items were not deleted because they are in use: {names}")]
    ItemsNotDeletedInUse { names: String, apps: String },

    /// On the in-house Win32 routes (`LocalFileSystem::open_write` / `rename_without_shell` /
    /// `delete_without_shell`), creating, renaming or deleting a single item failed with a
    /// **sharing violation** code and the Restart Manager could name the holder (#1348). `name`
    /// is the name of the target and `apps` is the list of holders (folded by
    /// [`crate::domain::file_system::format_lock_holders`]).
    ///
    /// [`AppError::ItemsNotDeletedInUse`] is a type for deletions of **several items via the
    /// shell** (`names` is a summary of several names, and the judgment is "in use" in the broad
    /// sense that includes both sharing violations and access denial), whereas
    /// [`AppError::FileInUse`] is a type for routes that are **a single item and do not go
    /// through the shell** (deleting or renaming an abnormal name, overwriting with
    /// `std::fs::File::create`), and its judgment is narrowed to sharing violations only
    /// (`restart_manager::is_sharing_code`) — access denial can also be caused by an ACL, so even
    /// if a holder is found it cannot be asserted that "this app is the cause" (#1348 self-review
    /// M2). If the holder cannot be named (not a sharing violation, the query failed, or zero
    /// holders), this type is not used and, as before, it falls to [`AppError::Io`].
    ///
    /// # The severity is the same as [`AppError::Io`] (`Blocking`; delegated to the default rather than an explicit branch)
    ///
    /// These are routes that were `AppError::Io` as they were before the replacement, so there is
    /// no reason to change the severity classification — an I/O error on a single item needs the
    /// user's confirmation or action (the definition of `ErrorSeverity`).
    #[error("{name} is in use: {apps}")]
    FileInUse { name: String, apps: String },

    /// In a copy / move / duplicate, there are **items that could not be transferred** (#1720).
    /// `0` is the name of the target (built with [`summarize_names`]).
    ///
    /// A type for the same kind of defect as [`AppError::ItemsNotDeleted`]: a shell transfer also
    /// stacks several items into a single `IFileOperation`, so **if even one item was stacked,
    /// `PerformOperations()` succeeds**. If the items that could not be stacked are discarded,
    /// "I copied it but it is not at the destination" and "I thought I moved it but it is still
    /// at the source" happen silently.
    ///
    /// The cause is not stated because the reason an item could not be stacked is not a single
    /// one — a name the shell cannot address (a trailing period / space, a bare reserved device
    /// name), the entity vanishing before the transfer, and a refusal by a lock all arrive in the
    /// same form. **All that is certain is "this was not transferred"**.
    ///
    /// The wording does not name the verb of the operation (copy / move / duplicate) because
    /// those 3 entry points return the same type. The verb is already held by the title
    /// (`error-title-with-op`).
    ///
    /// Like [`AppError::ItemsNotDeleted`], it is a modal (`Blocking`). The symptom is "some of the
    /// selected items are not at the destination", which makes the user repeat the same
    /// operation without noticing, and once the next step (rename it) is included it did not fit
    /// in one line of the toast at the time (the in-app verification of #1706; the toast has
    /// wrapped since #2772).
    #[error("Some items were not transferred: {0}")]
    ItemsNotTransferred(String),

    /// A partial failure of an attribute change (#2668). `names` is the names of the items that
    /// failed ([`summarize_names`]), `cause` is the first failure, and `mixed` is true when the
    /// causes of the failures (`as_detail()`) are not all the same. Since there can be several
    /// causes, only the cause of the first failure is attached and `mixed` switches the wording.
    /// A name list does not fit in a toast, so it is a modal (the default `Blocking`, for the same
    /// reason as #1706).
    #[error("Attributes were not changed: {names} (cause: {cause})")]
    AttributesNotChanged {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// A partial failure of a timestamp change (#2672). The meaning of `names` / `cause` /
    /// `mixed`, and the reason it is a modal, are the same as for
    /// [`AppError::AttributesNotChanged`].
    #[error("Timestamps were not changed: {names} (cause: {cause})")]
    TimestampsNotChanged {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// A folder sync carried everything else but left these items out (#3234): their source name
    /// cannot be placed under the destination (#3211). `names` are the paths relative to the sync
    /// roots ([`summarize_names`]), and `cause` is the reason of the first one, already lowered to
    /// a detail because the transfer reports its rows that way. The meaning of `mixed`, and the
    /// reason it is a modal, are the same as for [`AppError::AttributesNotChanged`]. The cause is
    /// boxed so that it does not widen every `AppError`.
    #[error("Items were not synchronized: {names} (cause: {cause:?})")]
    ItemsNotSynced {
        names: String,
        cause: Box<ErrorDetail>,
        mixed: bool,
    },

    /// Text encoding conversion (#1369): contains a byte sequence that cannot be read without
    /// loss as the source encoding. `encoding` is the display name of the source encoding (a
    /// proper noun, so it is not translated).
    #[error("The text is not valid {encoding}")]
    TextUndecodable { encoding: String },

    /// Text encoding conversion (#1369): contains a character that cannot be represented in the
    /// target encoding. `ch` is the first such character and `target` is the display name of the
    /// target (a proper noun, so it is not translated).
    #[error("Cannot represent '{ch}' in {target}")]
    TextUnmappable { ch: String, target: String },

    /// Text encoding conversion (#1369): exceeds the upper limit that can be converted
    /// (`limit_mib` MiB).
    #[error("The file is larger than {limit_mib} MiB")]
    TextFileTooLarge { limit_mib: u64 },

    /// A partial failure of a text conversion (#1369). The meaning of `names` / `cause` /
    /// `mixed`, and the reason it is a modal, are the same as for
    /// [`AppError::AttributesNotChanged`].
    #[error("Text files were not converted: {names} (cause: {cause})")]
    TextNotConverted {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// A partial failure of an image rotation (#2016). The meaning of `names` / `cause` /
    /// `mixed`, and the reason it is a modal, are the same as for
    /// [`AppError::AttributesNotChanged`].
    #[error("Images were not rotated: {names} (cause: {cause})")]
    ImageNotRotated {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// The image could not be rotated (#2016). WIC cannot read or write it (a broken image, a
    /// mismatch between the content and the extension, and so on), or another program was using
    /// it at the replacement stage. The original file is unchanged.
    #[error("Could not rotate the image: {0}")]
    ImageRotateFailed(String),

    /// The image about to be rotated was a link (a symbolic link or an opaque reparse point)
    /// (#2016). The `ReplaceFileW` used for writing back replaces the link itself with a regular
    /// file, so it is refused without touching it. A request redone from Undo / Redo or from the
    /// re-encode confirmation, which do not go through the selection-time check (the command's
    /// entry point), also stops here.
    #[error("Links cannot be rotated: {0}")]
    ImageRotateLink(String),

    /// Removing encryption (`DecryptFileW`) failed with access denied (#2668). For an item
    /// encrypted by another user, the EFS key (certificate) is not available, so it cannot be
    /// decrypted even when running as an administrator. It is kept separate because the
    /// elevation guidance of [`AppError::WriteAccessDenied`] would mislead. A write denial by an
    /// ACL arrives with the same code and cannot be told apart, so the wording does not assert
    /// the cause. EFS is unavailable on the development machine (Home), so this has not been
    /// measured on a real device.
    #[error("Cannot decrypt: the encryption key is not available or write access is denied")]
    DecryptKeyUnavailable,

    /// **The transfer itself finished, but only the adjustment of access permissions failed**
    /// (#1583). `0` is the name of the target (built with [`summarize_names`]).
    ///
    /// It is separate from [`AppError::ItemsNotTransferred`] because **what happened is the exact
    /// opposite**. That one is "not at the destination"; this one is "at the destination but the
    /// permissions differ from what was intended". Folding them into one type would say that
    /// something that was carried over was not carried over, and the user would redo the transfer
    /// — redoing it does not fix the permissions.
    ///
    /// The next step differs too. Renaming does not solve it; what fixes it is Windows
    /// properties, or restoring the setting and then transferring again. It is a **modal** (the
    /// default `Blocking`) because the symptom is "it looks successful but only the permissions
    /// mismatch", which leaves a private folder readable, or the permissions on the shared side
    /// unapplied, without anyone noticing (the accidents in both directions that the measurements
    /// of #1476 showed).
    #[error("Access control was not adjusted: {0}")]
    AclNotAdjusted(String),

    /// The **destination** of a transfer contains a name the shell cannot address (#1720). `0` is
    /// the name of the folder that is the cause (the first segment in the path that matched).
    ///
    /// It is separate from [`AppError::ItemsNotTransferred`] because **what needs fixing
    /// differs**. For a source, renaming "that item" is enough, but if the same guidance is shown
    /// when the destination is the cause, the user looks at the name of the file they are trying
    /// to transfer — there is nothing wrong there — and **repeats the same operation over and
    /// over**. What is named is the name of the destination folder.
    ///
    /// It occurs for a destination where only an ancestor has an abnormal name (`dotdir.\sub`).
    /// If the leaf has the abnormal name, [`AppError::InvalidFileName`] stops it first.
    #[error("Destination cannot be addressed: {0}")]
    UnaddressableDestination(String),

    #[error("Operation cancelled")]
    OperationCancelled,

    #[error("Archive error: {0}")]
    ArchiveError(ErrorDetail),

    /// In a bounded read ([`ArchiveProvider::read_entry_bounded`]), the entry exceeded the limit
    /// and only its beginning could not be extracted (#1094). It occurs for formats that cannot be
    /// read sequentially (RAR). `0` is the path of the entry inside the archive.
    ///
    /// The distinction exists only to convey "limit exceeded" by type, and it is kept separate
    /// from the generic [`AppError::ArchiveError`]. The caller can convert it into wording suited
    /// to its use (`archive-nested-too-large` for a nested archive).
    ///
    /// [`ArchiveProvider::read_entry_bounded`]: crate::domain::archive_provider::ArchiveProvider::read_entry_bounded
    #[error("Archive entry exceeds the read limit: {0}")]
    ArchiveEntryTooLarge(String),

    /// The extract command cannot handle the format of the target archive (#1275). `0` is the
    /// file name of the archive.
    ///
    /// Only the 7 formats that can be created ([`ArchiveFormat`]) can be extracted, and `.rar` /
    /// `.iso` / `.lzh` / `.cab` / single-file compression, which can only be browsed, fall here.
    /// It is separate from the generic [`AppError::ArchiveError`] because this is **not
    /// corruption but lack of support**, and it is the only case where the user should be guided
    /// with "if you open it as `archive://`, the contents can be taken out".
    ///
    /// [`ArchiveFormat`]: crate::domain::archive_format::ArchiveFormat
    #[error("Unsupported archive format for extraction: {0}")]
    UnsupportedArchiveFormat(String),

    /// An attempt was made to open an encrypted archive without a key (#1397). `0` is the file
    /// name of the archive.
    ///
    /// The distinction exists only to convey "a key is needed" by type, and it is kept separate
    /// from the generic [`AppError::ArchiveError`]. This is **the only signal on which the caller
    /// can show a prompt and retry**; mixed into corruption (`ArchiveError`), whether to retry
    /// cannot be judged. It also falls here when the user cancels the prompt (the result, that it
    /// ended without writing anything, is the same).
    #[error("Archive requires a password: {0}")]
    ArchivePasswordRequired(String),

    /// The archive could not be decrypted with the key supplied (#1397). `0` is the file name of
    /// the archive.
    ///
    /// It is separate from [`AppError::ArchivePasswordRequired`] not only for the wording —
    /// between "has not been asked yet" and "asked, and the answer was wrong", both the wording
    /// of the next prompt and whether the key held should be discarded change.
    #[error("Incorrect password for archive: {0}")]
    ArchivePasswordIncorrect(String),

    /// Decryption succeeded, but the contents did not pass the integrity check (#1397). `0` is the
    /// file name of the archive.
    ///
    /// **Keeping it separate from** [`AppError::ArchivePasswordIncorrect`] **is the point.** When
    /// the key has already been authenticated (the ZIP password verification value, the 7z header
    /// encryption) and the verification of the contents still fails, it is either that the
    /// archive is broken even with the correct key, or a real I/O error. If this were folded into
    /// "the password is wrong", **the user would keep being asked to re-enter it as long as they
    /// kept entering the same correct key**.
    #[error("Archive contents failed the integrity check: {0}")]
    ArchiveIntegrityFailed(String),

    /// An attempt was made to create an archive in a format that cannot be password-protected
    /// (#1650). `0` is the display label of the format.
    ///
    /// The tar family has no encryption in the format itself. The UI disables the password field
    /// by looking at
    /// [`ArchiveFormat::supports_password`](crate::domain::archive_format::ArchiveFormat::supports_password),
    /// but **an extension typed directly into the name field takes precedence over the format
    /// choice** (`ArchiveFormat::resolve_for_name`), so there remains a route where the user
    /// types `backup.tar` with a key already entered. Silently writing a plaintext archive there
    /// is a failure with real harm, since the user believes it is encrypted.
    #[error("Archive format does not support passwords: {0}")]
    ArchivePasswordUnsupportedFormat(String),

    /// With the specified split size, a single split would create too many parts (#868).
    /// `0` is the display of the size specified (`10` / `10 MB` and the like, exactly the
    /// spelling the user typed).
    ///
    /// The limit ([`MAX_PARTS`]) itself is not the goal; it exists **so that a mistyped unit does
    /// not become an accident**. Typing `10` when meaning "10 MB" splits in 10-byte steps and
    /// produces files by an order of magnitude too many. Retyping the size lets the user proceed,
    /// so it is a toast (Recoverable).
    ///
    /// [`MAX_PARTS`]: crate::domain::split_size::MAX_PARTS
    #[error("Too many parts for the given split size: {0}")]
    SplitTooManyParts(String),

    /// A part in the middle of the sequence to be joined is missing (#868). `0` is the name of the
    /// part that was **first not found** (`report.pdf.003` and so on).
    ///
    /// If joining were cut off at the gap, **a file whose content stops partway would be produced
    /// without any error**. To prevent that, not a single byte is written unless everything from
    /// the first part to the highest number is present. Supplying the missing parts lets the user
    /// proceed, so it is a toast (Recoverable).
    #[error("Missing part in the sequence: {0}")]
    SplitPartsMissing(String),

    /// The sequence to be joined has **several parts with the same name** (#868). `0` is the name
    /// of the duplicated part.
    ///
    /// Google Drive can hold several items with exactly the same name in the same folder
    /// (#466 / #774). Picking one by enumeration order would produce a "broken output that looks
    /// successful", mixing parts of different splits. Since which one to read cannot be decided,
    /// writing is not started. Resolving the duplicate lets the user proceed, so it is a toast
    /// (Recoverable).
    #[error("Ambiguous duplicate part in the sequence: {0}")]
    SplitPartsAmbiguous(String),

    #[error("Configuration error: {0}")]
    ConfigError(ErrorDetail),

    #[error("Unknown error: {0}")]
    Unknown(ErrorDetail),

    #[error("Internal error: {0}")]
    InternalError(ErrorDetail),

    #[error("SharePoint error: {0}")]
    SharePointError(ErrorDetail),
    #[error("OneDrive error: {0}")]
    OneDriveError(ErrorDetail),
    #[error("Google Drive error: {0}")]
    GoogleDriveError(ErrorDetail),
    /// A Google Drive item has no body data that can be downloaded (#1868).
    ///
    /// Google Docs / Sheets / Slides and the like (`application/vnd.google-apps.*`) can be edited
    /// only on Drive and do not exist as a byte sequence. Even so, they line up in the list like
    /// ordinary files (`to_file_item` makes everything other than a folder `FileType::File`), so
    /// cross-FS copy, D&D / paste to the outside, hash verification, file splitting and duplicate
    /// scans all go through `open_read` as they are.
    ///
    /// **Only operations that "take it out of Drive" stop.** Copy, move and rename within the
    /// same account are achieved with server-side APIs (`files.copy` / the `addParents` PATCH)
    /// and do not read the body bytes, so they do not come here. The wording must say so too —
    /// flatly saying "cannot copy" would convey **something contrary to fact**: that it cannot
    /// be moved between folders within Drive.
    ///
    /// **It is separate from [`AppError::GoogleDriveError`] because the user's next step
    /// differs.** Drive returns this refusal as 403 (measured 2026-08-26:
    /// `reason: fileNotDownloadable`), but [`AppError::AuthorizationScopeInsufficient`] is also
    /// 403, and if the raw JSON were shown it would **read as if signing in again would fix it**.
    /// It does not, however many times you sign in again.
    ///
    /// It is shown as a **modal** (`Blocking`). The reason is written, with the measurements, in
    /// the test of [`severity`](Self::severity) (`google_drive_not_downloadable_is_blocking_…`).
    ///
    /// `0` is **the name of the item shown to the user** (PR#1876 review P2). The name is needed
    /// because this wording instructs "open that item in the browser and export it" — when a
    /// native format is hit under a folder or in a multi-selection, it stops with **no way to
    /// tell which one to export**.
    ///
    /// **`None` means "the name could not be resolved".** The FS boundary path of Drive is the
    /// opaque id of `gdrive://{id}`, so the name has to be looked up separately
    /// ([`check_drive_response`] does not know the id, so it builds with `None`, and `open_read`,
    /// which can look up the name, swaps it in). **Do not substitute the id** — showing
    /// `1a2B3c…` is just noise to the user (the same reason as #1427), so when it could not be
    /// looked up, it falls back to wording that does not mention the name.
    ///
    /// [`check_drive_response`]: crate::infrastructure::google_drive_filesystem::provider::check_drive_response
    #[error("Google Drive item has no binary content to download: {0:?}")]
    GoogleDriveNotDownloadable(Option<String>),
    /// The export of a Google native format (`files/{id}/export`) exceeded the limit (#1874).
    ///
    /// Drive limits `export` to 10 MB, and above that it returns 403
    /// `exportSizeLimitExceeded`. **It is the same 403 as
    /// [`AppError::GoogleDriveNotDownloadable`], but the user's next step differs** — that one is
    /// a kind that "cannot be taken out of Drive" and does not change however many times you try,
    /// whereas this one is "too large to convert", and the item itself can be downloaded from the
    /// browser. If they were not separated and fell to the raw JSON, it would reopen the hole
    /// that #1868 closed: "making a 403 read as fixable by signing in again".
    ///
    /// `0` is the name of the item shown to the user. `None` is the case where it could not be
    /// resolved, and the convention is the same as for [`AppError::GoogleDriveNotDownloadable`]
    /// (**do not substitute the id**).
    #[error("Google Drive export exceeds the size limit: {0:?}")]
    GoogleDriveExportTooLarge(Option<String>),
    #[error("Dropbox error: {0}")]
    DropboxError(ErrorDetail),
    #[error("Box error: {0}")]
    BoxError(ErrorDetail),
    /// An error of the pCloud API (#2534). pCloud returns HTTP 200 even on failure and conveys
    /// success or failure with the `result` in the body. What goes here is the remaining failures
    /// that could not be mapped to an expired authentication (→ `Unauthorized`) or a missing item
    /// (→ `PathNotFound`).
    #[error("pCloud error: {0}")]
    PCloudError(ErrorDetail),
    /// An error of the MEGA API (#2536). The MEGA API returns HTTP 200 even on failure and
    /// conveys success or failure with a negative code in the body. What goes here is the
    /// remaining failures that could not be mapped to a missing item (→ `PathNotFound`),
    /// permissions (→ `PermissionDenied`), an existing item (→ `AlreadyExists`) or an expired
    /// session (→ `Unauthorized`) (storage and transfer quotas, integrity, account suspension,
    /// and so on).
    #[error("MEGA error: {0}")]
    MegaError(ErrorDetail),
    #[error("Unsupported operation")]
    Unsupported,

    /// A `search://` search cannot be run with that combination of base and conditions
    /// (#652 / #1301). `0` is **a reason sentence already localized for display** (such as
    /// "Content search is not available on the cloud"). Unlike many other variants, which
    /// substitute an English internal message, this becomes a sentence shown to the user as is.
    ///
    /// There are 2 sources, and the distinction corresponds to "what cannot be used":
    ///
    /// - **Location**: the resolution of the search scheme (`SearchSchemeProvider`). The exit for
    ///   when no backend took over the base.
    /// - **Conditions**: the `create` of the search backend (`CloudSearchBackend`). Whether the
    ///   conditions are allowed cannot be known without asking the capability declaration of the
    ///   base FS, and resolving that requires authentication, so it cannot be decided at the
    ///   registry stage (#1301).
    ///
    /// Changing the search term or conditions lets the user proceed, so it is a toast that does
    /// not block the operation (`Recoverable`).
    #[error("Search is not supported here: {0}")]
    SearchUnsupported(ErrorDetail),

    /// An item with the same name exists at the destination and overwrite was chosen, but the
    /// storage location does not support overwriting (copy #1102 / move #1124). `0` is the name of
    /// the target item.
    ///
    /// Microsoft Graph's `@microsoft.graph.conflictBehavior=replace` **works only for files**
    /// (a folder conflict is treated as `fail`), and **OneDrive Consumer does not support the
    /// parameter at all**. Both are combinations in which "overwrite was requested but it always
    /// fails on the Graph side", so instead of showing a wasted round trip and a raw API error,
    /// it is stopped with this error before sending. Switching to skip or to a different name
    /// lets the user proceed, so it is a toast (Recoverable).
    #[error("Overwrite is not supported for: {0}")]
    OverwriteUnsupported(String),

    /// A file of 4 GiB or more was to be written to a FAT / FAT32 destination (#3375). It is
    /// refused before the first byte: measured, the write otherwise runs about 4 GB and fails with
    /// OS error 112 (`ERROR_DISK_FULL`, misleading), leaving a half file at the destination.
    /// It is `Blocking` (a modal with the file name): an extraction stops here and the user has to
    /// be told which entry did not fit. A transfer shows it in the result list instead
    /// (`report_will_explain`).
    #[error("{name} is too large for the {file_system} destination")]
    FileTooLargeForFileSystem { name: String, file_system: String },

    /// A shell namespace item is **not enumerable** (#1572). `0` is the display name (the parsing
    /// name if it cannot be obtained).
    ///
    /// The shell has items that "can be resolved as a parsing name but cannot be bound to an
    /// enumeration handler". Measured (development machine, 2026-08-12):
    ///
    /// - `::{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}` (the Control Panel for the Start menu) and some
    ///   Control Panel applets (such as Internet Options) → `0x80070490`
    /// - File items such as `.lnk` / `.url` → `0x80004005`
    ///
    /// It is separate from [`AppError::Io`] because **this is not an I/O failure but lack of
    /// support**. Showing the raw COM message
    /// (`"Failed to bind to enum handler: 要素が見つかりません。 (0x80070490)"`) in a modal does
    /// not lead to the user's next step. Going back is enough, so it is a toast (`Recoverable`),
    /// and the HRESULT is left in the log for diagnosis.
    ///
    /// Note that the result does not change with the other route, `BHID_SFObject` →
    /// `IShellFolder::EnumObjects` (measured: for over 120 items under the desktop, whether each
    /// could be enumerated and the counts matched exactly on both routes).
    #[error("Shell location cannot be listed: {0}")]
    ShellEnumUnsupported(String),

    /// An attempt was made to open a Recycle Bin item (#1672). A Recycle Bin item is **not
    /// something to open** — Explorer does not descend into it either, and does not run deleted
    /// files.
    ///
    /// It takes no arguments because **this route has no name that can be shown to the user**.
    /// What arrives as the navigation target is the internal representation
    /// `C:\$Recycle.Bin\{SID}\$R02NTE6`, and taking `file_name()` gives only the obscure name
    /// `$R02NTE6` (the original name exists only in the shell's `SIGDN_PARENTRELATIVEFORUI`,
    /// #1564). Keeping the internal representation out of the wording is itself the point of this
    /// Issue, so the name is not included and only the next step (Restore) is conveyed.
    ///
    /// It only stops and no recovery is needed, so it is a toast (`Recoverable`).
    #[error("Recycle Bin items cannot be opened")]
    RecycleBinItemNotOpenable,

    /// In a restore from the Recycle Bin, some (or all) of the targets could not be restored
    /// (#563 / #1326). `0` is the number that could not be restored.
    ///
    /// An item whose original location is lost cannot be restored even in Explorer, and only some
    /// of a multi-selection can end up in this state. The count is carried by type in order to
    /// **place the side that builds the message inside i18n** — formerly a Japanese sentence was
    /// put into [`AppError::PathNotFound`], which on an English locale was mixed into
    /// `Path not found: ごみ箱内に復元対象が…` (the Japanese part means "no restore targets in
    /// the Recycle Bin") and also presented something that is not a path as a path.
    #[error("Failed to restore {0} item(s) from the Recycle Bin")]
    RestoreFailed(usize),

    /// In the permanent deletion of Recycle Bin items, some (or all) of the targets were **not
    /// found in the Recycle Bin** (#1600). `0` is the number not found.
    ///
    /// It happens when Explorer or the like deleted them first, between opening the list and
    /// executing. **Choosing "No" in the shell's confirmation dialog does not come here** — even
    /// that choice makes `IContextMenu::InvokeCommand` return success, and whether anything was
    /// deleted does not show in the return value (measured). A cancel is not a failure, so since
    /// the two cannot be told apart, only "not found" is counted.
    #[error("Failed to permanently delete {0} item(s) from the Recycle Bin")]
    RecycleBinDeleteFailed(usize),

    /// Launching an external app (desktop Office / the default browser) failed (#857).
    /// The string is the URI scheme that was about to be launched (`ms-excel` and so on). The
    /// main cause is an unregistered scheme = the target app not being installed, so the user is
    /// told with a toast without blocking the operation.
    #[error("Failed to open externally: {0}")]
    ExternalOpenFailed(String),

    /// Launching as an administrator failed for a reason other than UAC consent (#1360).
    /// The string is the Win32 failure reason (for display).
    ///
    /// It is separate from [`AppError::ExternalOpenFailed`] because the wording of that one is
    /// "Check that the corresponding app is installed" — showing it for a failure that is **not a
    /// missing installation** (elevation prohibited by group policy, for example) would send the
    /// user to investigate a cause that does not exist. When every candidate is exhausted because
    /// nothing is installed, it stays that one.
    ///
    /// Choosing "No" at UAC does not come here — it is the user's intent, not a failure, so the
    /// launching side ends without notifying, as `TerminalLaunch::Cancelled`.
    #[error("Failed to launch elevated: {0}")]
    ElevationFailed(String),

    /// There was no **trustworthy executable** that could be launched as an administrator
    /// (#1360 / PR #1629).
    ///
    /// A candidate was found, but it was not used for elevation because the executable was in a
    /// place a non-administrator could replace. The "Check that it is installed" of
    /// [`AppError::ExternalOpenFailed`] does not convey that **the executable existed but was not
    /// used**, and would send the user to investigate a cause that does not exist.
    #[error("No trustworthy program to launch elevated")]
    ElevationUntrusted,

    /// The URL for opening in an external app / browser could not be prepared in the first place
    /// (#858). An item in a place that has no Web URL, such as inside an archive, or an item whose
    /// URL could not be resolved. It is distinguished from [`AppError::ExternalOpenFailed`],
    /// "a launch was attempted and failed". It is for notification only, to keep the execution
    /// from looking unresponsive, and does not block the operation itself.
    #[error("No external open target available")]
    ExternalOpenUnavailable,

    /// No app that answers the `edit` verb (`E`) is associated with the extension (#1886).
    ///
    /// It is **kept separate from [`AppError::Io`] because this is not an I/O failure but the
    /// absence of an association**. `ShellExecuteW` returns 31 (`SE_ERR_NOASSOC`) for an
    /// extension that has no `edit` (measured in the same environment; no modal appears for an
    /// extension without an association). If it were folded in, the toast would become "An I/O
    /// error occurred: ShellExecuteW failed with error code: 31", which does not connect to the
    /// action the user can take next (set up an association).
    ///
    /// It takes no arguments. **Adding the extension would not change the next step**, and the
    /// target is always the single item at the cursor row, so the user can see which file they
    /// pressed it on.
    ///
    /// It only failed to open and does not block the operation, so it is a toast
    /// (`Recoverable`).
    #[error("No application is associated with the edit action")]
    EditActionUnavailable,

    /// The target of a shortcut (`.lnk`) cannot be reached (a broken link, #1054).
    /// `0` is the target path for display. Delegating to the shell would bring up a repair
    /// dialog, so the notification is done in-house. It only failed to open and does not block
    /// the operation, so it is a toast.
    #[error("Shortcut target not found: {0}")]
    ShortcutTargetNotFound(String),

    /// The target of a symbolic link on a remote file system (SFTP) does not exist (#2879).
    /// `0` is the link's own name: the target string is not read. A toast, like
    /// [`ShortcutTargetNotFound`](Self::ShortcutTargetNotFound).
    #[error("Symbolic link target not found: {0}")]
    SymlinkTargetNotFound(String),

    /// The target of a symbolic link on a remote file system could not be checked, for a reason
    /// other than "not found" (permission, connection; #2879). `0` is the link's name. The cause
    /// is logged.
    #[error("Symbolic link target could not be checked: {0}")]
    SymlinkTargetUnreadable(String),

    /// The privilege needed to create a symbolic link is missing (#1342; os error 1314 =
    /// ERROR_PRIVILEGE_NOT_HELD). It can be created by enabling developer mode or launching as an
    /// administrator. It does not block the operation, so it is a toast.
    #[error("Creating a symbolic link requires developer mode or elevation")]
    LinkPrivilegeRequired,
    /// The source and destination of a hard link are on different volumes (#1342; os error 17 =
    /// ERROR_NOT_SAME_DEVICE).
    #[error("Hard links can only be created within the same volume")]
    HardLinkAcrossVolumes,
    /// The existing item that would be "overwritten" at the link's destination is the link target
    /// itself (#1342, PR#2095 review P1). The initial destination in single-pane mode is the
    /// source folder itself, so this happens when overwrite is chosen with the default. Replacing
    /// it would lose the original data (for a hard link, the original is deleted and creation
    /// fails; for a symbolic link, it becomes self-referential), so it is refused. `0` is the
    /// item name. The user can proceed with skip or a different name, so it is a toast.
    #[error("Cannot replace the link target with a link to itself: {0}")]
    LinkReplacesSource(String),
    /// The "overwrite" of a link failed, and the existing item that had been set aside could not
    /// be put back under its original name `name` (#2359). The existing item remains at the
    /// destination under the name `kept_as`. `cause` is the original failure that stopped the
    /// replacement.
    ///
    /// It cannot be put back when the place to put it back is occupied (a junction's container
    /// that could not be removed was left behind — measured — or another process created the same
    /// name), or when the rename itself is refused. `kept_as` is the set-aside name
    /// (`name.replaced`). If only `cause` were returned without wrapping, the user would have no
    /// way to learn that the name of their own file changed (previously the failure to put it
    /// back appeared only in the log).
    ///
    /// The name of the user's file has changed, so it is a modal (`Blocking`) to make sure it is
    /// read. [`root_cause`](Self::root_cause) is not stripped — dispatching is done by this state,
    /// not by the cause.
    ///
    /// `link_left` is `Some` (#2365) only when the link created could not be removed in the
    /// rollback either and was recorded in the results as remaining (or possibly remaining) under
    /// the original name (#2362, #2369). The wording tells the user that "what is at the original
    /// name is the link that was created" and why it could not be removed. If it could be
    /// matched, it is `confirmed`; if the query failed and could not be verified, it is conveyed
    /// as "may remain". If it had been replaced by another item, or is certainly gone, it does
    /// not appear in the results, so it is `None`.
    #[error(
        "Could not put {name} back; it was kept as {kept_as}: {cause}{}",
        link_left_suffix(.link_left.as_ref())
    )]
    LinkReplaceKeptAside {
        name: String,
        kept_as: String,
        cause: std::sync::Arc<AppError>,
        link_left: Option<LeftLink>,
    },

    /// The "Undo" of a link creation left some links undeleted (#2369).
    ///
    /// Undo matches the record taken right after creation (`LinkIdentity`) against the current
    /// item and sends to the Recycle Bin **only those it could verify to be the same item**.
    /// There are 2 kinds that are left:
    ///
    /// - `replaced` … it had been replaced by another item. Deleting it would delete the user's
    ///   item (created by another process). It is treated as settled as far as Undo is concerned
    ///   (running it again gives the same result).
    /// - `held` … the query failed and identity could not be verified. It is left on the Undo side
    ///   without deleting, so it can be deleted by "Undo" again after the connection returns.
    ///
    /// An empty string for either means none (it is not created with both empty). The value is
    /// the names folded with [`summarize_names`].
    ///
    /// The operation can continue, but it is a **modal** (`Blocking`). It is a notification that
    /// must be read, telling which links were left and the next step for `held` ("Undo" again
    /// after the connection returns), and it does not fit in a toast — measured on a real device
    /// (2026-10-03), it was cut off at "In Undo, the following link had been replaced by anoth…"
    /// and the names could not be read (the same reason as #1706 / #1868).
    #[error("Some links were not removed by undo{}{}", link_undo_part("replaced by another item", .replaced), link_undo_part("could not be checked", .held))]
    LinkUndoIncomplete { replaced: String, held: String },

    #[error("SMB connection error: {message}")]
    SmbConnectionError {
        message: ErrorDetail,
        win32_code: Option<u32>,
    },

    #[error("SMB authentication error: {server}")]
    SmbAuthError { server: String },

    #[error("SMB timeout: {server}")]
    SmbTimeout { server: String },

    /// The reachability probe before enumeration found that the server does not respond (#1376).
    /// It exists to fail without waiting for the OS's long timeout, and a retry can fix it.
    #[error("Network unreachable: {server}")]
    NetworkUnreachable { server: String },
}

/// The severity of an error (recoverability). It is used as the single criterion that decides
/// the notification route on the UI side (toast vs. modal dialog). `ErrorPresenter::notify_parts`
/// branches on this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSeverity {
    /// An informational notice that is not a failure, such as a user-initiated cancel.
    /// → an info toast (non-blocking).
    Notice,
    /// A recoverable error that does not block the operation, such as a retry under a different
    /// name or a notice of non-support. → an error toast.
    Recoverable,
    /// An error after which the operation cannot continue and that needs the user's confirmation
    /// or action. → a modal dialog.
    Blocking,
}

/// Builds the list of names to put in an error message (#1706).
///
/// **The limit exists because the container of the message has a limit.** A selection can be
/// hundreds of items, and a plain `join` would stretch the modal off the screen. Up to the first
/// [`NAME_LIST_LIMIT`] names are listed and the rest are shown as `…` (`…` needs no translation,
/// so the count is not substituted into the translated text).
///
/// If there were several builders, only one of them would have the limit, so this is made the
/// only way to build it.
pub fn summarize_names<I, S>(names: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::new();
    let mut extra = false;
    for name in names {
        if out.len() == NAME_LIST_LIMIT {
            extra = true;
            break;
        }
        out.push(name.as_ref().to_string());
    }
    let joined = out.join(", ");
    if extra {
        format!("{joined}, …")
    } else {
        joined
    }
}

/// The limit on the names listed by [`summarize_names`].
const NAME_LIST_LIMIT: usize = 5;

/// A link that could not be removed in the rollback of a link replacement and remained under the
/// original name (#2365; the `link_left` of [`AppError::LinkReplaceKeptAside`]).
#[derive(Debug)]
pub struct LeftLink {
    /// The reason the link could not be removed.
    pub cause: std::sync::Arc<AppError>,
    /// Whether this link can be removed with "Undo". Even if it appears in the results, a failed
    /// Redo does not appear in the Undo history in the first place (`split_history_outcome`), so
    /// only the failure of a Redo makes it `false` (even if the replacement had succeeded earlier
    /// in the same job, the link that remained goes into the history separately from the link
    /// that was replaced; #2380).
    /// If it were written as "Undo can remove it" merely because it appeared there, the user
    /// would go looking for an Undo that has no effect.
    pub undoable: bool,
    /// Whether it could be verified that what is at the original name is the link that was
    /// created. `false` means the query failed and could not be verified — it may not remain
    /// (#2369).
    pub confirmed: bool,
}

/// One section of the `Display` of [`AppError::LinkUndoIncomplete`]. An empty string if empty.
fn link_undo_part(reason: &str, names: &str) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!("; {reason}: {names}")
    }
}

/// The suffix, in the `Display` of [`AppError::LinkReplaceKeptAside`] (the raw wording of logs
/// and completion notifications), that attaches the link which could not be removed in the
/// rollback and remained (#2365). Empty if nothing remained.
fn link_left_suffix(link_left: Option<&LeftLink>) -> String {
    match link_left {
        Some(left) if left.confirmed => format!(
            "; the created link is left under the original name{}: {}",
            if left.undoable {
                " (undo removes it)"
            } else {
                ""
            },
            left.cause
        ),
        Some(left) => format!(
            "; the created link may be left under the original name (could not be checked){}: {}",
            if left.undoable {
                " (undo removes it if it is still there)"
            } else {
                ""
            },
            left.cause
        ),
        None => String::new(),
    }
}

impl AppError {
    /// Turns an `io::Error` back into an `AppError`. **An `AppError` carried through a writer
    /// (`Write`) has its wrapper removed and is restored** (#1477).
    ///
    /// `Write::flush` can return only an `io::Error`, so a writer that commits on flush (the
    /// archive's `StagedWriter`) returns the error wrapped in `io::Error::other(AppError)`. If the
    /// side receiving the flush wraps it again with `AppError::Io`, the wording reaches the user
    /// through `Display` (for logs; the i18n key appears as is). **Route flush failures through
    /// here.**
    pub fn from_io(e: io::Error) -> Self {
        if !e.get_ref().is_some_and(|inner| inner.is::<AppError>()) {
            return AppError::Io(e);
        }
        match e.into_inner().map(|inner| inner.downcast::<AppError>()) {
            Some(Ok(app)) => *app,
            // This cannot happen because the type was checked just before. Even if it did, the
            // failure is not discarded.
            Some(Err(other)) => AppError::Io(io::Error::other(other)),
            None => AppError::Io(io::Error::from(io::ErrorKind::Other)),
        }
    }

    /// An `io::Error` that shows the wording of this error and stays `AppError::Io` on the way back
    /// (#2972).
    ///
    /// For a transport (`Write`, an upload stream) that reports a protocol failure as an I/O one.
    /// `io::Error::other(self)` would keep the wording too, but `from_io` restores the variant, so
    /// `severity()` and `is_connection_lost()` would then treat the same failure differently
    /// depending on whether it surfaced in `write` or in `flush`.
    pub fn to_io_error(&self, kind: io::ErrorKind) -> io::Error {
        match self {
            // What comes back is shown through `error-io` again, so this one's wording goes in
            // without it: otherwise the prefix would appear twice.
            AppError::Io(e) => io_message(e).into_io(kind),
            other => other.as_detail().into_io(kind),
        }
    }

    /// Returns the **real failure reason** with the wrapper stripped (#1802). If it is not
    /// wrapped, it is itself.
    ///
    /// [`AppError::Unresolved`] is a wrapper that only carries the provenance "it was held
    /// without going through resolution", so **every decision that dispatches on the variant goes
    /// through here**. If it is passed through as is, the branch would differ for the same reason
    /// depending on whether it came via a tab or via the address bar — `presence_from_app_error`
    /// is an example, and left wrapped, "certainly absent" turns into "undeterminable".
    ///
    /// The exception is `exists_from_lookup` (#2163), which folds "the result of a query". The
    /// placeholder that creates the wrapper has not performed a query, so there the provenance
    /// itself is the basis for "unknown".
    pub fn root_cause(&self) -> &AppError {
        match self {
            AppError::Unresolved(inner) => inner.root_cause(),
            other => other,
        }
    }

    /// Returns the wording of this error as **detail text to substitute into the wording of
    /// another error** (#2359).
    ///
    /// Resolution is done at display time (the convention of [`ErrorDetail`]). Even when the
    /// arguments are nested with wording to translate (the detail text of `AuthenticationError`,
    /// the `cause` of a wrapped partial failure, and so on), it is carried as the key — formerly
    /// (#2359) an argument could hold only an already resolved string, and in that case it fell
    /// to the `Display` meant for logs, so the raw key appeared on screen (#2363).
    pub fn as_detail(&self) -> ErrorDetail {
        ErrorDetail::Localized {
            key: self.message_key(),
            args: self.message_args(),
        }
    }

    /// Returns the i18n message key. This is the single source of the variant → key mapping, and
    /// it must not be re-enumerated on the notification side (`ErrorPresenter`).
    pub fn message_key(&self) -> &'static str {
        match self {
            // The wrapper is not shown to the user. The wording is the same as when the same
            // location is typed directly into the address bar.
            AppError::Unresolved(inner) => inner.message_key(),
            AppError::Io(_) => "error-io",
            AppError::PermissionDenied(_) => "error-permission-denied",
            AppError::PathNotFound(_) => "error-path-not-found",
            AppError::AlreadyExists(_) => "error-already-exists",
            AppError::ServerRenamed { .. } => "error-server-renamed",
            AppError::AuthenticationError(_) => "error-authentication",
            AppError::AuthenticationCancelled => "error-authentication-cancelled",
            // Dropbox has no secret (PKCE) and its registration target is `dropbox.client_id` in the
            // settings list, so the common wording "client_id / client_secret in the settings
            // dialog under "{service}"" does not apply (#2821).
            AppError::CredentialsNotConfigured(service)
                if service == crate::domain::auth::ServiceType::Dropbox.brand_name() =>
            {
                "error-credentials-not-configured-dropbox"
            }
            AppError::CredentialsNotConfigured(_) => "error-credentials-not-configured",
            AppError::ConnectionNotRegistered(_) => "error-connection-not-registered",
            AppError::ConnectionAmbiguous { .. } => "error-connection-ambiguous",
            AppError::DeviceNotConnected(_) => "error-device-not-connected",
            AppError::NoMediaInDrive(_) => "error-no-media-in-drive",
            AppError::DeviceUnresponsive(_) => "error-device-unresponsive",
            AppError::DeviceBusy(_) => "error-device-busy",
            AppError::DeviceStorageUnavailable(_) => "error-device-storage-unavailable",
            AppError::Unauthorized => "error-unauthorized",
            AppError::FileSystemRetired(_) => "error-filesystem-retired",
            AppError::AuthorizationScopeInsufficient(_) => "error-scope-insufficient",
            AppError::InvalidPath(_) => "error-invalid-path",
            AppError::UnsupportedScheme(_) => "error-unsupported-scheme",
            AppError::UnsupportedUrl(_) => "error-unsupported-url",
            AppError::SharingLinkHasNoChildren(_) => "error-sharing-link-no-children",
            AppError::VolumeLabelNotFound(_) => "error-volume-label-not-found",
            AppError::VolumeLabelAmbiguous { .. } => "error-volume-label-ambiguous",
            AppError::AliasSubpathUnsupported(_) => "error-alias-subpath-unsupported",
            // "Start with `\`" does not apply to `~` (`\~` would be meaningless). The comparison is
            // written with a character because every string literal in this function is checked as
            // a catalog key.
            AppError::LocationAliasNotFound(alias) if alias.starts_with('~') => {
                "error-location-alias-not-found"
            }
            AppError::LocationAliasNotFound(_) => "error-location-alias-not-found-root-hint",
            AppError::SharingLinkNotInAccount(_) => "error-sharing-link-not-in-account",
            AppError::InvalidFileName(_) => "error-invalid-file-name",
            AppError::UntrashableName(_) => "error-untrashable-name",
            AppError::VirtualTrashTooLarge { .. } => "error-virtual-trash-too-large",
            AppError::ItemsNotDeleted(_) => "error-items-not-deleted",
            AppError::ItemsNotDeletedAccessDenied(_) => "error-items-not-deleted-access-denied",
            AppError::WriteAccessDenied(_) => "error-write-access-denied",
            AppError::ItemsNotDeletedInUse { .. } => "error-items-not-deleted-in-use",
            AppError::FileInUse { .. } => "error-file-in-use",
            AppError::ItemsNotTransferred(_) => "error-items-not-transferred",
            AppError::AttributesNotChanged { mixed: false, .. } => "error-attributes-not-changed",
            AppError::AttributesNotChanged { mixed: true, .. } => {
                "error-attributes-not-changed-mixed"
            }
            AppError::TimestampsNotChanged { mixed: false, .. } => "error-timestamps-not-changed",
            AppError::TimestampsNotChanged { mixed: true, .. } => {
                "error-timestamps-not-changed-mixed"
            }
            AppError::ItemsNotSynced { mixed: false, .. } => "error-items-not-synced",
            AppError::ItemsNotSynced { mixed: true, .. } => "error-items-not-synced-mixed",
            AppError::TextUndecodable { .. } => "error-text-undecodable",
            AppError::TextUnmappable { .. } => "error-text-unmappable",
            AppError::TextFileTooLarge { .. } => "error-text-file-too-large",
            AppError::TextNotConverted { mixed: false, .. } => "error-text-not-converted",
            AppError::TextNotConverted { mixed: true, .. } => "error-text-not-converted-mixed",
            AppError::ImageNotRotated { mixed: false, .. } => "error-image-not-rotated",
            AppError::ImageNotRotated { mixed: true, .. } => "error-image-not-rotated-mixed",
            AppError::ImageRotateFailed(_) => "error-image-rotate-failed",
            AppError::ImageRotateLink(_) => "error-image-rotate-link",
            AppError::DecryptKeyUnavailable => "error-decrypt-key-unavailable",
            AppError::AclNotAdjusted(_) => "error-acl-not-adjusted",
            AppError::UnaddressableDestination(_) => "error-unaddressable-destination",
            AppError::OperationCancelled => "error-operation-cancelled",
            AppError::ArchiveError(_) => "error-archive",
            AppError::ArchiveEntryTooLarge(_) => "error-archive-entry-too-large",
            AppError::UnsupportedArchiveFormat(_) => "error-archive-format-unsupported",
            AppError::ArchivePasswordRequired(_) => "error-archive-password-required",
            AppError::ArchivePasswordIncorrect(_) => "error-archive-password-incorrect",
            AppError::ArchiveIntegrityFailed(_) => "error-archive-integrity-failed",
            AppError::ArchivePasswordUnsupportedFormat(_) => {
                "error-archive-password-unsupported-format"
            }
            AppError::SplitTooManyParts(_) => "error-split-too-many-parts",
            AppError::SplitPartsMissing(_) => "error-split-parts-missing",
            AppError::SplitPartsAmbiguous(_) => "error-split-parts-ambiguous",
            AppError::ConfigError(_) => "error-config",
            AppError::Unknown(_) => "error-unknown",
            AppError::InternalError(_) => "error-internal",
            AppError::SharePointError(_) => "error-sharepoint",
            AppError::OneDriveError(_) => "error-onedrive",
            AppError::GoogleDriveError(_) => "error-google-drive",
            AppError::GoogleDriveNotDownloadable(name) => match name {
                Some(_) => "error-google-drive-not-downloadable-named",
                None => "error-google-drive-not-downloadable",
            },
            AppError::GoogleDriveExportTooLarge(name) => match name {
                Some(_) => "error-google-drive-export-too-large-named",
                None => "error-google-drive-export-too-large",
            },
            AppError::DropboxError(_) => "error-dropbox",
            AppError::BoxError(_) => "error-box",
            AppError::PCloudError(_) => "error-pcloud",
            AppError::MegaError(_) => "error-mega",
            AppError::Unsupported => "error-unsupported",
            AppError::SearchUnsupported(_) => "error-search-unsupported",
            AppError::OverwriteUnsupported(_) => "error-overwrite-unsupported",
            AppError::FileTooLargeForFileSystem { .. } => "error-file-too-large-for-fs",
            AppError::ShellEnumUnsupported(_) => "error-shell-enum-unsupported",
            AppError::RecycleBinItemNotOpenable => "error-recycle-bin-item-not-openable",
            AppError::RestoreFailed(_) => "error-restore-failed",
            AppError::RecycleBinDeleteFailed(_) => "error-recycle-bin-delete-failed",
            AppError::ExternalOpenFailed(_) => "error-external-open",
            AppError::ElevationFailed(_) => "error-elevation-failed",
            AppError::ElevationUntrusted => "error-elevation-untrusted",
            AppError::ExternalOpenUnavailable => "error-external-open-unavailable",
            AppError::EditActionUnavailable => "error-edit-action-unavailable",
            AppError::ShortcutTargetNotFound(_) => "error-shortcut-target-not-found",
            AppError::SymlinkTargetNotFound(_) => "error-symlink-target-not-found",
            AppError::SymlinkTargetUnreadable(_) => "error-symlink-target-unreadable",
            AppError::LinkPrivilegeRequired => "error-link-privilege-required",
            AppError::HardLinkAcrossVolumes => "error-hardlink-across-volumes",
            AppError::LinkReplacesSource(_) => "error-link-replaces-source",
            AppError::LinkReplaceKeptAside {
                link_left: None, ..
            } => "error-link-replace-kept-aside",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: true,
                        confirmed: true,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-left",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: false,
                        confirmed: true,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-left-no-undo",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: true,
                        confirmed: false,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-maybe-left",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: false,
                        confirmed: false,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-maybe-left-no-undo",
            AppError::LinkUndoIncomplete { replaced, held } => {
                match (replaced.is_empty(), held.is_empty()) {
                    (false, true) => "error-link-undo-replaced",
                    (true, false) => "error-link-undo-held",
                    (false, false) => "error-link-undo-replaced-and-held",
                    // The creator (`UndoLinksJob`) does not create it with both empty (the arguments
                    // of the wording would be missing).
                    (true, true) => {
                        debug_assert!(false, "LinkUndoIncomplete has replaced or held");
                        "error-link-undo-replaced-and-held"
                    }
                }
            }
            AppError::SmbConnectionError { .. } => "error-smb-connection",
            AppError::SmbAuthError { .. } => "error-smb-auth",
            AppError::SmbTimeout { .. } => "error-smb-timeout",
            AppError::NetworkUnreachable { .. } => "error-network-unreachable",
        }
    }

    /// Returns the named arguments (the `{$name}` placeholders) to substitute into the i18n
    /// message. It pairs with `message_key()`, and `ErrorPresenter::localize` resolves it in the
    /// current locale. A message that takes no arguments returns the equivalent of an empty slice
    /// (an empty `Vec`).
    ///
    /// **The values are [`ErrorDetail`], not already resolved strings** (#1652). Wording written
    /// by a developer is carried as the key and resolved at display time — if it were resolved at
    /// creation, then across a language switch only the outer part would become the new language
    /// and the two would be mixed. Things that are not a target of translation, such as paths and
    /// item names, are [`ErrorDetail::Raw`].
    pub fn message_args(&self) -> Vec<(&'static str, ErrorDetail)> {
        match self {
            // Since the key is taken from the inner error, the arguments must also be taken from
            // the inner one, or the substitution does not match up.
            AppError::Unresolved(inner) => inner.message_args(),
            AppError::Io(e) => vec![("message", io_message(e))],
            AppError::PermissionDenied(p) => vec![("message", p.clone().into())],
            AppError::PathNotFound(p) => vec![("message", p.clone().into())],
            AppError::AlreadyExists(p) => vec![("message", p.clone().into())],
            AppError::ServerRenamed { requested, actual } => vec![
                ("requested", requested.clone().into()),
                ("actual", actual.clone().into()),
            ],
            AppError::AuthenticationError(m) => vec![("message", m.clone())],
            AppError::AuthenticationCancelled => vec![],
            AppError::CredentialsNotConfigured(service) => {
                vec![("service", service.clone().into())]
            }
            AppError::ConnectionNotRegistered(endpoint) => {
                vec![("endpoint", endpoint.clone().into())]
            }
            AppError::ConnectionAmbiguous { endpoint, count } => vec![
                ("endpoint", endpoint.clone().into()),
                ("count", count.to_string().into()),
            ],
            AppError::DeviceNotConnected(name) => vec![("name", name.clone().into())],
            AppError::NoMediaInDrive(name) => vec![("name", name.clone().into())],
            AppError::DeviceUnresponsive(name) => vec![("name", name.clone().into())],
            AppError::DeviceBusy(name) => vec![("name", name.clone().into())],
            AppError::DeviceStorageUnavailable(name) => vec![("name", name.clone().into())],
            // It has the dedicated key `error-unauthorized`, so there are no arguments to
            // substitute (#1652). Formerly the fixed text "Unauthorized" was substituted into
            // `error-authentication`, and English leaked even in ja as
            // `認証エラー: Unauthorized` ("authentication error: Unauthorized").
            AppError::Unauthorized => vec![],
            AppError::FileSystemRetired(endpoint) => vec![("endpoint", endpoint.clone().into())],
            AppError::AuthorizationScopeInsufficient(service) => {
                vec![("service", service.clone().into())]
            }
            AppError::InvalidPath(p) => vec![("message", p.clone())],
            AppError::UnsupportedScheme(scheme) => vec![("scheme", scheme.clone().into())],
            AppError::UnsupportedUrl(url) => vec![("url", url.clone().into())],
            AppError::SharingLinkHasNoChildren(name) => vec![("name", name.clone().into())],
            AppError::VolumeLabelNotFound(label) => vec![("label", label.clone().into())],
            AppError::VolumeLabelAmbiguous { label, roots } => {
                vec![
                    ("label", label.clone().into()),
                    ("roots", roots.join(", ").into()),
                ]
            }
            AppError::AliasSubpathUnsupported(alias) => vec![("alias", alias.clone().into())],
            AppError::LocationAliasNotFound(alias) => vec![("alias", alias.clone().into())],
            AppError::SharingLinkNotInAccount(url) => vec![("url", url.clone().into())],
            AppError::InvalidFileName(n) => vec![("name", n.clone())],
            AppError::UntrashableName(names) => vec![("names", names.clone().into())],
            AppError::VirtualTrashTooLarge { names, limit } => vec![
                ("names", names.clone().into()),
                ("limit", limit.clone().into()),
            ],
            AppError::ItemsNotDeleted(names) => vec![("names", names.clone().into())],
            AppError::ItemsNotDeletedAccessDenied(names) => vec![("names", names.clone().into())],
            AppError::WriteAccessDenied(path) => vec![("path", path.clone().into())],
            AppError::ItemsNotDeletedInUse { names, apps } => {
                vec![
                    ("names", names.clone().into()),
                    ("apps", apps.clone().into()),
                ]
            }
            AppError::FileInUse { name, apps } => {
                vec![("name", name.clone().into()), ("apps", apps.clone().into())]
            }
            AppError::ItemsNotTransferred(names) => vec![("names", names.clone().into())],
            AppError::AttributesNotChanged { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::TimestampsNotChanged { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::ItemsNotSynced { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", (**cause).clone()),
                ]
            }
            AppError::TextUndecodable { encoding } => vec![("encoding", encoding.clone().into())],
            AppError::TextUnmappable { ch, target } => {
                vec![("ch", ch.clone().into()), ("target", target.clone().into())]
            }
            AppError::TextFileTooLarge { limit_mib } => {
                vec![("limit_mib", limit_mib.to_string().into())]
            }
            AppError::TextNotConverted { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::ImageNotRotated { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::ImageRotateFailed(name) => vec![("name", name.clone().into())],
            AppError::ImageRotateLink(name) => vec![("name", name.clone().into())],
            AppError::DecryptKeyUnavailable => vec![],
            AppError::AclNotAdjusted(names) => vec![("names", names.clone().into())],
            AppError::UnaddressableDestination(name) => vec![("name", name.clone().into())],
            AppError::OperationCancelled => vec![],
            AppError::ArchiveError(m) => vec![("message", m.clone())],
            AppError::ArchiveEntryTooLarge(name) => vec![("name", name.clone().into())],
            AppError::UnsupportedArchiveFormat(name) => vec![("name", name.clone().into())],
            // The 3 variants of #1397 only substitute the file name of the archive into `{$name}`,
            // so they stay `Raw` (not a target of translation).
            AppError::ArchivePasswordRequired(name) => vec![("name", name.clone().into())],
            AppError::ArchivePasswordIncorrect(name) => vec![("name", name.clone().into())],
            AppError::ArchiveIntegrityFailed(name) => vec![("name", name.clone().into())],
            // The format label ("TAR (.tar)") is a proper noun, so it is not translated = `Raw`.
            AppError::ArchivePasswordUnsupportedFormat(format) => {
                vec![("format", format.clone().into())]
            }
            AppError::SplitTooManyParts(size) => vec![("size", size.clone().into())],
            AppError::SplitPartsMissing(name) => vec![("name", name.clone().into())],
            AppError::SplitPartsAmbiguous(name) => vec![("name", name.clone().into())],
            AppError::ConfigError(m) => vec![("message", m.clone())],
            AppError::Unknown(m) => vec![("message", m.clone())],
            AppError::InternalError(m) => vec![("message", m.clone())],
            AppError::SharePointError(m) => vec![("message", m.clone())],
            AppError::OneDriveError(m) => vec![("message", m.clone())],
            AppError::GoogleDriveError(m) => vec![("message", m.clone())],
            AppError::GoogleDriveNotDownloadable(name) => match name {
                Some(n) => vec![("name", n.clone().into())],
                None => vec![],
            },
            AppError::GoogleDriveExportTooLarge(name) => match name {
                Some(n) => vec![("name", n.clone().into())],
                None => vec![],
            },
            AppError::DropboxError(m) => vec![("message", m.clone())],
            AppError::BoxError(m) => vec![("message", m.clone())],
            AppError::PCloudError(m) => vec![("message", m.clone())],
            AppError::MegaError(m) => vec![("message", m.clone())],
            AppError::Unsupported => vec![],
            AppError::SearchUnsupported(reason) => vec![("message", reason.clone())],
            AppError::OverwriteUnsupported(name) => vec![("name", name.clone().into())],
            AppError::FileTooLargeForFileSystem { name, file_system } => {
                vec![
                    ("name", name.clone().into()),
                    ("fs", file_system.clone().into()),
                ]
            }
            AppError::ShellEnumUnsupported(name) => vec![("name", name.clone().into())],
            AppError::RecycleBinItemNotOpenable => vec![],
            AppError::RestoreFailed(count) => vec![("count", count.to_string().into())],
            AppError::RecycleBinDeleteFailed(count) => vec![("count", count.to_string().into())],
            AppError::ExternalOpenFailed(scheme) => vec![("scheme", scheme.clone().into())],
            AppError::ElevationFailed(message) => vec![("message", message.clone().into())],
            AppError::ElevationUntrusted => vec![],
            AppError::ExternalOpenUnavailable => vec![],
            AppError::EditActionUnavailable => vec![],
            AppError::ShortcutTargetNotFound(path) => vec![("path", path.clone().into())],
            AppError::SymlinkTargetNotFound(name) | AppError::SymlinkTargetUnreadable(name) => {
                vec![("name", name.clone().into())]
            }
            AppError::LinkPrivilegeRequired => vec![],
            AppError::HardLinkAcrossVolumes => vec![],
            AppError::LinkReplacesSource(name) => vec![("name", name.clone().into())],
            AppError::LinkReplaceKeptAside {
                name,
                kept_as,
                cause,
                link_left,
            } => {
                let mut args = vec![
                    ("name", name.clone().into()),
                    ("kept_as", kept_as.clone().into()),
                    ("cause", cause.as_detail()),
                ];
                if let Some(left) = link_left {
                    args.push(("link_cause", left.cause.as_detail()));
                }
                args
            }
            AppError::LinkUndoIncomplete { replaced, held } => {
                let mut args = Vec::new();
                if !replaced.is_empty() {
                    args.push(("replaced", replaced.clone().into()));
                }
                if !held.is_empty() {
                    args.push(("held", held.clone().into()));
                }
                args
            }
            AppError::SmbConnectionError { message, .. } => vec![("message", message.clone())],
            AppError::SmbAuthError { server } => vec![("server", server.clone().into())],
            AppError::SmbTimeout { server } => vec![("server", server.clone().into())],
            AppError::NetworkUnreachable { server } => vec![("server", server.clone().into())],
        }
    }

    /// Returns the severity of the error (recoverability). The single criterion for choosing the
    /// UI's notification route.
    ///
    /// - `Notice`: a user-initiated cancel. It is not a failure, so an info toast.
    /// - `Recoverable`: an error that does not block the operation, such as a retry under a
    ///   different name or a notice of non-support. An error toast.
    /// - `Blocking`: every other error after which the operation cannot continue. A modal dialog
    ///   prompts for confirmation.
    pub fn severity(&self) -> ErrorSeverity {
        match self {
            // How it is shown is also matched to the inner error. If the wrapper made everything
            // `Blocking`, a cancel-derived reason would become a modal only when it came via a
            // tab.
            AppError::Unresolved(inner) => inner.severity(),
            AppError::OperationCancelled | AppError::AuthenticationCancelled => {
                ErrorSeverity::Notice
            }
            AppError::AlreadyExists(_)
            | AppError::ServerRenamed { .. }
            | AppError::Unsupported
            | AppError::SearchUnsupported(_)
            | AppError::OverwriteUnsupported(_)
            | AppError::ShellEnumUnsupported(_)
            | AppError::RecycleBinItemNotOpenable
            | AppError::ExternalOpenFailed(_)
            | AppError::ElevationFailed(_)
            | AppError::ElevationUntrusted
            | AppError::ExternalOpenUnavailable
            | AppError::EditActionUnavailable
            | AppError::ShortcutTargetNotFound(_)
            | AppError::SymlinkTargetNotFound(_)
            | AppError::SymlinkTargetUnreadable(_)
            | AppError::LinkPrivilegeRequired
            | AppError::HardLinkAcrossVolumes
            | AppError::LinkReplacesSource(_)
            | AppError::SplitTooManyParts(_)
            | AppError::SplitPartsMissing(_)
            // An operation on an invalidated FS is the result of the user disconnecting or
            // deleting it themselves, so no confirmation is requested (#1593). A modal would stack
            // up as many dialogs as there are running jobs right after the connection is removed.
            | AppError::FileSystemRetired(_)
            // A server that does not respond works on retry once the user fixes the power or the
            // cable. It is not stopped with a modal.
            | AppError::NetworkUnreachable { .. }
            // A device works on retry once the cable is reconnected (#1401).
            | AppError::DeviceNotConnected(_)
            // An empty drive works on retry once a disk is inserted (#3000).
            | AppError::NoMediaInDrive(_)
            // A device that is occupied or not responding also works on retry after unlocking it
            // or closing other apps (#2760).
            | AppError::DeviceUnresponsive(_)
            // A device in the middle of another transfer works on retry once the transfer ends
            // (#2759).
            | AppError::DeviceBusy(_)
            // A device whose storage is not visible works on retry once it is unlocked and "File
            // transfer" is chosen (#3341).
            | AppError::DeviceStorageUnavailable(_)
            | AppError::SplitPartsAmbiguous(_) => ErrorSeverity::Recoverable,
            _ => ErrorSeverity::Blocking,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `AppError` carried through `Write::flush` is restored to its original form (#1477). If
    /// it stayed wrapped in `Io`, a failure to rewrite an archive would reach the user as the raw
    /// string of an i18n key.
    #[test]
    fn from_io_unwraps_an_app_error_carried_through_a_writer() {
        // What is compared is "whether the same detail as before wrapping comes back", not the
        // wording of the key itself.
        let detail = ErrorDetail::key("error-detail-archive-write-replace-failed");
        let carried = io::Error::other(AppError::ArchiveError(detail.clone()));
        match AppError::from_io(carried) {
            AppError::ArchiveError(back) => assert_eq!(back, detail),
            other => panic!("the ArchiveError key should come back: {other:?}"),
        }
        // An ordinary I/O failure stays `Io` as before.
        let plain = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(
            matches!(AppError::from_io(plain), AppError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
    }

    /// The `Display` for logs prints **the arguments too** (#1652 / a review finding on
    /// PR #1655).
    ///
    /// There are routes that report a failure only in a log — a `jump_list` update failure is
    /// just the single line `log::debug!("… {error}")`, and dropping `("message", <Win32 error>)`
    /// would leave no way to trace what happened. It is kept in a locale-independent form (the
    /// key + `name=value`).
    #[test]
    fn display_keeps_the_detail_arguments_for_logs() {
        let err = AppError::InternalError(ErrorDetail::key_with(
            "error-detail-jump-list-update-failed",
            vec![(
                "message",
                "The system cannot find the file (0x2)".to_string(),
            )],
        ));
        assert_eq!(
            err.to_string(),
            "Internal error: error-detail-jump-list-update-failed \
             [message=The system cannot find the file (0x2)]"
        );

        // With several arguments they are separated by `, `. The order stays that of
        // `message_args()`.
        let smb = ErrorDetail::key_with(
            "error-detail-smb-other",
            vec![
                ("code", "53".to_string()),
                ("path", r"\\srv\share".to_string()),
            ],
        );
        assert_eq!(
            smb.to_string(),
            r"error-detail-smb-other [code=53, path=\\srv\share]"
        );

        // A key that takes no arguments gets no superfluous brackets.
        assert_eq!(
            ErrorDetail::key("error-detail-not-signed-in").to_string(),
            "error-detail-not-signed-in"
        );
        // `Raw` stays as is (a string from the OS or an external source that is not a target of
        // translation).
        assert_eq!(
            ErrorDetail::Raw("exit status 128".into()).to_string(),
            "exit status 128"
        );
    }

    /// The key carried inside an `io::Error` reaches `{$message}`, and the wrapping does not
    /// disturb `kind()`, which many callers dispatch on (#2972).
    #[test]
    fn io_detail_keeps_the_kind_and_hands_the_key_to_the_catalog() {
        let detail = ErrorDetail::key("error-detail-not-signed-in");
        let err = AppError::Io(detail.clone().into_io(io::ErrorKind::PermissionDenied));
        assert!(matches!(&err, AppError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied));
        assert_eq!(err.message_args(), vec![("message", detail)]);

        // An error from the OS or a library still shows its own text.
        let plain = AppError::Io(io::Error::other("os text"));
        assert_eq!(
            plain.message_args(),
            vec![("message", ErrorDetail::Raw("os text".to_string()))]
        );
    }

    /// An `AppError` wrapped with `io::Error::other` shows its own wording rather than the raw key
    /// of its detail, even through a `?` that does not go through `from_io` (#2972).
    #[test]
    fn io_message_looks_through_a_carried_app_error() {
        let inner = AppError::ArchiveError(ErrorDetail::key("error-detail-not-signed-in"));
        let expected = inner.as_detail();
        let err = AppError::from(io::Error::other(inner));
        assert_eq!(err.message_args(), vec![("message", expected)]);
    }

    /// The copy for a second recipient keeps the key and the kind; flattening it to text would put
    /// the raw key on screen (#2972).
    #[test]
    fn duplicate_io_error_keeps_the_kind_and_the_detail() {
        let detail = ErrorDetail::key("error-detail-not-signed-in");
        let original = detail.clone().into_io(io::ErrorKind::PermissionDenied);
        let copy = duplicate_io_error(&original);
        assert_eq!(copy.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(io_message(&copy), detail);

        let plain = duplicate_io_error(&io::Error::new(io::ErrorKind::NotFound, "os text"));
        assert_eq!(plain.kind(), io::ErrorKind::NotFound);
        assert_eq!(plain.to_string(), "os text");
    }

    /// A protocol failure reported through `flush` stays `Io` on the way back, as it does through
    /// `write`, while keeping the wording of the original error (#2972). Restored to its variant,
    /// the same server response would change `severity()` by the call that surfaced it.
    #[test]
    fn to_io_error_keeps_the_wording_and_stays_io_through_from_io() {
        let original = AppError::AlreadyExists("a.txt".to_string());
        let expected = original.as_detail();
        let back = AppError::from_io(original.to_io_error(io::ErrorKind::AlreadyExists));
        assert!(
            matches!(&back, AppError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists),
            "{back:?}"
        );
        assert_eq!(back.message_args(), vec![("message", expected)]);
    }

    /// The token stays out of translation but keeps its place in the arguments (#2972).
    #[test]
    fn with_diagnostic_carries_the_token_in_the_detail_argument() {
        let key = "error-detail-not-signed-in";
        assert_eq!(
            ErrorDetail::with_diagnostic(key, "udf aed: CRC"),
            ErrorDetail::Localized {
                key,
                args: vec![("detail", ErrorDetail::Raw("udf aed: CRC".to_string()))],
            }
        );
    }

    #[test]
    fn severity_classifies_cancellations_as_notice() {
        assert_eq!(
            AppError::OperationCancelled.severity(),
            ErrorSeverity::Notice
        );
        assert_eq!(
            AppError::AuthenticationCancelled.severity(),
            ErrorSeverity::Notice
        );
    }

    /// An `Io` that goes through `to_io_error` is shown through `error-io` once (#2975): a report
    /// such as an exceeded quota used to read "I/O error: I/O error: …".
    ///
    /// Fails when: the wording is wrapped in the key of `Io` a second time.
    #[test]
    fn to_io_error_of_an_io_does_not_repeat_its_prefix() {
        let detail = ErrorDetail::with_diagnostic("error-detail-seafile-quota", "token");
        let original = AppError::Io(detail.clone().into_io(io::ErrorKind::Other));
        let back = AppError::from_io(original.to_io_error(io::ErrorKind::NotFound));
        assert!(
            matches!(&back, AppError::Io(e) if e.kind() == io::ErrorKind::NotFound),
            "{back:?}"
        );
        assert_eq!(back.message_args(), vec![("message", detail)]);
    }

    /// The name that remains on the server is why `ServerRenamed` exists, so both names have to
    /// reach the sentence (#2975).
    ///
    /// Fails when: an argument name and a placeholder drift apart, or a catalog drops a name.
    #[test]
    fn server_renamed_shows_both_names_in_both_locales() {
        let err = AppError::ServerRenamed {
            requested: "new".into(),
            actual: "new (1)".into(),
        };
        assert_eq!(
            err.message_args(),
            vec![
                ("requested", ErrorDetail::Raw("new".to_string())),
                ("actual", ErrorDetail::Raw("new (1)".to_string())),
            ]
        );
        let prefix = format!("{} =", err.message_key());
        for source in [
            include_str!("../../assets/i18n/en/nextfiler.ftl"),
            include_str!("../../assets/i18n/ja/nextfiler.ftl"),
        ] {
            let line = source
                .lines()
                .find(|line| line.starts_with(&prefix))
                .expect("the message exists");
            assert!(
                line.contains("{$requested}") && line.contains("{$actual}"),
                "{line}"
            );
        }
    }

    #[test]
    fn severity_classifies_recoverable_errors() {
        assert_eq!(
            AppError::AlreadyExists("x".into()).severity(),
            ErrorSeverity::Recoverable
        );
        assert_eq!(
            AppError::ServerRenamed {
                requested: "x".into(),
                actual: "x (1)".into(),
            }
            .severity(),
            ErrorSeverity::Recoverable,
            "it replaced `AlreadyExists` at its origin, so it has to be shown the same way"
        );
        assert_eq!(AppError::Unsupported.severity(), ErrorSeverity::Recoverable);
        // A shell item that does not support enumeration (#1572). Going back is enough, so it is
        // not stopped with a modal. The shell items that matched in measurement (such as the
        // "Control Panel" in a Japanese environment) are listed in the doc comment of
        // `ShellEnumUnsupported`. This does not depend on the content of the display name, so an
        // ASCII value is enough (no Japanese literal is placed in the arguments of `AppError::*`,
        // #1652).
        assert_eq!(
            AppError::ShellEnumUnsupported("Control Panel".into()).severity(),
            ErrorSeverity::Recoverable
        );
        // An attempt to open a Recycle Bin item (#1672). It only stops the operation and no
        // recovery is needed, so it is a toast. With a modal, every press of Enter in a list of
        // deleted items would force the user to press OK.
        assert_eq!(
            AppError::RecycleBinItemNotOpenable.severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// A failure to create a link does not block the operation, so it is a toast (#1342).
    #[test]
    fn severity_classifies_link_failures_as_recoverable() {
        assert_eq!(
            AppError::LinkPrivilegeRequired.severity(),
            ErrorSeverity::Recoverable
        );
        assert_eq!(
            AppError::HardLinkAcrossVolumes.severity(),
            ErrorSeverity::Recoverable
        );
        assert_eq!(
            AppError::LinkReplacesSource("a.txt".into()).severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// The notice that the existing item could not be put back under its original name is a
    /// **modal**, and this does not change even when the cause is of a recoverable kind (#2359).
    /// The name of the user's file has changed, so a toast would go unnoticed.
    #[test]
    fn link_replace_kept_aside_is_blocking_even_for_a_recoverable_cause() {
        let err = AppError::LinkReplaceKeptAside {
            name: "j".into(),
            kept_as: "j.replaced".into(),
            cause: std::sync::Arc::new(AppError::LinkPrivilegeRequired),
            link_left: None,
        };
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        assert!(
            matches!(err.root_cause(), AppError::LinkReplaceKeptAside { .. }),
            "do not strip down to the cause"
        );
    }

    /// The wording of the cause is carried as the key and resolved at display time (#2359; the
    /// convention of #1652). The arguments of the cause (the OS message) are not dropped either.
    #[test]
    fn link_replace_kept_aside_carries_the_cause_as_a_key() {
        let err = AppError::LinkReplaceKeptAside {
            name: "j".into(),
            kept_as: "j.replaced".into(),
            cause: std::sync::Arc::new(AppError::Io(std::io::Error::other("denied"))),
            link_left: None,
        };
        let args = err.message_args();
        let cause = args
            .iter()
            .find(|(name, _)| *name == "cause")
            .map(|(_, d)| d.clone())
            .expect("there must be a cause argument");
        assert_eq!(
            cause,
            ErrorDetail::key_with("error-io", vec![("message", "denied".to_string())])
        );
        assert!(args.contains(&("kept_as", ErrorDetail::Raw("j.replaced".into()))));
        assert!(args.contains(&("name", ErrorDetail::Raw("j".into()))));
        // When no link remains, the wording stays one that does not mention the link (#2365).
        assert_eq!(err.message_key(), "error-link-replace-kept-aside");
        assert!(!args.iter().any(|(name, _)| *name == "link_cause"));
        assert!(!err.to_string().contains("link is left"));
    }

    /// When the link created in the rollback also could not be removed and remained, the wording
    /// switches to one that tells the user so, and the reason the link could not be removed is
    /// also carried as a key (#2365). The arguments of the original failure do not change.
    /// When Undo cannot remove it (`undoable == false`), the wording is split into one that does
    /// not promise it.
    #[test]
    fn link_replace_kept_aside_with_a_left_link_names_the_link_and_why() {
        let kept_aside = |undoable| AppError::LinkReplaceKeptAside {
            name: "j".into(),
            kept_as: "j.replaced".into(),
            cause: std::sync::Arc::new(AppError::Io(std::io::Error::other("in use"))),
            link_left: Some(LeftLink {
                cause: std::sync::Arc::new(AppError::Io(std::io::Error::other("access denied"))),
                undoable,
                confirmed: true,
            }),
        };
        let no_undo = kept_aside(false);
        assert_eq!(
            no_undo.message_key(),
            "error-link-replace-kept-aside-link-left-no-undo"
        );
        assert!(
            !no_undo.to_string().contains("undo"),
            "{}",
            no_undo.to_string()
        );
        assert_eq!(no_undo.message_args(), kept_aside(true).message_args());

        let err = kept_aside(true);
        assert_eq!(err.message_key(), "error-link-replace-kept-aside-link-left");
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        let args = err.message_args();
        let detail = |arg: &str| {
            args.iter()
                .find(|(name, _)| *name == arg)
                .map(|(_, d)| d.clone())
        };
        assert_eq!(
            detail("link_cause"),
            Some(ErrorDetail::key_with(
                "error-io",
                vec![("message", "access denied".to_string())]
            ))
        );
        assert_eq!(
            detail("cause"),
            Some(ErrorDetail::key_with(
                "error-io",
                vec![("message", "in use".to_string())]
            ))
        );
        let display = err.to_string();
        assert!(
            display.starts_with("Could not put j back; it was kept as j.replaced: ")
                && display.contains("in use")
                && display.contains("the created link is left under the original name")
                && display.ends_with("access denied"),
            "the wording for logs must also state that the link remains and why: {display}"
        );
    }

    /// The wording in both languages references every argument that `LinkReplaceKeptAside`
    /// passes (#2365). It fails on an omitted key or a mistyped argument name (`{$link_cause}`
    /// appearing unresolved).
    #[test]
    fn link_replace_kept_aside_messages_use_every_arg_in_both_locales() {
        let sources = [
            ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
            ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
        ];
        // (key, the remaining link's (whether Undo can remove it, whether it was verified) (None
        // means nothing remains))
        let cases = [
            ("error-link-replace-kept-aside", None),
            (
                "error-link-replace-kept-aside-link-left",
                Some((true, true)),
            ),
            (
                "error-link-replace-kept-aside-link-left-no-undo",
                Some((false, true)),
            ),
            (
                "error-link-replace-kept-aside-link-maybe-left",
                Some((true, false)),
            ),
            (
                "error-link-replace-kept-aside-link-maybe-left-no-undo",
                Some((false, false)),
            ),
        ];
        for (key, undoable) in cases {
            let err = AppError::LinkReplaceKeptAside {
                name: "j".into(),
                kept_as: "j.replaced".into(),
                cause: std::sync::Arc::new(AppError::LinkPrivilegeRequired),
                link_left: undoable.map(|(undoable, confirmed)| LeftLink {
                    cause: std::sync::Arc::new(AppError::LinkPrivilegeRequired),
                    undoable,
                    confirmed,
                }),
            };
            assert_eq!(err.message_key(), key);
            for (locale, src) in sources {
                let prefix = format!("{key} = ");
                let line = src
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{locale} must have {key}"));
                for (arg, _) in err.message_args() {
                    assert!(
                        line.contains(&format!("{{${arg}}}")),
                        "{key} in {locale} must reference {arg}: {line}"
                    );
                }
                // It says "Undo can remove it" only when it can.
                let promises_undo = line.contains("元に戻す") || line.contains("Undo");
                assert_eq!(
                    promises_undo,
                    undoable.is_some_and(|(undoable, _)| undoable),
                    "{key} in {locale}: {line}"
                );
            }
        }
    }

    /// The wording is chosen by the kind that `LinkUndoIncomplete` left, and the wording in both
    /// languages references all of its arguments (#2369). It fails on a mixed-up key or a
    /// mistyped argument name. The severity is a **modal** — the names of the links left and the
    /// next step were cut off and unreadable in the toast at the time (measured on a real device;
    /// see the doc of the variant. The toast has wrapped since #2772, but the decision stays a
    /// modal). It fails on a regression back to a toast.
    #[test]
    fn link_undo_incomplete_picks_a_key_and_both_locales_use_its_args() {
        let sources = [
            ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
            ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
        ];
        let cases = [
            ("a.txt", "", "error-link-undo-replaced"),
            ("", "b.txt", "error-link-undo-held"),
            ("a.txt", "b.txt", "error-link-undo-replaced-and-held"),
        ];
        for (replaced, held, key) in cases {
            let err = AppError::LinkUndoIncomplete {
                replaced: replaced.into(),
                held: held.into(),
            };
            assert_eq!(err.message_key(), key);
            assert_eq!(err.severity(), ErrorSeverity::Blocking);
            assert_eq!(
                err.message_args().len(),
                usize::from(!replaced.is_empty()) + usize::from(!held.is_empty())
            );
            for (locale, src) in sources {
                let prefix = format!("{key} = ");
                let line = src
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{locale} must have {key}"));
                for (arg, _) in err.message_args() {
                    assert!(
                        line.contains(&format!("{{${arg}}}")),
                        "{key} in {locale} must reference {arg}: {line}"
                    );
                }
            }
        }
    }

    /// Even when wording to translate is nested in the arguments of the cause, `as_detail`
    /// carries it as the key (#2363). Formerly it fell to the `Display` meant for logs, and the
    /// raw key appeared to the user.
    #[test]
    fn as_detail_keeps_nested_localized_args() {
        let inner = AppError::AuthenticationError(ErrorDetail::key("error-detail-not-signed-in"));
        assert_eq!(
            inner.as_detail(),
            ErrorDetail::Localized {
                key: "error-authentication",
                args: vec![("message", ErrorDetail::key("error-detail-not-signed-in"))],
            }
        );

        // Even a wrapper type inside a wrapper type can be followed through the nesting as is.
        let wrapped = AppError::TextNotConverted {
            names: "a.txt".into(),
            cause: std::sync::Arc::new(inner),
            mixed: false,
        };
        let ErrorDetail::Localized { key, args } = wrapped.as_detail() else {
            panic!("the wording of the wrapper type has collapsed into Raw");
        };
        assert_eq!(key, wrapped.message_key());
        assert!(args.contains(&(
            "cause",
            ErrorDetail::Localized {
                key: "error-authentication",
                args: vec![("message", ErrorDetail::key("error-detail-not-signed-in"))],
            }
        )));
    }

    /// The `Display` for logs prints nested arguments without dropping them (to keep the
    /// diagnostic information, for the same reason as PR #1655).
    #[test]
    fn display_renders_nested_detail_args() {
        let inner = AppError::InternalError(ErrorDetail::key_with(
            "error-detail-jump-list-update-failed",
            vec![("message", "denied".to_string())],
        ));
        assert_eq!(
            inner.as_detail().to_string(),
            "error-internal [message=error-detail-jump-list-update-failed [message=denied]]"
        );

        // The `cause` of a wrapper type also prints down to the inner arguments.
        let wrapped = AppError::TextNotConverted {
            names: "a.txt".into(),
            cause: std::sync::Arc::new(inner),
            mixed: false,
        };
        assert_eq!(
            wrapped.as_detail().to_string(),
            "error-text-not-converted [names=a.txt, cause=error-internal \
             [message=error-detail-jump-list-update-failed [message=denied]]]"
        );
    }

    /// The notice for an item that cannot be sent to the Recycle Bin is a **modal** (#1706).
    ///
    /// It may look like "a toast because there is a next step", but that next step
    /// (`Shift+Delete`) did not fit in the body. The toast at the time was a single line 320
    /// logical px wide with `DT_END_ELLIPSIS`, and on a real device it was cut off at
    /// `ごみ箱へ送れません（Shift+Delete` (the toast has wrapped since #2772). **Guidance that
    /// does not fit in its container is not guidance.**
    #[test]
    fn untrashable_name_is_blocking_because_the_hint_must_be_readable() {
        assert_eq!(
            AppError::UntrashableName("dot.".into()).severity(),
            ErrorSeverity::Blocking
        );
        assert_eq!(
            AppError::VirtualTrashTooLarge {
                names: "a".into(),
                limit: "1 GiB".into()
            }
            .severity(),
            ErrorSeverity::Blocking
        );
    }

    /// The notice for a Drive native format is also a **modal** (#1868).
    ///
    /// It may look like "it can be taken out by exporting in the browser = a toast because there
    /// is a next step", but it does not fit, for the same reason as #1706. **Measured on a real
    /// device** (2026-08-26; copying `EU5 オスマン序盤戦略解説` on a real Google Drive to the
    /// local disk), `NextFilerToast` was cut off at `この項目はダウンロードできる本体データ`, and
    /// **neither which file it was about nor the next step could be read**.
    ///
    /// **A modal does not pile up either.** `cross_fs_copy_items` aborts at the first error and
    /// returns, so however many native-format items are mixed into a folder, the error occurs
    /// only once. "As many dialogs appear as there are such items in the list" (written in the
    /// first version of this test) was an assumption, not verified until the code was read.
    #[test]
    fn google_drive_not_downloadable_is_blocking_because_the_hint_must_be_readable() {
        assert_eq!(
            AppError::GoogleDriveNotDownloadable(Some("doc".into())).severity(),
            ErrorSeverity::Blocking
        );
        assert_eq!(
            AppError::GoogleDriveNotDownloadable(None).severity(),
            ErrorSeverity::Blocking
        );
    }

    /// **The wording itself is switched** depending on whether a name exists (PR#1876 review P2).
    ///
    /// It is not done by providing a single slot for the name and passing an empty string — that
    /// would produce the broken sentence `「」はダウンロードできません`. When the name could not be
    /// looked up, it falls back to wording that does not mention the name, so the keys are
    /// separated.
    #[test]
    fn google_drive_not_downloadable_names_the_item_when_it_is_known() {
        let named = AppError::GoogleDriveNotDownloadable(Some("EU5".into()));
        assert_eq!(
            named.message_key(),
            "error-google-drive-not-downloadable-named"
        );
        assert_eq!(named.message_args(), vec![("name", "EU5".into())]);

        let unnamed = AppError::GoogleDriveNotDownloadable(None);
        assert_eq!(unnamed.message_key(), "error-google-drive-not-downloadable");
        assert!(unnamed.message_args().is_empty());
    }

    /// A partial failure of an attribute change (#2668). The cause is carried by the inner
    /// `as_detail()`, and the key switches on `mixed`. A name list does not fit in a toast, so it
    /// is a modal.
    #[test]
    fn attributes_not_changed_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::AttributesNotChanged {
            names: "b.txt".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-attributes-not-changed");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.txt".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(
            make(true).message_key(),
            "error-attributes-not-changed-mixed"
        );
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// A partial failure of a timestamp change (#2672). The shape is the same as
    /// `AttributesNotChanged`.
    #[test]
    fn timestamps_not_changed_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::TimestampsNotChanged {
            names: "b.txt".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-timestamps-not-changed");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.txt".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(
            make(true).message_key(),
            "error-timestamps-not-changed-mixed"
        );
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// Items a folder sync left out (#3234). The cause arrives as a detail (the transfer's row), is
    /// passed through as is so that it is still translated at display time, and the key switches
    /// on `mixed`. A name list does not fit in a toast, so it is a modal.
    #[test]
    fn items_not_synced_carries_cause_and_switches_key_on_mixed() {
        let cause = AppError::Unsupported.as_detail();
        let make = |mixed| AppError::ItemsNotSynced {
            names: "x/..".into(),
            cause: Box::new(cause.clone()),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-items-not-synced");
        assert_eq!(
            plain.message_args(),
            vec![("names", "x/..".into()), ("cause", cause.clone())]
        );
        assert_eq!(make(true).message_key(), "error-items-not-synced-mixed");
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// A partial failure of a text conversion (#1369). The shape is the same as
    /// `TimestampsNotChanged`.
    #[test]
    fn text_not_converted_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::TextNotConverted {
            names: "b.txt".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-text-not-converted");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.txt".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(make(true).message_key(), "error-text-not-converted-mixed");
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// A partial failure of an image rotation (#2016). The shape is the same as
    /// `TextNotConverted`.
    #[test]
    fn image_not_rotated_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::ImageNotRotated {
            names: "b.jpg".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-image-not-rotated");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.jpg".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(make(true).message_key(), "error-image-not-rotated-mixed");
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// A refusal to remove encryption takes no arguments and is a modal (#2668).
    #[test]
    fn decrypt_key_unavailable_has_no_args_and_is_blocking() {
        let e = AppError::DecryptKeyUnavailable;
        assert_eq!(e.message_key(), "error-decrypt-key-unavailable");
        assert!(e.message_args().is_empty());
        assert_eq!(e.severity(), ErrorSeverity::Blocking);
    }

    /// The notice for items that could not be transferred is also a **modal** (#1720).
    ///
    /// The symptom is "some of the selected items are not at the destination", which makes the
    /// user repeat the same operation without noticing. Once the next step (rename it) is
    /// included, it did not fit in the single line of the toast at the time (the in-app
    /// verification of #1706; the toast has wrapped since #2772).
    /// The wording is needed in both ja and en — with only one, the key appears as is in the
    /// other locale.
    #[test]
    fn items_not_transferred_is_blocking_and_localized() {
        assert_eq!(
            AppError::ItemsNotTransferred("dot.".into()).severity(),
            ErrorSeverity::Blocking
        );
        let err = AppError::ItemsNotTransferred("dot., CON".into());
        assert_eq!(err.message_key(), "error-items-not-transferred");
        assert_eq!(
            err.message_args(),
            vec![("names", ErrorDetail::Raw("dot., CON".into()))]
        );
        // When the destination is the cause, the wording is **different** (what needs fixing is the
        // folder name, so guidance for a source would send the user to a name that has nothing
        // wrong with it).
        let dest_err = AppError::UnaddressableDestination("dotdir.".into());
        assert_eq!(dest_err.severity(), ErrorSeverity::Blocking);
        assert_eq!(dest_err.message_key(), "error-unaddressable-destination");
        assert_eq!(
            dest_err.message_args(),
            vec![("name", ErrorDetail::Raw("dotdir.".into()))]
        );

        for (locale, ftl) in [
            ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
            ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
        ] {
            for key in [
                "error-items-not-transferred =",
                "error-unaddressable-destination =",
            ] {
                assert!(
                    ftl.lines().any(|line| line.starts_with(key)),
                    "{locale} lacks {key}"
                );
            }
        }
    }

    /// The list of names is built with a limit (#1706). A selection can be hundreds of items.
    #[test]
    fn summarize_names_caps_the_list() {
        assert_eq!(summarize_names(Vec::<String>::new()), "");
        assert_eq!(summarize_names(["a", "b"]), "a, b");
        // Exactly at the limit, no `…` is added (adding it would falsely say "there are more").
        assert_eq!(summarize_names(["a", "b", "c", "d", "e"]), "a, b, c, d, e");
        assert_eq!(
            summarize_names(["a", "b", "c", "d", "e", "f"]),
            "a, b, c, d, e, …"
        );
    }

    /// The wording saying a Recycle Bin item cannot be opened has **no value to substitute**
    /// (#1672).
    ///
    /// What arrives is the internal representation `C:\$Recycle.Bin\{SID}\$R02NTE6`, and the name
    /// that can be taken from it is only an obscure name. Keeping the internal representation
    /// out of sight is the point of this Issue, so not giving it arguments is itself the
    /// specification.
    #[test]
    fn recycle_bin_item_not_openable_carries_no_arguments() {
        assert_eq!(AppError::RecycleBinItemNotOpenable.message_args(), vec![]);
        assert_eq!(
            AppError::RecycleBinItemNotOpenable.message_key(),
            "error-recycle-bin-item-not-openable"
        );
    }

    #[test]
    fn severity_defaults_to_blocking() {
        for err in [
            AppError::PermissionDenied("p".into()),
            AppError::PathNotFound("p".into()),
            // An unsupported scheme / URL is stopped with a modal to prompt re-entry (#1302). It
            // keeps appearing the same way as the current "Invalid file name" dialog; only the
            // wording is being corrected.
            AppError::UnsupportedScheme("dropbox://".into()),
            AppError::UnsupportedUrl("https://example.com/".into()),
            AppError::AuthenticationError("a".into()),
            AppError::CredentialsNotConfigured("Google Drive".into()),
            AppError::ConnectionNotRegistered("sftp://h:22".into()),
            AppError::ConnectionAmbiguous {
                endpoint: "s3://h:443".into(),
                count: 2,
            },
            AppError::Unauthorized,
            AppError::AuthorizationScopeInsufficient("Google Drive".into()),
            AppError::GoogleDriveError("g".into()),
            AppError::SmbTimeout { server: "s".into() },
        ] {
            assert_eq!(err.severity(), ErrorSeverity::Blocking, "for {err:?}");
        }
    }

    fn ftl_line(ftl: &'static str, key: &str) -> &'static str {
        ftl.lines()
            .find(|l| l.starts_with(&format!("{key} =")))
            .unwrap_or_else(|| panic!("{key} is missing from the ftl"))
    }

    const LOCALES: [(&str, &str); 2] = [
        ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
        ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
    ];

    /// A device that is not connected gets its own wording that does not lead to the connection
    /// dialog, with the name substituted in and shown as a toast.
    #[test]
    fn device_not_connected_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceNotConnected("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-not-connected");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-not-connected");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    /// An empty removable/optical drive is a toast (`Recoverable`) with its own key (#3000).
    #[test]
    fn no_media_in_drive_is_recoverable() {
        let err = AppError::NoMediaInDrive(r"D:\".into());
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        assert_eq!(err.message_key(), "error-no-media-in-drive");
    }

    /// A device that is occupied or not responding gets wording separate from "not connected",
    /// with the name substituted in and shown as a toast.
    #[test]
    fn device_unresponsive_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceUnresponsive("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-unresponsive");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-unresponsive");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    /// A device that cannot be read because it is mid-transfer gets wording separate from "not
    /// responding" too, with the name substituted in and shown as a toast (#2759).
    #[test]
    fn device_busy_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceBusy("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-busy");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-busy");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    /// A device that shows no storage (USB use "Charge only") gets its own wording with the name
    /// substituted in, shown as a toast (#3341).
    ///
    /// **Fails when**: the variant shares another device key, loses the `name` argument, is not
    /// `Recoverable`, or a catalog lacks the `{$name}` placeholder.
    #[test]
    fn device_storage_unavailable_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceStorageUnavailable("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-storage-unavailable");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-storage-unavailable");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    #[test]
    fn connection_not_registered_has_its_own_key_and_endpoint_arg() {
        let err = AppError::ConnectionNotRegistered("sftp://h:22".into());
        assert_eq!(err.message_key(), "error-connection-not-registered");
        assert_eq!(
            err.message_args(),
            vec![("endpoint", ErrorDetail::Raw("sftp://h:22".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-connection-not-registered");
            assert!(line.contains("{$endpoint}"), "{locale}: {line}");
            assert!(!line.contains("client_id"), "{locale}: {line}");
        }
    }

    #[test]
    fn connection_ambiguous_carries_endpoint_and_count() {
        let err = AppError::ConnectionAmbiguous {
            endpoint: "s3://h:443".into(),
            count: 3,
        };
        assert_eq!(err.message_key(), "error-connection-ambiguous");
        assert_eq!(
            err.message_args(),
            vec![
                ("endpoint", ErrorDetail::Raw("s3://h:443".to_string())),
                ("count", ErrorDetail::Raw("3".to_string())),
            ]
        );
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-connection-ambiguous");
            assert!(line.contains("{$endpoint}"), "{locale}: {line}");
            assert!(line.contains("{$count}"), "{locale}: {line}");
            assert!(!line.contains("client_id"), "{locale}: {line}");
        }
    }

    /// Pins that the wording for clouds (OAuth) was not changed by the separation of connection
    /// file systems (#2720).
    #[test]
    fn credentials_not_configured_wording_is_unchanged() {
        // The key is taken from `message_key()` and only the value is compared (the key is not
        // hard-coded in the expected value).
        let key = AppError::CredentialsNotConfigured("Box".into()).message_key();
        let value = |ftl: &'static str| {
            ftl_line(ftl, key)
                .split_once(" = ")
                .map(|(_, v)| v)
                .expect("the `key = value` form")
        };
        assert_eq!(
            value(LOCALES[0].1),
            "{$service} の認証情報（client_id / client_secret）が登録されていません。設定ダイアログの「{$service}」で登録してください。"
        );
        assert_eq!(
            value(LOCALES[1].1),
            "{$service} credentials (client_id / client_secret) are not registered. Please register them under \"{$service}\" in the Settings dialog."
        );
    }

    /// An unconfigured Dropbox is routed to its own wording (#2821). The common wording guides the
    /// user to "client_secret" and to `設定ダイアログの「Dropbox」` (the "Dropbox" page of the
    /// settings dialog), but Dropbox has neither a secret nor a dedicated page.
    #[test]
    fn credentials_not_configured_dropbox_uses_app_key_wording() {
        let key = AppError::CredentialsNotConfigured("Dropbox".into()).message_key();
        assert_ne!(
            key,
            AppError::CredentialsNotConfigured("Box".into()).message_key()
        );
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, key);
            assert!(line.contains("dropbox.client_id"), "{locale}: {line}");
            assert!(!line.contains("client_secret"), "{locale}: {line}");
        }
    }

    #[test]
    fn severity_network_unreachable_is_recoverable() {
        let err = AppError::NetworkUnreachable { server: "s".into() };
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        assert_eq!(err.message_key(), "error-network-unreachable");
        assert_eq!(
            err.message_args(),
            vec![("server", ErrorDetail::Raw("s".to_string()))]
        );
    }

    #[test]
    fn message_args_match_placeholder_names() {
        // A representative variant that has a placeholder returns the corresponding argument name.
        assert_eq!(
            AppError::InvalidFileName("bad".into()).message_args(),
            vec![("name", ErrorDetail::Raw("bad".to_string()))]
        );
        assert_eq!(
            AppError::CredentialsNotConfigured("Box".into()).message_args(),
            vec![("service", ErrorDetail::Raw("Box".to_string()))]
        );
        assert_eq!(
            AppError::SmbAuthError {
                server: "srv".into()
            }
            .message_args(),
            vec![("server", ErrorDetail::Raw("srv".to_string()))]
        );
        // An insufficient scope substitutes the service name into the service argument.
        assert_eq!(
            AppError::AuthorizationScopeInsufficient("Google Drive".into()).message_args(),
            vec![("service", ErrorDetail::Raw("Google Drive".to_string()))]
        );
        // An unsupported scheme uses `scheme` and an unsupported URL uses `url` (#1302). The
        // substitution targets differ, so filling one message with the other's argument name
        // leaves `{$...}` appearing raw.
        assert_eq!(
            AppError::UnsupportedScheme("dropbox://".into()).message_args(),
            vec![("scheme", ErrorDetail::Raw("dropbox://".to_string()))]
        );
        assert_eq!(
            AppError::UnsupportedUrl("https://example.com/x".into()).message_args(),
            vec![("url", ErrorDetail::Raw("https://example.com/x".to_string()))]
        );
        // A shell item that does not support enumeration substitutes its display name into `name`
        // (#1572).
        assert_eq!(
            AppError::ShellEnumUnsupported("Control Panel".into()).message_args(),
            vec![("name", ErrorDetail::Raw("Control Panel".to_string()))]
        );
        // The number that could not be restored is `count` (#1326). Back when the type that
        // carries a sentence itself (`PathNotFound`) was reused, a Japanese sentence appeared as a
        // "path" even on an English locale.
        assert_eq!(
            AppError::RestoreFailed(3).message_args(),
            vec![("count", ErrorDetail::Raw("3".to_string()))]
        );
        // A variant that takes no arguments is empty.
        assert!(AppError::OperationCancelled.message_args().is_empty());
        // Unauthorized has its own key, so it takes no arguments (#1652). Back when the fixed text
        // "Unauthorized" was substituted into `error-authentication`, English appeared in the body
        // even in ja.
        assert_eq!(AppError::Unauthorized.message_key(), "error-unauthorized");
        assert!(AppError::Unauthorized.message_args().is_empty());
    }

    // ─── Wrapper for a location held without going through resolution — #1802 ────────────────────────────

    /// **The behavior seen by the user is exactly the same as the inner one.**
    ///
    /// If the wording differed from typing the same location directly into the address bar, it
    /// would create anew the same kind of mismatch as #1802: "it says something different only
    /// when opened from a tab". The key, the arguments and how it is shown can each be broken
    /// separately, so all 3 are checked.
    #[test]
    fn unresolved_speaks_with_the_voice_of_the_reason_it_wraps() {
        // `AppError` holds `Io(io::Error)`, so it cannot be `Clone`d. To make 2 identical values it
        // is held as a factory (this inconvenience is the very reason `Unresolved` wraps an
        // `Arc`).
        let reasons: [fn() -> AppError; 4] = [
            || {
                AppError::DropboxError(
                    "Dropbox is not configured or not logged in"
                        .to_string()
                        .into(),
                )
            },
            || AppError::ConnectionNotRegistered("sftp://nas.local:22".to_string()),
            || AppError::PathNotFound("gdrive://id3".to_string()),
            // A cancel-derived error is `Notice`. If the wrapper made everything `Blocking`, only
            // this one would turn into a modal dialog.
            || AppError::OperationCancelled,
        ];
        for make in reasons {
            let inner = make();
            let wrapped = AppError::Unresolved(std::sync::Arc::new(make()));
            assert_eq!(
                wrapped.message_key(),
                inner.message_key(),
                "the key differs from the inner one: {inner:?}"
            );
            assert_eq!(
                wrapped.message_args(),
                inner.message_args(),
                "the arguments differ from the inner ones: {inner:?}"
            );
            assert_eq!(
                wrapped.severity(),
                inner.severity(),
                "how it is shown differs from the inner one: {inner:?}"
            );
        }
    }

    /// A decision that dispatches on the variant goes through [`AppError::root_cause`]. The
    /// wrapper is stripped however many layers deep it is (because when `prepare_refresh` fails
    /// to look it up again, it ends up rebuilding the wrapper).
    #[test]
    fn root_cause_peels_every_wrapper() {
        let bare = AppError::PathNotFound("gdrive://id3".to_string());
        assert!(matches!(bare.root_cause(), AppError::PathNotFound(_)));

        let once = AppError::Unresolved(std::sync::Arc::new(AppError::PathNotFound(
            "gdrive://id3".to_string(),
        )));
        assert!(matches!(once.root_cause(), AppError::PathNotFound(_)));

        let twice = AppError::Unresolved(std::sync::Arc::new(once));
        assert!(matches!(twice.root_cause(), AppError::PathNotFound(_)));
    }

    /// The wrapper is visible in the log. That "it was held without going through resolution" is
    /// a diagnostic clue, so unlike the wording for users it is not folded away.
    #[test]
    fn display_keeps_the_unresolved_provenance_for_logs() {
        let err = AppError::Unresolved(std::sync::Arc::new(AppError::DropboxError(
            "Dropbox is not configured or not logged in"
                .to_string()
                .into(),
        )));
        assert_eq!(
            err.to_string(),
            "Location is unresolved: Dropbox error: \
             Dropbox is not configured or not logged in"
        );
    }
}
