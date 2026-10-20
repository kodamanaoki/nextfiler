use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::application::location_alias::is_valid_alias;
use crate::domain::config::RegisteredFolder;

/// [`RegisteredFolderManager::set_alias`] が受け付けなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub enum AliasRejection {
    /// エイリアスとして使えない綴り（[`is_valid_alias`] が偽）。
    Invalid,
    /// 別の行が大文字小文字を無視して同じエイリアスを持っている。
    Duplicate,
}

/// 前後の空白を落とし、空なら解除（`None`）にする。
fn normalized_alias(alias: Option<String>) -> Option<String> {
    alias
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
}

/// `index` 行へ `alias` を付けてよいか。綴りの規則と、大文字小文字を無視した他の行との重複。
fn check_alias(
    folders: &[RegisteredFolder],
    index: usize,
    alias: Option<&str>,
) -> Result<(), AliasRejection> {
    let Some(name) = alias else {
        return Ok(());
    };
    if !is_valid_alias(name) {
        return Err(AliasRejection::Invalid);
    }
    let wanted = name.to_lowercase();
    let taken = folders.iter().enumerate().any(|(i, f)| {
        i != index
            && f.alias
                .as_deref()
                .is_some_and(|a| a.to_lowercase() == wanted)
    });
    if taken {
        return Err(AliasRejection::Duplicate);
    }
    Ok(())
}

pub struct RegisteredFolderManager {
    folders: Mutex<Vec<RegisteredFolder>>,
    registered_cursor: Mutex<usize>,
    /// 一覧の世代（#1431）。中身が実際に変わった変更でだけ進む。常設バーはこれを控えておき、
    /// 食い違ったときだけ作り直す。ドロップの宛先も登録の index と一緒にこの値を運び、
    /// ドラッグ中に一覧が変わったら（index が別のフォルダーを指しうるので）拒否する。
    ///
    /// 進めるのは `folders` のロックを握ったまま——[`Self::snapshot`] が一覧と世代を同じロックの
    /// 下で読むので、「新しい一覧に古い世代」の組は作られない。
    generation: AtomicU64,
}

impl Default for RegisteredFolderManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisteredFolderManager {
    pub fn new() -> Self {
        Self {
            folders: Mutex::new(Vec::new()),
            registered_cursor: Mutex::new(0),
            generation: AtomicU64::new(0),
        }
    }

    /// 一覧の世代（#1431）。中身が変わるたびに進む。
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// 一覧と世代を同じロックの下で読む（#1431）。
    pub fn snapshot(&self) -> (u64, Vec<RegisteredFolder>) {
        let folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        (self.generation.load(Ordering::Acquire), folders.clone())
    }

    /// 中身が変わったことを記録する。`folders` のロックを握った区間から呼ぶ。
    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// 登録フォルダーを追加する。同一パスが既にある場合は追加しない。
    pub fn add(&self, path: String) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if !folders.iter().any(|f| f.path == path) {
            folders.push(RegisteredFolder::new(path));
            self.bump();
        }
    }

    /// 表示名付きで登録フォルダーを追加する。同一パスが既にある場合は追加しない。
    pub fn add_with_label(&self, path: String, label: Option<String>) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if !folders.iter().any(|f| f.path == path) {
            let mut folder = RegisteredFolder::new(path);
            folder.label = label;
            folders.push(folder);
            self.bump();
        }
    }

    /// 登録フォルダーの一覧を返す。
    pub fn get(&self) -> Vec<RegisteredFolder> {
        self.folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 指定パスの登録フォルダーを削除する。存在しない場合は何もしない。
    pub fn remove(&self, path: &str) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        let before = folders.len();
        folders.retain(|f| f.path != path);
        if folders.len() != before {
            self.bump();
        }
    }

    /// 指定パスの登録フォルダーのラベルを設定する。None を渡すとラベルをクリアする。
    /// パスが見つからない場合は何もしない。
    pub fn rename(&self, path: &str, label: Option<String>) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(folder) = folders.iter_mut().find(|f| f.path == path)
            && folder.label != label
        {
            folder.label = label;
            self.bump();
        }
    }

    /// 指定インデックスの登録フォルダーの「階層メニューで展開」フラグ（#1359）を設定する。
    /// 範囲外なら何もせず false を返す。成功で true。
    pub fn set_cascade(&self, index: usize, cascade: bool) -> bool {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        match folders.get_mut(index) {
            Some(folder) => {
                if folder.cascade != cascade {
                    folder.cascade = cascade;
                    self.bump();
                }
                true
            }
            None => false,
        }
    }

    /// 指定インデックスのエイリアス（#1461）を設定する。`None`（または前後の空白を落とすと
    /// 空になる文字列）で解除。範囲外は何もせず `Ok(())`。
    ///
    /// 大文字小文字を無視して他の行と重複する名前は拒否する（`/名前` は先頭の一致を
    /// 取るため、重複を許すと後ろの行が黙って到達不能になる）。内蔵フォルダー名と同じ名前は
    /// 許可する——ユーザー定義が内蔵より優先されるので、それが上書きの手段になる。
    pub fn set_alias(&self, index: usize, alias: Option<String>) -> Result<(), AliasRejection> {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index >= folders.len() {
            return Ok(());
        }
        let alias = normalized_alias(alias);
        check_alias(&folders, index, alias.as_deref())?;
        if folders[index].alias != alias {
            folders[index].alias = alias;
            self.bump();
        }
        Ok(())
    }

    /// [`Self::set_alias`] が受け付けるかだけを調べる（保存しない）。設定欄の打鍵中の検証に使う
    /// ——打ちかけの綴り（`my docs` を打つ途中の `my`）を保存しないため。
    pub fn check_alias(&self, index: usize, alias: Option<String>) -> Result<(), AliasRejection> {
        let folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index >= folders.len() {
            return Ok(());
        }
        check_alias(&folders, index, normalized_alias(alias).as_deref())
    }

    /// 設定から状態を読み込む。既存の内容を置き換える。
    ///
    /// エイリアス（#1461）は [`Self::set_alias`] と同じ規則で読み直す。手で編集した設定ファイルの
    /// 前後の空白は落とし、使えない綴り・先の行と重複する名前は捨てる（`None`）——残すと一致しない
    /// 名前や到達不能な行が黙って残り、一覧に `  /` だけが出る。
    pub fn load_state(&self, folders: &[RegisteredFolder]) {
        let mut guard = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        for f in folders {
            let mut folder = f.clone();
            let alias = normalized_alias(folder.alias.take());
            let index = guard.len();
            match check_alias(&guard, index, alias.as_deref()) {
                Ok(()) => folder.alias = alias,
                Err(rejection) => log::warn!(
                    "登録フォルダー {} のエイリアス {:?} を無視します（{:?}）",
                    folder.path,
                    alias,
                    rejection
                ),
            }
            guard.push(folder);
        }
        // 読み直しは差分を取らずに必ず進める（設定のインポート・クラウド接続の保存が通る。
        // 頻度が低く、同じ内容でも作り直しが 1 回増えるだけ）。
        self.bump();
    }

    /// カーソルを1つ進め、対応するフォルダーのパスを返す。末尾で先頭に戻る循環。登録0件は None。
    pub fn next_registered(&self) -> Option<String> {
        let folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if folders.is_empty() {
            return None;
        }
        let mut cursor = self
            .registered_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *cursor = (*cursor + 1) % folders.len();
        Some(folders[*cursor].path.clone())
    }

    /// カーソルを1つ戻し、対応するフォルダーのパスを返す。先頭で末尾に戻る循環。登録0件は None。
    pub fn prev_registered(&self) -> Option<String> {
        let folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if folders.is_empty() {
            return None;
        }
        let mut cursor = self
            .registered_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *cursor = cursor.checked_sub(1).unwrap_or(folders.len() - 1);
        Some(folders[*cursor].path.clone())
    }

    /// 指定インデックスの要素を1つ前に移動する。0番目では何もしない。
    pub fn move_up(&self, index: usize) {
        if index == 0 {
            return;
        }
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index < folders.len() {
            folders.swap(index - 1, index);
            self.bump();
        }
    }

    /// 指定インデックスの要素を1つ後ろに移動する。末尾では何もしない。
    pub fn move_down(&self, index: usize) {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if index + 1 < folders.len() {
            folders.swap(index, index + 1);
            self.bump();
        }
    }

    /// 現在の状態を Vec<RegisteredFolder> として返す（設定保存用）。
    pub fn to_vec(&self) -> Vec<RegisteredFolder> {
        self.folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 中身を変える操作はどれも世代を進める（#1431。進めない操作があると常設バーが追随しない）。
    #[test]
    fn every_mutation_bumps_generation() {
        let m = RegisteredFolderManager::new();
        let mut last = m.generation();
        let mut step = |name: &str, m: &RegisteredFolderManager| {
            let now = m.generation();
            assert!(now > last, "{name} が世代を進めない");
            last = now;
        };
        m.add("C:\\A".into());
        step("add", &m);
        m.add_with_label("C:\\B".into(), Some("b".into()));
        step("add_with_label", &m);
        m.rename("C:\\A", Some("a".into()));
        step("rename", &m);
        m.set_cascade(0, true);
        step("set_cascade", &m);
        m.set_alias(0, Some("x".into())).unwrap();
        step("set_alias", &m);
        m.move_up(1);
        step("move_up", &m);
        m.move_down(0);
        step("move_down", &m);
        m.remove("C:\\A");
        step("remove", &m);
        m.load_state(&[]);
        step("load_state", &m);
    }

    /// 何も変えない呼び出しは世代を進めない（無駄な作り直しをしない）。
    #[test]
    fn noop_mutation_keeps_generation() {
        let m = RegisteredFolderManager::new();
        m.add("C:\\A".into());
        m.set_alias(0, Some("x".into())).unwrap();
        let g = m.generation();
        m.add("C:\\A".into());
        m.add_with_label("C:\\A".into(), None);
        m.remove("C:\\Z");
        m.rename("C:\\Z", Some("z".into()));
        m.rename("C:\\A", None);
        m.set_cascade(0, false);
        m.set_cascade(5, true);
        m.set_alias(0, Some("x".into())).unwrap();
        let _ = m.set_alias(0, Some("a b".into()));
        m.move_up(0);
        m.move_down(0);
        assert_eq!(m.generation(), g);
        let (sg, list) = m.snapshot();
        assert_eq!((sg, list.len()), (g, 1));
    }

    #[test]
    fn set_alias_validates_and_rejects_duplicates() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        manager.add("C:\\B".to_string());
        assert_eq!(manager.set_alias(0, Some("Proj".into())), Ok(()));
        assert_eq!(manager.get()[0].alias.as_deref(), Some("Proj"));
        assert_eq!(
            manager.set_alias(1, Some("a b".into())),
            Err(AliasRejection::Invalid)
        );
        assert_eq!(
            manager.set_alias(1, Some("pROJ".into())),
            Err(AliasRejection::Duplicate)
        );
        assert_eq!(manager.get()[1].alias, None);
        // 自分自身への再設定は重複ではない。内蔵名と同じ名前も許可。
        assert_eq!(manager.set_alias(0, Some("PROJ".into())), Ok(()));
        assert_eq!(manager.set_alias(1, Some("downloads".into())), Ok(()));
    }

    /// 打鍵中の検証は保存しない。
    #[test]
    fn check_alias_does_not_store() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        assert_eq!(manager.check_alias(0, Some("my".into())), Ok(()));
        assert_eq!(manager.get()[0].alias, None);
        assert_eq!(
            manager.check_alias(0, Some("my d".into())),
            Err(AliasRejection::Invalid)
        );
    }

    /// 設定ファイルから読んだエイリアスも同じ規則で整える（空白は落とし、無効と重複は捨てる）。
    #[test]
    fn load_state_sanitizes_aliases() {
        let folder = |path: &str, alias: &str| {
            let mut f = RegisteredFolder::new(path.to_string());
            f.alias = Some(alias.to_string());
            f
        };
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[
            folder("C:\\A", " docs "),
            folder("C:\\B", "DOCS"),
            folder("C:\\C", "$x"),
            folder("C:\\D", ""),
            folder("C:\\E", "ok"),
        ]);
        let aliases: Vec<Option<String>> = manager.get().into_iter().map(|f| f.alias).collect();
        assert_eq!(
            aliases,
            vec![Some("docs".into()), None, None, None, Some("ok".into())]
        );
    }

    #[test]
    fn set_alias_clears_on_none_blank_and_ignores_out_of_range() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        manager.set_alias(0, Some("x".into())).unwrap();
        assert_eq!(manager.set_alias(0, None), Ok(()));
        assert_eq!(manager.get()[0].alias, None);
        manager.set_alias(0, Some("x".into())).unwrap();
        assert_eq!(manager.set_alias(0, Some("   ".to_string())), Ok(()));
        assert_eq!(manager.get()[0].alias, None);
        assert_eq!(manager.set_alias(9, Some("y".into())), Ok(()));
    }

    #[test]
    fn set_cascade_flips_only_the_target() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\A".to_string());
        manager.add("C:\\B".to_string());
        manager.add("C:\\C".to_string());

        assert!(manager.set_cascade(1, true));
        let flags: Vec<bool> = manager.get().iter().map(|f| f.cascade).collect();
        assert_eq!(flags, vec![false, true, false]);

        assert!(manager.set_cascade(1, false));
        assert!(manager.get().iter().all(|f| !f.cascade));

        // 範囲外は false を返し、何も変わらない。
        assert!(!manager.set_cascade(3, true));
        assert!(manager.get().iter().all(|f| !f.cascade));
    }

    #[test]
    fn test_add_and_get() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.add("D:\\Data".to_string());

        let folders = manager.get();
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\Projects");
        assert_eq!(folders[1].path, "D:\\Data");
    }

    #[test]
    fn test_add_deduplication() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.add("C:\\Projects".to_string());

        let folders = manager.get();
        assert_eq!(folders.len(), 1);
    }

    #[test]
    fn test_empty_initially() {
        let manager = RegisteredFolderManager::new();
        assert!(manager.get().is_empty());
    }

    #[test]
    fn test_remove() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.remove("C:\\a");

        let folders = manager.get();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, "C:\\b");
    }

    #[test]
    fn test_remove_nonexistent_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.remove("C:\\nonexistent");

        assert_eq!(manager.get().len(), 1);
    }

    #[test]
    fn test_rename_sets_label() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.rename("C:\\Projects", Some("仕事".to_string()));

        let folders = manager.get();
        assert_eq!(folders[0].label, Some("仕事".to_string()));
    }

    #[test]
    fn test_rename_clears_label() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.rename("C:\\Projects", Some("仕事".to_string()));
        manager.rename("C:\\Projects", None);

        let folders = manager.get();
        assert_eq!(folders[0].label, None);
    }

    #[test]
    fn test_rename_nonexistent_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.rename("C:\\nonexistent", Some("test".to_string()));
        assert!(manager.get().is_empty());
    }

    #[test]
    fn test_load_state_replaces_existing() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\old".to_string());

        let new_folders = vec![
            RegisteredFolder::new("C:\\new1".to_string()),
            RegisteredFolder::new("C:\\new2".to_string()),
        ];
        manager.load_state(&new_folders);

        let folders = manager.get();
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\new1");
        assert_eq!(folders[1].path, "C:\\new2");
    }

    #[test]
    fn test_to_vec_roundtrip() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\Projects".to_string());
        manager.rename("C:\\Projects", Some("プロジェクト".to_string()));

        let vec = manager.to_vec();
        assert_eq!(vec.len(), 1);
        assert_eq!(vec[0].path, "C:\\Projects");
        assert_eq!(vec[0].label, Some("プロジェクト".to_string()));
    }

    #[test]
    fn test_order_preserved() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\b");
        assert_eq!(folders[2].path, "C:\\c");
    }

    // ─────────────────────────────────────────────────────────────────────
    // move_up / move_down テスト
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_move_down_swaps_with_next() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        manager.move_down(0);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\b");
        assert_eq!(folders[1].path, "C:\\a");
        assert_eq!(folders[2].path, "C:\\c");
    }

    #[test]
    fn test_move_up_swaps_with_prev() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        manager.move_up(2);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\c");
        assert_eq!(folders[2].path, "C:\\b");
    }

    #[test]
    fn test_move_up_at_first_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());

        manager.move_up(0);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\b");
    }

    #[test]
    fn test_move_down_at_last_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());

        manager.move_down(1);

        let folders = manager.get();
        assert_eq!(folders[0].path, "C:\\a");
        assert_eq!(folders[1].path, "C:\\b");
    }

    #[test]
    fn test_move_down_out_of_bounds_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());

        manager.move_down(5);

        assert_eq!(manager.get()[0].path, "C:\\a");
    }

    #[test]
    fn test_move_up_out_of_bounds_is_noop() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());

        manager.move_up(5);

        assert_eq!(manager.get()[0].path, "C:\\a");
    }

    // ─────────────────────────────────────────────────────────────────────
    // next_registered / prev_registered テスト
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_next_registered_empty_returns_none() {
        let manager = RegisteredFolderManager::new();
        assert_eq!(manager.next_registered(), None);
    }

    #[test]
    fn test_prev_registered_empty_returns_none() {
        let manager = RegisteredFolderManager::new();
        assert_eq!(manager.prev_registered(), None);
    }

    #[test]
    fn test_next_registered_cycles() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        assert_eq!(manager.next_registered(), Some("C:\\b".to_string()));
        assert_eq!(manager.next_registered(), Some("C:\\c".to_string()));
        assert_eq!(manager.next_registered(), Some("C:\\a".to_string()));
        assert_eq!(manager.next_registered(), Some("C:\\b".to_string()));
    }

    #[test]
    fn test_prev_registered_cycles() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        assert_eq!(manager.prev_registered(), Some("C:\\c".to_string()));
        assert_eq!(manager.prev_registered(), Some("C:\\b".to_string()));
        assert_eq!(manager.prev_registered(), Some("C:\\a".to_string()));
        assert_eq!(manager.prev_registered(), Some("C:\\c".to_string()));
    }

    #[test]
    fn test_next_then_prev_returns_to_origin() {
        // next でカーソルを進め、prev で元の位置に戻ることを確認する
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\a".to_string());
        manager.add("C:\\b".to_string());
        manager.add("C:\\c".to_string());

        // 初期カーソルは 0 (C:\\a)
        assert_eq!(manager.next_registered(), Some("C:\\b".to_string())); // cursor → 1
        assert_eq!(manager.prev_registered(), Some("C:\\a".to_string())); // cursor → 0
    }

    #[test]
    fn test_next_registered_single_item() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\only".to_string());

        assert_eq!(manager.next_registered(), Some("C:\\only".to_string()));
        assert_eq!(manager.next_registered(), Some("C:\\only".to_string()));
    }

    #[test]
    fn test_prev_registered_single_item() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\only".to_string());

        assert_eq!(manager.prev_registered(), Some("C:\\only".to_string()));
        assert_eq!(manager.prev_registered(), Some("C:\\only".to_string()));
    }

    // ─────────────────────────────────────────────────────────────────────
    // VirtualPath 往復テスト
    // load_state → to_vec → VirtualPath::from_string で正しく復元できることを確認する
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn test_load_state_roundtrip_sharepoint() {
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[RegisteredFolder::new(url.to_string())]);

        let folders = manager.to_vec();
        assert_eq!(folders.len(), 1);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_load_state_roundtrip_onedrive() {
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[RegisteredFolder::new(url.to_string())]);

        let folders = manager.to_vec();
        assert_eq!(folders.len(), 1);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::OneDrive {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_load_state_roundtrip_mixed_paths() {
        // ローカル・SharePoint・OneDrive が混在しても全て正しく復元される
        use crate::domain::virtual_path::VirtualPath;
        let local = "C:\\Users\\foo\\Documents";
        let sp = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let od = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents";
        let manager = RegisteredFolderManager::new();
        manager.load_state(&[
            RegisteredFolder::new(local.to_string()),
            RegisteredFolder::new(sp.to_string()),
            RegisteredFolder::new(od.to_string()),
        ]);

        let folders = manager.to_vec();
        assert_eq!(folders.len(), 3);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::Physical(std::path::PathBuf::from(local))
        );
        assert_eq!(
            VirtualPath::from_string(&folders[1].path),
            VirtualPath::SharePoint {
                url: sp.to_string()
            }
        );
        assert_eq!(
            VirtualPath::from_string(&folders[2].path),
            VirtualPath::OneDrive {
                url: od.to_string()
            }
        );
    }
}
