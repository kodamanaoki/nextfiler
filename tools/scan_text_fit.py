"""Find text that does not fit its control in the running NextFiler (#2601).

    python tools/scan_text_fit.py [--exe target/debug/nextfiler.exe] [--dialogs] [--tsv out.tsv] en ja de ko zh-CN

It launches the app once per locale, selects every page of the settings dialog and measures each
visible control against the text it holds. With --dialogs it also opens the windows in DIALOGS,
measures them and closes them with WM_CLOSE, without confirming anything in them. A fixture folder
under the system temp directory is the only thing selected, and it is removed afterwards.

The fit tests in layout_constants.rs see the messages they are told about; this sees what is on
the screen, so run it when a catalog is added or a panel changes.

config.toml next to the exe is read, given the language, and restored afterwards. Copy a populated
config there first when working in a worktree: a stub without cloud client ids makes the app drop
saved sessions at startup.

Kinds reported, with needed > available in pixels:
  static-h, static-w   a wrapping label (lines below the frame disappear)
  check-w, check-h     a check box or radio button
  push-w, push-h       a push button (loses both ends)
  group-w              a group box caption
  combo-w              a combo box item
  header-w             a list column header
  tree-w               a tree item
Accepted without failing the run, and printed apart:
  tight                a one-line label a few pixels short (the line height has spare room, so the
                       ink fits; look at a capture if in doubt)
  cell-w               a list cell, usually user data, which the list shortens with an ellipsis
Exit code: 0 when only accepted findings remain, 1 otherwise. A control whose font cannot be read,
and a window that did not open, count against the run: what was not measured did not pass.
"""
import argparse, ctypes, ctypes.wintypes as w, os, re, shutil, subprocess, sys, tempfile, time, zipfile

u32 = ctypes.windll.user32; g32 = ctypes.windll.gdi32; k32 = ctypes.windll.kernel32
HWND = ctypes.c_void_p
u32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
u32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))  # per-monitor v2, before any rect is read
WNDENUM = ctypes.WINFUNCTYPE(w.BOOL, HWND, ctypes.c_void_p)
for f, rt, at in [
    (u32.SendMessageW, ctypes.c_ssize_t, [HWND, w.UINT, ctypes.c_size_t, ctypes.c_void_p]),
    (u32.SendMessageTimeoutW, ctypes.c_ssize_t, [HWND, w.UINT, ctypes.c_size_t, ctypes.c_void_p, w.UINT, w.UINT, ctypes.POINTER(ctypes.c_size_t)]),
    (u32.PostMessageW, w.BOOL, [HWND, w.UINT, ctypes.c_size_t, ctypes.c_void_p]),
    (u32.EnumWindows, w.BOOL, [WNDENUM, ctypes.c_void_p]),
    (u32.EnumChildWindows, w.BOOL, [HWND, WNDENUM, ctypes.c_void_p]),
    (u32.GetClassNameW, ctypes.c_int, [HWND, ctypes.c_wchar_p, ctypes.c_int]),
    (u32.GetWindowThreadProcessId, w.DWORD, [HWND, ctypes.POINTER(w.DWORD)]),
    (u32.IsWindowVisible, w.BOOL, [HWND]),
    (u32.GetClientRect, w.BOOL, [HWND, ctypes.c_void_p]),
    (u32.GetWindowRect, w.BOOL, [HWND, ctypes.c_void_p]),
    (u32.GetDlgCtrlID, ctypes.c_int, [HWND]),
    (u32.GetWindowLongPtrW, ctypes.c_ssize_t, [HWND, ctypes.c_int]),
    (u32.GetParent, HWND, [HWND]),
    (u32.GetDpiForWindow, w.UINT, [HWND]),
    (u32.DrawTextW, ctypes.c_int, [HWND, ctypes.c_wchar_p, ctypes.c_int, ctypes.c_void_p, w.UINT]),
    (g32.GetObjectW, ctypes.c_int, [HWND, ctypes.c_int, ctypes.c_void_p]),
    (g32.CreateFontIndirectW, HWND, [ctypes.c_void_p]),
    (g32.CreateCompatibleDC, HWND, [HWND]),
    (g32.SelectObject, HWND, [HWND, HWND]),
    (g32.GetStockObject, HWND, [ctypes.c_int]),
    (k32.OpenProcess, ctypes.c_void_p, [w.DWORD, w.BOOL, w.DWORD]),
    (k32.VirtualAllocEx, ctypes.c_void_p, [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, w.DWORD, w.DWORD]),
    (k32.VirtualFreeEx, w.BOOL, [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, w.DWORD]),
    (k32.ReadProcessMemory, w.BOOL, [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p]),
    (k32.WriteProcessMemory, w.BOOL, [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p]),
    (k32.CloseHandle, w.BOOL, [ctypes.c_void_p]),
]:
    f.restype = rt; f.argtypes = at


class RECT(ctypes.Structure):
    _fields_ = [("l", ctypes.c_long), ("t", ctypes.c_long), ("r", ctypes.c_long), ("b", ctypes.c_long)]


class LOGFONTW(ctypes.Structure):
    _fields_ = [("h", ctypes.c_long), ("wd", ctypes.c_long), ("esc", ctypes.c_long), ("ori", ctypes.c_long),
                ("wt", ctypes.c_long), ("it", ctypes.c_ubyte), ("ul", ctypes.c_ubyte), ("so", ctypes.c_ubyte),
                ("cs", ctypes.c_ubyte), ("op", ctypes.c_ubyte), ("cp", ctypes.c_ubyte), ("q", ctypes.c_ubyte),
                ("pf", ctypes.c_ubyte), ("face", ctypes.c_wchar * 32)]


WM_CLOSE, WM_GETTEXT, WM_GETFONT, WM_COMMAND, BM_CLICK = 0x10, 0x0D, 0x31, 0x111, 0xF5
TVM_EXPAND, TVM_GETITEMRECT, TVM_GETNEXTITEM, TVM_SELECTITEM, TVM_GETITEMW = 0x1102, 0x1104, 0x110A, 0x110B, 0x113E
TVGN_ROOT, TVGN_NEXT, TVGN_CHILD, TVGN_CARET = 0, 1, 4, 9
LVM_GETHEADER, LVM_GETITEMCOUNT, LVM_GETCOLUMNWIDTH, LVM_GETITEMTEXTW = 0x101F, 0x1004, 0x101D, 0x1073
HDM_GETITEMCOUNT, HDM_GETITEMW = 0x1200, 0x120B
CB_GETCOUNT, CB_GETLBTEXT, CB_GETLBTEXTLEN = 0x146, 0x148, 0x149
DT_WORDBREAK, DT_CALCRECT, DT_SINGLELINE, DT_EXPANDTABS, DT_NOPREFIX = 0x10, 0x400, 0x20, 0x40, 0x800

# Windows that are safe to open and close: opening them changes nothing, and WM_CLOSE cancels.
# Not here on purpose: anything that signs in (IDM_NET_*_LOGIN), the finish action countdown, and
# commands that act at once (IDM_FILE_NEW, IDM_EDIT_COPY in two panes, IDM_FILE_DUPLICATE).
DIALOGS = """IDM_HELP_ABOUT IDM_HELP_SHORTCUTS IDM_BATCH_RENAME IDM_FILE_BULK_CREATE IDM_TOOLS_CREATE_CHECKSUM
IDM_CLOUD_MANAGE IDM_NET_CONNECTIONS IDM_NET_SMB_CONNECTIONS IDM_TOOLS_FIND_DUPLICATES IDM_EDIT_COPY_EXCLUDING
IDM_TOOLS_EXPORT_LIST IDM_TOOLS_FILE_TYPE_SUMMARY IDM_TOOLS_JOB_LIST IDM_TOOLS_NOTIFICATIONS IDM_TOOLS_OPERATION_LOG
IDM_FILE_PROPERTIES IDM_SHOW_REGISTERED_FOLDER_DIALOG IDM_TAGS_MANAGE IDM_TAGS_RULES IDM_TOOLS_CONVERT_TEXT
IDM_FILE_TIMESTAMP IDM_EDIT_UNDO_HISTORY IDM_GO_VIRTUAL_TRASH IDM_NET_FTP_CONNECT IDM_NET_MEGA_CONNECT IDM_NET_S3_CONNECT
IDM_NET_SEAFILE_CONNECT IDM_NET_SFTP_CONNECT IDM_NET_SMB_CONNECT IDM_NET_WEBDAV_CONNECT IDM_EDIT_COPY_AS IDM_FILE_COMPRESS
IDM_FILE_SPLIT IDM_FILE_CREATE_LINK IDM_DIR_NEW""".split()
ARCHIVE_DIALOGS = ["IDM_ARCHIVE_PASSWORD", "IDM_FILE_EXTRACT"]
IGNORED_WINDOWS = {"NextFilerMainWindow", "PseudoConsoleWindow", "tooltips_class32", "NextFilerInfoTip", "NextFilerToast", "ComboLBox"}


def class_of(h):
    b = ctypes.create_unicode_buffer(128); u32.GetClassNameW(h, b, 128); return b.value


def text_of(h, cap=8192):
    b = ctypes.create_unicode_buffer(cap); n = ctypes.c_size_t(0)
    return b.value if u32.SendMessageTimeoutW(h, WM_GETTEXT, cap, b, 2, 2000, ctypes.byref(n)) else ""


def client_size(h):
    r = RECT(); u32.GetClientRect(h, ctypes.byref(r)); return r.r - r.l, r.b - r.t


def toplevels(pid):
    out = []
    def cb(h, _):
        p = w.DWORD(0); u32.GetWindowThreadProcessId(h, ctypes.byref(p))
        if p.value == pid and u32.IsWindowVisible(h):
            out.append(h)
        return True
    u32.EnumWindows(WNDENUM(cb), None)
    return out


def children(h):
    out = []
    def cb(c, _):
        out.append(c); return True
    u32.EnumChildWindows(h, WNDENUM(cb), None)
    return out


class Fonts:
    """Rebuilds a control's font here: selecting another process's HFONT falls back to System."""
    def __init__(self):
        self.cache = {}; self.dc = g32.CreateCompatibleDC(None)

    def of(self, h):
        handle = u32.SendMessageW(h, WM_GETFONT, 0, None)
        handle = ctypes.c_void_p(handle) if handle else g32.GetStockObject(13)
        lf = LOGFONTW()
        if not g32.GetObjectW(handle, ctypes.sizeof(LOGFONTW), ctypes.byref(lf)):
            return None
        key = (lf.face, lf.h, lf.wt)
        if key not in self.cache:
            self.cache[key] = g32.CreateFontIndirectW(ctypes.byref(lf))
        return self.cache[key]

    def measure(self, font, text, width, flags):
        previous = g32.SelectObject(self.dc, font)
        r = RECT(0, 0, width, 0)
        u32.DrawTextW(self.dc, text, len(text), ctypes.byref(r), flags | DT_CALCRECT)
        g32.SelectObject(self.dc, previous)
        return r.r - r.l, r.b - r.t


FONTS = Fonts()


class Remote:
    """A buffer in the app, for the messages that carry a pointer."""
    def __init__(self, pid):
        self.process = k32.OpenProcess(0x38, False, pid)
        self.addr = k32.VirtualAllocEx(self.process, None, 65536, 0x3000, 0x04)

    def write(self, data):
        k32.WriteProcessMemory(self.process, ctypes.c_void_p(self.addr), bytes(data), len(data), None)

    def read(self, offset, n):
        b = ctypes.create_string_buffer(n)
        k32.ReadProcessMemory(self.process, ctypes.c_void_p(self.addr + offset), b, n, None)
        return b.raw

    def string(self):
        return self.read(4096, 2048).decode("utf-16-le", "ignore").split("\0", 1)[0]

    def close(self):
        k32.VirtualFreeEx(self.process, ctypes.c_void_p(self.addr), 0, 0x8000); k32.CloseHandle(self.process)


def check_control(h, remote, dpi):
    """The findings of one visible control, as (kind, id, needed, available, text)."""
    cls = class_of(h).upper(); cid = u32.GetDlgCtrlID(h); cw, ch = client_size(h)
    style = u32.GetWindowLongPtrW(h, -16) & 0xFFFFFFFF
    font = FONTS.of(h)
    if font is None:
        return [("no-font", cid, 0, 0, class_of(h))]
    px = lambda v: v * dpi // 96
    out = []
    if cls == "STATIC":
        kind = style & 0x1F
        text = text_of(h)
        if kind not in (0, 1, 2, 0xB, 0xC) or not text or style & 0xC000:  # 0xC000: ellipsis styles
            return out
        flags = DT_EXPANDTABS | (DT_NOPREFIX if style & 0x80 else 0) | (DT_WORDBREAK if kind in (0, 1, 2) else 0)
        nw, nh = FONTS.measure(font, text, cw, flags)
        if nw > cw:
            out.append(("static-w", cid, nw, cw, text))
        if nh > ch:
            one_line = FONTS.measure(font, text, 0, DT_SINGLELINE)[1]
            out.append(("tight" if nh == one_line and nh - ch <= px(2) else "static-h", cid, nh, ch, text))
    elif cls == "BUTTON":
        kind = style & 0xF; text = text_of(h); multi = bool(style & 0x2000)
        if not text or kind == 0xB:
            return out
        if kind in (0, 1):
            margin = px(6)
            if multi:
                nh = FONTS.measure(font, text, cw - margin * 2, DT_WORDBREAK)[1]
                if nh > ch:
                    out.append(("push-h", cid, nh, ch, text))
            else:
                nw = FONTS.measure(font, text, 0, DT_SINGLELINE)[0] + margin * 2
                if nw > cw:
                    out.append(("push-w", cid, nw, cw, text))
        elif kind == 7:
            nw = FONTS.measure(font, text, 0, DT_SINGLELINE)[0] + px(20)
            if nw > cw:
                out.append(("group-w", cid, nw, cw, text))
        else:
            glyph = px(17)
            if multi:
                nh = FONTS.measure(font, text, cw - glyph, DT_WORDBREAK)[1]
                if nh > ch:
                    out.append(("check-h", cid, nh, ch, text))
            else:
                nw = FONTS.measure(font, text, 0, DT_SINGLELINE)[0] + glyph
                if nw > cw:
                    out.append(("check-w", cid, nw, cw, text))
    elif cls == "COMBOBOX":
        available = cw - px(23)
        for i in range(max(0, min(u32.SendMessageW(h, CB_GETCOUNT, 0, None), 300))):
            n = u32.SendMessageW(h, CB_GETLBTEXTLEN, i, None)
            if 0 < n < 2000:
                b = ctypes.create_unicode_buffer(n + 2)
                u32.SendMessageW(h, CB_GETLBTEXT, i, b)
                nw = FONTS.measure(font, b.value, 0, DT_SINGLELINE | DT_NOPREFIX)[0]
                if nw > available:
                    out.append(("combo-w", cid, nw, available, b.value))
    elif cls == "SYSLISTVIEW32":
        header = ctypes.c_void_p(u32.SendMessageW(h, LVM_GETHEADER, 0, None))
        if not header.value:
            return out
        columns = u32.SendMessageW(header, HDM_GETITEMCOUNT, 0, None)
        for col in range(columns):
            width = u32.SendMessageW(h, LVM_GETCOLUMNWIDTH, col, None)
            item = bytearray(72)  # HDITEMW on x64: mask, cxy, pszText at 8, cchTextMax at 24
            item[0:4] = (2).to_bytes(4, "little")
            item[8:16] = (remote.addr + 4096).to_bytes(8, "little")
            item[24:28] = (1024).to_bytes(4, "little")
            remote.write(item)
            if u32.SendMessageW(header, HDM_GETITEMW, col, ctypes.c_void_p(remote.addr)):
                text = remote.string()
                nw = FONTS.measure(font, text, 0, DT_SINGLELINE | DT_NOPREFIX)[0] + px(12)
                if text and nw > width:
                    out.append(("header-w", cid, nw, width, text))
            worst = None
            for row in range(min(u32.SendMessageW(h, LVM_GETITEMCOUNT, 0, None), 60)):
                item = bytearray(88)  # LVITEMW on x64: iSubItem at 8, pszText at 24, cchTextMax at 32
                item[8:12] = col.to_bytes(4, "little")
                item[24:32] = (remote.addr + 4096).to_bytes(8, "little")
                item[32:36] = (1024).to_bytes(4, "little")
                remote.write(item)
                if u32.SendMessageW(h, LVM_GETITEMTEXTW, row, ctypes.c_void_p(remote.addr)):
                    text = remote.string()
                    nw = FONTS.measure(font, text, 0, DT_SINGLELINE | DT_NOPREFIX)[0] + px(12) if text else 0
                    if nw > width and (worst is None or nw > worst[0]):
                        worst = (nw, text)
            if worst:
                out.append(("cell-w", cid, worst[0], width, worst[1]))
    return out


def scan(window, remote):
    dpi = u32.GetDpiForWindow(window)
    out = []
    for h in children(window):
        if u32.IsWindowVisible(h):
            out += check_control(h, remote, dpi)
    return out


def menu_ids(root):
    """IDM_* values are assigned in declaration order from MENU_ID_BASE (menu.rs)."""
    src = open(os.path.join(root, "src/presentation/components/menu.rs"), encoding="utf-8").read()
    body = src.split("\ndefine_menu_ids! {", 1)[1].split("\n}\n", 1)[0]
    return {name: 100 + i for i, name in enumerate(re.findall(r"^\s*(IDM_\w+);", body, re.M))}


class App:
    def __init__(self, exe, argv=()):
        env = dict(os.environ); env["USERNAME"] = "scan-text-fit"  # our own single-instance pipe
        self.p = subprocess.Popen([exe, *argv], env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.pid = self.p.pid
        try:
            self.main = self.wait_for("NextFilerMainWindow", 40)
        except TimeoutError:
            self.p.kill()
            raise
        self.remote = Remote(self.pid)
        time.sleep(2.5)

    def wait_for(self, cls, timeout):
        end = time.time() + timeout
        while time.time() < end:
            for h in toplevels(self.pid):
                if class_of(h) == cls:
                    return h
            time.sleep(.1)
        raise TimeoutError(cls)

    def post(self, command):
        u32.PostMessageW(self.main, WM_COMMAND, command, None)

    def extra_windows(self, before):
        return [t for t in toplevels(self.pid) if t not in before and class_of(t) not in IGNORED_WINDOWS]

    def close(self):
        self.remote.close()
        for t in toplevels(self.pid):
            if class_of(t) not in IGNORED_WINDOWS:
                u32.PostMessageW(t, WM_CLOSE, 0, None)
        time.sleep(.3)
        u32.PostMessageW(self.main, WM_CLOSE, 0, None)
        try:
            self.p.wait(5)
        except subprocess.TimeoutExpired:
            self.p.kill()  # a message box is holding the app; nothing here is worth answering it for
            self.p.wait(3)


def tree_items(tree):
    items = []
    def walk(item):
        while item:
            items.append(item)
            u32.SendMessageW(tree, TVM_EXPAND, 2, ctypes.c_void_p(item))
            child = u32.SendMessageW(tree, TVM_GETNEXTITEM, TVGN_CHILD, ctypes.c_void_p(item))
            if child:
                walk(child)
            item = u32.SendMessageW(tree, TVM_GETNEXTITEM, TVGN_NEXT, ctypes.c_void_p(item))
    walk(u32.SendMessageW(tree, TVM_GETNEXTITEM, TVGN_ROOT, None))
    return items


def tree_label(tree, item, remote):
    b = bytearray(80)  # TVITEMW on x64: mask, hItem at 8, pszText at 24, cchTextMax at 32
    b[0:4] = (0x11).to_bytes(4, "little")
    b[8:16] = item.to_bytes(8, "little")
    b[24:32] = (remote.addr + 4096).to_bytes(8, "little")
    b[32:36] = (1024).to_bytes(4, "little")
    remote.write(b)
    u32.SendMessageW(tree, TVM_GETITEMW, 0, ctypes.c_void_p(remote.addr))
    return remote.string()


def scan_settings(app, ids):
    rows = []
    app.post(ids["IDM_SETTINGS_OPEN"])
    dialog = app.wait_for("NextFilerSettingsDialog", 15); time.sleep(.5)
    tree = next(h for h in children(dialog) if class_of(h) == "SysTreeView32")
    tree_w = client_size(tree)[0]
    items = tree_items(tree)
    for item in items:
        label = tree_label(tree, item, app.remote)
        u32.SendMessageW(tree, TVM_SELECTITEM, TVGN_CARET, ctypes.c_void_p(item)); time.sleep(.25)
        rows += [(label, *f) for f in scan(dialog, app.remote)]
        app.remote.write(item.to_bytes(8, "little") + bytes(8))
        if u32.SendMessageW(tree, TVM_GETITEMRECT, 1, ctypes.c_void_p(app.remote.addr)):
            right = RECT.from_buffer_copy(app.remote.read(0, 16)).r
            if right > tree_w:
                rows.append((label, "tree-w", 100, right, tree_w, label))
    u32.PostMessageW(dialog, WM_CLOSE, 0, None); time.sleep(.4)
    return len(items), rows


def scan_command(app, command, name):
    before = toplevels(app.pid)
    if any(class_of(t) == "#32770" for t in before):
        return [], f"{name}: a message box was already open"
    app.post(command)
    end = time.time() + 3.5
    while time.time() < end and not app.extra_windows(before):
        time.sleep(.1)
    windows = app.extra_windows(before)
    if not windows:
        return [], f"{name}: no window opened"
    time.sleep(.5)
    rows = []
    for t in app.extra_windows(before):
        rows += [(class_of(t).replace("NextFiler", "") + "/" + name, *f) for f in scan(t, app.remote)]
    for _ in range(4):
        rest = app.extra_windows(before)
        if not rest:
            break
        for t in rest:
            u32.PostMessageW(t, WM_CLOSE, 0, None)
        time.sleep(.5)
    return rows, None


def set_language(config_text, locale):
    line = f'language = "{locale}"'
    if re.search(r"^language = .*$", config_text, re.M):
        return re.sub(r"^language = .*$", line, config_text, count=1, flags=re.M)
    return line + "\n" + config_text  # a top-level key must come before the first table


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("locales", nargs="+")
    parser.add_argument("--exe", default="target/debug/nextfiler.exe")
    parser.add_argument("--dialogs", action="store_true")
    parser.add_argument("--tsv")
    args = parser.parse_args()

    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    exe = os.path.abspath(args.exe)
    ids = menu_ids(root)
    config = os.path.join(os.path.dirname(exe), "config.toml")
    with open(config, encoding="utf-8", newline="") as f:
        original = f.read()

    fixture = tempfile.mkdtemp(prefix="nf-scan-text-fit-")
    sample = os.path.join(fixture, "sample.txt")
    with open(sample, "w", encoding="utf-8") as f:
        f.write("hello\n")
    archive = os.path.join(fixture, "sample.zip")
    with zipfile.ZipFile(archive, "w") as z:
        z.writestr("inner.txt", "x")

    failures = 0
    tsv = []
    try:
        for locale in args.locales:
            with open(config, "w", encoding="utf-8", newline="") as f:
                f.write(set_language(original, locale))
            app = App(exe, [sample])
            notes = []
            try:
                pages, rows = scan_settings(app, ids)
                if args.dialogs:
                    for name in DIALOGS:
                        found, note = scan_command(app, ids[name], name)
                        rows += found
                        notes += [note] if note else []
            finally:
                app.close()
            if args.dialogs:
                time.sleep(1)
                app = App(exe, [archive])
                try:
                    for name in ARCHIVE_DIALOGS:
                        found, note = scan_command(app, ids[name], name)
                        rows += found
                        notes += [note] if note else []
                finally:
                    app.close()
                time.sleep(1)
            unique = list(dict.fromkeys(rows))
            accepted = [r for r in unique if r[1] in ("tight", "cell-w")]
            failing = [r for r in unique if r[1] not in ("tight", "cell-w")]
            failures += len(failing) + len(notes)
            print(f"== {locale}: {pages} settings pages; {len(failing)} failing, {len(accepted)} accepted")
            for where, kind, cid, needed, available, text in failing:
                print(f"  {where[:40]:40} {kind:9} id={cid:<5} {needed:>4}>{available:<4} {text[:60]!r}")
            for note in notes:
                print("  note:", note)
            tsv += [(locale, *r) for r in unique]
    finally:
        with open(config, "w", encoding="utf-8", newline="") as f:
            f.write(original)
        shutil.rmtree(fixture, ignore_errors=True)
    if args.tsv:
        with open(args.tsv, "w", encoding="utf-8") as f:
            f.write("locale\twhere\tkind\tid\tneeded\tavailable\ttext\n")
            for row in tsv:
                f.write("\t".join(str(c).replace("\t", " ").replace("\r\n", " ").replace("\n", " ") for c in row) + "\n")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
