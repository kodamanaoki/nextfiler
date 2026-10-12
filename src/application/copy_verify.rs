//! コピー後の検証（#1387）の対象の型。
//!
//! ジョブが転送で**実際に書いた**ファイルの `(出所, 着地)` を集め、転送の後で読み直して
//! ハッシュを比べるための材料。ここは型だけを置く（読み直しと報告は呼び出し側）。

use std::path::PathBuf;
use std::sync::Arc;

use crate::domain::file_system::FileSystem;

/// 検証する 1 ファイルの対（#1387）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyPair {
    /// 出所の境界パス（出所 FS 上）。
    pub src: PathBuf,
    /// 実際の着地（宛先 FS 上。ID ベース FS では実 ID）。
    pub dest: PathBuf,
    /// 一覧に出す表示名。列挙が返した名前で、フラット ID の FS では `file_name()` が id になるため
    /// パスからは導かない。
    pub name: String,
    /// 再試行の材料。[`UnfinishedItem::top_src`] と同じ意味。
    ///
    /// [`UnfinishedItem::top_src`]: crate::domain::file_system::UnfinishedItem::top_src
    pub top_src: PathBuf,
    /// 宛先の下に切ったサブフォルダーのセグメント列。[`UnfinishedItem::rel_dir`] と同じ意味。
    ///
    /// [`UnfinishedItem::rel_dir`]: crate::domain::file_system::UnfinishedItem::rel_dir
    pub rel_dir: Vec<String>,
}

impl VerifyPair {
    /// 実パス系の FS の対から組む。導き方は [`UnfinishedItem::from_path`] と同じ
    /// （名前は出所の末尾・`top_src` は出所そのもの・`rel_dir` は空）。
    ///
    /// [`UnfinishedItem::from_path`]: crate::domain::file_system::UnfinishedItem::from_path
    pub fn from_paths(src: PathBuf, dest: PathBuf) -> Self {
        let name = src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            top_src: src.clone(),
            src,
            dest,
            name,
            rel_dir: Vec::new(),
        }
    }
}

/// 転送 1 グループ（同じ出所 FS の項目の塊）ぶんの、検証対象の収集結果。
pub enum VerifyTargets {
    /// ファイル単位の着地を名指せた転送。`pairs` は配下を含み、**フォルダーも含みうる**
    /// （ネイティブ転送の捕捉はフォルダーも返す。ファイルへの絞り込みは検証側の仕事）。
    Pairs {
        src_fs: Arc<dyn FileSystem>,
        pairs: Vec<VerifyPair>,
    },
    /// サーバー内コピーなど、ファイル単位の着地を名指せない転送。検証できなかったことを
    /// 報せるため、投入時のトップレベル項目だけを持つ。
    NotVerifiable {
        src_fs: Arc<dyn FileSystem>,
        srcs: Vec<PathBuf>,
        names: Vec<String>,
    },
}
