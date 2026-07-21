---
name: run-nextfiler
description: Build, launch, drive, and screenshot the NextFiler desktop app (a Win32-native Rust file manager). Use when asked to run, start, launch, open, or take a screenshot of NextFiler, or to verify a change works in the actual running app rather than just tests.
---

# Run NextFiler

NextFiler is a **Win32-native GUI file manager written in Rust** (no cross-platform UI
framework). There is no headless mode: to see a change you launch the real window and
capture it. `README.md` only says `cargo run`, which opens a window and blocks forever —
that is the human path, useless to a headless agent.

The agent path is the driver **[.claude/skills/run-nextfiler/driver.ps1](driver.ps1)**: it
launches the app, waits for the window, optionally opens a folder, captures the window to a
PNG via `PrintWindow(PW_RENDERFULLCONTENT)`, prints an inventory of the child controls, and
kills the process it started — all in **one** invocation.

> Paths below are relative to the repo/worktree root (the directory containing `Cargo.toml`),
> not to this skill folder.

## Why a driver, and why one-shot

Three environment facts make the naive "run it and look" impossible; the driver exists to
absorb them:

- **The app dies between tool calls.** Child processes are reaped when the shell that spawned
  them exits, so an app launched in one call is already dead in the next. Launch → capture →
  kill must happen in a single process. The driver does exactly that.
- **Screen capture is black.** `CopyFromScreen` / `BitBlt` return an all-black image here
  (sandboxed desktop + HDR/capture protection), and `BitBlt(CAPTUREBLT)` even *poisons* the
  window so later `PrintWindow` calls also go black. The driver uses **only**
  `PrintWindow(hwnd, hdc, 2)`, which works even when the window is covered or off-screen.
- **Single-instance IPC swallows launches.** NextFiler allows only one instance per user
  (machine-global pipe `\\.\pipe\nextfiler-<user>`). If any `nextfiler.exe` is already
  running, a new launch forwards its args to it and exits with no window. The driver detects
  a pre-existing instance up front and aborts with a clear message instead of capturing a
  blank.

## Prerequisites

The Rust toolchain (`cargo`), Windows 10/11, and PowerShell 7 (`pwsh`) — all already present
in this environment. No `apt-get`; this is the native platform. `PrintWindow` and
`System.Drawing` are used from PowerShell, both built into Windows.

## Build

```powershell
cargo build
```

Produces `target/debug/nextfiler.exe` (the driver's default target). A cold build in a fresh
worktree takes ~1 minute. `cargo build --release` produces `target/release/nextfiler.exe`;
pass its path via `-Exe` if you want to drive the release binary.

## Run (agent path — this is the one you want)

Launch and screenshot the app:

```powershell
pwsh -NoProfile -File .claude/skills/run-nextfiler/driver.ps1 -Out "$env:TEMP\nf-shot.png"
```

Then **look at the PNG** (`Read` the `-Out` path). It should show the NextFiler window — a
tree pane on the left, a file list, breadcrumb, toolbar, and tab bar. If it is blank or
black, something regressed; see Troubleshooting.

The driver also prints the child-control inventory to stdout, e.g.:

```
id=9     cls=NextfilerBreadcrumbBar   vis=1 rect=(114,178)-(1110,217)
id=0     cls=NextfilerCommandBar      vis=1 rect=(114,220)-(1110,274)
id=3     cls=msctls_statusbar32       vis=1 rect=(111,809)-(1113,857)
id=4     cls=NextFilerItemListView    vis=1 rect=(111,277)-(361,809)
id=5     cls=NextFilerItemListView    vis=1 rect=(364,325)-(1113,809)
id=7     cls=NextfilerTabBar          vis=1 rect=(364,277)-(1113,325)
```

Use this to assert layout/geometry without eyeballing pixels. **The tree and the file list
are the custom class `NextFilerItemListView` (id 4 = tree, id 5 = list)** — filtering for
`SysListView32` / `SysTreeView32` finds nothing.

The app inherits the driver's stdout/stderr, so its `[INFO]` log lines are interleaved with
the lines above. Match on the shape you want (`id=`, `hwnd=`, `printwindow_ok=`) rather than
assuming the driver's output is contiguous. The upside is that a startup panic is visible in
the same stream — see Troubleshooting.

Open a specific folder before capturing:

```powershell
pwsh -NoProfile -File .claude/skills/run-nextfiler/driver.ps1 -StartPath C:\Windows -Out "$env:TEMP\nf-win.png"
```

Driver parameters: `-Exe <path>` (default `target/debug/nextfiler.exe`), `-Out <png>`,
`-StartPath <dir>` (folder to open on launch), `-WaitMs <ms>` (settle time before capture,
default 3500), `-KeepOpen` (leave the app running and print its PID instead of killing it),
`-Wait` (if another instance is running, poll until it exits then launch; see below),
`-WaitTimeoutSec <n>` (max wait for `-Wait`, default 300).

## Concurrent sessions (important)

Single-instance is machine-global per user, so **only one NextFiler can run at a time across
all sessions/worktrees**. If another session is mid-verification, your launch would be
swallowed. The driver **never kills another instance** — that would fight another session and
risk a kill/restart loop. Instead, when the driver reports one is already running, **ask the
user** what to do (do not auto-resolve):

> Another NextFiler is already running (possibly another session verifying). Wait for it to
> exit, or stop it?

- **Wait** → re-run the driver with `-Wait` (optionally `-WaitTimeoutSec`). It polls until the
  other instance exits, then launches:

  ```powershell
  pwsh -NoProfile -File .claude/skills/run-nextfiler/driver.ps1 -Wait -Out "$env:TEMP\nf-shot.png"
  ```

- **Stop it** → only with the user's explicit OK, since it disrupts the other session. Stop by
  the PID the driver listed, then re-run normally:

  ```powershell
  Stop-Process -Id <pid> -Force
  ```

Never stop another session's app on your own initiative.

## Run (human path)

```powershell
cargo run
```

Opens the window and blocks until you close it. Verified to launch the app, but useless for a
headless agent — you get no screenshot and it never returns. Use the driver instead.

## Test

```powershell
cargo test
```

Unit/integration tests. Some require Win32 APIs and only run on Windows (CI is
`windows-latest`-only). This is a sanity check, not a substitute for driving the app.

## Gotchas

- **Never split launch and capture across tool calls.** The app is gone by the second call.
  Everything must be one `driver.ps1` (or one PowerShell) invocation.
- **Never use screen capture / BitBlt.** It returns black *and* breaks the window for
  subsequent `PrintWindow` calls. The driver only uses `PrintWindow`.
- **Only ever kill the PID you started.** With parallel worktrees, multiple `nextfiler.exe`
  can be running; killing by process *name* can take down another session's app and lead you
  to measure the wrong window. The driver captures `Start-Process -PassThru` `.Id` and kills
  only that. To clean up leftovers, filter by path:
  `Get-CimInstance Win32_Process -Filter "Name='nextfiler.exe'" | ? { $_.ExecutablePath -like '*<your-worktree>*' }`.
- **DPI.** The driver calls `SetProcessDpiAwarenessContext(-4)` before any `GetWindowRect`;
  without it, rects come back virtualized (×96/144) on a 150%-scaled monitor and you misread
  every dimension.
- **Config decides the sidebar.** `config.toml` is read from the exe's directory
  (`target/debug/config.toml`), and a worktree's copy is a minimal auto-generated stub with
  no cloud `client_id`, so the **cloud drives section (SharePoint/OneDrive/GDrive/Dropbox/Box)
  is absent** from the tree. That is expected in a worktree — not a bug. To exercise cloud UI,
  copy a populated config over it:
  `Copy-Item -Force C:\home\workspace\project\nextfiler\target\debug\config.toml target\debug\config.toml`.
- **Synthetic clicks don't reach the tree/list.** The self-drawn `NextFilerItemListView`
  ignores injected mouse clicks (normal child controls like the breadcrumb do receive them).
  For navigation, prefer `-StartPath` (a real command-line arg) over synthesizing input.

## Troubleshooting

- **`exe not found: target/debug/nextfiler.exe`** — run `cargo build` first.
- **`a NextFiler instance is already running for this user`** — the driver's single-instance
  guard. Another `nextfiler.exe` (this or another session/worktree) holds the pipe; a launch
  would just forward to it. Don't auto-resolve: ask the user to **wait** (re-run with `-Wait`)
  or **stop** it (`Stop-Process -Id <pid>`, only with their OK). See "Concurrent sessions".
- **`timed out ... waiting for other NextFiler instance(s) to exit`** — `-Wait` hit its
  timeout; the other instance is still up. Raise `-WaitTimeoutSec`, or ask the user to stop it.
- **`process exited before showing a window`** — the launch forwarded to an existing instance
  (see above) or panicked at startup. The app inherits the driver's stdout/stderr, so its log
  lines (and any panic) appear inline in the driver's own output — read them there.
- **`no main window within timeout`** — the process is alive but never created a window within
  20s. Rare; increase settle time or re-run. The window title is `NextFiler`.
- **Screenshot is black** — you (or a code change) used `BitBlt`/`CopyFromScreen` on the
  window earlier in the same run, which poisons `PrintWindow`. Start a fresh invocation; the
  driver alone never triggers this.
