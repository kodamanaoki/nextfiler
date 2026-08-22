//! 転送（コピー / 移動）後のアクセス権（ACL）の扱い（#1583）。
//!
//! NextFiler の既定は Windows の既定そのままで、セキュリティ記述子には触らない（#1476 で
//! 実測し `local_filesystem/acl_tests.rs` に固定してある）。その既定は**両方向に事故を持つ**——
//! コピーは継承の遮断が外れて私的フォルダーが公開され、同一ボリュームの移動は明示 ACE と遮断が
//! そのまま運ばれて共有側の権限が付いてこない。ここはその 2 つを利用者が選んで打ち消せるように
//! するための、**設定値と FS への指示の型**だけを持つ。実際に DACL を書くのは FS の実装
//! （[`WritableFileSystem::adjust_transfer_acl`]）で、アクセス権を持たない FS は何もしない。
//!
//! [`WritableFileSystem::adjust_transfer_acl`]:
//!     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl

use std::path::PathBuf;

/// `[file_operations] copy_acl` の綴り。宛先の継承だけを付ける＝Windows の既定（現行挙動）。
pub const COPY_ACL_INHERIT: &str = "inherit";
/// `[file_operations] copy_acl` の綴り。コピー元の明示 ACE と遮断を持ち込む。
pub const COPY_ACL_PRESERVE: &str = "preserve";
/// `[file_operations] move_acl` の綴り。運ばれてきた明示 ACE と遮断を保つ＝Windows の既定（現行挙動）。
pub const MOVE_ACL_KEEP: &str = "keep";
/// `[file_operations] move_acl` の綴り。遮断を解除し明示 ACE を落として移動先の継承へ揃える。
pub const MOVE_ACL_REINHERIT: &str = "reinherit";

/// 転送後に宛先のアクセス権へ加える調整（#1583）。
///
/// 前向きの 2 つ（[`PreserveFromSource`](Self::PreserveFromSource) /
/// [`ReinheritAtDest`](Self::ReinheritAtDest)）はそれぞれコピー / 移動の設定から決まり、
/// [`Restore`](Self::Restore) は**移動の Undo だけ**が使う——移動は同じオブジェクトを付け替える
/// 操作なので、調整した権限は逆操作で戻ってこない。前向きのときに取ったスナップショットを
/// 戻し転送のジョブへ載せ、同じ 1 本の経路で書き戻す（調整のための別経路を作らない）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum AclAction {
    /// 何もしない＝OS の既定のまま。設定が既定値のときと、アクセス権を持たない FS のときの値。
    #[default]
    SystemDefault,
    /// コピー元の明示（非継承）ACE と継承の遮断を、コピー先へ持ち込む。
    PreserveFromSource,
    /// 継承の遮断を解除し、明示（非継承）ACE を落として移動先の継承へ揃える。
    ReinheritAtDest,
    /// 記録しておいたアクセス権を書き戻す（移動の Undo）。
    Restore(Vec<AclSnapshot>),
}

impl AclAction {
    /// 何もしないか。**空の [`Restore`](Self::Restore) もここに入る**——調整した項目が 1 件も
    /// 無かった移動を戻すときに、書き戻す材料が空のまま FS を呼ぶ意味はない。
    pub fn is_noop(&self) -> bool {
        match self {
            Self::SystemDefault => true,
            Self::Restore(snapshots) => snapshots.is_empty(),
            Self::PreserveFromSource | Self::ReinheritAtDest => false,
        }
    }
}

/// 調整する前のアクセス権のスナップショット（#1583）。
///
/// [`acl`](Self::acl) は **FS だけが解釈する不透明な値**で、ローカル FS では「継承していない
/// ACE だけを集めた DACL」の生バイト列が入る。継承 ACE を含めないのは、書き戻す先で親から
/// 降ってくるぶんを二重に持たせないため——含めると、戻した先で継承 ACE が明示 ACE に化けて
/// 親の権限変更が届かなくなる。
///
/// `u8` ではなく `u32` の列なのは、Win32 の `ACL` が DWORD 境界に置かれている必要があるため
/// （`Vec<u8>` の確保はバイト境界しか約束しない）。ACL 全体も個々の ACE も 4 の倍数の大きさを
/// 持つので、端数は出ない。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AclSnapshot {
    /// 書き戻す先のパス。前向きの転送では**出所**（＝移動を戻したときに項目が着地する場所）。
    pub path: PathBuf,
    /// 継承していない ACE だけの DACL。空（`AceCount == 0`）でも「明示 ACE が 1 つも無かった」
    /// という情報なので、省略せずに持つ。
    pub acl: Vec<u32>,
    /// スナップショットを取った時点で継承を遮断していたか（`SE_DACL_PROTECTED`）。
    pub protected: bool,
}

/// コピー / 複製先のアクセス権の選択肢（`[file_operations] copy_acl`）。
///
/// 綴り・表示・調整内容を**この 1 つの型から導く**。設定ダイアログのコンボは並び順ではなく
/// この型で分岐し、保存値は [`as_config_str`](Self::as_config_str) が書く——並び順と綴りを
/// 別々に持つと、選択肢を 1 つ挟んだ瞬間に別の設定が保存される（#1344 / #1374 と同じ形）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CopyAclChoice {
    /// コピー先フォルダーからの継承だけ＝Windows の既定（現行挙動）。
    #[default]
    Inherit,
    /// コピー元の明示 ACE と継承の遮断を持ち込む。
    Preserve,
}

impl CopyAclChoice {
    /// 設定ファイルへ書く綴り。
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Inherit => COPY_ACL_INHERIT,
            Self::Preserve => COPY_ACL_PRESERVE,
        }
    }

    /// 設定ファイルの値から解く。未設定と**未知の綴りは既定へ倒す**（#1421 と同じ規約）。
    /// 設定ファイルは手書きできるので、打ち間違いが「知らないうちに権限を書き換える」側へ
    /// 倒れてはいけない。
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value {
            Some(COPY_ACL_PRESERVE) => Self::Preserve,
            _ => Self::Inherit,
        }
    }

    /// 転送後に加える調整。
    pub fn action(self) -> AclAction {
        match self {
            Self::Inherit => AclAction::SystemDefault,
            Self::Preserve => AclAction::PreserveFromSource,
        }
    }
}

/// 移動先のアクセス権の選択肢（`[file_operations] move_acl`）。規約は [`CopyAclChoice`] と同じ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MoveAclChoice {
    /// 運ばれてきた明示 ACE と遮断をそのまま＝Windows の既定（現行挙動）。
    #[default]
    Keep,
    /// 遮断を解除し、明示 ACE を落として移動先の継承へ揃える。
    Reinherit,
}

impl MoveAclChoice {
    /// 設定ファイルへ書く綴り。
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Keep => MOVE_ACL_KEEP,
            Self::Reinherit => MOVE_ACL_REINHERIT,
        }
    }

    /// 設定ファイルの値から解く。規約は [`CopyAclChoice::from_config_str`] と同じ。
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value {
            Some(MOVE_ACL_REINHERIT) => Self::Reinherit,
            _ => Self::Keep,
        }
    }

    /// 転送後に加える調整。
    pub fn action(self) -> AclAction {
        match self {
            Self::Keep => AclAction::SystemDefault,
            Self::Reinherit => AclAction::ReinheritAtDest,
        }
    }
}

/// `[file_operations] copy_acl` の値を [`AclAction`] へ解く。
pub fn copy_acl_action(value: Option<&str>) -> AclAction {
    CopyAclChoice::from_config_str(value).action()
}

/// `[file_operations] move_acl` の値を [`AclAction`] へ解く。
pub fn move_acl_action(value: Option<&str>) -> AclAction {
    MoveAclChoice::from_config_str(value).action()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_acl_reads_only_the_documented_spelling() {
        assert_eq!(
            copy_acl_action(Some(COPY_ACL_PRESERVE)),
            AclAction::PreserveFromSource
        );
        assert_eq!(
            copy_acl_action(Some(COPY_ACL_INHERIT)),
            AclAction::SystemDefault
        );
        // 未設定・未知の綴り・大文字違いはすべて既定（現行挙動）へ倒す。
        assert_eq!(copy_acl_action(None), AclAction::SystemDefault);
        assert_eq!(copy_acl_action(Some("Preserve")), AclAction::SystemDefault);
        assert_eq!(copy_acl_action(Some("reinherit")), AclAction::SystemDefault);
    }

    #[test]
    fn move_acl_reads_only_the_documented_spelling() {
        assert_eq!(
            move_acl_action(Some(MOVE_ACL_REINHERIT)),
            AclAction::ReinheritAtDest
        );
        assert_eq!(
            move_acl_action(Some(MOVE_ACL_KEEP)),
            AclAction::SystemDefault
        );
        assert_eq!(move_acl_action(None), AclAction::SystemDefault);
        assert_eq!(move_acl_action(Some("Reinherit")), AclAction::SystemDefault);
        assert_eq!(move_acl_action(Some("preserve")), AclAction::SystemDefault);
    }

    #[test]
    fn an_empty_restore_is_a_noop() {
        assert!(AclAction::SystemDefault.is_noop());
        assert!(AclAction::Restore(Vec::new()).is_noop());
        assert!(
            !AclAction::Restore(vec![AclSnapshot {
                path: PathBuf::from("C:\\a"),
                acl: Vec::new(),
                protected: true,
            }])
            .is_noop()
        );
        assert!(!AclAction::PreserveFromSource.is_noop());
        assert!(!AclAction::ReinheritAtDest.is_noop());
    }

    /// 選択肢の型と設定の綴りが 1 対 1 で往復する。**綴りを型と別に持つと、選択肢を挟んだ
    /// 瞬間に別の設定が保存される**（#1344 と同じ形）。
    #[test]
    fn choices_round_trip_through_the_config_spelling() {
        for choice in [CopyAclChoice::Inherit, CopyAclChoice::Preserve] {
            assert_eq!(
                CopyAclChoice::from_config_str(Some(choice.as_config_str())),
                choice
            );
        }
        for choice in [MoveAclChoice::Keep, MoveAclChoice::Reinherit] {
            assert_eq!(
                MoveAclChoice::from_config_str(Some(choice.as_config_str())),
                choice
            );
        }
        // 既定は現行挙動（何もしない）側。
        assert_eq!(CopyAclChoice::default(), CopyAclChoice::Inherit);
        assert_eq!(MoveAclChoice::default(), MoveAclChoice::Keep);
        assert!(CopyAclChoice::default().action().is_noop());
        assert!(MoveAclChoice::default().action().is_noop());
    }
}
