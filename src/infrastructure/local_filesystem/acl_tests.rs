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
//! 測っているのは**同一ボリュームのローカル NTFS どうし**だけである（`TempDir` の下で完結する）。
//! ボリュームをまたぐ転送は検証環境に第 2 のローカルボリュームが無く測れていないため、ここでは
//! 何も主張しない（#1589）。
//!
//! さらに、目印は `BUILTIN\*`（`S-1-5-32-*`）**以外**の well-known SID から採る。BUILTIN は
//! マシンローカルのエイリアスで、どれが存在するかは環境によって違う——実測で Windows 11 Home
//! には `Power Users`（`S-1-5-32-547`）が無く、`icacls` が「No mapping between account names
//! and security IDs was done」で落ちた。`S-1-1-0` / `S-1-5-6` / `S-1-5-19` は SID 権限機関が
//! 定義する固定値なので、どの Windows でも解決できる。

use super::*;
use crate::domain::acl::{AclAction, AclSnapshot};
use crate::infrastructure::com_scope::ComScope;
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

/// DACL を **NULL**（＝誰でも全アクセス）にし、継承も遮断する。
///
/// `icacls` では作れない状態なので Win32 で直接組む——`SetNamedSecurityInfoW` に
/// `DACL_SECURITY_INFORMATION` を渡しつつ DACL を `None` にすると NULL DACL になる
/// （被テスト側は「読む」側なので、材料の作り方が同じ API でも判定を肩代わりしない）。
fn set_null_dacl(dir: &Path) {
    use windows::Win32::Security::Authorization::SetNamedSecurityInfoW;
    use windows::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION;

    let wide = to_wide(dir.as_os_str());
    // SAFETY: `wide` は NUL 終端。DACL を `None` にするのが NULL DACL の設定そのもの。
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
        )
    };
    assert_eq!(
        status, ERROR_SUCCESS,
        "NULL DACL を設定できない: {status:?}"
    );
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
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let before = read_security(&src);
    assert!(
        before.has(EXPLICIT_SID) && !before.ace(EXPLICIT_SID).unwrap().inherited,
        "明示 ACE を仕込めていない: {}",
        before.dump()
    );

    transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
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
    let _com = ComScope::new();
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

    transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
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
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);

    transfer::duplicate_item(&src, "b.txt", None, None)
        .1
        .expect("複製");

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
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);

    transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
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
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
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
    let _com = ComScope::new();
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
        transfer::ConflictHandling::PREAPPROVED,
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
        transfer::ConflictHandling::PREAPPROVED,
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

// ------------------------------------------- 転送後の調整オプション（#1583）

/// 調整を通した経路（`WritableFileSystem::adjust_transfer_acl` の実体）。
///
/// **ジョブ層と同じ順序**——転送してから、返ってきた [`TransferDest`] に対して調整する。
/// 調整だけを単体で呼ぶ形にすると、`overwrote` や実宛先の捕捉がテストの作り物になり、
/// 「実際に転送した結果へ適用する」という肝心の前提が測れない。
fn adjust(dests: &[TransferDest], action: &AclAction) -> Vec<AclSnapshot> {
    let (snapshots, result) = acl::adjust_transfer_acl(dests, action);
    result.expect("アクセス権の調整");
    snapshots
}

/// **コピー元の権限を保持する**を選ぶと、明示 ACE と継承の遮断がコピー先へ持ち込まれる。
///
/// 既定（[`copy_of_a_protected_folder_loses_the_inheritance_block`]）と正反対の結果になることが
/// この設定の目的。私的フォルダーを共有フォルダーへコピーしても中身が読めるようにならない。
///
/// **配下は触っていない**のに子まで揃うことをここで実測する——`SetNamedSecurityInfoW` が
/// 継承可能な ACE を子オブジェクトへ伝播するという前提に乗っているので、その前提自体を
/// 固定する（文書がそう書いていても、支えているのが偶然なら形を変えた瞬間に消える）。
#[test]
fn copy_with_preserve_carries_the_explicit_aces_and_the_inheritance_block() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("私的フォルダーのコピー");
    adjust(&dests, &AclAction::PreserveFromSource);

    let after = read_security(&fx.dest.join("private"));
    assert!(
        after.protected,
        "コピー先で継承の遮断が復元されていない: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "コピー元の明示 ACE が持ち込まれていない: {}",
        after.dump()
    );
    assert!(
        !after.has(DEST_INHERITED_SID),
        "遮断したのに宛先フォルダーの継承 ACE が残っている: {}",
        after.dump()
    );

    // 配下は 1 度も触っていない。ここが揃うのは OS が継承 ACE を伝播するから。
    let child = read_security(&fx.dest.join("private").join("child.txt"));
    assert!(
        !child.has(DEST_INHERITED_SID),
        "子に宛先フォルダーの継承 ACE が残っている（伝播していない）: {}",
        child.dump()
    );
    assert!(
        child.has(EXPLICIT_SID) && child.ace(EXPLICIT_SID).unwrap().inherited,
        "子が親の明示 ACE を継承していない: {}",
        child.dump()
    );
}

/// 遮断していない項目を「保持」すると、**明示 ACE は付き、宛先の継承もそのまま残る**。
///
/// 遮断した項目（上のテスト）とは結果が違うところが要点で、あちらは宛先の継承が消える。
/// 転送元が親から継承していた ACE がコピー先へ現れないことも併せて固定する——ただし
/// **これを支えているのは OS のほう**である（変異検証では、継承 ACE を落とす絞り込みを外しても
/// ここは緑のままだった。`SetNamedSecurityInfoW` が継承フラグの立った ACE を捨てる）。
/// 絞り込みが効いているのは「調整するものがあるか」の判定で、そちらは
/// [`an_item_with_nothing_to_adjust_is_left_untouched`] が押さえている。
#[test]
fn copy_with_preserve_does_not_turn_inherited_aces_into_explicit_ones() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let before = read_security(&src);
    assert!(
        before.has(SRC_INHERITED_SID) && before.ace(SRC_INHERITED_SID).unwrap().inherited,
        "コピー元が継承 ACE を持っていない（材料が組めていない）: {}",
        before.dump()
    );

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("コピー");
    adjust(&dests, &AclAction::PreserveFromSource);

    let after = read_security(&fx.dest.join("a.txt"));
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "コピー元の明示 ACE が持ち込まれていない: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "コピー元が継承していた ACE まで持ち込まれている: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "遮断していないのに宛先フォルダーの継承 ACE が消えている: {}",
        after.dump()
    );
    assert!(
        !after.protected,
        "コピー元が遮断していないのに宛先で遮断されている: {}",
        after.dump()
    );
}

/// **移動先の権限を継承し直す**を選ぶと、遮断が解除され明示 ACE が落ちて移動先の継承だけになる。
///
/// 既定（[`same_volume_move_keeps_a_protected_folders_inheritance_block`]）と正反対。私的
/// フォルダーを共有フォルダーへ移したときに、共有側の権限が行き渡る。
#[test]
fn move_with_reinherit_drops_the_explicit_aces_and_the_inheritance_block() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("私的フォルダーの移動");
    adjust(&dests, &AclAction::ReinheritAtDest);

    let after = read_security(&fx.dest.join("private"));
    assert!(
        !after.protected,
        "移動先で継承の遮断が解除されていない: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "移動先に明示 ACE が残っている: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "移動先フォルダーの継承 ACE が付いていない: {}",
        after.dump()
    );

    let child = read_security(&fx.dest.join("private").join("child.txt"));
    assert!(
        child.has(DEST_INHERITED_SID),
        "子へ移動先の継承 ACE が伝播していない: {}",
        child.dump()
    );
}

/// 既定（何もしない）は 1 バイトも書き換えない。**この設定を触っていない利用者の転送が
/// 変わらないこと**そのものを固定する。
#[test]
fn the_default_action_writes_nothing() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("コピー");
    let before = read_security(&fx.dest.join("private"));
    let snapshots = adjust(&dests, &AclAction::SystemDefault);

    assert!(snapshots.is_empty(), "既定なのに記録が残っている");
    let after = read_security(&fx.dest.join("private"));
    assert_eq!(
        after.dump(),
        before.dump(),
        "既定なのに DACL が書き換わっている"
    );
    assert_eq!(after.protected, before.protected);
}

/// 明示 ACE も遮断も持たない項目は**書きに行かない**（記録も残さない）。**前向きの 2 つとも**。
///
/// 書きに行っても DACL の結果は同じだが、Undo が「戻したついでに書き戻す」項目の集合が転送した
/// 全件へ膨らむ——実際には何も変えていない項目まで含まれる。判定は移動側とコピー側で別々の腕に
/// あるので、片方だけ測ると**もう片方の腕を外しても緑のまま**になる。
#[test]
fn an_item_with_nothing_to_adjust_is_left_untouched() {
    let _com = ComScope::new();

    // 移動: 運ばれてきた明示 ACE も遮断も無い。
    let fx = Fixture::new();
    let src = fx.src_file("plain.txt");
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("移動");
    let snapshots = adjust(&dests, &AclAction::ReinheritAtDest);
    assert!(
        snapshots.is_empty(),
        "移動: 調整するものが無いのに記録が残っている: {snapshots:?}"
    );

    // コピー: コピー元に明示 ACE も遮断も無い（宛先の継承だけで既に望みの状態）。
    let fx = Fixture::new();
    let src = fx.src_file("plain.txt");
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("コピー");
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);
    assert!(
        snapshots.is_empty(),
        "コピー: 持ち込むものが無いのに記録が残っている: {snapshots:?}"
    );
}

/// **上書きした宛先は対象外**。既に在ったオブジェクトの権限を、利用者の指示なく書き換えない。
///
/// `overwrote` はシェルが上書きを行ったときに [`transfer`] が立てる印で、そのとき宛先は
/// 「この転送が作ったもの」ではない。捕捉の形を作り物にせず、**実際に上書きを起こしてから**
/// 測る。
#[test]
fn an_overwritten_destination_is_left_untouched() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    // 宛先に同名の既存ファイルを置いてから、明示 ACE 付きの転送元を上書きコピーする。
    let existing = fx.dest.join("a.txt");
    std::fs::write(&existing, b"existing").expect("existing");
    let before = read_security(&existing);

    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("上書きコピー");
    assert!(
        dests.iter().any(|d| d.overwrote),
        "上書きが起きていない（材料が組めていない）: {dests:?}"
    );

    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);

    assert!(snapshots.is_empty(), "上書きした宛先を記録している");
    let after = read_security(&existing);
    assert!(
        !after.has(EXPLICIT_SID),
        "上書きした宛先へコピー元の明示 ACE が持ち込まれている: {}",
        after.dump()
    );
    assert_eq!(
        after.dump(),
        before.dump(),
        "上書きした宛先の DACL が書き換わっている"
    );
}

/// **DACL が NULL の項目には触らない**（「コピー元の権限を保持する」を選んでいても）。
///
/// NULL の DACL は「誰でも全アクセス」という特別な状態で、ACE 0 個の DACL（誰も入れない）とは
/// 意味が正反対。持ち回れるのは ACE の列だけなので、遮断が立っているからと「0 個の DACL を
/// 遮断付きで書く」へ倒すと、**全開だった項目のコピーを誰も開けなくする**。触らなければ
/// Windows の既定の扱いのまま残るだけで済む。
///
/// **ここだけは実転送を通さない。** NULL DACL のフォルダーを `IFileOperation` へ積むと、
/// シェルが窓の出せないプロセスで確認を待って**戻ってこない**（実測で 60 秒超えて停止した）。
/// 測りたいのは調整側の判断なので、転送の実績（[`TransferDest`]）を組んで調整だけを通す。
#[test]
fn an_item_with_a_null_dacl_is_left_untouched() {
    let fx = Fixture::new();
    let src = fx.src_dir("nulldacl");
    set_null_dacl(&src);
    let before = read_security(&src);
    assert!(
        before.protected && before.aces.is_empty(),
        "NULL DACL の材料を作れていない: {}",
        before.dump()
    );

    // 宛先は「コピーが作ったばかりの、宛先の継承だけを持つフォルダー」に相当するもの。
    let dest = fx.dest.join("nulldacl");
    std::fs::create_dir(&dest).expect("dest dir");
    let dest_before = read_security(&dest);
    assert!(
        dest_before.has(DEST_INHERITED_SID),
        "宛先が継承を受けていない（材料が組めていない）: {}",
        dest_before.dump()
    );

    let dests = vec![TransferDest {
        src: src.clone(),
        dest: dest.clone(),
        overwrote: false,
    }];
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);

    assert!(snapshots.is_empty(), "NULL DACL の項目を書き換えている");
    let after = read_security(&dest);
    assert_eq!(
        after.dump(),
        dest_before.dump(),
        "宛先の DACL が書き換わっている"
    );
    assert!(!after.protected, "宛先が遮断されている: {}", after.dump());
}

/// 調整するのは**同一のローカルボリュームどうし**だけ（PR #1823 のレビュー P2）。
///
/// 宛先が「アクセス権を保存するか」だけを見ていると、**NTFS を backing に持つ SMB 共有**が
/// 素通りする——設定の説明も[仕様](../../../docs/dev/specs/operations/commands.md)も
/// 「同じドライブのローカルフォルダーどうしだけ」と約束しているので、そこを外れた組は
/// 触らない。別ボリューム間は #1476 の実測範囲の外でもある（#1589）。
///
/// **判定そのもの**（[`acl::pair_is_adjustable`]）はここで測る。第 2 のローカルボリュームは
/// この検証環境に無い（#1589）ので、別ボリュームどうしを弾くことはパスからは組めない——
/// 引き当てと判定を分けてあるのはそのため。実パスを通す側は
/// [`only_a_pair_on_one_local_volume_is_adjusted`] が見る。
#[test]
fn the_pair_rule_requires_one_volume_that_keeps_permissions() {
    let ntfs_a = acl::Volume {
        guid: "\\\\?\\Volume{aaaa}\\".encode_utf16().collect(),
        persists_acls: true,
    };
    let ntfs_a_again = acl::Volume {
        guid: ntfs_a.guid.clone(),
        persists_acls: true,
    };
    let ntfs_b = acl::Volume {
        guid: "\\\\?\\Volume{bbbb}\\".encode_utf16().collect(),
        persists_acls: true,
    };
    let fat_a = acl::Volume {
        guid: ntfs_a.guid.clone(),
        persists_acls: false,
    };

    assert!(
        acl::pair_is_adjustable(Some(&ntfs_a), Some(&ntfs_a_again)),
        "同一のローカルボリュームが対象外になっている"
    );
    assert!(
        !acl::pair_is_adjustable(Some(&ntfs_a), Some(&ntfs_b)),
        "別ボリューム間を調整の対象にしている（#1476 の実測範囲の外。#1589）"
    );
    assert!(
        !acl::pair_is_adjustable(Some(&ntfs_a), Some(&fat_a)),
        "アクセス権を保存しないボリュームを調整の対象にしている"
    );
    // 引けなかった側（ネットワーク上のパス）があれば対象外。
    assert!(!acl::pair_is_adjustable(None, Some(&ntfs_a)));
    assert!(!acl::pair_is_adjustable(Some(&ntfs_a), None));
    assert!(!acl::pair_is_adjustable(None, None));
}

/// 実パスを通した側。第 2 のローカルボリュームが無いので、**ネットワーク側**で測る。
/// UNC はボリューム GUID を持たないため、実在しない共有でも判定は成立する
/// （`GetVolumeNameForVolumeMountPointW` は綴りだけで失敗し、サーバーへは出て行かない）。
#[test]
fn only_a_pair_on_one_local_volume_is_adjusted() {
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    // 同一ボリューム（TempDir の下）は対象。
    assert!(
        acl::is_adjustable_pair(&src, &fx.dest),
        "同一のローカルボリュームが対象外になっている"
    );

    // 出所・宛先のどちら側がネットワークでも対象外。
    let unc = Path::new(r"\\nf-1583-no-such-host\share\dir");
    assert!(
        !acl::is_adjustable_pair(&src, unc),
        "ネットワーク上の宛先を調整の対象にしている"
    );
    assert!(
        !acl::is_adjustable_pair(unc, &fx.dest),
        "ネットワーク上の出所を調整の対象にしている"
    );

    // 実際に調整を通しても、対象外の組では 1 バイトも書かない。
    let before = read_security(&src);
    let dests = vec![TransferDest {
        src: src.clone(),
        dest: unc.to_path_buf(),
        overwrote: false,
    }];
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);
    assert!(snapshots.is_empty(), "対象外の組を記録している");
    assert_eq!(
        read_security(&src).dump(),
        before.dump(),
        "対象外なのに出所の DACL を触っている"
    );
}

/// `MAX_PATH`(260) を超える宛先でも調整できる（#1327 と同じ系統の話）。
///
/// アクセス権を読み書きする API は**ファイル API** なので `\\?\` 付きで渡す必要がある。素の
/// 変換だと深い階層でだけ「転送は成功したのにアクセス権の調整に失敗しました」が出る——
/// 症状が出る場所が限られるうえ、転送自体は通っているので気付きにくい。
///
/// 材料は短いパス側で組む（`icacls` は長パスを扱えない）。ここで測るのは**長い宛先を
/// 指せるか**で、`AclNotAdjusted` にならないこと・記録が 1 件返ることで見る。
///
/// **この検査だけでは変換の有無を切り分けられない**（`long_path_tests.rs` 冒頭と同じ事情）。
/// `longPathAware` マニフェストは OS 側のレジストリとの論理積で効くので、レジストリが 1 の
/// 機械では `\\?\` 変換を外してもここは緑のまま通る——実測でそうなった。変換そのものの門番は
/// [`crate::infrastructure::win32_path`] のユニットテストで、こちらは実経路がつながっている
/// ことを見る。
#[test]
fn a_destination_longer_than_max_path_can_still_be_adjusted() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let deep = crate::tests::long_paths::deep_dir(&fx.dest);
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &deep,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("長い宛先へのコピー");
    assert_eq!(dests.len(), 1, "宛先を捕捉できていない: {dests:?}");
    assert!(
        dests[0].dest.as_os_str().len() > 260,
        "宛先が長くない（材料が組めていない）: {:?}",
        dests[0].dest
    );

    let (snapshots, result) = acl::adjust_transfer_acl(&dests, &AclAction::PreserveFromSource);
    assert!(
        result.is_ok(),
        "長い宛先のアクセス権を調整できていない: {result:?}"
    );
    assert_eq!(snapshots.len(), 1, "長い宛先の記録が残っていない");
}

/// 移動の Undo は、**調整前のアクセス権を戻し先へ書き戻す**。
///
/// 移動は同じオブジェクトの付け替えなので、戻し転送だけでは権限が戻らない——取り消したはずの
/// 操作が「私的フォルダーの遮断が外れたまま」を残す。前向きのときの記録に従って書き戻す。
#[test]
fn undoing_a_reinherited_move_puts_the_permissions_back() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);
    let before = read_security(&src);

    // 前向きの移動 + 継承し直し。
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("移動");
    let snapshots = adjust(&dests, &AclAction::ReinheritAtDest);
    assert_eq!(snapshots.len(), 1, "調整の記録が 1 件でない: {snapshots:?}");
    assert_eq!(
        snapshots[0].path, src,
        "記録の書き戻し先が出所になっていない"
    );

    // Undo の戻し転送 + 書き戻し。
    let moved = fx.dest.join("private");
    let back = transfer::move_items(
        std::slice::from_ref(&moved),
        &fx.src,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("戻し転送");
    adjust(&back, &AclAction::Restore(snapshots));

    let after = read_security(&src);
    assert!(
        after.protected,
        "戻したのに継承の遮断が復元されていない: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "戻したのに明示 ACE が復元されていない: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "遮断を戻したのに出所フォルダーの継承 ACE が付いている: {}",
        after.dump()
    );
    assert_eq!(
        after.protected, before.protected,
        "遮断の状態が転送前と違う"
    );
}

/// 書き戻しは、**この戻し転送が実際に動かした項目**にしか触らない。
///
/// 記録の側にだけ載っているパス（例: 戻し転送が取りこぼした項目）へ書きに行くと、その場所に
/// 今ある別の実体の権限を書き換えることになる。
#[test]
fn restore_only_touches_what_this_transfer_moved() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    // 戻し先に、この転送とは無関係なファイルを置いておく。
    let bystander = fx.src.join("bystander.txt");
    std::fs::write(&bystander, b"payload").expect("bystander");
    let before = read_security(&bystander);

    let src = fx.src_file("moved.txt");
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("移動");
    assert_eq!(dests.len(), 1);
    let moved = fx.dest.join("moved.txt");
    let back = transfer::move_items(
        std::slice::from_ref(&moved),
        &fx.src,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("戻し転送");

    // 記録は「傍観者」を名指ししているが、戻し転送はそれを動かしていない。
    let forged = vec![AclSnapshot {
        path: bystander.clone(),
        acl: Vec::new(),
        protected: true,
    }];
    let snapshots = adjust(&back, &AclAction::Restore(forged));

    assert!(snapshots.is_empty(), "書き戻しを記録している");
    let after = read_security(&bystander);
    assert!(
        !after.protected,
        "この転送が動かしていない項目の遮断を書き換えている: {}",
        after.dump()
    );
    assert_eq!(
        after.dump(),
        before.dump(),
        "この転送が動かしていない項目の DACL を書き換えている"
    );
}
