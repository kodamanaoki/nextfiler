# NextFiler

A keyboard-driven, dual-pane file manager for Windows 10 / 11. Local drives, archives, cloud
storage, network locations and phones open in the same window and work with the same keys.
NextFiler is written in Rust and calls the Win32 API directly, which keeps it lightweight and
responsive.

> **Status: alpha.** Features, settings and default key bindings may still change between
> versions, and bugs remain to be found. Please report bugs as
> [Issues](https://github.com/kodamanaoki/nextfiler/issues) (see [CONTRIBUTING.md](CONTRIBUTING.md)).
> Report a security vulnerability privately as described in [SECURITY.md](SECURITY.md), not in a
> public Issue.

## Main features

- **Keyboard-centered operation**: Almost every operation can be completed with the arrow keys and
  keyboard shortcuts alone. Key bindings can be changed in the Settings dialog
  (Customize > Key bindings) or in the configuration file.
- **Dual pane and tabs**: Place two panes side by side to compare, move and copy files intuitively,
  and switch between folders with a tab in each pane.
- **Asynchronous file operations**: Time-consuming operations such as copy, move and delete run in
  the background, so the UI does not freeze while they run.
- **Many kinds of storage**: In addition to local drives, you can browse the contents of archives,
  cloud storage (SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud), network locations
  (SMB / SFTP / FTP / WebDAV / S3 / Seafile / MEGA), and phones and cameras connected over USB
  (MTP / PTP) with the same operations.
- **Search and filter**: An instant filter that narrows the list in place, a search whose results
  open like a folder, and a command palette that runs commands by name.
- **Drag and drop / clipboard**: Drag and drop in both directions with Explorer, and copy, cut and
  paste.
- **Customizable display**: Details view and grid / icon views, a preview (which can also be shown
  in a separate window), and toggles for hidden files and columns. The settings are remembered for
  each folder. Most settings can be changed on screen in the Settings dialog.
- **File organizing tools**: Batch rename, folder compare / sync, duplicate file search, file
  split / join, and checksum calculation.
- **Tags**: Tag files and open all files with a tag together as one list.
- **Undo / Redo and safety nets**: File operations can be undone many steps back, and the operation
  log, Undo history, clipboard history and Virtual Trash keep track of what happened.
- **Resident mode, mouse gestures and command bar**: Choose how to call NextFiler to suit the way
  you work.
- **Multilingual**: Japanese, English, Simplified Chinese, Korean, German, Spanish, Brazilian
  Portuguese and French.

## Getting NextFiler

Download `nextfiler-<version>-x64.zip` from the
[Releases page](https://github.com/kodamanaoki/nextfiler/releases), extract it to a writable folder,
and run `nextfiler.exe`. No installation is needed. The zip contains the user guide, a sample
configuration file, the changelog, the license notices and a software bill of materials (SBOM);
the [installation guide](docs/user/installation.md#getting-nextfiler) lists every file.

For those who only need to replace the executable, `nextfiler.exe` alone is also available on the
same page.

NextFiler runs on 64-bit (x64) Windows 10 / 11. The executable is not digitally signed, so Windows
SmartScreen may warn about an unknown publisher on the first launch, and on Windows 11 with Smart
App Control turned on, Windows may block it with no option to run it;
[Launching](docs/user/installation.md#launching) covers both. The Releases page shows a SHA-256
value for each file to check the download against; see
[Getting NextFiler](docs/user/installation.md#getting-nextfiler).

Settings are saved in `config.toml` in the same directory as the executable. A sample showing how to
write it, [`config.toml.example`](config.toml.example), is included.

## Documentation

| For | Documentation |
| --- | --- |
| Users | [User guide](docs/user/README.md) — installation, shortcuts, features, settings, cloud connections, troubleshooting |
| Developers | [Developer documentation](docs/dev/README.md) — architecture, development guide, detailed specifications |
| Anyone who wants to know what changed | [CHANGELOG.md](CHANGELOG.md) — the changes of each release, and those merged since the last one |
| Contributors | [CONTRIBUTING.md](CONTRIBUTING.md) — reporting bugs, suggesting features, sending Pull Requests |
| Anyone who finds a vulnerability | [SECURITY.md](SECURITY.md) — how to report it without posting a public Issue |

Build instructions, the project structure, coding conventions and CI are in the
[developer guide](docs/dev/development/guide.md).

## License

Released under the [MIT License](LICENSE). Copyright (c) 2026 Naoki Kodama.

The executable includes many third-party libraries. The notices that must accompany redistribution
are collected in the [third-party license notices](THIRD-PARTY-NOTICES.md).
