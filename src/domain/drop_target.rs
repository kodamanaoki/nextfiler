//! ドロップ可否判定。
//!
//! ドラッグ&ドロップ（#585）と、メニュー経由のコピー/移動の双方で再利用できる、
//! 「宛先へ転送を投入してよいか」の純粋な判定ロジックを提供する。Win32 非依存で
//! 単体テスト可能。実際のジョブ投入や UI 反映は呼び出し側が行う。

use super::file_system::{FileSystem, TransferSource, is_same_store, physical_path_contains};
use super::fs_boundary_path::join_child;
use std::path::{Path, PathBuf};

/// 宛先へコピー/移動を投入してよいかの判定結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropEligibility {
    /// 投入してよい。
    Eligible,
    /// 同一 FS かつ全 source の親が宛先と一致するため、実質何も起きない（no-op）。
    Redundant,
    /// 宛先 FS が書き込み不可（アーカイブ等の読み取り専用）。
    DestReadOnly,
    /// move なのに出所 FS が書き込み不可（アーカイブ等）で、出所の削除ができない。
    SrcReadOnly,
    /// move で、自分自身または自分の子孫フォルダーを宛先にしている。
    IntoSelfOrChild,
}

/// 全 source が宛先と同一 FS なら `true`（#1644）。
///
/// 合成一覧（`pinned://`）の選択は FS 混在でありうるので、代表 1 つでは答えられない。
/// 「同一ボリュームなら move」の既定（`default_is_move`）や冗長判定の前提になる値で、
/// **1 つでも別 FS が混ざれば偽**——混在をまとめて「同一 FS」と見なすと、別 FS の項目に
/// 対してパスの包含関係だけで自己/子孫判定をしてしまう。
///
/// 空の選択は真（判定の対象が無いので「混ざっていない」）。呼び出し側は空を先に弾く。
///
/// **同じ物理書庫の別インスタンスも同一**（#1477）。書庫 FS はペインごとに別インスタンスなので、
/// インスタンス比較だけだと両ペインで同じ書庫を開いたときの自己転送ガードが効かない
/// （[`is_same_store`]）。
pub fn all_same_filesystem(sources: &[TransferSource], dest_fs: &dyn FileSystem) -> bool {
    sources
        .iter()
        .all(|s| is_same_store(s.fs.as_ref(), dest_fs))
}

/// 全 source が宛先と同一 FS で、かつ全 source の親ディレクトリが**実効宛先**と一致するなら
/// `true`（投入しても無意味）。
///
/// `submit_transfer` 前段の早期終了ガードと完全に同値。
///
/// **見るのは `target_dir` ではなく実効宛先**（[`effective_dest`], #1645）。階層再現では項目が
/// `target_dir/rel_dir` へ入るので、`target_dir` と比べると 2 方向に間違える——
///
/// - `rel_dir` を無視すると、`dest/rel/名前` という**別の場所へ運ぶ**操作を no-op と判定して
///   黙って捨てる（早期 return はメッセージを出さない）。
/// - 逆に「`rel_dir` があれば常に非 no-op」とすると、**検索起点そのものを宛先に選んだとき**の
///   自己転送が素通りする。`C:\src` の検索結果 `C:\src\a\x.txt`（`rel_dir = ["a"]`）を `C:\src`
///   へ階層再現すると実効宛先は `C:\src\a` ＝ 元の親で、通常転送ではこのガードが防いでいる
///   自己転送（複製・上書き確認・失敗）が階層再現でだけ再発する。
///
/// `rel_dir` が空なら実効宛先は `target_dir` そのものなので、従来の判定と同値のまま。
///
/// **名前を畳む項目（集中複写 / 集中移動, #1479）も no-op ではない。** 実効宛先は `target_dir`
/// のままだが、置く名前が違う——検索結果 `C:\src\a\x.txt` を `C:\src\a` へ集中複写すると
/// `C:\src\a\src_a_x.txt` ができる（移動なら同じ場所での改名になる）。`rel_dir` だけを見る判定は
/// これを no-op と読んで**黙って捨てる**（早期 return はメッセージを出さない）。上の 1 つめの
/// 誤りと同じ形が、サブフォルダーではなく名前の側で起きる。
///
/// 実効宛先は**パスの合成**なので、ID ベース FS（`gdrive://{id}`）では意味を持たない
/// ——が、それは `s.path.parent()` を見る従来の判定でも同じで、[`all_same_filesystem`] を
/// 先に要求していることと合わせて、危険側（no-op と誤判定して捨てる）へは倒れない。
///
/// **配下を降りる項目（#1984）は決して冗長でない。** マークしたフォルダーの親をそのまま
/// 宛先にする集中複写 / 集中移動は、配下のファイルを 1 段上へ引き上げる意味のある操作なのに、
/// 「出所の親 == 宛先」だけで見ると冗長に見えて黙って何も起きない。フォルダー自身は動かない
/// ので `renames_on_arrival` でも捕まらない。**引き上げ（#1439）も同じ**——出所の親が宛先
/// そのものだが、直下の子を親へ運ぶ意味のある操作。
pub fn is_redundant_transfer(
    sources: &[TransferSource],
    target_dir: &Path,
    dest_fs: &dyn FileSystem,
) -> bool {
    all_same_filesystem(sources, dest_fs)
        && sources.iter().all(|s| {
            s.descend.is_none()
                && !renames_on_arrival(s)
                && s.path.parent() == Some(effective_dest(target_dir, &s.rel_dir).as_path())
        })
}

/// 宛先で別の名前を名乗る項目か（#1479）。
///
/// 比べる相手は `path.file_name()` ではなく [`TransferSource::name`]——フラット id の FS
/// （`gdrive://{id}`）ではパスの末尾が id で、名前と一致しない。`dest_name` を組んだのも同じ
/// `name` からなので、こちらが唯一正しい相手になる。
fn renames_on_arrival(source: &TransferSource) -> bool {
    source
        .dest_name
        .as_deref()
        .is_some_and(|dest_name| dest_name != source.name)
}

/// 項目が実際に入る場所 ＝ 宛先ディレクトリに相対階層を継ぎ足したもの（#1645）。
///
/// 継ぎ方はジョブ側の `ensure_dest_subdir` と同じ [`join_child`]。空の `rel_dir` では
/// `target_dir` をそのまま返す。
fn effective_dest(target_dir: &Path, rel_dir: &[String]) -> PathBuf {
    rel_dir
        .iter()
        .fold(target_dir.to_path_buf(), |dir, segment| {
            join_child(&dir, segment)
        })
}

/// ドロップ可否を判定する。`sources` は転送対象（項目ごとに出所 FS を持つ）、`target_dir` は
/// 宛先ディレクトリ。
///
/// 判定順は「読み取り専用宛先 → 読み取り専用出所での move → 冗長（no-op）→ 自己/子孫への move → 投入可」。
///
/// 出所が複数 FS にまたがる場合（合成一覧, #1644）の規則:
///
/// - `SrcReadOnly` は **1 つでも**書き込み不可があれば返す。move は出所の削除を伴うので、
///   消せない項目が 1 件でも混ざっていれば選択全体として成立しない。
/// - 自己/子孫（`IntoSelfOrChild`）は**宛先と同一 FS の項目についてだけ**見る。別 FS の
///   パスと宛先パスの包含関係には意味が無く（`gdrive://abc` と `C:\work`）、見ると偶然の
///   前方一致で無関係な転送を弾く。
pub fn evaluate_drop(
    is_move: bool,
    sources: &[TransferSource],
    target_dir: &Path,
    dest_fs: &dyn FileSystem,
) -> DropEligibility {
    // 宛先が書き込み不可（アーカイブ等）なら投入できない。
    if dest_fs.as_writable().is_none() {
        return DropEligibility::DestReadOnly;
    }

    // move は copy 後に出所を削除する。出所 FS が書き込み不可（アーカイブ等）だと削除できず
    // 入出力エラーになるため、move は禁止する（copy は許可）。
    if is_move && sources.iter().any(|s| s.fs.as_writable().is_none()) {
        return DropEligibility::SrcReadOnly;
    }

    if is_redundant_transfer(sources, target_dir, dest_fs) {
        return DropEligibility::Redundant;
    }

    // move で書庫ファイル自身（またはそれを含むフォルダー）をその書庫の中へ入れると、書庫を
    // エントリとして書き込んだ後に出所（＝物理書庫）を消して、書庫ごと失う（#1477）。出所と
    // 宛先は FS が別（ローカルと書庫）なので下の同一 FS 前提の判定には掛からない。copy は
    // 書庫の中に古い写しが入るだけでデータは失われないので許す。
    if is_move
        && let Some(archive) = dest_fs.backing_file()
        && sources
            .iter()
            .any(|s| physical_path_contains(&s.path, archive))
    {
        return DropEligibility::IntoSelfOrChild;
    }

    // move では自分自身/子孫フォルダーを宛先にできない。パスの包含関係でしか判定できないため
    // 宛先と同一 FS の項目についてのみ評価する（`starts_with` は宛先＝source 自身のケースも含む）。
    //
    // **配下の絞り込み付き項目（包含マスク #2229 / 除外パターン #1406）は copy でも同じ
    // 制約を掛ける**（[`masked_into_self`] で判定を共有する）。絞り込みなしの copy は
    // 「フォルダーそのもの」を運ぶので、シェル/FS 側が「宛先が出所のサブフォルダー」を
    // 拒否する（子孫を無限に作る）。絞り込み付きはフォルダーを作らずファイルへ分解して
    // 運ぶため、その保護が働かず `A\A\…` を黙って作ってしまう——自分自身への絞り込み付き
    // 転送だけを特別扱いで許すと壊れた形になるので、`subtree` が付いた項目は `is_move` と
    // 同じ扱いに揃える。
    if sources.iter().any(|s| {
        is_same_store(s.fs.as_ref(), dest_fs)
            && target_dir.starts_with(&s.path)
            && (is_move || s.subtree.is_some())
    }) {
        return DropEligibility::IntoSelfOrChild;
    }

    DropEligibility::Eligible
}

/// 配下の絞り込み付き（包含マスク #2229 / 除外パターン #1406）項目のうち、宛先が自分自身
/// または自分の子孫フォルダーに当たるものがあるか。転送の投入前（確認より前）に断るための
/// 判定——[`evaluate_drop`] の自己/子孫判定と同じ規則を共有する。
pub fn masked_into_self(
    sources: &[TransferSource],
    target_dir: &Path,
    dest_fs: &dyn FileSystem,
) -> bool {
    sources.iter().any(|s| {
        s.subtree.is_some()
            && is_same_store(s.fs.as_ref(), dest_fs)
            && target_dir.starts_with(&s.path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{RelativeLocation, is_same_filesystem};
    use crate::tests::mocks::{MockBackedFs, MockDelegatingFs, MockFileSystem, MockReadOnlyFs};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    fn read_only_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])))
    }

    /// 一覧が載せた所在（ローカル検索の区切りは `\`）。
    fn rel(joined: &str) -> RelativeLocation {
        RelativeLocation::from_joined(joined, '\\').expect("空でない所在")
    }

    /// 全項目が同一 FS の source 列。
    fn srcs(paths: &[&str], fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
        TransferSource::all_from(paths.iter().map(PathBuf::from).collect(), Vec::new(), fs)
    }

    /// `(パス, その項目の FS)` を並べた混在 source 列（合成一覧, #1644）。
    fn mixed(items: &[(&str, &Arc<dyn FileSystem>)]) -> Vec<TransferSource> {
        items
            .iter()
            .map(|(path, fs)| TransferSource {
                dest_name: None,
                path: PathBuf::from(path),
                name: String::new(),
                fs: (*fs).clone(),
                rel_dir: Vec::new(),
                descend: None,
                subtree: None,
            })
            .collect()
    }

    fn backed_fs(archive: &str) -> Arc<dyn FileSystem> {
        Arc::new(MockBackedFs::new(archive))
    }

    /// 同じ物理書庫の別インスタンスは、自己転送・冗長転送の判定では同じ保存先（#1477）。
    /// 書庫が違えば別（従来どおり投入してよい）。
    #[test]
    fn two_instances_of_the_same_archive_are_the_same_store_for_redundancy() {
        let left = backed_fs("C:\\work\\a.zip");
        let right = backed_fs("c:/WORK/A.ZIP");
        let other = backed_fs("C:\\work\\b.zip");
        let sources = srcs(&["a.txt"], &left);

        assert!(!is_same_filesystem(left.as_ref(), right.as_ref()));
        assert!(is_redundant_transfer(
            &sources,
            Path::new(""),
            right.as_ref()
        ));
        assert_eq!(
            evaluate_drop(true, &sources, Path::new(""), right.as_ref()),
            DropEligibility::Redundant
        );
        assert!(!is_redundant_transfer(
            &sources,
            Path::new(""),
            other.as_ref()
        ));
        assert_eq!(
            evaluate_drop(true, &sources, Path::new(""), other.as_ref()),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn moving_a_folder_into_its_own_child_across_archive_instances_is_refused() {
        let left = backed_fs("C:\\work\\a.zip");
        let right = backed_fs("C:\\work\\a.zip");
        let sources = srcs(&["dir"], &left);

        assert_eq!(
            evaluate_drop(true, &sources, Path::new("dir/sub"), right.as_ref()),
            DropEligibility::IntoSelfOrChild
        );
        let other = backed_fs("C:\\work\\b.zip");
        assert_eq!(
            evaluate_drop(true, &sources, Path::new("dir/sub"), other.as_ref()),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn moving_an_archive_or_its_ancestor_into_that_archive_is_refused() {
        let archive = backed_fs("C:\\work\\a.zip");
        let local = mock_fs();
        for src in ["C:\\work\\a.zip", "C:\\work", "c:\\WORK\\A.ZIP"] {
            assert_eq!(
                evaluate_drop(true, &srcs(&[src], &local), Path::new(""), archive.as_ref()),
                DropEligibility::IntoSelfOrChild,
                "{src}"
            );
            assert_eq!(
                evaluate_drop(
                    false,
                    &srcs(&[src], &local),
                    Path::new(""),
                    archive.as_ref()
                ),
                DropEligibility::Eligible,
                "copy は許す: {src}"
            );
        }
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\workspace"], &local),
                Path::new(""),
                archive.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn redundant_when_same_fs_and_parents_match() {
        let fs = mock_fs();
        assert!(is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt", "C:\\foo\\b.txt"], &fs),
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    #[test]
    fn not_redundant_when_parent_differs() {
        let fs = mock_fs();
        assert!(!is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt"], &fs),
            Path::new("C:\\bar"),
            fs.as_ref()
        ));
    }

    #[test]
    fn not_redundant_when_cross_fs() {
        let src = mock_fs();
        let dest = mock_fs();
        assert!(!is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt"], &src),
            Path::new("C:\\foo"),
            dest.as_ref()
        ));
    }

    /// 検索結果（`search://`）を出所とする自己転送は冗長（no-op）である（#1763）。
    ///
    /// 出所 FS はペインが持つ `SearchFileSystem` ＝ **基底 FS へ能力を委譲するラッパー**で、
    /// 実際に読み書きするのは基底そのもの。ラッパーの番地で同一性を答えていたため
    /// `all_same_filesystem` が最初の条件から落ち、**検索の起点をそのまま宛先に選んだ転送が
    /// 早期終了せず、自分自身への上書き確認ダイアログになっていた**。
    #[test]
    fn redundant_when_the_source_is_a_search_over_the_dest_fs() {
        let base = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));
        let sources = srcs(&["C:\\foo\\a.txt", "C:\\foo\\b.txt"], &search);

        assert!(
            all_same_filesystem(&sources, base.as_ref()),
            "検索の出所は基底 FS と同一 FS"
        );
        assert!(is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            base.as_ref()
        ));
    }

    /// 階層再現（#1645）で検索の起点そのものを宛先に選んだ場合も同じ（#1763）。
    ///
    /// 実効宛先は `宛先 + 所在` ＝ 元の親なので、運ぶ先は元の場所そのものになる。
    #[test]
    fn redundant_when_a_search_result_keeps_folders_back_onto_its_own_base() {
        let base = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));
        let sources: Vec<TransferSource> = srcs(&["C:\\src\\a\\x.txt"], &search)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("a"))))
            .collect();

        assert!(is_redundant_transfer(
            &sources,
            Path::new("C:\\src"),
            base.as_ref()
        ));
    }

    /// 剥がすのは委譲の層だけで、**基底が違えば別 FS のまま**（#1763）。
    ///
    /// ごみ箱基点の検索（#1586）がこれに当たる——項目パスは `C:\$Recycle.Bin\…` という
    /// ローカルの物理パスに見えるが、基底は `ShellFileSystem` である。ここが緩むと、
    /// パスの前方一致だけで無関係な転送を no-op と誤判定して黙って捨てることになる。
    #[test]
    fn not_redundant_when_the_search_base_is_a_different_fs() {
        let other_base = mock_fs();
        let dest = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(other_base));

        assert!(!is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt"], &search),
            Path::new("C:\\foo"),
            dest.as_ref()
        ));
    }

    /// 検索結果を出所とする move でも、自分自身/子孫を宛先にする組は弾く（#1763）。
    ///
    /// 判定は**宛先と同一 FS の項目についてだけ**見るので（別 FS のパスの包含関係には意味が
    /// 無い, #1644）、同一 FS と判定されない限りこの門番は素通りしていた。
    #[test]
    fn a_search_sourced_move_into_its_own_subtree_is_rejected() {
        let base = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));

        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\src\\a"], &search),
                Path::new("C:\\src\\a\\b"),
                base.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
        // copy は自分の子孫へでも成立する（従来どおり）。
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\src\\a"], &search),
                Path::new("C:\\src\\a\\b"),
                base.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    /// 冗長（no-op）は**全項目**が宛先と同一 FS のときだけ。1 件でも別 FS が混ざれば、
    /// パスの親が宛先と一致していても実際には転送が起きる（#1644）。
    #[test]
    fn not_redundant_when_only_some_sources_share_the_dest_fs() {
        let dest = mock_fs();
        let other = mock_fs();
        let sources = mixed(&[("C:\\foo\\a.txt", &dest), ("C:\\foo\\b.txt", &other)]);
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            dest.as_ref()
        ));
        assert!(!all_same_filesystem(&sources, dest.as_ref()));
    }

    /// 宛先の下にサブフォルダーを切る項目は、親が宛先と一致していても no-op ではない（#1645）。
    /// `dest/rel/名前` という別の場所へ運ぶ操作なので、ここで冗長と判定すると階層再現が
    /// **黙って何も起きない**（早期 return はメッセージを出さない）。
    #[test]
    fn not_redundant_when_the_item_gets_its_own_subfolder() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\foo\\a.txt"], &fs)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("src\\a"))))
            .collect();
        assert_eq!(sources[0].rel_dir, vec!["src", "a"]);
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// 名前を畳む項目は、親が宛先と一致していても no-op ではない（#1479）。
    ///
    /// 検索結果 `C:\foo\a.txt` を `C:\foo` へ集中複写すると `C:\foo\src_a_a.txt` ができる
    /// ——`rel_dir` だけを見る判定はこれを no-op と読んで**黙って捨てる**（早期 return は
    /// メッセージを出さない）。サブフォルダー側の同じ誤りと対になる。
    #[test]
    fn not_redundant_when_the_item_is_renamed_on_arrival() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> =
            TransferSource::all_from(vec![PathBuf::from("C:\\foo\\a.txt")], Vec::new(), &fs)
                .into_iter()
                .map(|s| s.with_flattened_name(Some(&rel("src\\a")), "a.txt", '_'))
                .collect();
        assert_eq!(sources[0].dest_name.as_deref(), Some("src_a_a.txt"));
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// 配下を降りる項目（#1984）は、親が宛先と一致し名前も畳んでいなくても no-op ではない。
    ///
    /// マークしたフォルダーの親をそのまま宛先にする集中複写 / 集中移動は、配下のファイルを
    /// 1 段上へ引き上げる意味のある操作——フォルダー自身は動かないので `dest_name` は付かず
    /// `renames_on_arrival` では捕まらない。`descend` を見落とすと、この組み合わせが
    /// また「出所の親 == 宛先」だけで冗長と判定されて黙って何も起きなくなる。
    #[test]
    fn a_descending_source_is_never_a_redundant_transfer() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\foo\\a"], &fs)
            .into_iter()
            .map(|s| {
                s.with_descend(Some(crate::domain::file_system::Descend::Flatten {
                    separator: '_',
                }))
            })
            .collect();
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// 引き上げ（#1439）も同じ——出所の親が宛先そのものだが、直下の子を親へ運ぶ意味のある
    /// 操作なので冗長と判定されてはいけない。
    #[test]
    fn a_lifting_source_is_never_a_redundant_transfer() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\foo\\a"], &fs)
            .into_iter()
            .map(|s| s.with_descend(Some(crate::domain::file_system::Descend::Lift)))
            .collect();
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// **検索起点そのものを宛先に選ぶと、階層再現は元の場所へ戻す no-op になる**（#1645 レビュー）。
    ///
    /// `C:\src` の検索結果 `C:\src\a\x.txt`（`rel_dir = ["a"]`）を `C:\src` へ階層再現すると、
    /// 実効宛先は `C:\src\a` ＝ 元の親。`target_dir` とだけ比べる実装はここを素通りさせ、
    /// 通常転送ではこのガードが防いでいる自己転送（複製・上書き確認・失敗）が階層再現でだけ再発する。
    #[test]
    fn redundant_when_the_subfolder_lands_back_on_the_original_parent() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\src\\a\\x.txt"], &fs)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("a"))))
            .collect();
        assert!(is_redundant_transfer(
            &sources,
            Path::new("C:\\src"),
            fs.as_ref()
        ));
    }

    /// 相対階層を持つ項目と持たない項目が混ざると、**全部が実効宛先と一致したときだけ** no-op。
    /// 1 件でも実際に動く項目があれば投入する。
    #[test]
    fn not_redundant_when_only_some_items_land_back_on_their_parent() {
        let fs = mock_fs();
        let mut sources: Vec<TransferSource> = srcs(&["C:\\src\\a\\x.txt"], &fs)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("a"))))
            .collect();
        // 起点直下の項目は宛先直下へ入るので、こちらは実際に動く（親は `C:\src\b`）。
        sources.extend(srcs(&["C:\\src\\b\\y.txt"], &fs));
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\src"),
            fs.as_ref()
        ));
    }

    #[test]
    fn dest_read_only_is_rejected() {
        let src = mock_fs();
        let dest = read_only_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\foo\\a.txt"], &src),
                Path::new("C:\\bar"),
                dest.as_ref()
            ),
            DropEligibility::DestReadOnly
        );
    }

    #[test]
    fn move_from_read_only_source_is_rejected() {
        // 出所がアーカイブ等の読み取り専用 FS のとき、move は禁止（出所を削除できないため）。
        let src = read_only_fs();
        let dest = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["archive/sub/a.txt"], &src),
                Path::new("C:\\bar"),
                dest.as_ref()
            ),
            DropEligibility::SrcReadOnly
        );
    }

    /// 混在では**1 件でも**読み取り専用があれば move 不可（#1644）。move は出所の削除を
    /// 伴うので、消せない項目が混ざった選択は全体として成立しない。代表 1 つ（先頭）を見る
    /// 実装だと、書き込み可の項目が先頭に来た瞬間に素通りする。
    #[test]
    fn move_is_rejected_when_any_source_is_read_only() {
        let writable = mock_fs();
        let read_only = read_only_fs();
        let dest = mock_fs();
        // 書き込み可を先頭に置く（代表 1 つを見る実装が素通りする並び）。
        let sources = mixed(&[
            ("C:\\foo\\a.txt", &writable),
            ("archive/sub/b.txt", &read_only),
        ]);
        assert_eq!(
            evaluate_drop(true, &sources, Path::new("C:\\bar"), dest.as_ref()),
            DropEligibility::SrcReadOnly
        );
        // copy は出所削除を伴わないので同じ選択でも可。
        assert_eq!(
            evaluate_drop(false, &sources, Path::new("C:\\bar"), dest.as_ref()),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn copy_from_read_only_source_is_eligible() {
        // copy は出所削除を伴わないため、読み取り専用 FS からでも許可する。
        let src = read_only_fs();
        let dest = mock_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["archive/sub/a.txt"], &src),
                Path::new("C:\\bar"),
                dest.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn redundant_drop_onto_current_parent() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\foo\\a.txt"], &fs),
                Path::new("C:\\foo"),
                fs.as_ref()
            ),
            DropEligibility::Redundant
        );
    }

    #[test]
    fn move_into_self_is_rejected() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\sub"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    #[test]
    fn move_into_child_is_rejected() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    /// 自己/子孫は**宛先と同一 FS の項目についてだけ**見る（#1644）。別 FS の項目とは
    /// パスの包含関係に意味が無く、見ると偶然の前方一致で正当な転送を弾く——ここでは
    /// 別 FS 側の項目が宛先の祖先の綴りを持つ（`C:\foo\sub`）が、実体は別の場所にある。
    #[test]
    fn self_or_child_ignores_sources_on_another_fs() {
        let dest_fs = mock_fs();
        let other_fs = mock_fs();
        let sources = mixed(&[("C:\\foo\\sub", &other_fs), ("C:\\bar\\x.txt", &dest_fs)]);
        assert_eq!(
            evaluate_drop(
                true,
                &sources,
                Path::new("C:\\foo\\sub\\deep"),
                dest_fs.as_ref()
            ),
            DropEligibility::Eligible
        );
        // 同じパスでも、その項目が宛先と同一 FS なら従来どおり弾く（対照）。
        let same_fs_sources = mixed(&[("C:\\foo\\sub", &dest_fs)]);
        assert_eq!(
            evaluate_drop(
                true,
                &same_fs_sources,
                Path::new("C:\\foo\\sub\\deep"),
                dest_fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    #[test]
    fn move_into_sibling_is_eligible() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\other"),
                fs.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn copy_into_self_is_eligible() {
        // self/child 制約は move 限定。copy はフォルダー内へのコピーを許容する。
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    /// マスク付き（保持フィルター、#2229）の copy は、`copy_into_self_is_eligible` と違って
    /// 自己/子孫への転送を拒否する——マスクなしの copy はシェル/FS 側が「宛先が出所の
    /// サブフォルダー」を拒むが、マスク付きはフォルダーを作らずファイルへ分解するので
    /// その保護が働かず `A\A\…` を作ってしまう。
    ///
    /// 落ちる条件: マスク付きでも copy を無条件に `Eligible` にする。
    #[test]
    fn masked_copy_into_self_is_rejected() {
        let fs = mock_fs();
        let mut sources = srcs(&["C:\\foo\\sub"], &fs);
        sources[0].subtree = Some(crate::domain::file_system::SubtreeFilter::Include(
            "*.jpg".to_string(),
        ));
        assert_eq!(
            evaluate_drop(
                false,
                &sources,
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    /// 除外パターン（#1406）付きの copy も、包含マスクと同じ理由で自己/子孫への転送を拒否する
    /// ——除外もフォルダーを作らずファイルへ分解して運ぶため。
    ///
    /// 落ちる条件: `SubtreeFilter::Exclude` を `s.subtree.is_some()` の判定から漏らし、
    /// 無条件に `Eligible` にする。
    #[test]
    fn excluded_into_self_is_refused() {
        let fs = mock_fs();
        let mut sources = srcs(&["C:\\foo\\sub"], &fs);
        sources[0].subtree = Some(crate::domain::file_system::SubtreeFilter::Exclude(
            crate::domain::exclude_patterns::ExcludePatterns::parse("*.tmp")
                .unwrap()
                .unwrap(),
        ));
        assert_eq!(
            evaluate_drop(
                false,
                &sources,
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
        assert!(masked_into_self(
            &sources,
            Path::new("C:\\foo\\sub\\deep"),
            fs.as_ref()
        ));
    }
}
