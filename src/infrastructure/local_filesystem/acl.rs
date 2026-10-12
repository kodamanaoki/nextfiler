//! 転送後のアクセス権（DACL）の調整（#1583）。
//!
//! [`WritableFileSystem::adjust_transfer_acl`] のローカル FS 実装。転送そのものは
//! `IFileOperation` に丸投げしたまま（[`transfer`](super::transfer)）で、ここは**終わった後に
//! 宛先の DACL だけを書き換える**。既定では呼ばれない——設定
//! （`[file_operations] copy_acl` / `move_acl`）で利用者が選んだときだけ通る。
//!
//! ## 触る範囲
//!
//! 転送したトップレベル項目だけで、配下へは降りない。`SetNamedSecurityInfoW` は DACL を
//! 設定すると**継承可能な ACE を子オブジェクトへ伝播する**ので、継承だけで権限が決まっている
//! 配下は自動で追随する（伝播が実際に起きることは `acl_tests.rs` で実測して固定してある——
//! 文書がそう書いていても、支えているのが偶然なら形を変えた瞬間に消える）。閉じたい事故は
//! どちらもトップレベルの「遮断」と「明示 ACE」で決まる:
//!
//! - コピー: 継承の遮断が外れ、私的フォルダーが宛先の継承で読めるようになる
//! - 移動: 明示 ACE と遮断がそのまま運ばれ、移動先の権限が付いてこない
//!
//! ## 明示 ACE だけを持ち回る理由
//!
//! 読むのも書くのも**継承していない ACE だけ**にしてある（`INHERITED_ACE`＝0x10 が立っている
//! ACE は落とす）。混ぜたまま書くと、親から降ってきたはずの ACE がその項目の明示 ACE に化け、
//! 以後は親の権限変更が届かなくなる——**はずだが、そこは OS も守っている**。変異検証で
//! この絞り込みを外しても宛先に転送元の継承 ACE は現れなかった（`SetNamedSecurityInfoW` が
//! 継承フラグの立った ACE を捨て、親から継承を引き直すため）。
//!
//! したがってこの絞り込みが実際に効いているのは**「調整するものがあるか」の判定**のほうである
//! （[`Dacl::empty`]）。外すと、継承 ACE しか持たない項目まで「明示 ACE がある」と数えて
//! 書きに行き、移動では書き戻しの対象が転送した全件へ膨らむ。
//!
//! ## パスの渡し方
//!
//! `GetNamedSecurityInfoW` / `SetNamedSecurityInfoW` / `GetVolumePathNameW` は**ファイル API**
//! なので、[`win32_path::file_api_wide`] で `\\?\` 付きへ変換して渡す（#1327）。素の
//! `to_wide` だと `MAX_PATH` を超える宛先で必ず失敗し、**転送は成功したのにアクセス権だけ
//! 調整できなかった**というエラーが深い階層でだけ出る。シェル API（`IFileOperation`）とは
//! 系統が逆で、あちらへは `\\?\` を渡してはいけない。

use crate::domain::acl::{AclAction, AclSnapshot};
use crate::domain::error::AppError;
use crate::domain::file_system::TransferDest;
use crate::infrastructure::local_filesystem::transfer::{index_by_key, match_key};
use crate::infrastructure::win32_path;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, ACL_REVISION, AddAce, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, InitializeAcl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::Storage::FileSystem::{
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
// windows-rs は `FILE_PERSISTENT_ACLS`（`GetVolumeInformationW` のフラグ）を
// `Win32_System_SystemServices` に置いている（`Win32_Storage_FileSystem` ではない）。
use windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
use windows::core::PCWSTR;

/// `ACE_HEADER::AceFlags` の `INHERITED_ACE`。windows-rs の定数は `AceFlags`（`u8`）と型が
/// 合わないため、`acl_tests.rs` と同じくローカル定数で持つ。
const INHERITED_ACE_FLAG: u8 = 0x10;

/// `AddAce` の「末尾へ足す」を表す位置。`MAXDWORD`。
const ACE_APPEND: u32 = u32::MAX;

/// 1 項目ぶんの DACL のスナップショット（このモジュール内の作業用）。
struct Dacl {
    /// 継承していない ACE だけを詰め直した DACL（DWORD 列）。
    acl: Vec<u32>,
    /// 継承を遮断していたか。
    protected: bool,
    /// 明示 ACE が 1 つも無く、遮断もされていないか。**「調整しても何も変わらない」の判定**に
    /// 使う（触らずに済むなら触らない）。
    empty: bool,
}

/// 転送後の DACL 調整（[`WritableFileSystem::adjust_transfer_acl`] の実体）。
///
/// [`WritableFileSystem::adjust_transfer_acl`]:
///     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl
pub(crate) fn adjust_transfer_acl(
    dests: &[TransferDest],
    action: &AclAction,
) -> (Vec<AclSnapshot>, Result<(), AppError>) {
    if action.is_noop() {
        return (Vec::new(), Ok(()));
    }

    let mut snapshots = Vec::new();
    let mut failed: Vec<PathBuf> = Vec::new();

    // `Restore` のときだけ、突き合わせる材料の索引を 1 回組んでおく（#2042）。`apply_one` の
    // 呼び出し 1 回ごとに `snapshots` を `find` すると、突き合わせのたびに `match_key`
    // （= `GetLongPathNameW` の syscall）を呼び直すことになる。
    let restore_index = match action {
        AclAction::Restore(snapshots) => Some(index_by_key(
            snapshots.iter().map(|s| (s.path.as_path(), s)),
            match_key,
        )),
        _ => None,
    };

    for dest in dests {
        // 上書きした項目は対象外。既存オブジェクトに元からあった権限を、利用者の指示なく
        // 書き換えることになる（宛先を「この転送が作ったもの」と言えるのは上書きでない場合だけ）。
        if dest.overwrote {
            continue;
        }
        // 同一のローカルボリュームどうしでなければ黙って対象外にする（約束した範囲の外）。
        // ここでエラーにしないのは、「アクセス権を扱わない場所へ運んだ」だけの転送が
        // 失敗として見えてしまうため。
        if !is_adjustable_pair(&dest.src, &dest.dest) {
            continue;
        }
        match apply_one(dest, action, restore_index.as_ref()) {
            Ok(Some(snapshot)) => snapshots.push(snapshot),
            Ok(None) => {}
            Err(()) => failed.push(dest.dest.clone()),
        }
    }

    let result = if failed.is_empty() {
        Ok(())
    } else {
        Err(AppError::AclNotAdjusted(super::display_names(&failed)))
    };
    (snapshots, result)
}

/// 1 項目を調整する。書き換えたら調整前のスナップショットを返し、**調整しても何も変わらない
/// ときは書きに行かず `None`** を返す。
///
/// `restore_index` は `action` が `Restore` のときに `adjust_transfer_acl` が 1 回だけ組んだ
/// 索引（#2042）。`Restore` 以外では `None`。
fn apply_one(
    dest: &TransferDest,
    action: &AclAction,
    restore_index: Option<&std::collections::HashMap<Vec<u16>, &AclSnapshot>>,
) -> Result<Option<AclSnapshot>, ()> {
    match action {
        AclAction::SystemDefault => Ok(None),
        AclAction::PreserveFromSource => {
            // 権限の出所はコピー元。コピー元が明示 ACE も遮断も持たないなら、コピーが作った
            // 「宛先の継承だけ」がそのまま望みの状態なので触らない。
            let desired = read_dacl(&dest.src)?;
            if desired.empty {
                return Ok(None);
            }
            let before = read_dacl(&dest.dest)?;
            write_dacl(&dest.dest, &desired)?;
            Ok(Some(snapshot(dest, before)))
        }
        AclAction::ReinheritAtDest => {
            // 落とす対象は宛先（＝移動で運ばれてきた同じオブジェクト）が持っているもの。
            let before = read_dacl(&dest.dest)?;
            if before.empty {
                return Ok(None);
            }
            write_dacl(
                &dest.dest,
                &Dacl {
                    acl: empty_acl(),
                    protected: false,
                    empty: true,
                },
            )?;
            Ok(Some(snapshot(dest, before)))
        }
        AclAction::Restore(_) => {
            // 書き戻す先は「戻し転送で着地したパス」。前向きのときに記録した出所パスと
            // 突き合わせ、**この戻し転送が実際に動かした項目にだけ**書き戻す。他人のパスを
            // 拾わないためのガードで、突き合わない項目は黙って飛ばす。索引は
            // `adjust_transfer_acl` 側で 1 回だけ組んである（#2042）。
            let Some(found) = restore_index.and_then(|i| i.get(&match_key(&dest.dest))) else {
                return Ok(None);
            };
            write_dacl(
                &dest.dest,
                &Dacl {
                    acl: found.acl.clone(),
                    protected: found.protected,
                    empty: false,
                },
            )?;
            // 書き戻しは記録しない。Redo は前向きの経路（設定に従う調整）が作り直す。
            Ok(None)
        }
    }
}

/// 調整前の状態を、**書き戻す先のパス**（＝出所）と対にして持つ。
///
/// 宛先ではなく出所を持つのは、これを使うのが移動の Undo だから——戻し転送が終わったとき、
/// 項目が居るのは出所のほうである。
fn snapshot(dest: &TransferDest, before: Dacl) -> AclSnapshot {
    AclSnapshot {
        path: dest.src.clone(),
        acl: before.acl,
        protected: before.protected,
    }
}

/// `path` の DACL から、継承していない ACE だけを集める。
fn read_dacl(path: &Path) -> Result<Dacl, ()> {
    let wide = win32_path::file_api_wide(path);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `wide` は NUL 終端で呼び出し中は生存している。`psd` は成功時にだけ確保され、
    //         この関数を抜ける前に必ず `LocalFree` する。`dacl` は `psd` の内部を指すので
    //         個別には解放しない。
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut psd,
        );
        if status != ERROR_SUCCESS {
            // 利用者へ出す文言は「どれが調整できなかったか」までしか言えない（原因が 1 つに
            // 決まらないため。`ItemsNotTransferred` と同じ規約）。**原因を追える形はログにしか
            // 残らない**ので、Win32 のコードをここで落とさない。
            log::warn!(
                "GetNamedSecurityInfoW failed: path={} code={}",
                path.display(),
                status.0
            );
            return Err(());
        }

        let mut control = 0u16;
        let mut revision = 0u32;
        let protected = GetSecurityDescriptorControl(psd, &mut control, &mut revision).is_ok()
            && control & SE_DACL_PROTECTED.0 != 0;

        // **DACL が NULL の項目には触らない**（遮断されていても）。
        //
        // NULL の DACL は「誰でも全アクセス」という特別な状態で、**ACE 0 個の DACL
        // （＝誰も入れない）とは意味が正反対**。ここが持てるのは ACE の列だけなので、
        // 忠実に写すことも書き戻すこともできない——`protected` が立っているからと
        // 「0 個の DACL を遮断付きで書く」へ倒すと、全開だった項目を**誰も開けなくする**。
        // 触らなければ OS の既定の扱い（現行挙動）のまま残るだけで済む。
        let Some(dacl) = dacl.as_ref() else {
            let _ = LocalFree(Some(HLOCAL(psd.0)));
            return Ok(Dacl {
                acl: empty_acl(),
                protected,
                empty: true,
            });
        };

        let mut explicit: Vec<&ACE_HEADER> = Vec::new();
        for index in 0..dacl.AceCount as u32 {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, index, &mut ace).is_err() {
                continue;
            }
            let header = &*(ace as *const ACE_HEADER);
            if header.AceFlags & INHERITED_ACE_FLAG != 0 {
                continue;
            }
            explicit.push(header);
        }

        let acl = build_acl(&explicit);
        let _ = LocalFree(Some(HLOCAL(psd.0)));
        let acl = acl?;
        let empty = !protected && explicit.is_empty();
        Ok(Dacl {
            acl,
            protected,
            empty,
        })
    }
}

/// ACE の並びを 1 つの DACL（DWORD 列）へ詰め直す。
///
/// # Safety
///
/// `aces` の各要素は、呼び出し中に生きている有効な ACE を指していること。
unsafe fn build_acl(aces: &[&ACE_HEADER]) -> Result<Vec<u32>, ()> {
    let body: usize = aces.iter().map(|a| a.AceSize as usize).sum();
    let size = std::mem::size_of::<ACL>() + body;
    // `ACL` も個々の ACE も 4 の倍数の大きさを持つので端数は出ないが、将来の値に備えて切り上げる。
    let mut buf = vec![0u32; size.div_ceil(4)];
    let acl = buf.as_mut_ptr() as *mut ACL;

    // SAFETY: `buf` は `size` バイト以上を連続で持ち、DWORD 境界に置かれている（`Vec<u32>`）。
    unsafe {
        if InitializeAcl(acl, size as u32, ACL_REVISION).is_err() {
            return Err(());
        }
        for ace in aces {
            let ptr = *ace as *const ACE_HEADER as *const std::ffi::c_void;
            if AddAce(acl, ACL_REVISION, ACE_APPEND, ptr, ace.AceSize as u32).is_err() {
                return Err(());
            }
        }
    }
    Ok(buf)
}

/// ACE を 1 つも持たない DACL。
fn empty_acl() -> Vec<u32> {
    // SAFETY: 空の並びなので参照は 1 つも読まれない。
    unsafe { build_acl(&[]) }.unwrap_or_default()
}

/// `path` の DACL を `desired` の内容へ設定する。
///
/// 遮断の有無は `PROTECTED` / `UNPROTECTED_DACL_SECURITY_INFORMATION` で**必ずどちらかを明示**
/// する。省略すると現在の遮断状態が据え置かれ、「継承し直す」が遮断されたフォルダーで何も
/// しないまま成功する。
fn write_dacl(path: &Path, desired: &Dacl) -> Result<(), ()> {
    if desired.acl.is_empty() {
        return Err(());
    }
    let wide = win32_path::file_api_wide(path);
    let protection = if desired.protected {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    // SAFETY: `wide` は NUL 終端。`desired.acl` は [`build_acl`] が組んだ有効な ACL で、
    //         呼び出し中は生存している。所有者・グループ・SACL は触らないので `None`。
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | protection,
            None,
            None,
            Some(desired.acl.as_ptr() as *const ACL),
            None,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        // 読み取り側と同じ理由でコードをログへ残す。
        log::warn!(
            "SetNamedSecurityInfoW failed: path={} code={}",
            path.display(),
            status.0
        );
        Err(())
    }
}

/// 調整の対象になる `(出所, 宛先)` の組か（#1583, PR #1823 のレビュー P2）。
///
/// **同一のローカルボリュームどうしに限る**。設定の説明も
/// [`commands.md`](../../../../docs/dev/specs/operations/commands.md) も「同じドライブの
/// ローカルフォルダーどうしだけ」と約束しているので、判定もそこへ揃える。宛先が
/// `FILE_PERSISTENT_ACLS` を返すかだけを見ていると、**NTFS を backing に持つ SMB 共有**が
/// 素通りする——利用者が「無視される」と思っている共有の DACL を書き換えることになるし、
/// 別ボリューム間の挙動は #1476 の実測範囲の外（#1589 が未検証のまま残している）。
///
/// 判定は 3 つとも [`volume_of`] の 1 回の問い合わせから導く（同じ材料から 2 度導くと片方を
/// 忘れる）。どちらかのボリュームを引けない場合は**調整しない側へ倒す**。
pub(crate) fn is_adjustable_pair(src: &Path, dest: &Path) -> bool {
    pair_is_adjustable(volume_of(src).as_ref(), volume_of(dest).as_ref())
}

/// [`is_adjustable_pair`] の判定そのもの。引き当てと分けてあるのは、**この機械では第 2 の
/// ローカルボリュームを作れない**（#1589）ため——別ボリュームどうしを弾くことは、パスからは
/// 材料を組めず、ここでしか測れない。
pub(crate) fn pair_is_adjustable(from: Option<&Volume>, to: Option<&Volume>) -> bool {
    match (from, to) {
        (Some(from), Some(to)) => from.guid == to.guid && to.persists_acls,
        _ => false,
    }
}

/// パスが載っているボリュームの素性。
pub(crate) struct Volume {
    /// `\\?\Volume{GUID}\` 形式の名前。**ローカルボリュームでしか得られない**ので、これが
    /// 取れること自体が「ネットワーク上ではない」の判定を兼ねる（UNC もマップしたドライブも
    /// `GetVolumeNameForVolumeMountPointW` が失敗する）。同一性の比較にも使う——ドライブ文字と
    /// マウントポイントは同じボリュームに複数付きうるので、根の綴りでは比べられない。
    pub(crate) guid: Vec<u16>,
    /// アクセス権を保存するか（`FILE_PERSISTENT_ACLS`）。exFAT / FAT のローカルボリュームは
    /// 同一でも保存しないので、同一性とは別に見る。
    pub(crate) persists_acls: bool,
}

/// `path` が載っているボリュームの GUID 名（`\\?\Volume{GUID}\` 形式の UTF-16 列）を引く。
/// 引けなければ `None`（＝ネットワーク上・マップしたドライブなど GUID を持たないボリューム）。
///
/// **ローカルボリュームでしか得られない**ので、これが取れること自体が「ネットワーク上ではない」
/// の判定を兼ねる（UNC もマップしたドライブも `GetVolumeNameForVolumeMountPointW` が失敗する）。
/// 同一性の比較にも使う——ドライブ文字とマウントポイントは同じボリュームに複数付きうるので、
/// 根の綴りでは比べられない（#1475 の並列化キー解決もここを共有する）。
pub(crate) fn volume_guid_of(path: &Path) -> Option<Vec<u16>> {
    guid_of_root(&volume_root_of(path)?)
}

/// `path` が載っているボリュームの同一性の鍵（#2621）。ローカルボリュームは GUID 名、GUID を
/// 持たないボリューム（ネットワーク共有・マップしたドライブ）は根の綴りを小文字へ畳んだもの。
/// 根も引けなければ `None`。
///
/// 根の綴りで比べるのは GUID が無いときだけ——同じ共有をドライブ文字と UNC で指すと別物に
/// 見えるが、その誤りは「同じ場所なのに別ボリューム扱い」の側（遅くなるだけ）に倒れる。
pub(crate) fn volume_identity_of(path: &Path) -> Option<Vec<u16>> {
    let root = volume_root_of(path)?;
    if let Some(guid) = guid_of_root(&root) {
        return Some(guid);
    }
    let end = root.iter().position(|&c| c == 0).unwrap_or(root.len());
    Some(
        String::from_utf16_lossy(&root[..end])
            .to_lowercase()
            .encode_utf16()
            .collect(),
    )
}

/// `path` が載っているボリュームの根（NUL 終端）。
fn volume_root_of(path: &Path) -> Option<Vec<u16>> {
    let wide = win32_path::file_api_wide(path);
    // ボリュームのパスは `MAX_PATH + 1` を超えない（`GetVolumePathNameW` の documented な上限）。
    // 入力が `\\?\` 付きで長くても、返るのは `\\?\C:\` のような短い形。
    let mut root = vec![0u16; 261];
    // SAFETY: `wide` は NUL 終端。`root` は書き込み先の可変バッファ。
    unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut root) }.ok()?;
    Some(root)
}

/// ボリュームの根から GUID 名（NUL 終端なし）を引く。
fn guid_of_root(root: &[u16]) -> Option<Vec<u16>> {
    let mut guid = vec![0u16; 50];
    // SAFETY: `root` は `GetVolumePathNameW` が NUL 終端で書いたパス。GUID 名は
    //         `\\?\Volume{………}\` の 49 文字 + NUL に収まる（documented な形）。
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut guid) }.ok()?;
    if let Some(end) = guid.iter().position(|&c| c == 0) {
        guid.truncate(end);
    }
    Some(guid)
}

/// `path` が載っているボリュームを引く。引けなければ `None`（＝調整しない側へ倒す）。
pub(crate) fn volume_of(path: &Path) -> Option<Volume> {
    let root = volume_root_of(path)?;
    let guid = guid_of_root(&root)?;

    let mut flags = 0u32;
    // SAFETY: `root` は上と同じ NUL 終端のパス。他の出力は要らないので `None`。
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            None,
            None,
            None,
            Some(&mut flags),
            None,
        )
    }
    .is_ok();

    Some(Volume {
        guid,
        persists_acls: ok && (flags & FILE_PERSISTENT_ACLS) != 0,
    })
}
