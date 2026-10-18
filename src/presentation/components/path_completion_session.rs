//! EDIT ベースの入力欄（移動先・宛先ダイアログ, #2317）向けの補完状態機械。
//!
//! Omnibar の COMBOBOX 向け（`omnibar_path_completion.rs`）は Win32 の COMBOBOX を直に触るが、
//! ダイアログの EDIT は独自のポップアップを組み合わせる必要があり、状態遷移も Win32 から切り
//! 離しておいたほうが検証しやすい。ここは `Win32` を一切持たず、操作ごとに「呼び出し側が適用
//! する効果」の列 [`CompletionEffect`] を返すだけの純粋な状態機械にする。並び順・照合・親の
//! 解決規則は [`path_completion`] をそのまま使う（規則の二重化はしない）。
//!
//! [`path_completion`]: crate::presentation::components::path_completion

use super::path_completion::{
    CANDIDATE_LIMIT, accept_text, candidate_text, is_alias_parent_form, parent_location, rank,
    split_input,
};

/// 呼び出し側（Win32 側）が適用する効果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionEffect {
    /// 入力欄の文字列をプログラムで書き換える（呼び出し側は打鍵と区別して変更通知を無視する）。
    SetText(String),
    /// 候補を（開き直して）並べる。`items` は [`candidate_text`] 済みの表示文字列。
    Show {
        items: Vec<String>,
        selected: Option<usize>,
    },
    /// 候補リストの選択行だけを変える（開いたまま）。
    Select(usize),
    /// 候補を閉じる。
    Hide,
    /// 親の綴り `parent_text` の子フォルダー列挙を要求する（前の要求があれば呼び出し側/主窓が
    /// 取り消す）。
    Request(String),
    /// 取得中の列挙を取り消す。
    Cancel,
}

/// 取得済みかどうか。
#[derive(Debug)]
enum Listing {
    /// 列挙を投げて到着待ち。
    Pending,
    /// 到着済みの子フォルダー名。
    Ready(Vec<String>),
}

impl Default for Listing {
    fn default() -> Self {
        Listing::Ready(Vec::new())
    }
}

/// 補完の状態機械本体。
///
/// `parent_text` が `None` のときは「補完対象外の入力」を表し、`listing` / `shown` / `selected` /
/// `open` は無意味（初期値のまま）。
#[derive(Debug, Default)]
pub struct PathCompletionSession {
    parent_text: Option<String>,
    listing: Listing,
    shown: Vec<String>,
    selected: Option<usize>,
    open: bool,
    /// フォルダーエイリアスの親（`/名前\`・`~\`、#1461）も補完するか。確定でエイリアスを展開する
    /// 入口（移動先・コピー / 移動 / 展開 / リンクの宛先ダイアログ、#2706）だけ真——展開しない
    /// 入口で補完だけ展開すると、候補に出た `C:\p\src` と確定で開く `\proj\src` が別の場所になる。
    location_aliases: bool,
}

impl PathCompletionSession {
    /// フォルダーエイリアスの親も補完するセッション（[`Self::location_aliases`] の doc）。
    pub fn with_location_aliases() -> Self {
        Self {
            location_aliases: true,
            ..Self::default()
        }
    }

    /// フォルダーエイリアスの親も補完するか。列挙を頼むとき主窓へ一緒に伝える。
    pub fn location_aliases(&self) -> bool {
        self.location_aliases
    }

    /// 候補が**開いて見えている**か。
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// 利用者の打鍵（入力欄の内容が変わった）。
    ///
    /// 親が変わらなければ、取得済み（`Ready`）なら絞り直すだけ、取得中（`Pending`）なら何もしない
    /// （到着時に今の入力で絞る）。**Omnibar と違い、要求を出した親が主窓側の解決失敗などで
    /// 一度も到着しなくても `Pending` のまま残す**——同じ親への打鍵のたびに要求を出し直さない
    /// ため。親が変われば旧状態を畳んでから、補完してよい親（[`parent_location`]）なら新しい
    /// 列挙を要求する。
    pub fn on_user_edit(&mut self, text: &str) -> Vec<CompletionEffect> {
        let Some((parent, partial)) = split_input(text) else {
            return self.fold();
        };
        if self.parent_text.as_deref() == Some(parent) {
            return match &self.listing {
                Listing::Ready(names) => {
                    let names = names.clone();
                    let parent = parent.to_string();
                    self.show(&parent, &names, partial)
                }
                Listing::Pending => Vec::new(),
            };
        }
        let mut effects = self.fold();
        // エイリアスの親（#1461）はここでは展開できない（登録一覧を持たない）ので、形だけで
        // 頼む。展開できなければ主窓側が列挙を投げず、`Pending` のまま残る（上の doc）。
        if parent_location(parent).is_some()
            || (self.location_aliases && is_alias_parent_form(parent))
        {
            self.parent_text = Some(parent.to_string());
            self.listing = Listing::Pending;
            effects.push(CompletionEffect::Request(parent.to_string()));
        }
        effects
    }

    /// 親の列挙が到着したとき。`Pending` かつ `parent_text` が一致するときだけ受け取る。
    /// 一致しない到着（親を切り替えた後に届いた古い結果）は捨てる。
    ///
    /// `focused` は入力欄がいまフォーカスを持っているか。持っていなければ一覧は受け取るが
    /// **候補は開かない**——取得中に `Tab` やクリックで別のコントロールへ移った場合、フォーカス
    /// 喪失の [`dismiss`](Self::dismiss) は候補がまだ開いていないので何もしておらず、ここで開くと
    /// 利用者が離れた入力欄の下に候補だけが出る。入力欄へ戻って打てば、取得済みの一覧で絞って出す。
    pub fn on_listing(
        &mut self,
        parent_text: &str,
        names: Vec<String>,
        current_text: &str,
        focused: bool,
    ) -> Vec<CompletionEffect> {
        if !(matches!(self.listing, Listing::Pending)
            && self.parent_text.as_deref() == Some(parent_text))
        {
            return Vec::new();
        }
        self.listing = Listing::Ready(names.clone());
        if !focused {
            return Vec::new();
        }
        match split_input(current_text) {
            Some((parent, partial)) if parent == parent_text => {
                self.show(parent_text, &names, partial)
            }
            _ => self.fold(),
        }
    }

    /// `↑`（`down=false`）/ `↓`（`down=true`）。開いていなければ `None`（呼び出し側は従来の
    /// ↑↓＝履歴/登録フォルダー循環へ）。範囲端では止まる。動いたら選択行を書き、入力欄へも
    /// 反映する（`Select` と `SetText` のみ。列挙は要求しない）。
    pub fn move_selection(&mut self, down: bool) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        let len = self.shown.len();
        let next = match (self.selected, down) {
            (None, true) => 0,
            (None, false) => return Some(Vec::new()),
            (Some(i), true) if i + 1 < len => i + 1,
            (Some(i), false) if i > 0 => i - 1,
            (Some(_), _) => return Some(Vec::new()),
        };
        self.selected = Some(next);
        let parent = self.parent_text.clone().unwrap_or_default();
        let text = candidate_text(&parent, &self.shown[next]);
        Some(vec![
            CompletionEffect::Select(next),
            CompletionEffect::SetText(text),
        ])
    }

    /// 候補を確定する（`Tab`）。開いていなければ `None`。選択行の [`candidate_text`] が
    /// `current_text` と一致すればその行、そうでなければ先頭を採る（COMBOBOX と同じ理由：開いた
    /// 拍子の自動選択が実際の入力と食い違うことがあるため）。
    pub fn accept(&mut self, current_text: &str) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        let parent = self.parent_text.clone()?;
        let chosen = self
            .selected
            .and_then(|i| self.shown.get(i))
            .filter(|name| candidate_text(&parent, name) == current_text)
            .cloned()
            .or_else(|| self.shown.first().cloned())?;
        Some(self.accept_chosen(&parent, &chosen))
    }

    /// 候補のクリック（`index` 行目）。開いていて範囲内なら [`accept`](Self::accept) と同じ流れで
    /// その行を採る。
    pub fn accept_index(&mut self, index: usize) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        let parent = self.parent_text.clone()?;
        let chosen = self.shown.get(index)?.clone();
        Some(self.accept_chosen(&parent, &chosen))
    }

    /// `accept` / `accept_index` の共通部分。`[Hide, SetText(next)]` に続けて、次の階層への
    /// `on_user_edit` の効果を連結する。
    ///
    /// `on_user_edit` を呼ぶ前に `open` を畳んでおく——次の階層の親は必ず今の親と違うので
    /// `on_user_edit` 側でも旧状態を畳むが、`open` を残したままだと `Hide` が二重に出る。
    fn accept_chosen(&mut self, parent: &str, name: &str) -> Vec<CompletionEffect> {
        let next = accept_text(parent, name);
        self.open = false;
        self.selected = None;
        self.shown.clear();
        let mut effects = vec![
            CompletionEffect::Hide,
            CompletionEffect::SetText(next.clone()),
        ];
        effects.extend(self.on_user_edit(&next));
        effects
    }

    /// 候補を閉じる（`Esc`・フォーカス喪失・窓の移動）。開いていれば `Some([Hide])`（取得済みの
    /// 一覧は残す＝続けて打てばまた絞る）。開いていなければ `None`。
    pub fn dismiss(&mut self) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.shown.clear();
        self.selected = None;
        Some(vec![CompletionEffect::Hide])
    }

    /// ダイアログの破棄。開いていれば `Hide`、取得中なら `Cancel`、状態を空にする。
    pub fn reset(&mut self) -> Vec<CompletionEffect> {
        self.fold()
    }

    /// 表示規則。0 件なら（開いていたときだけ）閉じる。0 件でなければ並べて `Show` を返す。
    fn show(
        &mut self,
        parent_text: &str,
        names: &[String],
        partial: &str,
    ) -> Vec<CompletionEffect> {
        let ranked = rank(names, partial, CANDIDATE_LIMIT);
        if ranked.is_empty() {
            let was_open = self.open;
            self.open = false;
            self.shown.clear();
            self.selected = None;
            return if was_open {
                vec![CompletionEffect::Hide]
            } else {
                Vec::new()
            };
        }
        let items = ranked
            .iter()
            .map(|name| candidate_text(parent_text, name))
            .collect();
        self.shown = ranked;
        self.selected = None;
        self.open = true;
        vec![CompletionEffect::Show {
            items,
            selected: None,
        }]
    }

    /// 旧状態を畳んで空にする（開いていれば `Hide`、取得中なら `Cancel`）。
    fn fold(&mut self) -> Vec<CompletionEffect> {
        let effects = if self.open {
            vec![CompletionEffect::Hide]
        } else if self.parent_text.is_some() && matches!(self.listing, Listing::Pending) {
            vec![CompletionEffect::Cancel]
        } else {
            Vec::new()
        };
        self.parent_text = None;
        self.listing = Listing::default();
        self.shown.clear();
        self.selected = None;
        self.open = false;
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// 同じ親への打鍵は列挙を要求し直さない。
    #[test]
    fn typing_in_the_same_parent_requests_once() {
        let mut s = PathCompletionSession::default();
        assert_eq!(
            s.on_user_edit(r"C:\W"),
            vec![CompletionEffect::Request(r"C:\".to_string())]
        );
        assert_eq!(s.on_user_edit(r"C:\Wi"), Vec::new());
    }

    /// 親が変わったら古い要求は取り消し、新しい要求を出す。古い親の到着は捨てる。
    #[test]
    fn listing_for_another_parent_is_dropped() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(
            s.on_user_edit(r"D:\x"),
            vec![
                CompletionEffect::Cancel,
                CompletionEffect::Request(r"D:\".to_string())
            ]
        );
        assert_eq!(
            s.on_listing(r"C:\", names(&["Windows"]), r"D:\x", true),
            Vec::new()
        );
    }

    /// 取得中に打ち進めた入力の partial で絞って表示する。
    #[test]
    fn listing_is_filtered_by_the_text_at_arrival() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(s.on_user_edit(r"C:\Wi"), Vec::new());
        let effects = s.on_listing(r"C:\", names(&["Windows", "Users"]), r"C:\Wi", true);
        assert_eq!(
            effects,
            vec![CompletionEffect::Show {
                items: vec![r"C:\Windows".to_string()],
                selected: None,
            }]
        );
        assert!(s.is_open());
    }

    /// ↑ / ↓ は選択と入力欄の書き換えだけで、列挙は要求しない。範囲端で止まり、閉じていれば
    /// `None`。
    #[test]
    fn arrows_select_and_write_without_requesting() {
        let mut s = PathCompletionSession::default();
        assert_eq!(s.move_selection(true), None, "閉じていれば None");

        s.on_user_edit(r"C:\P");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\P",
            true,
        );

        assert_eq!(s.move_selection(false), Some(Vec::new()), "↑ on None");
        assert_eq!(
            s.move_selection(true),
            Some(vec![
                CompletionEffect::Select(0),
                CompletionEffect::SetText(r"C:\Program Files".to_string())
            ])
        );
        assert_eq!(
            s.move_selection(true),
            Some(vec![
                CompletionEffect::Select(1),
                CompletionEffect::SetText(r"C:\ProgramData".to_string())
            ])
        );
        assert_eq!(s.move_selection(true), Some(Vec::new()), "末尾で止まる");
        assert_eq!(
            s.move_selection(false),
            Some(vec![
                CompletionEffect::Select(0),
                CompletionEffect::SetText(r"C:\Program Files".to_string())
            ])
        );
        assert_eq!(s.move_selection(false), Some(Vec::new()), "先頭で止まる");
    }

    /// `Tab` は選択行の文字列が入力欄と一致すればそれを、食い違えば先頭を採り、次の階層の
    /// 列挙を要求する。
    #[test]
    fn tab_takes_the_selected_row_only_when_the_text_matches_else_the_first() {
        // 選択行と入力欄が一致 → その行。
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\Pro",
            true,
        );
        s.move_selection(true);
        s.move_selection(true); // ProgramData を選択
        let effects = s.accept(r"C:\ProgramData").expect("開いている");
        assert_eq!(
            effects,
            vec![
                CompletionEffect::Hide,
                CompletionEffect::SetText(r"C:\ProgramData\".to_string()),
                CompletionEffect::Request(r"C:\ProgramData\".to_string()),
            ]
        );

        // 選択行と入力欄が食い違う → 先頭を採る。
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\Pro",
            true,
        );
        s.move_selection(true);
        s.move_selection(true); // ProgramData を選択
        let effects = s.accept(r"C:\Pro").expect("開いている");
        assert_eq!(
            effects,
            vec![
                CompletionEffect::Hide,
                CompletionEffect::SetText(r"C:\Program Files\".to_string()),
                CompletionEffect::Request(r"C:\Program Files\".to_string()),
            ]
        );
    }

    /// `Esc` は候補だけを閉じる。2 回目（既に閉じている）は `None`（呼び出し側で素通し）。その後
    /// の打鍵は取得済みの一覧をそのまま使い、要求を出し直さない。
    #[test]
    fn esc_closes_only_the_candidates_then_passes_through() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        s.on_listing(r"C:\", names(&["Windows"]), r"C:\W", true);
        assert!(s.is_open());

        assert_eq!(s.dismiss(), Some(vec![CompletionEffect::Hide]));
        assert_eq!(s.dismiss(), None);

        let effects = s.on_user_edit(r"C:\W");
        assert_eq!(
            effects,
            vec![CompletionEffect::Show {
                items: vec![r"C:\Windows".to_string()],
                selected: None,
            }],
            "要求を出し直さず、取得済みの一覧で再表示する"
        );
    }

    /// 空の（または失敗の）列挙は何も表示せず、同じ親への打鍵で要求し直さない。
    #[test]
    fn empty_or_failed_listing_shows_nothing_and_is_not_retried() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(s.on_listing(r"C:\", Vec::new(), r"C:\W", true), Vec::new());
        assert!(!s.is_open());
        assert_eq!(s.on_user_edit(r"C:\Wi"), Vec::new(), "要求し直さない");
    }

    /// 補完してよい親でなければ何も起きない（列挙を要求しない）。
    #[test]
    fn uncompletable_parents_request_nothing() {
        for text in [
            "foo",
            r"rel\x",
            r"\\server\",
            "gdrive://root/x",
            "archive://C:/x.zip!/d",
        ] {
            let mut s = PathCompletionSession::default();
            assert_eq!(s.on_user_edit(text), Vec::new(), "{text}");
        }
    }

    /// エイリアスの親（#1461）は、エイリアスを展開する入口のセッションでだけ形で主窓へ頼む
    /// （展開は主窓側）。`/$ラベル` と `/` 単独は頼まない。展開しない入口（既定）は頼まない。
    #[test]
    fn alias_parents_are_requested_by_form_only_where_aliases_expand() {
        for (text, parent) in [(r"/proj\s", r"/proj\"), ("~/do", "~/")] {
            let mut s = PathCompletionSession::with_location_aliases();
            assert_eq!(
                s.on_user_edit(text),
                vec![CompletionEffect::Request(parent.to_string())],
                "{text}"
            );
            let mut s = PathCompletionSession::default();
            assert_eq!(s.on_user_edit(text), Vec::new(), "宛先ダイアログ: {text}");
        }
        for text in ["/pro", r"/$USB\x", r"//srv\x"] {
            let mut s = PathCompletionSession::with_location_aliases();
            assert_eq!(s.on_user_edit(text), Vec::new(), "{text}");
        }
    }

    /// 確定した後、打鍵で確定直後と同じ綴りへ戻ってくれば、要求を出し直さず取得済みの一覧を
    /// また表示する。
    #[test]
    fn typing_back_to_the_accepted_text_follows() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(r"C:\", names(&["ProgramData"]), r"C:\Pro", true);
        let effects = s.accept(r"C:\ProgramData").expect("開いている");
        assert!(effects.contains(&CompletionEffect::Request(r"C:\ProgramData\".to_string())));

        let show = s.on_listing(
            r"C:\ProgramData\",
            names(&["Microsoft", "Package Cache"]),
            r"C:\ProgramData\",
            true,
        );
        assert!(matches!(&show[0], CompletionEffect::Show { items, .. } if items.len() == 2));

        // 一致なしで候補が閉じる。
        assert_eq!(
            s.on_user_edit(r"C:\ProgramData\zz"),
            vec![CompletionEffect::Hide]
        );
        // 確定時の綴りへ戻ると、また 2 件表示する。
        let show_again = s.on_user_edit(r"C:\ProgramData\");
        assert!(matches!(&show_again[0], CompletionEffect::Show { items, .. } if items.len() == 2));
    }

    /// 候補のクリックはその行を採る（選択・入力欄の一致は問わない）。
    #[test]
    fn click_accepts_that_row() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\Pro",
            true,
        );
        let effects = s.accept_index(1).expect("開いている");
        assert_eq!(
            effects[..2],
            [
                CompletionEffect::Hide,
                CompletionEffect::SetText(r"C:\ProgramData\".to_string()),
            ]
        );
    }

    /// 取得中に入力欄からフォーカスが離れていたら、届いた一覧で候補を開かない。戻って打てば
    /// 取得済みの一覧で出す（要求し直さない）。
    #[test]
    fn a_listing_arriving_after_focus_left_does_not_open() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(
            s.on_listing(r"C:\", names(&["Windows"]), r"C:\W", false),
            Vec::new()
        );
        assert!(!s.is_open());
        let effects = s.on_user_edit(r"C:\Wi");
        assert!(
            matches!(&effects[..], [CompletionEffect::Show { items, .. }] if items == &[r"C:\Windows".to_string()])
        );
    }

    /// ダイアログ破棄（`reset`）は取得中の列挙を取り消す。
    #[test]
    fn reset_cancels_a_pending_listing() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(s.reset(), vec![CompletionEffect::Cancel]);
        assert_eq!(s.reset(), Vec::new(), "既に空なら何もしない");
    }
}
