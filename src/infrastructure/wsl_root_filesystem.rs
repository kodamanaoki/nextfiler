//! 「WSL」セクション（`wsl://`）の中身を供給する読み取り専用の疑似 FS（#658）。
//!
//! ツリーの「WSL」セクション見出しを ListView で開いたとき、登録済みの WSL ディストリビューション
//! （`Ubuntu` 等）を項目として列挙する。実 FS を持たない合成ビューで、ツリーのセクション子構築
//! （`build_tree_roots`）と同一ソース（[`wsl_distributions`]）から列挙する。
//!
//! 各項目の `FileItem.path` は `\\wsl.localhost\<名前>` という **UNC 実パス**なので、配下の
//! ブラウズは既存のローカル FS（UNC 対応）へそのまま乗る。専用の FS 実装は要らず、疑似 FS が
//! 要るのは見出し直下の一覧だけ。
//!
//! ## 列挙をレジストリで行う理由
//!
//! `\\wsl.localhost\` をサーバーとして共有列挙しても何も返らない（WSL の 9P プロバイダーは
//! 共有列挙に応答しない。実機で確認済み）。`wsl.exe --list` はプロセス起動を伴い遅い。
//! よって `HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss` 配下の登録情報を直接読む。
//! レジストリ読み取りだけなので WSL 未導入環境でも一瞬で「0 件」が返り、起動を遅くしない。
//!
//! ## シェル API を使わない
//!
//! 表示名もアイコンも **実 UNC パスに触らずに** 決める。`SHGetFileInfo` 等を
//! `\\wsl.localhost\<名前>` へ投げると 9P マウントが起きてディストリビューションが起動する
//! （`docker-desktop` まで巻き込む）。表示名はレジストリの `DistributionName` をそのまま使う。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::WSL_UNC_PREFIX;
use crate::infrastructure::registry::{RegKey, enum_subkeys};
use std::path::PathBuf;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;

/// `wsl://` 疑似パス本体。
pub const WSL_ROOT_PATH: &str = "wsl://";

/// 登録済みディストリビューションが並ぶレジストリキー（ユーザーごと）。
const LXSS_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss";

/// `State` 値のうち「インストール済みで使える」もの。導入中・削除中はこれ以外の値を持ち、
/// 一覧に出しても開けないため除く。
const STATE_INSTALLED: u32 = 1;

/// 登録済み WSL ディストリビューション 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslDistribution {
    /// レジストリの `DistributionName`（`Ubuntu-24.04` 等）。そのまま表示名に使う。
    pub name: String,
    /// ファイルシステムの入口となる UNC パス（`\\wsl.localhost\Ubuntu-24.04`）。
    pub unc_path: PathBuf,
}

/// 登録済み WSL ディストリビューションを名前の昇順で返す。WSL 未導入なら空。
///
/// `Lxss` 直下のサブキーは GUID で、その並びに意味は無い。表示が実行ごとに揺れないよう
/// 名前で並べ替える（大小無視。`Ubuntu` と `Ubuntu-24.04` のような組が安定して並ぶ）。
///
/// Docker Desktop が作る `docker-desktop` 等も除外しない。`wsl --list` や Explorer の
/// 「Linux」ノードと同じく、登録されているものをそのまま見せる。
pub fn wsl_distributions() -> Vec<WslDistribution> {
    let mut out: Vec<WslDistribution> = enum_subkeys(HKEY_CURRENT_USER, LXSS_KEY)
        .into_iter()
        .filter_map(|guid| {
            let key = RegKey::open(HKEY_CURRENT_USER, &format!("{LXSS_KEY}\\{guid}"))?;
            // `State` が無い版もあり得るため、読めないときは「入っている」側へ倒す
            // （読めないだけで一覧から消すより、開けたら開ける方が害が小さい）。
            if key
                .read_dword("State")
                .is_some_and(|s| s != STATE_INSTALLED)
            {
                return None;
            }
            let name = key.read_string("DistributionName")?;
            // 名前に区切りが混じると UNC の階層が狂う（共有名は 1 セグメント）。
            if name.contains(['\\', '/']) {
                return None;
            }
            Some(WslDistribution {
                unc_path: PathBuf::from(format!("{WSL_UNC_PREFIX}{name}")),
                name,
            })
        })
        .collect();
    out.sort_by_key(|d| d.name.to_lowercase());
    out
}

/// 「WSL」セクション（`wsl://`）直下の項目を構築する（#658）。
///
/// 統合疑似 FS [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。空 Vec のときはセクション見出し自体を出さない（配線は
/// `build_tree_roots`）。
pub fn build_wsl_children() -> Vec<FileItem> {
    wsl_distributions()
        .into_iter()
        .map(|d| FileItem::new(d.name, d.unc_path, FileType::Directory, 0, None, 0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::{VirtualPath, is_wsl_distro_root};

    /// 実レジストリの列挙が不変条件を満たすこと。件数や特定のディストリビューション名は
    /// 環境依存（WSL 未導入なら 0 件）なので主張しない。
    #[test]
    fn enumerated_distributions_are_well_formed() {
        for d in wsl_distributions() {
            assert!(!d.name.is_empty(), "名前が空");
            assert!(
                !d.name.contains(['\\', '/']),
                "共有名は 1 セグメント: {:?}",
                d.name
            );
            assert_eq!(
                d.unc_path,
                PathBuf::from(format!("{WSL_UNC_PREFIX}{}", d.name)),
                "UNC は正規接頭辞 + 名前で組む"
            );
            // 組み立てた UNC は domain 側の「共有ルートちょうど」判定と噛み合う必要がある。
            // ここがずれると親が `wsl://` にならず、ツリー同期とパンくずが壊れる。
            assert!(
                is_wsl_distro_root(&d.unc_path),
                "共有ルートとして認識されない: {}",
                d.unc_path.display()
            );
            assert_eq!(
                VirtualPath::Physical(d.unc_path.clone()).parent(),
                Some(VirtualPath::Physical(PathBuf::from(WSL_ROOT_PATH))),
                "共有ルートの親は WSL セクション"
            );
        }
    }

    /// 名前昇順（大小無視）で安定して並ぶこと。レジストリの GUID 順に依存しない。
    #[test]
    fn distributions_are_sorted_by_name() {
        let names: Vec<String> = wsl_distributions().into_iter().map(|d| d.name).collect();
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(names, sorted);
    }

    /// 一覧と `build_wsl_children` が同じソースを見ていること（表示名は `DistributionName`）。
    #[test]
    fn children_mirror_the_distribution_list() {
        let dists = wsl_distributions();
        let children = build_wsl_children();
        assert_eq!(children.len(), dists.len());
        for (item, d) in children.iter().zip(dists.iter()) {
            assert_eq!(item.name, d.name);
            assert_eq!(item.path, d.unc_path);
            assert_eq!(item.file_type, FileType::Directory);
        }
    }
}
