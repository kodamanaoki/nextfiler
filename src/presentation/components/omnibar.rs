//! Omnibar（統合入力欄）のモード定義（#644）。
//!
//! アドレスバー行の単一 COMBOBOX を、状態に応じて「パス入力」「フィルタ」等へ切り替える。
//! 従来は別コントロール（`filter_input` EDIT）を重ねてモードを表現していたが、コントロール
//! 実体を COMBOBOX 一本へ統一し、モードは本 enum で明示的に保持する（表示状態からの
//! 暗黙導出を廃止）。将来 #42 コマンド・#482 検索を同一コントロールへモード追加する。
//!
//! モードは相互排他（同時に1つだけ有効）。切替に伴う「どの入力を意味とし、どの背景更新を
//! 許すか」は各モードで決まる。特にフィルタモード中は現在パスの背景 refresh を抑止し、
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
    /// パンくずの空白部クリックか `4` キーで入り、Escape / フォーカス喪失で
    /// [`Breadcrumb`](OmnibarMode::Breadcrumb) へ戻る。
    Edit,
    /// 即時フィルタモード（#642）。入力で表示中リストを絞り込む。背景 refresh はパスを
    /// 書き込まない（照合語の上書き防止）。
    Filter,
    /// コマンドパレットモード（#42）。`:` で起動。COMBOBOX の EDIT へコマンド照合語を入力し、
    /// ドロップダウンにファジー絞り込みしたコマンド候補を出す。確定で `WM_COMMAND` を送出する。
    /// フィルタ同様、背景 refresh はパスを書き込まない。
    Command,
    /// 検索モード（#649）。`S` で起動。COMBOBOX の EDIT へ検索語を入力し、確定で
    /// `search://{現在フォルダー}?q={入力語}` を組み立ててナビゲートする（#482 基盤へ合流）。
    /// フィルタ同様、背景 refresh はパスを書き込まない。
    Search,
    /// パターン一括マークモード（#860）。`G` で起動。COMBOBOX の EDIT へワイルドカード
    /// パターンを入力し、確定で該当行をまとめてマークする。照合規則は
    /// [`Filter`](OmnibarMode::Filter) と共通。フィルタ同様、背景 refresh はパスを書き込まない。
    ///
    /// フィルタと違い打鍵ごとには適用しない（マークは表示の絞り込みと違って
    /// 打ち間違いが選択状態を壊すため、Enter の確定を挟む）。
    Mark,
}

impl OmnibarMode {
    /// COMBOBOX（編集欄）を可視にするモードか。偽ならパンくずが可視になる（#676）。
    ///
    /// パンくず以外は入力を伴うため、すべて COMBOBOX を使う。可視の切り替えを 1 箇所で
    /// 決めることで、モード追加時に「どちらを出すか」の判断漏れを防ぐ。
    pub fn uses_edit_control(self) -> bool {
        !matches!(self, Self::Breadcrumb)
    }

    /// 現在パスの背景 refresh が Omnibar へ書き込んでよいモードか。
    ///
    /// Filter / Command / Search / Mark は入力中の照合語を保持する必要があるため偽
    /// （[#531] と同型の上書き防止）。
    ///
    /// [#531]: 自動 refresh がアドレスバー入力中テキストを上書きする問題。
    pub fn allows_path_refresh(self) -> bool {
        matches!(self, Self::Breadcrumb | Self::Edit)
    }
}
