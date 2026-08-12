//! コピー / 移動 / 複製で ACL・所有者がどう変わるかの検証（#1476）。
//!
//! NextFiler はセキュリティ記述子に一切触れず、`IFileOperation` の `CopyItem` / `MoveItem` へ
//! 丸投げしている。つまり結果は「OS がどう決めるか」だけで決まり、コードを読んでも分からない。
//! ここでは実際に ACE を仕込んだ材料を実経路（[`transfer::copy_items`] /
//! [`transfer::move_items`] / [`transfer::duplicate_item`]）へ通し、宛先の DACL を Win32 で
//! 読み直して**実測を仕様として固定する**。
//!
//! 事故は両方向にある。移動は明示 ACE と継承の遮断をそのまま持ち込む——**私的フォルダーを
//! 共有フォルダーへ移しても共有側の権限が付いてこない**（Directory Opus が個別設定で警告して
//! いるのはこれ。#1338）。逆にコピーは遮断ごと失われて宛先の継承が全面適用される——**私的
//! フォルダーをコピーすると公開される**。どちらも「ファイルは運べているのに権限だけ食い違う」
//! ため、実際に触ってみるまで気付けない。
//!
//! ## 材料の作り方
//!
//! ACE の**設定**は `icacls`（`crate::tests::links` が `mklink` を使うのと同じ理由——本物の
//! セキュリティ記述子でしか再現できない）、**判定**は Win32 API で行う。icacls の出力文字列は
//! 解析しない（アカウント名の表示はロケールとマシン名に依存するため）。判定はすべて SID 文字列
//! と ACE フラグの比較で、環境に依存しない。
//!
//! 目印には**この環境に自然には現れない SID** を選ぶ。`BUILTIN\Users` のような SID は
//! `%TEMP%` の継承 ACE に元から載っており、「宛先の継承が付いた」と「元から居た」を区別
//! できない。仕込む前に [`Fixture::new`] が 3 つの目印がどれも存在しないことを確かめている
//! （材料が主張どおりに組めていないまま緑になるのを防ぐ。#1572）。
//!
//! さらに、目印は `BUILTIN\*`（`S-1-5-32-*`）**以外**の well-known SID から採る。BUILTIN は
//! マシンローカルのエイリアスで、どれが存在するかは環境によって違う——実測で Windows 11 Home
//! には `Power Users`（`S-1-5-32-547`）が無く、`icacls` が「No mapping between account names
//! and security IDs was done」で落ちた。`S-1-1-0` / `S-1-5-6` / `S-1-5-19` は SID 権限機関が
//! 定義する固定値なので、どの Windows でも解決できる。

use super::*;
use crate::infrastructure::process_launch::to_wide;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_DACL_PROTECTED,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{PCWSTR, PWSTR};

/// 転送元の親フォルダーに置く継承 ACE の目印（Everyone）。宛先へ引き継がれてはいけない。
const SRC_INHERITED_SID: &str = "S-1-1-0";
/// 転送先フォルダーに置く継承 ACE の目印（NT AUTHORITY\\LOCAL SERVICE）。宛先で新たに付くはずのもの。
const DEST_INHERITED_SID: &str = "S-1-5-19";
/// 項目そのものに直接付ける明示（非継承）ACE の目印（NT AUTHORITY\\SERVICE）。
const EXPLICIT_SID: &str = "S-1-5-6";

/// `ACE_HEADER::AceFlags` の `INHERITED_ACE`。この ACE が親から降ってきたものか。
/// windows-rs の `INHERITED_ACE` は `AceFlags`（`u8`）と型が合わないため、`links.rs` の
/// `FILE_ATTRIBUTE_REPARSE_POINT` と同じくローカル定数で持つ。
const INHERITED_ACE_FLAG: u8 = 0x10;
/// `ACE_HEADER::AceType` の `ACCESS_ALLOWED_ACE_TYPE` / `ACCESS_DENIED_ACE_TYPE`。
/// ファイルの DACL に現れるのはこの 2 種だけで、どちらも SID の位置は同じ。
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;
const ACCESS_DENIED_ACE_TYPE: u8 = 0x01;

struct ComGuard;

impl ComGuard {
    fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        ComGuard
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

/// DACL の 1 エントリ。権限の中身（アクセスマスク）は見ない——ここで確かめたいのは
/// 「誰の ACE が残ったか / 誰から降ってきたか」だけなので、SID と継承フラグで足りる。
struct AceEntry {
    sid: String,
    inherited: bool,
}

/// 検証に使うぶんのセキュリティ記述子。
struct FileSecurity {
    aces: Vec<AceEntry>,
    /// `SE_DACL_PROTECTED`（継承の遮断＝「私的フォルダー」の実体）。
    protected: bool,
    /// 所有者の SID 文字列。
    owner: String,
}

impl FileSecurity {
    fn ace(&self, sid: &str) -> Option<&AceEntry> {
        self.aces.iter().find(|a| a.sid == sid)
    }

    fn has(&self, sid: &str) -> bool {
        self.ace(sid).is_some()
    }

    /// assert が落ちたときに DACL 全体を読めるようにする。
    fn dump(&self) -> String {
        let aces: Vec<String> = self
            .aces
            .iter()
            .map(|a| format!("{}{}", a.sid, if a.inherited { "(I)" } else { "" }))
            .collect();
        format!(
            "protected={} owner={} dacl=[{}]",
            self.protected,
            self.owner,
            aces.join(", ")
        )
    }
}

/// SID を `S-1-5-32-546` 形式の文字列にする。判定と assert メッセージの両方で使う。
///
/// # Safety
/// `sid` は有効な SID を指していること。
unsafe fn sid_to_string(sid: PSID) -> String {
    let mut raw = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(sid, &mut raw).expect("ConvertSidToStringSidW");
        let s = raw.to_string().expect("SID 文字列");
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut std::ffi::c_void)));
        s
    }
}

/// パスのセキュリティ記述子を読む。
fn read_security(path: &Path) -> FileSecurity {
    let wide = to_wide(path.as_os_str());
    let mut owner_sid = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: wide は null 終端済み。psd は成功時のみ確保され、最後に LocalFree する。
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner_sid),
            None,
            Some(&mut dacl),
            None,
            &mut psd,
        );
        assert_eq!(
            status,
            ERROR_SUCCESS,
            "GetNamedSecurityInfoW が失敗した: {} (code={})",
            path.display(),
            status.0
        );

        let mut control = 0u16;
        let mut revision = 0u32;
        GetSecurityDescriptorControl(psd, &mut control, &mut revision)
            .expect("GetSecurityDescriptorControl");
        let protected = control & SE_DACL_PROTECTED.0 != 0;

        let mut aces = Vec::new();
        if !dacl.is_null() {
            for i in 0..(*dacl).AceCount as u32 {
                let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
                GetAce(dacl, i, &mut ace).expect("GetAce");
                let header = &*(ace as *const ACE_HEADER);
                if header.AceType != ACCESS_ALLOWED_ACE_TYPE
                    && header.AceType != ACCESS_DENIED_ACE_TYPE
                {
                    continue;
                }
                // ALLOWED と DENIED は同じレイアウトなので、SID の位置は片方の型で引ける。
                let allowed = ace as *const ACCESS_ALLOWED_ACE;
                let sid = PSID(&raw const (*allowed).SidStart as *mut std::ffi::c_void);
                aces.push(AceEntry {
                    sid: sid_to_string(sid),
                    inherited: header.AceFlags & INHERITED_ACE_FLAG != 0,
                });
            }
        }

        let owner = sid_to_string(owner_sid);
        let _ = LocalFree(Some(HLOCAL(psd.0)));

        FileSecurity {
            aces,
            protected,
            owner,
        }
    }
}

/// `icacls` を実行する。失敗は環境不備なので panic させる（材料が組めていないまま
/// 緑になるのを防ぐ。#1572）。
fn icacls(args: &[&str]) {
    let out = Command::new("icacls")
        .args(args)
        .output()
        .expect("icacls の起動に失敗");
    assert!(
        out.status.success(),
        "icacls {:?} が失敗した: status={} stdout={} stderr={}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
}

/// フォルダーへ「配下に降りる」継承 ACE を足す。
fn grant_inheritable(dir: &Path, sid: &str) {
    icacls(&[
        &dir.to_string_lossy(),
        "/grant",
        &format!("*{sid}:(OI)(CI)(R)"),
    ]);
}

/// 項目そのものへ明示（非継承）ACE を足す。ファイルには継承フラグを付けられない。
fn grant_explicit(path: &Path, sid: &str) {
    let spec = if path.is_dir() {
        format!("*{sid}:(OI)(CI)(R)")
    } else {
        format!("*{sid}:(R)")
    };
    icacls(&[&path.to_string_lossy(), "/grant", &spec]);
}

/// 継承を遮断した「私的フォルダー」にする。遮断だけだと自分の分の ACE も消えて以後
/// 触れなくなるため、CREATOR OWNER（S-1-3-0）でフルアクセスを残す。
fn make_private(dir: &Path) {
    icacls(&[
        &dir.to_string_lossy(),
        "/inheritance:r",
        "/grant",
        "*S-1-3-0:(OI)(CI)(F)",
    ]);
}

/// 転送元 `src` と転送先 `dest` を、それぞれ別の継承 ACE 付きで用意する。
struct Fixture {
    _temp: TempDir,
    src: PathBuf,
    dest: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().to_path_buf();
        let src = root.join("src");
        let dest = root.join("dest");
        std::fs::create_dir(&src).expect("src");
        std::fs::create_dir(&dest).expect("dest");

        // 目印がもともと居ないことを確かめる。居るなら「宛先の継承が付いた」と
        // 「元から居た」を区別できず、以後の assert が意味を失う。
        let before = read_security(&src);
        for sid in [SRC_INHERITED_SID, DEST_INHERITED_SID, EXPLICIT_SID] {
            assert!(
                !before.has(sid),
                "目印の SID {sid} が仕込む前から DACL に居る（別の目印を選ぶ必要がある）: {}",
                before.dump()
            );
        }

        grant_inheritable(&src, SRC_INHERITED_SID);
        grant_inheritable(&dest, DEST_INHERITED_SID);
        Fixture {
            _temp: temp,
            src,
            dest,
        }
    }

    /// 転送元に、親の継承 ACE を受け取ったファイルを作る。
    fn src_file(&self, name: &str) -> PathBuf {
        let path = self.src.join(name);
        std::fs::write(&path, b"payload").expect("src file");
        let sec = read_security(&path);
        assert!(
            sec.has(SRC_INHERITED_SID),
            "転送元の継承 ACE がファイルへ降りていない: {}",
            sec.dump()
        );
        path
    }

    /// 転送元に、親の継承 ACE を受け取ったフォルダー（子 1 つ）を作る。
    fn src_dir(&self, name: &str) -> PathBuf {
        let path = self.src.join(name);
        std::fs::create_dir(&path).expect("src dir");
        std::fs::write(path.join("child.txt"), b"payload").expect("child");
        path
    }
}

/// NTFS のファイル ID。同じなら「同じオブジェクトが付け替わった」、違えば「新しい
/// オブジェクトが作られた」。所有者や ACL が誰の決めた値になるかの前提になる。
///
/// `std::os::windows::fs::MetadataExt::file_index` は unstable なので Win32 から直接取る。
fn file_id(path: &Path) -> u64 {
    let wide = to_wide(path.as_os_str());
    // SAFETY: wide は null 終端済み。ハンドルは必ず閉じる。アクセス権 0 はメタデータの
    // 問い合わせだけを許すもので、転送中でも他のハンドルと衝突しない。
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .unwrap_or_else(|e| panic!("CreateFileW: {} ({e})", path.display()));
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let result = GetFileInformationByHandle(handle, &mut info);
        let _ = CloseHandle(handle);
        result.expect("GetFileInformationByHandle");
        ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64
    }
}

// ------------------------------------------------------------------ コピー

/// コピーは**宛先の継承だけ**を持つ新しいオブジェクトを作る。転送元の継承 ACE も明示 ACE も
/// 引き継がれない。
#[test]
fn copy_applies_destination_inheritance_and_drops_source_aces() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let before = read_security(&src);
    assert!(
        before.has(EXPLICIT_SID) && !before.ace(EXPLICIT_SID).unwrap().inherited,
        "明示 ACE を仕込めていない: {}",
        before.dump()
    );

    transfer::copy_items(std::slice::from_ref(&src), &fx.dest, None, None, None, true)
        .expect("コピー");

    let after = read_security(&fx.dest.join("a.txt"));
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "コピー先に宛先フォルダーの継承 ACE が付いていない: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "コピー先へ転送元の継承 ACE が持ち込まれている: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "コピー先へ転送元の明示 ACE が持ち込まれている: {}",
        after.dump()
    );
}

/// 継承を遮断した「私的フォルダー」をコピーすると、**遮断ごと失われて宛先の継承が全面適用
/// される**。共有フォルダーへコピーした時点で中身が共有側の権限で読めるようになる、という
/// ことなので、事故としてはこちらの方が直接的である。
#[test]
fn copy_of_a_protected_folder_loses_the_inheritance_block() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);
    let before = read_security(&src);
    assert!(
        before.protected && before.has(EXPLICIT_SID) && !before.has(SRC_INHERITED_SID),
        "私的フォルダーを作れていない: {}",
        before.dump()
    );

    transfer::copy_items(std::slice::from_ref(&src), &fx.dest, None, None, None, true)
        .expect("私的フォルダーのコピー");

    let after = read_security(&fx.dest.join("private"));
    assert!(
        !after.protected,
        "コピー先で継承の遮断が保たれている（実測では外れる）: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID),
        "コピー先に宛先フォルダーの継承 ACE が付いていない: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "コピー先へ転送元の明示 ACE が持ち込まれている: {}",
        after.dump()
    );

    // 子も同じく宛先の継承だけになる。
    let child = read_security(&fx.dest.join("private").join("child.txt"));
    assert!(
        child.has(DEST_INHERITED_SID) && !child.has(EXPLICIT_SID),
        "コピー先の子が宛先の継承を受けていない: {}",
        child.dump()
    );
}

/// 複製（同じ親フォルダーへの別名コピー）もコピーと同じ扱いになる。
#[test]
fn duplicate_applies_the_parents_inheritance_and_drops_explicit_aces() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);

    transfer::duplicate_item(&src, "b.txt", None).expect("複製");

    let after = read_security(&fx.src.join("b.txt"));
    assert!(
        after.has(SRC_INHERITED_SID) && after.ace(SRC_INHERITED_SID).unwrap().inherited,
        "複製先に親フォルダーの継承 ACE が付いていない: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "複製先へ元の明示 ACE が持ち込まれている: {}",
        after.dump()
    );
}

// ------------------------------------------------------------------ 移動

/// 同一ボリュームの移動は**明示 ACE をそのまま持ち込み**、継承 ACE だけを宛先の親から
/// 張り直す。緩すぎる明示 ACE が制限の厳しい場所へ紛れ込む経路になる。
#[test]
fn same_volume_move_carries_explicit_aces_and_reinherits_from_the_destination() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);

    transfer::move_items(std::slice::from_ref(&src), &fx.dest, None, None, None, true)
        .expect("移動");

    let after = read_security(&fx.dest.join("a.txt"));
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "移動先へ明示 ACE が持ち込まれていない（実測では持ち込まれる）: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "移動先で宛先フォルダーの継承 ACE が張り直されていない: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "移動元から引き継いだ継承 ACE が残っている: {}",
        after.dump()
    );
}

/// 継承を遮断した「私的フォルダー」を移動すると、**遮断ごと運ばれて宛先の継承は一切付かない**。
/// 共有フォルダーへ移しても共有側の権限が付いてこない——Directory Opus が個別設定で警告して
/// いるのはこれ（#1338）。
#[test]
fn same_volume_move_keeps_a_protected_folders_inheritance_block() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    transfer::move_items(std::slice::from_ref(&src), &fx.dest, None, None, None, true)
        .expect("私的フォルダーの移動");

    let after = read_security(&fx.dest.join("private"));
    assert!(
        after.protected,
        "移動先で継承の遮断が外れている（実測では保たれる）: {}",
        after.dump()
    );
    assert!(
        !after.has(DEST_INHERITED_SID),
        "遮断したはずの移動先に宛先フォルダーの継承 ACE が付いている: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID),
        "移動先へ明示 ACE が持ち込まれていない: {}",
        after.dump()
    );
}

// -------------------------------------------------- オブジェクトの同一性 / 所有者

/// コピーは新しいオブジェクトを作り、同一ボリュームの移動は同じオブジェクトを付け替える。
/// ACL の違い（コピーは宛先の継承だけ / 移動は明示 ACE ごと運ぶ）はこの差から来ている。
///
/// 所有者はどちらの経路でも操作したユーザーのままである。**別ユーザーが所有するファイルを
/// 転送したときにどうなるかは測っていない**——所有者の付け替え（`icacls /setowner`）には
/// 管理者権限が要り、この検証環境では材料を作れない。
#[test]
fn copy_creates_a_new_object_while_same_volume_move_keeps_the_same_one() {
    let _com = ComGuard::new();
    let fx = Fixture::new();

    let copied_src = fx.src_file("c.txt");
    let copied_src_id = file_id(&copied_src);
    let owner_before = read_security(&copied_src).owner;
    transfer::copy_items(
        std::slice::from_ref(&copied_src),
        &fx.dest,
        None,
        None,
        None,
        true,
    )
    .expect("コピー");
    let copied = fx.dest.join("c.txt");

    let moved_src = fx.src_file("m.txt");
    let moved_src_id = file_id(&moved_src);
    transfer::move_items(
        std::slice::from_ref(&moved_src),
        &fx.dest,
        None,
        None,
        None,
        true,
    )
    .expect("移動");
    let moved = fx.dest.join("m.txt");

    assert_ne!(
        file_id(&copied),
        copied_src_id,
        "コピー先が転送元と同じオブジェクトになっている"
    );
    assert_eq!(
        file_id(&moved),
        moved_src_id,
        "同一ボリュームの移動で別オブジェクトが作られている"
    );

    assert_eq!(
        read_security(&copied).owner,
        owner_before,
        "コピー先の所有者が操作したユーザーと違う"
    );
    assert_eq!(
        read_security(&moved).owner,
        owner_before,
        "移動先の所有者が変わっている"
    );
}
