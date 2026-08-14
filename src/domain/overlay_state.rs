//! アイテム 1 件に重ねる「状態」の意味（#479）。
//!
//! Dolphin の `KVersionControlPlugin::ItemVersion` に相当する。値の取得は
//! [`OverlayProvider`](crate::application::overlay_provider::OverlayProvider) の実装が担い、
//! 色や描画位置は presentation 層が決める。ここは**意味だけ**を持つ
//! （[`SyncStatus`](crate::domain::sync_status::SyncStatus) と同じ役割分担）。
//!
//! # バリアントを足すとき
//!
//! 状態を 1 つ足すには、ここへバリアントを 1 つ、[`label_key`](OverlayState::label_key) に 1 行、
//! presentation 側の色表（`overlay_badges.rs` の `DEFAULT_COLORS`）に 1 行、i18n カタログの
//! en/ja 両方に 1 メッセージを足す。色表はライト/ダークの 2 面を 1 行に並べてあるので、
//! 片面だけ足す事故は起きない（テストがコントラスト比と網羅を検査する）。
//!
//! **産出者のいないバリアントは置かない。** 現在の値はすべて Git 作業ツリーの状態
//! （[`GitStatusProvider`](crate::infrastructure::overlay::git_status::GitStatusProvider)）が
//! 産出する。クラウドの可用性（`CloudOnly` 等）やファイルロックを足すのは、それを産出する
//! プロバイダーを入れるときで、意味の枠だけ先に置いても表示口の検証ができない。
//!
//! なお Windows 11 の OneDrive 同期状態は**シェルのアイコンオーバーレイとして提供されない**
//! ことが #898 の実測で確定しており、「状態」列（#1105）として出している。同じ値を本経路へ
//! 載せることは可能だが、シェルのプロパティストアを二重に叩くことになる。

/// アイテムに重ねる状態バッジの意味（#479）。
///
/// 「状態が無い」ことはこの enum では表さず、
/// [`OverlaySession::state`](crate::application::overlay_provider::OverlaySession::state) が
/// `None` を返して表す。VCS 管理下で変更が無い項目（Dolphin の `NormalVersion`）も
/// バッジを出さないので `None` になる。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum OverlayState {
    /// 追跡済みで内容が変更されている。
    Modified,
    /// 新規に追跡対象へ加えられた（Git の index に追加済み）。
    Added,
    /// 追跡対象から削除された（作業ツリーに実体が無い場合も含む）。
    Removed,
    /// マージ等が未解決で衝突している。
    Conflict,
    /// 追跡されていない（無視指定でもない）。
    Untracked,
}

impl OverlayState {
    /// 全バリアント。色表の網羅検査・ラベル検査が走査元にする。
    pub const ALL: &'static [OverlayState] = &[
        OverlayState::Modified,
        OverlayState::Added,
        OverlayState::Removed,
        OverlayState::Conflict,
        OverlayState::Untracked,
    ];

    /// 表示ラベル（ツールチップ・支援技術向け）の i18n メッセージ ID。
    ///
    /// 列レジストリの `label_key`（#887）や [`SyncStatus::label_key`] と同じく、`fl!` ではなく
    /// [`tr`](crate::infrastructure::i18n::tr) で動的解決する前提の ID を返す。動的キーは
    /// コンパイル時に検査されないため、カタログ側の定義漏れはテストで押さえる。
    ///
    /// [`SyncStatus::label_key`]: crate::domain::sync_status::SyncStatus::label_key
    pub fn label_key(self) -> &'static str {
        match self {
            OverlayState::Modified => "overlay-state-modified",
            OverlayState::Added => "overlay-state-added",
            OverlayState::Removed => "overlay-state-removed",
            OverlayState::Conflict => "overlay-state-conflict",
            OverlayState::Untracked => "overlay-state-untracked",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// `ALL` は全バリアントを列挙している。バリアントを足して `ALL` を忘れると、色表の網羅検査も
    /// ラベル検査も**その状態を見ないまま緑になる**（走査元が `ALL` のため）。
    ///
    /// 網羅は `match` の非網羅エラーで担保する: 新しいバリアントを足すとここがコンパイルエラーに
    /// なり、`ALL` への追加を忘れたまま通ることはない。
    #[test]
    fn all_lists_every_variant() {
        for state in OverlayState::ALL {
            // 足したバリアントをこの match に加えるとき、`ALL` にも入っているかを下の
            // 件数比較が確かめる。
            match state {
                OverlayState::Modified
                | OverlayState::Added
                | OverlayState::Removed
                | OverlayState::Conflict
                | OverlayState::Untracked => {}
            }
        }
        let unique: HashSet<_> = OverlayState::ALL.iter().collect();
        assert_eq!(unique.len(), OverlayState::ALL.len(), "ALL に重複がある");
        assert_eq!(OverlayState::ALL.len(), 5);
    }

    /// ラベルキーは状態ごとに固有。同じキーを 2 つの状態へ割り当てると、片方が別の状態の
    /// 説明を読み上げる形で静かに壊れる。
    #[test]
    fn label_keys_are_distinct() {
        let keys: HashSet<_> = OverlayState::ALL.iter().map(|s| s.label_key()).collect();
        assert_eq!(keys.len(), OverlayState::ALL.len());
    }

    /// ラベルは動的キー解決（`fl!` ではなく `tr`）なので、**ftl の定義漏れはビルドを通る**。
    /// 未定義のキーは実行時に `No localization for id: ...` という文字列がそのままチップへ出る。
    /// カタログ本文を直接見て、両言語に定義があることを確かめる（#1105 と同じ型）。
    #[test]
    fn label_keys_exist_in_both_catalogs() {
        const EN: &str = include_str!("../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../assets/i18n/ja/nextfiler.ftl");
        let mut keys: Vec<&str> = OverlayState::ALL.iter().map(|s| s.label_key()).collect();
        // チップの見出し（`overlay-tip-label`）も同じ経路で引かれる。
        keys.push("overlay-tip-label");
        for (lang, catalog) in [("en", EN), ("ja", JA)] {
            for key in &keys {
                assert!(
                    catalog
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                    "{lang} の ftl に `{key}` が無い"
                );
            }
        }
    }
}
