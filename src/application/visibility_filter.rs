//! 列挙時の可視性フィルター（#835 隠し属性 + #1457 常時非表示パターン）。
//!
//! 列挙フィルタの適用口はリストペイン（[`StreamingSink::push_batch`]
//! (crate::application::navigator)）・ツリー展開ジョブ
//! （[`TreeExpansionJob::new_for_directory`](crate::application::job_manager::jobs::TreeExpansionJob::new_for_directory)）・
//! ツリー同期再読込（`refresh_tree_path`）の 3 か所で、判定はこの 1 関数（[`admits`](VisibilityFilter::admits)）に
//! 集める（#835 で片方だけ直して漏れた教訓）。

use crate::domain::FileItem;
use crate::domain::config::AppConfig;
use crate::domain::file_system::FileType;
use crate::domain::name_matcher::NameMatcher;
use crate::domain::virtual_path::VirtualPath;
use std::sync::Arc;

/// 列挙フィルタを**どのパスで**引くかを後に残した、解決の材料（#2265）。
///
/// フォルダー別の「隠しファイルを表示」は確定パスの canonical URL で引く（`folder_views` の
/// 照合は大小の違いこそ畳む（#2302）が、8.3 短縮名などの別表記は畳まない）。ところが
/// Push / Settle の確定パスは、ワーカー側の `list_for_request` が列挙の直前に実表記へ直すまで
/// 分からない。UI スレッドで補正する
/// （`canonicalize_path`）と SMB で数十秒止まりうるので、UI スレッドでは材料だけを集め、
/// 引き当ては列挙するパスが決まった側で [`resolve`](Self::resolve) する。
///
/// UI スレッドで入力どおりの表記のまま引いていた頃は、`C:\TMP\NFCS60` と打つと表記は
/// `C:\tmp\NfCs60` に直って確定するのに、その 1 回の一覧だけフォルダー別の設定が外れていた。
#[derive(Clone, Default)]
pub struct VisibilitySource {
    /// フォルダー個別 → グローバル既定の順で `show_hidden` を引く設定。`None` は設定が
    /// 配線されていない（テスト等）＝ `false`。
    pub config: Option<Arc<AppConfig>>,
    /// タブの一時的な上書き（検索結果の隠しファイル表示トグル）。キーの canonical URL が
    /// 引くパスと一致するときだけ、`show_hidden` だけに効く。
    pub show_hidden_override: Option<(String, bool)>,
    /// 常時非表示パターン（#1457）。フォルダー別ではないのでそのまま運ぶ。
    pub hide: Option<Arc<NameMatcher>>,
}

impl VisibilitySource {
    /// `path` を一覧するときのフィルタを確定する。列挙フィルタの解決はここ 1 本。
    pub fn resolve(&self, path: &VirtualPath) -> VisibilityFilter {
        let url = path.to_canonical_url();
        let show_hidden = match &self.show_hidden_override {
            Some((key, value)) if *key == url => *value,
            _ => self
                .config
                .as_ref()
                .and_then(|c| c.resolved_show_hidden(&url))
                .unwrap_or(false),
        };
        VisibilityFilter {
            show_hidden,
            hide: self.hide.clone(),
        }
    }
}

/// 列挙フィルタ一式。
#[derive(Clone, Default)]
pub struct VisibilityFilter {
    /// 隠し属性（`FILE_ATTRIBUTE_HIDDEN`）の項目を表示するか（#835）。
    pub show_hidden: bool,
    /// 常時非表示パターン（#1457）。`None` は「パターン無し／一時解除中」。
    pub hide: Option<Arc<NameMatcher>>,
}

impl VisibilityFilter {
    /// `item` を一覧に含めるか。
    pub fn admits(&self, item: &FileItem) -> bool {
        if item.file_type == FileType::ParentDir {
            // `..` は移動導線なので消さない。
            return true;
        }
        if !self.show_hidden && item.is_hidden() {
            return false;
        }
        if let Some(m) = &self.hide {
            let lower = item.name.to_lowercase();
            if m.matches(&item.name, &lower) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const HIDDEN: u32 = 0x2;

    fn mk(name: &str, file_type: FileType, attrs: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            file_type,
            0,
            None,
            attrs,
        )
    }

    /// タブの一時上書きは URL が一致するときだけ設定より優先され、一致しなければ設定
    /// （無ければ `false`）へ落ちる。落ちる条件: URL を見ずに上書きを当てる／上書きが設定に負ける。
    #[test]
    fn source_override_applies_only_to_matching_url() {
        let dir = VirtualPath::from_physical(PathBuf::from(r"C:\dir"));
        let url = dir.to_canonical_url();
        let mut config = AppConfig::default();
        config.set_folder_show_hidden(url.clone(), true);

        let none = VisibilitySource::default();
        assert!(!none.resolve(&dir).show_hidden, "設定なしは false");

        let saved = VisibilitySource {
            config: Some(Arc::new(config)),
            ..Default::default()
        };
        assert!(saved.resolve(&dir).show_hidden, "フォルダー別の設定を引く");

        let overridden = VisibilitySource {
            show_hidden_override: Some((url, false)),
            ..saved.clone()
        };
        assert!(
            !overridden.resolve(&dir).show_hidden,
            "URL 一致の上書きは設定より優先する"
        );

        let stale = VisibilitySource {
            show_hidden_override: Some(("search://other?q=x".to_string(), false)),
            ..saved
        };
        assert!(
            stale.resolve(&dir).show_hidden,
            "URL の違う上書きは無視する"
        );
    }

    #[test]
    fn parent_dir_is_always_admitted() {
        let filter = VisibilityFilter {
            show_hidden: false,
            hide: NameMatcher::parse_masks("*").map(Arc::new),
        };
        assert!(filter.admits(&mk("..", FileType::ParentDir, 0)));
    }

    #[test]
    fn hidden_attribute_and_patterns_are_independent() {
        let hide = NameMatcher::parse_masks("thumbs.db").map(Arc::new);

        // show_hidden = true でも hide パターン一致は落ちる。
        let filter = VisibilityFilter {
            show_hidden: true,
            hide: hide.clone(),
        };
        assert!(
            !filter.admits(&mk("Thumbs.db", FileType::File, 0)),
            "大小文字を無視して一致するはず"
        );
        assert!(filter.admits(&mk("secret.txt", FileType::File, HIDDEN)));

        // hide = None かつ show_hidden = false なら隠し属性だけ落ちる。
        let filter = VisibilityFilter {
            show_hidden: false,
            hide: None,
        };
        assert!(!filter.admits(&mk("secret.txt", FileType::File, HIDDEN)));
        assert!(filter.admits(&mk("visible.txt", FileType::File, 0)));
    }
}
