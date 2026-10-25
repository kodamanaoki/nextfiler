//! Omnibar（統合入力欄）のモード定義（#644）。
//!
//! アドレスバー行の単一 COMBOBOX を、状態に応じて「パス入力」「フィルター」等へ切り替える。
//! 従来は別コントロール（`filter_input` EDIT）を重ねてモードを表現していたが、コントロール
//! 実体を COMBOBOX 一本へ統一し、モードは本 enum で明示的に保持する（表示状態からの
//! 暗黙導出を廃止）。将来 #42 コマンド・#482 検索を同一コントロールへモード追加する。
//!
//! モードは相互排他（同時に1つだけ有効）。切替に伴う「どの入力を意味とし、どの背景更新を
//! 許すか」は各モードで決まる。特にフィルターモード中は現在パスの背景 refresh を抑止し、
//! 照合語が上書きされないようにする（[#531] と同型の再発防止）。
//!
//! [#531]: 自動 refresh がアドレスバー入力中テキストを上書きする問題。

/// Omnibar の入力モード。
///
/// [`Breadcrumb`](OmnibarMode::Breadcrumb) と [`Edit`](OmnibarMode::Edit) は「同じ帯の 2 つの姿」
/// で、前者はパンくずコントロール、後者は COMBOBOX が可視になる（#676）。可視状態から
/// モードを導出せず、常に本 enum を単一の真実とする。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OmnibarMode {
    /// パンくずモード（既定, #676）。パスを階層セグメントで表示し、クリックで移動する。
    /// COMBOBOX は隠れ、パンくずコントロールが可視になる。
    #[default]
    Breadcrumb,
    /// パス編集モード。COMBOBOX が可視になり現在パスを表示、確定でナビゲートする。
    /// パンくずの空白部クリック、`Tab` / `Shift+Tab` の巡回での立ち寄り（#1532）、コマンド
    /// `focus-address-bar`（既定キー無し、コマンドパレットから起動できる。#1526）で入り、
    /// Escape / フォーカス喪失で
    /// [`Breadcrumb`](OmnibarMode::Breadcrumb) へ戻る。
    Edit,
    /// 即時フィルターモード（#642）。入力で表示中リストを絞り込む。背景 refresh はパスを
    /// 書き込まない（照合語の上書き防止）。
    Filter,
    /// コマンドパレットモード（#42）。`:` で起動。COMBOBOX の EDIT へコマンド照合語を入力し、
    /// ドロップダウンにファジー絞り込みしたコマンド候補を出す。確定で `WM_COMMAND` を送出する。
    /// フィルター同様、背景 refresh はパスを書き込まない。
    Command,
    /// 検索モード（#649）。`S` で起動。COMBOBOX の EDIT へ検索語を入力し、確定で
    /// `search://{現在フォルダー}?q={入力語}` を組み立ててナビゲートする（#482 基盤へ合流）。
    /// フィルター同様、背景 refresh はパスを書き込まない。
    Search,
    /// パターン一括マークモード（#860）。`G` で起動。COMBOBOX の EDIT へワイルドカード
    /// パターンを入力し、確定で該当行をまとめてマークする。照合規則は
    /// [`Filter`](OmnibarMode::Filter) と共通。フィルター同様、背景 refresh はパスを書き込まない。
    ///
    /// フィルターと違い打鍵ごとには適用しない（マークは表示の絞り込みと違って
    /// 打ち間違いが選択状態を壊すため、Enter の確定を挟む）。
    Mark,
    /// タブ一覧モード（#1392）。コマンド `tab-list`（既定キー `Ctrl+↓`）で起動。COMBOBOX の
    /// EDIT へ照合語を入力し、ドロップダウンに開いているタブ（最終アクティブ順）と閉じたタブ
    /// （#1343）をファジー絞り込みで出す。確定でそのタブへ切り替える／閉じたタブを開き直す。
    /// 器も打鍵の扱いも [`Command`](OmnibarMode::Command) と同じ（`CommandInputKeyHandler` を共用）。
    Tabs,
    /// ツリー絞り込みモード（#1447）。ツリーにフォーカスがあるとき `/` で起動。入力でツリーの
    /// ノードを絞り込む（一致ノードとその祖先だけを表示）。照合規則は
    /// [`Filter`](OmnibarMode::Filter) と共通。器も打鍵の扱いも Filter と同じ。
    /// フィルター同様、背景 refresh はパスを書き込まない。
    ///
    /// Filter / Search / Mark と違って**一覧の起点（`omnibar_origin`）を持たない**——ツリーは窓に
    /// 1 本の共有ビューなので、ペインを移っても起点の再構築・消失があっても畳まない。
    TreeFilter,
    /// 場所へ移動モード（#1425）。コマンド `go-to-place`（既定キー無し）で起動。COMBOBOX の
    /// EDIT へ照合語を入力し、ドロップダウンに登録フォルダー・ピン留め・ドライブ・定番フォルダー・
    /// 訪問履歴を合流させた候補をファジー絞り込みで出す。確定でその場所へ移動する。
    /// 器も打鍵の扱いも [`Tabs`](OmnibarMode::Tabs) と同じ（`CommandInputKeyHandler` を共用）。
    Go,
}

impl OmnibarMode {
    /// COMBOBOX（編集欄）を可視にするモードか。偽ならパンくずが可視になる（#676）。
    ///
    /// パンくず以外は入力を伴うため、すべて COMBOBOX を使う。可視の切り替えを 1 箇所で
    /// 決めることで、モード追加時に「どちらを出すか」の判断漏れを防ぐ。
    pub fn uses_edit_control(self) -> bool {
        !matches!(self, Self::Breadcrumb)
    }

    /// 帯が**現在地そのもの**を表しているモードか。
    ///
    /// [`Breadcrumb`](Self::Breadcrumb)（見る姿）と [`Edit`](Self::Edit)（打ち直す姿）は同じ
    /// 現在地の 2 つの姿。残る Filter / TreeFilter / Command / Search / Mark / Tabs / Go は、ビューから呼び出して用が
    /// 済んだら畳む**一時的な入力モード**で、帯は現在地を表していない。
    ///
    /// この線引きは「現在パスを書いてよいか」（[`allows_path_refresh`](Self::allows_path_refresh)）
    /// と「`Tab` 巡回の立ち寄り先として振る舞うか」（#1532）の両方が使う。
    pub fn shows_current_path(self) -> bool {
        matches!(self, Self::Breadcrumb | Self::Edit)
    }

    /// 現在パスの背景 refresh が Omnibar へ書き込んでよいモードか。
    ///
    /// Filter / TreeFilter / Command / Search / Mark / Tabs / Go は入力中の照合語を保持する必要があるため偽
    /// （[#531] と同型の上書き防止）。判定は
    /// [`shows_current_path`](Self::shows_current_path) と同一 ―― 現在地を表していない帯へ
    /// 現在地を書き込む理由が無いため。
    ///
    /// [#531]: 自動 refresh がアドレスバー入力中テキストを上書きする問題。
    pub fn allows_path_refresh(self) -> bool {
        self.shows_current_path()
    }
}

#[cfg(test)]
mod tests {
    use super::OmnibarMode;

    /// 帯の 3 つの述語を全モードぶん 1 枚の表で押さえる。
    ///
    /// `shows_current_path` は「アドレスバーからの `Tab` が巡回へ合流するか、呼び出し元の
    /// ビューへ戻るか」（#1532、`KeyboardHandler::handle_tab_key`）と「背景 refresh が現在パスを
    /// 書き込んでよいか」（#531）の**両方**を決める。モードを足したとき、ここに行を足さずに
    /// 済ませられないようにしておく。
    #[test]
    fn each_mode_declares_what_the_bar_currently_is() {
        use OmnibarMode::{Breadcrumb, Command, Edit, Filter, Go, Mark, Search, Tabs, TreeFilter};

        // (モード, COMBOBOX を出す, 現在地を表している, パスの背景 refresh を許す)
        let cases: &[(OmnibarMode, bool, bool, bool)] = &[
            (Breadcrumb, false, true, true),
            (Edit, true, true, true),
            (Filter, true, false, false),
            (Command, true, false, false),
            (Search, true, false, false),
            (Mark, true, false, false),
            (Tabs, true, false, false),
            (TreeFilter, true, false, false),
            (Go, true, false, false),
        ];

        for &(mode, uses_edit, shows_path, allows_refresh) in cases {
            assert_eq!(mode.uses_edit_control(), uses_edit, "{mode:?}");
            assert_eq!(mode.shows_current_path(), shows_path, "{mode:?}");
            assert_eq!(mode.allows_path_refresh(), allows_refresh, "{mode:?}");
        }
    }
}
