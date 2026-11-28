# NextFiler

A Windows file manager built around keyboard operation.

## Quick start

1. Extract the contents of this zip as they are into a writable folder of its own (not straight
   into `Downloads`; see `docs\installation.md`).
2. Double-click `nextfiler.exe`. No installation is needed.

Settings are saved in `config.toml` in the same folder as `nextfiler.exe` (the app creates it on the
first launch). If you put NextFiler in a place where writing is restricted, such as under
`C:\Program Files`, the window position and display settings are not saved.

## What is included

| File | Contents |
| --- | --- |
| `nextfiler.exe` | The program itself |
| `config.toml.example` | A sample configuration file. The items you can set are listed with comments |
| `docs\README.md` | The entry point to how to use NextFiler: installation, shortcuts, features, settings, cloud connections, troubleshooting |
| `docs\features.md` | What each feature does and how to call it |
| `CHANGELOG.md` | What changed in each version |
| `LICENSE` | The license of NextFiler itself (MIT) |
| `THIRD-PARTY-NOTICES.md` | Notices for those bundled third-party libraries that have terms of their own |
| `THIRD-PARTY-LICENSES.md` | Ditto: a list of the copyright notices and license terms, crate by crate |
| `SBOM.cdx.json` | The same crates as a machine-readable software bill of materials (CycloneDX 1.6) |

To write settings by hand, copy `config.toml.example` under the name `config.toml` and keep only the
items you want to change. You do not need to write all of the items.

## Troubleshooting

`docs\troubleshooting.md` describes common problems and what to do about them. The list of key
bindings can also be opened with `F1` in the app (close it with `Esc`).

The latest version and the source code are at https://github.com/kodamanaoki/nextfiler.
