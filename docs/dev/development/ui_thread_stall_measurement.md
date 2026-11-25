# Measuring UI Thread Stall Time

NextFiler runs on a single native Win32 UI thread. If you call a time-consuming operation inside the window procedure,
the app accepts no input at all for that time. In particular, **file system
APIs can fail to return for tens of seconds on a network drive**, so whether anything is called
synchronously from the UI thread must be confirmed by measurement.

This page summarizes that measurement procedure (established in #1198).

## What is measured

It sends `SendMessageTimeoutW(WM_NULL)` to the main window at a fixed interval and measures the time until it returns.
`WM_NULL` is a message for which the window procedure does nothing, so the time the round trip takes is
directly **"the time the UI thread was blocked by other work"**.

The script is [`tools/measure_ui_stall.ps1`](../../../tools/measure_ui_stall.ps1).

```powershell
pwsh -NoProfile -File tools/measure_ui_stall.ps1 -StartPath L:\pic
```

The main parameters:

| | Default | Meaning |
| --- | --- | --- |
| `-Exe` | `target/debug/nextfiler.exe` | The executable to measure |
| `-StartPath` | (none) | The folder to open at startup |
| `-DurationSec` | 60 | The number of seconds to keep measuring after the window appears |
| `-IntervalMs` | 120 | The interval between pings |
| `-TimeoutMs` | 4000 | A ping that exceeds this is counted as "did not return" |
| `-AttachPid` | (none) | Attach to an already running process (it neither starts nor terminates it) |
| `-Csv` | (none) | Where to write each sample |

In the output, `worst rtt (ms)` is the worst stall time, `stalls >= 4000ms` is the number of times it did not return, and
`stall at (s)` is the time of that. `window_shown_ms` is the time from startup until the window appears.

## Pitfalls

### Do not add `SMTO_ABORTIFHUNG`

If you add `SMTO_ABORTIFHUNG` to the `fuFlags` of `SendMessageTimeoutW`, it returns early once the window is judged to be
"hung". **It makes what you want to measure unmeasurable**, so use `SMTO_NORMAL` (0).

### Contamination by single-instance IPC

NextFiler runs only one instance per user and session (#487, the pipe
`\\.\pipe\nextfiler-<SID>-<session>`). If another NextFiler is running in the same Windows session, our launch forwards its
arguments to the earlier instance and exits immediately. As a result "the window does not appear" or "the window of a different process is
measured" happens.

The script checks for other instances in the same Windows session before launching, **recounts them at every sample too**, and
reports it as `contaminated`. Do not trust a measurement result where this is not 0.

### Startup time is not a basis for A/B discrimination

`window_shown_ms` swings from 593ms to over 20 seconds even for the same binary. The cause is precisely whether it "queries the network
synchronously at startup", so **it can be read as a trend, but you must not decide which is better
from a single value**. Use the number of stalls and the worst rtt for the decision.

### Settings are read from next to the binary

`config.toml` is read from the same directory as the executable. The previous tabs may be restored and
the `-StartPath` location may not be shown, so for A/B, either **place each binary in its own directory to
separate the settings**, or delete `config.toml` beforehand.

## Take a control

Whether a stall comes from network I/O can be found out by doing the same measurement on a local fixed disk.

```powershell
pwsh -NoProfile -File tools/measure_ui_stall.ps1 -StartPath C:\Windows -DurationSec 30
```

In the measurement of #1198, `C:\Windows` had a worst of 14.5ms over 187 samples and 0 stalls.

## Measurement example (#1198)

60 seconds with the mapped network drive `L:` (`\\NAS\Share`) displayed.
To remove the bias from ordering, the order was swapped across two rounds. Contamination was 0 in every case.

| Round | Binary | Until the window is shown | Worst rtt | Stalls over 4 seconds |
| --- | --- | --- | --- | --- |
| 1 | Before the fix | 20,017ms | 4,014ms | **7 times** |
| 1 | After the fix | 5,586ms | 15.6ms | 0 times |
| 2 | After the fix | 593ms | 16.9ms | 0 times |
| 2 | Before the fix | 10,074ms | 4,013ms | **14 times** |

The cause was that the existence-check timer with a 1-second period (#552) called `Path::exists()` on the UI thread.
`Path::exists()` opens a handle via `std::fs::metadata` = `CreateFileW`, so on SMB it becomes
real I/O. In a standalone measurement that hit the same `L:\pic` 25 times at 1-second intervals, where it normally takes 2 to 3ms,
it blocked periodically at **13.5s / 20.4s / 27.3s / 47.6s** (`GetFileAttributesW` was
under 1ms in every sample).

**Lesson: do not assume whether a file system API is fast, as long as the target can be over a network.**
The same kind of measurement also appeared in #881 (`GetDiskFreeSpaceExW` took
5,841ms on a NAS that was cold at connection time).
