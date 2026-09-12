//! 操作確認ポリシー（#1484）。**どこで手を止めるか**を設定から解いた形。
//!
//! 3 つの独立した話を 1 つの型に載せている。
//!
//! 1. **操作前の確認**（[`ConfirmationPolicy::before`]）——コピー / 移動 / 削除 / 恒久削除の
//!    それぞれについて、実行する前に確認を出すか。
//! 2. **マークが無いときの既定動作**（[`UnmarkedAction`]）——チェックを 1 つも付けずに操作を
//!    起こしたときに、カーソル行をそのまま対象にするか・マークするだけにするか・何もしないか。
//! 3. **宛先の確認**（[`ConfirmationPolicy::asks_transfer_destination`], #1403）——2 ペインの
//!    コピー / 移動でも、反対ペインを初期値にした宛先入力ダイアログを挟むか。1 と違って
//!    「はい / いいえ」ではなく宛先そのものを書き換えられる。
//!
//! **既定はどちらも現行挙動**。#1448（無人モード＝確認を減らす）と対になる設定なので、
//! 既定が現行からずれると「設定を触っていない利用者の操作が黙って変わる」が両方向で起きる。
//! 削除の 2 つだけ既定が `true` なのは、削除の確認が**もともと常に出ている**から——ここを
//! `false` にすると、設定を触っていない利用者の削除が無確認になる。
//!
//! [`AppConfig`](crate::domain::config::AppConfig) から解くのは
//! [`ConfirmationPolicy::from_config`] の 1 か所で、`WindowState` を組まずに写像を測れる
//! （#1448 の `TransferPolicy::from_config` と同じ規約——設定が届いていないことは、届いた先を
//! 見るテストでは分からない）。

use crate::domain::config::AppConfig;

/// 確認を出す操作の種別（#1484）。
///
/// **列挙をここに置くのが単一ソース**。設定パネルの並び・config のフィールド・門番の呼び出しを
/// 別々に書き並べると、種別を 1 つ足したときに 3 か所のどれかが取り残される。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmableOp {
    /// コピー（`C` / ドロップ / 貼り付け）。
    Copy,
    /// 移動（`M` / ドロップ / 切り取り貼り付け）。
    Move,
    /// ごみ箱へ送る削除。
    Delete,
    /// ごみ箱を経由しない恒久削除（#862）。
    PermanentDelete,
}

impl ConfirmableOp {
    /// 全種別（設定パネルの並び順）。破壊の小さい順ではなく**操作の並び順**にしてある。
    pub const ALL: &'static [ConfirmableOp] =
        &[Self::Copy, Self::Move, Self::Delete, Self::PermanentDelete];

    /// この種別の**現行挙動**。`true` は「いま既に確認が出ている」。
    ///
    /// 既定値をここに置くのは、config の `None`（未設定）と設定パネルの初期チェックが
    /// **同じ値から**決まるようにするため。片方に書くと、既定を変えたときにもう片方が残る。
    pub fn default_enabled(self) -> bool {
        match self {
            Self::Copy | Self::Move => false,
            Self::Delete | Self::PermanentDelete => true,
        }
    }
}

/// マークが 1 件も無いまま操作を起こしたときの既定動作（#1484）。
///
/// あふw の 3 択に対応する。既定は [`Operate`](Self::Operate)＝現行挙動で、
/// カーソル行をそのまま対象にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnmarkedAction {
    /// カーソル行をそのまま操作の対象にする（**既定・現行挙動**）。
    #[default]
    Operate,
    /// カーソル行をマークするだけで、操作は始めない。もう一度押せばマーク済みとして流れる。
    Mark,
    /// 何もしない。
    Nothing,
}

impl UnmarkedAction {
    /// 設定の綴りから解く。**未設定・未知の綴りは既定＝現行挙動**
    /// （[`UnattendedPolicy::from_config_str`](crate::domain::job_ui::UnattendedPolicy::from_config_str)
    /// と同じ規約）。誤記が「操作キーが効かない」に化けない側へ倒す。
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("mark") => Self::Mark,
            Some("nothing") => Self::Nothing,
            _ => Self::Operate,
        }
    }

    /// 保存する綴り。[`from_config_str`](Self::from_config_str) と対にする。
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Operate => "operate",
            Self::Mark => "mark",
            Self::Nothing => "nothing",
        }
    }
}

/// 設定から解いた操作確認ポリシー（#1484）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmationPolicy {
    before_copy: bool,
    before_move: bool,
    before_delete: bool,
    before_permanent_delete: bool,
    /// マークが無いまま操作を起こしたときの既定動作。
    pub unmarked: UnmarkedAction,
    /// 2 ペインのコピー / 移動でも宛先入力ダイアログを挟むか（#1403）。
    ask_transfer_destination: bool,
}

impl Default for ConfirmationPolicy {
    /// 現行挙動（削除だけ確認する）。
    fn default() -> Self {
        Self {
            before_copy: ConfirmableOp::Copy.default_enabled(),
            before_move: ConfirmableOp::Move.default_enabled(),
            before_delete: ConfirmableOp::Delete.default_enabled(),
            before_permanent_delete: ConfirmableOp::PermanentDelete.default_enabled(),
            unmarked: UnmarkedAction::default(),
            ask_transfer_destination: false,
        }
    }
}

impl ConfirmationPolicy {
    /// 設定から解く。**セクションごと無い設定ファイルは全部既定＝現行挙動**。
    pub fn from_config(config: &AppConfig) -> Self {
        let section = config.confirmations.as_ref();
        let flag = |pick: fn(&crate::domain::config::ConfirmationsConfig) -> Option<bool>,
                    op: ConfirmableOp| {
            section
                .and_then(pick)
                .unwrap_or_else(|| op.default_enabled())
        };
        Self {
            before_copy: flag(|c| c.before_copy, ConfirmableOp::Copy),
            before_move: flag(|c| c.before_move, ConfirmableOp::Move),
            before_delete: flag(|c| c.before_delete, ConfirmableOp::Delete),
            before_permanent_delete: flag(
                |c| c.before_permanent_delete,
                ConfirmableOp::PermanentDelete,
            ),
            unmarked: UnmarkedAction::from_config_str(
                section.and_then(|c| c.unmarked_action.as_deref()),
            ),
            // 既定オフ＝現行挙動（2 ペインなら反対ペインへ即投入）。
            ask_transfer_destination: section
                .and_then(|c| c.ask_transfer_destination)
                .unwrap_or(false),
        }
    }

    /// 2 ペインのコピー / 移動でも、宛先入力ダイアログを挟むか（#1403）。
    ///
    /// 引くのは転送の入口（`FileOperationController::handle_transfer_paths`）1 か所。
    /// 合流点（`submit_transfer`）ではない——宛先が決まる前の話で、ドラッグ＆ドロップや
    /// 貼り付けのように宛先が操作そのもので決まる経路には意味が無い。
    /// [`before_transfer`](Self::before_transfer) とは独立で、両方オンなら宛先を入力した後に
    /// 「N 件を『宛先』へコピーします」も出る（1 ペインの現行挙動と同じ重なり方）。
    pub fn asks_transfer_destination(&self) -> bool {
        self.ask_transfer_destination
    }

    /// `op` の実行前に確認を出すか。
    pub fn before(&self, op: ConfirmableOp) -> bool {
        match op {
            ConfirmableOp::Copy => self.before_copy,
            ConfirmableOp::Move => self.before_move,
            ConfirmableOp::Delete => self.before_delete,
            ConfirmableOp::PermanentDelete => self.before_permanent_delete,
        }
    }

    /// 転送の向きから種別を選んで [`before`](Self::before) を引く。
    ///
    /// 呼び出し側が `if is_move { .. } else { .. }` を書かずに済むようにする——同じ分岐を
    /// 転送の合流点（`submit_transfer`）と確認文言の組み立てで 2 度書くと、片方だけ
    /// 取り残される。
    pub fn before_transfer(&self, is_move: bool) -> bool {
        self.before(if is_move {
            ConfirmableOp::Move
        } else {
            ConfirmableOp::Copy
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfirmationsConfig;

    /// 設定が無いときは現行挙動——削除だけ確認し、マーク無しはカーソル行を対象にする。
    ///
    /// **既定そのものを固定する**。ここが崩れると、設定を触っていない利用者の削除が無確認に
    /// なる（あるいはコピーが毎回止まる）。
    #[test]
    fn an_absent_section_is_the_current_behaviour() {
        let policy = ConfirmationPolicy::from_config(&AppConfig::default());
        assert!(!policy.before(ConfirmableOp::Copy));
        assert!(!policy.before(ConfirmableOp::Move));
        assert!(policy.before(ConfirmableOp::Delete));
        assert!(policy.before(ConfirmableOp::PermanentDelete));
        assert_eq!(policy.unmarked, UnmarkedAction::Operate);
        assert!(!policy.asks_transfer_destination());
        assert_eq!(policy, ConfirmationPolicy::default());
    }

    /// 種別ごとに**独立して**効く。1 つのフィールドを 2 つの種別が読んでいると、
    /// 「コピーだけ確認する」設定が移動まで止める。
    #[test]
    fn each_operation_reads_its_own_field() {
        for op in ConfirmableOp::ALL {
            let flipped = !op.default_enabled();
            let section = ConfirmationsConfig {
                before_copy: (*op == ConfirmableOp::Copy).then_some(flipped),
                before_move: (*op == ConfirmableOp::Move).then_some(flipped),
                before_delete: (*op == ConfirmableOp::Delete).then_some(flipped),
                before_permanent_delete: (*op == ConfirmableOp::PermanentDelete).then_some(flipped),
                unmarked_action: None,
                ask_transfer_destination: None,
            };
            let config = AppConfig {
                confirmations: Some(section),
                ..Default::default()
            };
            let policy = ConfirmationPolicy::from_config(&config);
            for other in ConfirmableOp::ALL {
                let expected = if other == op {
                    flipped
                } else {
                    other.default_enabled()
                };
                assert_eq!(
                    policy.before(*other),
                    expected,
                    "{op:?} を変えたら {other:?}"
                );
            }
        }
    }

    /// `is_move` の写像。転送の合流点はこれ 1 本で種別を選ぶ。
    #[test]
    fn transfer_direction_picks_its_own_toggle() {
        let config = AppConfig {
            confirmations: Some(ConfirmationsConfig {
                before_copy: Some(true),
                before_move: Some(false),
                before_delete: None,
                before_permanent_delete: None,
                unmarked_action: None,
                ask_transfer_destination: None,
            }),
            ..Default::default()
        };
        let policy = ConfirmationPolicy::from_config(&config);
        assert!(policy.before_transfer(false), "コピー");
        assert!(!policy.before_transfer(true), "移動");
    }

    /// 宛先の確認（#1403）は**訊かれない限りオフ**で、`before_*` とは独立に読む。
    ///
    /// 未設定で真になると、設定を触っていない利用者の `C` が毎回ダイアログで止まる。
    /// `before_copy` と同じフィールドを読んでいると、「コピー前に確認する」を入れただけで
    /// 宛先入力まで出る。
    #[test]
    fn the_destination_prompt_is_off_unless_asked() {
        let with = |value: Option<bool>| {
            ConfirmationPolicy::from_config(&AppConfig {
                confirmations: Some(ConfirmationsConfig {
                    before_copy: Some(true),
                    before_move: Some(true),
                    ask_transfer_destination: value,
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        assert!(!with(None).asks_transfer_destination(), "未設定");
        assert!(!with(Some(false)).asks_transfer_destination(), "明示オフ");
        assert!(with(Some(true)).asks_transfer_destination(), "明示オン");
        assert!(
            with(None).before_transfer(false),
            "対照: before_copy は入っている"
        );
    }

    /// 綴りの往復。保存した値がそのまま読み戻る。
    #[test]
    fn the_unmarked_action_spelling_round_trips() {
        for action in [
            UnmarkedAction::Operate,
            UnmarkedAction::Mark,
            UnmarkedAction::Nothing,
        ] {
            assert_eq!(
                UnmarkedAction::from_config_str(Some(action.as_config_str())),
                action
            );
        }
    }

    /// 未設定・未知の綴り・空白は既定（現行挙動）へ倒れる。**誤記で操作キーが死なない**。
    #[test]
    fn unknown_unmarked_spellings_fall_back_to_the_current_behaviour() {
        for value in [None, Some(""), Some("bogus"), Some("Mark"), Some("no")] {
            assert_eq!(
                UnmarkedAction::from_config_str(value),
                UnmarkedAction::Operate,
                "{value:?}"
            );
        }
        // 前後の空白は許す（他の設定と同じく `trim` してから引く）。
        assert_eq!(
            UnmarkedAction::from_config_str(Some("  mark  ")),
            UnmarkedAction::Mark
        );
    }
}
