//! 名前付き登録一覧の作法（#1452 / #1487 / #1451）。
//!
//! 一括リネームのプリセット（[`BatchRenamePresetConfig`]）とパターンマークのプリセット
//! （[`MarkPatternPresetConfig`]）、保存可能フィルターのプリセット（[`SavedFilterConfig`]）は
//! **器（config の配列）を共有しない**——中身は互いに無関係で、1 つの配列へ混ぜると片方の
//! スキーマ変更が他方の読み込みを巻き込む（#1446 の面が広がる）。共通なのは「名前」の扱い
//! だけなので、そこだけをここへ抽出する。
//!
//! - 名前は前後の空白を落とす。**大文字小文字は区別する**（利用者が付けた表示名なので、
//!   `Photos` と `photos` を同じ名前とは決めない）。
//! - 名前が空になる登録は一覧に出さない（選べない項目になる）。
//! - 同名は 1 件に畳む。上書きは**その位置のまま**（並び順＝保存順なので末尾へ飛ばさない）。
//!
//! [`BatchRenamePresetConfig`]: crate::domain::config::BatchRenamePresetConfig
//! [`MarkPatternPresetConfig`]: crate::domain::config::MarkPatternPresetConfig
//! [`SavedFilterConfig`]: crate::domain::config::SavedFilterConfig

/// 名前で引ける登録。config の型がこれを実装すると、上の作法をそのまま共有できる。
pub trait NamedPreset {
    /// 登録の名前（未設定は空文字）。
    fn preset_name(&self) -> &str;
    /// 正規化した名前を書き戻す。
    fn set_preset_name(&mut self, name: String);
}

/// 名前を正規化する。前後の空白を落とすだけ。
pub fn normalize_name(raw: &str) -> String {
    raw.trim().to_string()
}

/// 名前が完全一致する登録の位置。**空の名前はどの登録にも当たらない**。
///
/// [`NamedPreset::preset_name`] は「名前が未設定」を空文字へ潰す（config の型はどれも
/// `Option<String>` で持つ）ので、空文字で引けると**名前の無い登録に当たってしまう**。
/// [`sanitize`] を通した一覧にはそもそも入っていないが、それを暗黙の前提にすると
/// [`button_states`] が空欄の名前で「削除」を有効にしうる形になる。ここで弾いておけば
/// 前提が要らない。
pub fn find<T: NamedPreset>(presets: &[T], name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    presets.iter().position(|p| p.preset_name() == name)
}

/// 設定から読んだ一覧を、一覧に出せる形へ整える。
///
/// 名前の無い（または空白だけの）登録は落とす。同名が複数ある設定（手で書けば作れる）は
/// **先勝ち**で 1 件に畳む——同じ名前が 2 行並ぶと、消したつもりの登録が残る。
///
/// **整えるのは読み込んだ側の持ち物だけ**で、この関数は設定を書き戻さない。書き戻しがいつ
/// 起きるかは呼び出し側で違う——一括リネームのダイアログは保存・削除の操作をしたときだけ、
/// パターンマークの設定パネルは**そのパネルを触らずに OK を押しても**（設定ダイアログは
/// 全パネルの `write_to_config` を毎回走らせる）。後者では、手で書いた同名・空名の登録が
/// OK 一発で畳まれる。
pub fn sanitize<T: NamedPreset>(presets: Vec<T>) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for mut p in presets {
        let name = normalize_name(p.preset_name());
        if name.is_empty() || find(&out, &name).is_some() {
            continue;
        }
        p.set_preset_name(name);
        out.push(p);
    }
    out
}

/// 登録を追加する。同名があれば**その位置のまま**中身だけ差し替える。
pub fn upsert<T: NamedPreset>(presets: &mut Vec<T>, preset: T) {
    match find(presets, preset.preset_name()) {
        Some(i) => presets[i] = preset,
        None => presets.push(preset),
    }
}

/// 名前の欄の内容から「保存」「削除」を押せるかを決める。戻り値は `(保存, 削除)`。
///
/// 保存は名前が要る——空欄で登録すると、一覧に出せない（＝二度と呼び出せない）ものが増える。
/// 削除は**その名前の登録が実在するときだけ**——打ちかけの名前で押せてしまうと、何が消えるのか
/// 押す前に分からない。
///
/// HWND を持たないのは、この 2 つが docs に書いた仕様そのものだからである。コントロールの
/// 有効/無効として直に書くと、述語が反転しても実機を触るまで誰も気づかない。
pub fn button_states<T: NamedPreset>(presets: &[T], raw_name: &str) -> (bool, bool) {
    let name = normalize_name(raw_name);
    (!name.is_empty(), find(presets, &name).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 名前と中身を 1 つずつ持つだけの登録。
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Entry {
        name: String,
        body: &'static str,
    }

    impl Entry {
        fn new(name: &str, body: &'static str) -> Self {
            Self {
                name: name.to_string(),
                body,
            }
        }
    }

    impl NamedPreset for Entry {
        fn preset_name(&self) -> &str {
            &self.name
        }
        fn set_preset_name(&mut self, name: String) {
            self.name = name;
        }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn names_keep_their_case_but_lose_the_padding() {
        assert_eq!(normalize_name("  Photos  "), "Photos");
        assert_eq!(normalize_name("photos"), "photos");
        // 大文字小文字が違えば別の登録。
        let list = vec![Entry::new("Photos", "a"), Entry::new("photos", "b")];
        assert_eq!(names(&sanitize(list)), vec!["Photos", "photos"]);
    }

    #[test]
    fn entries_without_a_usable_name_are_dropped() {
        let list = vec![
            Entry::new("  ", "a"),
            Entry::new("", "b"),
            Entry::new(" keep ", "c"),
        ];
        let out = sanitize(list);
        assert_eq!(names(&out), vec!["keep"]);
        assert_eq!(out[0].body, "c", "名前だけを整え、中身は触らない");
    }

    #[test]
    fn duplicates_collapse_to_the_first_one() {
        // 消したつもりの登録が 2 行目として残らないように、先勝ちで畳む。
        let list = vec![
            Entry::new("dup", "first"),
            Entry::new(" dup ", "second"),
            Entry::new("other", "x"),
        ];
        let out = sanitize(list);
        assert_eq!(names(&out), vec!["dup", "other"]);
        assert_eq!(out[0].body, "first");
    }

    #[test]
    fn upsert_keeps_the_position_of_an_existing_name() {
        // 並び順＝保存順なので、上書きで末尾へ飛ばさない。
        let mut list = vec![
            Entry::new("a", "1"),
            Entry::new("b", "2"),
            Entry::new("c", "3"),
        ];
        upsert(&mut list, Entry::new("b", "new"));
        assert_eq!(names(&list), vec!["a", "b", "c"]);
        assert_eq!(list[1].body, "new");
    }

    #[test]
    fn upsert_appends_a_new_name() {
        let mut list = vec![Entry::new("a", "1")];
        upsert(&mut list, Entry::new("z", "9"));
        assert_eq!(names(&list), vec!["a", "z"]);
    }

    #[test]
    fn the_delete_button_needs_an_existing_registration() {
        let list = vec![Entry::new("a", "1")];
        // 打ちかけの名前では削除を押せない（何が消えるか押す前に分からないため）。
        assert_eq!(button_states(&list, "a"), (true, true));
        assert_eq!(button_states(&list, " a "), (true, true));
        assert_eq!(button_states(&list, "ab"), (true, false));
        // 名前が空なら保存もできない。
        assert_eq!(button_states(&list, "   "), (false, false));
    }

    #[test]
    fn an_empty_name_matches_nothing_even_when_one_is_stored() {
        // `preset_name()` は「名前が未設定」を空文字へ潰すので、空文字で引けてしまうと
        // 名前の無い登録に当たる。`sanitize` を通す前の一覧でも当たらないことを固定する。
        let list = vec![Entry::new("", "nameless"), Entry::new("a", "1")];
        assert_eq!(find(&list, ""), None);
        assert_eq!(find(&list, "a"), Some(1));
        assert_eq!(button_states(&list, ""), (false, false));
    }
}
