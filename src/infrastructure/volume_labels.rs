//! ローカルドライブのボリュームラベル列挙（#1461 の `/$ラベル`）。
//!
//! `GetLogicalDrives` のドライブ文字ごとに種別を見て、ローカルのものだけ
//! `GetVolumeInformationW` でラベルを引く。呼び出しは `/$` を確定したときの UI スレッドで、
//! 打鍵ごとには呼ばない。
//!
//! - **ネットワークドライブは外す。** ラベルの取得が共有先へ触り、到達不能な NAS では
//!   UI スレッドを数十秒止める（開発機の `L:` で最悪 47 秒）。種別の判定（`GetDriveTypeW`）は
//!   I/O を伴わないので先に見る。
//! - **subst のドライブは外す。** 実体のボリュームのラベルをそのまま返すため、`C:` と同じ
//!   ラベルの文字が増え、`/$` がいつも「複数あります」になる。
//! - メディアの無いリムーバブル・CD は `SEM_FAILCRITICALERRORS` の下で即失敗させ、
//!   「ディスクを挿入してください」を出さずに列から落とす。

use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::core::HSTRING;

/// `GetDriveTypeW` の値（`winbase.h` の公開 ABI。`DRIVE_REMOTE` を
/// [`network_path`](super::network_path) が直書きしているのと同じ理由で、feature を足さずに置く）。
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// 列挙したローカルボリューム 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVolume {
    /// ルート（`"E:\\"` 形式）。
    pub root: String,
    /// ボリュームラベル（無ければ空）。
    pub label: String,
}

/// ローカルドライブのボリュームラベルを、ドライブ文字の昇順で返す。
pub fn local_volumes() -> Vec<LocalVolume> {
    // SAFETY: 引数を取らず、ビットマスクを返すだけ。
    let mask = unsafe { GetLogicalDrives() };
    super::drives_root_filesystem::with_fail_critical_errors(|| {
        select_volumes(
            mask,
            |root| {
                let root = HSTRING::from(root);
                // SAFETY: `root` は null 終端 UTF-16。失敗時も種別値を返すだけ。
                unsafe { GetDriveTypeW(&root) }
            },
            |letter| super::dos_device::subst_target(letter).is_some(),
            volume_label,
        )
    })
}

/// `root` のボリュームラベル。取得できなければ `None`（メディア無しなど）。
fn volume_label(root: &str) -> Option<String> {
    let root = HSTRING::from(root);
    let mut name = [0u16; 261];
    // SAFETY: `root` は null 終端 UTF-16、`name` は MAX_PATH+1 の書き込み先。他の出力は要らない。
    unsafe { GetVolumeInformationW(&root, Some(&mut name), None, None, None, None) }.ok()?;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..len]))
}

/// 列挙の規則。OS への問い合わせを引数で受け、規則だけをテストできるようにしてある
/// （CI にはネットワークドライブも subst も無く、実 API のテストでは除外の枝を通せない）。
///
/// 種別と subst の判定を**ラベルの取得より先に**行う——ラベルの取得そのものが外したい
/// ドライブへ触るため。
fn select_volumes(
    mask: u32,
    drive_type: impl Fn(&str) -> u32,
    is_subst: impl Fn(char) -> bool,
    label: impl Fn(&str) -> Option<String>,
) -> Vec<LocalVolume> {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = char::from(b'A' + i);
            let root = format!("{letter}:\\");
            if !matches!(
                drive_type(&root),
                DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
            ) || is_subst(letter)
            {
                return None;
            }
            let label = label(&root)?;
            Some(LocalVolume { root, label })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn bit(letter: char) -> u32 {
        1 << (letter as u8 - b'A')
    }

    #[test]
    fn network_and_subst_drives_are_skipped_before_reading_labels() {
        let asked = RefCell::new(Vec::new());
        let mask = bit('C') | bit('E') | bit('L') | bit('S') | bit('D');
        let got = select_volumes(
            mask,
            |root| match &root[..1] {
                "L" => 4, // DRIVE_REMOTE
                "E" => DRIVE_REMOVABLE,
                "D" => DRIVE_CDROM,
                _ => DRIVE_FIXED,
            },
            |letter| letter == 'S',
            |root| {
                asked.borrow_mut().push(root.to_string());
                // D: はメディア無し。
                (root != "D:\\").then(|| format!("vol-{}", &root[..1]))
            },
        );
        assert_eq!(
            got,
            vec![
                LocalVolume {
                    root: "C:\\".into(),
                    label: "vol-C".into()
                },
                LocalVolume {
                    root: "E:\\".into(),
                    label: "vol-E".into()
                },
            ]
        );
        // ネットワークと subst はラベルを引きにいかない。
        assert_eq!(*asked.borrow(), vec!["C:\\", "D:\\", "E:\\"]);
    }

    /// 実 API を通す。CI にも必ずある `C:` が列に入り、ネットワークドライブは入らない。
    #[test]
    fn real_enumeration_contains_system_drive_and_no_network_drive() {
        let volumes = local_volumes();
        assert!(
            volumes.iter().any(|v| v.root.eq_ignore_ascii_case("C:\\")),
            "{volumes:?}"
        );
        for v in &volumes {
            let root = HSTRING::from(v.root.as_str());
            // SAFETY: null 終端 UTF-16。
            assert_ne!(unsafe { GetDriveTypeW(&root) }, 4, "{v:?}");
        }
    }
}
