//! Markdown is English, except the documents still waiting for translation (#2593).
//!
//! # Why a list that can only shrink
//!
//! The documents move to English one PR at a time (D2 #2594, D3 #2595). While that runs, two
//! things go wrong silently:
//!
//! - a **new** document is written in Japanese out of habit, and the work to translate grows
//!   behind the translators' backs (the specification documents #2825–#2839 were split out just
//!   before this policy);
//! - a document is translated but stays on the pending list, so later Japanese edits to it pass.
//!
//! [`PENDING_JA`] is therefore checked in both directions: a file outside it must have no Japanese,
//! and a file on it must still have some. Translating a document means removing its line here in
//! the same PR. See `docs/dev/development/english_policy.md` §3.4 and §6.2.

mod common;

use std::fs;

use nextfiler::infrastructure::i18n::contains_japanese;

/// Documents that are allowed to contain Japanese because their translation step has not run yet.
/// Remove a line when the document is translated; never add one.
const PENDING_JA: &[&str] = &[
    // D2 #2594 — user-facing
    "CONTRIBUTING.md",
    "README.md",
    "SECURITY.md",
    "THIRD-PARTY-NOTICES.md",
    "docs/user/README.md",
    "docs/user/cloud-setup.md",
    "docs/user/configuration.md",
    "docs/user/installation.md",
    "docs/user/keyboard.md",
    "docs/user/troubleshooting.md",
    "packaging/README.dist.md",
    // D3 #2595 — developer documents
    "docs/dev/README.md",
    "docs/dev/architecture.md",
    "docs/dev/architecture/async_message_flow.md",
    "docs/dev/architecture/directory_watcher.md",
    "docs/dev/architecture/error_handling.md",
    "docs/dev/architecture/file_operation_jobs.md",
    "docs/dev/architecture/job_queue_visibility.md",
    "docs/dev/architecture/undo_redo.md",
    "docs/dev/architecture/virtual_path.md",
    "docs/dev/development/accessibility.md",
    "docs/dev/development/app_icon.md",
    "docs/dev/development/archive_providers.md",
    "docs/dev/development/cloud_storage_providers.md",
    "docs/dev/development/columns_and_roles.md",
    "docs/dev/development/command_icons.md",
    "docs/dev/development/config_migration.md",
    "docs/dev/development/filesystem_requirements.md",
    "docs/dev/development/guide.md",
    "docs/dev/development/keybindings_guide.md",
    "docs/dev/development/migemo_dictionary.md",
    "docs/dev/development/publishing.md",
    "docs/dev/development/release.md",
    "docs/dev/development/search_backends.md",
    "docs/dev/development/testing_strategy.md",
    "docs/dev/development/todo.md",
    "docs/dev/development/ui_thread_stall_measurement.md",
    "docs/dev/development/view_row_coordinates.md",
    "docs/dev/specs/auth/credentials.md",
    "docs/dev/specs/auth/oauth.md",
    "docs/dev/specs/auth/overview.md",
    "docs/dev/specs/features.md",
    "docs/dev/specs/filesystem/box.md",
    "docs/dev/specs/filesystem/dropbox.md",
    "docs/dev/specs/filesystem/google_drive.md",
    "docs/dev/specs/filesystem/onedrive.md",
    "docs/dev/specs/filesystem/path_handling.md",
    "docs/dev/specs/filesystem/pcloud.md",
    "docs/dev/specs/filesystem/sharepoint.md",
    "docs/dev/specs/filesystem/smb.md",
    "docs/dev/specs/filesystem/wpd.md",
    "docs/dev/specs/operations/chunk_upload.md",
    "docs/dev/specs/operations/commands.md",
    "docs/dev/specs/operations/configuration.md",
    "docs/dev/specs/operations/elevation.md",
    "docs/dev/specs/operations/incremental_search.md",
    "docs/dev/specs/operations/keyboard.md",
    "docs/dev/specs/operations/registered_folders.md",
    "docs/dev/specs/ui/address_bar.md",
    "docs/dev/specs/ui/components.md",
    "docs/dev/specs/ui/dialogs/progress.md",
    "docs/dev/specs/ui/dialogs/properties.md",
    "docs/dev/specs/ui/drive_bar.md",
    "docs/dev/specs/ui/folder_bar.md",
    "docs/dev/specs/ui/home_view.md",
    "docs/dev/specs/ui/layout.md",
    "docs/dev/specs/ui/listview.md",
    "docs/dev/specs/ui/popup_menu.md",
    "docs/dev/specs/ui/status_bar.md",
    "docs/dev/specs/ui/tab_control.md",
    "docs/dev/specs/ui/tags.md",
    "docs/dev/specs/ui/theme.md",
    "docs/dev/specs/ui/toast_notification.md",
    "docs/dev/specs/ui/toolbar.md",
    "docs/dev/specs/ui/treeview.md",
];

/// Documents that contain Japanese on purpose, with the reason.
const JAPANESE_BY_DESIGN: &[(&str, &str)] = &[(
    "docs/dev/glossary.md",
    "its Japanese column is the point of it",
)];

fn markdown_files() -> Vec<String> {
    let files: Vec<String> = common::tracked_files()
        .iter()
        .map(|p| common::rel(p))
        .filter(|rel| rel.to_ascii_lowercase().ends_with(".md"))
        .collect();
    assert!(
        files.len() > PENDING_JA.len(),
        "only {} Markdown files were found; the listing is broken",
        files.len()
    );
    files
}

#[test]
fn markdown_outside_the_pending_list_is_english() {
    let mut japanese = Vec::new();
    let mut english = 0usize;
    for rel in markdown_files() {
        if PENDING_JA.contains(&rel.as_str()) || JAPANESE_BY_DESIGN.iter().any(|(f, _)| *f == rel) {
            continue;
        }
        let text = fs::read_to_string(common::repo_root().join(&rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        match text.lines().position(contains_japanese) {
            Some(line) => japanese.push(format!("{rel}:{}", line + 1)),
            None => english += 1,
        }
    }
    assert!(
        japanese.is_empty(),
        "these Markdown files contain Japanese. New documents are written in English \
         (docs/dev/development/english_policy.md §3.4); the first line with Japanese is shown:\n{}",
        japanese.join("\n")
    );
    // The policy document itself is English; zero would mean the filter above swallowed everything.
    assert!(english > 0, "no English Markdown file was checked");
}

/// Issue templates are what an outside reporter reads first, and they are not Markdown, so the
/// check above does not see them. Issues are written in English from #2597 on
/// (docs/dev/development/guide.md §2.1).
#[test]
fn issue_templates_are_english() {
    let templates: Vec<String> = common::tracked_files()
        .iter()
        .map(|p| common::rel(p))
        .filter(|rel| rel.starts_with(".github/ISSUE_TEMPLATE/"))
        .collect();
    // bug.yml alone would do; zero means the listing or the folder moved under the check.
    assert!(
        !templates.is_empty(),
        "no file was found under .github/ISSUE_TEMPLATE/"
    );
    let mut japanese = Vec::new();
    for rel in &templates {
        let text = fs::read_to_string(common::repo_root().join(rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        if let Some(line) = text.lines().position(contains_japanese) {
            japanese.push(format!("{rel}:{}", line + 1));
        }
    }
    assert!(
        japanese.is_empty(),
        "these Issue templates contain Japanese; Issues are written in English \
         (docs/dev/development/guide.md §2.1). The first line with Japanese is shown:\n{}",
        japanese.join("\n")
    );
}

#[test]
fn every_pending_document_still_needs_translation() {
    let files = markdown_files();
    let mut stale = Vec::new();
    for rel in PENDING_JA
        .iter()
        .chain(JAPANESE_BY_DESIGN.iter().map(|(f, _)| f))
    {
        if !files.iter().any(|f| f == rel) {
            stale.push(format!("{rel}: no longer exists"));
            continue;
        }
        let text = fs::read_to_string(common::repo_root().join(rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        if !contains_japanese(&text) {
            stale.push(format!("{rel}: has no Japanese left"));
        }
    }
    assert!(
        stale.is_empty(),
        "remove these lines from PENDING_JA / JAPANESE_BY_DESIGN in tests/english_docs_test.rs, \
         so that the file stays English from now on:\n{}",
        stale.join("\n")
    );
}
