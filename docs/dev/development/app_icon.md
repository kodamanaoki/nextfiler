# App Icon

The icons that appear in the main window's title bar, the taskbar and Alt+Tab, in dialog title bars, in the notification area (tray),
and on the exe file itself (Explorer, the jump list, the startup registration)
all share a `.ico` generated from one original SVG (#2193).
This document summarizes the relationship between the original and the generated file, how to regenerate it, and the route each window uses to fetch it.

---

## The original and the generated file

| File | Role |
| --- | --- |
| `assets/icons/nextfiler.svg` | The original. Its `viewBox` is `256` |
| `assets/icons/nextfiler.ico` | The generated file. The committed output of `cargo run --bin gen_app_icon` |

**Do not place a `.ico` by hand.** The only thing you edit is the SVG, and the `.ico` is always replaced with the generator's output.
The gate for this convention is the match check in `tests/app_icon_test.rs`
(`the_committed_ico_is_what_the_generator_writes_from_the_svg`) — it compares the committed `.ico` byte for byte with
the result of regenerating it from the current SVG, so swapping in a hand-drawn `.ico` fails here.
The other test, `the_committed_ico_holds_every_size_the_shell_asks_for`, checks that the `.ico` has
every size in "Basis for the sizes" below and that the bit depth is consistent.

---

## How to regenerate

After fixing the SVG, run the generator at the repository root.

```text
cargo run --bin gen_app_icon -- [SVG] [ICO]
```

The arguments can be omitted. When omitted, it is `assets/icons/nextfiler.svg` → `assets/icons/nextfiler.ico`
(relative to the current directory). After generating, always run the match test to confirm.

```text
cargo test --test app_icon_test
```

No external tool (ImageMagick, etc.) is needed. Rasterization is done with `resvg` / `tiny-skia`, which the main program already depends on, and the assembly of the `.ico` directory structure is also
completed by this repository's code (`build_ico` in `src/app_icon.rs`).

---

## Basis for the sizes

The sizes included in the `.ico` are the six in `SIZES` of `src/app_icon.rs`.

| Size | Use |
| --- | --- |
| 16px | 100% of `SM_CXSMICON` (96 DPI). The small icon of the title bar, tray and Explorer |
| 20px | 125% of `SM_CXSMICON` (120 DPI) |
| 24px | 150% of `SM_CXSMICON` (144 DPI) |
| 32px | 100% of `SM_CXICON`. The taskbar, Alt+Tab and the "large icons" view |
| 48px | 150% of `SM_CXICON` |
| 256px | Explorer's extra-large icon view. By the convention since Vista, only this size is a PNG-compressed entry (`PNG_THRESHOLD` in `src/app_icon.rs`), and anything smaller is a 32bpp BMP entry |

If you request a size that is not in the `.ico` (`LR_SHARED` of `LoadImageW`, described below), the picture is
scaled from a nearby entry. When adding a new DPI scale or display location, check the corresponding `SM_CXSMICON` /
`SM_CXICON` value and then add it to `SIZES`.

---

## Embedding and fetch routes

1. `1 ICON "assets/icons/nextfiler.ico"` in `resources.rc`. It is the smallest ID of `RT_GROUP_ICON`, so
   it also becomes the exe's default icon.
2. `embed_resource::compile_for_everything` in `build.rs` embeds this into the link.
   The same resource is also carried in test binaries.
3. The entry point for fetching at run time is **the single point**
   `app_icon(size_px) -> Option<HICON>` in `src/presentation/icon_helper.rs`. It calls `LoadImageW` with `LR_SHARED`,
   so the OS caches per (resource, size), and the caller does not call `DestroyIcon`
   (destroying a shared handle would break the next call).
4. Each window fetches from here.

| Entry point | Route |
| --- | --- |
| Main window | `WNDCLASSEXW.hIcon` / `hIconSm` in `main_window.rs` (system DPI). Right after creation and on `WM_DPICHANGED` in `main_window/layout.rs`, `apply_app_icon` reattaches it at the window's monitor DPI |
| Dialogs | `WNDCLASSW.hIcon` in `dialogs/dialog_helper.rs::register_and_create_window`. Right after creation (the same function) and on `WM_DPICHANGED` in `dialogs/handler.rs` (#2193), `apply_app_icon` reattaches it at the window's DPI |
| Tray | `windows/resident/host.rs::tray_icon()` fetches the `SM_CXSMICON` size at the primary monitor's effective DPI (`GetDpiForMonitor`; the host window is never shown, so the window's DPI is not used). Replacement after the primary monitor's scale changes is done by `NIM_MODIFY` in `refresh_tray_icon`, triggered by two things: `WM_DPICHANGED` to the host window, and `WM_DISPLAYCHANGE`, which is broadcast to all top-level windows (because we could not obtain from the documentation a guarantee that the former is delivered to a window that is never shown. In the running application we confirmed the route by posting `WM_DISPLAYCHANGE` — the OS scale change itself is a manual check). If it cannot be fetched, it falls back to `IDI_APPLICATION` |

`apply_app_icon(hwnd, dpi)` is a common helper that reattaches, with `WM_SETICON`, the title bar (`ICON_SMALL`) and the taskbar and
Alt+Tab (`ICON_BIG`) of a top-level window. The `hIcon` / `hIconSm` at class registration time
are fixed at the system DPI size, so a window created on a monitor with a different DPI, or one moved by
`WM_DPICHANGED`, is scaled and blurry — to fix that, it is called from the two places, right after creation and
`WM_DPICHANGED` (the same for both the main window and dialogs).

---

## When you update dependencies

`resvg` / `tiny-skia` do not guarantee the pixel-level anti-aliasing result. Also, the 256px
entry is the output of `Pixmap::encode_png` itself, so even with the same raster, an update of `png` and its deflate
implementation (a transitive dependency via tiny-skia's `png-format`) can change the compression result. In either case
the match test above fails. When that happens, regenerate the `.ico` with `cargo run --bin gen_app_icon` and
commit it again (if it fails in a dependency-update PR, you may regenerate without hunting for the cause).
