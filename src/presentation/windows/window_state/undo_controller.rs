//! Undo/Redo コマンドスタック基盤（Issue #541 / T5-1）。
//!
//! 設計方針: **すべてのファイル操作を統一履歴 (`undo_stack`) に記録**し、そのうち
//! **逆操作が定義済みのエントリだけ Undo 可能**とする。これにより、今後 reverse 実装を
//! 増やすだけで Undo 可能範囲を拡張でき、スタック構造を作り直す必要がない。
//!
//! Phase 1 では Rename / Create(dir/file/duplicate) / Delete のみ reverse を実装する。
//! Copy/Move/Compress/Extract/属性/timestamp は記録のみ（`OperationRecord::Opaque`）で
//! `undo_action()` が `None` を返すため、現状は Undo 対象にならない（データを壊さない）。
//!
//! クラウド FS は本 Issue ではスコープ外のため、可逆性をごみ箱能力
//! (`ShellActionFileSystem`) の有無で判定し、ローカル FS のみ Undo 可能にする。

use super::OpLabel;
use super::WindowState;
use crate::application::batch_rename::BatchRenameUndo;
use crate::application::job_manager::file_op;
use crate::application::job_manager::{JobId, JobManager, TransferUndoInfo};
use crate::application::tag_follow::{self, TagFollowPlan, TagKeyChange};
use crate::domain::FileSystem;
use crate::domain::file_system::{
    DescendedPlacement, FileTimestamps, TransferSource, is_same_filesystem,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::FocusedPane;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub mod selective;

/// `Create` レコードが「どの前向き操作で生成されたか」を保持し、Redo（再適用）に使う。
/// Undo（取り消し）はいずれも `created` の削除（ごみ箱送り）で共通。
#[derive(Clone)]
pub enum CreateKind {
    /// `create_dir(parent, name)` で再生成。
    ///
    /// **親を控えるのは [`File`](Self::File) と同じ理由**（#1855）。`created.parent()` で
    /// 割り戻す形だと、名前に区切りを持てる FS（Google Drive は `/` と `\` を許す）で親が
    /// 実在しない場所になる。
    Dir { parent: PathBuf },
    /// `create_file(parent, name)` で再生成。
    File { parent: PathBuf },
    /// シェルの「新規作成」テンプレート（#884）から再生成。
    ///
    /// [`File`](Self::File) と分けるのは **Redo のため**。あちらの再生成は空ファイルの作成なので、
    /// 混ぜると `.zip`（`Data`）や Office のひな形（`FileName`）が Undo → Redo で 0 バイトに
    /// 化ける。テンプレートは値（レジストリ由来のバイト列かひな形パス）なので記録に持てる。
    FromTemplate {
        parent: PathBuf,
        template: crate::domain::shell_new::ShellNewTemplate,
    },
}

/// 複製 1 件の実績（#1427）。Undo は `created` を消し、Redo は `item` を再投入する。
///
/// `created` を再合成せずジョブの報告（`TransferUndoInfo`）から持つのは、**実際に作れた分だけ**
/// を記録するため。複数選択の複製は 1 件ずつ独立に成否が決まるので、投入した一覧をそのまま
/// 積むと、失敗した項目の生成物を Undo が消しに行く（#1079 / #935 と同じ「実績で確定する」型）。
#[derive(Clone)]
pub struct DuplicateRecordItem {
    /// 何をどんな名前で複製したか。Redo はこれをそのまま前向きジョブへ戻す。
    pub item: crate::application::job_manager::DuplicateItem,
    /// 生成物（FS 境界形）。Undo が消しに行く対象。
    pub created: PathBuf,
}

/// リンク作成 1 件の実績（#1342 / #2369）。Undo は `link` を消し、Redo は `target` への
/// リンクを `link` の名前で作り直す。
///
/// `identity` は作成直後に控えた同一性。Undo のジョブ（`UndoLinksJob`）が消す前に今の項目と
/// 照合し、別の項目に入れ替わっていたもの・照会できないものを消さない。巻き戻しで残ったか
/// 確かめられなかったリンク（#2369）も控えがあれば記録に載るので、Undo 時の照合が唯一の
/// 安全弁になる。`None`（作成直後の照会が失敗した通常のリンク）は従来どおり照合せずに消す。
#[derive(Clone, Debug, PartialEq)]
pub struct LinkRecordItem {
    /// リンク先（出所）。
    pub target: PathBuf,
    /// 作ったリンク（FS 境界形）。
    pub link: PathBuf,
    pub identity: Option<crate::domain::link::LinkIdentity>,
}

/// 属性一括変更（#939）の 1 項目。旧値 = Undo、新値 = Redo に使う。ジョブへは
/// `old ^ new`（この操作が変えたビット）を mask として渡し、そのビットだけ戻す／付け直す
/// （#1464）。mask の外は適用時点の実際の属性が残る。
#[derive(Clone)]
pub struct AttrChangeItem {
    pub path: PathBuf,
    pub old_attributes: u32,
    pub new_attributes: u32,
}

impl AttrChangeItem {
    /// Undo 用のジョブ entry `(パス, 値, mask)`: 変えたビットだけ旧値へ戻す。
    pub fn undo_entry(&self) -> (PathBuf, u32, u32) {
        (
            self.path.clone(),
            self.old_attributes,
            self.old_attributes ^ self.new_attributes,
        )
    }

    /// Redo 用のジョブ entry `(パス, 値, mask)`: 変えたビットだけ新値へ付け直す。
    pub fn redo_entry(&self) -> (PathBuf, u32, u32) {
        (
            self.path.clone(),
            self.new_attributes,
            self.old_attributes ^ self.new_attributes,
        )
    }
}

/// タイムスタンプ一括変更（#939）の 1 項目。`new` は変更する種別のみ `Some`、`old` は同じ種別の
/// 変更前の値を `Some` で保持する。変更しなかった種別は両者とも `None`（ジョブが据え置く）。
#[derive(Clone)]
pub struct TimestampChangeItem {
    pub path: PathBuf,
    /// 表示名（#2672）。失敗通知の項目名に使う。クラウドのフラット ID パスでは `file_name` が ID。
    pub name: String,
    pub old: FileTimestamps,
    pub new: FileTimestamps,
}

impl TimestampChangeItem {
    /// **変更した種別すべてに旧値があるか**（#1621）。無ければこの項目は元へ戻せない。
    ///
    /// Undo は `old` を絶対値で書き戻すので、`new` が `Some` の種別に `old` が無いと、その種別は
    /// 「据え置き」になる。3 種とも欠ければ `update_timestamps(None, None, None)` ＝**成功扱いの
    /// no-op**（ローカルは `SetFileTime` に NULL を 3 つ、Google Drive は `if let Some(mtime)` に
    /// 入らず `Ok(())`）。エラーも失敗も出ないまま履歴だけが 1 段進み、利用者からは「取り消した」
    /// ように見えて値は戻らない。
    ///
    /// 旧値が欠ける経路は実在する。`read_timestamps` を実装しているのはローカル FS だけなので、
    /// `TimestampSupport::ModifiedOnly` の Google Drive では `capture_old_timestamps` の
    /// フォールバック `item.last_modified` が唯一の供給元で、`modifiedTime` を返さない項目
    /// （`DriveFile` の同フィールドは `serde(default)` の `Option`）では `None` のまま記録される。
    /// ローカルでも `read_timestamps` は「取得できない種別のみ `None`」を返す契約なので、
    /// 作成/アクセス日時で同じ形になりうる。
    pub fn old_covers_changes(&self) -> bool {
        [
            (self.new.created, self.old.created),
            (self.new.modified, self.old.modified),
            (self.new.accessed, self.old.accessed),
        ]
        .iter()
        .all(|(new, old)| new.is_none() || old.is_some())
    }
}

/// 削除で仮想ごみ箱（#1434）へ退避した分の記録。
#[derive(Clone)]
pub struct VirtualTrashRecord {
    /// 退避先（ローカル）の FS。取り消す時点の設定からは引かない（切ったあとでも戻せるように）。
    pub local_fs: Arc<dyn FileSystem>,
    /// `(元パス, 退避先のローカルパス)`。元パスは投入した綴りのまま（`paths` と突き合う）。
    pub items: Vec<(PathBuf, PathBuf)>,
}

/// 前向きの移動の後始末（#2029）で消えた出所フォルダー。`path` は消える前の境界パス、
/// `rel_dir` は `src_parent` からの階層 `[top_name] + sub_dirs`——Undo の戻し転送が
/// `ensure_dest_subdir` で作り直すときの相対セグメント列と同じ形。読み手は移動の Undo の
/// タグ付け替え（#2784）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedDir {
    pub path: PathBuf,
    pub rel_dir: Vec<String>,
}

/// すべてのファイル操作を記録する統一履歴レコード。
///
/// `undo_action`/`redo_action` 相当の逆操作・再適用は [`UndoController`] が種別ごとに
/// JobManager へ投入する。`is_undoable` が `false` のレコードは記録されるだけで Undo されない。
#[derive(Clone)]
pub enum OperationRecord {
    /// リネーム。Undo = `new_path` を `old_name` へ戻す。Redo = `old_path` を `new_name` へ。
    Rename {
        fs: Arc<dyn FileSystem>,
        old_path: PathBuf,
        old_name: String,
        new_path: PathBuf,
        new_name: String,
    },
    /// 生成（create_dir / create_file / duplicate）。Undo = `created` を削除（ごみ箱）。
    /// Redo = `kind` に応じて元の前向き操作を再実行する。
    Create {
        fs: Arc<dyn FileSystem>,
        created: PathBuf,
        name: String,
        kind: CreateKind,
    },
    /// 削除（ごみ箱送り）。Undo = `trash_paths`（ごみ箱内パス）へ `restore_items` で復元。
    /// シェルを持たなくてもサーバー側ごみ箱を ID のまま戻せる FS（Google Drive, #2712）は
    /// `restore_trashed` で戻す（[`restores_deleted_items`]）。
    /// Redo = 元 `paths` を再度ごみ箱送り。`trash_paths` は削除時に捕捉したごみ箱内シェルパスで、
    /// 空（捕捉漏れ／恒久削除／戻せないクラウド）のときは Undo 不可（記録のみ。#563）。
    ///
    /// 仮想ごみ箱（#1434）へ退避した項目は `virtual_trash` が持つ。Undo は退避先から戻す
    /// （`trash_paths` が同時にあれば同じジョブでシェルの復元もする）。`paths` / `names` は両方の
    /// 材料を合わせた「実際に消えた分」。
    Delete {
        fs: Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        trash_paths: Vec<PathBuf>,
        virtual_trash: Option<VirtualTrashRecord>,
    },
    /// 同一 FS・上書きなしのコピー（#560）。`items` はトップレベルの `(src, dest)` 対。
    /// Undo = 生成した `dest` 群をごみ箱送り。Redo = `src` 群を `dest_dir` へ再コピー。
    Copy {
        src_fs: Arc<dyn FileSystem>,
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        items: Vec<(PathBuf, PathBuf)>,
        /// 項目ごとの配置（#1645 / #1479）。規約は [`PendingTransfer::placements`] と同じ
        /// （キーは出所パス）。
        placements: ItemPlacements,
        /// 前回の前向き／やり直しで配下が着地した場所（#2781 / 旧 #2779）。キーはトップレベル
        /// 項目の出所 `src`（`TransferUndoInfo::descendant_items` と同じ規約）。MEGA へ作り直した
        /// 配下のタグを Redo で付け替える材料。ストリーミング転送でしか埋まらない。
        descendant_landings:
            HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
        /// 出所での表示名（#2789）。規約は [`PendingTransfer::src_names`] と同じ（キーは出所パス）。
        src_names: HashMap<PathBuf, String>,
    },
    /// 上書きなしの移動。`src_parent` は出所ディレクトリ（投入時に捕捉した Undo の戻し先）。
    /// Undo = `dest` 群を `src_parent` へ move（元の場所へ戻す）。Redo = `src` 群を `dest_dir` へ。
    /// 降下集約（#1984）を含む move では、戻し先の階層と名前まで `undo_placements` が持つ（#2030）。
    /// 同一 FS（ローカル, #560）と FS 跨ぎ（ローカル⇔クラウド双方向／別アカウント間, #542）の双方を
    /// 表す。`request_move_items` が `is_same_filesystem` でネイティブ／戻し転送を自動選択する。
    Move {
        src_fs: Arc<dyn FileSystem>,
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        items: Vec<(PathBuf, PathBuf)>,
        src_parent: PathBuf,
        /// 項目ごとの**前向きの**配置（#1645 / #1479）。規約は [`PendingTransfer::placements`]
        /// と同じ（キーは出所パス）。Redo が使う。
        placements: ItemPlacements,
        /// 項目ごとの**戻し先**の配置（#2030）。**キーは宛先パス**で、値は「`src_parent` から
        /// 元の親までのセグメント列」と「元の名前」。空 ＝ 従来の戻し方（`src_parent` の直下へ
        /// 宛先で名乗っていた名前のまま）。
        ///
        /// [`placements`](Self::Move::placements) で兼ねられない——あちらは**前向きの**配置を
        /// 出所パスで引く別物で、降下集約（#1984）では「宛先に着いた畳んだ名前」しか語らない。
        /// 埋まるのは降下した move だけで、そのときは
        /// [`build_transfer_record`] が両向きを `items` から導き、**導けなければ非可逆**へ倒す。
        undo_placements: ItemPlacements,
        /// 転送時にアクセス権を調整した項目の、**調整前**のアクセス権（#1583）。設定が既定
        /// （現行挙動）なら空。
        ///
        /// 移動は同じオブジェクトの付け替えなので、**戻し転送だけでは権限が戻らない**——
        /// 取り消したはずの操作が「私的フォルダーの遮断が外れたまま」を残す。Undo はこれを
        /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore) として戻し転送の
        /// ジョブへ渡し、着地した項目へ書き戻す。[`Copy`](Self::Copy) が同じものを持たないのは、
        /// あちらの Undo が宛先ごとごみ箱へ送るから（調整も一緒に消える）。
        acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
        /// 元の移動が出所を消す前に照合したか（#2621）。**Redo はこれに従う**——設定から
        /// 解き直すと、宛先入力ダイアログでその 1 回だけ付けた検証が外れ、同じ移動のやり直しが
        /// 照合なしで出所を消す（PR#2623 レビュー P2）。Undo の戻し転送は常に照合しない。
        verify: bool,
        /// 出所での表示名（#2789）。規約は [`PendingTransfer::src_names`] と同じ（キーは出所パス）。
        src_names: HashMap<PathBuf, String>,
        /// 前向きの移動の後始末（#2029）で消えた出所フォルダー（#2784）。前向きの記録だけが
        /// 埋め、Undo/Redo で作り直す記録・分割はそのまま引き継ぐ。読み手は移動の Undo の
        /// タグ付け替え。
        removed_dirs: Vec<RemovedDir>,
    },
    /// 複製（#1087 / #1427）。**1 回の複製操作 = 1 レコード**で、複数選択なら実際に作れた
    /// 全件を持つ。Undo = 生成物群をごみ箱送り。Redo = `items` を同じ名前で作り直す。
    ///
    /// [`Create`](Self::Create) と分けるのは、生成物が複数になりうるから。`Create` は生成物を
    /// 1 つしか持てず、単一複製の頃はそれで足りていた（`CreateKind::Duplicate`）。件数ぶんの
    /// `Create` を積む形にはしない——1 回の操作が `Z` を N 回要求するのは、一括リネーム
    /// （[`BatchRename`](Self::BatchRename)）や一括属性変更が「1 バッチ = 1 操作」を選んだのと
    /// 同じ理由で不誠実になる。
    Duplicate {
        fs: Arc<dyn FileSystem>,
        /// 複製先フォルダーは `items` の各 `item.dest_dir` が項目ごとに持つ（#2261）。Redo の
        /// 投入先もそこから引く。
        items: Vec<DuplicateRecordItem>,
    },
    /// 一括フォルダー作成（#1365）。**1 回の一括作成 = 1 レコード**。Undo = `created_roots`
    /// （各項目で最初に新規になった段）だけをごみ箱へ送る——既存だった中間・葉は消さない。
    /// Redo = `entries` を同じ `parent` へ `request_create_dirs` で投げ直す（既存の段は
    /// スキップされる）。
    CreateDirs {
        fs: Arc<dyn FileSystem>,
        /// 作成先の親（FS 境界形）。Redo の投入先。
        parent: PathBuf,
        /// 投入した項目（親からのセグメント列）。Redo で再投入する。
        entries: Vec<Vec<String>>,
        /// 実際に新規に作った根のパス。Undo の対象。
        created_roots: Vec<PathBuf>,
        /// `entries` と同順・同数。各項目が属する根（`created_roots` のどれか）。何も作らな
        /// かった項目は `None`。Undo の部分失敗で項目を送れた根／残った根へ振り分けるのに使う
        /// （#2492）。根はシェルの実パスで、昇格の作り直し（#2344）で入力の綴りと別名になりうる
        /// ので、入力から引き直さずジョブが辿った根との対応をそのまま持つ。
        entry_roots: Vec<Option<PathBuf>>,
    },
    /// ファイル一括作成（#2678）。**1 回の一括作成 = 1 レコード**で、`created` は実際に作れた
    /// ファイルだけ（ジョブの実績から確定する）。Undo = `created` をごみ箱へ送る。Redo = 同じ
    /// 名前（`created` の末尾名）で同じ `parent` へ `template` から作り直す。
    ///
    /// [`Create`](Self::Create) の `FromTemplate` を件数ぶん積まないのは、[`Duplicate`](Self::Duplicate)
    /// と同じ理由（1 回の操作が `Z` を N 回要求するのは不誠実）。名前は呼び出し側が確定させて
    /// 渡し、ジョブは採番し直さない（既存と重なった項目は失敗になる）ので、記録の名前がそのまま
    /// やり直しの名前になる。ローカル宛先限定。
    CreateFiles {
        fs: Arc<dyn FileSystem>,
        /// 作成先のフォルダー。Redo の投入先。
        parent: PathBuf,
        /// 作った中身（空ファイルは `NullFile` のテンプレート）。Redo が同じ中身で作り直す。
        template: crate::domain::shell_new::ShellNewTemplate,
        /// 実際に作ったファイル。Undo の対象。
        created: Vec<PathBuf>,
    },
    /// ショートカット（`.lnk`）作成（#590）。`items` は `(リンク先, 生成した .lnk)` の対。
    /// Undo = 生成した `.lnk` 群をごみ箱送り。Redo = `items` から再生成。ローカル宛先限定。
    Shortcut {
        fs: Arc<dyn FileSystem>,
        items: Vec<(PathBuf, PathBuf)>,
    },
    /// リンク（シンボリックリンク / ハードリンク / ジャンクション）作成（#1342）。
    ///
    /// Undo = 生成したリンク群を、控えと照合してからごみ箱送り（#2369。reparse point の
    /// ごみ箱送りはリンク自体だけを消す——`reparse_point_tests`）。照会できなかった項目は
    /// 消さずにこの記録へ残る（`split_history_outcome`）。Redo = `items` の名前で同じ
    /// `dest_dir` へ作り直す（`dest_name` に記録した名前を載せる）。ローカル宛先限定。
    Link {
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        mode: crate::domain::link::LinkMode,
        items: Vec<LinkRecordItem>,
        /// 同じ操作で既存の項目を上書きして作ったリンクの名前（#2380）。上書きは元に戻せない
        /// ので Undo では消さず（`items` に入れない）、件数を Undo 時にトーストで知らせる。
        /// Redo は `items` だけを作り直し、この名前は新しい記録へ引き継ぐ。
        overwritten: Vec<String>,
    },
    /// 一括リネーム（#935, 親 #43）。**1 バッチ = 1 操作**として、実行した全リネームを
    /// `undo` に保持する。Undo = 各項目を `new_path → old_name` へ逆順で戻す。
    /// Redo = `old_path → new_name` を前向き順で再適用する。いずれも
    /// [`BatchRenameUndo::to_undo_plan`] / [`to_redo_plan`] でプラン化し、前向きと同じ
    /// `request_batch_rename` へ投入する（専用ジョブを増やさない）。
    ///
    /// [`to_redo_plan`]: BatchRenameUndo::to_redo_plan
    BatchRename {
        fs: Arc<dyn FileSystem>,
        undo: BatchRenameUndo,
    },
    /// 属性一括変更（#939）。**1 ダイアログ適用 = 1 操作**。Undo = 各項目を `old_attributes` へ、
    /// Redo = `new_attributes` へ絶対値設定する。属性ビットを持つのはローカル FS のみ。逆適用は
    /// 削除を伴わない絶対値設定なので、部分失敗しても未変更項目への再設定は無害（冪等的）。
    SetAttributes {
        fs: Arc<dyn FileSystem>,
        items: Vec<AttrChangeItem>,
    },
    /// タイムスタンプ一括変更（#939）。**1 ダイアログ適用 = 1 操作**。Undo = 各項目を `old`
    /// （変更した種別の旧値）へ、Redo = `new` へ設定する。変更しなかった種別は据え置く。
    UpdateTimestamps {
        fs: Arc<dyn FileSystem>,
        items: Vec<TimestampChangeItem>,
    },
    /// 画像ファイルの回転（#2016）。**1 回の回転操作 = 1 操作**で、`items` は実際に無劣化で回せた
    /// ファイルだけ（ジョブの実績から確定する）。Undo = 同じ項目を `turn` の逆向きへ回す。
    /// Redo = `turn` の向きへ回し直す。どちらも無劣化だけで回す——無劣化の回転の逆は無劣化
    /// （右回転は高さ、左回転は幅が MCU の倍数という条件が、回した後の寸法でちょうど入れ替わる）
    /// なので、元の画素へ戻る。再エンコードで回した分は画質が戻らないので、ここには載せない
    /// （`Opaque` として記録だけ積む）。
    RotateImages {
        fs: Arc<dyn FileSystem>,
        items: Vec<PathBuf>,
        turn: crate::application::image_rotate::QuarterTurn,
    },
    /// 記録のみ（現状 Undo 不可）。種別は `op_type` で保持し将来の reverse 実装で拡張する。
    Opaque { op_type: usize },
}

impl OperationRecord {
    /// このレコードが現在 Undo 可能か。
    ///
    /// Phase 1 では安全側に倒し、操作対象 FS がごみ箱（`ShellActionFileSystem`）を
    /// 持つ＝ローカル FS の場合のみ可逆とする。これにより Undo の削除（create/duplicate の
    /// 逆操作）が常にごみ箱送りになり、クラウド FS の永続削除を Undo 経由で引き起こさない。
    pub fn is_undoable(&self) -> bool {
        match self {
            // 改名は元の名前を `String` で戻すので、`String` で表せない名前（未対サロゲート,
            // #1563）は正確に戻せない。一覧の表示名は U+FFFD に落ちていて、そのまま戻すと
            // 別の名前を黙って作る（#2376）。[`restorable_name`] 参照。
            OperationRecord::Rename { fs, old_path, .. } => {
                fs.as_shell_actionable().is_some() && restorable_name(old_path)
            }
            OperationRecord::Create { fs, .. }
            | OperationRecord::Shortcut { fs, .. }
            | OperationRecord::Link { fs, .. } => fs.as_shell_actionable().is_some(),
            // 一括リネーム（#935）は単一 Rename と同じ可逆条件（ローカル FS 限定・元の名前を
            // 正確に戻せる）。1 バッチ = 1 操作なので、1 件でも戻せない名前があれば全体を不可とする
            // ——一部だけ戻すと、利用者が見た「1 回の操作」が半端に残る。加えて、戻す対象が
            // 1 件も無い（全件失敗等で実績が空）なら Undo しても意味が無いため不可とする。
            OperationRecord::BatchRename { fs, undo } => {
                !undo.is_empty()
                    && fs.as_shell_actionable().is_some()
                    && undo.entries.iter().all(|e| restorable_name(&e.old_path))
            }
            // 複製（#1427）は `Create` と同じ可逆条件（生成物のごみ箱送りなのでローカル FS 限定）。
            // 加えて実績が空なら消す対象が無いので不可（一括リネームと同じ扱い）。
            OperationRecord::Duplicate { fs, items, .. } => {
                !items.is_empty() && fs.as_shell_actionable().is_some()
            }
            // 一括フォルダー作成（#1365）は `Duplicate` と同じ可逆条件（根のごみ箱送りなので
            // ローカル FS 限定・実績が空なら不可）。
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            } => !created_roots.is_empty() && fs.as_shell_actionable().is_some(),
            // ファイル一括作成（#2678）も同じ（生成物のごみ箱送り・実績が空なら不可）。
            OperationRecord::CreateFiles { fs, created, .. } => {
                !created.is_empty() && fs.as_shell_actionable().is_some()
            }
            // Delete の Undo（ごみ箱からの復元）は、削除時に捕捉したごみ箱内パス（`trash_paths`）
            // へ `restore_items`（undelete verb）を実行する（#563）。捕捉できた（＝ごみ箱送りに
            // 成功した）かつ復元能力を持つ FS（ローカル、またはサーバー側ごみ箱を戻せる Google Drive。
            // #2712）のときのみ可逆。捕捉漏れ／恒久削除／サーバー側ごみ箱を戻せる FS を除くクラウドは
            // `trash_paths` が空になり Undo 不可（記録のみ・厳密逆順は維持）。
            //
            // 仮想ごみ箱（#1434）へ退避した分があれば、それだけで可逆（戻しは退避先からの転送で、
            // 元の FS にごみ箱能力は要らない）。
            OperationRecord::Delete {
                fs,
                trash_paths,
                virtual_trash,
                ..
            } => virtual_trash.is_some() || (!trash_paths.is_empty() && restores_deleted_items(fs)),
            // Copy/Move は可逆条件を満たしたときのみ構築されるため常に Undo 可能（#560）。
            OperationRecord::Copy { .. } | OperationRecord::Move { .. } => true,
            // 属性/タイムスタンプ一括変更（#939）は旧値を絶対値で書き戻すだけで削除を伴わない
            // （ごみ箱能力は不要）。
            //
            // 属性は**旧値が必ず実測値**なので、対象が 1 件でもあれば可逆（#1621）。ダイアログへ
            // 到達できるのは `supports_attribute_change()` が真＝ローカル FS（とローカル基底の
            // 検索 FS）だけで、`old_attributes` の供給元は `FindFirstFileW` の `dwFileAttributes`。
            // 全属性を落としても `FILE_ATTRIBUTE_NORMAL`（0x80）が立ち 0 にはならない
            // （`local_filesystem::tests::enumerated_attributes_are_never_zero` で固定）。仮に 0 でも
            // `SetFileAttributes(0)` は「全属性クリア」という実変更で、タイムスタンプ側のような
            // 黙った no-op にはならない。ビット集合に「空」を表す値が無いのは、逆に言えば
            // 欠測を書き戻す形が作れないということ。
            OperationRecord::SetAttributes { items, .. } => !items.is_empty(),
            // 画像の回転（#2016）は回し直すだけで削除を伴わないが、書き戻しは実ファイルへの
            // `ReplaceFileW` なのでローカル FS 限定（前向きと同じ）。実績が空なら不可。
            OperationRecord::RotateImages { fs, items, .. } => {
                !items.is_empty() && fs.as_shell_actionable().is_some()
            }
            // タイムスタンプは旧値が欠けうる（[`TimestampChangeItem::old_covers_changes`]）ので、
            // **全項目**が変更した種別の旧値を持つときだけ可逆とする（#1621）。1 件でも欠けたら
            // 操作ごと Undo 不可＝`Z` は「取り消せません」と返す。欠けた項目だけ落として部分的に
            // 戻すと、黙って一部を残す点で no-op と同じ不誠実になる（#541 の「統一履歴に全記録・
            // 可逆なものだけ Undo」に倣い、記録は残したまま可逆性だけ落とす）。
            OperationRecord::UpdateTimestamps { items, .. } => {
                !items.is_empty() && items.iter().all(TimestampChangeItem::old_covers_changes)
            }
            OperationRecord::Opaque { .. } => false,
        }
    }
}

/// 改名前の名前 `old_path` の末尾を、改名の Undo で**正確に**戻せるか（#2376）。
///
/// 改名 API（`request_rename` / `rename_batch`）は名前を `String` で受けるので、`String` で
/// 表せない名前——未対サロゲートを含む NTFS の名前（#1563）——は戻せない。記録の `old_name` は
/// 一覧の表示名で、そこでは U+FFFD に落ちている。それを `RestoreName`（構文の検証だけ, #2366）で
/// 戻すと、元の名前ではなく `a\u{FFFD}b.txt` という**別の名前を黙って作る**。
///
/// 判定は `old_name` ではなく `old_path` で行う。パスは列挙の UTF-16 から組まれていて実名を
/// 失っていない（`old_name` を見ても U+FFFD が元から名前にあったのかと区別できない）。末尾を
/// 持たないパスは対象外として真——ローカルの改名対象には無く、他の FS は元から Undo できない。
fn restorable_name(old_path: &Path) -> bool {
    old_path
        .file_name()
        .is_none_or(|name| name.to_str().is_some())
}

/// copy/move 投入時に保持し、完了通知の `TransferUndoInfo`（実宛先）と突き合わせて
/// Copy/Move レコードを確定するための文脈（#560）。
/// 項目ごとの**置き場所と名前**（#1645 / #1479 / #2030）。空 ＝ 従来の転送（宛先直下・出所の
/// 名前のまま）で、片方だけ埋まることもある（集中複写は名前だけ畳み、サブフォルダーを切らない）。
///
/// **どちらの向きで引くかは持ち主が決める。** 前向きの配置
/// （[`PendingTransfer::placements`] / [`OperationRecord::Move::placements`]）は**出所パス**で、
/// 戻し先の配置（[`OperationRecord::Move::undo_placements`]）は**宛先パス**で引く。同じ形を
/// 2 つの向きに使うので、キーが何かは必ず持ち主の側に書く。
///
/// [`OperationRecord::Move::placements`]: OperationRecord::Move
/// [`OperationRecord::Move::undo_placements`]: OperationRecord::Move
#[derive(Clone, Default)]
pub struct ItemPlacements {
    /// 宛先の下に切るサブフォルダーのセグメント列（[`TransferSource::rel_dir`]）。宛先直下へ
    /// 置く項目は載せない。
    pub rel_dirs: HashMap<PathBuf, Vec<String>>,
    /// 宛先で名乗る名前（[`TransferSource::dest_name`]）。出所の名前のまま置く項目は載せない。
    pub dest_names: HashMap<PathBuf, String>,
}

impl ItemPlacements {
    /// `keys` に載る項目の配置だけを残す（移動の記録を分けるとき, #2496）。キーの向きは持ち主
    /// が決める（前向きなら出所、戻し先なら宛先）。
    fn only(&self, keys: &std::collections::HashSet<&Path>) -> Self {
        Self {
            rel_dirs: self
                .rel_dirs
                .iter()
                .filter(|(k, _)| keys.contains(k.as_path()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            dest_names: self
                .dest_names
                .iter()
                .filter(|(k, _)| keys.contains(k.as_path()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    /// 転送へ渡す項目列から前向きの配置を写す（#1645 / #1479）。
    fn of_sources(sources: &[TransferSource]) -> Self {
        Self {
            rel_dirs: sources
                .iter()
                .filter(|s| !s.rel_dir.is_empty())
                .map(|s| (s.path.clone(), s.rel_dir.clone()))
                .collect(),
            dest_names: sources
                .iter()
                .filter_map(|s| s.dest_name.clone().map(|name| (s.path.clone(), name)))
                .collect(),
        }
    }

    /// 1 件も配置を持たないか（＝従来の平坦な転送）。
    pub fn is_empty(&self) -> bool {
        self.rel_dirs.is_empty() && self.dest_names.is_empty()
    }
}

pub struct PendingTransfer {
    pub is_move: bool,
    /// 出所 FS。`None` は出所が**複数の FS にまたがる**（合成一覧からの転送, #1644）ことを
    /// 表し、その転送は非可逆（`Opaque`）として記録される。代表 1 つを載せると、逆操作が
    /// 別 FS のパスをその FS へ投げることになる（#1545 の事故形）ので、材料そのものを持たせない。
    pub src_fs: Option<Arc<dyn FileSystem>>,
    pub dest_fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// コピー元ディレクトリ（FS 境界形）。move の Undo の戻し先に使う（#542）。投入時の
    /// アクティブペインの現在パスを捕捉したもの。`src.parent()` 由来だと ID ベース FS（GD,
    /// `gdrive://{id}`）で親フォルダーを導けず cloud→local の復元が壊れるため、実ディレクトリを保持する。
    /// `None` は戻し先を一意に定められない（外部ドロップ #588 で CF_HDROP が複数の親を含む）こと
    /// を表し、その move は非可逆（`Opaque`）として記録される。
    pub src_dir: Option<PathBuf>,
    /// 項目ごとの配置（#1645 / #1479）。**キーは出所パス**。
    ///
    /// Redo は記録から前向き転送を組み直すので、ここが無いと `dest_dir` だけが渡り、
    /// **Redo だけが黙って平坦化する**（別フォルダーの同名ファイルが 1 つの宛先で衝突する
    /// ＝この機能が防ぐはずのもの）。
    pub placements: ItemPlacements,
    /// 降下集約（#1984）の指示を含む転送か。引き上げ（#1439）も含む。**保持フィルターの
    /// マスク（#2229）も同じ扱い**——展開すると項目が `src_dir` の直下ではなく階層の奥に
    /// 居るようになる点は降下集約と同じなので、`descend` の有無だけでなく `mask` の有無も見る。
    ///
    /// move の Undo は**項目ごとの戻し先**を要する（#2030）——降下した転送の項目は
    /// `src_dir` の直下ではなく階層の奥に居て、宛先では畳んだ名前を名乗っているため。印を
    /// 投入時から持ち回るのは、記録側（[`build_transfer_record`]）が「戻し先を導けなければ
    /// 非可逆」を**降下した転送にだけ**課すため。全 move に課すと、パスの包含関係を持たない
    /// フラット id のクラウド（`gdrive://{id}`）では**普通の** move まで非可逆へ落ちる。
    pub descended: bool,
    /// この転送が実際に使った照合の有無（#2621）。移動の記録へ写し、Redo がそれに従う
    /// （[`OperationRecord::Move`] の `verify`）。設定ではなく**この 1 回の実効値**——宛先入力
    /// ダイアログでその回だけ付けた検証を、やり直しで落とさないため。
    pub verify: bool,
    /// 項目ごとの**出所での表示名**（#2789。[`TransferSource::name`]）。**キーは出所パス**。
    ///
    /// Undo / Redo の進捗と取り消し履歴の対象に出す名前の材料。境界パスの末尾が ID になる FS
    /// （Google Drive / Box のフラット ID、MEGA のハンドル）では、記録した `(出所, 宛先)` から
    /// 名前を導けない。[`Delete`](OperationRecord::Delete) の `names` と同じく投入時の名前を残す。
    /// ローカルの項目も載るが、表示はパスの末尾を優先する（[`path_name`]）ので使われない——FS で
    /// 分けずに一律に写している。
    pub src_names: HashMap<PathBuf, String>,
}

impl PendingTransfer {
    /// ジョブへ渡すのと**同じ項目列**から文脈を組む。
    ///
    /// 出所 FS（`src_fs`）・配置（`placements`）・降下の印（`descended`）はいずれも項目列から
    /// 導かれる値なので、呼び出し側に組み立てさせない——**同じ材料から 2 度導く形にすると、
    /// 片方だけ更新し忘れる**。実際、配置を投入側で組む形にしていた間は、そこを空にしても全
    /// テストが緑のままだった（#1645）。
    pub fn from_sources(
        is_move: bool,
        sources: &[TransferSource],
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        src_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            is_move,
            src_fs: single_source_fs(sources),
            dest_fs,
            dest_dir,
            src_dir,
            placements: ItemPlacements::of_sources(sources),
            descended: sources
                .iter()
                .any(|s| s.descend.is_some() || s.subtree.is_some()),
            verify: false,
            src_names: sources
                .iter()
                .filter(|s| !s.name.is_empty())
                .map(|s| (s.path.clone(), s.name.clone()))
                .collect(),
        }
    }

    /// この転送が実際に使う照合の有無を載せる（#2621。[`verify`](Self::verify)）。
    pub fn with_verify(mut self, verify: bool) -> Self {
        self.verify = verify;
        self
    }
}

/// 全項目が同一 FS のときだけその FS を返す（#1644 / #1757）。空・複数 FS では `None`。
///
/// move の Undo は「戻し先 FS へ戻し転送する」形なので、出所が割れている転送には
/// 逆操作の材料が無い。代表 1 つを選ぶと別 FS のパスをその FS へ投げることになるため、
/// **選ばない**ことを型で表す。削除の Undo（`restore_items`）/ Redo（再削除）も同じ。
fn single_source_fs(sources: &[TransferSource]) -> Option<Arc<dyn FileSystem>> {
    let first = sources.first()?;
    sources
        .iter()
        .all(|s| is_same_filesystem(s.fs.as_ref(), first.fs.as_ref()))
        .then(|| first.fs.clone())
}

/// delete 投入時に保持し、完了通知の `TransferUndoInfo`（捕捉したごみ箱内パス）と突き合わせて
/// Delete レコードを確定するための文脈（#563）。元 `paths`/`names` は Redo の再削除・進捗表示に使う。
pub struct PendingDelete {
    /// 対象 FS。`None` は削除が**複数の FS にまたがる**（横断集約一覧からの削除, #1757）ことを
    /// 表し、その削除は非可逆（`Opaque`）として記録される。
    ///
    /// 代表 1 つを載せると、Redo（再削除）が別 FS のパスをその FS へ投げることになる
    /// （#1545 の事故形）。Undo（`restore_items`）も同じで、戻し先 FS は 1 つに定まらない。
    /// [`PendingTransfer::src_fs`] と同型——**逆操作の材料そのものを持たせない**。
    pub fs: Option<Arc<dyn FileSystem>>,
    pub paths: Vec<PathBuf>,
    pub names: Vec<String>,
}

impl PendingDelete {
    /// ジョブへ渡すのと**同じ項目列**から文脈を組む（#1757）。
    ///
    /// 対象 FS も paths/names も項目列から導かれる値なので、呼び出し側に組み立てさせない
    /// ——**同じ材料から 2 度導く形にすると、片方だけ更新し忘れる**（#1645 の
    /// [`PendingTransfer::from_sources`] と同じ理由）。
    pub fn from_sources(sources: &[TransferSource]) -> Self {
        Self {
            fs: single_source_fs(sources),
            paths: sources.iter().map(|s| s.path.clone()).collect(),
            names: sources.iter().map(|s| s.name.clone()).collect(),
        }
    }
}

/// 新規ファイル作成の投入時に保持し、完了通知の `TransferUndoInfo`（実際に作られたパス）と
/// 突き合わせて `Create` レコードを確定するための文脈（#1079）。
///
/// 一意名の解決がワーカースレッドへ移ったため、投入時点では生成パスも名前も分からない。
/// #541 の要件「Undo が生成物を特定できる」は、**FS が返した実パス**を完了時に受け取ることで
/// 満たす（合成した `dir.join(name)` より正確で、id 系クラウドでも有効なパスになる）。
pub struct PendingCreateFile {
    pub fs: Arc<dyn FileSystem>,
    /// 生成先ディレクトリ（FS 境界形）。Redo の再作成に使う。
    pub parent: PathBuf,
    /// 投入時に渡した基底名（`New File`）。実パスから表示名を導けないとき（id 系クラウド）の
    /// フォールバックに使う。
    pub base_name: String,
}

/// 複製の投入時に保持し、完了通知の `TransferUndoInfo`（実際に作れた `(複製元, 生成物)` の対）と
/// 突き合わせて `Duplicate` レコードを確定するための文脈（#1427）。
///
/// 投入した一覧をそのまま記録にしないのは、複数選択の複製が**1 件ずつ独立に成否を持つ**から。
/// 異常名の項目が 1 つ混ざっていても他は作られるので、投入時に確定させると Undo が存在しない
/// パスを消しに行き、`Z` は「対象がありません」で 1 段だけ進む。
pub struct PendingDuplicate {
    pub fs: Arc<dyn FileSystem>,
    /// 投入した項目。実績と `source` で突き合わせる。複製先は各項目の `dest_dir` が持つ
    /// （#2261）。
    pub items: Vec<crate::application::job_manager::DuplicateItem>,
}

/// 一括フォルダー作成の投入時に保持し、完了時の実績（`TransferUndoInfo.items` の
/// `(親, 作った根)` の対）と突き合わせて `CreateDirs` レコードを確定するための文脈（#1365）。
pub struct PendingCreateDirs {
    pub fs: Arc<dyn FileSystem>,
    pub parent: PathBuf,
    pub entries: Vec<Vec<String>>,
}

/// `PendingCreateDirs` と実績から `CreateDirs` レコードを確定する（#1365）。実績が空
/// （1 つも新規に作っていない）なら `None`——空のレコードを積むと `Z` が「取り消せません」で
/// 1 段消費し、その手前の操作へ届かなくなる。
fn build_create_dirs_record(
    pc: PendingCreateDirs,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let (created_roots, entry_roots) =
        create_dirs_facts(&pc.parent, &pc.entries, undo_info.as_ref());
    if created_roots.is_empty() {
        return None;
    }
    Some(OperationRecord::CreateDirs {
        fs: pc.fs,
        parent: pc.parent,
        entries: pc.entries,
        created_roots,
        entry_roots,
    })
}

/// 一括作成の実績（`items` = `(項目のキー, その項目が属する根)`）から、`(created_roots,
/// entry_roots)` を作る（#2492）。`created_roots` は実績の根を出現順に重複除去したもの、
/// `entry_roots` は `entries` の各項目をキー（`create_dirs_entry_key`）で実績から引いたもの
/// （実績に無い＝何も作らなかった項目は `None`）。
fn create_dirs_facts(
    parent: &Path,
    entries: &[Vec<String>],
    info: Option<&TransferUndoInfo>,
) -> (Vec<PathBuf>, Vec<Option<PathBuf>>) {
    let items: &[(PathBuf, PathBuf)] = info.map(|i| i.items.as_slice()).unwrap_or(&[]);
    let mut created_roots: Vec<PathBuf> = Vec::new();
    for (_, root) in items {
        if !created_roots.contains(root) {
            created_roots.push(root.clone());
        }
    }
    let entry_roots = entries
        .iter()
        .map(|segments| {
            let key = crate::application::job_manager::create_dirs_entry_key(parent, segments);
            items
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, root)| root.clone())
        })
        .collect();
    (created_roots, entry_roots)
}

/// 失敗したテンプレートからの作成（`Create` の `FromTemplate`。#884）が、作りかけの生成物を残したか。
/// ジョブは後始末の削除まで失敗したときだけ、その宛先を実績へ載せる（`CreateFromTemplateJob`）。
fn left_template_behind(record: &OperationRecord, info: Option<&TransferUndoInfo>) -> bool {
    let OperationRecord::Create {
        created,
        kind: CreateKind::FromTemplate { .. },
        ..
    } = record
    else {
        return false;
    };
    info.is_some_and(|i| i.items.iter().any(|(_, c)| c == created))
}

/// ファイル一括作成（#2678）の投入時に保持し、完了時の実績（`TransferUndoInfo.items` の
/// `(作ったパス, 作ったパス)`）から `CreateFiles` レコードを確定するための文脈。
pub struct PendingCreateFiles {
    pub fs: Arc<dyn FileSystem>,
    pub parent: PathBuf,
    pub template: crate::domain::shell_new::ShellNewTemplate,
}

/// 実績から作ったファイルを取り出す（出現順）。
fn created_files(info: Option<&TransferUndoInfo>) -> Vec<PathBuf> {
    info.map(|i| i.items.iter().map(|(_, c)| c.clone()).collect())
        .unwrap_or_default()
}

/// `PendingCreateFiles` と実績から `CreateFiles` レコードを確定する（#2678）。1 件も作れて
/// いなければ `None`——空のレコードを積むと `Z` が「取り消せません」で 1 段消費する。
fn build_create_files_record(
    pc: PendingCreateFiles,
    undo_info: Option<&TransferUndoInfo>,
) -> Option<OperationRecord> {
    let created = created_files(undo_info);
    if created.is_empty() {
        return None;
    }
    Some(OperationRecord::CreateFiles {
        fs: pc.fs,
        parent: pc.parent,
        template: pc.template,
        created,
    })
}

/// ファイル一括作成の Undo / Redo が失敗で終わったときの記録の分け方（#2678）。`is_done` は
/// その生成物が今回済んだか（Undo ならごみ箱へ送れた、Redo なら作り直せた）。理由は
/// [`split_duplicate`] と同じ——全体を元のスタックへ戻すと、Undo では次の `Z` の投入前チェックが
/// 送り済みの項目で成り立たず記録ごと破棄され、Redo では作り直した分がどの記録にも載らない。
/// 一括作成はタグを動かさないので、`tag_changes` は残す側（`rest`）へ寄せる。
fn split_create_files(entry: &HistoryEntry, is_done: impl Fn(&Path) -> bool) -> HistoryOutcome {
    let OperationRecord::CreateFiles {
        fs,
        parent,
        template,
        created,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let (done, rest): (Vec<PathBuf>, Vec<PathBuf>) =
        created.iter().cloned().partition(|p| is_done(p));
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let part = |created, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::CreateFiles {
            fs: fs.clone(),
            parent: parent.clone(),
            template: template.clone(),
            created,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, Vec::new())),
        rest: Box::new(part(rest, entry.tag_changes.clone())),
    }
}

/// `PendingDuplicate` と完了時の `TransferUndoInfo` から `Duplicate` レコードを確定する（#1427）。
///
/// 実績（`undo_info.items`）は `(複製元, 生成物)` の対。**投入した項目のうち実績に現れたものだけ**
/// を記録する。1 件も作れていなければ実変更が無いので `None`（記録自体を積まない）——空の
/// レコードを積むと `Z` が「取り消せません」で 1 段消費し、その手前の操作へ届かなくなる。
///
/// 突き合わせは [`duplicate_actuals`]（`source` の出現順）。WindowState を介さない純粋ロジック。
fn build_duplicate_record(
    pd: PendingDuplicate,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let created: Vec<(PathBuf, PathBuf)> = undo_info.map(|i| i.items).unwrap_or_default();
    let actuals = duplicate_actuals(pd.items.iter(), &created);
    let items: Vec<DuplicateRecordItem> = pd
        .items
        .into_iter()
        .zip(actuals)
        .filter_map(|(item, actual)| {
            actual.map(|dest| DuplicateRecordItem {
                item,
                created: dest.clone(),
            })
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(OperationRecord::Duplicate { fs: pd.fs, items })
}

/// 複製の項目ごとに、実績（`(複製元, 生成物)` の対）のどれが当たるかを返す（項目と同順・同数。
/// 実績に現れない項目は `None`）。
///
/// キーを `source` にするのは、生成物のパスが FS 境界形の合成である一方、複製元は投入した値が
/// そのまま返ってくるため。**同じ `source` が複数回現れる**（複製数を指定した連番, #2677）ので、
/// `find` で最初の 1 件を引くと全部が 1 個目の生成物に結び付く——実績は 1 度使ったら消費し、
/// 同じ `source` の項目と実績を**出現順に**対にする。これが正しいのは、`DuplicateJob` が連番の
/// 1 つが失敗した時点でその `source` の残りを試さず、実績が項目列の先頭からの連続になるから。
/// 前向きの確定・やり直しの分割・やり直しの着地の付け替えの 3 か所がこれを引く。
fn duplicate_actuals<'a, 'i>(
    items: impl IntoIterator<Item = &'i crate::application::job_manager::DuplicateItem>,
    created: &'a [(PathBuf, PathBuf)],
) -> Vec<Option<&'a PathBuf>> {
    let mut used = vec![false; created.len()];
    items
        .into_iter()
        .map(|item| {
            let hit = created
                .iter()
                .enumerate()
                .position(|(i, (source, _))| !used[i] && *source == item.source)?;
            used[hit] = true;
            Some(&created[hit].1)
        })
        .collect()
}

/// リンク作成の投入時に保持し、完了通知の `TransferUndoInfo`（実際に作れた `(出所, 生成した
/// リンク)` の対）と突き合わせて `Link` レコードを確定するための文脈（#1342）。
pub struct PendingLink {
    pub fs: Arc<dyn FileSystem>,
    /// リンクの置き場所（FS 境界形）。Redo の投入先。
    pub dest_dir: PathBuf,
    pub mode: crate::domain::link::LinkMode,
}

/// `PendingLink` と完了時の `TransferUndoInfo` から `Link` レコードを確定する（#1342）。
///
/// **成否に関わらず**完了通知の実績（`undo_info.items`）と突き合わせ、作れた分だけの `Link` を
/// 積む。`undo_info` が無い、または実績が空なら記録しない（実変更が無いので履歴に載せる理由が
/// ない）。上書きは戻せないので、置き換えて作ったリンク（`links.overwritten`）は `items` から
/// 外して名前だけを `overwritten` に持つ（#2380）。残り（新規に作った分・巻き戻しで残った分）は
/// 消せば戻るので `Link` に載せる。残りが空なら `Opaque`。判定は `overwrote` ではなく
/// `links.overwritten` だけで行う——このジョブ自身の作ったリンクを同名の後の項目が置き換えた
/// ときは `overwrote` が立つが、失ったのは自分のリンクだけで戻せる（`CreateLinksJob` はそれを
/// `overwritten` に積まない）。同じパスが 2 回載ったら後の出所と控えで 1 項目に畳む。
///
/// 各項目には作成直後の控え（`links.identities`。#2369）を添える。Redo の完了もここで作り
/// 直す（`rebuild_redo_record`）——作り直したリンクは別の項目なので、古い控えのままだと次の
/// Undo の照合が必ず外れ、リンクを消せなくなる。
fn build_link_record(
    pl: PendingLink,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let mut undo_info = undo_info?;
    if undo_info.items.is_empty() {
        return None;
    }
    let opaque = || {
        Some(OperationRecord::Opaque {
            op_type: crate::application::job_manager::file_op::CREATE_LINKS,
        })
    };
    let overwritten_paths: std::collections::HashSet<PathBuf> =
        undo_info.links.overwritten.iter().cloned().collect();
    let identities = &mut undo_info.links.identities;
    let mut items = Vec::new();
    let mut overwritten = Vec::new();
    for (target, link) in undo_info.items {
        if overwritten_paths.contains(&link) {
            // 同じ名前を同じジョブで 2 度置き換えると（同名の出所を 2 つ選んだ）実績に同じ
            // パスが 2 回載る。残っているリンクは 1 つなので、件数は名前で 1 つに数える。
            let name = link
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if !overwritten.contains(&name) {
                overwritten.push(name);
            }
        } else {
            // 同じパスが 2 回載るのは、このジョブ自身の作ったリンクを後の同名の項目が置き換えた
            // ときと、巻き戻しで残したとき。そこにあるのは後のリンクなので、1 項目に畳んで後の
            // 出所を残す（Redo が作り直すのも今あるリンク）。控えは `identities` だけから取る
            // ——ジョブは後のリンクの控え（取れなければ無し）で上書きしているので、先の項目の
            // 控えを引き継ぐと、今あるリンクと照合が外れて Undo が消さない（PR#2400 P2）。
            // 先の項目が取り出した控えは今あるリンクのものなので、それは引き継ぐ。
            let identity = identities.remove(&link).or_else(|| {
                items
                    .iter()
                    .find(|i: &&LinkRecordItem| i.link == link)
                    .and_then(|i| i.identity)
            });
            items.retain(|i: &LinkRecordItem| i.link != link);
            items.push(LinkRecordItem {
                identity,
                target,
                link,
            });
        }
    }
    if items.is_empty() {
        return opaque();
    }
    Some(OperationRecord::Link {
        fs: pl.fs,
        dest_dir: pl.dest_dir,
        mode: pl.mode,
        items,
        overwritten,
    })
}

/// `PendingCreateFile` と完了時の `TransferUndoInfo` から `Create` レコードを確定する（#1079）。
///
/// `undo_info.items` はジョブが載せた `(親ディレクトリ, 生成物の実パス)` の 1 対。実績が
/// 取れなければ（ジョブが古い実装／通知が欠けた等）生成物を特定できないので、`Opaque` として
/// 記録するにとどめる——**記録自体は落とさない**。落とすと履歴に穴が空き、次の `Z` が 1 つ前の
/// 操作を取り消してしまう（厳密逆順の破れ）。
///
/// `name` は Redo（`request_create_file`）でしか読まれず、Redo は `is_undoable()` を通った
/// ローカル FS でしか起きない。そこでは実パスの `file_name()` が正確なので、それを第一候補に
/// し、取れないときだけ基底名へ落とす。WindowState を介さない純粋ロジック。
fn build_create_file_record(
    pc: PendingCreateFile,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    let Some(created) = undo_info.and_then(|i| i.items.into_iter().next().map(|(_, dest)| dest))
    else {
        return OperationRecord::Opaque {
            op_type: crate::application::job_manager::file_op::CREATE_FILE,
        };
    };
    let name = created
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or(pc.base_name);
    OperationRecord::Create {
        fs: pc.fs,
        created,
        name,
        kind: CreateKind::File { parent: pc.parent },
    }
}

/// 一括リネーム投入時に保持し、完了通知の `TransferUndoInfo`（実際に改名できた対）と
/// 突き合わせて `BatchRename` レコードを確定するための文脈（#935）。
///
/// `undo` は投入時のプランから作った「全件成功すればこうなる」リスト。完了時に実績と
/// 突き合わせて成功分だけへ絞る。表示名（`old_name` / `new_name`）はこちらが持つものを使い、
/// 実績側のパスから作り直さない（ID ベース FS で実名を失わないため）。
pub struct PendingBatchRename {
    pub fs: Arc<dyn FileSystem>,
    pub undo: BatchRenameUndo,
}

/// 属性/タイムスタンプ一括変更の前向きレコードを、完了通知が返した「実際に適用できたパス」だけへ
/// 絞り込む（#939）。
///
/// `undo_info.items` は適用に成功したパスの集合（対象が 1 パスなので `(p, p)` 対で運ばれる）。
/// 全件成功なら投入時のリストと一致し、途中キャンセル・部分失敗ならその前半だけになる。成否に
/// 関わらず呼ばれ、1 件も適用できていなければ実変更が無いので `None`（記録せず古い Undo を塞がない）。
/// WindowState を介さない純粋ロジック。
fn build_bulk_change_record(
    record: OperationRecord,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let applied: std::collections::HashSet<PathBuf> = undo_info
        .map(|i| i.items.into_iter().map(|(p, _)| p).collect())
        .unwrap_or_default();
    match record {
        OperationRecord::SetAttributes { fs, items } => {
            let items: Vec<AttrChangeItem> = items
                .into_iter()
                .filter(|i| applied.contains(&i.path))
                .collect();
            if items.is_empty() {
                None
            } else {
                Some(OperationRecord::SetAttributes { fs, items })
            }
        }
        OperationRecord::UpdateTimestamps { fs, items } => {
            let items: Vec<TimestampChangeItem> = items
                .into_iter()
                .filter(|i| applied.contains(&i.path))
                .collect();
            if items.is_empty() {
                None
            } else {
                Some(OperationRecord::UpdateTimestamps { fs, items })
            }
        }
        // 画像の回転（#2016）: 実際に回せたファイルだけ（無劣化で回せず触らなかった・対象外の
        // 形式・失敗は実績に載らない）。
        OperationRecord::RotateImages { fs, items, turn } => {
            let items: Vec<PathBuf> = items.into_iter().filter(|p| applied.contains(p)).collect();
            if items.is_empty() {
                None
            } else {
                Some(OperationRecord::RotateImages { fs, items, turn })
            }
        }
        // 投入側で一括変更レコードと対にしているため他種別は来ない。念のため素通しする。
        other => Some(other),
    }
}

/// `PendingBatchRename` と完了時の `TransferUndoInfo` から `BatchRename` レコードを確定する（#935）。
///
/// `undo_info.items` は実際に rename が成功した `(旧パス, 新パス)` 対。全件成功なら投入時の
/// リストと一致し、途中キャンセル・部分失敗ならその前半だけになる。1 件も成功していなければ
/// `None` を返し、記録せず古い Undo を塞がない。WindowState を介さない純粋ロジック。
fn build_batch_rename_record(
    pending: PendingBatchRename,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let info = undo_info?;
    if info.items.is_empty() {
        return None;
    }
    // 突き合わせは旧パスで行う。同一バッチ内に同じ旧パスは現れず（`get_selected_items` が
    // 一覧の各インデックスから 1 件ずつ組む）、両辺とも同じ `RenamePlan` のエントリのクローンなので
    // 値が完全一致する。
    //
    // 新パスは**実績の側を採る**（#2353）。投入時のエントリは計画値で、プランの後に他プロセスが
    // 同名を作るとシェルは衝突回避で `a (2).txt` を付ける——計画上の `a.txt` のまま積むと、次の
    // Undo が衝突相手の `a.txt` を改名する。実宛先を返さない FS では実績の新パスは計画値と同じ。
    let actual = actual_index(&info);
    let entries: Vec<_> = pending
        .undo
        .entries
        .into_iter()
        .filter_map(|mut e| {
            let new = actual.get(e.old_path.as_path())?;
            if **new != e.new_path {
                e.new_name = name_of(new, std::mem::take(&mut e.new_name));
                e.new_path = (*new).clone();
            }
            Some(e)
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    Some(OperationRecord::BatchRename {
        fs: pending.fs,
        undo: BatchRenameUndo { entries },
    })
}

/// 一括リネームの項目ごとのタグ変更件数（`(旧パス, 件数)`、実績順）を、確定した `entries` の
/// 区切りにする（#2358）。
///
/// **並べ替えはしない。** 件数は `tag_changes` の連続区間を指すので、件数だけを並べ替えても
/// 変更列は実績順のままで、区間が別の項目を指してしまう。区間が正しいのは「実績の順 ==
/// `entries` の順」のとき（どちらもプラン順: 実績は `apply_plan` がプラン順へ揃え、`entries` は
/// `plan.applicable()` から組む）だけなので、ここでは旧パスを**順に**突き合わせて前提を確かめる。
/// `entries` に無い項目は件数 0 なら読み飛ばす（変更を持たないので区間に影響しない）。順序が
/// 合わない・件数を持つのに `entries` に無い・`entries` を覆いきれない・合計が `total`
/// （`tag_changes.len()`）と合わないときは区切りとして使えないので `None`（警告を出す）。
///
/// 移動（#2496）・コピー（#2495）も同じ規則で使う。`keys` は記録の項目を実績の左（一括リネームは
/// 旧パス、移動・コピーは出所）で並べたもの。
fn align_tag_spans(keys: &[&Path], spans: &[(PathBuf, usize)], total: usize) -> Option<Vec<usize>> {
    let mut aligned = Vec::with_capacity(keys.len());
    for (old, n) in spans {
        if keys.get(aligned.len()).is_some_and(|k| *k == old.as_path()) {
            aligned.push(*n);
        } else if *n != 0 {
            log::warn!(
                "タグ変更の区切りが記録の項目順と合わないため記録しない: {}",
                old.display()
            );
            return None;
        }
    }
    if aligned.len() != keys.len() {
        log::warn!(
            "タグ変更の区切り（{} 件）が記録の項目（{} 件）を覆わないため記録しない",
            aligned.len(),
            keys.len()
        );
        return None;
    }
    let sum: usize = aligned.iter().sum();
    if sum != total {
        log::warn!("タグ変更の区切り（合計 {sum}）が変更件数（{total}）と合わないため記録しない");
        return None;
    }
    Some(aligned)
}

/// 前向きの記録へ載せるタグ変更の区切り（#2358 / #2496 / #2495）。項目ごとに分ける部分失敗を
/// 持つ記録（一括リネーム・移動・コピー）だけが持ち、それ以外と整列できないときは `None`。
fn record_tag_spans(
    record: &OperationRecord,
    spans: Option<&[(PathBuf, usize)]>,
    total: usize,
) -> Option<Vec<usize>> {
    let spans = spans?;
    let keys: Vec<&Path> = match record {
        OperationRecord::BatchRename { undo, .. } => {
            undo.entries.iter().map(|e| e.old_path.as_path()).collect()
        }
        OperationRecord::Move { items, .. } | OperationRecord::Copy { items, .. } => {
            items.iter().map(|(src, _)| src.as_path()).collect()
        }
        _ => return None,
    };
    align_tag_spans(&keys, spans, total)
}

/// 単独リネームの記録を、完了通知が運んだ**実際の宛先**で確定する（#2353）。
///
/// ローカルのリネームは衝突回避（`FOF_RENAMEONCOLLISION`）でシェルが `b (2).txt` のような別名を
/// 付けることがあり、投入時に組んだ計画上の `new_path` のまま Undo すると、衝突した**他人の
/// ファイル**を改名してしまう。`undo_info` に旧パスが `old_path` と一致する対があれば、その
/// 新パスと `file_name()` で `new_path` / `new_name` を差し替える。実宛先を運ばない FS
/// （`undo_info` が `None`、または対が無い）と `Rename` 以外は、そのまま返す。
fn build_rename_record(
    record: OperationRecord,
    undo_info: Option<&TransferUndoInfo>,
) -> OperationRecord {
    let OperationRecord::Rename {
        fs,
        old_path,
        old_name,
        new_path,
        new_name,
    } = record
    else {
        return record;
    };
    let actual = undo_info.and_then(|info| {
        info.items
            .iter()
            .find(|(old, _)| *old == old_path)
            .map(|(_, new)| new)
    });
    match actual {
        Some(actual) => OperationRecord::Rename {
            fs,
            old_path,
            old_name,
            new_name: actual
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(new_name),
            new_path: actual.clone(),
        },
        None => OperationRecord::Rename {
            fs,
            old_path,
            old_name,
            new_path,
            new_name,
        },
    }
}

/// 新規フォルダーの記録を、完了通知が運んだ**実際に作られたパス**で確定する（#2344）。
///
/// 管理者の権限が要る場所ではシェルの `NewItem` で作り直し、確認を出している間に他のプロセスが
/// 同名を作るとシェルは黙って `名前 (2)` を作る（実測）。投入時に組んだ `{親}/{名前}` のまま
/// Undo すると、その**他人のフォルダー**をごみ箱へ送る。
///
/// 差し替えるのはローカル / シェル FS（`is_undoable()` と同じ線引き）だけ。id ベースの
/// クラウドの実パスは id の連なりで、`file_name()` を名前として使えない（その記録は取り消せない
/// ので計画のままで害は無い）。実績が無ければ計画のまま。
fn build_create_dir_record(
    record: OperationRecord,
    undo_info: Option<&TransferUndoInfo>,
) -> OperationRecord {
    let OperationRecord::Create {
        fs,
        created,
        name,
        kind: kind @ CreateKind::Dir { .. },
    } = record
    else {
        return record;
    };
    let actual = undo_info
        .and_then(|info| info.items.first())
        .map(|(_, created)| created)
        .filter(|_| fs.as_shell_actionable().is_some());
    match actual {
        Some(actual) => OperationRecord::Create {
            fs,
            // 差し替えるのは名前の**最後のセグメント**だけ。名前は `2024/Q1` のように途中の
            // 階層を含みうる（Redo がこれで作り直す）ので、丸ごと `file_name()` にすると
            // Redo が親の直下に `Q1` を作る。
            name: match actual.file_name() {
                Some(leaf) => match name.rfind(['/', '\\']) {
                    Some(i) => format!("{}{}", &name[..=i], leaf.to_string_lossy()),
                    None => leaf.to_string_lossy().into_owned(),
                },
                None => name,
            },
            created: actual.clone(),
            kind,
        },
        None => OperationRecord::Create {
            fs,
            created,
            name,
            kind,
        },
    }
}

/// `PendingDelete` と完了時の `TransferUndoInfo` から Delete レコードを確定する（#563）。
///
/// **記録するのは「実際に消えた分」だけ**（#1764。`build_duplicate_record` / #1427 と同型）。
/// 2 件選んで 1 件がロックで残ったとき、全件を載せると Redo が残った側まで消しにいき、
/// 逆に何も載せないと直後の `Z` が一つ前の無関係な操作を取り消す。ごみ箱内パスを捕捉でき、
/// 復元能力を持つローカル FS のときだけ、捕捉できた項目に絞った可逆な `trash_paths` を載せる。
///
/// 材料を持たない削除（恒久削除・捕捉非対応のクラウド）は `trash_paths` を空にし、投入した
/// 全件を載せた記録のみ・Undo 不可のレコードにする（厳密逆順は維持）。**そこで実績分へ
/// 絞ってはいけない**——材料の欠如は「消えなかった」ではない（#1757）。
///
/// **「そもそも記録するか」はここでは決めない**（呼び出し側の [`UndoState::apply_completion`]
/// が成否と `changed_any` で決める）。実変更の有無はレコードの中身から導けないので、材料が
/// 空でも「消えたが材料が無い」のか「何も消えなかった」のかをここでは区別できない。
/// WindowState を介さない純粋ロジック。
///
/// **対象 FS が 1 つに定まらない削除（`fs: None`, #1757）は `Opaque` を積む。** `Delete` レコードは
/// Undo（`restore_items`）も Redo（再削除）も単一 FS へ投げる形なので、複数 FS の削除は
/// そこへ載せられない——`trash_paths` を空にした `Delete` にすると Redo が別 FS のパスを
/// 1 つの FS へ投げる（#1545 の事故形）。記録そのものは落とさない（#541 / #1758）。
/// 完了通知が「実体が 1 件でも消えた」ことを表しているか（#1757）。
///
/// **捕捉件数（`items`）では測れない。** 捕捉非対応の FS（クラウド等）は削除に成功しても
/// `delete_items` が `Ok(Vec::new())` を返すので、そのグループが消えたあと別グループで
/// 失敗すると `items` は空のまま——件数で見ると「何も起きなかった」と読める。恒久削除も
/// 同じくごみ箱内パスを持たない。判定はジョブ層が立てる
/// [`TransferUndoInfo::changed_any`] だけに乗せる（`items` は復元の材料であって、
/// 実変更があったかの印ではない）。
fn deleted_something(undo_info: &Option<TransferUndoInfo>) -> bool {
    undo_info.as_ref().is_some_and(|i| i.changed_any)
}

/// Delete の Undo の材料（`trash_paths`）を戻せる FS か。シェルのごみ箱（ローカル）か、
/// サーバー側ごみ箱を ID のまま戻せる FS（Google Drive, #2712）。
fn restores_deleted_items(fs: &Arc<dyn FileSystem>) -> bool {
    fs.as_shell_actionable().is_some()
        || fs.as_writable().is_some_and(|w| w.supports_trash_restore())
}

fn build_delete_record(pd: PendingDelete, undo_info: Option<TransferUndoInfo>) -> OperationRecord {
    // `pd.fs` を先に取り出すと以降 `pd` を借りられなくなるので、丸ごと分解しておく。
    let PendingDelete {
        fs,
        paths: submitted,
        names: submitted_names,
    } = pd;
    let Some(fs) = fs else {
        return OperationRecord::Opaque {
            op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
        };
    };
    // 復元の材料。出所 FS が 1 つ（`clean`）で、ごみ箱内パスを捕捉でき、かつ復元能力を持つ
    // FS のときだけ意味を持つ。`clean` を見るのは複数 FS を可逆にしないための二重ガード
    // （投入側の `pd.fs` と合わせて 2 か所。#1757）。
    let restorable = restores_deleted_items(&fs);
    let (captured, deleted, virtual_trash) = match undo_info {
        Some(info) => {
            let captured = if info.clean && restorable {
                info.items
            } else {
                Vec::new()
            };
            // 仮想ごみ箱（#1434）の材料は退避先の FS と対で載る。シェルの復元能力は要らない
            // （戻しは退避先からの転送）が、`clean`（出所 FS が 1 つ）は同じく要る。
            let virtual_trash = match info.virtual_trash_fs {
                Some(local) if info.clean && !info.virtual_trashed.is_empty() => {
                    Some(VirtualTrashRecord {
                        local_fs: local.0,
                        items: info.virtual_trashed,
                    })
                }
                _ => None,
            };
            (captured, info.deleted_paths, virtual_trash)
        }
        None => (Vec::new(), Vec::new(), None),
    };

    // **実績分だけを記録する**（#1764。`build_duplicate_record` / #1427 と同型）。
    //
    // `paths` / `names` も一緒に絞るのが要点。`trash_paths` だけ絞ると、Redo（再削除）が
    // **消えなかった項目まで**消しにいく——記録は「この操作が実際にしたこと」でなければ、
    // 逆向きにも同じ向きにも正しく再生できない。
    //
    // **絞る材料は 2 段ある。** 復元の鍵（`captured`）を持てるのはローカル FS と Google Drive
    // （#2712）だけだが、
    // 「どれが消えたか」（`deleted`）は捕捉非対応の FS でも分かる。鍵で絞れないときに全件へ
    // 戻すと、クラウドの部分失敗が「全部消した」という記録になる。
    //
    // 鍵は 2 種類ある（#1434）——シェルのごみ箱内パスと仮想ごみ箱の退避先。どちらかを持つ項目が
    // 「戻せる分」で、仮想ごみ箱の項目は `trash_paths` に空のパスで載る（`subset` が落とす）。
    let with_key = subset(&submitted, &submitted_names, |path| {
        captured
            .iter()
            .find(|(src, _)| src == path)
            .map(|(_, trash)| trash.clone())
            .or_else(|| {
                virtual_trash
                    .as_ref()
                    .is_some_and(|v| v.items.iter().any(|(src, _)| src == path))
                    .then(PathBuf::new)
            })
    });
    if !with_key.trash_paths.is_empty() || virtual_trash.is_some() {
        return OperationRecord::Delete {
            virtual_trash,
            fs,
            paths: with_key.paths,
            names: with_key.names,
            trash_paths: with_key.trash_paths,
        };
    }
    // 鍵は無い（恒久削除・捕捉非対応の FS・捕捉に全部失敗した）。同一性が分かる分だけ記録し、
    // それも分からなければ投入した全件へ戻す——材料の欠如は「消えなかった」ではない（#1757）。
    let named = subset(&submitted, &submitted_names, |path| {
        deleted.contains(path).then(PathBuf::new)
    });
    let (paths, names) = if named.paths.is_empty() {
        (submitted, submitted_names)
    } else {
        (named.paths, named.names)
    };
    OperationRecord::Delete {
        virtual_trash: None,
        fs,
        paths,
        names,
        trash_paths: Vec::new(),
    }
}

/// [`build_delete_record`] が投入項目を絞った結果。`trash_paths` は `paths` と同順・同数で、
/// `pick` が `None` を返した項目は 3 つとも落ちる。
struct DeleteSubset {
    paths: Vec<PathBuf>,
    names: Vec<String>,
    trash_paths: Vec<PathBuf>,
}

/// 投入項目を `pick` が拾ったものだけへ絞る。**3 つの列を同じ 1 回の走査で作る**——別々に
/// 作ると、片方を直したときにもう片方が取り残されて長さがずれる（#1727 の「対を数える」）。
fn subset(
    submitted: &[PathBuf],
    names: &[String],
    pick: impl Fn(&PathBuf) -> Option<PathBuf>,
) -> DeleteSubset {
    let mut out = DeleteSubset {
        paths: Vec::new(),
        names: Vec::new(),
        trash_paths: Vec::new(),
    };
    for (path, name) in submitted.iter().zip(names) {
        let Some(trash) = pick(path) else { continue };
        out.paths.push(path.clone());
        out.names.push(name.clone());
        if !trash.as_os_str().is_empty() {
            out.trash_paths.push(trash);
        }
    }
    out
}

/// Redo（再適用）成功後にスタックへ戻すレコードを、再実行で捕捉した `undo_info` で更新する（#563）。
///
/// Delete の Redo（再削除）はごみ箱内に**新しい `$R` パス**を作るため、元レコードの古い
/// `trash_paths` のままだと次の Undo が存在しないパスを復元しようとして失敗する。再削除で捕捉した
/// ごみ箱内パスから `trash_paths` を作り直す。
///
/// 新規ファイル作成の Redo（再作成）も同じ理由で作り直す（#1079）。一意名の解決がジョブ側へ
/// 移ったため、Undo と Redo の間にユーザーが同名ファイルを作っていると、再作成で生まれるのは
/// `New File` ではなく `New File (2)` になる。古い `created` のままだと次の Undo が**ユーザーの
/// ファイルの方**をごみ箱へ送ってしまう。
///
/// 新規フォルダー（Dir）は前向きと同じ [`build_create_dir_record`] で確定する（#2344）。
///
/// 複製（Duplicate）も前向きと同じ [`build_duplicate_record`] で確定する（#2487）。
///
/// 移動（Move）は別名に着地した項目の宛先を実績で直す（[`rebuild_move_landings`]。#2496）。
/// コピー（Copy）も同じく直す（[`rebuild_copy_landings`]。#2514）。
///
/// それ以外（テンプレート …）は宛先が変わらない、あるいは
/// そもそも実績を載せないため、そのまま返す。WindowState を介さない純粋ロジック。
fn rebuild_redo_record(
    record: OperationRecord,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    match record {
        OperationRecord::Delete {
            fs,
            paths,
            names,
            trash_paths,
            virtual_trash,
        } => {
            // 実績が無ければ（通知を載せない経路）元のレコードを保つ。作り直すと
            // `trash_paths` が空になり、まだ生きている Undo 対象を履歴から取りこぼす
            // （`Create` と同じ守り）。
            if undo_info.is_none() {
                return OperationRecord::Delete {
                    virtual_trash,
                    fs,
                    paths,
                    names,
                    trash_paths,
                };
            }
            build_delete_record(
                PendingDelete {
                    // `Delete` レコードが在ること自体が「対象 FS は 1 つ」の証（#1757）。
                    fs: Some(fs),
                    paths,
                    names,
                },
                undo_info,
            )
        }
        OperationRecord::Create {
            fs,
            created,
            name,
            kind: CreateKind::File { parent },
        } => {
            // 実績が無ければ（通知を載せない経路）元のレコードを保つ。作り直しに失敗して
            // `Opaque` へ落とすと、まだ生きている Undo 対象を履歴から取り落としてしまう。
            if undo_info.is_none() {
                return OperationRecord::Create {
                    fs,
                    created,
                    name,
                    kind: CreateKind::File { parent },
                };
            }
            build_create_file_record(
                PendingCreateFile {
                    fs,
                    parent,
                    base_name: name,
                },
                undo_info,
            )
        }
        // リネームのやり直しも衝突回避で別名になりうる（#2353）。Undo の後に利用者が元の新しい
        // 名前のファイルを作っていると、やり直しで生まれるのは `b (2).txt` で、古い `new_path`
        // のままだと次の Undo が**利用者のファイルの方**を改名する（Create と同じ理由）。
        record @ OperationRecord::Rename { .. } => build_rename_record(record, undo_info.as_ref()),
        // 新規フォルダーのやり直しも、管理者の権限が要る場所ではシェルの作り直しで `名前 (2)` に
        // なりうる（#2344。前向きと同じ確定を通す）。
        record @ OperationRecord::Create {
            kind: CreateKind::Dir { .. },
            ..
        } => build_create_dir_record(record, undo_info.as_ref()),
        // 一括作成のやり直し（#1365）は既にある段をスキップするので、新しく作った根が前回と
        // 違いうる。Undo の後に利用者が `a` を作っていると、`a\x` のやり直しの根は `a\x` で、
        // 古い根 `a` のままだと次の Undo が**利用者のフォルダーごと**ごみ箱へ送る。根は必ず
        // 今回の実績から作り直す（実績が無い＝何も作らなかったなら空＝取り消せない）。
        OperationRecord::CreateDirs {
            fs,
            parent,
            entries,
            ..
        } => {
            let (created_roots, entry_roots) =
                create_dirs_facts(&parent, &entries, undo_info.as_ref());
            OperationRecord::CreateDirs {
                created_roots,
                entry_roots,
                fs,
                parent,
                entries,
            }
        }
        // ファイル一括作成のやり直し（#2678）も、生成物は今回の実績から作り直す。名前は採番し
        // 直さないので普通は記録どおりだが、作り直せなかった項目（Undo の後に利用者が同じ名前を
        // 作った）を記録に残すと、次の Undo が**利用者のファイル**をごみ箱へ送る。実績が無ければ
        // （通知を載せない経路）元の記録を保つ。
        OperationRecord::CreateFiles {
            fs,
            parent,
            template,
            created,
        } => {
            let created = match &undo_info {
                Some(info) => created_files(Some(info)),
                None => created,
            };
            OperationRecord::CreateFiles {
                fs,
                parent,
                template,
                created,
            }
        }
        // 複製のやり直し（#2487）も前向きと同じ確定（`build_duplicate_record`）を通す。ローカルの
        // 複製は一時名からの改名に失敗すると一時名のまま完成品を返すので、記録の `created` のまま
        // だと次の Undo が**その名前を後から使った別の項目**を消しに行く。実績が無い・空なら
        // （通知を載せない経路・契約違反）元の記録を保つ（Undo 対象を取りこぼさない）。
        OperationRecord::Duplicate { fs, items } => {
            let pending = PendingDuplicate {
                fs: fs.clone(),
                items: items.iter().map(|i| i.item.clone()).collect(),
            };
            match undo_info.and_then(|info| build_duplicate_record(pending, Some(info))) {
                Some(rebuilt) => rebuilt,
                None => OperationRecord::Duplicate { fs, items },
            }
        }
        OperationRecord::BatchRename { fs, mut undo } => {
            if let Some(info) = &undo_info {
                // やり直しは `old_path -> new_name`（`to_redo_plan`）なので実績の旧パスは `old_path`。
                let actual = actual_index(info);
                for e in &mut undo.entries {
                    if let Some(actual) = actual.get(e.old_path.as_path()) {
                        e.new_name = name_of(actual, std::mem::take(&mut e.new_name));
                        e.new_path = (*actual).clone();
                    }
                }
            }
            OperationRecord::BatchRename { fs, undo }
        }
        // リンクのやり直しは新しいリンクを作るので、控え（#2369）を作り直したリンクのものへ
        // 替える。古い控えのままだと次の Undo の照合が「入れ替わった」と判定して消さない。
        // 前向きと同じ確定を通す。実績が無い・空なら（通知を載せない経路）元のレコードを保つ。
        OperationRecord::Link {
            fs,
            dest_dir,
            mode,
            items,
            overwritten,
        } => {
            let pending = PendingLink {
                fs: fs.clone(),
                dest_dir: dest_dir.clone(),
                mode,
            };
            match build_link_record(pending, undo_info) {
                // 元の記録が持っていた「上書きして作った」名前は、Redo の記録にも残す（#2380）。
                Some(OperationRecord::Link {
                    fs,
                    dest_dir,
                    mode,
                    items,
                    overwritten: redone,
                }) => {
                    let mut merged = overwritten;
                    for name in redone {
                        if !merged.contains(&name) {
                            merged.push(name);
                        }
                    }
                    OperationRecord::Link {
                        fs,
                        dest_dir,
                        mode,
                        items,
                        overwritten: merged,
                    }
                }
                Some(other) => other,
                None => OperationRecord::Link {
                    fs,
                    dest_dir,
                    mode,
                    items,
                    overwritten,
                },
            }
        }
        record @ OperationRecord::Move { .. } => match &undo_info {
            Some(info) => rebuild_move_landings(record, info, false),
            None => record,
        },
        record @ OperationRecord::Copy { .. } => match &undo_info {
            Some(info) => rebuild_copy_landings(record, info),
            None => record,
        },
        other => other,
    }
}

/// コピーのやり直しが別名に着地した項目の宛先を、実績で作り直す（#2514）。
///
/// Undo の後に利用者が宛先へ同じ名前のファイルを作っていると、やり直しは衝突回避（OS の確認で
/// ［両方残す］・無人モードの KeepBoth）で `a (2).txt` に着地する。記録の `dest` が `a.txt` の
/// ままだと、次の Undo が**利用者の `a.txt` の方**をごみ箱へ送る。
///
/// 前向きの配置の名前（`placements.dest_names`。出所キー）も着地の名前へそろえる——次の
/// やり直しがまた `a.txt` を狙って利用者のファイルと衝突しないように（[`rebuild_move_landings`]
/// と同じ理由）。大小文字だけの違いは同じ着地とみなして触らない。実績に現れない項目（降下で
/// 子を運んだ等）は記録のまま。
fn rebuild_copy_landings(record: OperationRecord, info: &TransferUndoInfo) -> OperationRecord {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        mut items,
        mut placements,
        mut descendant_landings,
        src_names,
    } = record
    else {
        return record;
    };
    let actual = actual_index(info);
    for (src, dest) in &mut items {
        let Some(at) = actual.get(src.as_path()) else {
            continue;
        };
        // 配下の着地も今回のものへ置き換える（#2781）。同じ着地の項目でも置き換える——次の Redo が
        // 古い着地から付け替えようとしないように。
        match info.descendant_items.get(src) {
            Some(landed) => {
                descendant_landings.insert(src.clone(), landed.clone());
            }
            None => {
                descendant_landings.remove(src);
            }
        }
        if crate::infrastructure::path_identity::same_path(at, dest) {
            continue;
        }
        *dest = (*at).clone();
        if let Some(name) = path_name(&dest_fs, dest) {
            placements.dest_names.insert(src.clone(), name);
        }
    }
    OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        placements,
        descendant_landings,
        src_names,
    }
}

/// Undo（戻し）が成功したレコードを、戻しの実績で作り直す（#2353）。Redo スタックへ積む前に通す。
///
/// リネームの戻しも衝突回避で別名になりうる——改名の後に利用者が元の名前のファイルを作って
/// いると、戻しで生まれるのは `a (2).txt` で、古い `old_path` のままだと次の Redo が**利用者の
/// ファイルの方**を改名する。戻しの実績は `(new_path, 実際に戻った先)` の対で届く。
/// 移動の戻し（#2496）も同じく、実績 `(dest, 実際に戻った先)` で出所を直す。
///
/// リネーム・移動以外と、実績の無い（実宛先を返さない FS の）戻しはそのまま返す。
fn rebuild_undone_record(
    record: OperationRecord,
    undo_info: Option<&TransferUndoInfo>,
) -> OperationRecord {
    let Some(info) = undo_info else {
        return record;
    };
    match record {
        OperationRecord::Rename {
            fs,
            old_path,
            old_name,
            new_path,
            new_name,
        } => {
            let (old_path, old_name) = match actual_index(info).get(new_path.as_path()) {
                Some(actual) => ((*actual).clone(), name_of(actual, old_name)),
                None => (old_path, old_name),
            };
            OperationRecord::Rename {
                fs,
                old_path,
                old_name,
                new_path,
                new_name,
            }
        }
        OperationRecord::BatchRename { fs, mut undo } => {
            // 戻しは `new_path -> old_name`（`to_undo_plan`）なので実績の旧パスは `new_path`。
            let actual = actual_index(info);
            for e in &mut undo.entries {
                if let Some(actual) = actual.get(e.new_path.as_path()) {
                    e.old_name = name_of(actual, std::mem::take(&mut e.old_name));
                    e.old_path = (*actual).clone();
                }
            }
            OperationRecord::BatchRename { fs, undo }
        }
        // 移動の戻しも衝突回避（OS の確認で［両方残す］）で別名に着地しうる（#2496）。戻し先に
        // 利用者が元の名前の項目を作っていると、戻った実体は `a (2).txt` で、古い `src` のままだと
        // 次の Redo が**利用者の `a.txt` の方**を移動する。出所を実際の着地へ直す。
        record @ OperationRecord::Move { .. } => rebuild_move_landings(record, info, true),
        other => other,
    }
}

/// 移動の戻し（`undo = true`）/ やり直しが別名に着地した項目を、実績で作り直す（#2496）。
///
/// 戻し先・宛先に利用者が同じ名前の項目を作っていると、OS の確認で［両方残す］を選んだ着地は
/// `a (2).txt` になる。記録が古いパスのままだと、次の操作が**利用者の `a.txt` の方**を動かす。
///
/// 作り直した後の記録は**実体の在りかそのもの**を語る: `items` の着いた側（戻しなら `src`、
/// やり直しなら `dest`）を着地へ直し、配置の名前も「やり直しはちょうど `dest` へ、戻しは
/// ちょうど `src` へ着く」ようにそろえる。片側だけ直すと、次の戻し・やり直しがまた元の名前を
/// 狙って利用者の項目と衝突する（そこで［置き換え］を選ぶと利用者の項目が失われる）。
///
/// 配置のキーの付け替えは**全項目ぶんを取り出してから入れ直す**。1 件ずつ付け替えると、
/// ある項目の着地（`a (2).txt`）が同じ記録の別の項目の現在のキーと同じとき、後の取り出しが
/// 先に入れた値を奪って名前が入れ替わる。
///
/// アクセス権の控え（キーは出所）も戻しの着地へ付け替える。書き戻しは着地のパスで突き合わせる
/// ので、次の戻しが着く `src` と同じパスでないと当たらない。
///
/// 名前は**パスが実名を語る側からだけ**導く（[`path_name`]）。クラウド側は着地の ID が変わる
/// だけで名前は変わらないので、ID を名前として配置へ入れない。
///
/// 大小文字だけの違い（記録は利用者が開いた `c:\work\a.txt`、シェルは実体の綴り
/// `C:\Work\a.txt` で返す）は同じ着地とみなして触らない（#2507。[`rebuild_copy_landings`] と
/// 同じ見方）。別名として扱うと、記録だけが実体の綴りへ書き換わってタグのキーとずれ、要らない
/// 配置の付け替えが毎回走る。クラウドの境界パス（末尾は大小文字を区別する ID）にも同じ比較を
/// 当てるが、新しく採番された ID が旧 ID と大小文字だけ違うことは事実上起きないので分けない。
fn rebuild_move_landings(
    record: OperationRecord,
    info: &TransferUndoInfo,
    undo: bool,
) -> OperationRecord {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        dest_dir,
        mut items,
        src_parent,
        mut placements,
        mut undo_placements,
        mut acl_snapshots,
        verify,
        mut src_names,
        removed_dirs,
    } = record
    else {
        return record;
    };
    let actual = actual_index(info);
    // (項目の番号, 記録上の着いた側, 実際の着地)
    let landed: Vec<(usize, PathBuf, PathBuf)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, (src, dest))| {
            let (sent, arrived) = if undo { (dest, src) } else { (src, dest) };
            let at = actual.get(sent.as_path())?;
            (!crate::infrastructure::path_identity::same_path(at, arrived))
                .then(|| (i, arrived.clone(), (*at).clone()))
        })
        .collect();
    let renames: Vec<(PathBuf, PathBuf)> = landed
        .iter()
        .map(|(_, from, to)| (from.clone(), to.clone()))
        .collect();
    // 着いた側をキーに持つ配置を付け替える（戻しは前向き＝出所キー、やり直しは戻し先＝宛先キー）。
    let keyed = if undo {
        &mut placements
    } else {
        &mut undo_placements
    };
    rekey_all(&mut keyed.rel_dirs, &renames);
    rekey_all(&mut keyed.dest_names, &renames);
    if undo {
        // 出所での表示名（#2789。出所キー）も戻しの着地へ付け替える。名前の値は直さない——
        // 実名を語るローカル側は表示がパスから名前を取り（`path_name`）、クラウド側は着地の ID が
        // 変わるだけで名前は変わらない。
        rekey_all(&mut src_names, &renames);
        for snapshot in &mut acl_snapshots {
            if let Some((_, to)) = renames.iter().find(|(from, _)| *from == snapshot.path) {
                snapshot.path = to.clone();
            }
        }
    }
    for (i, before, at) in landed {
        if undo {
            items[i].0 = at;
        } else {
            items[i].1 = at;
        }
        let (src, dest) = &items[i];
        let src_name = |p: &Path| path_name(&src_fs, p);
        let dest_name = |p: &Path| path_name(&dest_fs, p);
        // 着いた側から始める操作（戻しならやり直し、やり直しなら次の戻し）は、反対側の記録の
        // 名前で着かせる。反対側の名前を導けなければ、付け替えた元の配置、それも無ければ
        // 着く前の名前（利用者が元々付けていた名前）。
        // 着いた側へ向かう操作は、着地の名前で着かせる（導けなければ触らない）。
        if undo {
            let forward = dest_name(dest)
                .or_else(|| placements.dest_names.get(src).cloned())
                .or_else(|| src_name(&before));
            if let Some(name) = forward {
                placements.dest_names.insert(src.clone(), name);
            }
            if let Some(name) = src_name(src) {
                undo_placements.dest_names.insert(dest.clone(), name);
            }
        } else {
            let back = src_name(src)
                .or_else(|| undo_placements.dest_names.get(dest).cloned())
                .or_else(|| dest_name(&before));
            if let Some(name) = back {
                undo_placements.dest_names.insert(dest.clone(), name);
            }
            if let Some(name) = dest_name(dest) {
                placements.dest_names.insert(src.clone(), name);
            }
        }
    }
    OperationRecord::Move {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        src_parent,
        placements,
        undo_placements,
        acl_snapshots,
        verify,
        src_names,
        removed_dirs,
    }
}

/// Move の Redo に渡す振る舞い（#2621）。前向きの振る舞い（設定から解いたアクセス権・無人
/// モード等, #1448 / #1583）に、**照合だけは元の移動の実効値**（記録の `verify`）を重ねる。
///
/// 設定から解き直すと、宛先入力ダイアログでその 1 回だけ付けた検証が外れ、同じ移動の
/// やり直しが照合なしで出所を消す（PR#2623 レビュー P2）。
fn redo_move_behavior(
    policy: &super::file_operation_controller::TransferPolicy,
    record_verify: bool,
) -> crate::application::job_manager::TransferBehavior {
    crate::application::job_manager::TransferBehavior {
        verify: record_verify,
        ..policy.behavior(policy.move_acl.clone(), true)
    }
}

/// `path` の末尾を、その項目の**名前**として使ってよいときだけ返す（#2496）。
///
/// 名前として使えるのは、境界パスの末尾が実名を語るローカル FS だけ。Google Drive / Box の
/// 境界パスの末尾は ID で、URL 型のクラウドはパーセントエンコード済み（#2033）。それを配置の
/// `dest_name` に入れると、転送（`copy_one_item`）が実名（`item.name`）より優先して、戻った
/// ファイルの名前が ID に化ける。クラウドでは衝突が無くても、やり直しのたびに ID が変わって
/// 着地が記録と食い違うので、この経路を必ず通る。
fn path_name(fs: &Arc<dyn FileSystem>, path: &Path) -> Option<String> {
    fs.as_shell_actionable()?;
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// `map` のキーを `renames`（旧キー → 新キー）どおりに付け替える（#2496）。**全部を取り出して
/// から入れ直す**——1 件ずつだと、新キーが別の項目の旧キーと同じとき値を奪い合う。
fn rekey_all<V>(map: &mut HashMap<PathBuf, V>, renames: &[(PathBuf, PathBuf)]) {
    let taken: Vec<(PathBuf, V)> = renames
        .iter()
        .filter_map(|(from, to)| map.remove(from).map(|v| (to.clone(), v)))
        .collect();
    map.extend(taken);
}

/// Undo（`undo = true`）/ Redo の完了で**実際に当てるべき**タグの付け替え（#2353）。
///
/// 記録済みの `tag_changes` は計画どおりの着地で組まれている。リネームの戻し・やり直しが衝突回避で
/// 別名に着地したら、その項目の着地側キーを実名へ直す（[`tag_follow::retarget_landings`]。
/// 移動は [`tag_follow::retarget_move_landings`]、#2499。コピーのやり直しは
/// [`tag_follow::retarget_copy_landings`]、#2514）。当てる
/// 変更（`follow_tags`）と積み直す変更（`apply_completion`）の両方がここを通る——片方だけ直すと、
/// 次の Undo / Redo が直していない側のキーを動かす。
///
/// **移動のやり直しは、消えた出所フォルダーの付与を落とさない**（#2784）。移動の記録に載る
/// `Forgotten` は、前向きの後始末（#2029）が消したフォルダーのぶんだけ。やり直しは展開済みの
/// ファイル列を運び直すだけで後始末をしないので、戻しが作り直したフォルダーはやり直しの後も
/// 残る——落とすと実体は在るのにタグだけ消える。件数と順序は保つ（区切り `tag_spans` が変更列の
/// 連続区間を指す）ので、取り除かずに付与の空な（当てても何も変えない）変更へ置き換える。
/// 判定は種別だけで出どころを見ない——移動の記録へ別の理由で `Forgotten` を積むようにするなら、
/// ここも見直すこと。
fn history_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let changes = retargeted_history_tag_changes(entry, undo, undo_info);
    if undo || !matches!(entry.record, OperationRecord::Move { .. }) {
        return changes;
    }
    changes
        .into_iter()
        .map(|c| match c {
            TagKeyChange::Forgotten { key, .. } => TagKeyChange::Forgotten {
                key,
                tags: Vec::new(),
            },
            other => other,
        })
        .collect()
}

/// [`history_tag_changes`] の着地の付け替え。
fn retargeted_history_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let Some(info) = undo_info else {
        return entry.tag_changes.clone();
    };
    // 複製のやり直しの着地も記録と違いうる（#2487。一時名のまま完成品が返る）。写したタグは
    // 実際の着地へ当てる——記録どおりだと、その名前を後から使った別の項目にタグが付く。
    if !undo && let OperationRecord::Duplicate { items, .. } = &entry.record {
        return retarget_duplicate_landings(&entry.tag_changes, items, info);
    }
    let actual = actual_index(info);
    // 移動の戻し・やり直しも OS の衝突確認で［両方残す］を選ぶと別名に着地する（#2499）。親が
    // 変わるので改名用の付け替えは使えない。戻しは `dest` を送って `src` へ、やり直しは `src` を
    // 送って `dest` へ着く（`submit_reverse` / `submit_forward`）。
    if let OperationRecord::Move {
        items,
        removed_dirs,
        ..
    } = &entry.record
    {
        let mut landings: Vec<tag_follow::MoveLanding> = items
            .iter()
            .filter_map(|(src, dest)| {
                let (sent, planned) = if undo { (dest, src) } else { (src, dest) };
                let at = actual.get(sent.as_path())?;
                // 大小文字だけの違いは同じ着地（`rebuild_move_landings` と同じ見方。#2507）。
                (!crate::infrastructure::path_identity::same_path(at, planned)).then(|| {
                    tag_follow::MoveLanding {
                        planned: planned.clone(),
                        actual: (*at).clone(),
                    }
                })
            })
            .collect();
        // フラット ID のクラウド（#2531）・MEGA（#2764）へ戻した配下は、作り直されて ID・ハンドルが
        // 変わる。頂点の付け替えでは直らないので、ジョブが控えた配下の着地を足す。
        landings.extend(tag_follow::descendant_flat_landings(
            &entry.tag_changes,
            info.descendant_items.values().flatten(),
            !undo,
        ));
        let changes = tag_follow::retarget_move_landings(&entry.tag_changes, &landings, !undo);
        if !undo {
            return changes;
        }
        // 前向きの後始末で消えたフォルダー（#2784）。戻し転送が `src_parent` の下へ同じ階層で
        // 作り直した先（`ensured_dirs`）へ、落としたタグの戻し先を付け替える——ID 型 FS では
        // 作り直すと ID が変わる（PR#2793 レビュー P2）。
        let folders: Vec<tag_follow::MoveLanding> = removed_dirs
            .iter()
            .filter_map(|d| {
                let actual = info.ensured_dirs.get(&d.rel_dir)?;
                (actual != &d.path).then(|| tag_follow::MoveLanding {
                    planned: d.path.clone(),
                    actual: actual.clone(),
                })
            })
            .collect();
        return tag_follow::retarget_removed_folders(&changes, &folders);
    }
    // コピーのやり直しも衝突回避で別名に着地する（#2514）。写したタグは実際の着地へ当てる
    // ——記録どおりだと、計画上の宛先に居る利用者の同名ファイルにタグが付く。やり直しは `src` を
    // 送って `dest` へ着く。戻し（宛先のごみ箱送り）は着地を作らない。
    if !undo
        && let OperationRecord::Copy {
            items,
            descendant_landings,
            ..
        } = &entry.record
    {
        let mut landings: Vec<tag_follow::MoveLanding> = items
            .iter()
            .filter_map(|(src, dest)| {
                let at = actual.get(src.as_path())?;
                // 大小文字だけの違いは同じ着地（`rebuild_copy_landings` と同じ見方。移動も同じ）。
                (!crate::infrastructure::path_identity::same_path(at, dest)).then(|| {
                    tag_follow::MoveLanding {
                        planned: dest.clone(),
                        actual: (*at).clone(),
                    }
                })
            })
            .collect();
        // MEGA へ作り直した配下（#2781）。`Copied` は出発側のキーを持たないので、記録が控えた
        // 前回の着地と今回の着地を子の出所で突き合わせて、子ごとの着地にする。
        landings.extend(tag_follow::relanded_copy_descendants(
            descendant_landings,
            &info.descendant_items,
        ));
        return tag_follow::retarget_copy_landings(&entry.tag_changes, &landings);
    }
    let landing = |from: &Path, depart_name: &str, planned: &str| {
        let actual = actual
            .get(from)?
            .file_name()?
            .to_string_lossy()
            .into_owned();
        Some(tag_follow::LandingRename {
            depart_name: depart_name.to_string(),
            planned: planned.to_string(),
            actual,
        })
    };
    // 戻しは `new_path -> old_name`、やり直しは `old_path -> new_name`（`to_undo_plan` / `to_redo_plan`）。
    let renames: Vec<tag_follow::LandingRename> = match &entry.record {
        OperationRecord::Rename {
            old_path,
            old_name,
            new_path,
            new_name,
            ..
        } => if undo {
            landing(new_path, new_name, old_name)
        } else {
            landing(old_path, old_name, new_name)
        }
        .into_iter()
        .collect(),
        OperationRecord::BatchRename { undo: batch, .. } => batch
            .entries
            .iter()
            .filter_map(|e| {
                if undo {
                    landing(&e.new_path, &e.new_name, &e.old_name)
                } else {
                    landing(&e.old_path, &e.old_name, &e.new_name)
                }
            })
            .collect(),
        _ => return entry.tag_changes.clone(),
    };
    tag_follow::retarget_landings(&entry.tag_changes, &renames, !undo)
}

/// 複製 1 件の生成物 `created` の同一性キー（タグの付与の頂点）。導けない（フラット ID の
/// クラウド等）なら `None`——そのときは前向きでもタグを写していない（`TagFollowPlan::Duplicate`
/// が同じ関数で宛先キーを組む）。
fn duplicate_top_key(item: &DuplicateRecordItem, created: &Path) -> Option<String> {
    crate::application::navigator::transferred_identity_key(&item.item.dest_dir, &[], created)
}

/// 複製の項目について、記録の生成物 `created` と実績の生成物が違うものの `(計画上の頂点キー,
/// 実際の頂点キー)`（#2487）。実績に現れない項目・同じ着地・キーを導けない項目は含めない。
fn duplicate_landing_tops(
    items: &[DuplicateRecordItem],
    info: &TransferUndoInfo,
) -> Vec<(String, String)> {
    let actuals = duplicate_actuals(items.iter().map(|i| &i.item), &info.items);
    items
        .iter()
        .zip(actuals)
        .filter_map(|(i, actual)| {
            let actual = actual?;
            if *actual == i.created {
                return None;
            }
            Some((
                duplicate_top_key(i, &i.created)?,
                duplicate_top_key(i, actual)?,
            ))
        })
        .collect()
}

/// 複製のやり直しで写すタグの宛先キーを、着地が記録と違った項目だけ実際の着地へ直す（#2487）。
/// 写す変更（`Copied`）とその打ち消し（`Forgotten`）が対象で、複製は付け替え（`Moved`）を作らない。
fn retarget_duplicate_landings(
    changes: &[TagKeyChange],
    items: &[DuplicateRecordItem],
    info: &TransferUndoInfo,
) -> Vec<TagKeyChange> {
    let tops = duplicate_landing_tops(items, info);
    if tops.is_empty() {
        return changes.to_vec();
    }
    let rebase = |key: &String| {
        tops.iter()
            .find_map(|(planned, actual)| {
                crate::application::navigator::rebase_identity_key(key, planned, actual)
            })
            .unwrap_or_else(|| key.clone())
    };
    changes
        .iter()
        .map(|c| match c {
            TagKeyChange::Copied { to, tags } => TagKeyChange::Copied {
                to: rebase(to),
                tags: tags.clone(),
            },
            TagKeyChange::Forgotten { key, tags } => TagKeyChange::Forgotten {
                key: rebase(key),
                tags: tags.clone(),
            },
            moved @ TagKeyChange::Moved { .. } => moved.clone(),
        })
        .collect()
}

/// 実績の `(旧パス, 新パス)` 対を旧パスで引く索引。一括リネームで項目ごとに実績を線形探索すると
/// 項目数 × 実績数になる（#2042 と同じ型）ので、1 回組んでから引く。
fn actual_index(info: &TransferUndoInfo) -> HashMap<&Path, &PathBuf> {
    info.items
        .iter()
        .map(|(old, new)| (old.as_path(), new))
        .collect()
}

/// Undo / Redo の完了が履歴の記録をどう動かすか（#2358）。[`split_history_outcome`] の結果。
enum HistoryOutcome {
    /// 実体は動いていない。記録は元のスタックへそのまま戻す。
    Unchanged,
    /// 記録の全体が動いた（成功、または失敗でも全項目が済んでいた）。
    Whole,
    /// 記録の一部だけが動いた（一括リネームの Undo / Redo・リンクの Undo・複製の Undo / Redo・
    /// 一括作成とショートカットの Undo・移動とコピーの Undo / Redo・属性／タイムスタンプ一括変更の
    /// Undo / Redo）。`done` は向こう側のスタックへ、`rest` は元のスタックへ。
    Partial {
        done: Box<HistoryEntry>,
        rest: Box<HistoryEntry>,
    },
    /// 記録の全体が動いたが、記録そのものを実績で書き換えた（`done` を向こう側のスタックへ。
    /// 元のスタックには何も残さない）。コピーのやり直しが衝突したフォルダーへ降りて、項目を
    /// 運んだ子へ展開したとき（#2521。[`split_copy`]）。空の `rest` を積む `Partial` で代えると、
    /// 何も運ばない記録が Redo に残り、次の `Y` が 1 段消費する。
    Rewritten { done: Box<HistoryEntry> },
    /// 記録の一部の項目が確かに無くなっていて、どちらの記録にも載せず捨てる（#2712。
    /// [`split_trash_restore_undo`]）。`done` は向こうのスタックへ、`rest` は元のスタックへ。
    /// 両方 `None` なら記録ごと消える。残すと同じ記録が先頭に居座り、`Z` が古い履歴へ届かない。
    Reduced {
        done: Option<Box<HistoryEntry>>,
        rest: Option<Box<HistoryEntry>>,
    },
}

/// Undo（`undo = true`）/ Redo の完了を、記録の動かし方へ分類する（#2358）。
///
/// 成功は記録の全体が動いた（`Whole`）。ただし移動は成功でも［スキップ］した項目が残れば分ける
/// （#2502。出所が残った成功は `Whole`）。実績が記録の項目より細かい成功も分け、降りたフォルダー
/// は運んだ子へ展開し、既存物へ着地した項目は記録から外す（#2527）。コピーのやり直しも
/// 同じく成功でも分ける（#2514。実績が記録の項目より細かい成功も分け、降りたフォルダーは運んだ
/// 子へ展開し、既存物へ着地した項目は記録から外す。#2521）。
///
/// 失敗のとき、たとえば `BatchRename` は実績
/// （`TransferUndoInfo::items`）から**項目ごとの済み／未済**が分かる。前向きの一括リネームが
/// 部分成功を実績の 1 バッチとして積む（`build_batch_rename_record`）のと対称に、実際に動いた
/// 分だけを向こう側のスタックへ移し、残りを元のスタックへ残す。全体を元へ戻すと、戻せなかった
/// 項目は次の Undo の投入前チェック（`targets_present`）で記録ごと破棄され二度と戻せず、戻った
/// 項目はやり直せなくなる。
///
/// 済みの判定は `rebuild_undone_record` / `rebuild_redo_record` と同じ見方で、実績の旧パス側に
/// Undo なら `new_path`（戻しは `new_path -> old_name`）、Redo なら `old_path` があるか。
/// 0 件は `Unchanged`、全件は `Whole`（キャンセルが最後の項目の後に立った等。成功と同じ扱い）。
///
/// リンク作成の Undo も、照合できずに残した項目があれば同じく分ける（[`split_link_undo`]。#2369）。
/// 複製とコピーの Redo も、作り直せた項目と作れなかった項目を分ける（[`split_duplicate`]。#2487 /
/// [`split_copy`]。#2513）。済みの判定は実績の左（やり直しへ渡した出所）。
/// 生成物をごみ箱へ送る Undo（複製・一括作成・ショートカット・コピー）は、送れた項目と残った
/// 項目を分ける（[`split_duplicate`] / [`split_create_dirs_undo`] / [`split_shortcut_undo`]。
/// #2492 / [`split_copy`]。#2495）。済みの判定は削除ジョブの `deleted_paths`。
/// 移動の Undo / Redo も、運べた項目と残りを分ける（[`split_move`]。#2496）。移動は**成功でも**分ける
/// ——シェルの確認で［スキップ］した項目は成功で返り、実績に載らない（#2502）。
/// 属性／タイムスタンプ一括変更の Undo / Redo も、適用できた項目と残りを分ける
/// （[`split_bulk_change`]。#2675）。済みの判定は実績の左（適用できたパス）。
///
/// 一括リネーム・移動・コピーのタグの変更は、項目ごとの区切り `tag_spans` で振り分ける
/// （[`partition_tag_changes`]。移動とコピーのやり直しは [`item_tag_slices`] で切り、降りて展開した
/// 項目のぶんは運んだ子ごとに分ける）。
///
/// `apply_completion`（スタック）と `follow_tags`（タグの適用）が同じ関数で判定する——片方だけだと
/// スタックとタグがずれる（`history_tag_changes` と同じ理由）。
fn split_history_outcome(
    entry: &HistoryEntry,
    undo: bool,
    success: bool,
    info: Option<&TransferUndoInfo>,
) -> HistoryOutcome {
    // 移動の戻し転送・やり直しは向きを問わず、運べた項目と残りを分ける（失敗 #2496）。
    // **成功でも分ける**（#2502）——シェルの確認で［スキップ］した項目は成功で返り、実績に
    // 載らない。成功だけで全体を移すと、スキップして元の場所に残った項目で次の操作の投入前
    // チェックが成り立たず、記録ごと破棄される。ただし出所が残った成功（変換して書き出した等）は
    // 従来どおり全体を移す——`split_move` は分けずに `Unchanged` を返すので、成功した取り消しが
    // 元のスタックに居残る。
    // 実績が記録の項目より細かい成功（無人モードのやり直しが衝突したフォルダーへ降りて子を運んだ
    // 等）も分ける（#2527）。`split_move` が運んだ子へ記録を展開する——全体を移すと、記録の宛先
    // （利用者の既存フォルダー）を次の `Z` が中身ごと戻してしまう。シェルが無言で結合した項目
    // （`overwritten`）も、向こう側の記録から外す。
    if let (OperationRecord::Move { .. }, Some(info)) = (&entry.record, info)
        && !(success && info.move_source_retained)
    {
        return split_move(entry, undo, success, info);
    }
    // コピーのやり直しも**成功でも分ける**（#2514）——上書きの確認で［スキップ］した項目は成功で
    // 返り、実績に載らない。全体を Undo 側へ移すと、スキップした項目の宛先（利用者の同名
    // ファイル）が取り消しの対象に残り、次の `Z` がそれをごみ箱へ送る。実績が記録の項目より
    // 細かい成功（無人モードが衝突したフォルダーへ降りた）も分ける——同じジョブでスキップした
    // 最上位のファイルが混ざりうる。降りたフォルダーは運んだ子へ展開し、既存物へ着地した
    // （結合・上書き）項目は記録から外す（`split_copy_redo`。#2521）。全体を移すと、記録の
    // 宛先＝利用者の既存フォルダーを次の `Z` が中身ごとごみ箱へ送る。
    if let (false, true, OperationRecord::Copy { .. }, Some(info)) =
        (undo, success, &entry.record, info)
    {
        return split_copy(entry, false, info);
    }
    // 仮想ごみ箱（#1434）からの戻しも**成功でも分ける**——戻し転送の衝突で［スキップ］した
    // 項目は成功で返り、退避先に残る。全体を Redo 側へ移すと、残った項目がどの記録からも
    // 取り消せず、やり直しは元の場所に無い項目を消しにいく。
    if let (
        true,
        OperationRecord::Delete {
            virtual_trash: Some(_),
            ..
        },
        Some(info),
    ) = (undo, &entry.record, info)
    {
        return split_virtual_delete_undo(entry, info);
    }
    // サーバー側ごみ箱を戻す Delete（Google Drive, #2712）の Undo も**成功でも分ける**——
    // 成功なら全件 restored で `Whole` になる。失敗では、戻せた分を Redo へ移し、ごみ箱にも
    // 無い分を記録から外す（履歴を塞がない）。シェルのごみ箱（ローカル）の Delete は対象外。
    if let (
        true,
        OperationRecord::Delete {
            virtual_trash: None,
            fs,
            ..
        },
        Some(info),
    ) = (undo, &entry.record, info)
        && fs.as_shell_actionable().is_none()
    {
        return split_trash_restore_undo(entry, info);
    }
    // その Redo（もう一度ごみ箱へ送る, #2712）も分ける。シェルのごみ箱と違い、Redo で
    // 送り直した項目は次の `Z` で戻せる——全体を Redo 側へ戻すと、送れた項目がどの記録にも
    // 載らず、直後の `Z` が一つ前の無関係な操作を取り消す。
    if let (
        false,
        OperationRecord::Delete {
            virtual_trash: None,
            fs,
            ..
        },
        Some(info),
    ) = (undo, &entry.record, info)
        && fs.as_shell_actionable().is_none()
        && restores_deleted_items(fs)
    {
        return split_trash_delete_redo(entry, info);
    }
    // 画像の回転（#2016）の Undo / Redo も**成功でも分ける**——無劣化で回せなかった項目
    // （`NeedsReencode`）と対象外の形式（`Unsupported`）は失敗に数えないので、外部でファイルが
    // 変わって回らなかった項目があってもジョブは成功で返る。全体を向こうへ移すと、回っていない
    // 項目が「回した」記録に載り、次の Redo / Undo が元と違う向きを作る。済みは実績の `(p, p)`。
    if let (OperationRecord::RotateImages { .. }, Some(info)) = (&entry.record, info) {
        return split_bulk_change(entry, info);
    }
    if success {
        return HistoryOutcome::Whole;
    }
    // 属性／タイムスタンプ一括変更の Undo / Redo（#2675）。ジョブは失敗した項目を飛ばして続行し
    // （#2668 / #2672）、適用できたパスを成否に関わらず実績の `(p, p)` に載せる——前向きが
    // `build_bulk_change_record` で適用分に絞って積むのと同じ形。向きを問わず投入したパスの
    // まま返るので、済みの判定は実績の左に項目のパスがあるか。全体を元へ戻すと、動いた項目が
    // どの記録にも載らず、次の `Z` が 1 つ前の操作を取り消す。
    if let Some(info) = info
        && let OperationRecord::SetAttributes { .. } | OperationRecord::UpdateTimestamps { .. } =
            &entry.record
    {
        return split_bulk_change(entry, info);
    }
    if let (true, Some(info)) = (undo, info) {
        match &entry.record {
            OperationRecord::Link { .. } => return split_link_undo(entry, info),
            // 生成物をごみ箱へ送る Undo（#2492）。削除ジョブは失敗しても消えた項目を
            // `deleted_paths`（渡したパスのまま）に載せるので、送れた分と残りに分ける。
            OperationRecord::Duplicate { items, .. } => {
                let trashed = trashed_set(info);
                let done = items
                    .iter()
                    .map(|i| trashed.contains(i.created.as_path()))
                    .collect();
                return split_duplicate(entry, done);
            }
            OperationRecord::CreateDirs { .. } => return split_create_dirs_undo(entry, info),
            OperationRecord::CreateFiles { .. } => {
                let trashed = trashed_set(info);
                return split_create_files(entry, |p| trashed.contains(p));
            }
            OperationRecord::Shortcut { .. } => return split_shortcut_undo(entry, info),
            OperationRecord::Copy { .. } => return split_copy(entry, true, info),
            _ => {}
        }
    }
    // 一括作成のやり直し（#1365）が一部の項目で失敗しても、作れた根があれば記録の全体を
    // Undo 側へ移す（根は `rebuild_redo_record` が実績から作り直す）。元のスタックへ戻すと、
    // 作ったフォルダーがどの記録にも載らず取り消せなくなる（前向きの一括作成が部分成功を
    // 積むのと同じ扱い）。
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::CreateDirs { .. } = &entry.record
        && !info.items.is_empty()
    {
        return HistoryOutcome::Whole;
    }
    // テンプレートからの作成（#884）のやり直しが失敗しても、作りかけを消せずに残したなら記録を
    // Undo 側へ移す（前向きの `left_template_behind` と同じ扱い）。Redo 側へ戻すと、残った生成物が
    // どの記録にも載らず、次の Redo も同名で失敗し続ける。
    if !undo && left_template_behind(&entry.record, info) {
        return HistoryOutcome::Whole;
    }
    // ファイル一括作成のやり直し（#2678）も、作り直せた生成物を Undo 側へ、残りを Redo 側へ
    // 分ける（作り直せたものは実績に現れる）。
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::CreateFiles { .. } = &entry.record
    {
        let made: std::collections::HashSet<&Path> =
            info.items.iter().map(|(_, c)| c.as_path()).collect();
        return split_create_files(entry, |p| made.contains(p));
    }
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::Duplicate { items, .. } = &entry.record
    {
        // 作り直せた項目は実績に `source` が現れる（[`build_duplicate_record`] と同じ見方）。
        // 連番（#2677）では同じ `source` が並ぶので、出現順で対にする（[`duplicate_actuals`]）。
        let done = duplicate_actuals(items.iter().map(|i| &i.item), &info.items)
            .into_iter()
            .map(|actual| actual.is_some())
            .collect();
        return split_duplicate(entry, done);
    }
    // コピーのやり直し（#2513）も、作り直せた宛先を Undo 側へ、残りを Redo 側へ分ける。全体を
    // Redo 側へ戻すと、作り直した宛先がどの記録にも載らず取り消せない。
    if let (false, Some(info)) = (undo, info)
        && let OperationRecord::Copy { .. } = &entry.record
    {
        return split_copy(entry, false, info);
    }
    let (OperationRecord::BatchRename { fs, undo: batch }, Some(info)) = (&entry.record, info)
    else {
        return HistoryOutcome::Unchanged;
    };
    let actual = actual_index(info);
    let is_done: Vec<bool> = batch
        .entries
        .iter()
        .map(|e| {
            let from = if undo { &e.new_path } else { &e.old_path };
            actual.contains_key(from.as_path())
        })
        .collect();
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_entries, rest_entries) = partition_by(&batch.entries, &is_done);
    let (done_tags, rest_tags) = partition_tag_changes(entry, &is_done);
    let part = |entries, (tag_changes, tag_spans)| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::BatchRename {
            fs: fs.clone(),
            undo: BatchRenameUndo { entries },
        },
        tag_changes,
        tag_spans,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_entries, done_tags)),
        rest: Box::new(part(rest_entries, rest_tags)),
    }
}

/// 属性／タイムスタンプ一括変更の Undo / Redo が失敗したとき、適用できた項目と残りを分ける
/// （#2675）。済みの判定は実績の左（適用できたパス。`write_applied_subset`）に項目のパスがあるか。
/// 0 件は `Unchanged`、全件は `Whole`。一括変更の記録はタグの変更を持たないが、区切りの扱いは
/// 他の記録と同じ [`partition_tag_changes`] に任せる。
fn split_bulk_change(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let applied: std::collections::HashSet<&Path> =
        info.items.iter().map(|(p, _)| p.as_path()).collect();
    let is_done: Vec<bool> = match &entry.record {
        OperationRecord::SetAttributes { items, .. } => items
            .iter()
            .map(|i| applied.contains(i.path.as_path()))
            .collect(),
        OperationRecord::UpdateTimestamps { items, .. } => items
            .iter()
            .map(|i| applied.contains(i.path.as_path()))
            .collect(),
        OperationRecord::RotateImages { items, .. } => items
            .iter()
            .map(|p| applied.contains(p.as_path()))
            .collect(),
        _ => return HistoryOutcome::Unchanged,
    };
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_record, rest_record) = match &entry.record {
        OperationRecord::SetAttributes { fs, items } => {
            let (done, rest) = partition_by(items, &is_done);
            let part = |items| OperationRecord::SetAttributes {
                fs: fs.clone(),
                items,
            };
            (part(done), part(rest))
        }
        OperationRecord::UpdateTimestamps { fs, items } => {
            let (done, rest) = partition_by(items, &is_done);
            let part = |items| OperationRecord::UpdateTimestamps {
                fs: fs.clone(),
                items,
            };
            (part(done), part(rest))
        }
        OperationRecord::RotateImages { fs, items, turn } => {
            let (done, rest) = partition_by(items, &is_done);
            let part = |items| OperationRecord::RotateImages {
                fs: fs.clone(),
                items,
                turn: *turn,
            };
            (part(done), part(rest))
        }
        _ => return HistoryOutcome::Unchanged,
    };
    let (done_tags, rest_tags) = partition_tag_changes(entry, &is_done);
    let part = |record, (tag_changes, tag_spans)| HistoryEntry {
        meta: entry.meta,
        record,
        tag_changes,
        tag_spans,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_record, done_tags)),
        rest: Box::new(part(rest_record, rest_tags)),
    }
}

/// 項目ごとの済み／未済から、分けるまでもない結果（0 件 = `Unchanged`、全件 = `Whole`）を返す。
/// 分ける必要があれば `None`。
fn whole_or_unchanged(is_done: &[bool]) -> Option<HistoryOutcome> {
    let done_count = is_done.iter().filter(|d| **d).count();
    if done_count == 0 {
        return Some(HistoryOutcome::Unchanged);
    }
    if done_count == is_done.len() {
        return Some(HistoryOutcome::Whole);
    }
    None
}

/// 仮想ごみ箱（#1434）を含む削除の Undo の記録の分け方。
///
/// 実績（`items`）は `(着地したパス, 退避先)` で、**退避先で引き当てる**。元パスで引くと、
/// 衝突で［両方残す］を選んで `a~1.txt` に戻った項目が「`a.txt` を戻した」と読まれ、やり直し
/// （`Y`）が利用者の残した既存の `a.txt` を消しにいく。済んだ項目のやり直しの対象は着地した
/// パスへ付け替える（全件済みでも付け替えが要れば `Rewritten`）。
///
/// 同じ削除でシェルのごみ箱へ送った項目は `undelete` が項目ごとの結末を返さないので、
/// **`restore_items` 自身が成功したか**でまとめて決める（ジョブはそのときだけごみ箱内パスを
/// `(ごみ箱内パス, ごみ箱内パス)` で実績へ載せる）。ジョブ全体の成否で決めると、戻し転送だけが
/// 失敗したときに戻ったシェル側が「残り」に入り、判定できないものを済みに倒すと戻っていない
/// 項目を次の `Y` が消しにいく。
fn split_virtual_delete_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Delete {
        fs,
        paths,
        names,
        trash_paths,
        virtual_trash: Some(v),
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    // 退避先 → 着地したパス。
    let landing_by_trash: std::collections::HashMap<&Path, &Path> = info
        .items
        .iter()
        .map(|(landing, trash)| (trash.as_path(), landing.as_path()))
        .collect();
    let shell_done = !trash_paths.is_empty()
        && trash_paths
            .iter()
            .all(|t| landing_by_trash.contains_key(t.as_path()));
    // 元パス → 着地したパス（仮想ごみ箱の項目で、戻せたものだけ）。
    let landing_of = |p: &PathBuf| -> Option<PathBuf> {
        v.items
            .iter()
            .find(|(orig, _)| orig == p)
            .and_then(|(_, trash)| landing_by_trash.get(trash.as_path()))
            .map(|l| l.to_path_buf())
    };
    let is_virtual = |p: &PathBuf| v.items.iter().any(|(orig, _)| orig == p);
    let is_done: Vec<bool> = paths
        .iter()
        .map(|p| {
            if is_virtual(p) {
                landing_of(p).is_some()
            } else {
                shell_done
            }
        })
        .collect();
    if is_done.iter().all(|d| !d) {
        return HistoryOutcome::Unchanged;
    }
    let (done_paths, rest_paths) = partition_by(paths, &is_done);
    let (done_names, rest_names) = partition_by(names, &is_done);
    // 済んだ側はやり直しの対象を着地したパスへ付け替える（名前も着地の名前に）。
    let mut relanded = false;
    let (done_paths, done_names): (Vec<PathBuf>, Vec<String>) = done_paths
        .into_iter()
        .zip(done_names)
        .map(|(p, n)| match landing_of(&p) {
            Some(landing) if landing != p => {
                relanded = true;
                let name = name_of(&landing, n);
                (landing, name)
            }
            _ => (p, n),
        })
        .unzip();
    let (done_virtual, rest_virtual): (Vec<_>, Vec<_>) = v
        .items
        .iter()
        .cloned()
        .partition(|(orig, _)| landing_of(orig).is_some());
    let done_virtual: Vec<(PathBuf, PathBuf)> = done_virtual
        .into_iter()
        .map(|(orig, trash)| (landing_of(&orig).unwrap_or(orig), trash))
        .collect();
    // シェルのごみ箱の材料はまとめて片側へ寄せる（上の判定と同じ規則）。
    let (done_shell, rest_shell) = if shell_done {
        (trash_paths.clone(), Vec::new())
    } else {
        (Vec::new(), trash_paths.clone())
    };
    let all_done = is_done.iter().all(|d| *d);
    let (done_tags, rest_tags) = if all_done {
        (
            (entry.tag_changes.clone(), entry.tag_spans.clone()),
            (Vec::new(), None),
        )
    } else {
        partition_tag_changes(entry, &is_done)
    };
    let part =
        |paths, names, trash_paths, items: Vec<(PathBuf, PathBuf)>, (tag_changes, tag_spans)| {
            HistoryEntry {
                meta: entry.meta,
                record: OperationRecord::Delete {
                    fs: fs.clone(),
                    paths,
                    names,
                    trash_paths,
                    virtual_trash: (!items.is_empty()).then(|| VirtualTrashRecord {
                        local_fs: v.local_fs.clone(),
                        items,
                    }),
                },
                tag_changes,
                tag_spans,
            }
        };
    let done = part(done_paths, done_names, done_shell, done_virtual, done_tags);
    if all_done {
        return if relanded {
            HistoryOutcome::Rewritten {
                done: Box::new(done),
            }
        } else {
            HistoryOutcome::Whole
        };
    }
    HistoryOutcome::Partial {
        done: Box::new(done),
        rest: Box::new(part(
            rest_paths,
            rest_names,
            rest_shell,
            rest_virtual,
            rest_tags,
        )),
    }
}

/// サーバー側ごみ箱から戻す Delete（Google Drive, #2712）の Undo の完了で、記録をどう動かすか。
///
/// 項目 i の結末は `trash_paths[i]`（`trash == src`）で引く: 実績 `info.items` の左にあれば
/// 戻せた（`done`＝Redo 側へ）、`info.trash_gone` にあればごみ箱にも無い（捨てる）、どちらでも
/// なければ残り（`rest`＝Undo 側に残す。一時的な失敗やキャンセルで未処理）。
///
/// - 全部戻せた → `Whole`。何も戻せず何も無くなっていない → `Unchanged`。
/// - 無くなった項目が無く一部だけ戻せた → `Partial`。戻せた分が Redo に載らないと、戻った項目の
///   再削除ができず、記録全体を Undo に戻すと次の `Z` が戻した項目を再び戻しにいく。
/// - 無くなった項目がある → `Reduced`。外さないと、`untrash` が 404 の記録が先頭に居座って
///   `Z` が永久に同じエラーになり、それより古い履歴へ届かない。
///
/// タグの変更は `rest` 側に元のまま載せ、`done` 側は空（`split_link_undo` と同じ扱い）。
fn split_trash_restore_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Delete {
        fs,
        paths,
        names,
        trash_paths,
        virtual_trash: None,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let restored: std::collections::HashSet<&Path> =
        info.items.iter().map(|(p, _)| p.as_path()).collect();
    let gone: std::collections::HashSet<&Path> =
        info.trash_gone.iter().map(PathBuf::as_path).collect();
    if paths.len() != trash_paths.len() || names.len() != trash_paths.len() {
        // `subset` は 3 列を同数で作るので通常は来ない。列がずれていて項目別に分けられないときは、
        // 全件戻せたときだけ動いたことにする。
        let all = trash_paths.iter().all(|t| restored.contains(t.as_path()));
        return if all && !trash_paths.is_empty() {
            HistoryOutcome::Whole
        } else {
            HistoryOutcome::Unchanged
        };
    }
    let is_restored: Vec<bool> = trash_paths
        .iter()
        .map(|t| restored.contains(t.as_path()))
        .collect();
    let is_rest: Vec<bool> = trash_paths
        .iter()
        .zip(&is_restored)
        .map(|(t, r)| !*r && !gone.contains(t.as_path()))
        .collect();
    let any_gone = trash_paths.iter().any(|t| gone.contains(t.as_path()));
    let any_restored = is_restored.iter().any(|r| *r);
    let any_rest = is_rest.iter().any(|r| *r);
    if !any_gone {
        if !any_restored {
            return HistoryOutcome::Unchanged;
        }
        if !any_rest {
            return HistoryOutcome::Whole;
        }
    }
    let select = |keep: &[bool]| -> Option<Vec<usize>> {
        let idx: Vec<usize> = keep
            .iter()
            .enumerate()
            .filter(|(_, k)| **k)
            .map(|(i, _)| i)
            .collect();
        (!idx.is_empty()).then_some(idx)
    };
    let part = |idx: Vec<usize>, tag_changes: Vec<TagKeyChange>| {
        Box::new(HistoryEntry {
            meta: entry.meta,
            record: OperationRecord::Delete {
                fs: fs.clone(),
                paths: idx.iter().map(|&i| paths[i].clone()).collect(),
                names: idx.iter().map(|&i| names[i].clone()).collect(),
                trash_paths: idx.iter().map(|&i| trash_paths[i].clone()).collect(),
                virtual_trash: None,
            },
            tag_changes,
            tag_spans: None,
        })
    };
    let done = select(&is_restored).map(|idx| part(idx, Vec::new()));
    let rest = select(&is_rest).map(|idx| part(idx, entry.tag_changes.clone()));
    if any_gone {
        return HistoryOutcome::Reduced { done, rest };
    }
    match (done, rest) {
        (Some(done), Some(rest)) => HistoryOutcome::Partial { done, rest },
        _ => HistoryOutcome::Unchanged,
    }
}

/// サーバー側ごみ箱へ送る Delete（Google Drive, #2712）の Redo の完了で、記録をどう動かすか。
///
/// 削除ジョブは途中で失敗・キャンセルしても、送れた項目を実績 `info.items` の左（投入した
/// パスのまま）に載せる。送れた分を `done`（Undo 側へ。`rebuild_redo_record` がその分の
/// `trash_paths` を実績から作り直す）、残りを `rest`（Redo 側に残す）へ分ける。成功なら全件が
/// 載って `Whole`。何も送れなければ `Unchanged`。
///
/// タグの変更は `rest` 側に元のまま載せ、`done` 側は空（[`split_trash_restore_undo`] と同じ扱い）。
fn split_trash_delete_redo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Delete {
        fs,
        paths,
        names,
        virtual_trash: None,
        ..
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    if paths.len() != names.len() {
        return HistoryOutcome::Unchanged;
    }
    let trashed: std::collections::HashSet<&Path> =
        info.items.iter().map(|(src, _)| src.as_path()).collect();
    let is_done: Vec<bool> = paths
        .iter()
        .map(|p| trashed.contains(p.as_path()))
        .collect();
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_paths, rest_paths) = partition_by(paths, &is_done);
    let (done_names, rest_names) = partition_by(names, &is_done);
    // `trash_paths` は Undo の材料で、Redo 側に残す記録では使わない（次の Redo で取り直す）。
    // Undo 側へ移す記録は `to_undo` が実績から作り直すので、ここでは元パスを仮に置く。
    let part = |paths: Vec<PathBuf>, names: Vec<String>, tag_changes: Vec<TagKeyChange>| {
        Box::new(HistoryEntry {
            meta: entry.meta,
            record: OperationRecord::Delete {
                fs: fs.clone(),
                trash_paths: paths.clone(),
                paths,
                names,
                virtual_trash: None,
            },
            tag_changes,
            tag_spans: None,
        })
    };
    HistoryOutcome::Partial {
        done: part(done_paths, done_names, Vec::new()),
        rest: part(rest_paths, rest_names, entry.tag_changes.clone()),
    }
}

/// `items` を `is_done`（同順・同数）で済んだ分と残りへ分ける。
fn partition_by<T: Clone>(items: &[T], is_done: &[bool]) -> (Vec<T>, Vec<T>) {
    let mut done = Vec::new();
    let mut rest = Vec::new();
    for (item, d) in items.iter().zip(is_done) {
        if *d {
            done.push(item.clone());
        } else {
            rest.push(item.clone());
        }
    }
    (done, rest)
}

/// 片側の記録が持つタグ変更とその区切り。
type TagPart = (Vec<TagKeyChange>, Option<Vec<usize>>);

/// タグの変更を、記録の項目ごとの区切り `tag_spans` で済んだ分（`done`）と残り（`rest`）へ
/// 振り分ける（一括リネーム #2358 / 移動 #2496 / コピー #2495）。`is_done` は記録の項目と同順・同数。
///
/// 区切りが整合しない（無い・項目数や合計が合わない）と、どの変更が済んだ項目のものか決め
/// られないので、`done` はタグ無し・`rest` へ全部を残す。全部を `rest` に残すと、`rest` を
/// 後で取り消したときに全タグが旧キーへ揃う。
fn partition_tag_changes(entry: &HistoryEntry, is_done: &[bool]) -> (TagPart, TagPart) {
    let spans = entry
        .tag_spans
        .as_ref()
        .filter(|s| s.len() == is_done.len() && s.iter().sum::<usize>() == entry.tag_changes.len());
    let Some(spans) = spans else {
        if !entry.tag_changes.is_empty() {
            log::warn!(
                "Undo / Redo が部分成功したが、タグ変更の区切りが無いため全部を未完了側へ残す"
            );
        }
        return ((Vec::new(), None), (entry.tag_changes.clone(), None));
    };
    let mut done = (Vec::new(), Vec::new());
    let mut rest = (Vec::new(), Vec::new());
    let mut offset = 0;
    for (n, d) in spans.iter().zip(is_done) {
        let range = &entry.tag_changes[offset..offset + n];
        offset += n;
        let side = if *d { &mut done } else { &mut rest };
        side.0.extend_from_slice(range);
        side.1.push(*n);
    }
    ((done.0, Some(done.1)), (rest.0, Some(rest.1)))
}

/// 移動の Undo / Redo で、記録の各項目がどうなったか（[`split_move`] の 4 分類）。`Move` 以外は空。
/// 判定は [`split_move`] と、結合した項目のタグを当てる [`landed_move_tag_changes`] で共有する。
fn move_step_fates(
    record: &OperationRecord,
    undo: bool,
    info: &TransferUndoInfo,
) -> Vec<TransferStepFate> {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        items,
        ..
    } = record
    else {
        return Vec::new();
    };
    let actual = actual_index(info);
    let overwritten: std::collections::HashSet<&Path> =
        info.overwritten.iter().map(PathBuf::as_path).collect();
    // 子へ降りる記録は、パスから実名と階層を導けるローカル FS 同士のときだけ作る。
    let local = src_fs.as_shell_actionable().is_some() && dest_fs.as_shell_actionable().is_some();
    items
        .iter()
        .map(|(src, dest)| {
            let sent = if undo { dest } else { src };
            if actual.contains_key(sent.as_path()) {
                return if overwritten.contains(sent.as_path()) {
                    TransferStepFate::Landed
                } else {
                    TransferStepFate::Done
                };
            }
            let children: Vec<(PathBuf, PathBuf)> = info
                .items
                .iter()
                .filter(|(from, _)| !overwritten.contains(from.as_path()))
                .filter_map(|(from, _)| {
                    let rel = from.strip_prefix(sent).ok()?;
                    (!rel.as_os_str().is_empty()).then(|| {
                        if undo {
                            (src.join(rel), from.clone())
                        } else {
                            (from.clone(), dest.join(rel))
                        }
                    })
                })
                .collect();
            if children.is_empty() {
                TransferStepFate::Rest
            } else if local {
                TransferStepFate::Expanded(children)
            } else {
                log::warn!("移動の Undo / Redo が子へ降りたが、ローカルでないため展開せず残す");
                TransferStepFate::Rest
            }
        })
        .collect()
}

/// 移動の Undo / Redo で既存物へ結合した項目（[`TransferStepFate::Landed`]）のタグの変更（#2527）。
///
/// 結合した項目はどちらの記録にも載せない（[`split_move`]）が、**中身は実際に運ばれている**。
/// 記録に載らないからと当てないと、運んだファイルのタグが元の（もう無い）キーに残り、利用者からは
/// タグが消えたように見える。前向きの移動が結合でも実績どおりタグを追従させるのと同じく、今回の
/// 完了でだけ当てる（記録には残さない——残すと次の操作が付け替えを打ち消す）。区切りが整合しない
/// ときは、どの変更が結合した項目のものか決められないので当てない。出所が残ったとき（`split_move`
/// が分けない）も当てない。
fn landed_move_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    info: &TransferUndoInfo,
) -> Vec<TagKeyChange> {
    if info.move_source_retained || info.overwritten.is_empty() {
        return Vec::new();
    }
    let fates = move_step_fates(&entry.record, undo, info);
    let (spans_ok, slices) = item_tag_slices(entry, fates.len());
    if !spans_ok {
        return Vec::new();
    }
    fates
        .iter()
        .zip(slices)
        .filter(|(fate, _)| matches!(fate, TransferStepFate::Landed))
        .flat_map(|(_, slice)| slice.iter().cloned())
        .collect()
}

/// Undo / Redo の完了で、タグのストアへ当てる変更（`follow_tags`）。範囲は `apply_completion` と
/// 同じ [`split_history_outcome`] で決め（片方だけだとスタックとタグがずれる）、移動で既存物へ
/// 結合した項目のぶん（記録には載らない）を足す（[`landed_move_tag_changes`]。#2527）。
fn history_applied_tag_changes(
    entry: &HistoryEntry,
    undo: bool,
    success: bool,
    undo_info: Option<&TransferUndoInfo>,
) -> Vec<TagKeyChange> {
    let mut changes = match split_history_outcome(entry, undo, success, undo_info) {
        HistoryOutcome::Whole => return history_tag_changes(entry, undo, undo_info),
        HistoryOutcome::Partial { done, .. } | HistoryOutcome::Rewritten { done } => {
            history_tag_changes(&done, undo, undo_info)
        }
        HistoryOutcome::Reduced { done, .. } => done
            .map(|done| history_tag_changes(&done, undo, undo_info))
            .unwrap_or_default(),
        HistoryOutcome::Unchanged => Vec::new(),
    };
    if let Some(info) = undo_info {
        changes.extend(landed_move_tag_changes(entry, undo, info));
    }
    changes
}

/// 移動の Undo（戻し転送）/ Redo（やり直し）が一部の項目だけで終わったときの記録の分け方
/// （失敗 #2496・成功でも［スキップ］した項目が残るとき #2502・結合と降下 #2527）。
///
/// 戻し転送・やり直しは 1 件の失敗で残りを捨てず、運べた項目を実績 `(出所, 着地)` に載せる。
/// 記録の全体を元のスタックへ戻すと、次の `Z` / `Y` の投入前チェック（`targets_present`）が
/// 運び済みの項目で成り立たず記録ごと破棄される——**運べなかった項目は二度と取り消せず、
/// 運べた項目もやり直せない**。運べた分を向こう側へ、残りを元のスタックへ分ける。
///
/// 向きは「送った側」と「着いた側」で読む（Undo は宛先 `dest` を送って `src` へ着き、Redo は
/// 出所 `src` を送って `dest` へ着く。`submit_reverse` / `submit_forward`）。どちらも記録の値を
/// そのまま渡し、実績は渡したパスのまま返る（ネイティブ経路は `build_outcomes` が入力の `src` を
/// 使う）。項目ごとに 4 通りに分ける（[`TransferStepFate`]）:
///
/// - **済み**: 送った側が実績の左に載った。
/// - **既存物へ着地した**（`TransferUndoInfo::overwritten`）: シェルがフォルダーを無言で結合した・
///   ［置き換え］を選んだ。実績は `(送った側, 着いた側)` で済みと見分けがつかないが、着いた側は
///   **向こう側にもともと居た利用者の物**を含む。向こう側の記録へ移すと、次の操作がその中身ごと
///   運んでしまう（Redo の結合なら、次の `Z` が利用者の `D\a\u.txt` を `S\a` へ運ぶ）。前向きの
///   結合・上書きが `Opaque` になるのと同じく、取り消せない事実としてどちらの記録からも外す。
/// - **降りた**: 無人モード（スキップ・両方残す）は衝突したフォルダーへ降りて子を運ぶ
///   （`expand_colliding_folders`）。実績の左は送った側の配下で、送った側自身は載らない。運んだ子へ
///   記録を展開する——フォルダーごと済みにすると、着いた側（利用者の既存フォルダー）を次の操作が
///   中身ごと運び、残すと運んだ子が戻せない。スキップした子は実績に載らず、展開されない。
///   降りるのは無人モードを効かせるやり直しだけで、戻し転送（`submit_reverse` は `unattended:
///   None`）は現状降りない。Undo 側も同じ規則で読むのは、向きで判定を分けない防御のため。
/// - **残る**: 運べなかった・［スキップ］した。元のスタックへ。
///
/// 展開した子の配置は、次の操作が同じ場所へ運ぶよう宛先（戻しなら戻し先）からのセグメント列で
/// 持つ: フォルダーの配置 ＋ 着いた側の名前 ＋ 中間セグメント。名前は前向きなら
/// `placements.dest_names`（無ければ宛先の名前）、戻しなら `undo_placements.dest_names`（無ければ
/// 出所の名前）。子には `dest_names` を入れない（子は自身の名前で着く）。展開は両側がローカル FS
/// （`as_shell_actionable`）のときだけ——パスから実名と階層を導けない FS では残る側へ倒す。別名に
/// 着地した子の宛先は、ここでは計画のまま置き、後段（`rebuild_move_landings`）が直す。
///
/// 項目ごとの付随情報も項目と一緒に動かす: 前向きの配置 `placements`（出所キー）・戻し先の
/// 配置 `undo_placements`（宛先キー）・アクセス権の控え `acl_snapshots`（出所キー。着地・展開した
/// フォルダー自身のぶんは捨てる）・タグ（[`partition_tag_changes`] と同じ区切り `tag_spans`。
/// 展開した項目のぶんは運んだ子の配下のものだけを子ごとに振り分け、降りたフォルダー自身と運ばなかった
/// 子の付け替えは捨てる——[`tag_follow::partition_moves_under`]）。どの項目にも属さない控えは
/// `rest` へ寄せる——残る側こそこれから戻す。
///
/// **出所が残った（`move_source_retained`）ときは分けない。** FS 跨ぎの戻しで出所の削除に
/// 失敗すると、運べた項目は両側に在る——どちらへ寄せても次の操作が残った実体と衝突する。
fn split_move(
    entry: &HistoryEntry,
    undo: bool,
    success: bool,
    info: &TransferUndoInfo,
) -> HistoryOutcome {
    let OperationRecord::Move {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        src_parent,
        placements,
        undo_placements,
        acl_snapshots,
        verify,
        src_names,
        removed_dirs,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    if info.move_source_retained {
        log::warn!("移動の Undo / Redo で出所が残ったため、記録を分けない");
        return HistoryOutcome::Unchanged;
    }
    let fates = move_step_fates(&entry.record, undo, info);
    let expanded = fates
        .iter()
        .any(|f| matches!(f, TransferStepFate::Expanded(_)));
    // 既存物への着地はこのジョブの実績にしか現れないので、記録の項目自身でも降りた先の子でも、
    // `overwritten` が空でなければ取り消せない変更が起きている。
    let landed = !info.overwritten.is_empty();
    if !expanded && !landed {
        let is_done: Vec<bool> = fates
            .iter()
            .map(|f| matches!(f, TransferStepFate::Done))
            .collect();
        // 成功したのに実績がどの項目とも（自身でも配下でも）突き合わないときは、従来どおり
        // 全体を移す（#2502 の `reported_per_item` が `Whole` にしていた残りの形）。`Unchanged` に
        // すると、運び終えた記録が元のスタックに居残り、次の投入前チェックで破棄される。
        if success && !info.items.is_empty() && !is_done.contains(&true) {
            log::warn!("移動の Undo / Redo の実績が記録の項目と突き合わないため、全体を移す");
            return HistoryOutcome::Whole;
        }
        if let Some(outcome) = whole_or_unchanged(&is_done) {
            return outcome;
        }
    }

    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    if !spans_ok && !entry.tag_changes.is_empty() {
        log::warn!("移動の Undo / Redo を分けたが、タグ変更の区切りが無いため済んだ側へは当てない");
    }

    let mut done = TransferStepSide::default();
    let mut rest = TransferStepSide::default();
    // 項目の付随情報（配置）を、項目と一緒に片側へ写す。
    let carry = |to: &mut TransferStepSide, src: &PathBuf, dest: &PathBuf| {
        if let Some(rel) = placements.rel_dirs.get(src) {
            to.placements.rel_dirs.insert(src.clone(), rel.clone());
        }
        if let Some(name) = placements.dest_names.get(src) {
            to.placements.dest_names.insert(src.clone(), name.clone());
        }
        if let Some(rel) = undo_placements.rel_dirs.get(dest) {
            to.undo_placements
                .rel_dirs
                .insert(dest.clone(), rel.clone());
        }
        if let Some(name) = undo_placements.dest_names.get(dest) {
            to.undo_placements
                .dest_names
                .insert(dest.clone(), name.clone());
        }
        if let Some(name) = src_names.get(src) {
            to.src_names.insert(src.clone(), name.clone());
        }
    };
    // アクセス権の控え（出所キー）の行き先。着地・展開した項目のぶんは捨てる。
    let mut done_srcs: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    let mut dropped_srcs: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    for (((src, dest), fate), slice) in items.iter().zip(&fates).zip(&slices) {
        match fate {
            TransferStepFate::Landed => {
                dropped_srcs.insert(src.as_path());
            }
            TransferStepFate::Done | TransferStepFate::Rest => {
                let side = if matches!(fate, TransferStepFate::Done) {
                    done_srcs.insert(src.as_path());
                    &mut done
                } else {
                    &mut rest
                };
                side.items.push((src.clone(), dest.clone()));
                carry(side, src, dest);
                side.tag_changes.extend_from_slice(slice);
                side.tag_spans.push(slice.len());
            }
            TransferStepFate::Expanded(children) => {
                dropped_srcs.insert(src.as_path());
                // 着いた側のパスで子ごとに振り分ける（やり直しは `to`、戻しは `from`）。
                let tops: Vec<PathBuf> = children
                    .iter()
                    .map(|(c_src, c_dest)| if undo { c_src } else { c_dest }.clone())
                    .collect();
                let groups = tag_follow::partition_moves_under(slice, &tops, !undo);
                let sent = if undo { dest } else { src };
                let forward_name = placements
                    .dest_names
                    .get(src)
                    .cloned()
                    .unwrap_or_else(|| name_of(dest, String::new()));
                let back_name = undo_placements
                    .dest_names
                    .get(dest)
                    .cloned()
                    .unwrap_or_else(|| name_of(src, String::new()));
                let mut forward = placements.rel_dirs.get(src).cloned().unwrap_or_default();
                forward.push(forward_name);
                let mut back = undo_placements
                    .rel_dirs
                    .get(dest)
                    .cloned()
                    .unwrap_or_default();
                back.push(back_name);
                for ((child_src, child_dest), group) in children.iter().zip(groups) {
                    // 送った側のフォルダーからの中間セグメント（子自身の名前は含めない）。
                    let from = if undo { child_dest } else { child_src };
                    let mid: Vec<String> = from
                        .parent()
                        .and_then(|p| p.strip_prefix(sent).ok())
                        .map(|mid| {
                            mid.components()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default();
                    let segments = |base: &Vec<String>| {
                        let mut rel = base.clone();
                        rel.extend(mid.iter().cloned());
                        rel
                    };
                    // 降りた転送は子ごとに権限を調整し、調整前の控えを子の出所キーで実績に
                    // 積む（`adjust_transfer_acl`）。記録の控えはフォルダー自身のものしか
                    // 持たないので、子のぶんを実績から写す——写さないと次の戻しで子の権限が
                    // 戻らない（#2527）。
                    done.acl_snapshots.extend(
                        info.acl_snapshots
                            .iter()
                            .filter(|s| s.path == *from)
                            .cloned(),
                    );
                    done.items.push((child_src.clone(), child_dest.clone()));
                    done.placements
                        .rel_dirs
                        .insert(child_src.clone(), segments(&forward));
                    done.undo_placements
                        .rel_dirs
                        .insert(child_dest.clone(), segments(&back));
                    done.tag_spans.push(group.len());
                    done.tag_changes.extend(group);
                }
            }
        }
    }
    for snapshot in acl_snapshots {
        if dropped_srcs.contains(snapshot.path.as_path()) {
            continue;
        }
        let side = if done_srcs.contains(snapshot.path.as_path()) {
            &mut done
        } else {
            &mut rest
        };
        side.acl_snapshots.push(snapshot.clone());
    }
    let part = |side: TransferStepSide| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Move {
            src_fs: src_fs.clone(),
            dest_fs: dest_fs.clone(),
            dest_dir: dest_dir.clone(),
            src_parent: src_parent.clone(),
            placements: side.placements,
            undo_placements: side.undo_placements,
            acl_snapshots: side.acl_snapshots,
            items: side.items,
            // 分けた両側とも、元の移動の照合の有無を引き継ぐ（#2621）。
            verify: *verify,
            src_names: side.src_names,
            // 消えた出所フォルダーは分けず、両側へ同じものを持たせる（#2784）。
            removed_dirs: removed_dirs.clone(),
        },
        tag_changes: side.tag_changes,
        tag_spans: Some(side.tag_spans),
    };
    let done_is_empty = done.items.is_empty();
    finish_transfer_step(
        entry,
        part(done),
        part(rest),
        done_is_empty,
        spans_ok,
        file_op::MOVE_ITEMS,
    )
}

/// リンク作成の Undo が失敗で終わったときの記録の分け方（#2369）。
///
/// Undo のジョブ（`UndoLinksJob`）は、控えと照合できない項目（照会の失敗）を消さずに残し、
/// 片付いた項目（ごみ箱へ送った・確かに無い・別の項目に入れ替わっていた）だけを
/// `links.settled` に載せる。片付いた分は redo 側へ、残した分はこの記録のまま undo 側へ
/// 分ける——全体を undo 側へ戻すと、接続が戻ってからの再度の Undo が送り済みの項目まで
/// 照合し直し（確かに無い→片付いた）、全体を redo 側へ移すと残したリンクを二度と消せない。
///
/// 入れ替わっていた項目を redo 側へ移すのは、それがもう作ったリンクではないから。やり直すと
/// 同じ名前で衝突の確認が出る（Redo は無人モードを効かせない）。
///
/// リンク作成はタグを動かさないので、`tag_changes` は分けずに残す側（`rest`）へ寄せる。
fn split_link_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Link {
        fs,
        dest_dir,
        mode,
        items,
        overwritten,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let settled: std::collections::HashSet<&Path> =
        info.links.settled.iter().map(PathBuf::as_path).collect();
    let (done, rest): (Vec<LinkRecordItem>, Vec<LinkRecordItem>) = items
        .iter()
        .cloned()
        .partition(|i| settled.contains(i.link.as_path()));
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let part = |items, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Link {
            fs: fs.clone(),
            dest_dir: dest_dir.clone(),
            mode: *mode,
            items,
            overwritten: overwritten.clone(),
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, Vec::new())),
        rest: Box::new(part(rest, entry.tag_changes.clone())),
    }
}

/// 削除ジョブが消したと確かに言える項目（[`TransferUndoInfo::deleted_paths`]。渡したパスのまま）。
fn trashed_set(info: &TransferUndoInfo) -> std::collections::HashSet<&Path> {
    info.deleted_paths.iter().map(PathBuf::as_path).collect()
}

/// 複製の Undo / Redo が失敗で終わったときの記録の分け方（Redo #2487 / Undo #2492）。`is_done` は
/// その項目が今回済んだか。
///
/// **Redo**: 複製ジョブは 1 件の失敗で残りを捨てず、成否に関わらず作れた分を実績
/// （`(複製元, 生成物)`）に載せる。Undo の後に利用者が片方と同じ名前の項目を作っていると、
/// やり直しは 1 件だけ作り直してもう 1 件が `AlreadyExists` で失敗する。記録の全体を Redo 側へ
/// 戻すと、**作り直した項目はどの記録にも載らず取り消せない**うえ、もう一度のやり直しでも
/// `AlreadyExists` で失敗し続ける。全体を Undo 側へ移す（一括作成と同じ扱い）と、失敗した項目の
/// 写しのタグが**利用者の同名項目**へ当たる。そこで一括リネームの部分失敗と同じく、作り直せた分を
/// Undo 側へ、残りを Redo 側へ分ける。
///
/// **Undo**: 生成物のごみ箱送りが一部で失敗する（使用中のロック等）と、全体を Undo 側へ戻した
/// 記録は次の `Z` の投入前チェック（`targets_present`）が送り済みの項目で成り立たず、記録ごと
/// 破棄される——**残った生成物は二度と取り消せず、送れた項目もやり直せない**。送れた分を
/// Redo 側へ、残りを Undo 側へ分ける。
///
/// タグの変更（写しの `Copied`）は、各項目の生成物（記録の `created`）の頂点キーの配下にあるかで
/// 振り分ける（Redo では計画上の着地。付け替えは分けた後に [`history_tag_changes`] が行う）。
/// どの項目にも属さない変更は `rest` へ寄せる——`done` へ寄せると、済まなかった項目の宛先に
/// タグが当たりうる。
///
/// 済んだかどうかは項目と同順の `is_done` で受け取る。述語（項目 → 真偽）にしないのは、連番
/// （#2677）では同じ `source` の項目が並び、項目の中身だけでは実績のどれに当たるかが決まらない
/// ため（[`duplicate_actuals`]）。
fn split_duplicate(entry: &HistoryEntry, is_done: Vec<bool>) -> HistoryOutcome {
    let OperationRecord::Duplicate { fs, items } = &entry.record else {
        return HistoryOutcome::Unchanged;
    };
    let mut done: Vec<DuplicateRecordItem> = Vec::new();
    let mut rest: Vec<DuplicateRecordItem> = Vec::new();
    for (item, is_done) in items
        .iter()
        .zip(is_done.into_iter().chain(std::iter::repeat(false)))
    {
        if is_done { &mut done } else { &mut rest }.push(item.clone());
    }
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let done_tops: Vec<String> = done
        .iter()
        .filter_map(|i| duplicate_top_key(i, &i.created))
        .collect();
    let (done_changes, rest_changes): (Vec<TagKeyChange>, Vec<TagKeyChange>) =
        entry.tag_changes.iter().cloned().partition(|c| {
            let key = match c {
                TagKeyChange::Copied { to, .. } => to,
                TagKeyChange::Forgotten { key, .. } => key,
                TagKeyChange::Moved { to, .. } => to,
            };
            done_tops
                .iter()
                .any(|top| crate::application::navigator::is_key_at_or_under(key, top))
        });
    let part = |items, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Duplicate {
            fs: fs.clone(),
            items,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, done_changes)),
        rest: Box::new(part(rest, rest_changes)),
    }
}

/// 一括フォルダー作成の Undo が失敗で終わったときの記録の分け方（#2492）。
///
/// Undo は新規に作った根（`created_roots`）をごみ箱へ送る。送れた根を Redo 側へ、残った根を
/// Undo 側へ分ける（理由は [`split_duplicate`] の Undo と同じ）。
///
/// 投入した項目（`entries`）は、**`entry_roots` が送れた根の項目を `done`、それ以外（残った根・
/// 何も作らなかった項目）を `rest`** へ振り分ける。対応で分けるのは、根がシェルの実パスで、
/// 昇格の作り直し（#2344）により入力の綴りと別名（`A` → `A (2)`）になりうるため——入力から
/// 合成したパスでは引けず、`A\x | B` で B だけ送れたときに `A\x` が送れた側へ入って、残った
/// 記録の項目が空になる。`rest` に多めに入れても、既に在る段はやり直しがスキップし、根は実績
/// から作り直すので害は無い。
///
/// `entry_roots` が `entries` と同数でない（契約違反）ときは、分けずに `Unchanged`。
///
/// 一括作成はタグを動かさないので、`tag_changes` は残す側（`rest`）へ寄せる。
fn split_create_dirs_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::CreateDirs {
        fs,
        parent,
        entries,
        created_roots,
        entry_roots,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let trashed = trashed_set(info);
    let (done_roots, rest_roots): (Vec<PathBuf>, Vec<PathBuf>) = created_roots
        .iter()
        .cloned()
        .partition(|r| trashed.contains(r.as_path()));
    if done_roots.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest_roots.is_empty() {
        return HistoryOutcome::Whole;
    }
    if entry_roots.len() != entries.len() {
        log::warn!(
            "CreateDirs の entry_roots ({}) が entries ({}) と同数でないので、記録を分けない",
            entry_roots.len(),
            entries.len()
        );
        return HistoryOutcome::Unchanged;
    }
    let (mut done_entries, mut done_entry_roots) = (Vec::new(), Vec::new());
    let (mut rest_entries, mut rest_entry_roots) = (Vec::new(), Vec::new());
    for (segments, root) in entries.iter().zip(entry_roots) {
        if root.as_ref().is_some_and(|r| done_roots.contains(r)) {
            done_entries.push(segments.clone());
            done_entry_roots.push(root.clone());
        } else {
            rest_entries.push(segments.clone());
            rest_entry_roots.push(root.clone());
        }
    }
    let part = |entries, created_roots, entry_roots, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::CreateDirs {
            fs: fs.clone(),
            parent: parent.clone(),
            entries,
            created_roots,
            entry_roots,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_entries, done_roots, done_entry_roots, Vec::new())),
        rest: Box::new(part(
            rest_entries,
            rest_roots,
            rest_entry_roots,
            entry.tag_changes.clone(),
        )),
    }
}

/// ショートカット作成の Undo が失敗で終わったときの記録の分け方（#2492）。生成した `.lnk` の
/// うち、ごみ箱へ送れたものを Redo 側へ、残ったものを Undo 側へ分ける（理由は
/// [`split_duplicate`] の Undo と同じ）。ショートカット作成はタグを動かさないので、
/// `tag_changes` は残す側（`rest`）へ寄せる。
fn split_shortcut_undo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Shortcut { fs, items } = &entry.record else {
        return HistoryOutcome::Unchanged;
    };
    let trashed = trashed_set(info);
    let (done, rest): (Vec<_>, Vec<_>) = items
        .iter()
        .cloned()
        .partition(|(_, lnk): &(PathBuf, PathBuf)| trashed.contains(lnk.as_path()));
    if done.is_empty() {
        return HistoryOutcome::Unchanged;
    }
    if rest.is_empty() {
        return HistoryOutcome::Whole;
    }
    let part = |items, tag_changes| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Shortcut {
            fs: fs.clone(),
            items,
        },
        tag_changes,
        tag_spans: None,
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done, Vec::new())),
        rest: Box::new(part(rest, entry.tag_changes.clone())),
    }
}

/// コピーの Undo / Redo が一部の項目だけで終わったときの記録の分け方（Undo #2495 / Redo #2513・
/// 成功でも［スキップ］した項目が残るとき #2514）。
///
/// **Undo**: 生成した宛先のうち、ごみ箱へ送れたものを Redo 側へ、残ったものを Undo 側へ分ける
/// （理由は [`split_duplicate`] の Undo と同じ）。済みの判定は削除ジョブの `deleted_paths`。
///
/// **Redo**: コピーのやり直しは 1 件の失敗で残りを捨てず、作り直せた分を実績 `(出所, 着地)` に
/// 載せる。記録の全体を Redo 側へ戻すと、**作り直した宛先はどの記録にも載らず取り消せない**うえ、
/// 次のやり直しがその宛先と衝突する（複製の Redo #2487 と同じ型）。作り直せた分を Undo 側へ、
/// 残りを Redo 側へ分ける。済みの判定は実績の左——やり直しへ渡した出所 `src` で、渡したパスの
/// まま返る（[`split_move`] の Redo と同じ）。着地（実績の右）が記録の宛先と違う項目
/// （衝突回避の別名）も済みで、Undo へ積む前に [`rebuild_copy_landings`] が宛先を着地へ直す。
/// 上書きの確認で［スキップ］した項目は成功でも実績に載らず、残り（Redo 側）になる（#2514）。
/// 既存物への着地（結合・上書き）と、衝突したフォルダーへの降下の扱いは [`split_copy_redo`]（#2521）。
///
/// 前向きの配置 `placements`（出所キー）は項目と一緒に動かす——やり直しが同じ配置で運び直す。
/// タグの写し（`Copied`）は区切り `tag_spans` で振り分ける（[`partition_tag_changes`]）。キーの
/// 照合では、配下だけタグ付きの項目（頂点の写しが無い）や検索結果の同名を区別できないので、
/// 前向きに記録した項目ごとの件数で分ける（[`HistoryEntry::tag_spans`] と同じ理由）。
fn split_copy(entry: &HistoryEntry, undo: bool, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        placements,
        descendant_landings,
        src_names,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    if !undo {
        return split_copy_redo(entry, info);
    }
    let trashed = trashed_set(info);
    let is_done: Vec<bool> = items
        .iter()
        .map(|(_, dest)| trashed.contains(dest.as_path()))
        .collect();
    if let Some(outcome) = whole_or_unchanged(&is_done) {
        return outcome;
    }
    let (done_items, rest_items) = partition_by(items, &is_done);
    let (done_tags, rest_tags) = partition_tag_changes(entry, &is_done);
    let part = |items: Vec<(PathBuf, PathBuf)>, (tag_changes, tag_spans): TagPart| {
        let srcs: std::collections::HashSet<&Path> =
            items.iter().map(|(src, _)| src.as_path()).collect();
        HistoryEntry {
            meta: entry.meta,
            record: OperationRecord::Copy {
                src_fs: src_fs.clone(),
                dest_fs: dest_fs.clone(),
                dest_dir: dest_dir.clone(),
                placements: placements.only(&srcs),
                descendant_landings: descendant_landings
                    .iter()
                    .filter(|(src, _)| srcs.contains(src.as_path()))
                    .map(|(src, landed)| (src.clone(), landed.clone()))
                    .collect(),
                src_names: src_names
                    .iter()
                    .filter(|(src, _)| srcs.contains(src.as_path()))
                    .map(|(src, name)| (src.clone(), name.clone()))
                    .collect(),
                items,
            },
            tag_changes,
            tag_spans,
        }
    };
    HistoryOutcome::Partial {
        done: Box::new(part(done_items, done_tags)),
        rest: Box::new(part(rest_items, rest_tags)),
    }
}

/// コピーのやり直し・移動の Undo / Redo で、記録の 1 項目がどうなったか（[`split_copy_redo`] /
/// [`split_move`]）。「送った側」はコピーと移動の Redo なら出所、移動の Undo なら宛先。
enum TransferStepFate {
    /// 送った側自身が実績に載った（別名の着地を含む）。向こう側のスタックへ。
    Done,
    /// 衝突したフォルダーへ降りて、配下を運んだ（#2521 / #2527）。運んだ子の項目
    /// `(子の出所, 子の宛先)`（実績に載らなかった側は計画上のパス）へ展開して向こう側へ。
    Expanded(Vec<(PathBuf, PathBuf)>),
    /// 運べなかった・［スキップ］した。元のスタックへ。
    Rest,
    /// 既存物へ着地した（上書き・フォルダーの結合）。どちらの側にも載せない（取り消せない）。
    Landed,
}

/// コピーのやり直し（Redo）の記録の分け方（#2513 / #2514 / #2521）。[`split_copy`] の Redo 側。
///
/// 項目ごとに 3 通りに分ける（[`TransferStepFate`]）:
///
/// - **済み**: 出所自身が実績の左に載った。別名に着地した項目も済みで、Undo へ積む前に
///   [`rebuild_copy_landings`] が宛先を着地へ直す。
/// - **既存物へ着地した**（`TransferUndoInfo::overwritten`）: OS の確認でフォルダーの結合を承認
///   した・［置き換え］を選んだ。実績は `(d, D\d)` で済みと見分けがつかないが、記録の宛先は
///   **利用者の既存物**で、Undo へ移すと次の `Z` が利用者の中身ごとごみ箱へ送る。前向きの結合・
///   上書きが `Opaque` になるのと同じく**取り消せない事実**として、どちらの記録からも外す。Redo に
///   残すと次の `Y` が同じ結合・上書きをやり直す（無人の上書きなら、その後の利用者の編集を黙って
///   上書きし直す）。済んだ側が空になるときは `Opaque` を Undo へ積む——何も積まないと、直後の
///   `Z` が一つ前の無関係な操作を取り消す（#541 の柱。PR 前セルフレビュー medium）。
/// - **降りた**: 無人モード（スキップ・両方残す）は衝突したフォルダーへ降りて子を運ぶ
///   （`expand_colliding_folders`）。実績の左は配下で、出所自身は載らない。運んだ子へ記録を
///   展開する——フォルダーごと済みにすると記録の宛先（利用者の既存フォルダー）を次の `Z` が
///   中身ごとごみ箱へ送り（PR#2520 レビュー P1）、Redo に残すと運んだ子が取り消せない。
///   スキップした子は実績に載らないので展開されない（利用者の既存物なので載せない）。
///
/// 展開した子の配置は、次の `Y` が同じ場所へ運ぶよう `dest_dir` からのセグメント列で持つ:
/// フォルダーの配置 ＋ フォルダーの宛先の名前 ＋ 出所側の中間セグメント。出所側で割ってよいのは、
/// 衝突したフォルダーへの降下がローカル同士のシェル転送（`expand_colliding_folders`）でしか
/// 起きないから。FS 跨ぎのコピー（#2781）は既存のフォルダーへ結合して `overwritten` に載る。
///
/// タグの写しは項目ごとの区切り `tag_spans` で項目へ割り当て、展開した項目のぶんは運んだ子の
/// 配下のものだけを子ごとに振り分ける（[`tag_follow::partition_copies_under`]）。降りたフォルダー
/// 自身とスキップした子の写しは捨てる（利用者の物にタグを付けない）。
fn split_copy_redo(entry: &HistoryEntry, info: &TransferUndoInfo) -> HistoryOutcome {
    let OperationRecord::Copy {
        src_fs,
        dest_fs,
        dest_dir,
        items,
        placements,
        descendant_landings,
        src_names,
    } = &entry.record
    else {
        return HistoryOutcome::Unchanged;
    };
    let actual = actual_index(info);
    let overwritten: std::collections::HashSet<&Path> =
        info.overwritten.iter().map(PathBuf::as_path).collect();
    let fates: Vec<TransferStepFate> = items
        .iter()
        .map(|(src, dest)| {
            if actual.contains_key(src.as_path()) {
                return if overwritten.contains(src.as_path()) {
                    TransferStepFate::Landed
                } else {
                    TransferStepFate::Done
                };
            }
            let children: Vec<(PathBuf, PathBuf)> = info
                .items
                .iter()
                .filter(|(from, _)| !overwritten.contains(from.as_path()))
                .filter_map(|(from, _)| {
                    let rel = from.strip_prefix(src).ok()?;
                    (!rel.as_os_str().is_empty()).then(|| (from.clone(), dest.join(rel)))
                })
                .collect();
            if children.is_empty() {
                TransferStepFate::Rest
            } else {
                TransferStepFate::Expanded(children)
            }
        })
        .collect();
    let expanded = fates
        .iter()
        .any(|f| matches!(f, TransferStepFate::Expanded(_)));
    // 既存物への着地はこのジョブの実績にしか現れないので、記録の項目自身でも降りた先の子でも、
    // `overwritten` が空でなければ取り消せない変更が起きている。
    let landed = !info.overwritten.is_empty();
    if !expanded && !landed {
        let is_done: Vec<bool> = fates
            .iter()
            .map(|f| matches!(f, TransferStepFate::Done))
            .collect();
        if let Some(outcome) = whole_or_unchanged(&is_done) {
            return outcome;
        }
    }

    // 項目ごとのタグの変更。区切りが整合しなければ、済んだ側へは何も当てず、全部を残る側へ置く。
    let (spans_ok, slices) = item_tag_slices(entry, items.len());
    if !spans_ok && !entry.tag_changes.is_empty() {
        log::warn!("コピーのやり直しを分けたが、タグ変更の区切りが無いため済んだ側へは当てない");
    }

    let mut done = TransferStepSide::default();
    let mut rest = TransferStepSide::default();
    let copy_placement = |to: &mut ItemPlacements, src: &PathBuf| {
        if let Some(rel) = placements.rel_dirs.get(src) {
            to.rel_dirs.insert(src.clone(), rel.clone());
        }
        if let Some(name) = placements.dest_names.get(src) {
            to.dest_names.insert(src.clone(), name.clone());
        }
    };
    for (((src, dest), fate), slice) in items.iter().zip(&fates).zip(&slices) {
        match fate {
            TransferStepFate::Landed => {}
            TransferStepFate::Done | TransferStepFate::Rest => {
                let side = if matches!(fate, TransferStepFate::Done) {
                    &mut done
                } else {
                    &mut rest
                };
                side.items.push((src.clone(), dest.clone()));
                copy_placement(&mut side.placements, src);
                if let Some(landed) = descendant_landings.get(src) {
                    side.descendant_landings.insert(src.clone(), landed.clone());
                }
                if let Some(name) = src_names.get(src) {
                    side.src_names.insert(src.clone(), name.clone());
                }
                side.tag_changes.extend_from_slice(slice);
                side.tag_spans.push(slice.len());
            }
            TransferStepFate::Expanded(children) => {
                let tops: Vec<PathBuf> = children.iter().map(|(_, at)| at.clone()).collect();
                let groups = tag_follow::partition_copies_under(slice, &tops);
                let mut base = placements.rel_dirs.get(src).cloned().unwrap_or_default();
                base.push(name_of(dest, String::new()));
                for ((child_src, child_dest), group) in children.iter().zip(groups) {
                    let mut rel = base.clone();
                    if let Some(mid) = child_src.parent().and_then(|p| p.strip_prefix(src).ok()) {
                        rel.extend(
                            mid.components()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
                        );
                    }
                    done.items.push((child_src.clone(), child_dest.clone()));
                    done.placements.rel_dirs.insert(child_src.clone(), rel);
                    done.tag_spans.push(group.len());
                    done.tag_changes.extend(group);
                }
            }
        }
    }
    let part = |side: TransferStepSide| HistoryEntry {
        meta: entry.meta,
        record: OperationRecord::Copy {
            src_fs: src_fs.clone(),
            dest_fs: dest_fs.clone(),
            dest_dir: dest_dir.clone(),
            items: side.items,
            placements: side.placements,
            descendant_landings: side.descendant_landings,
            src_names: side.src_names,
        },
        tag_changes: side.tag_changes,
        tag_spans: Some(side.tag_spans),
    };
    let done_is_empty = done.items.is_empty();
    finish_transfer_step(
        entry,
        part(done),
        part(rest),
        done_is_empty,
        spans_ok,
        file_op::COPY_ITEMS,
    )
}

/// 記録の項目ごとのタグ変更の切れ端（`tag_spans` の順）と、区切りが整合したか。整合しない
/// （無い・項目数や合計が合わない）と、どの変更がどの項目のものか決められないので、切れ端は
/// すべて空で `false`。
fn item_tag_slices(entry: &HistoryEntry, item_count: usize) -> (bool, Vec<&[TagKeyChange]>) {
    let spans = entry
        .tag_spans
        .as_ref()
        .filter(|s| s.len() == item_count && s.iter().sum::<usize>() == entry.tag_changes.len());
    let mut offset = 0;
    let slices = (0..item_count)
        .map(|i| {
            let n = spans.map_or(0, |s| s[i]);
            let range = &entry.tag_changes[offset..offset + n];
            offset += n;
            range
        })
        .collect();
    (spans.is_some(), slices)
}

/// [`split_copy_redo`] / [`split_move`] が組んだ両側の記録から、結果を決める。
///
/// 済んだ側が空（既存物への着地だけ）なら `Opaque` を積む——何も積まないと、直後の操作が一つ前の
/// 無関係な操作を取り消す。区切りが整合しなければ済んだ側のタグを捨て、残る側へ全部を置く（残る側が
/// 空なら当てる先が無く捨てる）。残る側が空なら `Rewritten`、そうでなければ `Partial`。
fn finish_transfer_step(
    entry: &HistoryEntry,
    mut done: HistoryEntry,
    mut rest: HistoryEntry,
    done_is_empty: bool,
    spans_ok: bool,
    op_type: usize,
) -> HistoryOutcome {
    if done_is_empty {
        // ここへ来るのは既存物への着地があったときだけ（降りた展開なら子が済んだ側に在る）。
        done = OperationRecord::Opaque { op_type }.into();
    }
    if !spans_ok {
        done.tag_changes.clear();
        done.tag_spans = None;
        // 区切りが無ければ残る側へ全部を置く。残る側が空（`Rewritten`）なら当てる先が無く捨てる。
        rest.tag_changes = entry.tag_changes.clone();
        rest.tag_spans = None;
    }
    if rest_is_empty(&rest) {
        return HistoryOutcome::Rewritten {
            done: Box::new(done),
        };
    }
    HistoryOutcome::Partial {
        done: Box::new(done),
        rest: Box::new(rest),
    }
}

/// [`split_copy_redo`] / [`split_move`] が組む片側（済んだ側・残る側）の記録の材料。
/// `undo_placements` と `acl_snapshots` は移動だけが使う。
#[derive(Default)]
struct TransferStepSide {
    items: Vec<(PathBuf, PathBuf)>,
    placements: ItemPlacements,
    undo_placements: ItemPlacements,
    acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    tag_changes: Vec<TagKeyChange>,
    tag_spans: Vec<usize>,
    /// 配下の着地（#2781）。コピーだけが使う。
    descendant_landings: HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    /// 出所での表示名（#2789。出所キー）。展開した子は載せない（衝突したフォルダーへの降下は
    /// ローカル同士のシェル転送でしか起きず——各分割関数の説明——表示はパスから名前を取る）。
    src_names: HashMap<PathBuf, String>,
}

/// [`split_copy_redo`] / [`split_move`] の残る側が空（項目が 1 件も無い）か。
fn rest_is_empty(rest: &HistoryEntry) -> bool {
    matches!(
        &rest.record,
        OperationRecord::Copy { items, .. } | OperationRecord::Move { items, .. }
            if items.is_empty()
    )
}

/// Undo で戻せない（上書きして作った）リンクの件数（#2380）。`Link` 以外は 0。
fn link_undo_overwritten_count(record: &OperationRecord) -> usize {
    match record {
        OperationRecord::Link { overwritten, .. } => overwritten.len(),
        _ => 0,
    }
}

/// `path` の表示名。名前が取れなければ `fallback`（ルートなど）。
fn name_of(path: &Path, fallback: String) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(fallback)
}

/// 記録した `(出所, 宛先)` 対から**出所**だけを取り出す。Redo（前向きのやり直し）が触る側。
fn srcs_of(items: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    items.iter().map(|(src, _)| src.clone()).collect()
}

/// 記録した `(出所, 宛先)` 対から**宛先**だけを取り出す。Undo（戻し・削除）が触る側。
fn dests_of(items: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    items.iter().map(|(_, dest)| dest.clone()).collect()
}

/// 転送の記録の項目ごとの**宛先での**表示名（#2789）。Copy の Undo（宛先のごみ箱送り）・Move の
/// Undo（戻し転送）の進捗と、取り消し履歴の対象に出す。
///
/// パスが実名を語る宛先（ローカル, [`path_name`]）ではパスの末尾——衝突回避の別名（`a (2).txt`）は
/// それにしか現れない。それ以外（境界パスの末尾が ID の Google Drive / Box / MEGA など）は前向きで
/// 名乗った名前（`placements.dest_names`）、無ければ出所での表示名、それも無ければパスの末尾。
///
/// **既知の制限**: ローカル以外の宛先で衝突回避の別名（［両方残す］の `a (2).txt`）に着地した項目は、
/// 別名でなく元の名前で出る。着地の名前はストリーミング転送（`copy_one_item`）しか知らず、実績
/// （`TransferUndoInfo::items`）は宛先の境界パスしか運ばない。ID を出すよりは読める側へ倒している。
fn names_at_dest(
    dest_fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, PathBuf)],
    placements: &ItemPlacements,
    src_names: &HashMap<PathBuf, String>,
) -> Vec<String> {
    items
        .iter()
        .map(|(src, dest)| {
            path_name(dest_fs, dest)
                .or_else(|| placements.dest_names.get(src).cloned())
                .or_else(|| src_names.get(src).cloned())
                .unwrap_or_else(|| name_of(dest, String::new()))
        })
        .collect()
}

/// 転送の記録の項目ごとの**出所での**表示名（#2789）。Redo（前向きのやり直し）の進捗に出す。
/// 規則は [`names_at_dest`] と同じ（実名を語るパスならその末尾、無ければ記録した名前）。
fn names_at_src(
    src_fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, PathBuf)],
    src_names: &HashMap<PathBuf, String>,
) -> Vec<String> {
    items
        .iter()
        .map(|(src, _)| {
            path_name(src_fs, src)
                .or_else(|| src_names.get(src).cloned())
                .unwrap_or_else(|| name_of(src, String::new()))
        })
        .collect()
}

/// Copy / Move の Undo が投入する項目列（#2789）。Copy は生成した宛先群（ごみ箱送り）、Move は
/// 宛先群を記録した戻し先の配置つき（戻し転送, #2030）。どちらも進捗の名前は [`names_at_dest`]。
/// 転送以外の記録は空。
fn undo_transfer_sources(record: &OperationRecord) -> Vec<TransferSource> {
    match record {
        OperationRecord::Copy {
            dest_fs,
            items,
            placements,
            src_names,
            ..
        } => TransferSource::all_from(
            dests_of(items),
            names_at_dest(dest_fs, items, placements, src_names),
            dest_fs,
        ),
        // 戻し転送の出所は「生成物のある宛先 FS」で 1 つ（レコードが可逆＝単一 FS の
        // 転送であることは `build_transfer_record` が保証している, #1644）。
        OperationRecord::Move {
            dest_fs,
            items,
            placements,
            undo_placements,
            src_names,
            ..
        } => placed_sources(
            dests_of(items),
            names_at_dest(dest_fs, items, placements, src_names),
            dest_fs,
            undo_placements,
        ),
        _ => Vec::new(),
    }
}

/// Copy / Move の Redo が投入する項目列（#2789）。出所群を前向きの配置つきで（#1645）、進捗の名前は
/// [`names_at_src`]。転送以外の記録は空。
fn redo_transfer_sources(record: &OperationRecord) -> Vec<TransferSource> {
    match record {
        OperationRecord::Copy {
            src_fs,
            items,
            placements,
            src_names,
            ..
        }
        | OperationRecord::Move {
            src_fs,
            items,
            placements,
            src_names,
            ..
        } => placed_sources(
            srcs_of(items),
            names_at_src(src_fs, items, src_names),
            src_fs,
            placements,
        ),
        _ => Vec::new(),
    }
}

impl OperationRecord {
    /// Copy / Move の項目ごとの宛先での表示名（#2789。[`names_at_dest`]）。取り消し履歴の対象列が
    /// 使う。転送以外の記録は `None`。
    pub fn transfer_dest_names(&self) -> Option<Vec<String>> {
        match self {
            OperationRecord::Copy {
                dest_fs,
                items,
                placements,
                src_names,
                ..
            }
            | OperationRecord::Move {
                dest_fs,
                items,
                placements,
                src_names,
                ..
            } => Some(names_at_dest(dest_fs, items, placements, src_names)),
            _ => None,
        }
    }
}

/// `paths` の各要素の表示名（`file_name`）を返す。パスの末尾が実名を語る FS の記録だけに使う
/// ——転送の記録は [`names_at_dest`] / [`names_at_src`]（#2789）。
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .collect()
}

/// Undo（逆操作）か Redo（再適用）かの向き。投入前の対象存在チェックで参照する側が変わる（#561）。
#[derive(Clone, Copy)]
enum HistoryDirection {
    Undo,
    Redo,
}

/// スタック先頭レコードの投入前判定結果（#561）。
enum StepDecision {
    /// スタックが空（履歴端）。
    Empty,
    /// 先頭が非可逆（`is_undoable() == false`。`Opaque` のほか、可逆条件を満たさなかった
    /// `Delete` / `Rename` / `BatchRename` 等。判定は [`OperationRecord::is_undoable`]）。
    /// 古い操作を飛び越えない。
    NotReversible,
    /// 逆操作/再適用の対象がローカル上に不在。当該レコードを破棄して安全失敗する。
    TargetMissing,
    /// 実行可。投入する。
    Ready,
}

/// 投入前の存在チェックで「成功に必要なローカル対象」とその FS を返す（#561）。
///
/// Undo は逆操作が触る先（Rename=new_path、Create=created、Delete=ごみ箱内 trash_paths、
/// Copy/Move=生成 dest 群）、Redo は前向き再適用が触る元（Rename=old_path、Create=親/複製元、
/// Delete=復元済み paths、Copy/Move=src 群）を返す。`Opaque` はチェック対象外（`None`）。
fn target_paths(
    record: &OperationRecord,
    dir: HistoryDirection,
) -> Option<(&Arc<dyn FileSystem>, Vec<PathBuf>)> {
    use HistoryDirection::{Redo, Undo};
    let (dests, srcs) = (dests_of, srcs_of);
    match (record, dir) {
        (OperationRecord::Rename { fs, new_path, .. }, Undo) => Some((fs, vec![new_path.clone()])),
        (OperationRecord::Rename { fs, old_path, .. }, Redo) => Some((fs, vec![old_path.clone()])),
        (OperationRecord::Create { fs, created, .. }, Undo) => Some((fs, vec![created.clone()])),
        (OperationRecord::Create { fs, kind, .. }, Redo) => {
            // 再生成は「容れ物」が要る: Dir は親ディレクトリ、File/FromTemplate も親。
            let needed = match kind {
                CreateKind::Dir { parent }
                | CreateKind::File { parent }
                | CreateKind::FromTemplate { parent, .. } => Some(parent.clone()),
            };
            Some((fs, needed.into_iter().collect()))
        }
        // 複製（#1427）: Undo は生成物を消し、Redo は複製元が在ることを要する。
        (OperationRecord::Duplicate { fs, items, .. }, Undo) => {
            Some((fs, items.iter().map(|i| i.created.clone()).collect()))
        }
        (OperationRecord::Duplicate { fs, items, .. }, Redo) => {
            Some((fs, items.iter().map(|i| i.item.source.clone()).collect()))
        }
        // 一括フォルダー作成（#1365）: Undo は新規に作った根が在ることを要し、Redo は
        // 作成先の親が在ることを要する。
        (
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            },
            Undo,
        ) => Some((fs, created_roots.clone())),
        (OperationRecord::CreateDirs { fs, parent, .. }, Redo) => Some((fs, vec![parent.clone()])),
        // ファイル一括作成（#2678）: Undo は生成物が在ることを要し、Redo は作成先が在ることを要する。
        (OperationRecord::CreateFiles { fs, created, .. }, Undo) => Some((fs, created.clone())),
        (OperationRecord::CreateFiles { fs, parent, .. }, Redo) => Some((fs, vec![parent.clone()])),
        // 仮想ごみ箱（#1434）の分は退避先（ローカル）に在ることを要する。期限切れで掃除された
        // 退避単位はここで不在になり、記録ごと破棄される（ジョブを投げて失敗し続けない）。
        // 同じ記録のシェルのごみ箱内パスは見ない——部分失敗で先に戻った分が不在になり、まだ
        // 戻せる退避の分まで記録ごと捨てることになる（シェル側の不在はジョブが失敗で返す）。
        (
            OperationRecord::Delete {
                virtual_trash: Some(v),
                ..
            },
            Undo,
        ) => Some((&v.local_fs, dests_of(&v.items))),
        (
            OperationRecord::Delete {
                fs, trash_paths, ..
            },
            Undo,
        ) => Some((fs, trash_paths.clone())),
        (OperationRecord::Delete { fs, paths, .. }, Redo) => Some((fs, paths.clone())),
        (OperationRecord::Copy { dest_fs, items, .. }, Undo) => Some((dest_fs, dests(items))),
        (OperationRecord::Copy { src_fs, items, .. }, Redo) => Some((src_fs, srcs(items))),
        (OperationRecord::Move { dest_fs, items, .. }, Undo) => Some((dest_fs, dests(items))),
        (OperationRecord::Move { src_fs, items, .. }, Redo) => Some((src_fs, srcs(items))),
        // Shortcut: Undo は生成した .lnk（dest）を削除、Redo はリンク先（src）が要る。
        (OperationRecord::Shortcut { fs, items }, Undo) => Some((fs, dests(items))),
        (OperationRecord::Shortcut { fs, items }, Redo) => Some((fs, srcs(items))),
        // リンク（#1342）: Redo はリンク先（src）が要る。Undo は事前に確かめない（#2369）——
        // Undo のジョブが項目ごとに控えと照合し、確かに無いものは片付いた扱いにする。ここで
        // 1 件の不在を理由に記録ごと捨てると、同じ記録の残りのリンク（巻き戻しで残ったか
        // 確かめられなかったリンクは実際に消えていることがある）まで取り消せなくなる。
        (OperationRecord::Link { .. }, Undo) => None,
        (OperationRecord::Link { fs, items, .. }, Redo) => {
            Some((fs, items.iter().map(|i| i.target.clone()).collect()))
        }
        // 一括リネーム（#935）: Undo は改名後の全パス、Redo は改名前の全パスが揃っている必要がある。
        (OperationRecord::BatchRename { fs, undo }, Undo) => Some((
            fs,
            undo.entries.iter().map(|e| e.new_path.clone()).collect(),
        )),
        (OperationRecord::BatchRename { fs, undo }, Redo) => Some((
            fs,
            undo.entries.iter().map(|e| e.old_path.clone()).collect(),
        )),
        // 属性/タイムスタンプ一括変更（#939）: Undo/Redo とも各項目のパスがその場に在ることが条件。
        (OperationRecord::SetAttributes { fs, items }, _) => {
            Some((fs, items.iter().map(|i| i.path.clone()).collect()))
        }
        (OperationRecord::UpdateTimestamps { fs, items }, _) => {
            Some((fs, items.iter().map(|i| i.path.clone()).collect()))
        }
        // 画像の回転（#2016）: Undo/Redo とも回したファイルがその場に在ることが条件。
        (OperationRecord::RotateImages { fs, items, .. }, _) => Some((fs, items.clone())),
        (OperationRecord::Opaque { .. }, _) => None,
    }
}

/// 逆操作/再適用の投入前に、対象がローカル FS 上に存在するか確認する（#561 堅牢化の中核）。
///
/// 外部要因で対象が消えている場合、ジョブを投入してもハード失敗し、`apply_completion` の押し戻しで
/// 同じレコードを無限リトライしてスタックが詰まる。投入前に検出して当該レコードを破棄するための判定。
/// クラウド FS（ごみ箱能力なし）は `exists()` がネットワーク I/O で UI を塞ぐため確認をスキップし
/// （`true` を返し）、従来どおりジョブ失敗経路に委ねる。存在確認のみで厳密な同一性確認はしない。
///
/// 存在確認は [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists)
/// を使う。`Ok(false)`（確かに無い）だけを対象不在として
/// レコードを破棄する。`Err`（NAS の瞬断など「分からない」）はレコードを残し、従来どおりジョブ
/// 失敗経路に委ねる——失敗した Undo/Redo は `apply_completion` がレコードをスタックへ戻すので、
/// 接続が戻ってから再度 `Z` で取り消せる。`bool` の `exists` で畳むと瞬断の瞬間に履歴が恒久的に
/// 消えていた（#2140）。
fn targets_present(record: &OperationRecord, dir: HistoryDirection) -> bool {
    let Some((fs, paths)) = target_paths(record, dir) else {
        return true;
    };
    // ローカル（ごみ箱能力あり）のみ事前確認。クラウドはスキップ。
    if fs.as_shell_actionable().is_none() {
        return true;
    }
    paths.iter().all(|p| !matches!(fs.try_exists(p), Ok(false)))
}

/// move の Undo の戻し先となる「コピー元ディレクトリ」を FS 境界形で決める（#542）。
///
/// 選択経路でコピー元の親が異なる:
/// - **ListView**: 選択項目は現在ディレクトリの子なので、戻し先は現在ディレクトリ自身。
/// - **TreeView**: 選択ノード自体が move 対象なので、戻し先はその親。ツリー選択時はリストが
///   ノード自身へナビゲートしており `current_path` がノードと一致しうるため、ノードの
///   `VirtualPath::parent()` から親を導く（GD の segments も正しく辿れる）。親が取れない
///   （ルート選択等）場合は現在ディレクトリにフォールバックする。
///
/// 戻り値は転送ジョブの**宛先ディレクトリ**として source FS へ渡るので、必ず
/// [`VirtualPath::fs_boundary_path`] で落とす（#963）。`to_path_buf()` は接続型（SFTP / FTP /
/// WebDAV / S3）で**正規 URL**、アーカイブで `書庫.zip\内部パス` を返すため、そのまま渡すと
/// `sftp://user@host/upload` をサーバーパスとして送ることになる（#870 と同じ形。PR #1555 レビュー指摘）。
/// ローカル・ID ベース（GD は実フォルダー ID）では両者は同値なので挙動は変わらない。
pub(crate) fn source_parent_dir(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> PathBuf {
    source_parent_location(focused, current_path, tree_selected).fs_boundary_path()
}

/// 出所ディレクトリの**ロケーション**（#1319）。[`source_parent_dir`] はこれを FS 境界形へ
/// 落としたもの。
///
/// タグの同一性キーは境界パスからは組めない——接続型 FS の境界形は `/home/alice` で、
/// 正規 URL（`sftp://host/home/alice`）と別物だから。落とす前の値が要るのはそのため。
pub(crate) fn source_parent_location(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> VirtualPath {
    match focused {
        FocusedPane::TreeView => tree_selected
            .and_then(tree_node_parent_location)
            // セクション疑似ルート（cloud:// 等, #656）が親になるルート級ノードは、
            // 実 FS ディレクトリを戻し先にできないため現在ディレクトリへフォールバックする。
            .unwrap_or_else(|| current_path.clone()),
        FocusedPane::ListView => current_path.clone(),
    }
}

/// ツリーのノードの**親フォルダーのロケーション**（#542 / #2086）。
///
/// セクション疑似ルート（`drives://` / `cloud://` 等, #656）が親になるルート級ノードは、
/// 実 FS のディレクトリを親にできないので `None`。
pub(crate) fn tree_node_parent_location(node: &VirtualPath) -> Option<VirtualPath> {
    node.parent().filter(|p| {
        // サーバーだけの UNC（`\\server`）とシェルの「ネットワーク」ノードも実フォルダーでは
        // ないので戻し先にしない（UNC 共有ルートの親がサーバーになった, #1489）。
        !matches!(p, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
            && !matches!(p, VirtualPath::Physical(pb)
                if pb.to_string_lossy().contains("://")
                    || crate::domain::virtual_path::unc_server_root(pb).is_some())
    })
}

/// 転送の項目列を、記録した配置ごと組み直す（#1645 / #1479 / #2030）。`paths` を引ける形で
/// `placements` を渡すこと（前向きなら出所パス、戻し転送なら宛先パス）。
///
/// **配置まで復元する。** `dest_dir` だけを渡すと階層再現の Redo が平坦化し、集中複写の Redo は
/// 元の名前へ戻る。どちらも別フォルダーの同名ファイルが 1 つの宛先で衝突する——この機能が防ぐ
/// はずのものが Redo でだけ起きる。戻し転送（#2030）でも同じで、配置を載せないと階層に散って
/// いた n 件が 1 か所へ畳んだ名前で吐き出される。記録に無いパス（従来の転送）は空のまま
/// ＝宛先直下・そのパスの名前。
///
/// `names` は `paths` と同順の進捗用の表示名（#2789。[`names_at_src`] / [`names_at_dest`]）。
/// パスの末尾からは作らない——ID ベース FS では末尾が ID で、進捗に ID が出る。
fn placed_sources(
    paths: Vec<PathBuf>,
    names: Vec<String>,
    fs: &Arc<dyn FileSystem>,
    placements: &ItemPlacements,
) -> Vec<TransferSource> {
    TransferSource::all_from(paths, names, fs)
        .into_iter()
        .map(|source| {
            let rel = placements
                .rel_dirs
                .get(&source.path)
                .cloned()
                .unwrap_or_default();
            let dest_name = placements.dest_names.get(&source.path).cloned();
            source.with_rel_segments(rel).with_dest_name(dest_name)
        })
        .collect()
}

/// 降下集約（#1984）を含む転送の**前向きの配置**（Redo 用）を実績から写す（#2033）。
///
/// 材料は展開時（`expand_descended`）に積まれた [`DescendedPlacement`]。投入時の
/// [`PendingTransfer::placements`] では引けない——あちらのキーは**展開前のフォルダー**で、
/// `items` の `src` は**展開後のファイル**なので必ず miss し、畳んだ名前を失って宛先直下へ
/// 平坦化する（#1645 の「記録・逆操作・再適用の 3 つを数える」）。
///
/// **実績に無い項目が 1 件でもあれば `None`。** ジョブが運んだのに配置を持ち帰らなかった
/// （＝この経路を通っていない）ということなので、導けたことにしない。
fn descended_forward(
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> Option<ItemPlacements> {
    let mut forward = ItemPlacements::default();
    for (src, _) in items {
        let placed = placements.get(src)?;
        if !placed.dest_rel_dir.is_empty() {
            forward
                .rel_dirs
                .insert(src.clone(), placed.dest_rel_dir.clone());
        }
        if let Some(name) = &placed.dest_name {
            forward.dest_names.insert(src.clone(), name.clone());
        }
    }
    Some(forward)
}

/// 降下集約（#1984）を含む move の**戻し先の配置**を実績から写す（#2030 / #2033）。
/// キーは宛先パスで、値は `src_parent` から元の親までのセグメント列と元の名前。
///
/// # 綴りを割って導かない
///
/// #2030 はここを実績パスの `strip_prefix` で導いていたが、それが成立するのは**境界パスの
/// セグメントが復号済みの実名である FS だけ**だった。倒れ方が 2 通りあり、どちらも
/// `None`（＝非可逆）へ倒すしかなかった:
///
/// - **フラット id のクラウド**（`gdrive://{id}` / `box://{id}`）… 境界形が末尾の id 単体なので
///   親子に包含関係が無く、`strip_prefix` が必ず外れる。
/// - **https:// URL のクラウド**（SharePoint / OneDrive / Dropbox）… 割れはするが、割れた
///   セグメントが**パーセントエンコード済みで実名ではない**（`Photo Album` は `Photo%20Album`）。
///   これを実名として `ensure_dest_subdir` へ渡すと Graph は**その綴りのフォルダーを作って
///   成功を返す**——「戻せない」より悪い「別の場所へ戻して成功を名乗る」になる。
///
/// **綴りを割るのをやめ、実名を実績として運ぶ形にした**（#2033）。展開時に FS が返した名前を
/// [`DescendedPlacement::origin`] がそのまま持っているので、境界パスの綴りを一度も読まない
/// ——上の 2 つはどちらも同じ経路で扱える。
///
/// 導けない項目（[`DescendedPlacement::origin`] が `None`）が 1 件でもあれば `None`。半端に
/// 導いた場所へ戻すのは、戻さないより悪い。判断の材料と理由は
/// `job_manager::flatten_descend::origin_of` に 1 か所だけ置いてある。
fn descended_backward(
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> Option<ItemPlacements> {
    let mut backward = ItemPlacements::default();
    for (src, dest) in items {
        let origin = placements.get(src)?.origin.as_ref()?;
        if !origin.rel_dir.is_empty() {
            backward
                .rel_dirs
                .insert(dest.clone(), origin.rel_dir.clone());
        }
        backward
            .dest_names
            .insert(dest.clone(), origin.name.clone());
    }
    Some(backward)
}

/// copy の記録が持つ**前向きの配置**を決める（#2033）。
///
/// 降下集約（#1984）を含む copy でも Redo は配置を要る——投入時の
/// [`PendingTransfer::placements`] のキーは**展開前のフォルダー**なので、展開後のファイルでは
/// 引けずに Redo だけが宛先直下へ元の名前で落ちる（別フォルダーの同名ファイルが 1 つの宛先で
/// 衝突する＝この機能が防ぐはずのもの）。move 側は #2030 が直したが、copy 側はそのままだった。
///
/// **導けなくても記録は落とさない**（move との違い）。copy の Undo は生成物をごみ箱送りする
/// だけで戻し先を要さないので、失われるのは Redo の配置だけ——そこで `Opaque` へ倒すと、
/// 取り消せるはずのコピーまで履歴から消える。
fn copy_placements(
    descended: bool,
    forward: ItemPlacements,
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> ItemPlacements {
    if !descended {
        return forward;
    }
    descended_forward(items, placements).unwrap_or(forward)
}

/// move の記録が持つ 2 つの配置（前向き / 戻し先）を決める（#2030 / #2033）。**どちらか片方でも
/// 導けなければ `None`** で、呼び出し側はそれを非可逆へ倒す。
///
/// 降下集約（#1984）を含まない転送は投入時の値をそのまま通し、戻し先は空＝従来の戻し方
/// （`src_parent` の直下へ宛先で名乗っていた名前のまま）。**そこへ導出を課してはいけない**
/// ——パスの包含関係を持たないフラット id のクラウドでは普通の move まで非可逆へ落ちる。
fn transfer_placements(
    descended: bool,
    forward: ItemPlacements,
    items: &[(PathBuf, PathBuf)],
    placements: &HashMap<PathBuf, DescendedPlacement>,
) -> Option<(ItemPlacements, ItemPlacements)> {
    if !descended {
        return Some((forward, ItemPlacements::default()));
    }
    Some((
        descended_forward(items, placements)?,
        descended_backward(items, placements)?,
    ))
}

/// 記録の項目ごとの出所での表示名を決める（#2789）。降下集約（#1984）で展開された項目は投入時の
/// 名前（キーが展開前のフォルダー）では引けないので、展開時に FS が返した実名
/// （[`DescendOrigin::name`](crate::domain::file_system::DescendOrigin::name)）を先に見る。
/// どちらも無い項目は載せない（表示はパスの末尾へ落ちる）。
fn record_src_names(
    items: &[(PathBuf, PathBuf)],
    submitted: &HashMap<PathBuf, String>,
    descended: &HashMap<PathBuf, DescendedPlacement>,
) -> HashMap<PathBuf, String> {
    items
        .iter()
        .filter_map(|(src, _)| {
            descended
                .get(src)
                .and_then(|p| p.origin.as_ref())
                .map(|o| o.name.clone())
                .or_else(|| submitted.get(src).cloned())
                .map(|name| (src.clone(), name))
        })
        .collect()
}

/// 移動の後始末（#2029）が消した出所フォルダーを、記録の [`RemovedDir`] へ写す（#2784）。
/// `rel_dir` は `src_parent` からの階層 `[top_name] + sub_dirs`。
fn removed_dirs_of(sources: &[crate::application::job_manager::RemovedSource]) -> Vec<RemovedDir> {
    sources
        .iter()
        .map(|r| RemovedDir {
            path: r.path.clone(),
            rel_dir: std::iter::once(r.top_name.clone())
                .chain(r.sub_dirs.iter().cloned())
                .collect(),
        })
        .collect()
}

/// `PendingTransfer` と完了時の `TransferUndoInfo` から Copy/Move レコードを確定する（#560）。
///
/// 可逆条件を満たさない場合は記録のみの `Opaque` を返す。move は同一 FS（ごみ箱能力あり,
/// #560）と FS 跨ぎ（戻し転送で取り消し, #542）の双方が可逆で、戻し先には投入時に捕捉した
/// `src_dir` を使う。copy は宛先が生成物を戻せるごみ箱へ送れる FS（[`restores_deleted_items`]）
/// なら出所の FS を問わず可逆（#2781）。WindowState を介さない純粋ロジック。
fn build_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    let opaque = OperationRecord::Opaque {
        op_type: if pt.is_move {
            file_op::MOVE_ITEMS
        } else {
            file_op::COPY_ITEMS
        },
    };

    let Some(info) = undo_info else {
        return opaque;
    };
    // 完全コピー＆上書きゼロ（clean）かつ宛先が判明していること。上書き・部分失敗・捕捉漏れ等は
    // 記録のみ（上書きは OS 任せで旧内容を失い Undo 復元できないため非可逆, #576）。
    if !info.clean || info.items.is_empty() {
        return opaque;
    }

    let items = info.items;
    // 後始末で消えた出所フォルダー（#2784）。移動でしか埋まらない。
    let removed_dirs = removed_dirs_of(&info.removed_sources);
    // 調整前のアクセス権（#1583）。移動でしか埋まらず、設定が既定なら空。
    let acl_snapshots = info.acl_snapshots;
    // 配下の着地（#2781）。コピーの Redo が MEGA の配下のタグを付け替える材料。
    let descendant_landings = info.descendant_items;
    // 降下集約（#1984）で展開された項目ごとの配置（#2033）。降下を含まない転送では空。
    let descended_placements = info.descended_placements;
    // 出所での表示名（#2789）。Undo / Redo の進捗と取り消し履歴の対象に出す。
    let src_names = record_src_names(&items, &pt.src_names, &descended_placements);
    // 出所が複数 FS にまたがる転送（合成一覧, #1644）は逆操作の出所 FS が定まらないので非可逆。
    let Some(src_fs) = pt.src_fs else {
        return opaque;
    };
    let same_fs = is_same_filesystem(src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // 出所が残った move（変換して書き出した項目を含む #1874）は、成功で返っても「宛先はできたが
        // 出所も残る」中間状態。dest を出所へ戻す Undo が現存する出所と衝突するため非可逆にする
        // （#2543）。失敗経路（`build_partial_transfer_record`）と同じ規則——`clean` は変換で落ちない
        // ので、ここで見ないと可逆 Move が積まれ、Undo が `.docx` をまだ在る Google ドキュメントの
        // 隣へ戻そうとする。
        if info.move_source_retained {
            return opaque;
        }
        // 同一 FS（#560）はごみ箱能力（ローカル）を要件とする。FS跨ぎ（#542）は逆 move が
        // 「戻し転送 → 戻せた項目のみ削除」の cross_fs 経路（`request_move_items` が自動選択）を
        // 通り、ごみ箱能力に依存せず双方向（local⇔cloud）で安全に取り消せるため許可する。
        // 別アカウント間も `is_same_filesystem == false` で同経路を通る。
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return opaque;
        }
        // 戻し先が一意に定まらない（複数親の外部 move, #588）ときは非可逆。
        let Some(src_parent) = pt.src_dir else {
            return opaque;
        };
        let Some((placements, undo_placements)) =
            transfer_placements(pt.descended, pt.placements, &items, &descended_placements)
        else {
            return opaque;
        };
        OperationRecord::Move {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            // 戻し先は投入時に捕捉した実ディレクトリ。ID ベース FS（GD）でも親フォルダーを
            // 正しく指すため、cloud→local 方向の Undo でも元の場所へ復元できる（#542）。
            src_parent,
            placements,
            undo_placements,
            acl_snapshots,
            verify: pt.verify,
            src_names,
            removed_dirs,
        }
    } else {
        // copy の Undo は生成した dest を宛先 FS のごみ箱へ送るだけで、出所を要さない（#2781）。
        // 要件は宛先の削除がごみ箱送りであること——シェルのごみ箱（ローカル）か、戻せるサーバー
        // 側ごみ箱（Google Drive・OneDrive 個人用・業務用・SharePoint（#2750）・Box・Dropbox・MEGA）。
        // 削除が恒久になる宛先
        // （SFTP / FTP / WebDAV / S3 / WPD）は非可逆のまま。`supports_permanent_delete` では
        // 判定しない——既定の `false` は「保証できない」で、恒久削除の WPD も `false` を返す。
        // 仮想ごみ箱（#1434）も使わない（`request_delete_items` が Undo の削除を退避しない理由）。
        if !restores_deleted_items(&pt.dest_fs) {
            return opaque;
        }
        let placements =
            copy_placements(pt.descended, pt.placements, &items, &descended_placements);
        OperationRecord::Copy {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            placements,
            descendant_landings,
            src_names,
        }
    }
}

/// 途中失敗した copy/move（#544）の「完了済みの可逆な部分集合」から手動 Undo 用の
/// Copy/Move レコードを組む。`build_transfer_record` と異なり `clean` を要求しない（失敗時は
/// 常に非 clean だが、`info.items` は完全コピー済みのトップレベル項目のみを含むため）。
/// 無人モードの降下は実績に降りた子を載せるが、それは `overwrote` が立つ（#2528）ので下の
/// 抑止で落ちる。
///
/// Explorer 準拠で部分結果は保持し、取り消したいユーザーが `Z`（Undo）で消せるようにするのが目的。
/// 安全のため上書きを伴った操作（`overwrote`）は対象外とする（上書きで消えた旧ファイルの復元は
/// Phase 2）。可逆条件（copy=宛先の削除がごみ箱送り／move=同一 FS はごみ箱能力／FS 跨ぎは戻し転送で
/// 可）を満たさない、または完了済み項目が無いときは `None`（記録せず古い Undo を塞がない）。
/// WindowState を介さない純粋ロジック。
fn build_partial_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let info = undo_info?;
    if info.items.is_empty() || info.overwrote {
        return None;
    }
    let items = info.items;
    // 後始末で消えた出所フォルダー（#2784）。規約は `build_transfer_record` と同じ。
    let removed_dirs = removed_dirs_of(&info.removed_sources);
    // 途中失敗した転送でも、**そこまでに書き換えたぶんの**アクセス権は持ち帰る（#1583）。
    // 落とすと、部分 Undo が「移動は戻したのに権限は調整されたまま」を残す。
    let acl_snapshots = info.acl_snapshots;
    // 配下の着地（#2781）。規約は `build_transfer_record` と同じ。
    let descendant_landings = info.descendant_items;
    // 降下集約（#1984）で展開された項目ごとの配置（#2033）。規約は `build_transfer_record` と同じ。
    let descended_placements = info.descended_placements;
    // 出所での表示名（#2789）。規約は `build_transfer_record` と同じ。
    let src_names = record_src_names(&items, &pt.src_names, &descended_placements);
    // 出所が複数 FS にまたがる転送（合成一覧, #1644）は逆操作の出所 FS が定まらないので記録しない。
    let src_fs = pt.src_fs?;
    let same_fs = is_same_filesystem(src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // 出所削除に失敗した move は「コピー済みだが出所も残る」中間状態。dest を出所へ戻す
        // Undo が現存する出所と衝突するため記録しない（#544 Phase 2, 中間状態を放置せず安全停止）。
        if info.move_source_retained {
            return None;
        }
        // 同一 FS の戻し move はごみ箱能力を要さないが、`build_transfer_record` と整合させ
        // 同一 FS かつごみ箱能力なし（クラウド同士）は対象外にする。FS 跨ぎは #542 経路で可。
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return None;
        }
        // 戻し先が一意に定まらない（複数親の外部 move, #588）ときは記録しない。
        let src_parent = pt.src_dir?;
        // 降下集約（#1984）の扱いは `build_transfer_record` と同じ規則で（#2030 / #2033）。
        // 部分実行でも項目ごとの戻し先は要り、導けなければ記録しない。
        let (placements, undo_placements) =
            transfer_placements(pt.descended, pt.placements, &items, &descended_placements)?;
        Some(OperationRecord::Move {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            src_parent,
            placements,
            undo_placements,
            acl_snapshots,
            verify: pt.verify,
            src_names,
            removed_dirs,
        })
    } else {
        // copy の可逆条件は `build_transfer_record` と同じ（宛先の削除がごみ箱送り, #2781）。
        if !restores_deleted_items(&pt.dest_fs) {
            return None;
        }
        let placements =
            copy_placements(pt.descended, pt.placements, &items, &descended_placements);
        Some(OperationRecord::Copy {
            src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            placements,
            descendant_landings,
            src_names,
        })
    }
}

/// 履歴の 1 段。操作そのものと、**その操作が実際に動かしたタグの付与**（#1319）。
///
/// タグの変更を記録に載せるのは、Undo / Redo の投入経路（[`UndoController::submit_reverse`] /
/// [`submit_forward`](UndoController::submit_forward)）が前向きの合流点
/// （`FileOperationController::submit_transfer` など）を**通らない**から。そこで逆向きの
/// キー導出をもう一度書くと、経路の数だけ取りこぼしが再発する。動かした対をそのまま覚えて
/// おけば、逆適用は [`TagKeyChange::revert`] を当てるだけで済む（FS の形の知識が要らない）。
#[derive(Clone)]
pub struct HistoryEntry {
    pub record: OperationRecord,
    /// この操作が付け替え／複写／消去したタグの付与。追従の対象が無ければ空。
    pub tag_changes: Vec<TagKeyChange>,
    /// `BatchRename` の `undo.entries`（#2358）・`Move` / `Copy` の `items`（#2496 / #2495）と 1 対 1・同順で、
    /// 各項目が `tag_changes` のうち何件を占めるか（連続区間。合計は `tag_changes.len()`）。
    /// それ以外の記録・不明のときは `None`。キー名の照合では、配下だけタグ付きの項目（頂点の変更が無い）や検索結果の
    /// 同名を区別できないので、前向きに記録する時点で項目ごとの件数を残す。
    pub tag_spans: Option<Vec<usize>>,
    /// 履歴の中での同一性と記録時刻（#1463）。値を振るのは `undo_stack` へ**新しく**積む
    /// [`UndoState::push_undo`] だけで、記録を組み立てる側は控えを運ぶだけ（取り消しに
    /// 失敗して戻る記録・部分失敗の残りは元の値のまま [`UndoState::reinsert_undo`] で戻る）。
    pub meta: EntryMeta,
}

/// 履歴の 1 段の同一性と記録時刻（#1463）。
///
/// `id` は `undo_stack` へ新しく積むたびに単調に増える。**`undo_stack` は常に `id` の昇順**
/// ——任意選択 Undo で途中の段を抜き出しても、失敗して戻る段は `id` で元の位置へ差し戻す。
/// 既定値（`id == 0`・時刻なし）は「まだ積まれていない」記録の印で、テストが直に積んだ段も
/// これになる。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryMeta {
    pub id: u64,
    /// `undo_stack` へ積んだ時刻（操作が完了した時刻。Redo なら再適用が完了した時刻）。
    pub recorded_at: Option<chrono::DateTime<chrono::Local>>,
}

impl From<OperationRecord> for HistoryEntry {
    fn from(record: OperationRecord) -> Self {
        Self {
            record,
            tag_changes: Vec::new(),
            tag_spans: None,
            meta: EntryMeta::default(),
        }
    }
}

impl HistoryEntry {
    /// この段が現在 Undo 可能か。判断材料は操作そのものだけで、タグの実績は関係しない
    /// （タグの付け替えは可逆性を増やしも減らしもしない）。
    pub fn is_undoable(&self) -> bool {
        self.record.is_undoable()
    }
}

/// 投入済みジョブ（`JobId`）が Undo/Redo 履歴のどの遷移に属するかを示す。
/// 完了通知受信時にこの文脈を見てスタック間でレコードを移動する。
pub enum JobHistoryContext {
    /// 通常の前向き操作。成功で `undo_stack` に push し、`redo_stack` をクリアする。
    Forward(OperationRecord),
    /// copy/move の前向き操作（#560）。成功時に完了通知の実宛先（`TransferUndoInfo`）と
    /// 突き合わせて Copy/Move か Opaque を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardTransfer(PendingTransfer),
    /// delete の前向き操作（#563）。成功時に完了通知のごみ箱内パス（`TransferUndoInfo`）と
    /// 突き合わせて可逆/非可逆の Delete を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardDelete(PendingDelete),
    /// 新規ファイル作成の前向き操作（#1079）。成功時に完了通知の生成パス（`TransferUndoInfo`）と
    /// 突き合わせて `Create` を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardCreateFile(PendingCreateFile),
    /// 複製の前向き操作（#1427）。**成否に関わらず**完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせ、実際に作れた分だけの `Duplicate` を `undo_stack` へ push する。複数選択では
    /// 1 件ずつ独立に成否が決まるので、部分失敗でも作れた分を 1 バッチとして取り消せるように
    /// するため（一括リネームと同じ扱い）。
    ForwardDuplicate(PendingDuplicate),
    /// 一括フォルダー作成の前向き操作（#1365）。**成否に関わらず**完了通知の実績
    /// （`TransferUndoInfo.items` = 新規に作った根）があれば `CreateDirs` を `undo_stack` へ
    /// push する。部分失敗・キャンセルでも作れた分を 1 バッチとして取り消せるようにするため。
    ForwardCreateDirs(PendingCreateDirs),
    /// ファイル一括作成の前向き操作（#2678）。**成否に関わらず**完了通知の実績（作ったファイル）が
    /// あれば `CreateFiles` を `undo_stack` へ push する（一括フォルダー作成と同じ理由）。
    ForwardCreateFiles(PendingCreateFiles),
    /// リンク作成の前向き操作（#1342）。**成否に関わらず**完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせ、作れた分だけの `Link` を `undo_stack` へ push する。上書きして作った分は
    /// `Link` から外して名前だけ持ち（`overwritten`）、残りが無ければ `Opaque` を積む（#2380）。
    ForwardLink(PendingLink),
    /// 一括リネームの前向き操作（#935）。**成否に関わらず**完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせ、実際に改名できた分だけの `BatchRename` を `undo_stack` へ push する。
    /// 途中キャンセル・部分失敗でも成功分を 1 バッチとして取り消せるようにするため。
    ForwardBatchRename(PendingBatchRename),
    /// 属性/タイムスタンプ一括変更の前向き操作（#939）。**成否に関わらず**完了通知の実績
    /// （`TransferUndoInfo` = 実際に適用できたパス）と突き合わせ、その subset だけの
    /// `SetAttributes` / `UpdateTimestamps` を `undo_stack` へ push する。途中キャンセル・
    /// 部分失敗でも適用済み分を正確に取り消せるようにするため。
    ForwardBulkChange(OperationRecord),
    /// Undo の逆操作。成功で `redo_stack` へ、失敗で `undo_stack` へ戻す。
    Undo(HistoryEntry),
    /// Redo の再適用。成功で `undo_stack` へ、失敗で `redo_stack` へ戻す。
    Redo(HistoryEntry),
}

/// Undo/Redo の状態。`UIState` が 1 つ保持する。
#[derive(Default)]
pub struct UndoState {
    pub undo_stack: Vec<HistoryEntry>,
    pub redo_stack: Vec<HistoryEntry>,
    /// 投入中ジョブの履歴文脈。完了通知で参照して解決する。
    pub pending: HashMap<JobId, JobHistoryContext>,
    /// 投入中ジョブのタグ追従計画（#1319）。完了通知で**実績と突き合わせて**確定する。
    ///
    /// `pending` と別の表にしてあるのは、履歴文脈を持たない投入（恒久削除は `Opaque` として
    /// 積まれるので `pending` に載らない, #1758）にも追従が要るため。
    pub tag_follow: HashMap<JobId, TagFollowPlan>,
    /// 最後に振った [`EntryMeta::id`]（#1463）。0 は「未採番」の印なので 1 から振る。
    last_id: u64,
    /// 実行中の任意選択 Undo（#1463）。`None` ＝ 走っていない。
    pub selective: Option<selective::SelectiveUndo>,
}

impl UndoState {
    /// 新しく `undo_stack` の先頭へ積む（前向きの完了・やり直しの完了, #1463）。ここで
    /// [`EntryMeta`] を振り直すので、`undo_stack` は常に `id` の昇順になる。
    fn push_undo(&mut self, mut entry: HistoryEntry) {
        self.last_id += 1;
        entry.meta = EntryMeta {
            id: self.last_id,
            recorded_at: Some(chrono::Local::now()),
        };
        self.undo_stack.push(entry);
    }

    /// 取り消しに失敗した段・部分失敗の残りを、**元の `id` の位置へ**差し戻す（#1463）。
    ///
    /// 先頭へ積み直す形だと、任意選択 Undo で途中から抜いた段が新しい操作の上に来る。
    /// そうなると次の `Z` がそれを先に取り消し、依存の判定（新しい操作が同じ項目を変えて
    /// いないか）も逆向きに読まれる。`Z` で先頭から抜いた段は元々先頭なので、従来どおり
    /// 先頭へ戻る——ただし取り消しの最中に別の前向き操作が積まれたときは、その下へ戻る
    /// （完了順でなく操作順を保つ）。
    fn reinsert_undo(&mut self, entry: HistoryEntry) {
        let id = entry.meta.id;
        let at = self.undo_stack.partition_point(|e| e.meta.id <= id);
        self.undo_stack.insert(at, entry);
    }

    /// 完了したジョブの履歴文脈を解決し、成否に応じてスタック間でレコードを移動する。
    /// 当該ジョブが履歴に関与していれば（pending を消費したら）`true` を返す。無関係なら
    /// `false`（呼び出し側が非可逆操作の記録判断に使う）。WindowState を介さない純粋ロジック。
    ///
    /// `tag_changes` はこの操作が実際に動かしたタグの付与（#1319）。**前向きの記録にだけ**
    /// 載る——Undo / Redo は積み直すレコードが既に自分の分を持っており、逆適用そのものは
    /// 呼び出し側（[`UndoController::handle_completion`]）がストアへ当てる。
    ///
    /// **テスト専用**（#2358）。本番の完了は [`Self::apply_completion_with_tag_spans`] を通す
    /// ——こちらは一括リネームの項目ごとのタグ件数を渡さないので、本番で呼ぶと `tag_spans` が
    /// 記録されず、部分失敗した Undo / Redo でタグを項目ごとに分けられなくなる。
    #[cfg(test)]
    pub fn apply_completion(
        &mut self,
        job_id: JobId,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
        tag_changes: Vec<TagKeyChange>,
    ) -> bool {
        self.apply_completion_with_tag_spans(job_id, success, undo_info, tag_changes, None)
    }

    /// [`apply_completion`](Self::apply_completion) に、項目ごとのタグ変更件数
    /// （`(実績の左, 件数)`）を足した本体。`BatchRename`（#2358）と `Move` / `Copy`（#2496 /
    /// #2495）の前向き記録だけが使い、[`HistoryEntry::tag_spans`] へ項目と同順に整列して載せる。
    pub fn apply_completion_with_tag_spans(
        &mut self,
        job_id: JobId,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
        tag_changes: Vec<TagKeyChange>,
        tag_spans: Option<Vec<(PathBuf, usize)>>,
    ) -> bool {
        let Some(ctx) = self.pending.remove(&job_id) else {
            return false;
        };
        let entry = |record: OperationRecord| HistoryEntry {
            meta: EntryMeta::default(),
            record,
            tag_changes: tag_changes.clone(),
            tag_spans: None,
        };
        // 項目ごとに分ける部分失敗を持つ記録（一括リネーム・移動・コピー）は、区切りも一緒に積む。
        let entry_with_spans = |record: OperationRecord| HistoryEntry {
            meta: EntryMeta::default(),
            tag_spans: record_tag_spans(&record, tag_spans.as_deref(), tag_changes.len()),
            ..entry(record)
        };
        match ctx {
            JobHistoryContext::Forward(record) => {
                if success {
                    // 単独リネーム（#2353）と新規フォルダー（#2344）は実宛先で確定する
                    // （それ以外は素通し）。
                    let record = build_rename_record(record, undo_info.as_ref());
                    let record = build_create_dir_record(record, undo_info.as_ref());
                    self.push_undo(entry(record));
                    // 新規前向き操作で redo 系列は無効化する（標準的な undo セマンティクス）。
                    self.redo_stack.clear();
                } else if left_template_behind(&record, undo_info.as_ref()) {
                    // テンプレートからの作成（#884）が失敗しても、作りかけを消せずに残したなら
                    // （ジョブが実績へ載せる）その生成物を記録する。積まないと変更が履歴から漏れ、
                    // 次の Undo が 1 つ前の別の操作を取り消す（PR#2694 レビュー P2 の再指摘）。
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardTransfer(pt) => {
                if success {
                    // 実宛先から可逆なら Copy/Move、不可逆なら Opaque を積む（厳密逆順を維持）。
                    self.push_undo(entry_with_spans(build_transfer_record(pt, undo_info)));
                    self.redo_stack.clear();
                } else {
                    // 失敗でも実ファイルが部分的に変更されたか（完了済み項目／上書き／move 出所残存）。
                    // 可逆レコードを作れない失敗（cross-FS copy・上書きあり・move_source_retained）でも、
                    // 実変更が残るなら新たな前向き変更として redo 系列を無効化する。これを怠ると直前の
                    // Undo 後にこの失敗を挟んだとき古い Redo が不整合な状態に対して実行可能なまま残る。
                    //
                    // `changed_any` は `items` に載らない実変更（#2633）——途中で失敗した項目が宛先に
                    // 作ったフォルダー・書いた子。最初の項目で失敗すると他の印はどれも立たない。
                    let mutated = undo_info.as_ref().is_some_and(|i| {
                        !i.items.is_empty()
                            || i.overwrote
                            || i.move_source_retained
                            || i.changed_any
                    });
                    if let Some(record) = build_partial_transfer_record(pt, undo_info) {
                        // 完了済みの可逆な部分集合は手動 Undo（`Z`）で取り消せるよう記録する
                        // （#544, Explorer 準拠: 部分結果は保持し取り消しはユーザー起動）。可逆なレコードが
                        // 得られたときのみ積み、Opaque は積まない（古い Undo を塞がない）。
                        self.push_undo(entry_with_spans(record));
                        self.redo_stack.clear();
                    } else if mutated {
                        // 可逆レコードは作らないが実変更は残った。履歴の分岐破壊を防ぐため redo のみ無効化。
                        self.redo_stack.clear();
                    }
                }
            }
            JobHistoryContext::ForwardDelete(pd) => {
                // **成功・部分失敗のいずれでも、実際に消えた分を 1 バッチとして記録する**
                // （#1764）。成功時のみ記録にすると、2 件中 1 件がロックで残った削除が履歴に
                // 載らず、直後の `Z` が一つ前の無関係な操作を取り消す（#1720 / #1758 と同じ
                // 失敗条件）。逆に全件を記録すると、消えなかった項目まで Redo で消してしまう。
                //
                // 転送の失敗経路が `Opaque` を積まない（古い Undo を塞がない）のと分かれるのは、
                // **削除は取り返しがつかない側**だから（#541 の柱 / #1758）。
                // 1 件も消えなかった失敗は積まない（実変更が無いので履歴に載せる理由がない）。
                // 空のレコードを積むと `Z` が「取り消せません」で 1 段消費し、その手前の操作へ
                // 届かなくなる。成功は実績の有無に関わらず積む——通知を載せない経路でも
                // 操作は起きている。
                if success || deleted_something(&undo_info) {
                    self.push_undo(entry(build_delete_record(pd, undo_info)));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateFile(pc) => {
                if success {
                    // 実際に作られたパスから Create を確定して積む（実績が無ければ Opaque）。
                    self.push_undo(entry(build_create_file_record(pc, undo_info)));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardDuplicate(pd) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に作れた分があれば 1 バッチとして
                // 記録する（#1427）。成功時のみ記録にすると、5 件中 4 件だけ作れた状態が履歴に
                // 載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_duplicate_record(pd, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateDirs(pc) => {
                // 成功・部分失敗・キャンセルのいずれでも、新規に作れた根があれば記録する
                // （#1365）。成功時のみ記録にすると、一部の項目が失敗した一括作成が履歴に
                // 載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_create_dirs_record(pc, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardCreateFiles(pc) => {
                // 成功・部分失敗・キャンセルのいずれでも、作れたファイルがあれば記録する（#2678）。
                // 成功時のみにすると、一部が失敗した一括作成が履歴に載らず、次の Undo が
                // 「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_create_files_record(pc, undo_info.as_ref()) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardLink(pl) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に作れた分があれば記録する
                // （#1342）。成功時のみ記録にすると、途中キャンセルで一部だけ作れた状態が履歴に
                // 載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                if let Some(record) = build_link_record(pl, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardBatchRename(pb) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に改名できた分があれば 1 バッチ
                // として記録する。成功時のみ記録にすると、途中キャンセルで半分改名された状態が
                // 履歴に載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう
                // （厳密逆順の破れ）。1 件も改名できていなければ実変更が無いので記録しない。
                if let Some(record) = build_batch_rename_record(pb, undo_info) {
                    self.push_undo(entry_with_spans(record));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardBulkChange(record) => {
                // 成功・部分失敗・キャンセルのいずれでも、実際に適用できた分だけを記録する（#939）。
                // 成功時のみ記録にすると、途中でエラー／キャンセルして数件だけ変更が残ったときに
                // 履歴へ載らず、次の Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
                // 逆に全件を記録すると、適用されなかった項目まで Redo で変更してしまう。
                if let Some(record) = build_bulk_change_record(record, undo_info) {
                    self.push_undo(entry(record));
                    self.redo_stack.clear();
                }
            }
            // 項目ごとの済み／未済が実績から分かる記録（一括リネーム・リンクの Undo・複製・
            // 一括作成とショートカットの Undo・移動とコピー・属性／タイムスタンプ一括変更）の部分失敗は、
            // 前向きが部分成功を実績の 1 バッチとして積む（`build_batch_rename_record`）のと対称に、
            // 実際に動いた分だけが向こうのスタックへ移り、残りが元のスタックに残る（#2358 / #2492 /
            // #2495 / #2513 / #2675）。移動とコピーのやり直しは成功でも、［スキップ］した項目が
            // 残れば同じく分かれる（#2502 / #2514）。判定は `follow_tags` と同じ `split_history_outcome`。
            JobHistoryContext::Undo(done) => {
                let to_redo = |done: HistoryEntry| {
                    // 戻しが衝突回避で別名になったら、やり直しがその名前から始まるよう直す（#2353）。
                    // タグも実際に当てたもの（`follow_tags` と同じ関数）で積み直す。
                    let tag_changes = history_tag_changes(&done, true, undo_info.as_ref());
                    // 区切りは不変（再構築も着地の付け替えも項目数と変更の件数・順序を保つ）。
                    HistoryEntry {
                        meta: done.meta,
                        record: rebuild_undone_record(done.record, undo_info.as_ref()),
                        tag_changes,
                        tag_spans: done.tag_spans,
                    }
                };
                match split_history_outcome(&done, true, success, undo_info.as_ref()) {
                    HistoryOutcome::Whole => self.redo_stack.push(to_redo(done)),
                    // 逆操作が失敗したらレコードを undo スタックへ戻し、状態整合を保つ。
                    HistoryOutcome::Unchanged => self.reinsert_undo(done),
                    HistoryOutcome::Partial { done, rest } => {
                        self.redo_stack.push(to_redo(*done));
                        self.reinsert_undo(*rest);
                    }
                    HistoryOutcome::Rewritten { done } => self.redo_stack.push(to_redo(*done)),
                    HistoryOutcome::Reduced { done, rest } => {
                        if let Some(done) = done {
                            self.redo_stack.push(to_redo(*done));
                        }
                        if let Some(rest) = rest {
                            self.reinsert_undo(*rest);
                        }
                    }
                }
            }
            JobHistoryContext::Redo(done) => {
                let to_undo = |done: HistoryEntry| {
                    // Delete の Redo（再削除）は新しいごみ箱位置（$R パス）を生むため、元レコードの
                    // 古い `trash_paths` をそのまま戻すと次の Undo が存在しないパスを復元しようとして
                    // 失敗する。再削除で捕捉した `undo_info` から `trash_paths` を更新する（#563）。
                    // リネームのやり直しが別名に着地したら、タグも実際に当てたもので積み直す（#2353）。
                    let tag_changes = history_tag_changes(&done, false, undo_info.as_ref());
                    HistoryEntry {
                        meta: done.meta,
                        record: rebuild_redo_record(done.record, undo_info.clone()),
                        tag_changes,
                        tag_spans: done.tag_spans,
                    }
                };
                match split_history_outcome(&done, false, success, undo_info.as_ref()) {
                    HistoryOutcome::Whole => self.push_undo(to_undo(done)),
                    HistoryOutcome::Unchanged => self.redo_stack.push(done),
                    HistoryOutcome::Partial { done, rest } => {
                        self.push_undo(to_undo(*done));
                        self.redo_stack.push(*rest);
                    }
                    HistoryOutcome::Rewritten { done } => self.push_undo(to_undo(*done)),
                    HistoryOutcome::Reduced { done, rest } => {
                        if let Some(done) = done {
                            self.push_undo(to_undo(*done));
                        }
                        if let Some(rest) = rest {
                            self.redo_stack.push(*rest);
                        }
                    }
                }
            }
        }
        true
    }

    /// Undo/Redo の逆操作・再適用ジョブが現在 in-flight か（#561）。
    ///
    /// in-flight 中の連続 `Z`/`Y` を抑止して履歴ナビゲーションを 1 件ずつ逐次適用させ、
    /// 並行投入による厳密逆順の乱れ・失敗時の押し戻し競合（スタック破綻）を防ぐ。前向き操作
    /// （Forward*）は履歴ナビゲーションではないため対象外。
    pub fn has_inflight_history_job(&self) -> bool {
        self.pending
            .values()
            .any(|c| matches!(c, JobHistoryContext::Undo(_) | JobHistoryContext::Redo(_)))
    }

    /// 非可逆な前向き操作（copy/move/compress/extract/恒久削除）を記録のみの
    /// `Opaque` として `undo_stack` に積む。これにより全操作が履歴に乗り、非可逆操作が
    /// 先頭にあるときの Undo は「何もしない」（厳密逆順を維持し、古い操作を飛び越えない）。
    fn record_opaque(&mut self, op_type: usize) {
        self.push_undo(OperationRecord::Opaque { op_type }.into());
        // 新規前向き操作なので redo 系列を無効化する。
        self.redo_stack.clear();
    }
}

/// Undo/Redo のコマンド投入・完了処理を担うコントローラー。
pub struct UndoController;

impl UndoController {
    /// 前向き操作の投入時にレコードを pending 登録する。`with_job_manager_recorded` 経由で
    /// 採番された `JobId` に紐付ける。完了成功で `undo_stack` へ昇格する。
    pub fn register_forward(state: &mut WindowState, job_id: JobId, record: OperationRecord) {
        Self::register_pending(state, job_id, JobHistoryContext::Forward(record));
    }

    /// 任意の履歴文脈を pending 登録する。`Forward` 以外の文脈（#939 の
    /// [`JobHistoryContext::ForwardBulkChange`] など）を投入側から登録するための入口。
    pub fn register_pending(state: &mut WindowState, job_id: JobId, ctx: JobHistoryContext) {
        state.ui.undo.pending.insert(job_id, ctx);
    }

    /// 完了通知受信時の履歴解決。
    ///
    /// 1. 当該ジョブが前向き/Undo/Redo に関与していればスタック間でレコードを移動する。
    /// 2. 関与せず成功し、かつ変更系の非可逆操作（copy/move/compress/extract/恒久削除）
    ///    なら `Opaque` として記録する。これで全操作が履歴に乗り、厳密逆順が保たれる。
    /// 3. **失敗でも、戻せない形で実体が失われていれば記録する**（#1757）。恒久削除は文脈を
    ///    持たない（#1758）ので、複数 FS にまたがる削除でグループ 1 が成功しグループ 2 が
    ///    失敗すると、`success` だけを見る形では実体が消えたのに履歴へ何も載らない。
    /// 4. **成功しても、実変更が無ければ記録しない操作がある**（#1784）。判定は
    ///    [`Self::has_mutation_evidence`] に集約する。
    pub fn handle_completion(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
    ) {
        let changed_any = undo_info.as_ref().is_some_and(|i| i.changed_any);
        // タグ追従は履歴文脈を**消費する前**に決める（向きが文脈で決まるため）。
        let (tag_changes, tag_spans) =
            Self::follow_tags(state, job_id, success, undo_info.as_ref());
        let consumed = state.ui.undo.apply_completion_with_tag_spans(
            job_id,
            success,
            undo_info,
            tag_changes,
            tag_spans,
        );
        if !consumed
            && Self::is_recordable_mutation(op_type)
            && Self::has_mutation_evidence(op_type, success, changed_any)
        {
            state.ui.undo.record_opaque(op_type);
        }
    }

    /// この完了通知に**実変更があった**と言えるか（#1784）。
    ///
    /// 大半の操作は `success` を実変更の代理にできる——ジョブが自分で実体を動かすので、成功は
    /// 「動かした」を意味する。**シェルに委ねる復元だけは代理にできない**:
    ///
    /// - 「すべて元に戻す」は**空のごみ箱でも実行できる**（`needs_recycle_bin` は選択も件数も
    ///   見ない）。1 件も無ければ `failed == 0` で成功する。
    /// - `undelete` verb は衝突ダイアログをキャンセルされても `Ok` を返す（#1765 で
    ///   `SHEmptyRecycleBin` / `delete` verb について実測したのと同じ形）。
    ///
    /// どちらも「何もしていない操作」で `Opaque` が積まれる。`Opaque` は取り消せないので
    /// [`Self::perform_undo`] が消費せず、**その手前の Undo へ永久に届かなくなる**。
    ///
    /// 逆向き（実際に戻したのに積まない）は `changed_any` が拾う——復元ジョブは実体を見て
    /// 印を立てるので、部分的にしか戻らず `Err` で終わった回も記録される。
    fn has_mutation_evidence(op_type: usize, success: bool, changed_any: bool) -> bool {
        use crate::application::job_manager::file_op as op;
        match op_type {
            op::RESTORE_ITEMS => changed_any,
            _ => success || changed_any,
        }
    }

    /// 完了通知を持たない**同期実行**の前向き操作を `Opaque` として記録する（#1765）。
    ///
    /// ごみ箱の項目の恒久削除（#1600）・「ごみ箱を空にする」（#1326）・選択項目の復元（#563）は
    /// シェルの API を UI スレッドで直接呼ぶ——シェルの確認がモーダルで出ている間、利用者は
    /// 他の操作をしない——のでジョブを起こさず、[`Self::handle_completion`] を通らない。記録の
    /// 規則（[`Self::is_recordable_mutation`]）は完了通知の側にあるため、**この経路は自分で積む
    /// しかない**。積まなければ、直後の `Z` が一つ前の無関係な操作を取り消す
    /// （#541 の柱・#1758 / #1784 と同じ失敗）。
    ///
    /// 呼ぶのは**実体が動いたと確かめたときだけ**。シェルの確認をキャンセルしても `Ok` が
    /// 返るので、戻り値ではなく実績（[`DeleteOutcome::deleted_any`] /
    /// [`RestoreOutcome::restored_any`]）で決める。
    ///
    /// [`RestoreOutcome::restored_any`]: crate::domain::file_system::RestoreOutcome::restored_any
    ///
    /// [`DeleteOutcome::deleted_any`]: crate::domain::file_system::DeleteOutcome::deleted_any
    pub fn record_forward_opaque(state: &mut WindowState, op_type: usize) {
        state.ui.undo.record_opaque(op_type);
    }

    /// 完了したジョブのタグ追従を確定してストアへ当て、前向きの記録に載せる分を返す（#1319）。
    ///
    /// 向きは履歴文脈が決める:
    ///
    /// - **前向き**: 投入時の計画（[`UndoState::tag_follow`]）を**実績**と突き合わせる。
    ///   成否に関わらず実績のぶんだけ追うのは、部分失敗でも実際に動いたものは動いたから。
    /// - **Undo / Redo**: 積まれているレコードが持つ実績を、逆向き／同じ向きへ当て直す。
    ///   ここで導出をやり直さないのが要点（[`HistoryEntry`] のドキュメント参照）。失敗時は
    ///   実体が動いていないので、ストアにも触らない（[`split_history_outcome`] が `Partial` を
    ///   返す部分失敗と、［スキップ］が残った移動の成功（#2502）だけは、動いた項目の分を当てる）。
    fn follow_tags(
        state: &mut WindowState,
        job_id: JobId,
        success: bool,
        undo_info: Option<&TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Option<Vec<(PathBuf, usize)>>) {
        // 計画は成否に関わらず引き取る（残すと投入中ジョブの表が育つ）。
        let plan = state.ui.undo.tag_follow.remove(&job_id);
        let Some(store) = state.ui.tags.store().cloned() else {
            return (Vec::new(), None); // タグ機能が配線されていない（テスト等）。
        };
        // Undo / Redo は自分の実績を持っている。前向きの計画とは排他。リネームの着地が衝突回避で
        // 計画と違ったら、その分だけ実名へ直してから当てる（#2353）。
        //
        // 当てる範囲は `apply_completion` と同じ `split_history_outcome` で決める（片方だけだと
        // スタックとタグがずれる。`history_tag_changes` と同じ理由）。部分だけ動いた（`Partial`。
        // 部分失敗と、［スキップ］が残った移動・コピーのやり直しの成功 #2502 / #2514）は、実際に
        // 動いた項目の分だけ当てる（#2358 / #2492）。
        // 移動で既存物へ結合した項目は記録に載らないが、運んだ中身のタグは当てる（#2527）。
        let applicable = |e: &HistoryEntry, reverse: bool| {
            (
                reverse,
                history_applied_tag_changes(e, reverse, success, undo_info),
            )
        };
        let history = match state.ui.undo.pending.get(&job_id) {
            Some(JobHistoryContext::Undo(e)) => Some(applicable(e, true)),
            Some(JobHistoryContext::Redo(e)) => Some(applicable(e, false)),
            _ => None,
        };
        let (changes, spans, changed) = match history {
            Some((reverse, done)) => {
                let changed = if reverse {
                    tag_follow::revert_all(&store, &done)
                } else {
                    tag_follow::apply_all(&store, &done)
                };
                (Vec::new(), None, changed)
            }
            None => {
                let (changes, spans) = plan
                    .as_ref()
                    .map(|p| p.resolve_with_spans(&store, success, undo_info))
                    .unwrap_or_default();
                // 当てるが記録に積まない変更（#2784。Undo で作り直されないフォルダーのぶん）。
                // 記録へ積む変更と同じ、適用前のストアで組む。
                let unrecorded = plan
                    .as_ref()
                    .map(|p| p.unrecorded_changes(&store, undo_info))
                    .unwrap_or_default();
                let changed = tag_follow::apply_all(&store, &changes);
                let changed = tag_follow::apply_all(&store, &unrecorded) || changed;
                (changes, spans, changed)
            }
        };
        if changed {
            super::TagController::persist_and_refresh(state);
        }
        (changes, spans)
    }

    /// 操作の投入時にタグ追従計画を登録する（#1319）。対象が無ければ登録しない。
    pub fn register_tag_follow(state: &mut WindowState, job_id: JobId, plan: TagFollowPlan) {
        if plan.is_empty() {
            return;
        }
        state.ui.undo.tag_follow.insert(job_id, plan);
    }

    /// copy/move 投入時に `ForwardTransfer` 文脈を pending 登録する（#560）。完了成功で
    /// 実宛先（`TransferUndoInfo`）と突き合わせ、可逆なら Copy/Move として `undo_stack` へ積む。
    pub fn register_forward_transfer(
        state: &mut WindowState,
        job_id: JobId,
        pending: PendingTransfer,
    ) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardTransfer(pending));
    }

    /// delete 投入時に `ForwardDelete` 文脈を pending 登録する（#563）。完了成功で捕捉した
    /// ごみ箱内パス（`TransferUndoInfo`）と突き合わせ、可逆/非可逆の Delete を `undo_stack` へ積む。
    pub fn register_forward_delete(state: &mut WindowState, job_id: JobId, pending: PendingDelete) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardDelete(pending));
    }

    /// 一括リネーム投入時に `ForwardBatchRename` 文脈を pending 登録する（#935）。完了時に
    /// 実際に改名できた対（`TransferUndoInfo`）と突き合わせ、成功分だけの `BatchRename` を
    /// `undo_stack` へ積む（途中キャンセル・部分失敗でも成功分を取り消せるようにする）。
    pub fn register_forward_batch_rename(
        state: &mut WindowState,
        job_id: JobId,
        pending: PendingBatchRename,
    ) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardBatchRename(pending));
    }

    /// 履歴に記録すべき非可逆な変更系操作か（可逆系 create/rename/duplicate と、
    /// #939 の属性/タイムスタンプ一括変更は pending 経由で実レコードを記録するためここには
    /// 含めない）。
    fn is_recordable_mutation(op_type: usize) -> bool {
        use crate::application::job_manager::file_op as op;
        matches!(
            op_type,
            op::COPY_ITEMS
                | op::MOVE_ITEMS
                | op::COMPRESS_ITEMS
                | op::EXTRACT_ITEMS
                // 分割・結合は圧縮・展開と同じ扱い（#868）。元は消さないので失われるものは
                // 無いが、生成物を消す逆操作は持たないため「記録するだけ」に留める。
                | op::SPLIT_FILE
                | op::JOIN_FILES
                // チェックサムファイルの作成も同じ（#1391）。生成物を消す逆操作を持たないので
                // 記録だけ。積まないと直後の `Z` が一つ前の無関係な操作を取り消す。
                | op::CREATE_CHECKSUM
                // テキストの文字コード変換（#1369）も記録だけ。戻す手段は `.bak` で、逆操作は
                // 持たない（`.bak` を残さない選択もでき、書き戻す元が保証されない）。
                | op::CONVERT_TEXT
                // 画像の回転（#2016）でここへ来るのは**再エンコードで回した 2 本目だけ**。無劣化の
                // 前向き・Undo・Redo は pending 文脈を持ち `apply_completion` が消費するので二重記録に
                // ならない。再エンコードは画質が戻らないので逆操作を持たせず、記録だけ積む。
                | op::ROTATE_IMAGES
                // 削除でここへ来るのは**恒久削除（#862）だけ**（#1758）。通常削除・Undo/Redo
                // 由来の削除・仮想 move の元削除（#597）はいずれも pending 文脈を持ち
                // `apply_completion` が消費するので、ここまで来ない＝二重記録にならない。
                // 取り返しのつかない操作こそ履歴を飛び越えさせない（#541 の柱）ため、逆操作を
                // 持たない `Opaque` として積む。
                | op::DELETE_ITEMS
                // ごみ箱からの復元（#1784）。ここへ来るのは**「すべて元に戻す」だけ**——削除の
                // Undo は同じ `RESTORE_ITEMS` だが pending 文脈を持ち `apply_completion` が
                // 消費するので二重記録にならない。復元は取り返しがつくが、積まないと直後の
                // `Z` が一つ前の無関係な操作を取り消す（#541 の厳密逆順が破れる）。元の場所を
                // 取り出す機構が無く、対象もシェルの列挙結果なので逆操作は持たせられない。
                // **積む条件だけは他と違う**（[`Self::has_mutation_evidence`]）。
                | op::RESTORE_ITEMS
        )
    }

    /// 直近の可逆操作を取り消す（Ctrl 相当の単一キー `Z`）。
    ///
    /// 複数段化と堅牢化（#561）:
    /// - in-flight の Undo/Redo がある間は逐次化のため何もしない（厳密逆順・スタック整合の保証）。
    /// - 先頭が空 / 非可逆（`is_undoable() == false`）なら toast で通知し、古い操作を飛び越えない。
    /// - 逆操作の対象がローカル上に不在なら、投入せず当該レコードを破棄して toast で通知（安全失敗）。
    pub fn perform_undo(state: &mut WindowState, window: HWND) {
        if state.ui.undo.has_inflight_history_job() {
            return;
        }
        match Self::classify(state.ui.undo.undo_stack.last(), HistoryDirection::Undo) {
            StepDecision::Empty => Self::toast_info(state, crate::fl!("toast-undo-nothing")),
            StepDecision::NotReversible => {
                Self::toast_warning(state, crate::fl!("toast-undo-not-reversible"))
            }
            StepDecision::TargetMissing => {
                state.ui.undo.undo_stack.pop();
                Self::toast_warning(state, crate::fl!("toast-undo-target-missing"));
            }
            StepDecision::Ready => {
                let entry = state.ui.undo.undo_stack.pop().unwrap();
                Self::submit_reverse(state, window, entry);
            }
        }
    }

    /// 直近に取り消した操作を再適用する（単一キー `Y`）。挙動は [`Self::perform_undo`] と対称（#561）。
    pub fn perform_redo(state: &mut WindowState, window: HWND) {
        if state.ui.undo.has_inflight_history_job() {
            return;
        }
        match Self::classify(state.ui.undo.redo_stack.last(), HistoryDirection::Redo) {
            StepDecision::Empty => Self::toast_info(state, crate::fl!("toast-redo-nothing")),
            StepDecision::NotReversible => {
                Self::toast_warning(state, crate::fl!("toast-redo-not-reversible"))
            }
            StepDecision::TargetMissing => {
                state.ui.undo.redo_stack.pop();
                Self::toast_warning(state, crate::fl!("toast-redo-target-missing"));
            }
            StepDecision::Ready => {
                let entry = state.ui.undo.redo_stack.pop().unwrap();
                Self::submit_forward(state, window, entry);
            }
        }
    }

    /// スタック先頭レコードを投入前判定する（#561）。空・非可逆・対象不在・実行可を区別する。
    fn classify(top: Option<&HistoryEntry>, dir: HistoryDirection) -> StepDecision {
        match top.map(|e| &e.record) {
            None => StepDecision::Empty,
            Some(record) if !record.is_undoable() => StepDecision::NotReversible,
            Some(record) if !targets_present(record, dir) => StepDecision::TargetMissing,
            Some(_) => StepDecision::Ready,
        }
    }

    /// 情報 toast（履歴端に達した等）を表示する。`toast_manager` 未設定なら何もしない。
    fn toast_info(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(message));
        }
    }

    /// 警告 toast（非可逆・対象不在等）を表示する。`toast_manager` 未設定なら何もしない。
    fn toast_warning(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// レコードの逆操作を JobManager へ投入し、`Undo` 文脈で pending 登録する。
    fn submit_reverse(state: &mut WindowState, window: HWND, entry: HistoryEntry) {
        let hwnd = Some(window.into());
        // 戻し転送でも**フォルダーの更新日時は設定に従う**（#1486）。アクセス権と違って控えた
        // スナップショットが無く、前向きで揃えた値は宛先フォルダーが現に持っている——それを
        // 運び戻すと元の状態に戻る。設定に従わないと、ボリューム跨ぎの移動の Undo が
        // 「戻したのに日時だけ転送時刻」を作る。
        // 更新日時の許容差（#1485）も同じ 1 世代の設定から取る。読むのを 1 回にしないと、
        // 同じ戻し転送のなかで 2 つの世代の設定が混ざる。
        let policy = super::file_operation_controller::transfer_policy(state);
        let preserve_dir_timestamps = policy.preserve_dir_timestamps;
        let config_timestamp_tolerance = policy.timestamp_tolerance;
        // 上書きして作ったリンクは Undo で消さない。黙って一部だけ戻さず件数を知らせる（#2380）。
        // 投入できなかったときは取り消し自体が起きないので知らせない。
        let overwritten_links = link_undo_overwritten_count(&entry.record);
        let job_id = Self::with_jm(state, |jm| match &entry.record {
            OperationRecord::Rename {
                fs,
                old_name,
                new_path,
                ..
            } => jm.request_rename(
                new_path.clone(),
                old_name.clone(),
                crate::domain::file_system::RenameIntent::RestoreName,
                fs.clone(),
                hwnd,
            ),
            OperationRecord::Create {
                fs, created, name, ..
            } => jm.request_delete_items(
                TransferSource::all_from(vec![created.clone()], vec![name.clone()], fs),
                hwnd,
            ),
            // Delete の Undo: 捕捉したごみ箱内パス（trash_paths）へ restore_items（undelete verb）。
            // 元 paths では復元できない（消えている）ため、ごみ箱内シェルパスを使う（#563）。
            //
            // 仮想ごみ箱（#1434）へ退避した分があれば、退避先から戻すジョブへ回す。同じ削除で
            // シェルのごみ箱へ送った分も同じジョブが戻す（`Z` 1 回で両方）。
            OperationRecord::Delete {
                fs,
                trash_paths,
                virtual_trash: Some(v),
                ..
            } => jm.request_restore_virtual_trash(
                v.items.clone(),
                trash_paths.clone(),
                fs.clone(),
                v.local_fs.clone(),
                hwnd,
            ),
            OperationRecord::Delete {
                fs,
                paths,
                names,
                trash_paths,
                ..
            } => {
                // `restore_trashed` の進捗に実名を出すための表示名。この腕の記録は `subset` が
                // `paths` / `names` / `trash_paths` を同数で作るので通常は一致し、長さの確認は
                // 保険（ずれた名前を実名として出さないため）。
                let trash_names = (names.len() == trash_paths.len()).then(|| names.clone());
                jm.request_restore_items(
                    trash_paths.clone(),
                    paths.clone(),
                    trash_names,
                    fs.clone(),
                    hwnd,
                )
            }
            // Copy の Undo: 生成した dest 群を宛先 FS のごみ箱へ送る（#560）。クラウドの宛先は
            // サーバー側のごみ箱（#2781。記録は戻せるごみ箱の FS にしか作られない）。
            record @ OperationRecord::Copy { .. } => {
                jm.request_delete_items(undo_transfer_sources(record), hwnd)
            }
            // Move の Undo: dest 群を出所の親（src_parent）へ戻す（#560/#542）。
            record @ OperationRecord::Move {
                src_fs,
                src_parent,
                acl_snapshots,
                ..
            } => {
                // **項目ごとの戻し先を載せる**（#2030。`undo_transfer_sources`）。降下集約（#1984）で
                // 階層に散っていたものを集めた move は、これが無いと n 件を `src_parent` の直下へ
                // 畳んだ名前のまま吐き出す。`rel_dir` は転送側の `ensure_dest_subdir` が中間フォルダーへ
                // 起こすので、戻し転送の仕組みそのものは 1 行も変えなくてよい。降下を含まない
                // move では空＝従来どおり。
                //
                // アクセス権は**設定ではなく記録に従う**（#1583）。ここで設定を読み直すと、
                // 前向きの転送のあとに設定を変えた利用者の Undo が、戻したついでに権限を
                // 別の状態へ書き換えることになる。
                jm.request_move_items(
                    undo_transfer_sources(record),
                    src_parent.clone(),
                    src_fs.clone(),
                    hwnd,
                    crate::application::job_manager::TransferBehavior {
                        acl: crate::domain::acl::AclAction::Restore(acl_snapshots.clone()),
                        preserve_dir_timestamps,
                        // **戻し転送に無人モードは効かせない**（#1448）。戻し先に何かあるのは
                        // 「取り消したい操作が上書きしていた」ときで、そこを設定の方針で
                        // 黙って処理すると取り消しが 2 度目の破壊になる。ここは確認を出す。
                        unattended: None,
                        // 許容差（#1485）は**設定どおり**。無人モードと違って「何をするか」を
                        // 決めないので、戻し転送で黙らせる理由が無い——出す確認ダイアログの
                        // 「新しい」印が、前向きの転送と同じ規則で付くほうが読み違えない。
                        timestamp_tolerance: config_timestamp_tolerance,
                        // 移動の戻し転送に検証は無い（#1387。検証はコピーだけ）。
                        verify: false,
                    },
                )
            }
            // 複製の Undo: 生成物群をごみ箱送り（#1427）。単一複製の頃は `Create` の Undo が
            // 1 件を消していたのと同じ動作を、実際に作れた全件へ広げたもの。
            OperationRecord::Duplicate { fs, items, .. } => {
                let created: Vec<PathBuf> = items.iter().map(|i| i.created.clone()).collect();
                let names = items.iter().map(|i| i.item.new_name.clone()).collect();
                jm.request_delete_items(TransferSource::all_from(created, names, fs), hwnd)
            }
            // 一括フォルダー作成の Undo: 新規に作った根だけをごみ箱送り（#1365）。既存だった
            // 中間・葉は根の外なので消えない。
            OperationRecord::CreateDirs {
                fs, created_roots, ..
            } => {
                let names = file_names(created_roots);
                jm.request_delete_items(
                    TransferSource::all_from(created_roots.clone(), names, fs),
                    hwnd,
                )
            }
            // ファイル一括作成の Undo: 作ったファイル群をごみ箱送り（#2678）。
            OperationRecord::CreateFiles { fs, created, .. } => {
                let names = file_names(created);
                jm.request_delete_items(TransferSource::all_from(created.clone(), names, fs), hwnd)
            }
            // Shortcut の Undo: 生成した .lnk 群をごみ箱送り（#590）。
            OperationRecord::Shortcut { fs, items } => {
                let lnks: Vec<PathBuf> = items.iter().map(|(_, lnk)| lnk.clone()).collect();
                let names = file_names(&lnks);
                jm.request_delete_items(TransferSource::all_from(lnks, names, fs), hwnd)
            }
            // リンクの Undo: 生成したリンク群を、控えと照合してからごみ箱送り（#1342 / #2369）。
            OperationRecord::Link { fs, items, .. } => jm.request_undo_create_links(
                items.iter().map(|i| (i.link.clone(), i.identity)).collect(),
                fs.clone(),
                hwnd,
            ),
            // 一括リネームの Undo: 逆向きのプラン（new_path → old_name を逆順）を、前向きと
            // 同じ一括リネームジョブとして投入する（#935）。
            OperationRecord::BatchRename { fs, undo } => jm.request_batch_rename(
                undo.to_undo_plan(),
                crate::domain::file_system::RenameIntent::RestoreName,
                fs.clone(),
                hwnd,
            ),
            // 属性一括変更の Undo: その操作が変えたビットだけ旧属性へ戻す（#939 / #1464）。
            OperationRecord::SetAttributes { fs, items } => {
                let entries = items.iter().map(AttrChangeItem::undo_entry).collect();
                jm.request_change_attributes(entries, fs.clone())
            }
            // タイムスタンプ一括変更の Undo: 各項目を旧日時（変更した種別のみ）へ戻す（#939）。
            OperationRecord::UpdateTimestamps { fs, items } => {
                let entries = items.iter().map(|i| (i.path.clone(), i.old)).collect();
                let names = items.iter().map(|i| i.name.clone()).collect();
                jm.request_update_timestamps(entries, names, fs.clone(), hwnd)
            }
            // 画像の回転の Undo: 回したファイルを逆向きへ無劣化で回す（#2016）。
            OperationRecord::RotateImages { items, turn, .. } => {
                Self::request_rotate(jm, items, turn.inverse())
            }
            OperationRecord::Opaque { .. } => None,
        });
        // 上書きして作ったリンクは Undo で消さない。黙って一部だけ戻さず件数を知らせる（#2380）。
        if job_id.is_some() && overwritten_links > 0 {
            Self::toast_warning(
                state,
                crate::fl!("toast-undo-links-overwritten", count = overwritten_links),
            );
        }
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Undo(entry),
            OpLabel::new(crate::fl!("progress-operation-undo")),
        );
    }

    /// レコードの前向き操作を再適用し、`Redo` 文脈で pending 登録する。
    fn submit_forward(state: &mut WindowState, window: HWND, entry: HistoryEntry) {
        let hwnd = Some(window.into());
        // Redo は**前向きの転送**なので、アクセス権の調整も設定に従う（#1583）。記録に従う
        // のは Undo の戻し転送だけ。フォルダーの更新日時（#1486）も同じ設定から解く。
        let policy = super::file_operation_controller::transfer_policy(state);
        // 移動の振る舞いは `redo_move_behavior` が同じ `policy` から組む。
        let copy_acl = policy.copy_acl.clone();
        // 仮想ごみ箱へ退避した削除のやり直し（#1434）が、設定を切られていたときの方針の材料。
        let redo_config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let job_id = Self::with_jm(state, |jm| match &entry.record {
            OperationRecord::Rename {
                fs,
                old_path,
                new_name,
                ..
            } => jm.request_rename(
                old_path.clone(),
                new_name.clone(),
                crate::domain::file_system::RenameIntent::NewName,
                fs.clone(),
                hwnd,
            ),
            OperationRecord::Create {
                fs,
                created,
                name,
                kind,
            } => match kind {
                CreateKind::Dir { parent } => {
                    jm.request_create_dir(parent.clone(), name.clone(), fs.clone(), hwnd)
                }
                CreateKind::File { parent } => {
                    jm.request_create_file(parent.clone(), name.clone(), fs.clone(), hwnd)
                }
                // テンプレート（#884）は中身ごと再生成する。`request_create_file` に流すと
                // 内容が失われて 0 バイトになる。
                CreateKind::FromTemplate { template, .. } => {
                    jm.request_create_from_template(template.clone(), created.clone())
                }
            },
            // 複製の Redo: 記録した項目を同じ名前で作り直す（#1427）。名前は解決済みのものを
            // そのまま使う——Undo でごみ箱へ送った後なので空いており、採番し直すと Redo の
            // 結果が元と別名になる。
            OperationRecord::Duplicate { fs, items } => jm.request_duplicate_items(
                items.iter().map(|i| i.item.clone()).collect(),
                fs.clone(),
                hwnd,
                copy_acl,
            ),
            // 一括フォルダー作成の Redo: 記録した項目を同じ親へ投げ直す（#1365）。Undo で
            // ごみ箱へ送った根は無いので作り直され、既存の段はスキップされる。結果は使い捨て。
            OperationRecord::CreateDirs {
                fs,
                parent,
                entries,
                ..
            } => jm.request_create_dirs(
                parent.clone(),
                entries.clone(),
                fs.clone(),
                hwnd,
                Default::default(),
            ),
            // ファイル一括作成の Redo: 記録した名前で同じ中身を作り直す（#2678）。採番し直さない
            // ——Undo で送った後なので空いており、別名にするとやり直しの結果が元と食い違う。
            // 埋まっていれば（利用者が同じ名前を作った）その項目だけ失敗する。結果は使い捨て。
            OperationRecord::CreateFiles {
                parent,
                template,
                created,
                ..
            } => jm.request_create_files_from_template(
                template.clone(),
                parent.clone(),
                file_names(created),
                Default::default(),
            ),
            // 仮想ごみ箱（#1434）へ退避した削除の Redo は、もう一度退避する。方針は
            // `for_redo`——設定を切ったあとでも恒久削除に化けさせない。
            OperationRecord::Delete {
                fs,
                paths,
                names,
                virtual_trash: Some(v),
                ..
            } => jm.request_delete_items_to_virtual_trash(
                TransferSource::all_from(paths.clone(), names.clone(), fs),
                hwnd,
                Some(jm.virtual_trash().unwrap_or_else(|| {
                    crate::domain::virtual_trash::VirtualTrashPolicy::for_redo(
                        &redo_config,
                        crate::infrastructure::app_paths::virtual_trash_dir(),
                        v.local_fs.clone(),
                    )
                })),
            ),
            // Delete の Redo: 元 paths を再度ごみ箱送り（Undo で復元済みのため元の場所にある）。
            OperationRecord::Delete {
                fs, paths, names, ..
            } => jm.request_delete_items(
                TransferSource::all_from(paths.clone(), names.clone(), fs),
                hwnd,
            ),
            // Copy の Redo: src 群を dest_dir へ**同じ配置で**再コピー（#1645）。
            record @ OperationRecord::Copy {
                dest_fs, dest_dir, ..
            } => jm.request_copy_items(
                redo_transfer_sources(record),
                dest_dir.clone(),
                dest_fs.clone(),
                hwnd,
                // Redo は前向きの転送のやり直しなので、前向きと同じ振る舞いで流す（#1448）。
                policy.behavior(copy_acl, false),
            ),
            // Move の Redo: src 群を dest_dir へ同じ配置で再移動。
            record @ OperationRecord::Move {
                dest_fs,
                dest_dir,
                verify,
                ..
            } => jm.request_move_items(
                redo_transfer_sources(record),
                dest_dir.clone(),
                dest_fs.clone(),
                hwnd,
                // Copy の Redo と同じ理由で前向きの振る舞いを使う（#1448）。照合だけは
                // 設定でなく元の移動の実効値に従う（#2621）。
                redo_move_behavior(&policy, *verify),
            ),
            // Shortcut の Redo: items（リンク先, .lnk）から再生成（#590）。
            OperationRecord::Shortcut { items, .. } => jm.request_create_shortcuts(items.clone()),
            // リンクの Redo: items（出所, 生成したリンク）から記録した名前で作り直す（#1342）。
            // **戻し転送と同じ理由で無人モードは効かせない**（#1448）——宛先に何かあるのは
            // 「取り消したい操作が上書きしていた」ときで、そこを設定の方針で黙って処理すると
            // 取り消しが 2 度目の破壊になる。
            OperationRecord::Link {
                fs,
                dest_dir,
                mode,
                items,
                ..
            } => {
                let sources: Vec<TransferSource> = items
                    .iter()
                    .map(|LinkRecordItem { target, link, .. }| {
                        let link_name = link
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        TransferSource {
                            path: target.clone(),
                            name: link_name.clone(),
                            fs: fs.clone(),
                            rel_dir: Vec::new(),
                            dest_name: Some(link_name),
                            descend: None,
                            subtree: None,
                        }
                    })
                    .collect();
                jm.request_redo_create_links(sources, dest_dir.clone(), fs.clone(), *mode)
            }
            // 一括リネームの Redo: 前向きのプラン（old_path → new_name）を再適用する（#935）。
            OperationRecord::BatchRename { fs, undo } => jm.request_batch_rename(
                undo.to_redo_plan(),
                crate::domain::file_system::RenameIntent::NewName,
                fs.clone(),
                hwnd,
            ),
            // 属性一括変更の Redo: その操作が変えたビットだけ付け直す（#939 / #1464）。
            OperationRecord::SetAttributes { fs, items } => {
                let entries = items.iter().map(AttrChangeItem::redo_entry).collect();
                jm.request_change_attributes(entries, fs.clone())
            }
            // タイムスタンプ一括変更の Redo: 各項目を新日時（変更した種別のみ）へ設定する（#939）。
            OperationRecord::UpdateTimestamps { fs, items } => {
                let entries = items.iter().map(|i| (i.path.clone(), i.new)).collect();
                let names = items.iter().map(|i| i.name.clone()).collect();
                jm.request_update_timestamps(entries, names, fs.clone(), hwnd)
            }
            // 画像の回転の Redo: 同じ向きへ無劣化で回し直す（#2016）。
            OperationRecord::RotateImages { items, turn, .. } => {
                Self::request_rotate(jm, items, *turn)
            }
            OperationRecord::Opaque { .. } => None,
        });
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Redo(entry),
            OpLabel::new(crate::fl!("progress-operation-redo")),
        );
    }

    /// 画像の回転の Undo / Redo を投げる（#2016）。無劣化だけで回す——記録に載るのは無劣化で
    /// 回せた項目だけで、その逆と回し直しも無劣化で回る。結果の受け皿は読まない（済み／未済は
    /// 実績の `(p, p)` から `split_bulk_change` が分ける）。
    fn request_rotate(
        jm: &crate::application::job_manager::JobManager,
        items: &[PathBuf],
        turn: crate::application::image_rotate::QuarterTurn,
    ) -> Option<JobId> {
        use crate::application::job_manager::{RotateImagesOutcome, RotateTarget};
        let targets = items
            .iter()
            .map(|p| RotateTarget {
                path: p.clone(),
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string()),
            })
            .collect();
        jm.request_rotate_images(
            targets,
            turn,
            crate::application::image_rotate::RotateMode::LosslessOnly,
            Arc::new(crate::infrastructure::image_rotate::WicImageRotator),
            Arc::new(std::sync::Mutex::new(RotateImagesOutcome::default())),
        )
    }

    /// JobManager を借用してジョブ投入クロージャを実行する。未設定なら `None`。
    fn with_jm<F>(state: &WindowState, f: F) -> Option<JobId>
    where
        F: FnOnce(&JobManager) -> Option<JobId>,
    {
        state.services.job_manager.as_ref().and_then(f)
    }

    /// 投入結果を受けて処理中カウント・操作ラベル・pending 文脈を登録する。
    fn finish_submit(
        state: &mut WindowState,
        job_id: Option<JobId>,
        ctx: JobHistoryContext,
        label: OpLabel,
    ) {
        if let Some(id) = job_id {
            state.ui.undo.pending.insert(id, ctx);
            crate::presentation::windows::window_state::FileOperationController::record_job_submission(
                state,
                id,
                Some(label),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::Descend;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use crate::tests::temp_files::TempConfig;

    fn opaque() -> OperationRecord {
        OperationRecord::Opaque { op_type: 999 }
    }

    /// ごみ箱内パスを `trash_paths` に持つ Delete レコード（捕捉済み）。`fs` は
    /// 渡されたものを使い、ごみ箱能力の有無で可逆性を切り替えてテストする。
    fn delete_record(fs: Arc<dyn FileSystem>, trash_paths: Vec<PathBuf>) -> OperationRecord {
        OperationRecord::Delete {
            virtual_trash: None,
            fs,
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
            trash_paths,
        }
    }

    #[test]
    fn forward_success_pushes_undo_and_clears_redo() {
        let mut s = UndoState::default();
        // 既存の redo 系列を用意し、前向き操作成功でクリアされることを確認する。
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, true, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
        assert!(s.pending.is_empty());
    }

    /// 前向き操作を `n` 本完了させ、積まれた段の id を返す（#1463）。
    fn complete_forwards(s: &mut UndoState, n: u64) {
        for raw in 0..n {
            let id = JobId::from_raw(1000 + raw);
            s.pending.insert(id, JobHistoryContext::Forward(opaque()));
            s.apply_completion(id, true, None, Vec::new());
        }
    }

    fn stack_ids(stack: &[HistoryEntry]) -> Vec<u64> {
        stack.iter().map(|e| e.meta.id).collect()
    }

    #[test]
    fn forward_completion_stamps_increasing_id_and_time() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 3);
        assert_eq!(stack_ids(&s.undo_stack), vec![1, 2, 3]);
        assert!(s.undo_stack.iter().all(|e| e.meta.recorded_at.is_some()));
    }

    /// 任意選択 Undo で途中から抜いた段が失敗したら、先頭でなく元の位置へ戻る（#1463）。
    /// 先頭へ戻ると、次の `Z` が古い段を先に取り消し、依存の判定も逆向きに読まれる。
    #[test]
    fn reinsert_returns_failed_middle_undo_to_its_position() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 3);
        let middle = s.undo_stack.remove(1);
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(middle));

        s.apply_completion(id, false, None, Vec::new());

        assert_eq!(stack_ids(&s.undo_stack), vec![1, 2, 3]);
        assert!(s.redo_stack.is_empty());
    }

    /// `Z` の取り消しの最中に別の前向き操作が完了してから取り消しが失敗したら、戻る段は
    /// 新しい操作の**下**に入る（#1463。操作順を保つ）。
    #[test]
    fn forward_landing_during_undo_stays_above_failed_entry() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 2);
        let top = s.undo_stack.pop().unwrap();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(top));
        complete_forwards(&mut s, 1);

        s.apply_completion(id, false, None, Vec::new());

        assert_eq!(stack_ids(&s.undo_stack), vec![1, 2, 3]);
    }

    #[test]
    fn forward_failure_records_nothing() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, false, None, Vec::new());

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn undo_success_moves_to_redo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Undo(opaque().into()));

        s.apply_completion(id, true, None, Vec::new());

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
    }

    #[test]
    fn undo_failure_restores_undo_stack() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(4);
        s.pending
            .insert(id, JobHistoryContext::Undo(opaque().into()));

        s.apply_completion(id, false, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn redo_success_moves_to_undo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(5);
        s.pending
            .insert(id, JobHistoryContext::Redo(opaque().into()));

        s.apply_completion(id, true, None, Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn unrelated_job_is_ignored() {
        let mut s = UndoState::default();
        let consumed = s.apply_completion(JobId::from_raw(42), true, None, Vec::new());
        assert!(!consumed);
        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn apply_completion_reports_consumed() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(7);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));
        assert!(s.apply_completion(id, true, None, Vec::new()));
    }

    #[test]
    fn opaque_record_is_not_undoable() {
        assert!(!opaque().is_undoable());
    }

    #[test]
    fn delete_with_trash_paths_is_undoable() {
        // ごみ箱内パスを捕捉済み＋ごみ箱能力ありのローカル FS → 復元可能（#563）。
        let rec = delete_record(
            local_fs(),
            vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")],
        );
        assert!(rec.is_undoable());
    }

    #[test]
    fn delete_without_trash_paths_is_not_undoable() {
        // 捕捉漏れ／恒久削除で trash_paths が空なら、ごみ箱能力があっても Undo 不可（#563）。
        let rec = delete_record(local_fs(), vec![]);
        assert!(!rec.is_undoable());
    }

    #[test]
    fn delete_on_non_shell_actionable_fs_is_not_undoable() {
        // ごみ箱能力の無い FS（クラウド相当）は trash_paths があっても復元不可。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = delete_record(fs, vec![PathBuf::from("trash")]);
        assert!(!rec.is_undoable());
    }

    // ─── サーバー側ごみ箱の復元（#2712）の Undo の分け方 ───────────────────────

    fn trash_restorable_fs() -> Arc<dyn FileSystem> {
        let mock = MockFileSystem::new(vec![]);
        mock.set_trash_restore_support(true);
        Arc::new(mock)
    }

    /// `ids` を削除した記録（`trash == src`、名前は `<id>.txt`）。
    fn gd_delete_entry(ids: &[&str]) -> HistoryEntry {
        OperationRecord::Delete {
            fs: trash_restorable_fs(),
            paths: ids
                .iter()
                .map(|i| PathBuf::from(format!("gdrive://{i}")))
                .collect(),
            names: ids.iter().map(|i| format!("{i}.txt")).collect(),
            trash_paths: ids
                .iter()
                .map(|i| PathBuf::from(format!("gdrive://{i}")))
                .collect(),
            virtual_trash: None,
        }
        .into()
    }

    /// `restore_trashed` の実績（戻せた分と、ごみ箱にも無い分）。
    fn gd_restore_info(restored: &[&str], gone: &[&str]) -> TransferUndoInfo {
        let p = |i: &&str| PathBuf::from(format!("gdrive://{i}"));
        TransferUndoInfo {
            items: restored.iter().map(|i| (p(i), p(i))).collect(),
            trash_gone: gone.iter().map(p).collect(),
            clean: true,
            changed_any: !restored.is_empty(),
            ..Default::default()
        }
    }

    /// 記録の `(names)`。`paths` / `trash_paths` と同順同数であることも確かめる。
    fn gd_names(e: &HistoryEntry) -> Vec<String> {
        match &e.record {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(paths.len(), names.len());
                assert_eq!(paths, trash_paths);
                names.clone()
            }
            _ => panic!("Delete であること"),
        }
    }

    fn names_of(v: &[&str]) -> Vec<String> {
        v.iter().map(|i| format!("{i}.txt")).collect()
    }

    /// A は戻り B は一時的な失敗: 戻せた A は Redo 側、B は Undo 側に残る。実績を捨てて全体を
    /// Undo に戻すと、戻った A が Redo に載らず落ちる。
    #[test]
    fn trash_restore_undo_partial_moves_restored_to_redo() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&["A"], &[]))) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(gd_names(&done), names_of(&["A"]));
                assert_eq!(gd_names(&rest), names_of(&["B"]));
            }
            _ => panic!("Partial であること"),
        }
        // 成功で全件戻れば Whole、何も戻らなければ Unchanged。
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&gd_restore_info(&["A", "B"], &[]))),
            HistoryOutcome::Whole
        ));
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&gd_restore_info(&[], &[]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// A は戻り B はごみ箱にも無い: A は Redo 側、B は記録から外れる（どちらにも残らない）。
    #[test]
    fn trash_restore_undo_drops_gone_items() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&["A"], &["B"]))) {
            HistoryOutcome::Reduced { done, rest } => {
                assert_eq!(gd_names(&done.expect("done")), names_of(&["A"]));
                assert!(rest.is_none());
            }
            _ => panic!("Reduced であること"),
        }
    }

    /// 全部ごみ箱にも無い: 記録ごと消える。残すと先頭に居座って `Z` が古い履歴へ届かない。
    #[test]
    fn trash_restore_undo_all_gone_discards_record() {
        let entry = gd_delete_entry(&["A", "B"]);
        assert!(matches!(
            split_history_outcome(
                &entry,
                true,
                false,
                Some(&gd_restore_info(&[], &["A", "B"]))
            ),
            HistoryOutcome::Reduced {
                done: None,
                rest: None
            }
        ));
    }

    /// A は無く B は一時的な失敗: A は捨て、B だけ Undo 側に残して再試行できる。
    #[test]
    fn trash_restore_undo_gone_and_failed_keeps_rest() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, true, false, Some(&gd_restore_info(&[], &["A"]))) {
            HistoryOutcome::Reduced { done, rest } => {
                assert!(done.is_none());
                assert_eq!(gd_names(&rest.expect("rest")), names_of(&["B"]));
            }
            _ => panic!("Reduced であること"),
        }
    }

    /// `apply_completion` を通して: 全部ごみ箱に無い Undo の完了後、その記録は Undo スタックから
    /// 消え、下の記録が先頭になる（Redo にも載らない）。`Unchanged` 扱いだと記録が居座って落ちる。
    #[test]
    fn trash_restore_undo_all_gone_unblocks_the_stack() {
        let mut s = UndoState::default();
        complete_forwards(&mut s, 1);
        let below = s.undo_stack[0].meta.id;
        let entry = gd_delete_entry(&["A"]);
        s.push_undo(entry);
        let top = s.undo_stack.pop().unwrap();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(top));

        s.apply_completion(id, false, Some(gd_restore_info(&[], &["A"])), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(s.undo_stack.last().unwrap().meta.id, below);
        assert!(s.redo_stack.is_empty());
    }

    /// 削除ジョブ（Redo の再削除）の実績: `sent` をごみ箱へ送れた（`trash == src`）。
    fn gd_redelete_info(sent: &[&str]) -> TransferUndoInfo {
        let p = |i: &&str| PathBuf::from(format!("gdrive://{i}"));
        TransferUndoInfo {
            items: sent.iter().map(|i| (p(i), p(i))).collect(),
            deleted_paths: sent.iter().map(p).collect(),
            clean: true,
            changed_any: !sent.is_empty(),
            ..Default::default()
        }
    }

    /// Redo（再びごみ箱へ）の部分成功・途中キャンセル: 送れた A は Undo 側、B は Redo 側に残る。
    /// 分けずに全体を Redo へ戻すと、ごみ箱にある A がどの記録にも載らない（PR#2723 レビュー P2）。
    #[test]
    fn trash_delete_redo_partial_moves_sent_to_undo() {
        let entry = gd_delete_entry(&["A", "B"]);
        match split_history_outcome(&entry, false, false, Some(&gd_redelete_info(&["A"]))) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(gd_names(&done), names_of(&["A"]));
                assert_eq!(gd_names(&rest), names_of(&["B"]));
            }
            _ => panic!("Partial であること"),
        }
        // 全件送れれば Whole、何も送れなければ Unchanged。
        assert!(matches!(
            split_history_outcome(&entry, false, true, Some(&gd_redelete_info(&["A", "B"]))),
            HistoryOutcome::Whole
        ));
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&gd_redelete_info(&[]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// `apply_completion` を通して: A だけ送れて失敗した Redo の後、Undo の先頭は A だけの Delete
    /// （`trash_paths` も A）で、Redo には B だけが残る。直後の `Z` が A を戻せる。
    #[test]
    fn trash_delete_redo_partial_keeps_sent_item_undoable() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(gd_delete_entry(&["A", "B"])));

        s.apply_completion(id, false, Some(gd_redelete_info(&["A"])), Vec::new());

        let top = s.undo_stack.last().expect("A の記録が Undo に載る");
        assert_eq!(gd_names(top), names_of(&["A"]));
        assert!(top.record.is_undoable());
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(gd_names(&s.redo_stack[0]), names_of(&["B"]));
    }

    // ─── #935 一括リネーム Undo ──────────────────────────────────────────────

    /// `old1.txt -> new1.txt` / `old2.txt -> new2.txt` の実績を持つ一括リネームレコード。
    fn batch_rename_record(fs: Arc<dyn FileSystem>) -> OperationRecord {
        use crate::application::batch_rename::RenamedEntry;
        let entry = |n: u32| RenamedEntry {
            old_path: PathBuf::from(format!("C:\\d\\old{n}.txt")),
            old_name: format!("old{n}.txt"),
            new_path: PathBuf::from(format!("C:\\d\\new{n}.txt")),
            new_name: format!("new{n}.txt"),
        };
        OperationRecord::BatchRename {
            fs,
            undo: BatchRenameUndo {
                entries: vec![entry(1), entry(2)],
            },
        }
    }

    #[test]
    fn batch_rename_is_undoable_on_local_fs() {
        assert!(batch_rename_record(local_fs()).is_undoable());
    }

    #[test]
    fn batch_rename_is_not_undoable_on_non_shell_actionable_fs() {
        // ごみ箱能力の無い FS（クラウド相当）は単一 Rename と同様に Undo 対象外。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(!batch_rename_record(fs).is_undoable());
    }

    #[test]
    fn batch_rename_with_no_entries_is_not_undoable() {
        // 実績 0 件（1 件も改名できなかった）レコードは戻す対象が無いため Undo 不可。
        let rec = OperationRecord::BatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo::default(),
        };
        assert!(!rec.is_undoable());
    }

    // ─── #2376 元の名前を正確に戻せない改名 ─────────────────────────────────

    /// `C:\d\` 直下の `a<未対サロゲート>b.txt`。`String` では表せない（一覧の表示名は
    /// `a\u{FFFD}b.txt` に落ちる, #1563）。
    fn unpaired_surrogate_path() -> PathBuf {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = "C:\\d\\a".encode_utf16().collect();
        wide.push(0xD800);
        wide.extend("b.txt".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// 元の名前を `String` で表せない単独リネームは Undo できない（#2376）。表示名の
    /// `a\u{FFFD}b.txt` へ戻すと、元の名前ではない別のファイル名を黙って作る。
    #[test]
    fn rename_with_unpaired_surrogate_name_is_not_undoable() {
        let rename_from = |old_path: PathBuf| OperationRecord::Rename {
            fs: local_fs(),
            old_path,
            old_name: "a\u{FFFD}b.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\x.txt"),
            new_name: "x.txt".to_string(),
        };
        assert!(
            !rename_from(unpaired_surrogate_path()).is_undoable(),
            "表せない名前へは戻せない"
        );
        // 対照: 名前そのものに U+FFFD を持つ（実名が表せる）なら戻せる。`old_name` ではなく
        // `old_path` で判定していることを固定する。
        assert!(rename_from(PathBuf::from("C:\\d\\a\u{FFFD}b.txt")).is_undoable());
    }

    /// 一括リネームは 1 件でも戻せない名前があれば全体を Undo 不可にする（#2376。1 バッチ =
    /// 1 操作なので一部だけ戻さない）。
    #[test]
    fn batch_rename_with_one_unrestorable_entry_is_not_undoable() {
        let mut rec = batch_rename_record(local_fs());
        let OperationRecord::BatchRename { undo, .. } = &mut rec else {
            unreachable!()
        };
        undo.entries[1].old_path = unpaired_surrogate_path();
        undo.entries[1].old_name = "a\u{FFFD}b.txt".to_string();
        assert!(!rec.is_undoable());
    }

    /// 投入時の「全件成功すればこうなる」リスト（old{n} -> new{n} を n 件）。
    fn pending_batch(fs: Arc<dyn FileSystem>, n: u32) -> PendingBatchRename {
        use crate::application::batch_rename::RenamedEntry;
        PendingBatchRename {
            fs,
            undo: BatchRenameUndo {
                entries: (1..=n)
                    .map(|i| RenamedEntry {
                        old_path: PathBuf::from(format!("C:\\d\\old{i}.txt")),
                        old_name: format!("old{i}.txt"),
                        new_path: PathBuf::from(format!("C:\\d\\new{i}.txt")),
                        new_name: format!("new{i}.txt"),
                    })
                    .collect(),
            },
        }
    }

    /// 実績（実際に改名できた対）を載せた完了通知。
    fn renamed_info(n: u32, clean: bool) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: (1..=n)
                .map(|i| {
                    (
                        PathBuf::from(format!("C:\\d\\old{i}.txt")),
                        PathBuf::from(format!("C:\\d\\new{i}.txt")),
                    )
                })
                .collect(),
            clean,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// 単独リネームの前向き記録（計画上は `C:\d\a.txt` -> `C:\d\b.txt`）。
    fn rename_record() -> OperationRecord {
        OperationRecord::Rename {
            fs: local_fs(),
            old_path: PathBuf::from("C:\\d\\a.txt"),
            old_name: "a.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\b.txt"),
            new_name: "b.txt".to_string(),
        }
    }

    pub(super) fn rename_info(old: &str, new: &str) -> TransferUndoInfo {
        let mut info = renamed_info(0, true);
        info.items = vec![(PathBuf::from(old), PathBuf::from(new))];
        info
    }

    fn rename_dest(rec: &OperationRecord) -> (PathBuf, String) {
        match rec {
            OperationRecord::Rename {
                new_path, new_name, ..
            } => (new_path.clone(), new_name.clone()),
            _ => panic!("Rename が返るべき"),
        }
    }

    /// #2353: シェルが衝突回避で付けた実宛先（`b (2).txt`）が記録される。計画上の `b.txt` の
    /// ままだと、Undo が衝突した他人のファイルを改名する。
    #[test]
    fn build_rename_record_uses_actual_destination() {
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        let rec = build_rename_record(rename_record(), Some(&info));
        assert_eq!(
            rename_dest(&rec),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    /// #2353: 実宛先を運ばない FS（`None`）や旧パスの合わない対、`Rename` 以外は変えない。
    #[test]
    fn build_rename_record_keeps_plan_without_actual() {
        let planned = (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string());
        assert_eq!(
            rename_dest(&build_rename_record(rename_record(), None)),
            planned
        );
        let other = rename_info("C:\\d\\zzz.txt", "C:\\d\\b (2).txt");
        assert_eq!(
            rename_dest(&build_rename_record(rename_record(), Some(&other))),
            planned
        );
        assert!(matches!(
            build_rename_record(opaque(), Some(&other)),
            OperationRecord::Opaque { op_type: 999 }
        ));
    }

    /// #2353: 完了通知の実績が `apply_completion` を経て、積まれる Rename に反映される。
    #[test]
    fn forward_rename_completion_records_actual_destination() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(rename_record()));
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            rename_dest(&s.undo_stack.last().expect("積まれる").record),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    fn create_dir_rec(fs: Arc<dyn FileSystem>) -> OperationRecord {
        OperationRecord::Create {
            fs,
            created: PathBuf::from("C:\\d\\folder"),
            name: "folder".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\d"),
            },
        }
    }

    fn created_of(rec: &OperationRecord) -> (PathBuf, String) {
        match rec {
            OperationRecord::Create { created, name, .. } => (created.clone(), name.clone()),
            _ => panic!("Create が返るべき"),
        }
    }

    /// #2344: 新規フォルダーは完了通知が運んだ実パス（シェルが衝突で付けた `folder (2)`）で
    /// 記録される。計画の `folder` のままだと、Undo が衝突した他人のフォルダーを消す。
    #[test]
    fn forward_create_dir_completion_records_actual_created_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(create_dir_rec(fs)));
        let info = rename_info("C:\\d", "C:\\d\\folder (2)");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            created_of(&s.undo_stack.last().expect("積まれる").record),
            (PathBuf::from("C:\\d\\folder (2)"), "folder (2)".to_string())
        );
    }

    /// #2344: やり直し（Redo）で作り直した新規フォルダーも実パスで積み直す。前向きだけ直すと、
    /// やり直しで `folder (2)` になったとき次の Undo が他人の `folder` を消す。
    #[test]
    fn redo_create_dir_completion_records_actual_created_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let info = rename_info("C:\\d", "C:\\d\\folder (2)");
        assert_eq!(
            created_of(&rebuild_redo_record(create_dir_rec(fs), Some(info))),
            (PathBuf::from("C:\\d\\folder (2)"), "folder (2)".to_string())
        );
    }

    /// #2344: 途中の階層を含む名前（`2024/Q1`）は最後のセグメントだけが実名になる。丸ごと
    /// `Q1` にすると Redo が親の直下に作る。
    #[test]
    fn build_create_dir_record_keeps_intermediate_segments_of_the_name() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let rec = OperationRecord::Create {
            fs,
            created: PathBuf::from("C:\\d\\2024\\Q1"),
            name: "2024/Q1".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\d"),
            },
        };
        let info = rename_info("C:\\d", "C:\\d\\2024\\Q1");
        assert_eq!(
            created_of(&build_create_dir_record(rec, Some(&info))),
            (PathBuf::from("C:\\d\\2024\\Q1"), "2024/Q1".to_string())
        );
    }

    /// #2344: 実績が無い・取り消せない FS（クラウド）・`Dir` 以外は計画のまま。
    #[test]
    fn build_create_dir_record_keeps_plan_otherwise() {
        let planned = (PathBuf::from("C:\\d\\folder"), "folder".to_string());
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        assert_eq!(
            created_of(&build_create_dir_record(create_dir_rec(local), None)),
            planned
        );
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let info = rename_info("C:\\d", "id-chain/0xABC");
        assert_eq!(
            created_of(&build_create_dir_record(create_dir_rec(cloud), Some(&info))),
            planned
        );
        assert!(matches!(
            build_create_dir_record(opaque(), Some(&info)),
            OperationRecord::Opaque { op_type: 999 }
        ));
    }

    fn rename_source(rec: &OperationRecord) -> (PathBuf, String) {
        match rec {
            OperationRecord::Rename {
                old_path, old_name, ..
            } => (old_path.clone(), old_name.clone()),
            _ => panic!("Rename が返るべき"),
        }
    }

    /// `C:\d\a.txt -> C:\d\b.txt` と `C:\d\c.txt -> C:\d\e.txt` の一括リネーム。
    fn two_item_batch_rename() -> OperationRecord {
        use crate::application::batch_rename::RenamedEntry;
        let entry = |old: &str, new: &str| RenamedEntry {
            old_path: PathBuf::from(format!("C:\\d\\{old}")),
            old_name: old.to_string(),
            new_path: PathBuf::from(format!("C:\\d\\{new}")),
            new_name: new.to_string(),
        };
        OperationRecord::BatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo {
                entries: vec![entry("a.txt", "b.txt"), entry("c.txt", "e.txt")],
            },
        }
    }

    fn batch_entries(rec: &OperationRecord) -> Vec<(String, String)> {
        match rec {
            OperationRecord::BatchRename { undo, .. } => undo
                .entries
                .iter()
                .map(|e| {
                    // パスと表示名が食い違っていないことも同時に見る。
                    assert_eq!(e.old_path.file_name().unwrap().to_str(), Some(&*e.old_name));
                    assert_eq!(e.new_path.file_name().unwrap().to_str(), Some(&*e.new_name));
                    (e.old_name.clone(), e.new_name.clone())
                })
                .collect(),
            _ => panic!("BatchRename が返るべき"),
        }
    }

    fn history(record: OperationRecord) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta::default(),
            record,
            tag_changes: Vec::new(),
            tag_spans: None,
        }
    }

    /// #2353: 単独リネームの Undo（`b.txt -> a.txt`）が、改名後に利用者が作った `a.txt` と衝突して
    /// `a (2).txt` に戻ったら、Redo の出所を `a (2).txt` にする。`a.txt` のままだと Redo が
    /// **利用者のファイル**を改名する。
    #[test]
    fn undo_of_rename_that_collided_redoes_from_the_actual_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Undo(history(rename_record())));
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        let rec = &s.redo_stack.last().expect("Redo へ積まれる").record;
        assert_eq!(
            rename_source(rec),
            (PathBuf::from("C:\\d\\a (2).txt"), "a (2).txt".to_string())
        );
        assert_eq!(
            rename_dest(rec),
            (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string()),
            "改名後の側は変えない"
        );
    }

    /// #2353: 単独リネームの Redo（`a.txt -> b.txt`）が衝突して `b (2).txt` になったら、次の Undo が
    /// そこから戻るようにする。
    #[test]
    fn redo_of_rename_that_collided_undoes_from_the_actual_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(history(rename_record())));
        let info = rename_info("C:\\d\\a.txt", "C:\\d\\b (2).txt");
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        let rec = &s.undo_stack.last().expect("Undo へ積まれる").record;
        assert_eq!(
            rename_dest(rec),
            (PathBuf::from("C:\\d\\b (2).txt"), "b (2).txt".to_string())
        );
    }

    /// #2353: 一括リネームの Undo / Redo も、実績に現れた項目だけを実名へ直す（現れない項目は計画どおり）。
    #[test]
    fn undo_and_redo_of_batch_rename_follow_the_actual_names() {
        let mut s = UndoState::default();
        let undo_id = JobId::from_raw(1);
        s.pending.insert(
            undo_id,
            JobHistoryContext::Undo(history(two_item_batch_rename())),
        );
        // 戻しは `new_path -> old_name`。`b.txt` の戻しだけ衝突した。
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        assert!(s.apply_completion(undo_id, true, Some(info), Vec::new()));
        let undone = s.redo_stack.pop().expect("Redo へ積まれる").record;
        assert_eq!(
            batch_entries(&undone),
            vec![
                ("a (2).txt".to_string(), "b.txt".to_string()),
                ("c.txt".to_string(), "e.txt".to_string()),
            ]
        );

        let redo_id = JobId::from_raw(2);
        s.pending
            .insert(redo_id, JobHistoryContext::Redo(history(undone)));
        // やり直しは `old_path -> new_name`。今度は `c.txt` 側が衝突した。
        let info = rename_info("C:\\d\\c.txt", "C:\\d\\e (2).txt");
        assert!(s.apply_completion(redo_id, true, Some(info), Vec::new()));
        assert_eq!(
            batch_entries(&s.undo_stack.last().expect("Undo へ積まれる").record),
            vec![
                ("a (2).txt".to_string(), "b.txt".to_string()),
                ("c.txt".to_string(), "e (2).txt".to_string()),
            ]
        );
    }

    /// #2353（PR#2355 レビュー P1）: 一括リネームの前向きの記録も、完了通知の実績（実宛先）で
    /// 確定する。投入時のエントリは計画値で、プランの後に他プロセスが `b.txt` を作るとシェルは
    /// `b (2).txt` を付ける——計画のまま積むと次の Undo が衝突相手の `b.txt` を改名する。実績に
    /// 現れない項目は積まず、計画どおりの項目はそのまま。
    #[test]
    fn forward_batch_rename_completion_records_actual_destinations() {
        use crate::application::batch_rename::RenamedEntry;
        let entry = |old: &str, new: &str| RenamedEntry {
            old_path: PathBuf::from(format!("C:\\d\\{old}")),
            old_name: old.to_string(),
            new_path: PathBuf::from(format!("C:\\d\\{new}")),
            new_name: new.to_string(),
        };
        let pending = PendingBatchRename {
            fs: local_fs(),
            undo: BatchRenameUndo {
                entries: vec![
                    entry("a.txt", "b.txt"),
                    entry("c.txt", "e.txt"),
                    entry("f.txt", "g.txt"),
                ],
            },
        };
        let mut info = renamed_info(0, false);
        info.items = vec![
            (
                PathBuf::from("C:\\d\\a.txt"),
                PathBuf::from("C:\\d\\b (2).txt"),
            ),
            (PathBuf::from("C:\\d\\c.txt"), PathBuf::from("C:\\d\\e.txt")),
        ];
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::ForwardBatchRename(pending));
        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert_eq!(
            batch_entries(&s.undo_stack.last().expect("積まれる").record),
            vec![
                ("a.txt".to_string(), "b (2).txt".to_string()),
                ("c.txt".to_string(), "e.txt".to_string()),
            ]
        );
    }

    /// #2353: 戻しが `a (2).txt` に着地したら、当てるタグの付け替えも積み直す付け替えも
    /// `a (2).txt` へ向ける。記録どおり `a.txt` へ当てると、改名の後に利用者が作った `a.txt` に
    /// タグが付き、自分のファイルからは外れる。
    #[test]
    fn undo_of_rename_that_collided_retargets_the_tag_changes() {
        let key = |p: &str| {
            crate::domain::virtual_path::VirtualPath::Physical(PathBuf::from(p)).to_canonical_url()
        };
        let moved = |from: &str, to: &str| TagKeyChange::Moved {
            from: key(from),
            to: key(to),
            tags: Vec::new(),
        };
        let done = HistoryEntry {
            meta: EntryMeta::default(),
            record: rename_record(),
            tag_changes: vec![moved("C:\\d\\a.txt", "C:\\d\\b.txt")],
            tag_spans: None,
        };
        let info = rename_info("C:\\d\\b.txt", "C:\\d\\a (2).txt");
        let expected = vec![moved("C:\\d\\a (2).txt", "C:\\d\\b.txt")];
        assert_eq!(history_tag_changes(&done, true, Some(&info)), expected);

        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Undo(done));
        assert!(s.apply_completion(id, true, Some(info), Vec::new()));
        assert_eq!(
            s.redo_stack.last().expect("Redo へ積まれる").tag_changes,
            expected
        );
    }

    /// #2353: 実績を運ばない FS（`None`）の Undo / Redo では記録を変えない。
    #[test]
    fn undo_and_redo_of_rename_keep_the_record_without_actual() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Undo(history(rename_record())));
        assert!(s.apply_completion(id, true, None, Vec::new()));
        let rec = s.redo_stack.pop().expect("Redo へ積まれる").record;
        assert_eq!(
            rename_source(&rec),
            (PathBuf::from("C:\\d\\a.txt"), "a.txt".to_string())
        );
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(history(rec)));
        assert!(s.apply_completion(id, true, None, Vec::new()));
        assert_eq!(
            rename_dest(&s.undo_stack.last().expect("Undo へ積まれる").record),
            (PathBuf::from("C:\\d\\b.txt"), "b.txt".to_string())
        );
    }

    /// 3 件の一括リネーム記録（`old{i}.txt <-> new{i}.txt`、i = 1..=3）。
    fn batch3(tag_changes: Vec<TagKeyChange>, tag_spans: Option<Vec<usize>>) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::BatchRename {
                fs: local_fs(),
                undo: pending_batch(local_fs(), 3).undo,
            },
            tag_changes,
            tag_spans,
        }
    }

    /// 戻し（`undo`）／やり直し（`!undo`）の実績。`done` は済んだ項目の 0 始まり番号、`back` は
    /// 着地名の上書き（番号 -> 名前）。戻しは `new_path -> old`、やり直しは `old_path -> new`。
    fn batch_progress(undo: bool, done: &[usize], back: &[(usize, &str)]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = done
            .iter()
            .map(|&i| {
                let n = i + 1;
                let (from, to) = if undo {
                    (format!("new{n}.txt"), format!("old{n}.txt"))
                } else {
                    (format!("old{n}.txt"), format!("new{n}.txt"))
                };
                let to = back
                    .iter()
                    .find(|(j, _)| *j == i)
                    .map_or(to, |(_, name)| (*name).to_string());
                (
                    PathBuf::from(format!("C:\\d\\{from}")),
                    PathBuf::from(format!("C:\\d\\{to}")),
                )
            })
            .collect();
        info
    }

    /// 記録の `old_name` を並べる（どの項目が載っているかの見分け用）。
    fn old_names(entry: &HistoryEntry) -> Vec<String> {
        match &entry.record {
            OperationRecord::BatchRename { undo, .. } => {
                undo.entries.iter().map(|e| e.old_name.clone()).collect()
            }
            _ => panic!("BatchRename が返るべき"),
        }
    }

    fn tag_moved(i: u32) -> TagKeyChange {
        TagKeyChange::Moved {
            from: format!("k{i}"),
            to: format!("n{i}"),
            tags: Vec::new(),
        }
    }

    fn complete_history(
        s: &mut UndoState,
        ctx: JobHistoryContext,
        success: bool,
        info: Option<TransferUndoInfo>,
    ) {
        let id = JobId::from_raw(77);
        s.pending.insert(id, ctx);
        assert!(s.apply_completion(id, success, info, Vec::new()));
    }

    /// #2358: 一括リネームの Undo が部分失敗したら、戻せた項目（0・2 番）だけが Redo へ、戻せな
    /// かった項目（1 番）は Undo に残る。全体を Undo へ戻すと、戻せなかった項目が次の Undo の
    /// 投入前チェックで記録ごと破棄され二度と戻せず、戻った項目は Redo できない。
    #[test]
    fn batch_rename_undo_partial_failure_moves_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(true, &[0, 2], &[])),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt"]);
        assert_eq!(old_names(&s.redo_stack[0]), vec!["old1.txt", "old3.txt"]);
    }

    /// #2358: Redo 側も対称。やり直せた項目だけが Undo へ、残りは Redo に残る。
    #[test]
    fn batch_rename_redo_partial_failure_moves_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(false, &[1], &[])),
        );
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt"]);
        assert_eq!(old_names(&s.redo_stack[0]), vec!["old1.txt", "old3.txt"]);
    }

    /// #2358: Redo へ積む済みの部分は、戻しの実績（`a (2).txt` 等）で作り直す（#2353 と同じ）。
    #[test]
    fn batch_rename_partial_undo_rebuilds_done_part_with_actual_destination() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(true, &[0], &[(0, "old1 (2).txt")])),
        );
        let OperationRecord::BatchRename { undo, .. } = &s.redo_stack[0].record else {
            panic!("BatchRename が返るべき");
        };
        assert_eq!(undo.entries.len(), 1);
        assert_eq!(undo.entries[0].old_name, "old1 (2).txt");
        assert_eq!(
            undo.entries[0].old_path,
            PathBuf::from("C:\\d\\old1 (2).txt")
        );
        // 戻せなかった側は記録のまま。
        assert_eq!(old_names(&s.undo_stack[0]), vec!["old2.txt", "old3.txt"]);
    }

    /// #2358: 区切りが整合していれば、タグ変更は各項目の区間のまま done / rest へ振り分ける。
    #[test]
    fn batch_rename_partial_undo_splits_tag_changes_by_spans() {
        let entry = batch3(
            vec![tag_moved(1), tag_moved(2), tag_moved(3)],
            Some(vec![1, 0, 2]),
        );
        let info = batch_progress(true, &[0, 2], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert_eq!(
            done.tag_changes,
            vec![tag_moved(1), tag_moved(2), tag_moved(3)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert!(rest.tag_changes.is_empty());
        assert_eq!(rest.tag_spans, Some(vec![0]));

        // 済んだのが 1 番だけなら、その項目の区間（0 件）だけが done、残りは rest。
        let info = batch_progress(true, &[1], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(done.tag_spans, Some(vec![0]));
        assert_eq!(
            rest.tag_changes,
            vec![tag_moved(1), tag_moved(2), tag_moved(3)]
        );
        assert_eq!(rest.tag_spans, Some(vec![1, 2]));
    }

    /// #2358: 区切りが無い（または合計が合わない）と、どの変更が戻った項目のものか決められない。
    /// done はタグ無し、全部を rest に残す。
    #[test]
    fn partial_split_without_spans_keeps_all_tags_on_rest() {
        let info = batch_progress(true, &[0], &[]);
        for spans in [None, Some(vec![1, 1, 1])] {
            let entry = batch3(vec![tag_moved(1), tag_moved(2)], spans);
            let HistoryOutcome::Partial { done, rest } =
                split_history_outcome(&entry, true, false, Some(&info))
            else {
                panic!("Partial が返るべき");
            };
            assert!(done.tag_changes.is_empty());
            assert_eq!(done.tag_spans, None);
            assert_eq!(rest.tag_changes, vec![tag_moved(1), tag_moved(2)]);
            assert_eq!(rest.tag_spans, None);
        }
    }

    /// #2358: 失敗通知でも全項目が済んでいれば成功と同じ扱い（Undo・Redo とも元に残さない）。
    #[test]
    fn batch_rename_failed_undo_with_all_items_done_is_treated_as_success() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(true, &[0, 1, 2], &[])),
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);

        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(batch3(Vec::new(), None)),
            false,
            Some(batch_progress(false, &[0, 1, 2], &[])),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(s.undo_stack.len(), 1);
    }

    /// #2366: 部分失敗で分けた残りの再試行が 1 件も進まなくても、元のスタックへ戻す（破棄しない）。
    /// #2358 はここで記録を捨てていたが、その理由（戻し先の異常名を検証が毎回弾く）は無くなり、
    /// 残る失敗はロック・スキップ・キャンセルのような一時的なものなので、捨てると後で戻せない。
    #[test]
    fn retrying_the_partial_rest_without_progress_keeps_it() {
        for undo in [true, false] {
            let ctx = |e: HistoryEntry| {
                if undo {
                    JobHistoryContext::Undo(e)
                } else {
                    JobHistoryContext::Redo(e)
                }
            };
            let origin = |s: &mut UndoState| {
                std::mem::take(if undo {
                    &mut s.undo_stack
                } else {
                    &mut s.redo_stack
                })
            };
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                ctx(batch3(Vec::new(), None)),
                false,
                Some(batch_progress(undo, &[0, 2], &[])),
            );
            let rest = origin(&mut s).pop().expect("残りが元の側へ残る");
            complete_history(
                &mut s,
                ctx(rest),
                false,
                Some(batch_progress(undo, &[], &[])),
            );
            let kept = origin(&mut s);
            assert_eq!(kept.len(), 1, "undo={undo}: 進まなかった残りを捨てない");
            assert_eq!(old_names(&kept[0]), vec!["old2.txt"], "undo={undo}");
        }
    }

    /// #2358: 1 件も済んでいない失敗（実績なし・空の実績）は従来どおり元のスタックへ戻す。
    #[test]
    fn batch_rename_failed_undo_with_nothing_done_keeps_record() {
        for info in [None, Some(batch_progress(true, &[], &[]))] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Undo(batch3(Vec::new(), None)),
                false,
                info,
            );
            assert!(s.redo_stack.is_empty());
            assert_eq!(old_names(&s.undo_stack[0]).len(), 3);
        }
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(batch3(Vec::new(), None)),
            false,
            None,
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(old_names(&s.redo_stack[0]).len(), 3);
    }

    /// #2358: `BatchRename` 以外の失敗は、実績があっても従来どおり元のスタックへ戻す。
    #[test]
    fn non_batch_rename_failure_keeps_record_even_with_actual() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(history(rename_record())),
            false,
            Some(rename_info("C:\\d\\b.txt", "C:\\d\\a.txt")),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(s.undo_stack.len(), 1);

        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(history(opaque())),
            false,
            Some(renamed_info(1, false)),
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
    }

    #[test]
    fn batch_rename_full_success_records_all_entries() {
        let rec =
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(3, true)))
                .expect("record");
        match &rec {
            OperationRecord::BatchRename { undo, .. } => assert_eq!(undo.len(), 3),
            _ => panic!("BatchRename が返るべき"),
        }
    }

    /// 途中キャンセル・部分失敗でも、実際に改名できた分だけを 1 バッチとして記録する。
    /// これが無いと半分改名された状態が履歴に載らず、次の Undo が 1 つ前の操作を取り消す。
    #[test]
    fn batch_rename_partial_records_only_completed_entries() {
        // 3 件投入・2 件成功（キャンセル相当で clean=false）。
        let rec =
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(2, false)))
                .expect("部分成功でも記録されるべき");
        match &rec {
            OperationRecord::BatchRename { undo, .. } => {
                assert_eq!(undo.len(), 2);
                assert_eq!(undo.entries[0].new_name, "new1.txt");
                assert_eq!(undo.entries[1].new_name, "new2.txt");
            }
            _ => panic!("BatchRename が返るべき"),
        }
        assert!(rec.is_undoable(), "成功分は取り消せるべき");
    }

    /// #2358: 一括リネームの前向き記録は、項目ごとのタグ変更件数を `entries` と同順で
    /// `tag_spans` に載せる。1 番が欠けても（実績が 2 件）、件数 0 の項目があっても、区切りは
    /// 確定した `entries` に揃い合計が変更件数に一致する。合計が合わない・順序が違う（区間が
    /// 別の項目を指す）・件数を持つ項目が記録に無いなら `None`。
    #[test]
    fn forward_batch_rename_records_tag_spans_aligned_to_entries() {
        let moved = |i: u32| TagKeyChange::Moved {
            from: format!("k{i}"),
            to: format!("n{i}"),
            tags: Vec::new(),
        };
        let old = |i: u32| PathBuf::from(format!("C:\\d\\old{i}.txt"));
        let run = |changes: Vec<TagKeyChange>, spans: Vec<(PathBuf, usize)>| {
            let mut info = renamed_info(3, false);
            info.items.remove(0); // 1 番は改名できなかった。
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
            );
            assert!(s.apply_completion_with_tag_spans(id, false, Some(info), changes, Some(spans)));
            s.undo_stack.pop().expect("積まれるべき")
        };

        // 実績順。件数 0 の 2 番を含む。記録されない 1 番が件数 0 で混ざっても読み飛ばす。
        let entry = run(
            vec![moved(1), moved(2)],
            vec![(old(1), 0), (old(2), 0), (old(3), 2)],
        );
        let OperationRecord::BatchRename { undo, .. } = &entry.record else {
            panic!("BatchRename が返るべき");
        };
        assert_eq!(undo.entries.len(), 2);
        assert_eq!(entry.tag_spans, Some(vec![0, 2]));
        assert_eq!(entry.tag_changes.len(), 2);

        // 合計が変更件数と合わないなら区切りは持たない。
        assert_eq!(
            run(
                vec![moved(1), moved(2), moved(3)],
                vec![(old(2), 0), (old(3), 2)]
            )
            .tag_spans,
            None
        );
        // 順序が記録と違えば、件数だけ並べ替えても区間が別の項目を指すので持たない。
        assert_eq!(
            run(vec![moved(1), moved(2)], vec![(old(3), 2), (old(2), 0)]).tag_spans,
            None
        );
        // 件数を持つ項目が記録に無い（変更列に記録外の項目の分が混ざる）なら持たない。
        assert_eq!(
            run(
                vec![moved(1), moved(2)],
                vec![(old(1), 1), (old(2), 0), (old(3), 1)]
            )
            .tag_spans,
            None
        );

        // spans を渡さない経路（他の種別・不明）は None。
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
        );
        assert!(s.apply_completion(id, true, Some(renamed_info(3, true)), vec![moved(1)]));
        assert_eq!(s.undo_stack[0].tag_spans, None);
    }

    #[test]
    fn batch_rename_nothing_renamed_records_nothing() {
        // 1 件も改名できていない（即キャンセル等）なら実変更が無いので記録しない
        // （古い Undo を塞がない）。
        assert!(
            build_batch_rename_record(pending_batch(local_fs(), 3), Some(renamed_info(0, false)))
                .is_none()
        );
        assert!(build_batch_rename_record(pending_batch(local_fs(), 3), None).is_none());
    }

    /// 完了通知の実績が届けば、ジョブ失敗（キャンセル）でも `undo_stack` へ積まれる。
    #[test]
    fn forward_batch_rename_pushes_on_cancelled_job() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(40);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardBatchRename(pending_batch(local_fs(), 3)),
        );

        // success = false（OperationCancelled 相当）でも 2 件は改名済み。
        s.apply_completion(id, false, Some(renamed_info(2, false)), Vec::new());

        assert_eq!(s.undo_stack.len(), 1, "成功分が履歴へ積まれるべき");
        assert!(s.undo_stack[0].is_undoable());
        assert!(
            s.redo_stack.is_empty(),
            "新たな前向き変更なので redo は無効化"
        );
    }

    #[test]
    fn batch_rename_target_paths_flip_by_direction() {
        let rec = batch_rename_record(local_fs());
        // Undo は改名後のパスが、Redo は改名前のパスが揃っている必要がある。
        let (_, undo_targets) = target_paths(&rec, HistoryDirection::Undo).expect("undo targets");
        assert_eq!(
            undo_targets,
            vec![
                PathBuf::from("C:\\d\\new1.txt"),
                PathBuf::from("C:\\d\\new2.txt")
            ]
        );
        let (_, redo_targets) = target_paths(&rec, HistoryDirection::Redo).expect("redo targets");
        assert_eq!(
            redo_targets,
            vec![
                PathBuf::from("C:\\d\\old1.txt"),
                PathBuf::from("C:\\d\\old2.txt")
            ]
        );
    }

    /// ごみ箱内パス（復元の鍵）を組む。`$R` 名だけ渡せば済むようにしてある。
    fn trash(name: &str) -> PathBuf {
        PathBuf::from(format!("C:\\$Recycle.Bin\\x\\{name}"))
    }

    /// 削除の完了通知を組む。`captured` は `(元パス, ごみ箱内の $R 名)`。
    ///
    /// `changed_any` は**捕捉の有無と独立**に決まる（#1757）ので、材料が空でも真にできる形に
    /// してある——ここを件数から導くと、テストの側で欠陥を再現できなくなる。
    fn delete_info(captured: &[(&str, &str)]) -> TransferUndoInfo {
        // 捕捉できたものは当然「消えたもの」でもある（材料と同一性は別の枠だが、
        // ローカル FS の通常の削除では同じ集合になる）。
        let deleted: Vec<&str> = captured.iter().map(|(src, _)| *src).collect();
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: captured
                .iter()
                .map(|(src, name)| (PathBuf::from(src), trash(name)))
                .collect(),
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            // 出所 FS は 1 つ（複数 FS を可逆にしないための二重ガード。#1757）。
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
        }
    }

    /// **復元の材料を持たない FS**（捕捉非対応のクラウド・恒久削除）の完了通知。
    /// 消えた同一性だけを載せる。`deleted` が空なら「何かは消えたがどれとは言えない」。
    fn delete_info_without_material(deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
        }
    }

    /// 全件捕捉＋ローカル FS → trash_paths を載せた可逆 Delete（従来どおり）。
    #[test]
    fn build_delete_record_clean_capture_is_undoable() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs.clone()),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\a.txt", "$R1.txt")])));
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(paths, &vec![PathBuf::from("C:\\a.txt")]);
                assert_eq!(names, &vec!["a.txt".to_string()]);
                assert_eq!(trash_paths, &vec![trash("$R1.txt")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    /// シェルを持たず `supports_trash_restore` を宣言する FS（Google Drive, #2712）の削除は、
    /// 捕捉したサーバー側ごみ箱のパス（`trash == src`）を載せた可逆 Delete になる。判定を
    /// シェル限定に戻すと `trash_paths` が空になり落ちる。
    #[test]
    fn delete_on_trash_restorable_remote_is_undoable() {
        let mock = MockFileSystem::new(vec![]);
        mock.set_trash_restore_support(true);
        assert!(mock.as_shell_actionable().is_none());
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("gdrive://A")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info(&[("gdrive://A", "gdrive://A")])));
        match &rec {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(trash_paths, &vec![trash("gdrive://A")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    /// 対照: シェルも `supports_trash_restore` も無い FS（その他のクラウド）は、同じ材料が
    /// 来ても `trash_paths` を載せず Undo 不可のまま。
    #[test]
    fn delete_on_plain_remote_stays_not_undoable() {
        let mock = MockFileSystem::new(vec![]);
        assert!(mock.as_shell_actionable().is_none());
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("gdrive://A")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info(&[("gdrive://A", "gdrive://A")])));
        match &rec {
            OperationRecord::Delete { trash_paths, .. } => assert!(trash_paths.is_empty()),
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable());
    }

    /// **部分的にしか消えなかった削除は、消えた分だけを可逆に記録する**（#1764）。
    ///
    /// 2 件選んで 1 件がロックで残ったとき、旧実装は全件を載せたうえで `trash_paths` を空に
    /// していた＝消えた側も復元できず、`Z` は「取り消せません」で 1 段消費するだけだった。
    /// `paths` / `names` も一緒に絞るのが要点——`trash_paths` だけ絞ると、Redo（再削除）が
    /// **消えなかった項目まで**消しにいく（`build_duplicate_record` / #1427 と同型）。
    #[test]
    fn build_delete_record_records_only_what_was_actually_deleted() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs.clone()),
            paths: vec![
                PathBuf::from("C:\\gone.txt"),
                PathBuf::from("C:\\locked.txt"),
            ],
            names: vec!["gone.txt".to_string(), "locked.txt".to_string()],
        };
        // 捕捉できたのは 1 件だけ（もう 1 件はロックで残った）。
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\gone.txt", "$R1.txt")])));
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(
                    paths,
                    &vec![PathBuf::from("C:\\gone.txt")],
                    "残った側を Redo で巻き込まない"
                );
                assert_eq!(names, &vec!["gone.txt".to_string()]);
                assert_eq!(trash_paths, &vec![trash("$R1.txt")]);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable(), "消えた側は Z で戻せる");
    }

    /// **材料が無いことは「消えなかった」ではない**（#1757）。捕捉非対応の FS は成功しても
    /// 実績が空なので、そこで実績分へ絞ると成功した削除が空のレコードになる。
    ///
    /// 同一性すら名指しできない（`deleted_paths` も空）ときは投入した全件を載せる。
    #[test]
    fn build_delete_record_without_material_keeps_every_submitted_path() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")],
            names: vec!["a.txt".to_string(), "b.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info_without_material(&[])));
        match &rec {
            OperationRecord::Delete {
                paths, trash_paths, ..
            } => {
                assert_eq!(paths.len(), 2, "材料が無いだけで消えている");
                assert!(trash_paths.is_empty());
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable(), "復元の鍵が無いので取り消せない");
    }

    /// **復元の鍵が無くても、同一性が分かれば実績分だけを記録する**（#1764 / PR#1776 レビュー）。
    ///
    /// 捕捉非対応の FS（クラウド・接続型）は 1 件ずつ消していくので途中で失敗しうる。鍵が
    /// 無いことを理由に投入した全件へ戻すと、**残っている項目まで「消した」という記録**になり、
    /// 履歴が実際の操作を表さなくなる。
    #[test]
    fn build_delete_record_without_material_still_narrows_to_what_was_deleted() {
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\gone.txt"), PathBuf::from("C:\\left.txt")],
            names: vec!["gone.txt".to_string(), "left.txt".to_string()],
        };
        let rec = build_delete_record(pd, Some(delete_info_without_material(&["C:\\gone.txt"])));
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                ..
            } => {
                assert_eq!(paths, &vec![PathBuf::from("C:\\gone.txt")]);
                assert_eq!(names, &vec!["gone.txt".to_string()]);
                assert!(trash_paths.is_empty(), "復元の鍵は無い");
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(!rec.is_undoable());
    }

    #[test]
    fn build_delete_record_missing_info_is_not_undoable() {
        // 捕捉情報なし（通知を載せない経路）→ 非可逆 Delete。
        let fs = local_fs();
        let pd = PendingDelete {
            fs: Some(fs),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, None);
        assert!(!rec.is_undoable());
    }

    /// 投入時の文脈は、**ジョブへ渡すのと同じ項目列**から対象 FS と paths/names を導く（#1757）。
    ///
    /// 出所が割れていれば `fs` は `None`——代表 1 つを載せると、Redo（再削除）が別 FS のパスを
    /// その FS へ投げる（#1545 の事故形）。
    #[test]
    fn a_pending_delete_derives_its_fs_from_the_item_list() {
        let local = local_fs();
        let cloud: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let src = |path: &str, name: &str, fs: &Arc<dyn FileSystem>| TransferSource {
            path: PathBuf::from(path),
            name: name.to_string(),
            fs: fs.clone(),
            rel_dir: Vec::new(),
            dest_name: None,
            descend: None,
            subtree: None,
        };

        let single = PendingDelete::from_sources(&[
            src("C:\\a.txt", "a.txt", &local),
            src("C:\\b.txt", "b.txt", &local),
        ]);
        assert!(single.fs.is_some(), "同一 FS の選択なら対象 FS は定まる");
        assert_eq!(
            single.paths,
            vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")]
        );
        assert_eq!(single.names, vec!["a.txt", "b.txt"]);

        let mixed = PendingDelete::from_sources(&[
            src("C:\\a.txt", "a.txt", &local),
            src("gdrive://x", "報告書", &cloud),
        ]);
        assert!(
            mixed.fs.is_none(),
            "複数 FS にまたがる削除は逆操作の材料を持たない"
        );
        assert_eq!(mixed.names, vec!["a.txt", "報告書"], "表示名は項目列のもの");
    }

    /// **失敗した削除でも、消えたものがあれば履歴に積む**（#1757 / PR#1773 レビュー P1）。
    ///
    /// 複数 FS にまたがる削除は FS ごとに順に実行するので、グループ 1 が成功しグループ 2 が
    /// 失敗する。ここを `success` だけで見ると、実体が消えているのに履歴へ何も載らず、直後の
    /// `Z` が**一つ前の無関係な操作**を取り消す（#1720 と同じ失敗条件）。
    #[test]
    fn a_failed_delete_that_trashed_something_still_lands_in_the_history() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1757);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: None, // 複数 FS にまたがる削除
                paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("gdrive://x")],
                names: vec!["a.txt".to_string(), "報告書".to_string()],
            }),
        );
        // グループ 1（ローカル）は消せた。グループ 2（クラウド）で失敗＝ジョブは Err。
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert!(
            matches!(
                s.undo_stack.last().map(|e| &e.record),
                Some(OperationRecord::Opaque {
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS
                })
            ),
            "消えたものがあるなら失敗でも履歴に積む: {:?}",
            s.undo_stack.len()
        );
        assert!(
            s.redo_stack.is_empty(),
            "実変更があったので redo 系列は無効"
        );
    }

    /// **捕捉非対応の FS が先に成功した削除も履歴に載ること**（PR#1773 レビュー P1 の再指摘）。
    ///
    /// クラウド FS の `delete_items` は成功しても `Ok(Vec::new())` を返す。その後のグループが
    /// 失敗すると `items` は空のままなので、**捕捉件数で「消えたか」を測ると
    /// 「何も起きなかった」と読める**——サーバー側ごみ箱へ移動済みなのに履歴へ載らず、
    /// 直後の `Z` が一つ前の無関係な操作を取り消す。判定は `changed_any` に乗せる。
    #[test]
    fn a_failed_delete_lands_in_the_history_even_when_nothing_was_captured() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1764);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: None,
                paths: vec![PathBuf::from("gdrive://x"), PathBuf::from("C:\\a.txt")],
                names: vec!["報告書".to_string(), "a.txt".to_string()],
            }),
        );
        // グループ 1（クラウド）は消せたが捕捉非対応で実績は空。グループ 2 で失敗。
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: true,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert_eq!(
            s.undo_stack.len(),
            1,
            "捕捉できていなくても、消えたなら履歴に積む"
        );
        assert!(!s.undo_stack[0].is_undoable(), "積まれるが取り消せない");
        assert!(
            s.redo_stack.is_empty(),
            "実変更があったので redo 系列は無効"
        );
    }

    /// **グループ内で部分的に失敗した削除は、消えた分を可逆に積む**（#1764）。
    ///
    /// 2 件選んで 1 件がロックで残った削除は `Err` で返るが、もう 1 件はごみ箱にある。旧実装は
    /// ここで何も積まず（`success` のときだけ積んでいた）、直後の `Z` が一つ前の無関係な操作を
    /// 取り消した。#1757 で `Opaque` は積むようになったが、それだと**消えた側も戻せない**。
    #[test]
    fn a_partially_failed_delete_is_still_undoable_for_what_it_removed() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1764);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: Some(local_fs()),
                paths: vec![
                    PathBuf::from("C:\\gone.txt"),
                    PathBuf::from("C:\\locked.txt"),
                ],
                names: vec!["gone.txt".to_string(), "locked.txt".to_string()],
            }),
        );

        // 1 件だけ消えて（捕捉あり）、もう 1 件はロックで残った＝ジョブは Err。
        assert!(s.apply_completion(
            id,
            false,
            Some(delete_info(&[("C:\\gone.txt", "$R1.txt")])),
            Vec::new()
        ));
        let record = &s.undo_stack.last().expect("消えた分は履歴に積む").record;
        match record {
            OperationRecord::Delete {
                paths, trash_paths, ..
            } => {
                assert_eq!(
                    paths,
                    &vec![PathBuf::from("C:\\gone.txt")],
                    "Redo が残った側を巻き込まない"
                );
                assert_eq!(trash_paths.len(), 1);
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(record.is_undoable(), "消えた側は Z で戻せる");
        assert!(
            s.redo_stack.is_empty(),
            "実変更があったので redo 系列は無効"
        );
    }

    /// 1 件も消えなかった失敗は積まない（実変更が無いので履歴に載せる理由がない）。
    #[test]
    fn a_failed_delete_that_removed_nothing_is_not_recorded() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1758);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: Some(local_fs()),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            }),
        );
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        assert!(s.apply_completion(id, false, Some(info), Vec::new()));
        assert!(s.undo_stack.is_empty(), "何も消えていない失敗は積まない");
        assert_eq!(s.redo_stack.len(), 1, "redo 系列もそのまま");
    }

    /// 対象 FS が 1 つに定まらない削除は `Opaque` として積む（#1757）。
    ///
    /// `trash_paths` を空にした `Delete` にすると、記録としては残るが **Redo が別 FS のパスを
    /// 1 つの FS へ投げる**。記録そのものは落とさない（#541 / #1758——`Opaque` なので直後の
    /// `Z` は「取り消せません」で止まり、一つ前の操作を飛び越えない）。
    #[test]
    fn a_multi_fs_delete_is_recorded_as_opaque() {
        let pd = PendingDelete {
            fs: None,
            paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("gdrive://x")],
            names: vec!["a.txt".to_string(), "報告書".to_string()],
        };
        // 実績（ごみ箱内パス）が載っていても、可逆な Delete へは倒さない。
        let rec = build_delete_record(pd, Some(delete_info(&[("C:\\a.txt", "$R1.txt")])));
        assert!(
            matches!(
                rec,
                OperationRecord::Opaque {
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS
                }
            ),
            "複数 FS の削除は DELETE_ITEMS の Opaque として積む"
        );
        assert!(!rec.is_undoable());
    }

    #[test]
    fn redo_delete_refreshes_trash_paths() {
        // Delete の Redo（再削除）は新しい $R パスを捕捉する。次の Undo が使えるよう、戻すレコードの
        // trash_paths は古いものではなく再削除で捕捉した新しいパスに更新されること（#563）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let stale = OperationRecord::Delete {
            virtual_trash: None,
            fs: fs.clone(),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
            trash_paths: vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$ROLD.txt")],
        };
        let id = JobId::from_raw(30);
        s.pending.insert(id, JobHistoryContext::Redo(stale.into()));
        let fresh = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt"),
            )],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        s.apply_completion(id, true, Some(fresh), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        match &s.undo_stack[0].record {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(
                    trash_paths,
                    &vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt")],
                    "再削除で捕捉した新しい $R パスに更新されるべき"
                );
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(s.undo_stack[0].is_undoable());
    }

    #[test]
    fn forward_delete_clean_pushes_undoable_delete() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let fs = local_fs();
        let id = JobId::from_raw(20);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: Some(fs.clone()),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            }),
        );
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        s.apply_completion(id, true, Some(info), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty());
    }

    /// 仮想ごみ箱の片付け（#2714）は退避フォルダー（利用者の実体ではない）の恒久削除で、
    /// 取り消す対象が無い。記録対象に入れると直後の `Z` が履歴の空きを埋める。
    #[test]
    fn discard_virtual_trash_is_not_recorded() {
        use crate::application::job_manager::file_op as op;
        assert!(!UndoController::is_recordable_mutation(
            op::DISCARD_VIRTUAL_TRASH
        ));
    }

    #[test]
    fn record_opaque_is_recordable_mutation() {
        use crate::application::job_manager::file_op as op;
        assert!(UndoController::is_recordable_mutation(op::COPY_ITEMS));
        assert!(UndoController::is_recordable_mutation(op::MOVE_ITEMS));
        // 削除でここへ来るのは恒久削除だけ（通常削除は pending 文脈が消費する）。取り返しの
        // つかない操作を履歴から落とさないため記録対象に含める（#1758）。
        assert!(UndoController::is_recordable_mutation(op::DELETE_ITEMS));
        // 復元でここへ来るのは「すべて元に戻す」だけ（削除の Undo は pending 文脈が消費する）。
        // 積まないと直後の `Z` が一つ前の無関係な操作を取り消す（#1784）。
        assert!(UndoController::is_recordable_mutation(op::RESTORE_ITEMS));
        // チェックサムファイルの作成（#1391）は生成物を消す逆操作を持たないので記録だけ。
        // 積まないと直後の `Z` が一つ前の無関係な操作を取り消す。検証は何も変えない。
        assert!(UndoController::is_recordable_mutation(op::CREATE_CHECKSUM));
        assert!(UndoController::is_recordable_mutation(op::CONVERT_TEXT));
        // 画像の回転（#2016）は再エンコードの 2 本目だけが文脈なしで来る（記録だけ）。
        assert!(UndoController::is_recordable_mutation(op::ROTATE_IMAGES));
        assert!(!UndoController::is_recordable_mutation(
            op::VERIFY_CHECKSUMS
        ));
        // 可逆系（pending 経由で記録）は Opaque 記録対象に含めない。
        assert!(!UndoController::is_recordable_mutation(op::RENAME));
    }

    /// **復元だけは `success` を実変更の代理にしない**こと（#1784）。
    ///
    /// 規則を `is_recordable_mutation` と分けてあるのはここが op ごとに違うため。表と実装を
    /// 同じ入力から突き合わせる（#1197 の型）。
    #[test]
    fn only_the_restore_requires_real_evidence() {
        use crate::application::job_manager::file_op as op;
        // (op, success, changed_any, 積むか)
        let cases = [
            (op::RESTORE_ITEMS, true, false, false),
            (op::RESTORE_ITEMS, true, true, true),
            (op::RESTORE_ITEMS, false, true, true),
            (op::RESTORE_ITEMS, false, false, false),
            (op::DELETE_ITEMS, true, false, true),
            (op::DELETE_ITEMS, false, true, true),
            (op::DELETE_ITEMS, false, false, false),
            (op::COPY_ITEMS, true, false, true),
        ];
        for (op_type, success, changed_any, expected) in cases {
            assert_eq!(
                UndoController::has_mutation_evidence(op_type, success, changed_any),
                expected,
                "op={op_type} success={success} changed_any={changed_any}"
            );
        }
    }

    /// 恒久削除（#862）の完了は履歴に `Opaque` として載ること（#1758）。
    ///
    /// 恒久削除は `ForwardDelete` 文脈を登録しないので、完了通知はどの pending にも該当しない。
    /// ここで記録しないと直後の `Z` が**一つ前の無関係な操作**を取り消す（#541 の厳密逆順が破れる）。
    #[test]
    fn permanent_delete_completion_records_an_entry_that_blocks_undo() {
        let (mut state, _cfg) = make_window_state();
        // 一つ前の操作として「取り消せる」レコードを積んでおく。恒久削除が履歴に載らないと、
        // 直後の `Z` はこれを取り消してしまう。
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "前提: 一つ前の操作は取り消せる（そうでないとこのテストのシナリオが成立しない）"
        );

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1758),
            crate::application::job_manager::file_op::DELETE_ITEMS,
            true,
            None,
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "恒久削除も履歴に積まれる（一つ前の操作を先頭から押し下げる）"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "積まれるが取り消せない（`Opaque`）"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "新規の前向き操作なので redo 系列は無効化される"
        );
    }

    /// **失敗した恒久削除でも、戻せない形で失われていれば履歴に積む**
    /// （#1757 / PR#1773 レビュー P1）。
    ///
    /// 恒久削除は文脈を持たない（#1758）ので、`success` だけを見る形では、複数 FS にまたがる
    /// 削除でグループ 1 が消えてグループ 2 が失敗したときに履歴へ何も載らない。ごみ箱内パスは
    /// 生まれないので判定材料は [`TransferUndoInfo::changed_any`] のほう。
    #[test]
    fn a_failed_permanent_delete_that_destroyed_something_still_lands_in_the_history() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());

        let changed_any = |changed_any: bool| TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            // 恒久削除で「何かは消えたが、どれとは言えない」形（同一性を名指しできない）。
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };

        // 1 件も消えていない失敗は積まない（実変更が無い）。
        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::DELETE_ITEMS,
            false,
            Some(changed_any(false)),
        );
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "何も失われていない失敗は積まない"
        );

        // 消えたものがあれば、失敗でも `Opaque` を積む。
        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(2),
            crate::application::job_manager::file_op::DELETE_ITEMS,
            false,
            Some(changed_any(true)),
        );
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "失われたものがあれば履歴に積む（一つ前の操作を飛び越えさせない）"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "積まれるが取り消せない（`Opaque`）"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "redo 系列は無効化される"
        );
    }

    /// 通常削除は `ForwardDelete` 文脈が消費するので、`Opaque` と**二重には積まれない**こと（#1758）。
    #[test]
    fn trash_delete_completion_records_exactly_one_entry() {
        let (mut state, _cfg) = make_window_state();
        let fs = local_fs();
        let job_id = JobId::from_raw(1758);
        UndoController::register_forward_delete(
            &mut state,
            job_id,
            PendingDelete {
                fs: Some(fs),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            },
        );

        UndoController::handle_completion(
            &mut state,
            job_id,
            crate::application::job_manager::file_op::DELETE_ITEMS,
            true,
            Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: vec![(
                    PathBuf::from("C:\\a.txt"),
                    PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
                )],
                clean: true,
                overwrote: false,
                overwritten: Vec::new(),
                move_source_retained: false,
                changed_any: false,
                deleted_paths: Vec::new(),
                deleted_src_fs: Vec::new(),
                acl_snapshots: Vec::new(),
                descended_placements: std::collections::HashMap::new(),
                descendant_items: Default::default(),
                retained_sources: Default::default(),
                item_src_fs: Vec::new(),
            }),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "文脈由来の `Delete` 1 件だけ（`Opaque` を重ねない）"
        );
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "ごみ箱内パスを捕捉した通常削除は取り消せる"
        );
    }

    /// **投入側の門番**（#1758）。`Opaque` を積んでよいのは「文脈を持たない削除＝恒久削除だけ」
    /// という前提そのものを固定する。
    ///
    /// この前提が崩れる（恒久削除も文脈を登録する／通常削除が登録しなくなる）と、完了時の記録は
    /// 二重になるか消えるかのどちらかになるが、`handle_completion` 側のテストは投入側を通らない
    /// ので素通りする。実際の投入関数（`submit_delete`）を通して確かめる。
    #[test]
    fn only_the_permanent_delete_is_submitted_without_a_history_context() {
        for permanent in [false, true] {
            let (mut state, _cfg) = make_window_state();
            // ジョブが採番されないと文脈は登録されない（投入側の分岐より手前で落ちる）ため、
            // 実際に採番する JobManager を挿す。
            let _rx = crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(&mut state);
            let fs = state.services.file_system.clone();
            crate::presentation::windows::window_state::FileOperationController::submit_delete(
                &mut state,
                TransferSource::all_from(
                    vec![PathBuf::from("C:\\a.txt")],
                    vec!["a.txt".to_string()],
                    &fs,
                ),
                Default::default(),
                HWND(std::ptr::null_mut()),
                permanent,
                true,
            );

            let registered = state
                .ui
                .undo
                .pending
                .values()
                .filter(|c| matches!(c, JobHistoryContext::ForwardDelete(_)))
                .count();
            if permanent {
                assert_eq!(
                    registered, 0,
                    "恒久削除は文脈を持たない（完了時に `Opaque` として積まれる側）"
                );
            } else {
                assert_eq!(
                    registered, 1,
                    "通常削除は文脈を持つ（完了時に `Delete` を確定する側）"
                );
            }
        }
    }

    // ─── #1784 ごみ箱からの復元の履歴 ───────────────────────────────────────

    /// 復元の完了通知に載せる `TransferUndoInfo`（材料は持たず、運ぶのは実変更の印だけ）。
    fn restore_info(restored_any: bool) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: restored_any,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// 「すべて元に戻す」の完了は履歴に `Opaque` として載ること（#1784）。
    ///
    /// 載せないと、直後の `Z` が**一つ前の無関係な操作**を取り消す（#541 の厳密逆順が破れる）。
    #[test]
    fn restore_all_completion_records_an_entry_that_blocks_undo() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());
        assert!(
            state.ui.undo.undo_stack[0].is_undoable(),
            "前提: 一つ前の操作は取り消せる"
        );

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1784),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            Some(restore_info(true)),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "復元も履歴に積まれる（一つ前の操作を先頭から押し下げる）"
        );
        assert!(
            !state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "積まれるが取り消せない（`Opaque`）——元の場所を持たないので逆操作を作れない"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "新規の前向き操作なので redo 系列は無効化される"
        );
    }

    /// **1 件も戻らなかった復元は、成功していても積まない**（#1784）。
    ///
    /// 「すべて元に戻す」は空のごみ箱でも実行できる（`needs_recycle_bin` は選択も件数も見ない）。
    /// `undelete` は衝突ダイアログをキャンセルされても `Ok` を返すので、`success` を実変更の
    /// 代理にすると**何もしていない操作で `Z` が塞がれる**——`Opaque` は取り消せないので
    /// `perform_undo` が消費せず、その手前の Undo へ永久に届かなくなる。
    #[test]
    fn a_successful_restore_that_restored_nothing_is_not_recorded() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            Some(restore_info(false)),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "1 件も戻っていないなら積まない（手前の Undo を塞がない）"
        );
        assert!(
            state.ui.undo.undo_stack.last().unwrap().is_undoable(),
            "先頭は一つ前の取り消せる操作のまま"
        );
    }

    /// **部分的に失敗した復元でも、戻った分があれば積む**（#1784）。
    ///
    /// 元の場所が失われている項目は Explorer でも復元できず `failed > 0` になるが、戻った項目は
    /// 実際に動いている。`success` だけを見る形では実変更が履歴から落ちる（#1764 と同じ失敗）。
    #[test]
    fn a_failed_restore_that_moved_something_still_lands_in_the_history() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());
        state.ui.undo.redo_stack.push(opaque().into());

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            false,
            Some(restore_info(true)),
        );

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            2,
            "戻ったものがあれば失敗でも積む"
        );
        assert!(
            state.ui.undo.redo_stack.is_empty(),
            "redo 系列は無効化される"
        );
    }

    /// 実績を運ぶ `TransferUndoInfo` が付かない復元完了は積まないこと（#1784）。
    ///
    /// 能力の無い FS（`as_shell_actionable()` が `None`）で弾かれた回がこれで、実体は 1 ミリも
    /// 動いていない。`undo_info` の欠落を「測れなかった＝強気に積む」と読むと、ここで `Z` が塞がる。
    #[test]
    fn a_restore_completion_without_an_outcome_is_not_recorded() {
        let (mut state, _cfg) = make_window_state();
        state.ui.undo.undo_stack.push(rename_rec(local_fs()).into());

        UndoController::handle_completion(
            &mut state,
            JobId::from_raw(1),
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            None,
        );

        assert_eq!(state.ui.undo.undo_stack.len(), 1, "実績が無いなら積まない");
    }

    /// **削除の Undo（`Z` による復元）は二重に積まれないこと**（#1784）。
    ///
    /// Undo 由来の復元は前向きの「すべて元に戻す」と**同じ `RESTORE_ITEMS`** を通るが、投入時に
    /// `Undo` 文脈を持つので `apply_completion` が消費する。ここで `Opaque` も重ねると、履歴が
    /// 1 操作ぶん膨らんだうえ Redo が塞がれる。
    #[test]
    fn an_undo_driven_restore_records_exactly_one_entry() {
        let (mut state, _cfg) = make_window_state();
        let job_id = JobId::from_raw(1784);
        let deleted = delete_record(
            local_fs(),
            vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")],
        );
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::Undo(deleted.into()));

        UndoController::handle_completion(
            &mut state,
            job_id,
            crate::application::job_manager::file_op::RESTORE_ITEMS,
            true,
            // Undo 経路の `RestoreItemsJob` は実績を載せないが、載っていても結果は変わらない
            // ことを同時に固定する（文脈の消費が先に効く）。
            Some(restore_info(true)),
        );

        assert!(
            state.ui.undo.undo_stack.is_empty(),
            "取り消した操作は undo スタックから降りたまま（`Opaque` を重ねない）"
        );
        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "取り消したレコードは redo 側へ移る"
        );
    }

    // ─── #560 copy/move Undo ────────────────────────────────────────────────

    /// ごみ箱能力あり（ローカル相当）の共有 FS を 1 つ返す。src/dest を同一 Arc にすると
    /// `is_same_filesystem`（ptr_eq）が true になり、同一 FS 条件を満たす。
    fn local_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]).shell_actionable())
    }

    fn clean_info() -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    fn pending_copy(fs: &Arc<dyn FileSystem>, is_move: bool) -> PendingTransfer {
        PendingTransfer {
            is_move,
            src_fs: Some(fs.clone()),
            dest_fs: fs.clone(),
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        }
    }

    /// 移動の記録は、その転送が実際に使った照合の有無を持つ（#2621）。成功の記録・部分失敗の
    /// 記録のどちらでも。
    ///
    /// 落ちる条件: 記録へ写さない（Redo が設定から解き直し、ダイアログでその回だけ付けた検証が外れる）。
    #[test]
    fn a_move_record_carries_the_verify_flag() {
        let fs = local_fs();
        for verify in [true, false] {
            match build_transfer_record(
                pending_copy(&fs, true).with_verify(verify),
                Some(clean_info()),
            ) {
                OperationRecord::Move { verify: got, .. } => assert_eq!(got, verify),
                _ => panic!("Move になっていない"),
            }
            match build_partial_transfer_record(
                pending_copy(&fs, true).with_verify(verify),
                Some(clean_info()),
            ) {
                Some(OperationRecord::Move { verify: got, .. }) => assert_eq!(got, verify),
                _ => panic!("Move になっていない"),
            }
        }
    }

    /// Move の Redo は、照合だけ**記録の値**に従い、それ以外は設定から解いた前向きの振る舞い。
    ///
    /// 落ちる条件: 照合を設定から解き直す（記録 true・設定 false で外れる／記録 false・設定 true で
    /// 付く）、または照合以外まで記録で上書きする。
    #[test]
    fn redo_of_a_move_follows_the_recorded_verify_flag() {
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        for setting in [true, false] {
            let policy =
                super::super::file_operation_controller::TransferPolicy::from_config(&AppConfig {
                    file_operations: Some(FileOperationsConfig {
                        verify_after_move: Some(setting),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            for recorded in [true, false] {
                let behavior = redo_move_behavior(&policy, recorded);
                assert_eq!(behavior.verify, recorded, "setting={setting}");
                let forward = policy.behavior(policy.move_acl.clone(), true);
                assert_eq!(behavior.unattended, forward.unattended);
                assert_eq!(
                    behavior.preserve_dir_timestamps,
                    forward.preserve_dir_timestamps
                );
            }
        }
    }

    /// 階層再現転送（#1645）の Redo は**同じ配置で**運び直す。
    ///
    /// レコードが持つのは `dest_dir` 1 つなので、配置を別に記録しないと Redo だけが平坦化し、
    /// 別フォルダーの同名ファイルが 1 つの宛先で衝突する——この機能が防ぐはずのものが
    /// Redo でだけ起きる。ここで見るのは `submit_forward` が使う項目列そのもの。
    #[test]
    fn redo_restores_the_recorded_placement() {
        let fs = local_fs();
        let items = vec![
            (
                PathBuf::from("C:\\proj\\src\\a\\x.txt"),
                PathBuf::from("C:\\dst\\src\\a\\x.txt"),
            ),
            (
                PathBuf::from("C:\\proj\\top.txt"),
                PathBuf::from("C:\\dst\\top.txt"),
            ),
        ];
        let rel_dirs = HashMap::from([(
            PathBuf::from("C:\\proj\\src\\a\\x.txt"),
            vec!["src".to_string(), "a".to_string()],
        )]);

        let placements = ItemPlacements {
            rel_dirs,
            dest_names: HashMap::new(),
        };
        let sources = placed_sources(srcs_of(&items), Vec::new(), &fs, &placements);
        assert_eq!(
            sources[0].rel_dir,
            vec!["src", "a"],
            "記録した所在を持つ項目は同じサブフォルダーへ戻す"
        );
        assert!(
            sources[1].rel_dir.is_empty(),
            "記録に無い項目は宛先直下（従来の平坦な転送）"
        );
    }

    /// 投入時の文脈は、**ジョブへ渡すのと同じ項目列**から出所 FS と配置の両方を導く
    /// （#1644 / #1645）。
    ///
    /// 配置を投入側（`submit_transfer`）で組み立てる形にしていた間は、そこを空にしても全テストが
    /// 緑のままだった——同じ材料から 2 度導く形は、片方だけ更新し忘れても誰も気付かない。
    #[test]
    fn a_pending_transfer_derives_both_the_source_fs_and_the_placement() {
        let fs = local_fs();
        let sources = vec![
            TransferSource {
                path: PathBuf::from("C:\\proj\\src\\a\\x.txt"),
                name: "x.txt".to_string(),
                fs: fs.clone(),
                rel_dir: Vec::new(),
                dest_name: None,
                descend: None,
                subtree: None,
            }
            .with_rel_dir(
                crate::domain::file_system::RelativeLocation::from_joined("src\\a", '\\').as_ref(),
            ),
            TransferSource {
                path: PathBuf::from("C:\\proj\\top.txt"),
                name: "top.txt".to_string(),
                fs: fs.clone(),
                rel_dir: Vec::new(),
                dest_name: None,
                descend: None,
                subtree: None,
            },
        ];
        let pt = PendingTransfer::from_sources(
            false,
            &sources,
            fs.clone(),
            PathBuf::from("C:\\dst"),
            None,
        );
        assert!(pt.src_fs.is_some(), "同一 FS の選択なら出所 FS は定まる");
        assert_eq!(
            pt.placements
                .rel_dirs
                .get(std::path::Path::new("C:\\proj\\src\\a\\x.txt")),
            Some(&vec!["src".to_string(), "a".to_string()]),
            "所在を持つ項目の配置が記録される"
        );
        assert_eq!(
            pt.placements.rel_dirs.len(),
            1,
            "宛先直下の項目は載せない（空マップ＝従来の平坦な転送）"
        );
    }

    /// 投入から記録までで配置が落ちないこと（#1645）。`build_transfer_record` は
    /// `PendingTransfer` の配置をそのままレコードへ載せる。
    #[test]
    fn a_transfer_record_carries_the_placement() {
        let fs = local_fs();
        let mut pt = pending_copy(&fs, false);
        pt.placements.rel_dirs = HashMap::from([(
            PathBuf::from("C:\\src\\a.txt"),
            vec!["src".to_string(), "a".to_string()],
        )]);
        match build_transfer_record(pt, Some(clean_info())) {
            OperationRecord::Copy { placements, .. } => {
                assert_eq!(
                    placements
                        .rel_dirs
                        .get(std::path::Path::new("C:\\src\\a.txt")),
                    Some(&vec!["src".to_string(), "a".to_string()])
                );
            }
            _ => panic!("Copy レコードになるべき（可逆条件は満たしている）"),
        }
    }

    /// 集中複写 / 集中移動（#1479）の**宛先名**も、投入 → 記録 → Redo の 3 段を往復する。
    ///
    /// 階層再現（#1645）の 3 つのテストと**同じ形で**見る。落ちる場所も同じで、どこか 1 段で
    /// 落ちると Redo だけが出所の名前へ戻り、別フォルダーの同名ファイルが 1 つの宛先で
    /// 衝突する——この機能が防ぐはずのものが Redo でだけ起きる。
    #[test]
    fn the_folded_name_round_trips_from_submission_to_redo() {
        let fs = local_fs();
        let folded = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\src\\a\\x.txt")],
            vec!["x.txt".to_string()],
            &fs,
        )
        .remove(0)
        .with_flattened_name(
            crate::domain::file_system::RelativeLocation::from_joined("src\\a", '\\').as_ref(),
            "x.txt",
            '_',
        );
        let plain = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\top.txt")],
            vec!["top.txt".to_string()],
            &fs,
        )
        .remove(0);

        // 1. 投入時の文脈は、ジョブへ渡すのと同じ項目列から宛先名を導く。
        let pt = PendingTransfer::from_sources(
            false,
            &[folded, plain],
            fs.clone(),
            PathBuf::from("C:\\dst"),
            None,
        );
        assert_eq!(
            pt.placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\src\\a\\x.txt")),
            Some(&"src_a_x.txt".to_string())
        );
        assert_eq!(
            pt.placements.dest_names.len(),
            1,
            "出所の名前のままの項目は載せない（空マップ＝従来の転送）"
        );

        // 2. 記録がそれを落とさない。
        let mut recorded = pending_copy(&fs, false);
        recorded.placements.dest_names = pt.placements.dest_names.clone();
        let placements = match build_transfer_record(recorded, Some(clean_info())) {
            OperationRecord::Copy { placements, .. } => placements,
            _ => panic!("Copy レコードになるべき（可逆条件は満たしている）"),
        };

        // 3. Redo が記録から同じ名前で組み直す。
        let items = vec![
            (
                PathBuf::from("C:\\proj\\src\\a\\x.txt"),
                PathBuf::from("C:\\dst\\src_a_x.txt"),
            ),
            (
                PathBuf::from("C:\\proj\\top.txt"),
                PathBuf::from("C:\\dst\\top.txt"),
            ),
        ];
        let sources = placed_sources(srcs_of(&items), Vec::new(), &fs, &placements);
        assert_eq!(sources[0].dest_name.as_deref(), Some("src_a_x.txt"));
        assert!(
            sources[1].dest_name.is_none(),
            "記録に無い項目は出所の名前のまま（従来の転送）"
        );
    }

    // ─── #2030 / #2033 降下集約を含む move の戻し先 ─────────────────────────

    /// 降下集約（#1984）を含む move の投入時の文脈。
    ///
    /// **配置は展開前のフォルダー 1 件しか指していない**——`expand_descended` はジョブ層で
    /// 走るので、投入時には配下のファイルがまだ現れていない。
    fn descending_move(fs: &Arc<dyn FileSystem>) -> PendingTransfer {
        PendingTransfer {
            src_dir: Some(PathBuf::from("C:\\proj")),
            placements: ItemPlacements {
                rel_dirs: HashMap::new(),
                dest_names: HashMap::from([(PathBuf::from("C:\\proj\\img"), "img".to_string())]),
            },
            descended: true,
            ..pending_copy(fs, true)
        }
    }

    /// 展開が積んだ配置 1 件（#2033）。`origin` は「戻し先から見た元の親の実名列」と「元の実名」。
    /// `top_src` は投入したトップレベル項目の FS 境界パス（#1319）。
    fn placed(
        dest_name: &str,
        origin_rel: &[&str],
        origin_name: &str,
        top_src: &str,
    ) -> crate::domain::file_system::DescendedPlacement {
        crate::domain::file_system::DescendedPlacement {
            dest_name: Some(dest_name.to_string()),
            dest_rel_dir: Vec::new(),
            origin: Some(crate::domain::file_system::DescendOrigin {
                rel_dir: origin_rel.iter().map(|s| s.to_string()).collect(),
                name: origin_name.to_string(),
            }),
            top_src: PathBuf::from(top_src),
        }
    }

    /// 展開後の実績。階層に散っていた 2 件が、畳んだ名前で 1 か所へ着いている。
    ///
    /// **配置は綴りから導かない**（#2033）——ジョブ層の `expand_descended` が展開時に FS から
    /// 受け取った実名をそのまま積んだもの。
    fn descended_info() -> TransferUndoInfo {
        TransferUndoInfo {
            links: Default::default(),
            items: vec![
                (
                    PathBuf::from("C:\\proj\\img\\a\\x.png"),
                    PathBuf::from("C:\\dst\\img_a_x.png"),
                ),
                (
                    PathBuf::from("C:\\proj\\img\\b\\x.png"),
                    PathBuf::from("C:\\dst\\img_b_x.png"),
                ),
            ],
            descended_placements: HashMap::from([
                (
                    PathBuf::from("C:\\proj\\img\\a\\x.png"),
                    placed("img_a_x.png", &["img", "a"], "x.png", r"C:\proj\img"),
                ),
                (
                    PathBuf::from("C:\\proj\\img\\b\\x.png"),
                    placed("img_b_x.png", &["img", "b"], "x.png", r"C:\proj\img"),
                ),
            ]),
            ..clean_info()
        }
    }

    /// パスの包含関係を持たない FS（フラット id のクラウド）の転送とその実績。
    ///
    /// `descended` のときは実績の配置も積む（#2033）。フラット id でも展開時の実名は取れるので、
    /// **綴りが割れないことは戻せないことを意味しない**。
    fn flat_id_move(
        fs: &Arc<dyn FileSystem>,
        descended: bool,
    ) -> (PendingTransfer, TransferUndoInfo) {
        let pt = PendingTransfer {
            src_dir: Some(PathBuf::from("gdrive://parent")),
            dest_dir: PathBuf::from("gdrive://dest"),
            descended,
            ..pending_copy(fs, true)
        };
        let placements = if descended {
            HashMap::from([(
                PathBuf::from("gdrive://child"),
                placed("img_x.png", &["img"], "x.png", "gdrive://img"),
            )])
        } else {
            HashMap::new()
        };
        let info = TransferUndoInfo {
            links: Default::default(),
            items: vec![(
                PathBuf::from("gdrive://child"),
                PathBuf::from("gdrive://landed"),
            )],
            descended_placements: placements,
            ..clean_info()
        };
        (pt, info)
    }

    /// 降下の印は**ジョブへ渡すのと同じ項目列**から導く（#2030 / #1645）。
    ///
    /// 落ちる条件: 印を導き忘れる——記録側が普通の move と見分けられなくなり、階層に散って
    /// いた n 件を `src_parent` の直下へ畳んだ名前のまま吐き出す誤復元をそのまま通す。
    #[test]
    fn a_pending_transfer_derives_the_descent_mark() {
        let fs = local_fs();
        let marked = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\img")],
            vec!["img".to_string()],
            &fs,
        )
        .remove(0)
        .with_descend(Some(Descend::Flatten { separator: '_' }));
        let plain = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\top.txt")],
            vec!["top.txt".to_string()],
            &fs,
        );

        let marked = PendingTransfer::from_sources(
            true,
            &[marked],
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(marked.descended, "降下の指示を含む転送は印が立つ");

        let plain = PendingTransfer::from_sources(
            true,
            &plain,
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(!plain.descended, "普通の転送に印は立たない");
    }

    /// 保持フィルターのマスク（#2229）だけが付いた転送も、降下集約と同じ印が立つ——
    /// `descend` は無いが `mask` が展開を起こすので、項目ごとの戻し先を要する点は同じ。
    ///
    /// 落ちる条件: `descend` の有無だけを見て `mask` を見ない（マスク付き転送の move が
    /// `src_parent` 直下へ誤って畳んだ名前で戻る）。
    #[test]
    fn a_masked_transfer_is_marked_descended() {
        let fs = local_fs();
        let masked = TransferSource::all_from(
            vec![PathBuf::from("C:\\proj\\img")],
            vec!["img".to_string()],
            &fs,
        )
        .remove(0)
        .with_subtree(Some(crate::domain::file_system::SubtreeFilter::Include(
            "*.jpg".to_string(),
        )));

        let masked = PendingTransfer::from_sources(
            true,
            &[masked],
            fs.clone(),
            PathBuf::from("C:\\dst"),
            Some(PathBuf::from("C:\\proj")),
        );
        assert!(masked.descended, "マスクだけの転送にも印が立つ");
    }

    /// 降下集約の move は、**項目ごとの戻し先**を持って可逆になる（#2030）。
    ///
    /// 落ちる条件: 戻し先の枠を作らない／キーを宛先でなく出所にする——どちらでも
    /// `submit_reverse` が引けず、n 件が `src_parent` の直下へ畳んだ名前のまま戻る。
    #[test]
    fn a_descending_move_records_where_each_item_came_from() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move {
            undo_placements, ..
        } = &rec
        else {
            panic!("降下集約の move も可逆に記録されるべき");
        };
        let dest = PathBuf::from("C:\\dst\\img_a_x.png");
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string(), "a".to_string()]),
            "戻し先は `src_parent` から元の親までのセグメント列"
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"x.png".to_string()),
            "名前は畳む前のもの"
        );
    }

    /// 降下した move が消した出所フォルダーの実績を、`src_parent` からの階層
    /// `[top_name] + sub_dirs` で記録へ載せる（#2784）。完了・部分失敗のどちらの組み立てでも。
    ///
    /// 落ちる条件: 載せない／`top_name` を落として `sub_dirs` だけにする（Undo の戻し転送が
    /// 作り直すフォルダーの相対セグメント列と食い違い、作り直した ID への付け替えが外れる）。
    #[test]
    fn a_descending_move_records_the_removed_source_dirs() {
        let fs = local_fs();
        let removed =
            |path: &str, sub_dirs: &[&str]| crate::application::job_manager::RemovedSource {
                fs: crate::application::job_manager::SourceFs(fs.clone()),
                path: PathBuf::from(path),
                top_src: PathBuf::from("C:\\proj\\img"),
                top_name: "img".to_string(),
                sub_dirs: sub_dirs.iter().map(|s| s.to_string()).collect(),
            };
        let info = || TransferUndoInfo {
            removed_sources: vec![
                removed("C:\\proj\\img\\a", &["a"]),
                removed("C:\\proj\\img", &[]),
            ],
            ..descended_info()
        };
        let expected = vec![
            RemovedDir {
                path: PathBuf::from("C:\\proj\\img\\a"),
                rel_dir: vec!["img".to_string(), "a".to_string()],
            },
            RemovedDir {
                path: PathBuf::from("C:\\proj\\img"),
                rel_dir: vec!["img".to_string()],
            },
        ];

        let rec = build_transfer_record(descending_move(&fs), Some(info()));
        let OperationRecord::Move { removed_dirs, .. } = &rec else {
            panic!("降下集約の move は Move で記録されるべき");
        };
        assert_eq!(removed_dirs, &expected, "完了した move の記録");

        let rec = build_partial_transfer_record(descending_move(&fs), Some(info()))
            .expect("部分失敗でも完了分は記録される");
        let OperationRecord::Move { removed_dirs, .. } = &rec else {
            panic!("部分失敗の記録も Move であるべき");
        };
        assert_eq!(removed_dirs, &expected, "部分失敗の move の記録");
    }

    /// 降下集約の move は、**前向きの配置も実績から導き直す**（#2030 / #1645）。
    ///
    /// 投入時の配置は展開前のフォルダーを指しているので、展開後のファイルでは引けない。
    /// 落ちる条件: 投入時の値をそのまま載せる——Redo だけが畳んだ名前を失って宛先直下へ
    /// 元の名前で落ち、別フォルダーの同名ファイルが 1 つの宛先で衝突する。
    #[test]
    fn a_descending_move_rewrites_its_forward_placement_for_redo() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move { placements, .. } = &rec else {
            panic!("降下集約の move も可逆に記録されるべき");
        };
        assert_eq!(
            placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\img\\a\\x.png")),
            Some(&"img_a_x.png".to_string()),
            "Redo は展開後のファイルを畳んだ名前で運び直す"
        );
        assert!(
            !placements
                .dest_names
                .contains_key(std::path::Path::new("C:\\proj\\img")),
            "展開前のフォルダーを指す投入時の値は残さない"
        );
    }

    /// 降下集約を含む **copy** も、Redo のために前向きの配置を実績から導き直す（#2033）。
    ///
    /// copy の Undo は生成物をごみ箱送りするので戻し先は要らないが、**Redo は要る**——投入時の
    /// 配置は展開前のフォルダーを指しているので、展開後のファイルでは引けない。落ちる条件:
    /// move 側だけ直して copy を忘れる——Redo だけが畳んだ名前を失って宛先直下へ元の名前で
    /// 落ち、別フォルダーの同名ファイルが 1 つの宛先で衝突する。
    #[test]
    fn a_descending_copy_rewrites_its_forward_placement_for_redo() {
        let fs = local_fs();
        let pt = PendingTransfer {
            is_move: false,
            ..descending_move(&fs)
        };
        let OperationRecord::Copy { placements, .. } =
            build_transfer_record(pt, Some(descended_info()))
        else {
            panic!("同一 FS のごみ箱能力ありなので Copy レコードになる");
        };
        assert_eq!(
            placements
                .dest_names
                .get(std::path::Path::new("C:\\proj\\img\\a\\x.png")),
            Some(&"img_a_x.png".to_string()),
            "Redo は展開後のファイルを畳んだ名前で運び直す"
        );
        assert!(
            !placements
                .dest_names
                .contains_key(std::path::Path::new("C:\\proj\\img")),
            "展開前のフォルダーを指す投入時の値は残さない"
        );
    }

    /// 配置を導けない降下 copy は、**記録ごと落とさずに**投入時の値へ倒す（#2033）。
    ///
    /// copy の Undo は宛先をごみ箱送りするだけなので戻し先を要さない。落ちる条件: move と
    /// 同じ規則で `Opaque` にする——取り消せるはずのコピーが履歴から消え、直後の `Z` が
    /// 一つ前の無関係な操作を取り消す。
    #[test]
    fn a_descending_copy_without_recorded_placements_is_still_undoable() {
        let fs = local_fs();
        let pt = PendingTransfer {
            is_move: false,
            ..descending_move(&fs)
        };
        let info = TransferUndoInfo {
            links: Default::default(),
            descended_placements: HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            ..descended_info()
        };
        let rec = build_transfer_record(pt, Some(info));
        assert!(
            matches!(rec, OperationRecord::Copy { .. }),
            "配置を導けなくても copy は可逆のまま"
        );
        assert!(rec.is_undoable());
    }

    /// **パーセントエンコード済みの綴りを持つ FS でも戻せる**（#2033。本 Issue の主題）。
    ///
    /// SharePoint / OneDrive / Dropbox の境界パスは `build_graph_url` がエンコードしたもので、
    /// 割ったセグメントは実名ではない（`Photo Album` は `Photo%20Album`）。#2030 はそこを
    /// 検出して非可逆へ倒していたが、記録が**展開時の実名**を運ぶようになったので綴りを
    /// 一度も読まずに戻せる。
    ///
    /// 落ちる条件: 実績の配置を読まずに境界パスを割る形へ戻す——`%` 入りの名前が
    /// `ensure_dest_subdir` へ渡り、**元の場所ではないどこかへ戻して成功を名乗る**。
    #[test]
    fn a_descending_move_on_a_percent_encoded_cloud_is_reversible() {
        let fs = local_fs();
        let base = "https://tenant.sharepoint.com/sites/Team/Shared%20Documents";
        let src = PathBuf::from(format!("{base}/Photo%20Album/%E8%B3%87%E6%96%99.txt"));
        let dest = PathBuf::from(
            "https://tenant.sharepoint.com/sites/Team/Dst/Photo%20Album_%E8%B3%87%E6%96%99.txt",
        );
        let pt = PendingTransfer {
            src_dir: Some(PathBuf::from(base)),
            dest_dir: PathBuf::from("https://tenant.sharepoint.com/sites/Team/Dst"),
            descended: true,
            ..pending_copy(&fs, true)
        };
        let info = TransferUndoInfo {
            links: Default::default(),
            items: vec![(src.clone(), dest.clone())],
            descended_placements: HashMap::from([(
                src,
                placed(
                    "Photo Album_資料.txt",
                    &["Photo Album"],
                    "資料.txt",
                    "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Photo%20Album",
                ),
            )]),
            ..clean_info()
        };
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("実名を運んでいれば URL 型クラウドでも可逆");
        };
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["Photo Album".to_string()]),
            "戻し先の階層は**デコード済みの実名**（`Photo%20Album` ではない）"
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"資料.txt".to_string()),
            "名前も実名（`%E8%B3%87%E6%96%99.txt` ではない）"
        );
    }

    /// **親子に包含関係を持たない FS（フラット id）でも戻せる**（#2033）。
    ///
    /// `gdrive://{id}` の境界形は末尾 id 単体なので `strip_prefix` は必ず外れる。綴りを割らなく
    /// なったので、あちらも同じ経路に乗る。落ちる条件: 「割れないから戻せない」を残す。
    #[test]
    fn a_descending_move_on_a_flat_id_cloud_is_reversible() {
        let fs = local_fs();
        let (pt, info) = flat_id_move(&fs, true);
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("フラット id のクラウドでも可逆");
        };
        let dest = PathBuf::from("gdrive://landed");
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string()])
        );
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"x.png".to_string())
        );
    }

    /// 実績の配置を**持たない**降下転送は非可逆（#2033）。
    ///
    /// 落ちる条件: 引けなかったキーを黙って飛ばす——その項目だけ戻し先を失い、畳んだ名前の
    /// まま `src_parent` の直下へ落ちる。「導けなかった」を既定の場所へ化けさせない（#1947）。
    #[test]
    fn a_descending_move_without_recorded_placements_stays_opaque() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            links: Default::default(),
            descended_placements: HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            ..descended_info()
        };
        assert!(matches!(
            build_transfer_record(descending_move(&fs), Some(info)),
            OperationRecord::Opaque { .. }
        ));
    }

    /// 出所での居場所を導けない項目が**1 件でも**混ざれば非可逆（#2033）。
    ///
    /// `origin` が `None` になるのは、一覧が所在を載せている（＝トップレベル項目が戻し先の
    /// 直下に居なかった）場合と、1 段の子として解釈できない綴りが混ざる場合。判断は
    /// `flatten_descend::origin_of` の 1 か所。落ちる条件: 導けた項目だけで記録を作る——
    /// バッチの一部だけが誤った親へ復元される。
    #[test]
    fn a_descending_move_with_one_underivable_origin_stays_opaque() {
        let fs = local_fs();
        let mut info = descended_info();
        info.descended_placements
            .get_mut(std::path::Path::new("C:\\proj\\img\\b\\x.png"))
            .expect("前提: 2 件とも配置を持つ")
            .origin = None;
        assert!(matches!(
            build_transfer_record(descending_move(&fs), Some(info)),
            OperationRecord::Opaque { .. }
        ));
    }

    /// 降下を含まない move には導出を課さない（#2030）。
    ///
    /// 落ちる条件: 全 move に「戻し先を導けなければ非可逆」を課す——パスの包含関係を持たない
    /// フラット id のクラウドでは、**普通の** move の Undo が軒並み失われる。
    #[test]
    fn a_plain_move_keeps_the_previous_way_of_going_back() {
        let fs = local_fs();
        let (pt, info) = flat_id_move(&fs, false);
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(pt, Some(info))
        else {
            panic!("普通の move は導出を課さずに可逆のまま");
        };
        assert!(undo_placements.is_empty(), "戻し先は空＝従来の戻し方");
    }

    /// 記録した戻し先は、**戻し転送の項目列に載る**（#2030）。`submit_reverse` が組むのと
    /// 同じヘルパーで見る。
    ///
    /// 落ちる条件: 枠は作ったのに載せ忘れる——記録だけが正しく、実際の Undo は畳んだ名前の
    /// まま `src_parent` の直下へ吐き出す。
    #[test]
    fn the_undo_transfer_carries_the_recorded_origin() {
        let fs = local_fs();
        let rec = build_transfer_record(descending_move(&fs), Some(descended_info()));
        let OperationRecord::Move {
            items,
            dest_fs,
            undo_placements,
            ..
        } = &rec
        else {
            panic!("降下集約の move も可逆に記録されるべき");
        };
        let sources = placed_sources(dests_of(items), Vec::new(), dest_fs, undo_placements);
        assert_eq!(sources[0].rel_dir, vec!["img", "a"]);
        assert_eq!(sources[0].dest_name.as_deref(), Some("x.png"));
        assert_eq!(sources[1].rel_dir, vec!["img", "b"]);
        assert_eq!(sources[1].dest_name.as_deref(), Some("x.png"));
    }

    /// 部分実行の記録（#544）でも同じ規則で判定する（#2030 / #2033）。
    ///
    /// 落ちる条件: 記録側 2 か所のうち一方だけ直す——途中で失敗した降下集約の move が、
    /// 誤った戻し先を持ったまま手動 Undo の対象になる。
    #[test]
    fn a_partial_descending_move_needs_the_same_placement() {
        let fs = local_fs();
        assert!(
            build_partial_transfer_record(descending_move(&fs), Some(descended_info())).is_some(),
            "導ける降下集約は部分 Undo も作る"
        );
        let info = TransferUndoInfo {
            links: Default::default(),
            descended_placements: HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            ..descended_info()
        };
        assert!(
            build_partial_transfer_record(descending_move(&fs), Some(info)).is_none(),
            "導けなければ部分 Undo も作らない"
        );
    }

    /// 戻し先の名前は「**その FS に現にあった名前**」なので、Windows が許さない綴りでも通す
    /// （#2030）。
    ///
    /// 落ちる条件: 前向きの生成規則（`is_generatable_name`）を戻し側にも課す——`a*b.txt` の
    /// ような名前は Google Drive / WebDAV では実在するので、1 件混ざるだけで**バッチ全体の
    /// Undo が無言で消える**。検査は展開側（`flatten_descend::origin_of`）にあるが、記録側が
    /// 受け取った値を再検査して落とさないこともここで見る。
    #[test]
    fn the_recorded_origin_keeps_a_name_only_the_source_fs_could_make() {
        let fs = local_fs();
        let src = PathBuf::from("C:\\proj\\img\\a*b.txt");
        let dest = PathBuf::from("C:\\dst\\img_a-b.txt");
        let info = TransferUndoInfo {
            links: Default::default(),
            items: vec![(src.clone(), dest.clone())],
            descended_placements: HashMap::from([(
                src,
                placed("img_a-b.txt", &["img"], "a*b.txt", r"C:\proj\img"),
            )]),
            ..clean_info()
        };
        let OperationRecord::Move {
            undo_placements, ..
        } = build_transfer_record(descending_move(&fs), Some(info))
        else {
            panic!("出所に現にあった名前なら戻せる");
        };
        assert_eq!(
            undo_placements.dest_names.get(&dest),
            Some(&"a*b.txt".to_string())
        );
        assert_eq!(
            undo_placements.rel_dirs.get(&dest),
            Some(&vec!["img".to_string()])
        );
    }

    /// 降下したフォルダーと**同時に選ばれた素のファイル**が同じバッチに混ざる形（#2030）。
    ///
    /// `apply_placement` の `Flatten` 腕は選択のうち**ディレクトリにだけ**降下の指示を載せる
    /// ので、これが実運用の普通の構成になる。落ちる条件: 降下分だけを見て配置を組む——素の
    /// ファイルが戻し先を持たず、宛先の名前のまま `src_parent` へ落ちる。
    #[test]
    fn a_descending_move_of_a_folder_and_a_loose_file_places_both() {
        let fs = local_fs();
        let mut info = descended_info();
        let loose_src = PathBuf::from("C:\\proj\\top.txt");
        let loose = PathBuf::from("C:\\dst\\top.txt");
        info.items.push((loose_src.clone(), loose.clone()));
        // 素のファイルも展開が配置を積む（降りなかった項目の枝）。畳んでいないので
        // `dest_name` は `None`、出所は戻し先の直下。
        info.descended_placements.insert(
            loose_src.clone(),
            crate::domain::file_system::DescendedPlacement {
                dest_name: None,
                dest_rel_dir: Vec::new(),
                origin: Some(crate::domain::file_system::DescendOrigin {
                    rel_dir: Vec::new(),
                    name: "top.txt".to_string(),
                }),
                top_src: loose_src.clone(),
            },
        );
        let rec = build_transfer_record(descending_move(&fs), Some(info));
        let OperationRecord::Move {
            placements,
            undo_placements,
            ..
        } = &rec
        else {
            panic!("混在バッチも可逆に記録されるべき");
        };
        assert!(
            !undo_placements.rel_dirs.contains_key(&loose),
            "出所の直下に居た項目に相対階層は載らない"
        );
        assert_eq!(
            undo_placements.dest_names.get(&loose),
            Some(&"top.txt".to_string()),
            "素のファイルも元の名前で戻す"
        );
        assert_eq!(
            undo_placements
                .rel_dirs
                .get(std::path::Path::new("C:\\dst\\img_a_x.png")),
            Some(&vec!["img".to_string(), "a".to_string()]),
            "同じバッチの降下分は階層を持ったまま"
        );
        assert!(
            !placements.dest_names.contains_key(&loose_src),
            "畳んでいない素のファイルは前向きの改名も持たない（出所の名前のまま）"
        );
    }

    // ─── #542 戻し先ディレクトリの決定（ListView / TreeView） ────────────────

    fn gd(segments: &[(&str, &str)]) -> VirtualPath {
        VirtualPath::GoogleDrive {
            segments: segments
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect(),
        }
    }

    #[test]
    fn source_parent_dir_listview_uses_current_path() {
        // ListView 選択は現在ディレクトリの子。戻し先は現在ディレクトリ自身。
        let current = VirtualPath::Physical(PathBuf::from("C:\\src"));
        let dir = source_parent_dir(FocusedPane::ListView, &current, None);
        assert_eq!(dir, PathBuf::from("C:\\src"));
    }

    #[test]
    fn source_parent_dir_treeview_uses_selected_node_parent() {
        // TreeView 選択はノード自身が対象。current はノードと一致しうるため、ノードの親が戻し先。
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(
            dir,
            PathBuf::from("C:\\src"),
            "ノードの親（C:\\src）が戻し先になるべき"
        );
    }

    #[test]
    fn source_parent_dir_treeview_gd_uses_real_parent_folder_id() {
        // GD ツリーノードの親は VirtualPath::parent で segments を pop して実フォルダー ID を得る。
        let node = gd(&[
            ("root", "Drive"),
            ("folder_id", "Folder"),
            ("dir_id", "Dir"),
        ]);
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        // 親 = 末尾 segment を除いた GD パスの to_path_buf = 直近 segment の実 ID。
        assert_eq!(dir, PathBuf::from("folder_id"));
    }

    /// 戻し先は**FS 境界形**で返す（#963 / PR #1555 レビュー指摘）。
    ///
    /// この値は move の Undo で戻し転送の**宛先ディレクトリ**として source FS へ渡る。接続型
    /// （SFTP / FTP / WebDAV / S3）の `to_path_buf()` は正規 URL なので、そのまま渡すと
    /// `debug_assert_server_path` が鳴るか、サーバー上の別パスへ書き戻すことになる（#870 と同じ形）。
    /// ツリー（ノードの親）と一覧（カレント）の両分岐を通す——片方だけ直しても穴が残る。
    #[test]
    fn source_parent_dir_returns_fs_boundary_form() {
        // (VirtualPath 文字列, ツリーの戻し先, 一覧の戻し先, 説明)
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "sftp://user@host:22/upload/sub",
                "/upload",
                "/upload/sub",
                "SFTP はサーバー絶対パス（正規 URL を渡すと戻し転送が別パスになる）",
            ),
            (
                "webdav://user@host:8080/dav/docs",
                "/dav",
                "/dav/docs",
                "WebDAV も同じ（#963 の assert が鳴る形）",
            ),
            (
                "C:\\src\\dir",
                "C:\\src",
                "C:\\src\\dir",
                "ローカルは境界形と同値（従来経路の非回帰）",
            ),
        ];

        for (path, tree_expected, list_expected, why) in cases {
            let node = VirtualPath::from_string(path);
            assert_eq!(
                source_parent_dir(FocusedPane::TreeView, &node, Some(&node)),
                PathBuf::from(*tree_expected),
                "{why}（ツリー＝ノードの親）"
            );
            assert_eq!(
                source_parent_dir(FocusedPane::ListView, &node, None),
                PathBuf::from(*list_expected),
                "{why}（一覧＝カレント）"
            );
        }
    }

    #[test]
    fn source_parent_dir_treeview_root_falls_back_to_current() {
        // ルートノード（親なし）は現在ディレクトリにフォールバックする。
        let node = gd(&[("root", "Drive")]);
        let current = VirtualPath::Physical(PathBuf::from("C:\\fallback"));
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(dir, PathBuf::from("C:\\fallback"));
    }

    #[test]
    fn tree_node_parent_location_rejects_section_pseudo_roots() {
        // ドライブ直下はセクション疑似ルート（drives://）が親になるので None。
        let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
        assert_eq!(tree_node_parent_location(&drive_root), None);

        // 通常のディレクトリはそのまま親を返す。
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        assert_eq!(
            tree_node_parent_location(&node),
            Some(VirtualPath::Physical(PathBuf::from("C:\\src")))
        );

        // UNC 共有ルートの親はサーバー `\\server`（#1489。#2107 では parent() 自体が None）。
        // サーバールートは実フォルダーでないので戻し先にしない（#2086 の「ルート級として断る」）。
        let unc_share_root = VirtualPath::Physical(PathBuf::from(r"\\server\share"));
        assert_eq!(tree_node_parent_location(&unc_share_root), None);
    }

    /// 出所が複数 FS にまたがる転送は、完全成功でも非可逆（`Opaque`）として記録する（#1644）。
    ///
    /// 逆操作の出所 FS が 1 つに定まらないため、材料そのものを持たせない（`src_fs: None`）。
    /// 代表 1 つを載せると、逆 move が**別 FS のパスをその FS へ投げる**（#1545 の事故形）。
    /// **記録は落とさない**——履歴に乗らないと、直後の `Z` が一つ前の無関係な操作を取り消す。
    #[test]
    fn a_transfer_spanning_multiple_source_filesystems_is_not_reversible() {
        let fs = local_fs();
        for is_move in [false, true] {
            let pending = PendingTransfer {
                src_fs: None,
                ..pending_copy(&fs, is_move)
            };
            let rec = build_transfer_record(pending, Some(clean_info()));
            assert!(
                matches!(rec, OperationRecord::Opaque { .. }),
                "混在転送は Opaque（is_move={is_move}）"
            );
            assert!(!rec.is_undoable(), "is_move={is_move}");

            // 部分失敗の手動 Undo（#544）でも同じ——こちらは記録そのものを作らない。
            let partial = PendingTransfer {
                src_fs: None,
                ..pending_copy(&fs, is_move)
            };
            assert!(
                build_partial_transfer_record(partial, Some(clean_info())).is_none(),
                "混在転送は部分 Undo も作らない（is_move={is_move}）"
            );
        }
    }

    /// 調整前のアクセス権は**移動のレコードにだけ**載る（#1583）。
    ///
    /// 移動は同じオブジェクトの付け替えなので、戻し転送だけでは権限が戻らない——記録が落ちると
    /// 「取り消したのに私的フォルダーの遮断が外れたまま」が残る。コピーは宛先ごとごみ箱へ送るので
    /// 持たない（持たせると、消えた宛先へ書き戻そうとする記録が履歴に残る）。
    ///
    /// **部分失敗（`build_partial_transfer_record`）でも運ぶ**——そこまでに書き換えたぶんは
    /// 実際に変わっているので、手動 Undo でも戻せる必要がある。
    #[test]
    fn only_a_move_record_carries_the_permission_snapshots() {
        let fs = local_fs();
        let snapshot = crate::domain::acl::AclSnapshot {
            path: PathBuf::from("C:\\src\\a.txt"),
            acl: vec![1, 2, 3],
            protected: true,
        };
        let info = || TransferUndoInfo {
            links: Default::default(),
            acl_snapshots: vec![snapshot.clone()],
            ..clean_info()
        };

        match build_transfer_record(pending_copy(&fs, true), Some(info())) {
            OperationRecord::Move { acl_snapshots, .. } => {
                assert_eq!(
                    acl_snapshots,
                    vec![snapshot.clone()],
                    "移動が記録を落とした"
                );
            }
            _ => panic!("Move レコードにならない"),
        }
        match build_partial_transfer_record(pending_copy(&fs, true), Some(info())) {
            Some(OperationRecord::Move { acl_snapshots, .. }) => {
                assert_eq!(
                    acl_snapshots,
                    vec![snapshot.clone()],
                    "部分失敗の手動 Undo が記録を落とした"
                );
            }
            _ => panic!("部分 Move レコードにならない"),
        }
        // コピーはそもそも持てる枠が無い（型で担保）。ここでは Copy になることだけ確かめる。
        assert!(matches!(
            build_transfer_record(pending_copy(&fs, false), Some(info())),
            OperationRecord::Copy { .. }
        ));
    }

    /// 合成一覧の戻し先は `None`（#1644）。`pinned://` を戻し転送の宛先にしてはならない。
    ///
    /// ツリー側は疑似ルート（`"://"` を含む）を除外していたが、一覧側にその除外が無かった。
    /// 一覧の分岐そのものは `source_parent_dir` の外（`selection_src_parent`）が持つので、
    /// ここでは「除外が無ければ `pinned://` が返る」という**直さなければならなかった値**を
    /// 固定して、判定の置き場所を取り違えないようにする。
    #[test]
    fn source_parent_dir_of_a_pinned_listing_would_be_the_pseudo_root() {
        let pinned = VirtualPath::from_string("pinned://");
        assert_eq!(
            source_parent_dir(FocusedPane::ListView, &pinned, None),
            PathBuf::from("pinned://"),
            "合成一覧を素通しするとどこも指さない文字列が戻し先になる"
        );
    }

    #[test]
    fn clean_same_fs_copy_builds_copy_record() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Copy { .. }));
        assert!(rec.is_undoable());
    }

    #[test]
    fn clean_same_fs_move_builds_move_record() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        match &rec {
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    /// 出所が残った move（変換して書き出した項目を含む）は、**成功で返っても** `Opaque`（#2543）。
    /// `Converted` は `clean` を落とさないので、`move_source_retained` を見ないと可逆 Move が積まれ、
    /// Undo が `.docx` をまだ在る Google ドキュメントの隣へ戻そうとする。失敗経路
    /// （`partial_record_move_with_source_retained_is_none`）と同じ規則。
    /// 落ちる条件: 成功経路で `move_source_retained` を見ない。
    #[test]
    fn transfer_record_move_with_source_retained_is_opaque() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            move_source_retained: true,
            ..clean_info()
        };
        let rec = build_transfer_record(pending_copy(&fs, true), Some(info));
        assert!(
            matches!(rec, OperationRecord::Opaque { .. }),
            "expected Opaque, got {:?}",
            std::mem::discriminant(&rec)
        );
        assert!(!rec.is_undoable());
    }

    #[test]
    fn overwrite_is_not_reversible() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            links: Default::default(),
            clean: false,
            ..clean_info()
        };
        let rec = build_transfer_record(pending_copy(&fs, false), Some(info));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #576 上書きは Explorer 準拠で OS 任せ・非可逆 ─────────────────────────

    /// 上書きが起きた（`overwrote == true`）copy/move 用 info（#576）。上書きは OS 任せで旧内容を
    /// 失うため非 clean かつ Undo 対象外になる。#544 の部分失敗テストでも使う。
    fn overwrite_info() -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: false,
            overwrote: true,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    #[test]
    fn overwrite_transfer_is_not_reversible() {
        // 上書きを伴う copy/move は OS 任せで旧内容を失い Undo 復元できないため記録のみ（#576）。
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), Some(overwrite_info()));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    #[test]
    fn missing_undo_info_is_not_reversible() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), None);
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    /// 出所と宛先の FS が別インスタンスの copy（`pending_copy` の形で FS だけ分けたもの）。
    fn pending_cross_fs_copy(
        src: Arc<dyn FileSystem>,
        dest: Arc<dyn FileSystem>,
    ) -> PendingTransfer {
        PendingTransfer {
            src_fs: Some(src),
            dest_fs: dest,
            ..pending_copy(&local_fs(), false)
        }
    }

    /// サーバー側ごみ箱から戻せるクラウド相当（シェル不可・`supports_trash_restore`）のモック。
    fn trash_restorable_cloud_fs() -> Arc<dyn FileSystem> {
        let fs = MockFileSystem::new(vec![]);
        fs.set_trash_restore_support(true);
        Arc::new(fs)
    }

    /// #2781: 宛先がローカルなら出所が別 FS（クラウド→ローカル）でも copy は可逆。Undo は宛先を
    /// シェルのごみ箱へ送るだけで出所を要さない。同一 FS を要件に残すと落ちる。
    #[test]
    fn cross_fs_copy_into_local_is_reversible() {
        let src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = build_transfer_record(pending_cross_fs_copy(src, local_fs()), Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Copy { .. }));
    }

    /// #2781: 宛先の削除が戻せるサーバー側ごみ箱へ入る FS（Google Drive・MEGA など）へのコピーは
    /// 可逆。宛先のシェル能力を要件に残すと落ちる。
    #[test]
    fn copy_into_trash_restorable_cloud_is_reversible() {
        let rec = build_transfer_record(
            pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs()),
            Some(clean_info()),
        );
        assert!(matches!(rec, OperationRecord::Copy { .. }));
    }

    /// #2781: 削除が恒久になる宛先（SFTP / WebDAV / WPD 相当。ごみ箱から戻せない）へのコピーは
    /// 非可逆のまま——Undo が恒久削除になる。`supports_permanent_delete` で判定する（既定の `false`
    /// を「ごみ箱送り」と読む）と、恒久削除の宛先まで取り消しの対象になって落ちる。
    #[test]
    fn copy_into_permanent_delete_fs_stays_opaque() {
        let dest = MockFileSystem::new(vec![]);
        dest.set_permanent_delete_support(false);
        let rec = build_transfer_record(
            pending_cross_fs_copy(local_fs(), Arc::new(dest)),
            Some(clean_info()),
        );
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #2789 転送の Undo / Redo の進捗と履歴の対象に出す名前 ──────────────

    /// 出所 1 件（表示名つき）を `dest_path` へ運んだ転送の文脈と実績。ID 型の FS なら境界パスの
    /// 末尾は ID。
    fn named_transfer(
        is_move: bool,
        src_fs: Arc<dyn FileSystem>,
        src: &str,
        name: &str,
        dest_fs: Arc<dyn FileSystem>,
        dest_path: &str,
    ) -> (PendingTransfer, TransferUndoInfo) {
        let source = TransferSource::all_from(vec![PathBuf::from(src)], vec![name.into()], &src_fs)
            .remove(0);
        let pt = PendingTransfer::from_sources(
            is_move,
            &[source],
            dest_fs,
            PathBuf::from("dest-root"),
            Some(PathBuf::from("src-root")),
        );
        let info = TransferUndoInfo {
            items: vec![(PathBuf::from(src), PathBuf::from(dest_path))],
            clean: true,
            ..Default::default()
        };
        (pt, info)
    }

    fn source_names(sources: &[TransferSource]) -> Vec<&str> {
        sources.iter().map(|s| s.name.as_str()).collect()
    }

    /// ID 型の宛先（Google Drive / Box / MEGA 相当。境界パスの末尾が ID）へのコピーの Undo は、
    /// 進捗にも取り消し履歴の対象にも出所での名前を出す。成功・途中失敗の両方の記録で。
    ///
    /// 落ちる条件: 名前を宛先パスの末尾から作る（`abc123` が出る）、または投入時の名前を記録へ
    /// 写さない。
    #[test]
    fn copy_into_an_id_based_cloud_names_the_item_by_its_source_name() {
        let transfer = || {
            named_transfer(
                false,
                local_fs(),
                r"C:\src\report.pdf",
                "report.pdf",
                trash_restorable_cloud_fs(),
                "gdrive://abc123",
            )
        };
        let (pt, info) = transfer();
        let whole = build_transfer_record(pt, Some(info));
        let (pt, info) = transfer();
        let partial = build_partial_transfer_record(pt, Some(info))
            .expect("途中失敗でも完了済みの分は記録される");
        for rec in [whole, partial] {
            assert!(matches!(rec, OperationRecord::Copy { .. }));
            assert_eq!(source_names(&undo_transfer_sources(&rec)), ["report.pdf"]);
            assert_eq!(rec.transfer_dest_names(), Some(vec!["report.pdf".into()]));
        }
    }

    /// ID 型の宛先への移動の Undo（戻し転送）も、進捗に出所での名前を出す。
    ///
    /// 落ちる条件: 戻し転送の項目列を宛先パスの末尾から名付ける（`placed_sources` が
    /// `file_names(&dests)` を使っていた形）。
    #[test]
    fn undo_of_a_move_into_an_id_based_cloud_names_the_item_by_its_source_name() {
        let (pt, info) = named_transfer(
            true,
            local_fs(),
            r"C:\src\report.pdf",
            "report.pdf",
            trash_restorable_cloud_fs(),
            "gdrive://abc123",
        );
        let rec = build_transfer_record(pt, Some(info));
        assert!(matches!(rec, OperationRecord::Move { .. }));
        assert_eq!(source_names(&undo_transfer_sources(&rec)), ["report.pdf"]);
        assert_eq!(rec.transfer_dest_names(), Some(vec!["report.pdf".into()]));
    }

    /// 出所が ID 型（クラウド→ローカル）の転送の Redo は出所での名前を出す。宛先がローカルなら
    /// Undo と履歴は宛先パスの末尾——衝突回避の別名（`photo (2).jpg`）はそこにしか現れない。
    ///
    /// 落ちる条件: Redo の項目列を出所パスの末尾から名付ける（`srcid` が出る）、または宛先が
    /// ローカルでも記録の名前を優先する（別名が元の名前に化ける）。
    #[test]
    fn redo_from_an_id_based_cloud_names_the_item_by_its_source_name() {
        for is_move in [false, true] {
            let (pt, info) = named_transfer(
                is_move,
                trash_restorable_cloud_fs(),
                "gdrive://srcid",
                "photo.jpg",
                local_fs(),
                r"C:\dst\photo (2).jpg",
            );
            let rec = build_transfer_record(pt, Some(info));
            assert!(!matches!(rec, OperationRecord::Opaque { .. }));
            assert_eq!(source_names(&redo_transfer_sources(&rec)), ["photo.jpg"]);
            assert_eq!(
                source_names(&undo_transfer_sources(&rec)),
                ["photo (2).jpg"]
            );
            assert_eq!(
                rec.transfer_dest_names(),
                Some(vec!["photo (2).jpg".into()])
            );
        }
    }

    /// **既知の制限の固定**（`names_at_dest`）: ローカル以外の宛先で衝突回避の別名に着地した項目は、
    /// 元の名前で出る。パス型のクラウド（URL の末尾はパーセントエンコード済み）でも末尾を名前に
    /// しない——エンコードされた綴りや ID を出すより読める側へ倒す。着地の名前をジョブから運ぶ
    /// 形にしたら、このテストを別名が出る形へ書き換える。
    ///
    /// 落ちる条件: ローカル以外でもパスの末尾を名前にする（`a%20(2).txt` が出る）。
    #[test]
    fn an_alias_landing_on_a_non_local_destination_shows_the_original_name() {
        let (pt, info) = named_transfer(
            false,
            local_fs(),
            r"C:\src\a b.txt",
            "a b.txt",
            trash_restorable_cloud_fs(),
            "https://cloud.example/root/a%20b%20(2).txt",
        );
        let rec = build_transfer_record(pt, Some(info));
        assert_eq!(rec.transfer_dest_names(), Some(vec!["a b.txt".into()]));
    }

    /// 降下集約（#1984）で展開された項目は、投入時の名前（キーが展開前のフォルダー）では引けない
    /// ので、展開時に FS が返した実名（`DescendOrigin::name`）を使う。
    ///
    /// 落ちる条件: 記録の名前を投入時の表だけから引く（展開した子が ID で出る）。
    #[test]
    fn a_descended_item_is_named_by_its_origin_name() {
        let (mut pt, mut info) = named_transfer(
            false,
            trash_restorable_cloud_fs(),
            "gdrive://folder",
            "folder",
            trash_restorable_cloud_fs(),
            "gdrive://landed",
        );
        pt.descended = true;
        info.items = vec![(
            PathBuf::from("gdrive://child"),
            PathBuf::from("gdrive://landed"),
        )];
        info.descended_placements.insert(
            PathBuf::from("gdrive://child"),
            DescendedPlacement {
                dest_name: None,
                dest_rel_dir: Vec::new(),
                origin: Some(crate::domain::file_system::DescendOrigin {
                    rel_dir: vec!["folder".into()],
                    name: "child.txt".into(),
                }),
                top_src: PathBuf::from("gdrive://folder"),
            },
        );
        let rec = build_transfer_record(pt, Some(info));
        assert_eq!(rec.transfer_dest_names(), Some(vec!["child.txt".into()]));
        assert_eq!(source_names(&redo_transfer_sources(&rec)), ["child.txt"]);
    }

    /// ローカルの 2 件を ID 型の宛先へ運んだコピー / 移動の記録。
    fn two_items_into_cloud(is_move: bool) -> OperationRecord {
        let src_fs = local_fs();
        let sources = TransferSource::all_from(
            vec![
                PathBuf::from(r"C:\src\a.txt"),
                PathBuf::from(r"C:\src\b.txt"),
            ],
            vec!["a.txt".into(), "b.txt".into()],
            &src_fs,
        );
        let pt = PendingTransfer::from_sources(
            is_move,
            &sources,
            trash_restorable_cloud_fs(),
            PathBuf::from("dest-root"),
            Some(PathBuf::from(r"C:\src")),
        );
        let info = TransferUndoInfo {
            items: vec![
                (
                    PathBuf::from(r"C:\src\a.txt"),
                    PathBuf::from("gdrive://ida"),
                ),
                (
                    PathBuf::from(r"C:\src\b.txt"),
                    PathBuf::from("gdrive://idb"),
                ),
            ],
            clean: true,
            ..Default::default()
        };
        build_transfer_record(pt, Some(info))
    }

    /// 分けた記録（済んだ側, 残る側）の対象の名前。
    fn partial_names(outcome: HistoryOutcome) -> (Option<Vec<String>>, Option<Vec<String>>) {
        let HistoryOutcome::Partial { done, rest } = outcome else {
            panic!("分かれるべき");
        };
        (
            done.record.transfer_dest_names(),
            rest.record.transfer_dest_names(),
        )
    }

    /// 途中で止まった Undo で記録を分けても、名前は項目と一緒に両側へ動く（コピー / 移動）。
    ///
    /// 落ちる条件: 分割で `src_names` を写さない（分けた側の名前が ID へ落ちる）、または取り違える。
    #[test]
    fn splitting_a_transfer_record_keeps_each_items_name() {
        let entry = HistoryEntry::from(two_items_into_cloud(false));
        let info = TransferUndoInfo {
            deleted_paths: vec![PathBuf::from("gdrive://ida")],
            ..Default::default()
        };
        assert_eq!(
            partial_names(split_copy(&entry, true, &info)),
            (Some(vec!["a.txt".into()]), Some(vec!["b.txt".into()]))
        );

        let entry = HistoryEntry::from(two_items_into_cloud(true));
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("gdrive://idb"),
                PathBuf::from(r"C:\src\b.txt"),
            )],
            ..Default::default()
        };
        assert_eq!(
            partial_names(split_move(&entry, true, false, &info)),
            (Some(vec!["b.txt".into()]), Some(vec!["a.txt".into()]))
        );
    }

    /// クラウドへ戻した移動の Undo で出所の ID が変わったら、名前のキーも新しい ID へ付け替える
    /// ——次の Redo の進捗が名前を引けるように。
    ///
    /// 落ちる条件: 戻しの着地で `src_names` を付け替えない（Redo の進捗に新しい ID が出る）。
    #[test]
    fn undoing_a_move_back_to_a_new_cloud_id_keeps_the_name() {
        let (pt, info) = named_transfer(
            true,
            trash_restorable_cloud_fs(),
            "gdrive://old",
            "a.txt",
            local_fs(),
            r"C:\dst\a.txt",
        );
        let rec = build_transfer_record(pt, Some(info));
        let undone = TransferUndoInfo {
            items: vec![(
                PathBuf::from(r"C:\dst\a.txt"),
                PathBuf::from("gdrive://new"),
            )],
            clean: true,
            ..Default::default()
        };
        let rec = rebuild_undone_record(rec, Some(&undone));
        let OperationRecord::Move { items, .. } = &rec else {
            panic!("Move のまま");
        };
        assert_eq!(items[0].0, PathBuf::from("gdrive://new"));
        assert_eq!(source_names(&redo_transfer_sources(&rec)), ["a.txt"]);
    }

    #[test]
    fn non_shell_actionable_fs_is_not_reversible() {
        // ごみ箱能力の無い FS（クラウド相当）の同一 FS copy は Undo 対象にしない。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pt = PendingTransfer {
            is_move: false,
            src_fs: Some(fs.clone()),
            dest_fs: fs,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #542 FS 跨ぎ move Undo ──────────────────────────────────────────────

    #[test]
    fn cross_fs_clean_move_builds_move_record() {
        // src と dest が別インスタンス（ptr_eq=false）= FS 跨ぎ。clean move は逆転送で
        // 取り消せるため Move レコードを構築する（copy と異なり同一 FS 条件は不要）。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(src),
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        match &rec {
            // 戻し先は捕捉した src_dir（出所ディレクトリ）。
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_to_cloud_dest_builds_move_record() {
        // ローカル → クラウド（ごみ箱能力なし）の clean move。逆 move は戻し転送→移動先削除の
        // cross_fs 経路を通るため、宛先がごみ箱非対応でも Undo 可能（#542 中核ケース）。
        let src: Arc<dyn FileSystem> = local_fs();
        let cloud_dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(src),
            dest_fs: cloud_dest,
            dest_dir: PathBuf::from("gdrive://folder"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Move { .. }));
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_from_cloud_uses_captured_src_dir() {
        // クラウド → ローカルの move。src が ID ベース（gdrive://{id}）で `src.parent()` が
        // 親フォルダーを導けなくても、捕捉した src_dir（実フォルダー ID）を戻し先に使うため
        // Undo で元の場所へ復元できる（#542 cloud→local 方向のバグ修正）。
        let cloud_src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local_dest: Arc<dyn FileSystem> = local_fs();
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("gdrive://file_a"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(cloud_src),
            dest_fs: local_dest,
            dest_dir: PathBuf::from("C:\\dst"),
            // 投入時に捕捉した出所フォルダーの実 ID。
            src_dir: Some(PathBuf::from("parent_folder_id")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_transfer_record(pt, Some(info));
        match &rec {
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("parent_folder_id"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn forward_transfer_clean_pushes_copy_record() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let fs = local_fs();
        let id = JobId::from_raw(10);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, true, Some(clean_info()), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Copy { .. }
        ));
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn forward_transfer_unclean_pushes_opaque() {
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(11);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let info = TransferUndoInfo {
            links: Default::default(),
            clean: false,
            ..clean_info()
        };

        s.apply_completion(id, true, Some(info), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Opaque { .. }
        ));
    }

    // ─── #544 部分失敗ロールバック（Explorer 準拠の手動 Undo 記録） ─────────────

    #[test]
    fn forward_transfer_failure_with_completed_items_records_undoable_copy() {
        // 途中失敗でも完了済みの可逆な部分集合（clean_info の items）は手動 Undo 用に Copy として
        // 記録し、`Z`（Undo）で取り消せるようにする（#544, Explorer 準拠）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(12);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, false, Some(clean_info()), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Copy { .. }
        ));
        assert!(s.undo_stack[0].is_undoable());
    }

    #[test]
    fn forward_transfer_failure_with_no_completed_items_records_nothing() {
        // 完了済み項目が無い失敗（items 空）は記録せず、古い Undo を塞がない（#544）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(13);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let empty = TransferUndoInfo {
            links: Default::default(),
            items: Vec::new(),
            ..clean_info()
        };

        s.apply_completion(id, false, Some(empty), Vec::new());

        assert!(s.undo_stack.is_empty());
    }

    #[test]
    fn forward_transfer_failure_with_overwrite_records_nothing() {
        // 上書きを伴った失敗は、完了済み項目を取り消すと上書きで消えた旧ファイルを失い得るため
        // Phase 1 では記録しない（#544）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(14);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, false, Some(overwrite_info()), Vec::new());

        assert!(s.undo_stack.is_empty());
    }

    /// #2633: 取り消せる記録（`items`）が空でも、途中で失敗した項目が宛先に残した物（`changed_any`）が
    /// あれば実変更で、Redo の系列を捨てる。`undo_stack` には何も積まない。
    /// 落ちる条件: `mutated` に `changed_any` を含めない（残した物があるのに古い Redo が生き残り、
    /// 次の Redo が実態とずれた状態へ適用される）／対照の `changed_any: false` まで捨てる。
    #[test]
    fn forward_transfer_failure_with_partial_landing_clears_redo() {
        for (changed_any, redo_len) in [(true, 0), (false, 1)] {
            let mut s = UndoState::default();
            s.redo_stack.push(opaque().into());
            let fs = local_fs();
            let id = JobId::from_raw(15);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
            );
            let info = TransferUndoInfo {
                items: Vec::new(),
                clean: false,
                overwrote: false,
                move_source_retained: false,
                changed_any,
                ..clean_info()
            };

            s.apply_completion(id, false, Some(info), Vec::new());

            assert_eq!(s.redo_stack.len(), redo_len, "changed_any={changed_any}");
            assert!(s.undo_stack.is_empty(), "changed_any={changed_any}");
        }
    }

    /// #2781: 途中失敗した FS 跨ぎ copy も、宛先が戻せるごみ箱を持てば完了済みの分を記録する
    /// （規則は `build_transfer_record` と同じ）。
    #[test]
    fn partial_record_copy_into_trash_restorable_cloud_is_built() {
        let pt = pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs());
        assert!(matches!(
            build_partial_transfer_record(pt, Some(clean_info())),
            Some(OperationRecord::Copy { .. })
        ));
    }

    /// #2781: 前向きのコピーの実績が控えた配下の着地（`descendant_items`）が、成功・途中失敗の
    /// どちらの記録の `descendant_landings` にも載る。
    /// 落ちる条件: 記録へ写さない（MEGA へコピー → `Z` → 初回の `Y` で前回の着地が空になり、配下の
    /// タグが頂点の接頭辞を差し替えただけの実在しないキーへ付く）。
    #[test]
    fn copy_record_keeps_forward_descendant_landings() {
        let landed = HashMap::from([(
            PathBuf::from("C:\\src\\a.txt"),
            vec![crate::application::job_manager::DescendantLanding {
                src: PathBuf::from("C:\\src\\a.txt\\x"),
                dest: PathBuf::from("/DIRA0001/TOP00001/FIL00001"),
                rel_dir: vec!["a.txt".to_string()],
            }],
        )]);
        let info = || TransferUndoInfo {
            descendant_items: landed.clone(),
            ..clean_info()
        };
        let pt = || pending_cross_fs_copy(local_fs(), trash_restorable_cloud_fs());
        let whole = build_transfer_record(pt(), Some(info()));
        let partial = build_partial_transfer_record(pt(), Some(info()));
        for (label, rec) in [("成功", Some(whole)), ("途中失敗", partial)] {
            let Some(OperationRecord::Copy {
                descendant_landings,
                ..
            }) = rec
            else {
                panic!("{label}: Copy が返るべき");
            };
            assert_eq!(descendant_landings, landed, "{label}");
        }
    }

    /// #2781: 削除が恒久になる宛先への途中失敗した copy は記録しない（Undo が恒久削除になる）。
    #[test]
    fn partial_record_copy_into_permanent_delete_fs_is_none() {
        let pt = pending_cross_fs_copy(local_fs(), Arc::new(MockFileSystem::new(vec![])));
        assert!(build_partial_transfer_record(pt, Some(clean_info())).is_none());
    }

    /// #2528: 無人モードの降下を含む転送が途中で失敗したとき、実績は降りた子 `(S\d\x, D\d\x)` で、
    /// `add_native` が `overwrote` を立てる。部分記録は積まない——積むと移動の Undo が `src_parent`
    /// 直下（`S\x`）へ戻し、コピーの Redo が宛先直下（`D\x`）へ落とす。
    #[test]
    fn partial_record_of_a_descended_merge_is_not_built() {
        for is_move in [false, true] {
            let fs: Arc<dyn FileSystem> = local_fs();
            let pt = PendingTransfer {
                is_move,
                src_fs: Some(fs.clone()),
                dest_fs: fs,
                dest_dir: PathBuf::from("C:\\dst"),
                src_dir: Some(PathBuf::from("C:\\src")),
                placements: ItemPlacements::default(),
                descended: false,
                verify: false,
                src_names: Default::default(),
            };
            let info = TransferUndoInfo {
                items: vec![(
                    PathBuf::from("C:\\src\\d\\x.txt"),
                    PathBuf::from("C:\\dst\\d\\x.txt"),
                )],
                clean: false,
                overwrote: true,
                ..clean_info()
            };
            assert!(
                build_partial_transfer_record(pt, Some(info)).is_none(),
                "降りた子を項目にした部分記録を積んだ（is_move={is_move}）"
            );
        }
    }

    #[test]
    fn partial_record_cross_fs_move_builds_move() {
        // FS 跨ぎ move の完了済み項目は戻し転送で取り消せる（#542 経路）ため Move を構築する。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: true,
            src_fs: Some(src),
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: Some(PathBuf::from("C:\\src")),
            placements: ItemPlacements::default(),
            descended: false,
            verify: false,
            src_names: Default::default(),
        };
        let rec = build_partial_transfer_record(pt, Some(clean_info()));
        match rec {
            Some(OperationRecord::Move { src_parent, .. }) => {
                assert_eq!(src_parent, PathBuf::from("C:\\src"));
            }
            other => panic!("expected Some(Move), got undoable={:?}", other.is_some()),
        }
    }

    #[test]
    fn partial_record_missing_info_is_none() {
        // 完了情報が無い（None）失敗は記録対象なし。
        let fs = local_fs();
        assert!(build_partial_transfer_record(pending_copy(&fs, false), None).is_none());
    }

    #[test]
    fn partial_record_move_with_source_retained_is_none() {
        // 出所削除失敗で出所が残った move は、Undo（dest を出所へ戻す）が現存出所と衝突するため
        // 記録しない（#544 Phase 2, 中間状態を放置せず安全停止）。
        let fs = local_fs();
        let info = TransferUndoInfo {
            links: Default::default(),
            move_source_retained: true,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            ..clean_info()
        };
        assert!(build_partial_transfer_record(pending_copy(&fs, true), Some(info)).is_none());
    }

    #[test]
    fn partial_record_move_source_deleted_builds_move() {
        // 出所削除に成功した move（move_source_retained=false）は可逆 Move を構築する。
        let fs = local_fs();
        let rec = build_partial_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        assert!(matches!(rec, Some(OperationRecord::Move { .. })));
    }

    #[test]
    fn forward_transfer_failure_with_partial_changes_clears_redo() {
        // 可逆レコードを作れない失敗（削除が恒久の宛先への copy = dest をごみ箱送りできない,
        // #2781）でも、完了済み項目が残るなら新たな前向き変更として redo を無効化する（履歴の
        // 分岐破壊を防ぐ）。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![])); // ごみ箱なし
        let id = JobId::from_raw(15);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(PendingTransfer {
                is_move: false,
                src_fs: Some(src),
                dest_fs: dest,
                dest_dir: PathBuf::from("C:\\dst"),
                src_dir: Some(PathBuf::from("C:\\src")),
                placements: ItemPlacements::default(),
                descended: false,
                verify: false,
                src_names: Default::default(),
            }),
        );

        s.apply_completion(id, false, Some(clean_info()), Vec::new());

        assert!(
            s.undo_stack.is_empty(),
            "削除が恒久の宛先への copy は可逆レコードを積まない"
        );
        assert!(
            s.redo_stack.is_empty(),
            "実変更が残るので redo は無効化される"
        );
    }

    #[test]
    fn forward_transfer_failure_without_changes_keeps_redo() {
        // 実変更が無い失敗（items 空・上書きなし・出所残存なし）は redo を保持する。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let fs = local_fs();
        let id = JobId::from_raw(16);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let empty = TransferUndoInfo {
            links: Default::default(),
            items: Vec::new(),
            ..clean_info()
        };

        s.apply_completion(id, false, Some(empty), Vec::new());

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1, "実変更が無い失敗は redo を保持する");
    }

    // ─── #561 複数段化と堅牢化 ───────────────────────────────────────────────

    /// `op_type` を識別子に使う Opaque を作り、スタック内の順序を検証できるようにする。
    fn tagged(n: usize) -> OperationRecord {
        OperationRecord::Opaque { op_type: n }
    }

    fn op_type_of(r: &OperationRecord) -> usize {
        match r {
            OperationRecord::Opaque { op_type } => *op_type,
            _ => panic!("expected Opaque"),
        }
    }

    /// 指定パスのみを「存在する」とみなすローカル（ごみ箱能力あり）FS。
    fn local_with(paths: Vec<&str>) -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(paths).shell_actionable())
    }

    #[test]
    fn multi_step_undo_then_redo_round_trips_in_strict_order() {
        // 3 つの前向き操作（最新が 3）を積み、連続 Undo→連続 Redo で元の順序へ厳密復帰すること。
        let mut s = UndoState::default();
        for n in [1, 2, 3] {
            s.undo_stack.push(tagged(n).into());
        }
        // 連続 Undo: 先頭を pop して Undo 成功を適用。
        for _ in 0..3 {
            let rec = s.undo_stack.pop().unwrap();
            let id = JobId::from_raw(100);
            s.pending.insert(id, JobHistoryContext::Undo(rec));
            s.apply_completion(id, true, None, Vec::new());
        }
        // redo_stack は Undo した順（3,2,1）。
        assert_eq!(
            s.redo_stack
                .iter()
                .map(|e| op_type_of(&e.record))
                .collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
        assert!(s.undo_stack.is_empty());
        // 連続 Redo: 先頭を pop して Redo 成功を適用。
        for _ in 0..3 {
            let rec = s.redo_stack.pop().unwrap();
            let id = JobId::from_raw(101);
            s.pending.insert(id, JobHistoryContext::Redo(rec));
            s.apply_completion(id, true, None, Vec::new());
        }
        // undo_stack は元の順序（1,2,3）に復帰。
        assert_eq!(
            s.undo_stack
                .iter()
                .map(|e| op_type_of(&e.record))
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn has_inflight_history_job_detects_only_undo_redo() {
        let mut s = UndoState::default();
        assert!(!s.has_inflight_history_job());
        // 前向き操作は履歴ナビゲーションではないので in-flight 扱いしない。
        s.pending
            .insert(JobId::from_raw(1), JobHistoryContext::Forward(opaque()));
        assert!(!s.has_inflight_history_job());
        // Undo/Redo は in-flight として検出される。
        s.pending
            .insert(JobId::from_raw(2), JobHistoryContext::Undo(opaque().into()));
        assert!(s.has_inflight_history_job());
    }

    #[test]
    fn opaque_record_has_no_target_to_check() {
        // Opaque は投入対象にならないため存在チェックは常に present。
        assert!(targets_present(&opaque(), HistoryDirection::Undo));
        assert!(targets_present(&opaque(), HistoryDirection::Redo));
    }

    fn rename_rec(fs: Arc<dyn FileSystem>) -> OperationRecord {
        OperationRecord::Rename {
            fs,
            old_path: PathBuf::from("C:\\old.txt"),
            old_name: "old.txt".to_string(),
            new_path: PathBuf::from("C:\\new.txt"),
            new_name: "new.txt".to_string(),
        }
    }

    #[test]
    fn undo_rename_present_when_new_path_exists() {
        // Undo は new_path を old_name へ戻すため new_path の存在が必要。
        let rec = rename_rec(local_with(vec!["C:\\new.txt"]));
        assert!(targets_present(&rec, HistoryDirection::Undo));
    }

    #[test]
    fn undo_rename_missing_when_new_path_absent() {
        // new_path が外部削除されていれば Undo 対象不在。
        let rec = rename_rec(local_with(vec![]));
        assert!(!targets_present(&rec, HistoryDirection::Undo));
    }

    /// NAS の瞬断など「分からない」（`try_exists` が `Err`）はレコードを残す（#2140）。
    ///
    /// `try_exists` を `exists` に戻す変異（`Err` が `false`＝無いに畳まれる）と
    /// `matches!(.., Ok(true))` にする変異で落ちる。
    #[test]
    fn undo_keeps_the_record_when_target_presence_is_unknown() {
        let fs: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec![])
                .presence_unknown(vec!["C:\\new.txt", "C:\\old.txt"])
                .shell_actionable(),
        );
        assert!(
            !fs.exists(std::path::Path::new("C:\\new.txt")),
            "bool の exists は Err を false に畳む＝これを見ていれば破棄される"
        );
        let rec = rename_rec(fs);
        assert!(
            targets_present(&rec, HistoryDirection::Undo),
            "分からないレコードは残す（ジョブ失敗経路に委ねる）"
        );
        assert!(
            targets_present(&rec, HistoryDirection::Redo),
            "Redo 側も同じ"
        );
    }

    #[test]
    fn redo_rename_checks_old_path() {
        // Redo は old_path を new_name へリネームするため old_path の存在が必要。
        let present = rename_rec(local_with(vec!["C:\\old.txt"]));
        assert!(targets_present(&present, HistoryDirection::Redo));
        let absent = rename_rec(local_with(vec![]));
        assert!(!targets_present(&absent, HistoryDirection::Redo));
    }

    #[test]
    fn undo_create_checks_created_path() {
        // Undo（created を削除）は created の存在が必要。
        let fs = local_with(vec!["C:\\dir"]);
        let rec = OperationRecord::Create {
            fs,
            created: PathBuf::from("C:\\dir"),
            name: "dir".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\"),
            },
        };
        assert!(targets_present(&rec, HistoryDirection::Undo));
        let absent = OperationRecord::Create {
            fs: local_with(vec![]),
            created: PathBuf::from("C:\\dir"),
            name: "dir".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\"),
            },
        };
        assert!(!targets_present(&absent, HistoryDirection::Undo));
    }

    /// Redo の容れ物は**記録した親**で、生成物から割り戻したものではない（#1855）。
    ///
    /// 名前に区切りを含むと両者は食い違う——`C:\dir` の下に `a/b` を作ると生成物は
    /// `C:\dir\a/b` で、`created.parent()` は `C:\dir\a`（誰も作っていない場所）になる。
    /// 割り戻す形へ戻ると、この Redo は「容れ物が無い」として止まる。
    #[test]
    fn redo_create_dir_needs_the_recorded_parent_not_the_split_one() {
        let rec = OperationRecord::Create {
            fs: local_with(vec!["C:\\dir"]),
            created: PathBuf::from("C:\\dir\\a/b"),
            name: "a/b".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\dir"),
            },
        };
        assert!(
            targets_present(&rec, HistoryDirection::Redo),
            "記録した親（C:\\dir）が在れば Redo できるべき"
        );

        let elsewhere = OperationRecord::Create {
            fs: local_with(vec!["C:\\other"]),
            created: PathBuf::from("C:\\dir\\a/b"),
            name: "a/b".to_string(),
            kind: CreateKind::Dir {
                parent: PathBuf::from("C:\\dir"),
            },
        };
        assert!(
            !targets_present(&elsewhere, HistoryDirection::Redo),
            "記録した親が無ければ Redo は止まるべき"
        );
    }

    // ─── ファイル一括作成（#2678）─────────────────────────────────────────

    fn null_template() -> crate::domain::shell_new::ShellNewTemplate {
        crate::domain::shell_new::ShellNewTemplate {
            extension: ".txt".to_string(),
            display_name: "Text".to_string(),
            item_name: None,
            content: crate::domain::shell_new::ShellNewContent::NullFile,
        }
    }

    fn create_files_record(fs: Arc<dyn FileSystem>, created: &[&str]) -> OperationRecord {
        OperationRecord::CreateFiles {
            fs,
            parent: PathBuf::from("C:\\dir"),
            template: null_template(),
            created: created.iter().map(PathBuf::from).collect(),
        }
    }

    /// 実績 `(作ったパス, 作ったパス)` と、削除ジョブが消したパス。
    fn create_files_info(made: &[&str], deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            items: made
                .iter()
                .map(|p| (PathBuf::from(p), PathBuf::from(p)))
                .collect(),
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            ..create_dirs_undo_info(&[])
        }
    }

    fn files_created_of(entry: &HistoryEntry) -> Vec<PathBuf> {
        match &entry.record {
            OperationRecord::CreateFiles { created, .. } => created.clone(),
            _ => panic!("CreateFiles であること"),
        }
    }

    fn pending_create_files() -> JobHistoryContext {
        JobHistoryContext::ForwardCreateFiles(PendingCreateFiles {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            template: null_template(),
        })
    }

    /// 前向きの記録は実績（実際に作れたファイル）だけを持つ。部分失敗でも作れた分があれば積み、
    /// 1 件も作れていなければ積まない（空のレコードは `Z` を 1 段無駄に消費する）。
    #[test]
    fn create_files_record_keeps_only_actual() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(
            id,
            false,
            Some(create_files_info(
                &["C:\\dir\\a1.txt", "C:\\dir\\a3.txt"],
                &[],
            )),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "失敗でも作れた分があれば積む");
        assert!(s.redo_stack.is_empty(), "前向きの操作で redo は無効化する");
        assert_eq!(
            files_created_of(&s.undo_stack[0]),
            vec![
                PathBuf::from("C:\\dir\\a1.txt"),
                PathBuf::from("C:\\dir\\a3.txt")
            ]
        );
    }

    #[test]
    fn create_files_empty_actual_records_nothing() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(id, false, Some(create_files_info(&[], &[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            s.redo_stack.len(),
            1,
            "何も作らなかったので redo は触らない"
        );
        let id = JobId::from_raw(2);
        s.pending.insert(id, pending_create_files());
        s.apply_completion(id, true, None, vec![]);
        assert!(s.undo_stack.is_empty(), "実績が無ければ成功でも積まない");
    }

    /// 可逆条件は一括フォルダー作成と同じ（ごみ箱送りなのでローカル FS 限定・実績が空なら不可）。
    /// Undo は生成物が在ること、Redo は作成先が在ることを要する。
    #[test]
    fn create_files_undoable_only_on_shell_fs_and_targets_are_created_then_parent() {
        assert!(create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt"]).is_undoable());
        assert!(
            !create_files_record(Arc::new(MockFileSystem::new(vec![])), &["C:\\dir\\a1.txt"])
                .is_undoable()
        );
        assert!(!create_files_record(local_with(vec![]), &[]).is_undoable());

        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        let (_, undo) = target_paths(&rec, HistoryDirection::Undo).expect("対象あり");
        assert_eq!(
            undo,
            vec![
                PathBuf::from("C:\\dir\\a1.txt"),
                PathBuf::from("C:\\dir\\a2.txt")
            ]
        );
        let (_, redo) = target_paths(&rec, HistoryDirection::Redo).expect("対象あり");
        assert_eq!(redo, vec![PathBuf::from("C:\\dir")]);
    }

    /// Undo のごみ箱送りが一部で失敗したら、送れた分を Redo 側へ、残った分を Undo 側へ分ける。
    /// 全体を Undo 側へ戻すと、次の `Z` の投入前チェックが送り済みの項目で成り立たず、残った
    /// ファイルが二度と取り消せなくなる。
    #[test]
    fn create_files_undo_partial_splits_by_trashed() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        s.pending.insert(id, JobHistoryContext::Undo(rec.into()));
        s.apply_completion(
            id,
            false,
            Some(create_files_info(&[], &["C:\\dir\\a1.txt"])),
            vec![],
        );
        assert_eq!(
            files_created_of(&s.redo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a1.txt")]
        );
        assert_eq!(
            files_created_of(&s.undo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a2.txt")]
        );
    }

    /// やり直しが一部で失敗したら（Undo の後に利用者が同じ名前を作った）、作り直せた分を
    /// Undo 側へ、残りを Redo 側へ分ける。作れなかった名前を Undo 側へ載せると、次の `Z` が
    /// **利用者のファイル**をごみ箱へ送る。
    #[test]
    fn create_files_redo_partial_splits_by_created() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        s.pending.insert(id, JobHistoryContext::Redo(rec.into()));
        s.apply_completion(
            id,
            false,
            Some(create_files_info(&["C:\\dir\\a2.txt"], &[])),
            vec![],
        );
        assert_eq!(
            files_created_of(&s.undo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a2.txt")]
        );
        assert_eq!(
            files_created_of(&s.redo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a1.txt")]
        );

        // 1 件も作り直せなければ記録は Redo 側のまま。
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt"]);
        s.pending.insert(id, JobHistoryContext::Redo(rec.into()));
        s.apply_completion(id, false, Some(create_files_info(&[], &[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            files_created_of(&s.redo_stack[0]),
            vec![PathBuf::from("C:\\dir\\a1.txt")]
        );
    }

    /// 成功したやり直しは生成物を今回の実績から作り直す。実績が無い経路では元の記録を保つ。
    #[test]
    fn create_files_redo_record_rebuilt_from_actual() {
        let rec = create_files_record(local_with(vec![]), &["C:\\dir\\a1.txt", "C:\\dir\\a2.txt"]);
        let rebuilt = rebuild_redo_record(
            rec.clone(),
            Some(create_files_info(&["C:\\dir\\a2.txt"], &[])),
        );
        assert_eq!(
            files_created_of(&rebuilt.into()),
            vec![PathBuf::from("C:\\dir\\a2.txt")]
        );
        let kept = rebuild_redo_record(rec, None);
        assert_eq!(files_created_of(&kept.into()).len(), 2);
    }

    /// 一括作成の記録も他の前向き完了と同じく段の同一性（`EntryMeta.id`）を振られる。振られないと
    /// 取り消し履歴の一覧（#1463）で後の一括作成だけを選んでも、同じ id 0 の古い方へ解決して
    /// 選んでいない方のファイルをごみ箱へ送る（PR#2694 レビュー P2）。
    #[test]
    fn create_files_records_get_distinct_ids_and_resolve_to_the_selected_one() {
        let mut s = UndoState::default();
        for (n, file) in [(1, "C:\\dir\\a1.txt"), (2, "C:\\dir\\b1.txt")] {
            let id = JobId::from_raw(n);
            s.pending.insert(id, pending_create_files());
            s.apply_completion(id, true, Some(create_files_info(&[file], &[])), vec![]);
        }
        let (a, b) = (s.undo_stack[0].meta.id, s.undo_stack[1].meta.id);
        assert!(a != 0 && b > a, "採番されて昇順に並ぶ（{a}, {b}）");
        assert!(s.undo_stack.iter().all(|e| e.meta.recorded_at.is_some()));
        // 互いに独立な 2 バッチの後の方だけを選ぶと、その段だけに解決する。
        assert_eq!(
            selective::plan_selective_undo(&s.undo_stack, &[b]),
            Ok(vec![b])
        );

        // 作りかけを残した単一のテンプレート作成の記録も同じく採番される。
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        let left = TransferUndoInfo {
            items: vec![(PathBuf::from("C:\\dir"), PathBuf::from("C:\\dir\\new.txt"))],
            ..create_dirs_undo_info(&[])
        };
        s.apply_completion(id, false, Some(left), vec![]);
        assert!(s.undo_stack[2].meta.id > b);
    }

    fn from_template_record() -> OperationRecord {
        OperationRecord::Create {
            fs: local_with(vec![]),
            created: PathBuf::from("C:\\dir\\new.txt"),
            name: "new.txt".to_string(),
            kind: CreateKind::FromTemplate {
                parent: PathBuf::from("C:\\dir"),
                template: null_template(),
            },
        }
    }

    /// テンプレートからの作成（#884）が失敗しても、作りかけを消せずに残した（ジョブが実績へ
    /// 載せた）なら記録を積む。実績が無い失敗は従来どおり積まない（PR#2694 レビュー P2 の再指摘）。
    #[test]
    fn failed_template_create_is_recorded_only_when_it_left_a_file_behind() {
        let left = TransferUndoInfo {
            items: vec![(PathBuf::from("C:\\dir"), PathBuf::from("C:\\dir\\new.txt"))],
            ..create_dirs_undo_info(&[])
        };
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        s.apply_completion(id, false, Some(left.clone()), vec![]);
        assert_eq!(s.undo_stack.len(), 1, "残した生成物は取り消せるよう積む");
        assert!(s.redo_stack.is_empty());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending
            .insert(id, JobHistoryContext::Forward(from_template_record()));
        s.apply_completion(id, false, None, vec![]);
        assert!(s.undo_stack.is_empty(), "何も残していない失敗は積まない");

        // やり直しが残した場合も、記録を Undo 側へ移す（Redo 側へ戻すと残った生成物が漏れる）。
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending
            .insert(id, JobHistoryContext::Redo(from_template_record().into()));
        s.apply_completion(id, false, Some(left), vec![]);
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    // ─── 一括フォルダー作成（#1365）─────────────────────────────────────────

    fn create_dirs_record(fs: Arc<dyn FileSystem>, roots: &[&str]) -> OperationRecord {
        OperationRecord::CreateDirs {
            fs,
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["a".to_string(), "x".to_string()]],
            created_roots: roots.iter().map(PathBuf::from).collect(),
            entry_roots: vec![roots.first().map(PathBuf::from)],
        }
    }

    fn entry_key(segments: &[&str]) -> PathBuf {
        let segments: Vec<String> = segments.iter().map(|s| s.to_string()).collect();
        crate::application::job_manager::create_dirs_entry_key(Path::new("C:\\dir"), &segments)
    }

    fn create_dirs_undo_info(roots: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            // 先頭の根は項目 `a\x` に属し、残りは根自身をキーにする（`(項目のキー, 根)`）。
            items: roots
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let key = if i == 0 {
                        entry_key(&["a", "x"])
                    } else {
                        PathBuf::from(r)
                    };
                    (key, PathBuf::from(r))
                })
                .collect(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    fn pending_create_dirs() -> JobHistoryContext {
        JobHistoryContext::ForwardCreateDirs(PendingCreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["a".to_string(), "x".to_string()]],
        })
    }

    /// Undo が確かめるのは**根だけ**（既存だった中間・葉は消さないので見ない）。Redo は
    /// 作り直す先の親が在ることだけを要する。
    #[test]
    fn create_dirs_record_undo_trashes_created_roots_only() {
        let roots = ["C:\\dir\\a\\x", "C:\\dir\\b"];
        let rec = create_dirs_record(local_with(vec![]), &roots);
        let (_, undo) = target_paths(&rec, HistoryDirection::Undo).expect("対象あり");
        assert_eq!(
            undo,
            roots.iter().map(PathBuf::from).collect::<Vec<_>>(),
            "Undo の対象は created_roots だけ"
        );
        let (_, redo) = target_paths(&rec, HistoryDirection::Redo).expect("対象あり");
        assert_eq!(redo, vec![PathBuf::from("C:\\dir")], "Redo の対象は親");

        assert!(targets_present(
            &create_dirs_record(local_with(roots.to_vec()), &roots),
            HistoryDirection::Undo
        ));
        assert!(!targets_present(
            &create_dirs_record(local_with(vec![roots[0]]), &roots),
            HistoryDirection::Undo
        ));
        assert!(targets_present(
            &create_dirs_record(local_with(vec!["C:\\dir"]), &roots),
            HistoryDirection::Redo
        ));
    }

    /// 可逆条件は `Duplicate` と同じ（ごみ箱送りなのでローカル FS 限定・実績が空なら不可）。
    #[test]
    fn create_dirs_is_undoable_only_on_a_shell_actionable_fs_with_roots() {
        assert!(create_dirs_record(local_with(vec![]), &["C:\\dir\\b"]).is_undoable());
        assert!(
            !create_dirs_record(Arc::new(MockFileSystem::new(vec![])), &["C:\\dir\\b"])
                .is_undoable()
        );
        assert!(!create_dirs_record(local_with(vec![]), &[]).is_undoable());
    }

    /// 前向きの記録は**失敗でも**実績（新規に作った根）があれば積む。成功時のみにすると、
    /// 一部の項目が失敗した一括作成が履歴に載らず、次の Undo が 1 つ前の操作を取り消す。
    /// 実績が空なら積まない（空のレコードは `Z` を 1 段無駄に消費する）。
    #[test]
    fn create_dirs_forward_is_recorded_even_on_partial_failure() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1);
        s.pending.insert(id, pending_create_dirs());
        s.apply_completion(
            id,
            false,
            Some(create_dirs_undo_info(&["C:\\dir\\a\\x"])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "失敗でも根があれば積む");
        assert!(s.redo_stack.is_empty(), "前向きの操作で redo は無効化する");
        match &s.undo_stack[0].record {
            OperationRecord::CreateDirs { created_roots, .. } => {
                assert_eq!(created_roots, &vec![PathBuf::from("C:\\dir\\a\\x")]);
            }
            _ => panic!("CreateDirs であること"),
        }

        // 実績が空（全項目失敗・全部既存）なら積まず、redo も触らない。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(2);
        s.pending.insert(id, pending_create_dirs());
        s.apply_completion(id, false, Some(create_dirs_undo_info(&[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
        let id = JobId::from_raw(3);
        s.pending.insert(id, pending_create_dirs());
        s.apply_completion(id, true, None, vec![]);
        assert!(s.undo_stack.is_empty(), "実績が無ければ成功でも積まない");
    }

    /// 一括作成のやり直しは根を**今回の実績**から作り直す（#1365）。Undo の後に利用者が `a` を
    /// 作っていると、`a\x` のやり直しで新しく作るのは `a\x` だけ。古い根 `a` のまま Undo
    /// 側へ積むと、次の Undo が利用者のフォルダー `a` ごとごみ箱へ送る。
    #[test]
    fn create_dirs_redo_rebuilds_roots_from_the_redo_result() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Redo(create_dirs_record(local_with(vec![]), &["C:\\dir\\a"]).into()),
        );
        s.apply_completion(
            id,
            true,
            Some(create_dirs_undo_info(&["C:\\dir\\a\\x"])),
            vec![],
        );
        match &s.undo_stack.last().expect("Undo 側へ積む").record {
            OperationRecord::CreateDirs { created_roots, .. } => {
                assert_eq!(created_roots, &vec![PathBuf::from("C:\\dir\\a\\x")]);
            }
            _ => panic!("CreateDirs であること"),
        }
    }

    /// やり直しが一部の項目で失敗しても、作れた根があれば Undo 側へ積む（#1365）。Redo 側へ
    /// 戻すと、作ったフォルダーがどの記録にも載らず取り消せなくなる。何も作れなかった失敗は
    /// 従来どおり Redo 側へ戻す。
    #[test]
    fn a_partially_failed_create_dirs_redo_moves_to_the_undo_side() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        let record = create_dirs_record(local_with(vec![]), &["C:\\dir\\a"]);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        s.apply_completion(
            id,
            false,
            Some(create_dirs_undo_info(&["C:\\dir\\a"])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "作れた根があれば Undo 側");
        assert!(s.redo_stack.is_empty());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));
        s.apply_completion(id, false, None, vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1, "何も作れなければ Redo 側へ戻す");
    }

    // ─── 複製（#1427）───────────────────────────────────────────────────────

    /// `(複製元, 生成する名前)` から投入項目を組む。複製先は複製元の親フォルダー（このテスト
    /// 群はすべて同じ親を持つ通常ビューの形なので、ここから導いてよい）。
    fn dup_item(source: &str, new_name: &str) -> crate::application::job_manager::DuplicateItem {
        let source = PathBuf::from(source);
        let dest_dir = crate::domain::virtual_path::VirtualPath::from_physical(
            source.parent().unwrap().to_path_buf(),
        );
        crate::application::job_manager::DuplicateItem {
            display_name: source.file_name().unwrap().to_string_lossy().into_owned(),
            source,
            new_name: new_name.to_string(),
            dest_dir,
        }
    }

    /// #1427: 記録するのは**実際に作れた分だけ**。
    ///
    /// 複数選択の複製は 1 件ずつ独立に成否が決まる。投入した一覧をそのまま積むと、失敗した
    /// 項目の生成物を Undo が消しに行き、`Z` が「対象がありません」で 1 段だけ進む。
    #[test]
    fn duplicate_record_keeps_only_the_items_that_were_created() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![
                dup_item("C:\\dir\\a.txt", "a~1.txt"),
                dup_item("C:\\dir\\b.txt", "b~1.txt"),
            ],
        };
        // 実績は b だけ（a は異常名などで作れなかった）。
        let undo_info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(
                PathBuf::from("C:\\dir\\b.txt"),
                PathBuf::from("C:\\dir/b~1.txt"),
            )],
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };
        let record =
            build_duplicate_record(pending, Some(undo_info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Duplicate { items, .. } => {
                assert_eq!(items.len(), 1, "作れた分だけを記録すること");
                assert_eq!(items[0].item.new_name, "b~1.txt");
                assert_eq!(
                    items[0].created.to_string_lossy(),
                    "C:\\dir/b~1.txt",
                    "生成物はジョブの報告をそのまま持つこと"
                );
            }
            other => panic!("Duplicate であること: {:?}", other.is_undoable()),
        }
    }

    /// #1427: 1 件も作れていなければ記録しない。空のレコードを積むと `Z` が
    /// 「取り消せません」で 1 段消費し、その手前の操作へ届かなくなる。
    #[test]
    fn duplicate_record_is_absent_when_nothing_was_created() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![dup_item("C:\\dir\\a.txt", "a~1.txt")],
        };
        assert!(build_duplicate_record(pending, None).is_none());
    }

    /// #1427: 可逆条件は `Create` と同じ（生成物のごみ箱送りなのでローカル FS 限定）。
    #[test]
    fn duplicate_is_undoable_only_on_a_shell_actionable_fs() {
        let items = vec![DuplicateRecordItem {
            item: dup_item("C:\\dir\\a.txt", "a~1.txt"),
            created: PathBuf::from("C:\\dir\\a~1.txt"),
        }];
        let local = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: items.clone(),
        };
        assert!(local.is_undoable());
        // クラウド（ごみ箱能力なし）は Undo の削除が恒久削除になるため不可。
        let cloud = OperationRecord::Duplicate {
            fs: Arc::new(MockFileSystem::new(vec![])),
            items,
        };
        assert!(!cloud.is_undoable());
        // 実績が空なら消す対象が無い。
        let empty = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: vec![],
        };
        assert!(!empty.is_undoable());
    }

    /// #1427: Undo は生成物、Redo は複製元の存在を要する。**全件**を見ること——片方だけ
    /// 数えると、外部で消された生成物を消しにいく／消えた複製元を作り直そうとして失敗する。
    #[test]
    fn undo_duplicate_checks_created_redo_checks_sources() {
        let items = vec![
            DuplicateRecordItem {
                item: dup_item("C:\\dir\\a.txt", "a~1.txt"),
                created: PathBuf::from("C:\\dir\\a~1.txt"),
            },
            DuplicateRecordItem {
                item: dup_item("C:\\dir\\b.txt", "b~1.txt"),
                created: PathBuf::from("C:\\dir\\b~1.txt"),
            },
        ];
        let rec = |fs| OperationRecord::Duplicate {
            fs,
            items: items.clone(),
        };
        let created = vec!["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"];
        let sources = vec!["C:\\dir\\a.txt", "C:\\dir\\b.txt"];
        assert!(targets_present(
            &rec(local_with(created.clone())),
            HistoryDirection::Undo
        ));
        assert!(targets_present(
            &rec(local_with(sources.clone())),
            HistoryDirection::Redo
        ));
        // 片方だけ在る状態では成立しない。
        assert!(!targets_present(
            &rec(local_with(vec![created[0]])),
            HistoryDirection::Undo
        ));
        assert!(!targets_present(
            &rec(local_with(vec![sources[0]])),
            HistoryDirection::Redo
        ));
    }

    /// #2261: 複製の Redo は**項目ごとの** `dest_dir` を保って再投入すること。バッチの
    /// `dest_dir` を 1 つだけ持ち回っていた頃の形へ戻す変異では、2 件目が 1 件目の宛先へ
    /// 再投入されて赤になる。
    #[test]
    fn redo_of_duplicate_resubmits_each_items_dest_dir() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let fs =
            Arc::new(MockFileSystem::new(vec!["C:\\a\\x.txt", "C:\\b\\y.txt"]).shell_actionable());
        state.ui.undo.redo_stack.push(
            OperationRecord::Duplicate {
                fs: fs.clone(),
                items: vec![
                    DuplicateRecordItem {
                        item: dup_item("C:\\a\\x.txt", "x~1.txt"),
                        created: PathBuf::from("C:\\a\\x~1.txt"),
                    },
                    DuplicateRecordItem {
                        item: dup_item("C:\\b\\y.txt", "y~1.txt"),
                        created: PathBuf::from("C:\\b\\y~1.txt"),
                    },
                ],
            }
            .into(),
        );

        UndoController::perform_redo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls()
                    .iter()
                    .filter(|c| {
                        matches!(
                            c,
                            crate::tests::mocks::file_system_mock::CallLog::DuplicateItem(..)
                        )
                    })
                    .count()
                    >= 2
            },
            "複製の Redo による再作成ジョブ（2 件）",
        );
        let calls: Vec<(PathBuf, PathBuf, String)> = fs
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DuplicateItem(src, dest, name) => {
                    Some((src, dest, name))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            vec![
                (
                    PathBuf::from("C:\\a\\x.txt"),
                    PathBuf::from("C:\\a"),
                    "x~1.txt".to_string()
                ),
                (
                    PathBuf::from("C:\\b\\y.txt"),
                    PathBuf::from("C:\\b"),
                    "y~1.txt".to_string()
                ),
            ],
            "各項目が自分の dest_dir へ再投入されること"
        );
    }

    fn dup_record_item(source: &str, new_name: &str, created: &str) -> DuplicateRecordItem {
        DuplicateRecordItem {
            item: dup_item(source, new_name),
            created: PathBuf::from(created),
        }
    }

    /// `a.txt → a~1.txt` と `b.txt → b~1.txt` の 2 件を複製した記録。
    fn two_dup_items() -> Vec<DuplicateRecordItem> {
        vec![
            dup_record_item("C:\\dir\\a.txt", "a~1.txt", "C:\\dir\\a~1.txt"),
            dup_record_item("C:\\dir\\b.txt", "b~1.txt", "C:\\dir\\b~1.txt"),
        ]
    }

    fn dup_undo_info(pairs: &[(&str, &str)]) -> TransferUndoInfo {
        link_undo_info(pairs.to_vec(), false, false)
    }

    fn dup_created(record: &OperationRecord) -> Vec<(String, PathBuf)> {
        match record {
            OperationRecord::Duplicate { items, .. } => items
                .iter()
                .map(|i| (i.item.new_name.clone(), i.created.clone()))
                .collect(),
            other => panic!("Duplicate であること: {:?}", other.is_undoable()),
        }
    }

    /// 項目の生成物（計画上）へ写すタグの変更。
    fn copied_to(item: &DuplicateRecordItem, created: &str, tag: &str) -> TagKeyChange {
        TagKeyChange::Copied {
            to: duplicate_top_key(item, Path::new(created)).expect("ローカルはキーを組める"),
            tags: vec![crate::domain::tag::TagId::new(tag)],
        }
    }

    /// #2487: 複製のやり直しは記録を**今回の実績**で作り直す。ローカルの複製は一時名からの改名に
    /// 失敗すると一時名のまま完成品を返すので、記録の `created` のまま Undo 側へ積むと、次の
    /// Undo がその名前を後から使った別の項目を消しに行く。実績が無ければ元の記録を保つ。
    ///
    /// 一時名が返るのは改名が失敗した `Err` のときだけ（`duplicate_item`）なので、完了は失敗で
    /// 届く。全件が実績にあれば記録は丸ごと Undo 側へ移る（`split_duplicate` の `Whole`）。
    #[test]
    fn duplicate_redo_rebuilds_created_from_the_redo_result() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: two_dup_items(),
        };
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt.nfdup-1-2"),
            ("C:\\dir\\b.txt", "C:\\dir\\b~1.txt"),
        ]);
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        s.apply_completion(id, false, Some(info), vec![]);
        assert_eq!(s.undo_stack.len(), 1, "全件が実績にあれば 1 レコードのまま");
        assert!(s.redo_stack.is_empty(), "Redo 側に何も残さない");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![
                (
                    "a~1.txt".to_string(),
                    PathBuf::from("C:\\dir\\a~1.txt.nfdup-1-2")
                ),
                ("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt")),
            ],
            "生成物は実績のパスで、Redo の投入名は記録のまま"
        );

        // 実績が無い（通知を載せない経路）なら元の記録を保つ。
        assert_eq!(
            dup_created(&rebuild_redo_record(record.clone(), None)),
            dup_created(&record)
        );
    }

    /// #2487: やり直しが一部で失敗したら、作り直せた分を Undo 側へ、残りを Redo 側へ分ける。
    /// 記録の全体を Redo 側へ戻すと、作り直した項目はどの記録にも載らず取り消せない。何も
    /// 作れなかった失敗は従来どおり全体を Redo 側へ戻す。
    #[test]
    fn a_partially_failed_duplicate_redo_splits_done_and_rest() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: two_dup_items(),
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        // b は利用者が同名を作っていて `AlreadyExists`。a だけ作り直せた。
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[("C:\\dir\\a.txt", "C:\\dir\\a~1.txt")])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1, "作り直せた分は Undo 側");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt"))]
        );
        assert_eq!(s.redo_stack.len(), 1, "作れなかった分は Redo 側に残す");
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt"))]
        );

        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));
        s.apply_completion(id, false, Some(dup_undo_info(&[])), vec![]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            dup_created(&s.redo_stack[0].record).len(),
            2,
            "何も作れなければ記録の全体を Redo 側へ戻す"
        );
    }

    /// 1 つの複製元から作った連番（#2677）。
    fn series_dup_items() -> Vec<DuplicateRecordItem> {
        vec![
            dup_record_item("C:\\dir\\a.txt", "a~1.txt", "C:\\dir\\a~1.txt"),
            dup_record_item("C:\\dir\\a.txt", "a~2.txt", "C:\\dir\\a~2.txt"),
            dup_record_item("C:\\dir\\a.txt", "a~3.txt", "C:\\dir\\a~3.txt"),
        ]
    }

    /// #2677: 同じ複製元から作った連番は、実績と**出現順に**対にする。`source` の `find` で最初の
    /// 1 件を引くと、3 件とも 1 個目の生成物に結び付き、`Z` が同じものを 3 回消しに行く。
    /// 連番は失敗した時点で残りを作らない（`DuplicateJob`）ので、実績は先頭からの連続になる。
    #[test]
    fn duplicate_record_pairs_copies_of_one_source_in_order() {
        let pending = PendingDuplicate {
            fs: local_with(vec![]),
            items: vec![
                dup_item("C:\\dir\\a.txt", "a~1.txt"),
                dup_item("C:\\dir\\a.txt", "a~2.txt"),
                dup_item("C:\\dir\\a.txt", "a~3.txt"),
            ],
        };
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt"),
        ]);
        let record = build_duplicate_record(pending, Some(info)).expect("実績があれば記録する");
        assert_eq!(
            dup_created(&record),
            vec![
                ("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt")),
                ("a~2.txt".to_string(), PathBuf::from("C:\\dir\\a~2.txt")),
            ],
            "作れた 2 個を、それぞれの名前と生成物の組で記録すること"
        );
    }

    /// #2677: 連番のやり直しが途中で失敗したら、作り直せた先頭側を Undo 側へ、残りを Redo 側へ
    /// 分ける。済みの判定を `source` の有無で行うと、1 個でも作れれば 3 個とも「済み」になり、
    /// 作れなかった `a~3` がどの記録からも消える。
    #[test]
    fn a_partially_failed_series_redo_splits_by_occurrence() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: series_dup_items(),
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending
            .insert(id, JobHistoryContext::Redo(record.clone().into()));
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[
                ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
                ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt"),
            ])),
            vec![],
        );
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![
                ("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt")),
                ("a~2.txt".to_string(), PathBuf::from("C:\\dir\\a~2.txt")),
            ]
        );
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("a~3.txt".to_string(), PathBuf::from("C:\\dir\\a~3.txt"))]
        );
    }

    /// #2677: 連番のやり直しで 2 個目だけ一時名に着地したら、付け替えるのは 2 個目のキーだけ。
    /// `source` の `find` だと全項目が 1 個目の実績（記録どおり）を見て、付け替えが起きない。
    #[test]
    fn series_redo_landing_tops_follow_each_copy() {
        let items = series_dup_items();
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~2.txt.nfdup-1-2"),
            ("C:\\dir\\a.txt", "C:\\dir\\a~3.txt"),
        ]);
        let tops = duplicate_landing_tops(&items, &info);
        assert_eq!(tops.len(), 1, "着地が違うのは 2 個目だけ: {tops:?}");
        assert_eq!(
            tops[0].0,
            duplicate_top_key(&items[1], Path::new("C:\\dir\\a~2.txt")).unwrap()
        );
        assert_eq!(
            tops[0].1,
            duplicate_top_key(&items[1], Path::new("C:\\dir\\a~2.txt.nfdup-1-2")).unwrap()
        );
    }

    /// #2487: 部分失敗の分割はタグの写しも項目ごとに振り分ける。全部を作り直せた側へ寄せると、
    /// 作れなかった項目の宛先——**利用者が作った同名項目**——にタグが付く。
    #[test]
    fn partial_duplicate_redo_splits_tag_changes_by_item() {
        let items = two_dup_items();
        let a = copied_to(&items[0], "C:\\dir\\a~1.txt", "red");
        let b = copied_to(&items[1], "C:\\dir\\b~1.txt", "blue");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items,
            },
            tag_changes: vec![a.clone(), b.clone()],
            tag_spans: None,
        };
        let info = dup_undo_info(&[("C:\\dir\\a.txt", "C:\\dir\\a~1.txt")]);
        match split_history_outcome(&entry, false, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(done.tag_changes, vec![a], "作り直せた a の写しだけ");
                assert_eq!(rest.tag_changes, vec![b], "b の写しは Redo 側に残す");
            }
            _ => panic!("Partial であること"),
        }
    }

    /// 生成物をごみ箱へ送る Undo の削除ジョブの実績。`deleted` は消えたと確かに言える項目。
    fn trash_undo_info(deleted: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            deleted_paths: deleted.iter().map(PathBuf::from).collect(),
            changed_any: !deleted.is_empty(),
            ..dup_undo_info(&[])
        }
    }

    /// #2492: 複製の Undo が一部で失敗したら（使用中のロック等）、ごみ箱へ送れた分を Redo 側へ、
    /// 残りを Undo 側へ分ける。全体を Undo 側へ戻すと、次の `Z` の投入前チェックが送り済みの
    /// 項目で成り立たず記録ごと破棄される。何も送れなければ全体を Undo 側へ、全部送れたら
    /// 全体を Redo 側へ。
    #[test]
    fn a_partially_failed_duplicate_undo_splits_trashed_and_rest() {
        let record = OperationRecord::Duplicate {
            fs: local_with(vec![]),
            items: two_dup_items(),
        };
        let undo_once = |deleted: &[&str]| {
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending
                .insert(id, JobHistoryContext::Undo(record.clone().into()));
            s.apply_completion(id, false, Some(trash_undo_info(deleted)), vec![]);
            s
        };

        // b~1 はロックされていて残った。
        let s = undo_once(&["C:\\dir\\a~1.txt"]);
        assert_eq!(s.redo_stack.len(), 1, "送れた分は Redo 側");
        assert_eq!(
            dup_created(&s.redo_stack[0].record),
            vec![("a~1.txt".to_string(), PathBuf::from("C:\\dir\\a~1.txt"))]
        );
        assert_eq!(s.undo_stack.len(), 1, "残った分は Undo 側");
        assert_eq!(
            dup_created(&s.undo_stack[0].record),
            vec![("b~1.txt".to_string(), PathBuf::from("C:\\dir\\b~1.txt"))]
        );

        let s = undo_once(&[]);
        assert!(s.redo_stack.is_empty());
        assert_eq!(
            dup_created(&s.undo_stack[0].record).len(),
            2,
            "何も送れなければ記録の全体を Undo 側へ戻す"
        );

        let s = undo_once(&["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"]);
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            dup_created(&s.redo_stack[0].record).len(),
            2,
            "全部送れていれば（キャンセルが最後の後に立った等）全体を Redo 側へ"
        );
    }

    /// #2492: Undo の分割もタグの写しを項目ごとに振り分ける。`done`（送れた a）の写しだけを
    /// 打ち消し、残った b の写しは b に付いたまま Undo 側の記録に残す。
    #[test]
    fn partial_duplicate_undo_splits_tag_changes_by_item() {
        let items = two_dup_items();
        let a = copied_to(&items[0], "C:\\dir\\a~1.txt", "red");
        let b = copied_to(&items[1], "C:\\dir\\b~1.txt", "blue");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items,
            },
            tag_changes: vec![a.clone(), b.clone()],
            tag_spans: None,
        };
        let info = trash_undo_info(&["C:\\dir\\a~1.txt"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(done.tag_changes, vec![a], "送れた a の写しだけ打ち消す");
                assert_eq!(rest.tag_changes, vec![b], "b の写しは Undo 側に残す");
            }
            _ => panic!("Partial であること"),
        }
    }

    /// #2492: 分けた後の次の `Z` は**残った生成物だけ**を対象にする。修正前は記録の全体が
    /// Undo 側に残り、送り済みの a~1 が無いことで `targets_present` が偽になって記録ごと
    /// 破棄されていた。
    #[test]
    fn after_a_partial_duplicate_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::Duplicate {
                    // a~1 はごみ箱へ送られ、b~1 だけが残っている。
                    fs: local_with(vec!["C:\\dir\\b~1.txt"]),
                    items: two_dup_items(),
                }
                .into(),
            ),
        );
        s.apply_completion(
            id,
            false,
            Some(trash_undo_info(&["C:\\dir\\a~1.txt"])),
            vec![],
        );
        let rest = &s.undo_stack.last().expect("残りは Undo 側").record;
        let (_, targets) = target_paths(rest, HistoryDirection::Undo).expect("対象あり");
        assert_eq!(targets, vec![PathBuf::from("C:\\dir\\b~1.txt")]);
        assert!(
            targets_present(rest, HistoryDirection::Undo),
            "次の Z は残った b~1 を取り消せる"
        );
    }

    /// #2492: 一括作成の Undo の部分失敗は、送れた根と残った根で分け、投入した項目も根の配下で
    /// 振り分ける。
    #[test]
    fn a_partially_failed_create_dirs_undo_splits_roots_and_entries() {
        let entry: HistoryEntry = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![
                vec!["a".to_string(), "x".to_string()],
                vec!["b".to_string()],
            ],
            created_roots: vec![PathBuf::from("C:\\dir\\a"), PathBuf::from("C:\\dir\\b")],
            entry_roots: vec![
                Some(PathBuf::from("C:\\dir\\a")),
                Some(PathBuf::from("C:\\dir\\b")),
            ],
        }
        .into();
        let parts = |o: &HistoryEntry| match &o.record {
            OperationRecord::CreateDirs {
                entries,
                created_roots,
                ..
            } => (entries.clone(), created_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };
        let info = trash_undo_info(&["C:\\dir\\a"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(
                    parts(&done),
                    (
                        vec![vec!["a".to_string(), "x".to_string()]],
                        vec![PathBuf::from("C:\\dir\\a")]
                    ),
                    "送れた根 a と、その配下の項目 a\\x は Redo 側"
                );
                assert_eq!(
                    parts(&rest),
                    (
                        vec![vec!["b".to_string()]],
                        vec![PathBuf::from("C:\\dir\\b")]
                    ),
                    "残った根 b は Undo 側"
                );
            }
            _ => panic!("Partial であること"),
        }
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&trash_undo_info(&[]))),
            HistoryOutcome::Unchanged
        ));
        assert!(matches!(
            split_history_outcome(
                &entry,
                true,
                false,
                Some(&trash_undo_info(&["C:\\dir\\a", "C:\\dir\\b"]))
            ),
            HistoryOutcome::Whole
        ));
    }

    /// #2492: ショートカットの Undo の部分失敗は、送れた `.lnk` と残った `.lnk` で分ける。
    #[test]
    fn a_partially_failed_shortcut_undo_splits_lnks() {
        let items = vec![
            (
                PathBuf::from("C:\\t\\a.txt"),
                PathBuf::from("C:\\dir\\a.txt.lnk"),
            ),
            (
                PathBuf::from("C:\\t\\b.txt"),
                PathBuf::from("C:\\dir\\b.txt.lnk"),
            ),
        ];
        let entry: HistoryEntry = OperationRecord::Shortcut {
            fs: local_with(vec![]),
            items: items.clone(),
        }
        .into();
        let lnks = |o: &HistoryEntry| match &o.record {
            OperationRecord::Shortcut { items, .. } => items.clone(),
            _ => panic!("Shortcut であること"),
        };
        let info = trash_undo_info(&["C:\\dir\\a.txt.lnk"]);
        match split_history_outcome(&entry, true, false, Some(&info)) {
            HistoryOutcome::Partial { done, rest } => {
                assert_eq!(lnks(&done), vec![items[0].clone()], "送れた a は Redo 側");
                assert_eq!(lnks(&rest), vec![items[1].clone()], "残った b は Undo 側");
            }
            _ => panic!("Partial であること"),
        }
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&trash_undo_info(&[]))),
            HistoryOutcome::Unchanged
        ));
        assert!(matches!(
            split_history_outcome(
                &entry,
                true,
                false,
                Some(&trash_undo_info(&[
                    "C:\\dir\\a.txt.lnk",
                    "C:\\dir\\b.txt.lnk"
                ]))
            ),
            HistoryOutcome::Whole
        ));
    }

    /// #2492: 一括作成の Undo の部分失敗を完了処理に通すと、送れた根は Redo 側、残った根は
    /// Undo 側に積まれる。作成ジョブは根を大文字小文字無視で畳むので、`A | a\b | C` の
    /// `a\b` は根 `A` の配下——`Path::starts_with` で引くと `a\b` が残り側へ落ち、`A` の
    /// やり直しがごみ箱へ送った `A\b` を作り直さない。分けた後の次の `Z` は残った `C` だけを見る。
    #[test]
    fn partial_create_dirs_undo_keeps_case_folded_entries_with_their_root() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::CreateDirs {
                    // A はごみ箱へ送られ、C だけが残っている。
                    fs: local_with(vec!["C:\\dir\\C"]),
                    parent: PathBuf::from("C:\\dir"),
                    entries: vec![
                        vec!["A".to_string()],
                        vec!["a".to_string(), "b".to_string()],
                        vec!["C".to_string()],
                    ],
                    created_roots: vec![PathBuf::from("C:\\dir\\A"), PathBuf::from("C:\\dir\\C")],
                    entry_roots: vec![
                        Some(PathBuf::from("C:\\dir\\A")),
                        Some(PathBuf::from("C:\\dir\\A")),
                        Some(PathBuf::from("C:\\dir\\C")),
                    ],
                }
                .into(),
            ),
        );
        s.apply_completion(id, false, Some(trash_undo_info(&["C:\\dir\\A"])), vec![]);
        let parts = |r: &OperationRecord| match r {
            OperationRecord::CreateDirs {
                entries,
                created_roots,
                ..
            } => (entries.clone(), created_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            parts(&s.redo_stack[0].record),
            (
                vec![
                    vec!["A".to_string()],
                    vec!["a".to_string(), "b".to_string()]
                ],
                vec![PathBuf::from("C:\\dir\\A")]
            ),
            "a\\b は A と一緒にやり直す"
        );
        assert_eq!(s.undo_stack.len(), 1);
        let rest = &s.undo_stack[0].record;
        assert_eq!(
            parts(rest),
            (
                vec![vec!["C".to_string()]],
                vec![PathBuf::from("C:\\dir\\C")]
            )
        );
        assert!(
            targets_present(rest, HistoryDirection::Undo),
            "次の Z は残った C を取り消せる"
        );

        // 逆に A が残り C が送れたなら、a\b は A と一緒に Undo 側に残る（配下の判定が大文字
        // 小文字を区別すると a\b が C の側へ流れ、残った A の記録から外れる）。
        let entry: HistoryEntry = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![
                vec!["A".to_string()],
                vec!["a".to_string(), "b".to_string()],
                vec!["C".to_string()],
            ],
            created_roots: vec![PathBuf::from("C:\\dir\\A"), PathBuf::from("C:\\dir\\C")],
            entry_roots: vec![
                Some(PathBuf::from("C:\\dir\\A")),
                Some(PathBuf::from("C:\\dir\\A")),
                Some(PathBuf::from("C:\\dir\\C")),
            ],
        }
        .into();
        let info = trash_undo_info(&["C:\\dir\\C"]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial であること");
        };
        assert_eq!(
            parts(&done.record),
            (
                vec![vec!["C".to_string()]],
                vec![PathBuf::from("C:\\dir\\C")]
            )
        );
        assert_eq!(
            parts(&rest.record),
            (
                vec![
                    vec!["A".to_string()],
                    vec!["a".to_string(), "b".to_string()]
                ],
                vec![PathBuf::from("C:\\dir\\A")]
            ),
            "a\\b は残った A と一緒に Undo 側"
        );
    }

    /// #2492: 根がシェルの作り直し（#2344）で別名（`A (2)`）になっても、項目は入力の綴りでなく
    /// 実際に辿った根で振り分ける。`A\x | B` で B だけ送れたとき、入力から合成した `A\x` は
    /// 残った根 `A (2)` に一致しないので、合成パスで引くと `A\x` が送れた側へ入って残った記録の
    /// 項目が空になる（後で Redo しても何も作れない）。
    #[test]
    fn partial_create_dirs_undo_keeps_entries_with_a_renamed_root() {
        let a2 = PathBuf::from("C:\\dir\\A (2)");
        let b = PathBuf::from("C:\\dir\\B");
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::CreateDirs {
                    fs: local_with(vec!["C:\\dir\\A (2)"]),
                    parent: PathBuf::from("C:\\dir"),
                    entries: vec![
                        vec!["A".to_string(), "x".to_string()],
                        vec!["B".to_string()],
                    ],
                    created_roots: vec![a2.clone(), b.clone()],
                    entry_roots: vec![Some(a2.clone()), Some(b.clone())],
                }
                .into(),
            ),
        );
        s.apply_completion(id, false, Some(trash_undo_info(&["C:\\dir\\B"])), vec![]);
        let parts = |r: &OperationRecord| match r {
            OperationRecord::CreateDirs {
                entries,
                created_roots,
                entry_roots,
                ..
            } => (entries.clone(), created_roots.clone(), entry_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            parts(&s.redo_stack[0].record),
            (
                vec![vec!["B".to_string()]],
                vec![b.clone()],
                vec![Some(b.clone())]
            )
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            parts(&s.undo_stack[0].record),
            (
                vec![vec!["A".to_string(), "x".to_string()]],
                vec![a2.clone()],
                vec![Some(a2.clone())]
            ),
            "A\\x は残った根 A (2) と一緒に Undo 側に残る"
        );
    }

    /// #2492: `entry_roots` が `entries` と同数でない記録は分けない（契約違反の防御）。
    #[test]
    fn create_dirs_undo_with_mismatched_entry_roots_is_not_split() {
        let entry: HistoryEntry = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries: vec![vec!["A".to_string()], vec!["B".to_string()]],
            created_roots: vec![PathBuf::from("C:\\dir\\A"), PathBuf::from("C:\\dir\\B")],
            entry_roots: vec![Some(PathBuf::from("C:\\dir\\A"))],
        }
        .into();
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&trash_undo_info(&["C:\\dir\\A"]))),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2492: 実績 `(項目のキー, 根)` から、`created_roots`（重複除去）と項目ごとの `entry_roots`
    /// （何も作らなかった項目は `None`）を組む。やり直しの作り直しも同じ対応を作る。
    #[test]
    fn create_dirs_record_maps_each_entry_to_its_root() {
        let root_a = PathBuf::from("C:\\dir\\A");
        let root_c2 = PathBuf::from("C:\\dir\\C (2)");
        let entries = vec![
            vec!["A".to_string()],
            vec!["A".to_string(), "b".to_string()],
            vec!["C".to_string()],
            vec!["D".to_string()],
        ];
        let mut info = create_dirs_undo_info(&[]);
        info.items = vec![
            (entry_key(&["A"]), root_a.clone()),
            (entry_key(&["A", "b"]), root_a.clone()),
            (entry_key(&["C"]), root_c2.clone()),
        ];
        let expected_roots = vec![root_a.clone(), root_c2.clone()];
        let expected_entry_roots = vec![
            Some(root_a.clone()),
            Some(root_a.clone()),
            Some(root_c2.clone()),
            None,
        ];
        let facts = |r: &OperationRecord| match r {
            OperationRecord::CreateDirs {
                created_roots,
                entry_roots,
                ..
            } => (created_roots.clone(), entry_roots.clone()),
            _ => panic!("CreateDirs であること"),
        };

        let built = build_create_dirs_record(
            PendingCreateDirs {
                fs: local_with(vec![]),
                parent: PathBuf::from("C:\\dir"),
                entries: entries.clone(),
            },
            Some(info.clone()),
        )
        .expect("根があれば記録する");
        assert_eq!(
            facts(&built),
            (expected_roots.clone(), expected_entry_roots.clone())
        );

        // やり直し: 古い対応（別の根）を実績から作り直す。
        let stale = OperationRecord::CreateDirs {
            fs: local_with(vec![]),
            parent: PathBuf::from("C:\\dir"),
            entries,
            created_roots: vec![PathBuf::from("C:\\dir\\old")],
            entry_roots: vec![None, None, None, None],
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Redo(stale.into()));
        s.apply_completion(id, true, Some(info), vec![]);
        assert_eq!(
            facts(&s.undo_stack.last().expect("Undo 側へ積む").record),
            (expected_roots, expected_entry_roots)
        );
    }

    /// #2492: ショートカットの Undo の部分失敗を完了処理に通すと、送れた `.lnk` は Redo 側、
    /// 残った `.lnk` は Undo 側に積まれ、次の `Z` は残りだけを見る。
    #[test]
    fn partial_shortcut_undo_stacks_trashed_and_rest() {
        let items = vec![
            (
                PathBuf::from("C:\\t\\a.txt"),
                PathBuf::from("C:\\dir\\a.txt.lnk"),
            ),
            (
                PathBuf::from("C:\\t\\b.txt"),
                PathBuf::from("C:\\dir\\b.txt.lnk"),
            ),
        ];
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Undo(
                OperationRecord::Shortcut {
                    fs: local_with(vec!["C:\\dir\\b.txt.lnk"]),
                    items: items.clone(),
                }
                .into(),
            ),
        );
        s.apply_completion(
            id,
            false,
            Some(trash_undo_info(&["C:\\dir\\a.txt.lnk"])),
            vec![],
        );
        let lnks = |r: &OperationRecord| match r {
            OperationRecord::Shortcut { items, .. } => items.clone(),
            _ => panic!("Shortcut であること"),
        };
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(lnks(&s.redo_stack[0].record), vec![items[0].clone()]);
        assert_eq!(s.undo_stack.len(), 1);
        let rest = &s.undo_stack[0].record;
        assert_eq!(lnks(rest), vec![items[1].clone()]);
        assert!(targets_present(rest, HistoryDirection::Undo));
    }

    /// #2487: 分割と着地の付け替えが重なる部分失敗——a は一時名に着地し、b は `AlreadyExists` で
    /// 失敗する。振り分けは**計画上の**キーで行い、付け替えはその後。順序を逆にすると a の写しが
    /// Redo 側へ落ち、Redo 側の b は計画上のキー（利用者の同名項目ではなく、次に作り直す宛先）を保つ。
    #[test]
    fn partial_duplicate_redo_with_a_moved_landing_keeps_each_items_tags() {
        let items = two_dup_items();
        let a_planned = copied_to(&items[0], "C:\\dir\\a~1.txt", "red");
        let a_actual = copied_to(&items[0], "C:\\dir\\a~1.txt.nfdup-1-2", "red");
        let b_planned = copied_to(&items[1], "C:\\dir\\b~1.txt", "blue");
        let mut s = UndoState::default();
        let id = JobId::from_raw(1);
        s.pending.insert(
            id,
            JobHistoryContext::Redo(HistoryEntry {
                meta: EntryMeta::default(),
                record: OperationRecord::Duplicate {
                    fs: local_with(vec![]),
                    items,
                },
                tag_changes: vec![a_planned, b_planned.clone()],
                tag_spans: None,
            }),
        );
        s.apply_completion(
            id,
            false,
            Some(dup_undo_info(&[(
                "C:\\dir\\a.txt",
                "C:\\dir\\a~1.txt.nfdup-1-2",
            )])),
            vec![],
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            s.undo_stack[0].tag_changes,
            vec![a_actual],
            "Undo 側は a の写しを実際の着地のキーで持つ"
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            s.redo_stack[0].tag_changes,
            vec![b_planned],
            "Redo 側は b の写しだけを計画上のキーで持つ"
        );
    }

    /// #2487: やり直しの着地が記録と違った項目は、写すタグも実際の着地へ当てる（当てる変更と
    /// 積み直す変更の両方が `history_tag_changes` を通る）。着地が同じ項目はそのまま。
    #[test]
    fn duplicate_redo_retargets_copied_tags_to_the_actual_landing() {
        let items = two_dup_items();
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Duplicate {
                fs: local_with(vec![]),
                items: items.clone(),
            },
            tag_changes: vec![
                copied_to(&items[0], "C:\\dir\\a~1.txt", "red"),
                copied_to(&items[1], "C:\\dir\\b~1.txt", "blue"),
            ],
            tag_spans: None,
        };
        let info = dup_undo_info(&[
            ("C:\\dir\\a.txt", "C:\\dir\\a~1.txt.nfdup-1-2"),
            ("C:\\dir\\b.txt", "C:\\dir\\b~1.txt"),
        ]);
        assert_eq!(
            history_tag_changes(&entry, false, Some(&info)),
            vec![
                copied_to(&items[0], "C:\\dir\\a~1.txt.nfdup-1-2", "red"),
                copied_to(&items[1], "C:\\dir\\b~1.txt", "blue"),
            ]
        );
        // Undo（生成物をごみ箱へ送る）は記録をそのまま打ち消す。
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    // ─── リンク（#1342）───────────────────────────────────────────────────────

    fn pending_link(mode: crate::domain::link::LinkMode) -> PendingLink {
        PendingLink {
            fs: local_with(vec![]),
            dest_dir: PathBuf::from("C:\\dst"),
            mode,
        }
    }

    fn link_item(target: &str, link: &str) -> LinkRecordItem {
        LinkRecordItem {
            target: PathBuf::from(target),
            link: PathBuf::from(link),
            identity: None,
        }
    }

    fn link_undo_info(items: Vec<(&str, &str)>, clean: bool, overwrote: bool) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: items
                .into_iter()
                .map(|(src, dst)| (PathBuf::from(src), PathBuf::from(dst)))
                .collect(),
            clean,
            overwrote,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// #1342: 記録するのは**実際に作れた分だけ**。`undo_info` が無い、または実績が空なら記録
    /// しない。
    #[test]
    fn build_link_record_keeps_only_created_items() {
        let pl = pending_link(crate::domain::link::LinkMode::Symbolic { relative: false });
        let undo_info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, false);
        let record = build_link_record(pl, Some(undo_info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Link {
                dest_dir, items, ..
            } => {
                assert_eq!(dest_dir, PathBuf::from("C:\\dst"));
                assert_eq!(items, vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")]);
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }

        let empty_items = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        assert!(
            build_link_record(empty_items, Some(link_undo_info(vec![], true, false))).is_none(),
            "実績が空なら記録しない"
        );

        let no_info = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        assert!(
            build_link_record(no_info, None).is_none(),
            "undo_info が無ければ記録しない"
        );
    }

    /// #1342: 途中失敗・キャンセルで作れた分だけの実績（`clean == false` かつ `overwrote ==
    /// false`）は、作れたリンクを消せば戻るので `Link` のまま扱う。
    #[test]
    fn a_partially_failed_link_result_keeps_the_created_links() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let undo_info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], false, false);
        let record = build_link_record(pl, Some(undo_info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Link { items, .. } => assert_eq!(items.len(), 1),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #1342: リンクの Undo は生成したリンク群だけをごみ箱送りする。リンク先を巻き込まない。
    #[test]
    fn undo_of_links_trashes_the_created_links_only() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]).shell_actionable());
        state.ui.undo.undo_stack.push(
            OperationRecord::Link {
                fs: fs.clone(),
                dest_dir: PathBuf::from("C:\\dst"),
                mode: crate::domain::link::LinkMode::Symbolic { relative: false },
                items: vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")],
                overwritten: Vec::new(),
            }
            .into(),
        );

        UndoController::perform_undo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls().iter().any(|c| {
                    matches!(
                        c,
                        crate::tests::mocks::file_system_mock::CallLog::DeleteItems(_)
                    )
                })
            },
            "リンクの Undo による削除ジョブ",
        );
        let deleted = fs
            .get_calls()
            .into_iter()
            .find_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DeleteItems(paths) => Some(paths),
                _ => None,
            })
            .expect("削除ジョブが投入されるべき");
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\dst\\a.txt")],
            "生成したリンクだけをごみ箱へ送ること（リンク先は含まない）"
        );
    }

    /// 作成日時が `secs` 秒の項目から取った控え（#2369）。
    fn link_identity(secs: u64) -> crate::domain::link::LinkIdentity {
        use crate::tests::mocks::GetItemStep::Created;
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let probe = MockFileSystem::new(vec![]);
        probe.script_get_item(PathBuf::from("C:\\probe"), vec![Created(at)]);
        crate::domain::link::LinkIdentity::of(&probe.get_item(Path::new("C:\\probe")).unwrap())
            .expect("日時のある項目から控えが取れる")
    }

    fn link_record(items: Vec<LinkRecordItem>) -> OperationRecord {
        OperationRecord::Link {
            fs: local_with(vec![]),
            dest_dir: PathBuf::from("C:\\dst"),
            mode: crate::domain::link::LinkMode::HardOrJunction,
            items,
            overwritten: Vec::new(),
        }
    }

    fn link_paths(record: &OperationRecord) -> Vec<PathBuf> {
        match record {
            OperationRecord::Link { items, .. } => items.iter().map(|i| i.link.clone()).collect(),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #2369: 記録の各項目は作成直後の控えを持つ。控えが取れなかったリンクは `None`
    /// （Undo は照合せずに消す）。取り違えると Undo の照合が別のリンクの控えで外れる。
    #[test]
    fn build_link_record_attaches_identities() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            true,
            false,
        );
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\a.txt"), link_identity(2));
        match build_link_record(pl, Some(info)).expect("実績があれば記録する") {
            OperationRecord::Link { items, .. } => assert_eq!(
                items,
                vec![
                    LinkRecordItem {
                        identity: Some(link_identity(2)),
                        ..link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")
                    },
                    link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
                ]
            ),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// リンクの記録で `overwritten` が持つ名前（Link 以外は panic）。
    fn link_overwritten_names(record: &OperationRecord) -> Vec<String> {
        match record {
            OperationRecord::Link { overwritten, .. } => overwritten.clone(),
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// `record`（Link）の `overwritten` を差し替える。
    fn with_overwritten(record: OperationRecord, names: &[&str]) -> OperationRecord {
        match record {
            OperationRecord::Link {
                fs,
                dest_dir,
                mode,
                items,
                ..
            } => OperationRecord::Link {
                fs,
                dest_dir,
                mode,
                items,
                overwritten: names.iter().map(|n| n.to_string()).collect(),
            },
            other => other,
        }
    }

    /// #2380: 置き換えて作ったリンクは `items`（Undo で消す）から外し、名前だけを `overwritten`
    /// に持つ。外さないと、戻せない上書きを Undo が消してしまう。
    #[test]
    fn build_link_record_excludes_overwritten_links_and_keeps_their_names() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            true,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        let record = build_link_record(pl, Some(info)).expect("実績があれば記録する");
        assert_eq!(link_paths(&record), vec![PathBuf::from("C:\\dst\\b.txt")]);
        assert_eq!(link_overwritten_names(&record), vec!["a.txt".to_string()]);
    }

    /// #2380: 既存の a.txt を 1 つ目が置き換え、同名の 2 つ目がそのリンクを置き換えると、実績に
    /// 同じパスが 2 回載る（`overwritten` には 1 つ目の分だけ）。残るリンクは 1 つなので、両方を
    /// 外し、知らせる件数も 1。
    #[test]
    fn build_link_record_counts_a_twice_replaced_name_once() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src1\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src2\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            true,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        let record = build_link_record(pl, Some(info)).expect("実績があれば記録する");
        assert_eq!(link_paths(&record), vec![PathBuf::from("C:\\dst\\b.txt")]);
        assert_eq!(link_overwritten_names(&record), vec!["a.txt".to_string()]);
    }

    /// #2380: 新規に作った a.txt を同名の 2 つ目が置き換えると（自分のリンクの置き換えは上書きに
    /// 数えない）、実績に同じパスが 2 回載る。今あるのは後のリンクなので、後の出所と控えで
    /// 1 項目に畳む。畳まないと Undo が同じパスを 2 度照合し、Redo が同名を 2 度作る。
    #[test]
    fn build_link_record_folds_a_link_path_recorded_twice() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src1\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src2\\a.txt", "C:\\dst\\a.txt"),
            ],
            true,
            true,
        );
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\a.txt"), link_identity(7));
        let record = build_link_record(pl, Some(info)).expect("実績があれば記録する");
        match record {
            OperationRecord::Link {
                items, overwritten, ..
            } => {
                assert_eq!(
                    items,
                    vec![LinkRecordItem {
                        identity: Some(link_identity(7)),
                        ..link_item("C:\\src2\\a.txt", "C:\\dst\\a.txt")
                    }]
                );
                assert!(overwritten.is_empty());
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #2380: 置き換えたリンクしか無ければ Undo で消せるものが無いので `Opaque`。
    #[test]
    fn build_link_record_with_only_overwritten_links_is_opaque() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, true);
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        assert!(matches!(
            build_link_record(pl, Some(info)),
            Some(OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::CREATE_LINKS
            })
        ));
    }

    /// #2380: 置き換えの隣で巻き戻しで残ったリンク（survivor）は、`Link` に載せて Undo で消せる。
    #[test]
    fn build_link_record_keeps_a_survivor_next_to_a_replacement() {
        let pl = pending_link(crate::domain::link::LinkMode::HardOrJunction);
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ],
            false,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\a.txt")];
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\b.txt"), link_identity(3));
        match build_link_record(pl, Some(info)).expect("実績があれば記録する") {
            OperationRecord::Link {
                items, overwritten, ..
            } => {
                assert_eq!(
                    items,
                    vec![LinkRecordItem {
                        identity: Some(link_identity(3)),
                        ..link_item("C:\\src\\b.txt", "C:\\dst\\b.txt")
                    }]
                );
                assert_eq!(overwritten, vec!["a.txt".to_string()]);
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #2380: Redo の完了で記録を作り直しても、元の記録の「上書きして作った」名前は消えない。
    /// Redo で新たに上書きした分は重複なく足す。
    #[test]
    fn rebuild_redo_record_keeps_the_overwritten_names() {
        let record = with_overwritten(
            link_record(vec![link_item("C:\\src\\b.txt", "C:\\dst\\b.txt")]),
            &["a.txt"],
        );
        let info = link_undo_info(vec![("C:\\src\\b.txt", "C:\\dst\\b.txt")], true, false);
        let rebuilt = rebuild_redo_record(record.clone(), Some(info));
        assert_eq!(link_overwritten_names(&rebuilt), vec!["a.txt".to_string()]);

        // Undo のあとに他のプロセスが b.txt を作り、Redo の衝突確認で上書きした: b.txt は
        // `items` から外れて元の a.txt のあとに足され、c.txt は残りの項目。
        let record = with_overwritten(
            link_record(vec![
                link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
                link_item("C:\\src\\c.txt", "C:\\dst\\c.txt"),
            ]),
            &["a.txt"],
        );
        let mut info = link_undo_info(
            vec![
                ("C:\\src\\b.txt", "C:\\dst\\b.txt"),
                ("C:\\src\\c.txt", "C:\\dst\\c.txt"),
            ],
            true,
            true,
        );
        info.links.overwritten = vec![PathBuf::from("C:\\dst\\b.txt")];
        let rebuilt = rebuild_redo_record(record, Some(info));
        assert_eq!(
            link_overwritten_names(&rebuilt),
            vec!["a.txt".to_string(), "b.txt".to_string()],
            "元→新の順で、重複なし"
        );
        assert_eq!(link_paths(&rebuilt), vec![PathBuf::from("C:\\dst\\c.txt")]);
    }

    /// #2380: リンク Undo が部分失敗で記録を分けても、`overwritten` は done・rest の両方が持つ
    /// （どちらの側の Undo でも件数を知らせられる）。
    #[test]
    fn split_link_undo_carries_overwritten_to_both_parts() {
        let entry: HistoryEntry = with_overwritten(
            link_record(vec![
                link_item("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
            ]),
            &["z.txt"],
        )
        .into();
        let mut info = link_undo_info(vec![], true, false);
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("片付いた分と残した分に分かれること");
        };
        assert_eq!(
            link_overwritten_names(&done.record),
            vec!["z.txt".to_string()]
        );
        assert_eq!(
            link_overwritten_names(&rest.record),
            vec!["z.txt".to_string()]
        );
    }

    /// #2380: トーストで知らせる件数は `Link` の `overwritten` だけ。他の記録は 0。
    #[test]
    fn link_undo_overwritten_count_counts_only_link_records() {
        let with_two = with_overwritten(
            link_record(vec![link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")]),
            &["x", "y"],
        );
        assert_eq!(link_undo_overwritten_count(&with_two), 2);
        assert_eq!(
            link_undo_overwritten_count(&link_record(vec![link_item("a", "b")])),
            0
        );
        assert_eq!(
            link_undo_overwritten_count(&OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::CREATE_LINKS
            }),
            0
        );
    }

    /// #2369: リンクの Undo が照会できずに残した項目は undo 側へ、片付いた項目は redo 側へ
    /// 分ける。全体を undo 側へ戻すと送り済みまで照合し直し、全体を redo 側へ移すと残した
    /// リンクを二度と消せない。
    #[test]
    fn link_undo_partial_keeps_held_on_undo_stack() {
        let entry: HistoryEntry = link_record(vec![
            link_item("C:\\src\\a.txt", "C:\\dst\\a.txt"),
            link_item("C:\\src\\b.txt", "C:\\dst\\b.txt"),
        ])
        .into();
        let mut info = link_undo_info(vec![], true, false);
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];

        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("片付いた分と残した分に分かれること");
        };
        assert_eq!(
            link_paths(&done.record),
            vec![PathBuf::from("C:\\dst\\a.txt")]
        );
        assert_eq!(
            link_paths(&rest.record),
            vec![PathBuf::from("C:\\dst\\b.txt")]
        );

        // 全件片付いていれば成功と同じ扱い、何も片付いていなければ記録はそのまま。
        info.links.settled = vec![
            PathBuf::from("C:\\dst\\a.txt"),
            PathBuf::from("C:\\dst\\b.txt"),
        ];
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&info)),
            HistoryOutcome::Whole
        ));
        info.links.settled.clear();
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
        // Redo の失敗は分けない（Redo は `settled` を書かない）。
        info.links.settled = vec![PathBuf::from("C:\\dst\\a.txt")];
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2369: リンクの Undo は投入前に存在を確かめない。1 件の不在で記録ごと捨てると、
    /// 同じ記録の残りのリンクまで取り消せなくなる（照合と不在の扱いはジョブが項目ごとに行う）。
    #[test]
    fn link_undo_skips_presence_precheck() {
        let fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]).shell_actionable());
        let record = OperationRecord::Link {
            fs,
            dest_dir: PathBuf::from("C:\\dst"),
            mode: crate::domain::link::LinkMode::HardOrJunction,
            items: vec![
                link_item("C:\\src\\a.txt", "C:\\dst\\a.txt"),
                link_item("C:\\src\\b.txt", "C:\\dst\\missing.txt"),
            ],
            overwritten: Vec::new(),
        };
        assert!(targets_present(&record, HistoryDirection::Undo));
    }

    /// #2369: Redo の完了は作り直したリンクの控えで記録を作り直す。古い控えのままだと次の
    /// Undo の照合が「入れ替わった」と判定し、リンクを消せない。
    #[test]
    fn link_redo_refreshes_identity() {
        let record = link_record(vec![LinkRecordItem {
            identity: Some(link_identity(2)),
            ..link_item("C:\\src\\a.txt", "C:\\dst\\a.txt")
        }]);
        let mut info = link_undo_info(vec![("C:\\src\\a.txt", "C:\\dst\\a.txt")], true, false);
        info.links
            .identities
            .insert(PathBuf::from("C:\\dst\\a.txt"), link_identity(5));
        match rebuild_redo_record(record.clone(), Some(info)) {
            OperationRecord::Link { items, .. } => {
                assert_eq!(items[0].identity, Some(link_identity(5)));
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
        // 実績が無ければ元の記録を保つ（Undo 対象を取りこぼさない）。
        match rebuild_redo_record(record, None) {
            OperationRecord::Link { items, .. } => {
                assert_eq!(items[0].identity, Some(link_identity(2)));
            }
            other => panic!("Link であること: {:?}", other.is_undoable()),
        }
    }

    /// #1342: リンクの Redo は記録した名前で同じ `dest_dir` へ作り直す。
    #[test]
    fn redo_of_links_recreates_with_the_recorded_names() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\src\\a.txt"]).shell_actionable());
        state.ui.undo.redo_stack.push(
            OperationRecord::Link {
                fs: fs.clone(),
                dest_dir: PathBuf::from("C:\\dst"),
                mode: crate::domain::link::LinkMode::HardOrJunction,
                items: vec![link_item("C:\\src\\a.txt", "C:\\dst\\renamed.txt")],
                overwritten: Vec::new(),
            }
            .into(),
        );

        UndoController::perform_redo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls().iter().any(|c| {
                    matches!(
                        c,
                        crate::tests::mocks::file_system_mock::CallLog::CreateLink(..)
                    )
                })
            },
            "リンクの Redo による作成ジョブ",
        );
        let created = fs.get_calls().into_iter().find_map(|c| match c {
            crate::tests::mocks::file_system_mock::CallLog::CreateLink(dir, name, target, kind) => {
                Some((dir, name, target, kind))
            }
            _ => None,
        });
        assert_eq!(
            created,
            Some((
                PathBuf::from("C:\\dst"),
                "renamed.txt".to_string(),
                PathBuf::from("C:\\src\\a.txt"),
                crate::domain::link::LinkKind::Hard,
            )),
            "記録した名前でリンクを作り直すこと"
        );
    }

    #[test]
    fn undo_delete_checks_trash_paths() {
        // Undo（ごみ箱から復元）は捕捉した trash_paths の存在が必要。
        let trash = "C:\\$Recycle.Bin\\x\\$R1.txt";
        let present = delete_record(local_with(vec![trash]), vec![PathBuf::from(trash)]);
        assert!(targets_present(&present, HistoryDirection::Undo));
        // ごみ箱内のシェル項目が外部削除（ごみ箱を空にした等）されていれば不在。
        let absent = delete_record(local_with(vec![]), vec![PathBuf::from(trash)]);
        assert!(!targets_present(&absent, HistoryDirection::Undo));
    }

    #[test]
    fn undo_copy_checks_dest_redo_checks_src() {
        let src = "C:\\src\\a.txt";
        let dst = "C:\\dst\\a.txt";
        let items = vec![(PathBuf::from(src), PathBuf::from(dst))];
        // Undo は生成 dest をごみ箱送りするため dest の存在が必要。
        let undo_present = OperationRecord::Copy {
            src_fs: local_with(vec![dst]),
            dest_fs: local_with(vec![dst]),
            dest_dir: PathBuf::from("C:\\dst"),
            items: items.clone(),
            placements: ItemPlacements::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        assert!(targets_present(&undo_present, HistoryDirection::Undo));
        let undo_missing = OperationRecord::Copy {
            src_fs: local_with(vec![]),
            dest_fs: local_with(vec![]),
            dest_dir: PathBuf::from("C:\\dst"),
            items: items.clone(),
            placements: ItemPlacements::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        assert!(!targets_present(&undo_missing, HistoryDirection::Undo));
        // Redo は src を再コピーするため src の存在が必要。
        let redo_present = OperationRecord::Copy {
            src_fs: local_with(vec![src]),
            dest_fs: local_with(vec![src]),
            dest_dir: PathBuf::from("C:\\dst"),
            items,
            placements: ItemPlacements::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        assert!(targets_present(&redo_present, HistoryDirection::Redo));
    }

    #[test]
    fn cloud_target_skips_existence_check() {
        // ごみ箱能力なし（クラウド相当）の dest_fs は exists を見ず present 扱い（UI ブロック回避）。
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: cloud,
            dest_dir: PathBuf::from("gdrive://folder"),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("gdrive://file_a"),
            )],
            src_parent: PathBuf::from("C:\\src"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        };
        assert!(targets_present(&rec, HistoryDirection::Undo));
    }

    // ─── #2496 移動の Undo / Redo の部分失敗 ──────────────────────────────────

    fn src_of(i: usize) -> PathBuf {
        PathBuf::from(format!("C:\\src\\a{}.txt", i + 1))
    }

    fn dest_of(i: usize) -> PathBuf {
        PathBuf::from(format!("C:\\dst\\a{}.txt", i + 1))
    }

    /// 3 件の移動記録（`C:\src\a{n}.txt -> C:\dst\a{n}.txt`）。項目ごとの付随情報を持たせる:
    /// 前向きの配置（出所キー: 0・1 番に階層、2 番に名前）、戻し先の配置（宛先キー: 0 番に階層、
    /// 1・2 番に名前）、アクセス権の控え（0・1 番と、どの項目にも属さない 1 件）。
    fn move3(tag_changes: Vec<TagKeyChange>, tag_spans: Option<Vec<usize>>) -> HistoryEntry {
        let snapshot = |p: &str| crate::domain::acl::AclSnapshot {
            path: PathBuf::from(p),
            acl: Vec::new(),
            protected: false,
        };
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: (0..3).map(|i| (src_of(i), dest_of(i))).collect(),
                src_parent: PathBuf::from("C:\\src"),
                placements: ItemPlacements {
                    rel_dirs: HashMap::from([
                        (src_of(0), vec!["s1".to_string()]),
                        (src_of(1), vec!["s2".to_string()]),
                    ]),
                    dest_names: HashMap::from([(src_of(2), "n3.txt".to_string())]),
                },
                undo_placements: ItemPlacements {
                    rel_dirs: HashMap::from([(dest_of(0), vec!["u1".to_string()])]),
                    dest_names: HashMap::from([
                        (dest_of(1), "orig2.txt".to_string()),
                        (dest_of(2), "orig3.txt".to_string()),
                    ]),
                },
                acl_snapshots: vec![
                    snapshot("C:\\src\\a1.txt"),
                    snapshot("C:\\src\\a2.txt"),
                    snapshot("C:\\src\\other.txt"),
                ],
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes,
            tag_spans,
        }
    }

    /// 戻し（`undo`）／やり直しの実績。`done` は運べた項目の 0 始まり番号、`landed` は着地の
    /// 上書き（番号 -> 着地パス）。戻しは `dest -> src`、やり直しは `src -> dest`。
    fn move_progress(undo: bool, done: &[usize], landed: &[(usize, &str)]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = done
            .iter()
            .map(|&i| {
                let (from, to) = if undo {
                    (dest_of(i), src_of(i))
                } else {
                    (src_of(i), dest_of(i))
                };
                let to = landed
                    .iter()
                    .find(|(j, _)| *j == i)
                    .map_or(to, |(_, p)| PathBuf::from(*p));
                (from, to)
            })
            .collect();
        info
    }

    fn move_items(entry: &HistoryEntry) -> Vec<(PathBuf, PathBuf)> {
        match &entry.record {
            OperationRecord::Move { items, .. } => items.clone(),
            _ => panic!("Move が返るべき"),
        }
    }

    /// #2496: 移動の Undo（戻し転送）が部分失敗したら、戻せた項目（0・2 番）だけが Redo へ、
    /// 戻せなかった項目（1 番）は Undo に残る。全体を Undo へ戻すと、次の `Z` の投入前チェックが
    /// 戻し済みの宛先で成り立たず記録ごと破棄され、残りは二度と戻せず戻せた分もやり直せない。
    #[test]
    fn move_undo_partial_failure_splits_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            false,
            Some(move_progress(true, &[0, 2], &[])),
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2496: 分けた後の次の `Z` は残りの宛先だけを確かめる（戻し済みの宛先で破棄されない）。
    #[test]
    fn after_a_partial_move_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            false,
            Some(move_progress(true, &[0, 2], &[])),
        );
        let (_, paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Move は対象を持つ");
        assert_eq!(paths, vec![dest_of(1)]);
    }

    /// #2496: Redo（やり直し）も対称。運べた項目だけが Undo へ、残りは Redo に残る。
    #[test]
    fn move_redo_partial_failure_splits_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            false,
            Some(move_progress(false, &[1], &[])),
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        let (_, paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("Move は対象を持つ");
        assert_eq!(paths, vec![src_of(0), src_of(2)]);
    }

    /// #2496: 項目ごとの付随情報（前向きの配置・戻し先の配置・アクセス権の控え・タグ）は項目と
    /// 一緒に動く。どの項目にも属さない控えは残る側（これから戻す側）へ。
    #[test]
    fn partial_move_undo_carries_placements_acl_and_tags_with_items() {
        let entry = move3(
            vec![tag_moved(1), tag_moved(2), tag_moved(3), tag_moved(4)],
            Some(vec![1, 1, 2]),
        );
        let info = move_progress(true, &[0, 2], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        let parts = |e: &HistoryEntry| match &e.record {
            OperationRecord::Move {
                placements,
                undo_placements,
                acl_snapshots,
                ..
            } => {
                let mut fwd: Vec<PathBuf> = placements
                    .rel_dirs
                    .keys()
                    .chain(placements.dest_names.keys())
                    .cloned()
                    .collect();
                fwd.sort();
                let mut back: Vec<PathBuf> = undo_placements
                    .rel_dirs
                    .keys()
                    .chain(undo_placements.dest_names.keys())
                    .cloned()
                    .collect();
                back.sort();
                let acl: Vec<PathBuf> = acl_snapshots.iter().map(|s| s.path.clone()).collect();
                (fwd, back, acl)
            }
            _ => panic!("Move が返るべき"),
        };
        assert_eq!(
            parts(&done),
            (
                vec![src_of(0), src_of(2)],
                vec![dest_of(0), dest_of(2)],
                vec![src_of(0)],
            )
        );
        assert_eq!(
            parts(&rest),
            (
                vec![src_of(1)],
                vec![dest_of(1)],
                vec![src_of(1), PathBuf::from("C:\\src\\other.txt")],
            )
        );
        assert_eq!(
            done.tag_changes,
            vec![tag_moved(1), tag_moved(3), tag_moved(4)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert_eq!(rest.tag_changes, vec![tag_moved(2)]);
        assert_eq!(rest.tag_spans, Some(vec![1]));
    }

    /// #2496: 区切りが無ければ、どの変更が戻った項目のものか決められないので全部を残す側へ。
    #[test]
    fn partial_move_without_spans_keeps_all_tags_on_rest() {
        let entry = move3(vec![tag_moved(1), tag_moved(2)], None);
        let info = move_progress(true, &[0], &[]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(rest.tag_changes, vec![tag_moved(1), tag_moved(2)]);
    }

    /// #2496: 出所が残った（FS 跨ぎの戻しで出所の削除に失敗した）ときは分けない。運べた項目が
    /// 両側に在り、どちらへ寄せても次の操作が残った実体と衝突する。全件・0 件も分けない。
    #[test]
    fn move_undo_with_source_retained_is_not_split() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(true, &[0], &[]);
        info.move_source_retained = true;
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
        let none = move_progress(true, &[], &[]);
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&none)),
            HistoryOutcome::Unchanged
        ));
        let all = move_progress(true, &[0, 1, 2], &[]);
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&all)),
            HistoryOutcome::Whole
        ));
    }

    /// #2502: 戻し転送でシェルの確認に［スキップ］と答えた項目は、転送が**成功**で返っても
    /// 実績に載らない。成功だけで全体を Redo へ移すと、スキップして宛先に残った 1 番で次の `Y`
    /// の投入前チェックが成り立たず記録ごと破棄される。戻せた分だけ Redo へ、残りは Undo に残す。
    #[test]
    fn move_undo_success_with_a_skipped_item_splits_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            true,
            Some(move_progress(true, &[0, 2], &[])),
        );
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
        let (_, paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Move は対象を持つ");
        assert_eq!(paths, vec![dest_of(1)]);
    }

    /// #2502: やり直しも対称。成功でもスキップした項目は Redo に残り、運べた分だけが Undo へ。
    #[test]
    fn move_redo_success_with_a_skipped_item_splits_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            true,
            Some(move_progress(false, &[1], &[])),
        );
        assert_eq!(move_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
    }

    /// #2502: 全件をスキップした戻し転送は、成功で返っても何も動いていない。記録は Undo に残す
    /// （Redo へ移すと、宛先に残った実体で次の `Y` が成り立たず破棄される）。
    #[test]
    fn move_undo_success_with_every_item_skipped_stays_on_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move3(Vec::new(), None)),
            true,
            Some(move_progress(true, &[], &[])),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(move_items(&s.undo_stack[0]).len(), 3);
    }

    /// #2502 / #2527: 成功したのに実績が記録のどの項目とも（自身でも配下でも）突き合わないときは、
    /// 従来どおり全体を移す。`Unchanged` にすると運び終えた記録が Redo に居残る。
    #[test]
    fn move_redo_success_unrelated_to_the_record_items_moves_whole() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(false, &[], &[]);
        info.items = vec![(
            PathBuf::from("C:\\elsewhere\\x.txt"),
            PathBuf::from("C:\\dest\\x.txt"),
        )];
        assert!(matches!(
            split_history_outcome(&entry, false, true, Some(&info)),
            HistoryOutcome::Whole
        ));
        // 失敗なら突き合った項目が無い＝何も運べていないので、元のスタックに残す。
        assert!(matches!(
            split_history_outcome(&entry, false, false, Some(&info)),
            HistoryOutcome::Unchanged
        ));
    }

    /// #2502 / #2527: 無人モードのやり直しが、宛先の同名フォルダー（0 番）へ降りて子を運んだ形。
    /// 実績の左は子のパスで、記録の項目と突き合わない。全体を移すと記録の宛先（利用者の既存
    /// フォルダー）が Undo に載るので、運んだ子へ展開して Undo へ、降りなかった項目（1・2 番。
    /// ここでは実績に載らない）は Redo に残す。
    #[test]
    fn move_redo_success_reported_below_the_record_items_expands_the_folder() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(false, &[], &[]);
        info.items = vec![(src_of(0).join("child.txt"), dest_of(0).join("child.txt"))];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(src_of(0).join("child.txt"), dest_of(0).join("child.txt"))]
        );
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(src_of(1), dest_of(1)), (src_of(2), dest_of(2))]
        );
    }

    /// #2502: 出所が残った**成功**（変換して書き出した等）は従来どおり全体を移す。成功でも
    /// `split_move` へ渡すと、出所残存で分けずに `Unchanged` を返し、成功した取り消しが Undo に
    /// 居残る。
    #[test]
    fn move_undo_success_with_source_retained_moves_whole() {
        let entry = move3(Vec::new(), None);
        let mut info = move_progress(true, &[0], &[]);
        info.move_source_retained = true;
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&info)),
            HistoryOutcome::Whole
        ));
    }

    /// #2496: 戻しが別名（OS の［両方残す］）に着地したら、Redo の出所をその着地へ直す。古い
    /// 出所のままだと次の `Y` が**利用者が作った同名の項目**を移動する。記録は実体の在りかを
    /// 語る——やり直しはちょうど記録の宛先へ（前向きの配置を着地のキーへ付け替える）、次の戻しは
    /// ちょうど着地へ（戻し先の名前を着地の名前に）着く。アクセス権の控えも着地へ付け替える
    /// （書き戻しは着地のパスで突き合わせる）。成功・部分失敗のどちらでも。
    #[test]
    fn move_undo_renamed_landing_rebuilds_redo_source() {
        let landed = PathBuf::from("C:\\src\\a1 (2).txt");
        for success in [true, false] {
            let mut s = UndoState::default();
            let done: &[usize] = if success { &[0, 1, 2] } else { &[0] };
            complete_history(
                &mut s,
                JobHistoryContext::Undo(move3(Vec::new(), None)),
                success,
                Some(move_progress(true, done, &[(0, "C:\\src\\a1 (2).txt")])),
            );
            let redo = s.redo_stack.last().expect("Redo へ積まれる");
            let OperationRecord::Move {
                items,
                placements,
                undo_placements,
                acl_snapshots,
                ..
            } = &redo.record
            else {
                panic!("Move が返るべき");
            };
            assert_eq!(items[0], (landed.clone(), dest_of(0)), "success={success}");
            assert_eq!(
                placements.dest_names.get(&landed).map(String::as_str),
                Some("a1.txt")
            );
            assert_eq!(
                placements.rel_dirs.get(&landed),
                Some(&vec!["s1".to_string()])
            );
            assert!(!placements.rel_dirs.contains_key(&src_of(0)));
            assert_eq!(
                undo_placements
                    .dest_names
                    .get(&dest_of(0))
                    .map(String::as_str),
                Some("a1 (2).txt"),
                "次の戻しがまた元の名前を狙う"
            );
            assert!(acl_snapshots.iter().any(|s| s.path == landed));
            assert!(acl_snapshots.iter().all(|s| s.path != src_of(0)));
            // 着地が記録どおりの項目は触らない。
            if success {
                assert_eq!(items[1], (src_of(1), dest_of(1)));
                assert_eq!(
                    placements.dest_names.get(&src_of(2)).map(String::as_str),
                    Some("n3.txt")
                );
            }
        }
    }

    /// #2496: やり直しが別名に着地したら、Undo 側の宛先をその着地へ直す。戻し先の配置（宛先キー）
    /// も付け替え、戻しはちょうど記録の出所へ、次のやり直しはちょうど着地へ着く。
    #[test]
    fn move_redo_renamed_landing_rebuilds_dest() {
        let landed = PathBuf::from("C:\\dst\\a2 (2).txt");
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            true,
            Some(move_progress(
                false,
                &[0, 1, 2],
                &[(1, "C:\\dst\\a2 (2).txt")],
            )),
        );
        let OperationRecord::Move {
            items,
            placements,
            undo_placements,
            ..
        } = &s.undo_stack.last().expect("Undo へ積まれる").record
        else {
            panic!("Move が返るべき");
        };
        assert_eq!(items[1], (src_of(1), landed.clone()));
        assert_eq!(
            undo_placements.dest_names.get(&landed).map(String::as_str),
            Some("a2.txt")
        );
        assert!(!undo_placements.dest_names.contains_key(&dest_of(1)));
        assert_eq!(
            placements.dest_names.get(&src_of(1)).map(String::as_str),
            Some("a2 (2).txt"),
            "次のやり直しがまた元の名前を狙う"
        );
        // 戻し先の階層を持つ項目が別名に着地したら、階層ごと着地のキーへ付け替える。
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move3(Vec::new(), None)),
            true,
            Some(move_progress(
                false,
                &[0, 1, 2],
                &[(0, "C:\\dst\\a1 (2).txt")],
            )),
        );
        let OperationRecord::Move {
            undo_placements, ..
        } = &s.undo_stack.last().expect("Undo へ積まれる").record
        else {
            panic!("Move が返るべき");
        };
        let landed = PathBuf::from("C:\\dst\\a1 (2).txt");
        assert_eq!(
            undo_placements.dest_names.get(&landed).map(String::as_str),
            Some("a1.txt")
        );
        assert_eq!(
            undo_placements.rel_dirs.get(&landed),
            Some(&vec!["u1".to_string()])
        );
    }

    /// #2496: ある項目の着地（`a (2).txt`）が同じ記録の別の項目の出所と同じでも、配置が項目の
    /// 間で入れ替わらない（1 件ずつ付け替えると、後の取り出しが先に入れた値を奪う）。
    #[test]
    fn move_undo_landing_on_another_items_key_keeps_each_placement() {
        let p = |s: &str| PathBuf::from(s);
        let entry = HistoryEntry::from(OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: local_fs(),
            dest_dir: p("C:\\dst"),
            items: vec![
                (p("C:\\src\\a.txt"), p("C:\\dst\\a.txt")),
                (p("C:\\src\\a (2).txt"), p("C:\\dst\\a (2).txt")),
            ],
            src_parent: p("C:\\src"),
            placements: ItemPlacements {
                rel_dirs: HashMap::from([
                    (p("C:\\src\\a.txt"), vec!["r0".to_string()]),
                    (p("C:\\src\\a (2).txt"), vec!["r1".to_string()]),
                ]),
                dest_names: HashMap::new(),
            },
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        });
        let mut info = renamed_info(0, false);
        info.items = vec![
            (p("C:\\dst\\a.txt"), p("C:\\src\\a (2).txt")),
            (p("C:\\dst\\a (2).txt"), p("C:\\src\\a (3).txt")),
        ];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), true, Some(info));
        let OperationRecord::Move {
            items, placements, ..
        } = &s.redo_stack[0].record
        else {
            panic!("Move が返るべき");
        };
        assert_eq!(items[0].0, p("C:\\src\\a (2).txt"));
        assert_eq!(items[1].0, p("C:\\src\\a (3).txt"));
        assert_eq!(
            placements.rel_dirs.get(&p("C:\\src\\a (2).txt")),
            Some(&vec!["r0".to_string()])
        );
        assert_eq!(
            placements.rel_dirs.get(&p("C:\\src\\a (3).txt")),
            Some(&vec!["r1".to_string()])
        );
        assert_eq!(
            placements
                .dest_names
                .get(&p("C:\\src\\a (2).txt"))
                .map(String::as_str),
            Some("a.txt")
        );
        assert_eq!(
            placements
                .dest_names
                .get(&p("C:\\src\\a (3).txt"))
                .map(String::as_str),
            Some("a (2).txt")
        );
    }

    /// #2496（PR#2501 レビュー P2）: クラウド側の着地は ID が変わるだけで、パスの末尾は名前では
    /// ない。やり直し・戻しで ID が変わっても、ID を名前として配置へ入れない（入れると
    /// `copy_one_item` が実名より優先し、戻ったファイルの名前が ID に化ける）。ローカル側の
    /// 名前は従来どおり実名で入る。
    #[test]
    fn a_cloud_landing_does_not_turn_its_id_into_a_name() {
        let p = |s: &str| PathBuf::from(s);
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let names = |r: &OperationRecord| match r {
            OperationRecord::Move {
                items,
                placements,
                undo_placements,
                ..
            } => (
                items[0].clone(),
                placements.dest_names.clone(),
                undo_placements.dest_names.clone(),
            ),
            _ => panic!("Move が返るべき"),
        };

        // local → Drive の移動のやり直し。宛先の ID が変わる。
        let to_cloud = HistoryEntry::from(OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: cloud.clone(),
            dest_dir: p("gdrive://folder"),
            items: vec![(p("C:\\src\\a.txt"), p("gdrive://old_id"))],
            src_parent: p("C:\\src"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        });
        let mut info = renamed_info(0, false);
        info.items = vec![(p("C:\\src\\a.txt"), p("gdrive://new_id"))];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(to_cloud), true, Some(info));
        let (item, forward, back) = names(&s.undo_stack[0].record);
        assert_eq!(item, (p("C:\\src\\a.txt"), p("gdrive://new_id")));
        assert!(
            forward.values().all(|n| n != "new_id"),
            "ID が名前になった: {forward:?}"
        );
        assert_eq!(
            back.get(&p("gdrive://new_id")).map(String::as_str),
            Some("a.txt")
        );

        // Drive → local の移動の戻し。出所の ID が変わる。
        let from_cloud = HistoryEntry::from(OperationRecord::Move {
            src_fs: cloud,
            dest_fs: local_fs(),
            dest_dir: p("C:\\dst"),
            items: vec![(p("gdrive://old_id"), p("C:\\dst\\a.txt"))],
            src_parent: p("gdrive://folder"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        });
        let mut info = renamed_info(0, false);
        info.items = vec![(p("C:\\dst\\a.txt"), p("gdrive://new_id"))];
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(from_cloud),
            true,
            Some(info),
        );
        let (item, forward, back) = names(&s.redo_stack[0].record);
        assert_eq!(item, (p("gdrive://new_id"), p("C:\\dst\\a.txt")));
        assert!(
            back.values().all(|n| n != "new_id"),
            "ID が名前になった: {back:?}"
        );
        assert_eq!(
            forward.get(&p("gdrive://new_id")).map(String::as_str),
            Some("a.txt")
        );
    }

    /// #2496 / #2495: 前向きの移動とコピーは、項目ごとのタグ変更の区切りを記録に載せる（部分
    /// 失敗でタグを項目と一緒に分ける材料）。
    #[test]
    fn forward_transfer_records_tag_spans_aligned_with_items() {
        let fs = local_fs();
        for is_move in [true, false] {
            let mut s = UndoState::default();
            let id = JobId::from_raw(1);
            s.pending.insert(
                id,
                JobHistoryContext::ForwardTransfer(pending_copy(&fs, is_move)),
            );
            assert!(s.apply_completion_with_tag_spans(
                id,
                true,
                Some(clean_info()),
                vec![tag_moved(1)],
                Some(vec![(PathBuf::from("C:\\src\\a.txt"), 1)]),
            ));
            assert_eq!(
                s.undo_stack[0].tag_spans,
                Some(vec![1]),
                "is_move={is_move}"
            );
        }
    }

    // ─── #2495 コピーの Undo の部分失敗 ──────────────────────────────────────

    /// 3 件のコピー記録（`C:\src\a{n}.txt -> C:\dst\a{n}.txt`）。前向きの配置（出所キー: 0 番に
    /// 階層、2 番に名前）を持たせる。
    fn copy3(tag_changes: Vec<TagKeyChange>, tag_spans: Option<Vec<usize>>) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Copy {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: (0..3).map(|i| (src_of(i), dest_of(i))).collect(),
                placements: ItemPlacements {
                    rel_dirs: HashMap::from([(src_of(0), vec!["s1".to_string()])]),
                    dest_names: HashMap::from([(src_of(2), "n3.txt".to_string())]),
                },
                descendant_landings: Default::default(),
                src_names: Default::default(),
            },
            tag_changes,
            tag_spans,
        }
    }

    /// コピーの Undo（宛先のごみ箱送り）の実績。`trashed` は送れた項目の 0 始まり番号。
    fn copy_undo_progress(trashed: &[usize]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.deleted_paths = trashed.iter().map(|&i| dest_of(i)).collect();
        info
    }

    fn copy_items(entry: &HistoryEntry) -> Vec<(PathBuf, PathBuf)> {
        match &entry.record {
            OperationRecord::Copy { items, .. } => items.clone(),
            _ => panic!("Copy が返るべき"),
        }
    }

    fn tag_copied(i: u32) -> TagKeyChange {
        TagKeyChange::Copied {
            to: format!("n{i}"),
            tags: Vec::new(),
        }
    }

    /// #2495: コピーの Undo が部分失敗したら、ごみ箱へ送れた宛先（0・2 番）だけが Redo へ、
    /// 残った宛先（1 番）は Undo に残る。全体を Undo へ戻すと、次の `Z` の投入前チェックが送り
    /// 済みの宛先で成り立たず記録ごと破棄され、残りは二度と取り消せず送れた分もやり直せない。
    #[test]
    fn copy_undo_partial_failure_splits_done_to_redo_and_rest_to_undo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(copy3(Vec::new(), None)),
            false,
            Some(copy_undo_progress(&[0, 2])),
        );
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            copy_items(&s.redo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(copy_items(&s.undo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2495: 分けた後の次の `Z` は残りの宛先だけを確かめ、`Y` は送れた分の出所だけを運び直す。
    #[test]
    fn after_a_partial_copy_undo_the_next_undo_targets_only_the_rest() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(copy3(Vec::new(), None)),
            false,
            Some(copy_undo_progress(&[0, 2])),
        );
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![dest_of(1)]);
        let (_, redo_paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("Copy は対象を持つ");
        assert_eq!(redo_paths, vec![src_of(0), src_of(2)]);
    }

    /// #2495: 前向きの配置とタグの写しは項目と一緒に動く。区切りが無ければ、どの写しが送れた
    /// 項目のものか決められないので全部を残す側へ。
    #[test]
    fn partial_copy_undo_carries_placements_and_tags_with_items() {
        let entry = copy3(
            vec![tag_copied(1), tag_copied(2), tag_copied(3), tag_copied(4)],
            Some(vec![1, 1, 2]),
        );
        let info = copy_undo_progress(&[0, 2]);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        let placed = |e: &HistoryEntry| match &e.record {
            OperationRecord::Copy { placements, .. } => {
                let mut keys: Vec<PathBuf> = placements
                    .rel_dirs
                    .keys()
                    .chain(placements.dest_names.keys())
                    .cloned()
                    .collect();
                keys.sort();
                keys
            }
            _ => panic!("Copy が返るべき"),
        };
        assert_eq!(placed(&done), vec![src_of(0), src_of(2)]);
        assert!(placed(&rest).is_empty());
        assert_eq!(
            done.tag_changes,
            vec![tag_copied(1), tag_copied(3), tag_copied(4)]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 2]));
        assert_eq!(rest.tag_changes, vec![tag_copied(2)]);
        assert_eq!(rest.tag_spans, Some(vec![1]));

        let entry = copy3(vec![tag_copied(1), tag_copied(2)], None);
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&info))
        else {
            panic!("Partial が返るべき");
        };
        assert!(done.tag_changes.is_empty());
        assert_eq!(rest.tag_changes, vec![tag_copied(1), tag_copied(2)]);
    }

    /// #2495: 1 件も送れなかったら記録はそのまま Undo 側へ、全件送れていたら全体を Redo 側へ。
    #[test]
    fn copy_undo_none_or_all_trashed_is_not_split() {
        let entry = copy3(Vec::new(), None);
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[]))),
            HistoryOutcome::Unchanged
        ));
        assert!(matches!(
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[0, 1, 2]))),
            HistoryOutcome::Whole
        ));
    }

    // ─── #2513 コピーの Redo の部分失敗 ──────────────────────────────────────

    /// コピーのやり直しの実績。`redone` は作り直せた項目の 0 始まり番号。実績の左はやり直しへ
    /// 渡した出所のまま返る。
    fn copy_redo_progress(redone: &[usize]) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = redone.iter().map(|&i| (src_of(i), dest_of(i))).collect();
        info
    }

    /// #2513: コピーの Redo が部分失敗したら、作り直せた宛先（0・2 番）だけが Undo へ、作れ
    /// なかった項目（1 番）は Redo に残る。全体を Redo へ戻すと、作り直した宛先はどの記録にも
    /// 載らず取り消せないうえ、次の `Y` がその宛先と衝突する。
    #[test]
    fn copy_redo_partial_failure_splits_done_to_undo_and_rest_to_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            false,
            Some(copy_redo_progress(&[0, 2])),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(s.redo_stack.len(), 1);
        assert_eq!(
            copy_items(&s.undo_stack[0]),
            vec![(src_of(0), dest_of(0)), (src_of(2), dest_of(2))]
        );
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2513: 分けた後の次の `Z` は作り直した宛先だけを確かめ、`Y` は残りの出所だけを運び直す。
    #[test]
    fn after_a_partial_copy_redo_the_next_steps_target_only_their_side() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            false,
            Some(copy_redo_progress(&[0, 2])),
        );
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![dest_of(0), dest_of(2)]);
        let (_, redo_paths) = target_paths(&s.redo_stack[0].record, HistoryDirection::Redo)
            .expect("Copy は対象を持つ");
        assert_eq!(redo_paths, vec![src_of(1)]);
    }

    /// #2513: Redo の分割でも、前向きの配置とタグの写しは項目と一緒に動く。
    #[test]
    fn partial_copy_redo_carries_placements_and_tags_with_items() {
        let entry = copy3(
            vec![tag_copied(1), tag_copied(2), tag_copied(3), tag_copied(4)],
            Some(vec![1, 1, 2]),
        );
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, false, false, Some(&copy_redo_progress(&[1])))
        else {
            panic!("Partial が返るべき");
        };
        let placed = |e: &HistoryEntry| match &e.record {
            OperationRecord::Copy { placements, .. } => {
                let mut keys: Vec<PathBuf> = placements
                    .rel_dirs
                    .keys()
                    .chain(placements.dest_names.keys())
                    .cloned()
                    .collect();
                keys.sort();
                keys
            }
            _ => panic!("Copy が返るべき"),
        };
        assert!(placed(&done).is_empty());
        assert_eq!(placed(&rest), vec![src_of(0), src_of(2)]);
        assert_eq!(done.tag_changes, vec![tag_copied(2)]);
        assert_eq!(done.tag_spans, Some(vec![1]));
        assert_eq!(
            rest.tag_changes,
            vec![tag_copied(1), tag_copied(3), tag_copied(4)]
        );
        assert_eq!(rest.tag_spans, Some(vec![1, 2]));
    }

    /// #2513 / #2514: 部分失敗のやり直しで別名（`a2 (2).txt`）に着地した項目も済みで、Undo へ
    /// 積む記録の宛先は着地へ作り直す。記録の宛先 `a2.txt`（衝突した利用者のファイル）のまま
    /// だと、次の `Z` がそれをごみ箱へ送る。大小文字だけの違いは同じ着地とみなして書き換えない。
    #[test]
    fn partial_copy_redo_rebuilds_items_that_landed_under_another_name() {
        let mut info = copy_redo_progress(&[]);
        info.items = vec![
            (src_of(0), PathBuf::from("C:\\DST\\A1.TXT")),
            (src_of(1), PathBuf::from("C:\\dst\\a2 (2).txt")),
        ];
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            false,
            Some(info),
        );
        assert_eq!(
            copy_items(&s.undo_stack[0]),
            vec![
                (src_of(0), dest_of(0)),
                (src_of(1), PathBuf::from("C:\\dst\\a2 (2).txt")),
            ]
        );
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(2), dest_of(2))]);
    }

    /// #2513: 1 件も作り直せなかったら記録はそのまま Redo 側へ、全件作り直せていたら全体を
    /// Undo 側へ。成功でも同じ（#2514）。
    #[test]
    fn copy_redo_none_or_all_redone_is_not_split() {
        let entry = copy3(Vec::new(), None);
        for success in [false, true] {
            assert!(matches!(
                split_history_outcome(&entry, false, success, Some(&copy_redo_progress(&[]))),
                HistoryOutcome::Unchanged
            ));
            assert!(matches!(
                split_history_outcome(
                    &entry,
                    false,
                    success,
                    Some(&copy_redo_progress(&[0, 1, 2]))
                ),
                HistoryOutcome::Whole
            ));
        }
    }

    // ─── #2514 コピーの Redo の［スキップ］と別名着地 ─────────────────────────

    /// #2514: 上書きの確認で［スキップ］した項目（1 番）は、やり直しが成功で返っても実績に載らない。
    /// 作り直せた宛先（0・2 番）だけが Undo へ、スキップした項目は Redo に残る。全体を Undo へ
    /// 移すと、1 番の宛先——スキップの原因になった利用者の同名ファイル——を次の `Z` がごみ箱へ送る。
    #[test]
    fn copy_redo_skip_on_success_keeps_the_skipped_item_on_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_progress(&[0, 2])),
        );
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![dest_of(0), dest_of(2)]);
        assert_eq!(copy_items(&s.redo_stack[0]), vec![(src_of(1), dest_of(1))]);
    }

    /// #2514 / #2521: 無人モードのやり直しが衝突したフォルダー（0 番）へ降りて子を運び、同じ
    /// ジョブで最上位のファイル（1 番）をスキップした。実績が記録の項目より細かい成功でも分ける
    /// ——全体を Undo へ移すと、1 番の宛先（利用者の同名ファイル）を次の `Z` がごみ箱へ送る
    /// （セルフレビュー medium）。降りたフォルダーは済みにせず、運んだ子へ展開する——記録の宛先
    /// （利用者の既存フォルダー）を Undo に載せると、次の `Z` が利用者の中身ごとごみ箱へ送る
    /// （PR#2520 レビュー P1）。成功でも失敗でも同じ。
    #[test]
    fn copy_redo_descended_folder_expands_and_skipped_file_stays_on_redo() {
        let mut info = copy_redo_progress(&[2]);
        info.items
            .push((src_of(0).join("x.txt"), dest_of(0).join("x.txt")));
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(copy3(Vec::new(), None)),
                success,
                Some(info.clone()),
            );
            let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
                .expect("Copy は対象を持つ");
            assert_eq!(
                undo_paths,
                vec![dest_of(0).join("x.txt"), dest_of(2)],
                "success={success}"
            );
            assert_eq!(
                copy_items(&s.redo_stack[0]),
                vec![(src_of(1), dest_of(1))],
                "success={success}"
            );
        }
    }

    /// 降りたフォルダー（`C:\src\a1.txt` を `C:\dst\a1.txt` へ）の配下を運んだ実績。`children` は
    /// フォルダーからの相対パス。
    fn copy_redo_descended_progress(children: &[&str]) -> TransferUndoInfo {
        let mut info = copy_redo_progress(&[1, 2]);
        info.items.extend(
            children
                .iter()
                .map(|c| (src_of(0).join(c), dest_of(0).join(c))),
        );
        info
    }

    /// #2521: 降りたフォルダー（0 番）は運んだ子（`x.txt`・`sub\y.txt`）へ展開して Undo へ積む。
    /// 次の `Z` の対象は子だけで、利用者の既存フォルダー（`C:\dst\a1.txt`）自身は載らない。
    /// 他の項目（1・2 番）は記録どおり。
    #[test]
    fn copy_redo_descended_folder_expands_to_carried_children() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_descended_progress(&["x.txt", "sub\\y.txt"])),
        );
        assert!(s.redo_stack.is_empty());
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(
            undo_paths,
            vec![
                dest_of(0).join("x.txt"),
                dest_of(0).join("sub\\y.txt"),
                dest_of(1),
                dest_of(2),
            ]
        );
    }

    /// #2521: 展開した子の次の `Y` は、宛先の同じ場所（`C:\dst\s1\a1.txt\sub\y.txt`）へ運ぶ。
    /// 配置はフォルダーの配置（`s1`）＋ フォルダーの宛先の名前 ＋ 出所側の中間セグメント。
    /// 配置を持たないと `C:\dst\y.txt` へ平坦に落ちる。他の項目の配置は記録どおり残る。
    #[test]
    fn copy_redo_descended_children_redo_into_the_same_place() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_descended_progress(&["x.txt", "sub\\y.txt"])),
        );
        let OperationRecord::Copy {
            src_fs,
            items,
            placements,
            ..
        } = &s.undo_stack[0].record
        else {
            panic!("Copy が返るべき");
        };
        let sources = placed_sources(srcs_of(items), Vec::new(), src_fs, placements);
        let rel = |i: usize| sources[i].rel_dir.clone();
        assert_eq!(rel(0), vec!["s1".to_string(), "a1.txt".to_string()]);
        assert_eq!(
            rel(1),
            vec!["s1".to_string(), "a1.txt".to_string(), "sub".to_string()]
        );
        assert_eq!(sources[3].dest_name.as_deref(), Some("n3.txt"));
    }

    /// #2521: 全項目が済み、そのうちフォルダーが降りた展開なら、Redo には何も残さない。空の
    /// 記録を積むと、次の `Y` が何も運ばずに 1 段消費する。
    #[test]
    fn copy_redo_all_done_with_descent_leaves_no_empty_redo() {
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(copy_redo_descended_progress(&["x.txt"])),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    /// #2521: OS の確認でフォルダーの結合（または［置き換え］）を承認した項目（0 番）は、実績が
    /// `(出所, 記録の宛先)` で済みと見分けがつかないが、既存物へ着地した（`overwritten`）ので
    /// Undo に載せない——記録の宛先は利用者の既存フォルダーで、次の `Z` が中身ごとごみ箱へ送る。
    /// Redo にも残さない——次の `Y` が同じ結合・上書きをやり直す（前向きの結合も取り消せない）。
    /// 作れなかった項目（1 番）は Redo に残る。成功でも失敗でも同じ。
    #[test]
    fn copy_redo_merged_folder_leaves_both_records() {
        let mut info = copy_redo_progress(&[0, 2]);
        info.overwrote = true;
        info.overwritten = vec![src_of(0)];
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(copy3(Vec::new(), None)),
                success,
                Some(info.clone()),
            );
            let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
                .expect("Copy は対象を持つ");
            assert_eq!(undo_paths, vec![dest_of(2)], "success={success}");
            assert_eq!(
                copy_items(&s.redo_stack[0]),
                vec![(src_of(1), dest_of(1))],
                "success={success}"
            );
        }
    }

    /// #2521: 全項目が既存物へ着地した（結合・上書き）やり直しは、取り消せない変更として `Opaque`
    /// を Undo へ積み、Redo には何も残さない。何も積まないと、直後の `Z` が一つ前の無関係な操作を
    /// 取り消し、Redo に残すと次の `Y` が同じ上書きをやり直す（セルフレビュー medium）。
    #[test]
    fn copy_redo_all_landed_on_existing_records_opaque() {
        let mut info = copy_redo_progress(&[0, 1, 2]);
        info.overwrote = true;
        info.overwritten = (0..3).map(src_of).collect();
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(info),
        );
        assert!(s.redo_stack.is_empty());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack[0].record,
            OperationRecord::Opaque {
                op_type: file_op::COPY_ITEMS
            }
        ));
    }

    /// #2521: 無人モードの［両方残す］で降りた子が衝突して別名（`x (2).txt`）に着地したら、次の
    /// `Z` の対象はその着地で、計画上の `x.txt`（利用者の既存ファイル）ではない。次の `Y` の名前も
    /// 着地へそろい、写したタグも着地へ付け替わる。展開した子が後段の作り直し
    /// （`rebuild_copy_landings`）を通ることを固定する。
    #[test]
    fn copy_redo_descended_child_renamed_landing_is_rebuilt() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let planned = dest_of(0).join("x.txt");
        let landed = dest_of(0).join("x (2).txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![copied(&planned)],
            tag_spans: Some(vec![1, 0, 0]),
            ..copy3(Vec::new(), None)
        };
        let mut info = copy_redo_progress(&[1, 2]);
        info.items.push((src_of(0).join("x.txt"), landed.clone()));
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let done = &s.undo_stack[0];
        let (_, undo_paths) =
            target_paths(&done.record, HistoryDirection::Undo).expect("Copy は対象を持つ");
        assert_eq!(undo_paths, vec![landed.clone(), dest_of(1), dest_of(2)]);
        let OperationRecord::Copy { placements, .. } = &done.record else {
            panic!("Copy が返るべき");
        };
        assert_eq!(
            placements
                .dest_names
                .get(&src_of(0).join("x.txt"))
                .map(String::as_str),
            Some("x (2).txt")
        );
        assert_eq!(done.tag_changes, vec![copied(&landed)]);
    }

    /// #2521: 展開した項目のタグの写しは、運んだ子の配下のものだけを子ごとの区切りで Undo へ
    /// 積む。降りたフォルダー自身（利用者の既存フォルダー）とスキップした子（`y.txt`。利用者の
    /// 既存ファイル）への写しは捨てる——当てると利用者の物にタグが付く。
    #[test]
    fn copy_redo_descended_tags_only_on_carried_children() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let folder = dest_of(0);
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![
                copied(&folder),
                copied(&folder.join("x.txt")),
                copied(&folder.join("y.txt")),
                copied(&folder.join("sub\\z.txt")),
                copied(&dest_of(1)),
            ],
            tag_spans: Some(vec![4, 1, 0]),
            ..copy3(Vec::new(), None)
        };
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry),
            true,
            Some(copy_redo_descended_progress(&["x.txt", "sub"])),
        );
        let done = &s.undo_stack[0];
        assert_eq!(
            done.tag_changes,
            vec![
                copied(&folder.join("x.txt")),
                copied(&folder.join("sub\\z.txt")),
                copied(&dest_of(1)),
            ]
        );
        assert_eq!(done.tag_spans, Some(vec![1, 1, 1, 0]));
    }

    /// #2514: ［スキップ］で分けた成功でも、写したタグは済んだ側だけを着地へ直して当て、区切りを
    /// 保って Undo へ積む。スキップした項目の写しは Redo 側に残る（利用者のファイルへ当てない）。
    #[test]
    fn copy_redo_skip_retargets_tags_only_on_the_done_side() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: (0..3).map(|i| copied(&dest_of(i))).collect(),
            tag_spans: Some(vec![1, 1, 1]),
            ..copy3(Vec::new(), None)
        };
        let landed = PathBuf::from("C:\\dst\\a1 (2).txt");
        let mut info = copy_redo_progress(&[0, 2]);
        info.items[0].1 = landed.clone();
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let done = &s.undo_stack[0];
        assert_eq!(done.tag_changes, vec![copied(&landed), copied(&dest_of(2))]);
        assert_eq!(done.tag_spans, Some(vec![1, 1]));
        let rest = &s.redo_stack[0];
        assert_eq!(rest.tag_changes, vec![copied(&dest_of(1))]);
        assert_eq!(rest.tag_spans, Some(vec![1]));
    }

    /// #2514: やり直しが別名（`a2 (2).txt`）に着地したら、次の Undo の対象は着地のパスになり、
    /// 前向きの配置の名前も着地へそろう（次の `Y` がまた `a2.txt` を狙って利用者のファイルと
    /// 衝突しない）。他の項目の配置はそのまま。
    #[test]
    fn copy_redo_landing_under_another_name_is_rebuilt_to_the_landing() {
        let mut info = copy_redo_progress(&[0, 1, 2]);
        info.items[1].1 = PathBuf::from("C:\\dst\\a2 (2).txt");
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(copy3(Vec::new(), None)),
            true,
            Some(info),
        );
        assert!(s.redo_stack.is_empty());
        let (_, undo_paths) = target_paths(&s.undo_stack[0].record, HistoryDirection::Undo)
            .expect("Copy は対象を持つ");
        assert_eq!(
            undo_paths,
            vec![dest_of(0), PathBuf::from("C:\\dst\\a2 (2).txt"), dest_of(2)]
        );
        let OperationRecord::Copy { placements, .. } = &s.undo_stack[0].record else {
            panic!("Copy が返るべき");
        };
        assert_eq!(
            placements.dest_names.get(&src_of(1)).map(String::as_str),
            Some("a2 (2).txt")
        );
        assert_eq!(
            placements.dest_names.get(&src_of(2)).map(String::as_str),
            Some("n3.txt")
        );
        assert!(!placements.dest_names.contains_key(&src_of(0)));
    }

    /// #2514: やり直しが別名に着地したら、写したタグを着地のキーへ当て、Undo へ積む変更も同じ
    /// ものにする。記録どおり `a2.txt` へ当てると、利用者の同名ファイルに写しのタグが付く。
    #[test]
    fn copy_redo_retargets_copied_tags_to_the_actual_landing() {
        let copied = |p: &Path| TagKeyChange::Copied {
            to: path_key(p),
            tags: Vec::new(),
        };
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: (0..3).map(|i| copied(&dest_of(i))).collect(),
            tag_spans: Some(vec![1, 1, 1]),
            ..copy3(Vec::new(), None)
        };
        let mut info = copy_redo_progress(&[0, 1, 2]);
        let landed = PathBuf::from("C:\\dst\\a2 (2).txt");
        info.items[1].1 = landed.clone();
        let expected = vec![copied(&dest_of(0)), copied(&landed), copied(&dest_of(2))];
        assert_eq!(history_tag_changes(&entry, false, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            s.undo_stack.last().expect("Undo へ積まれる").tag_changes,
            expected
        );
    }

    // ─── #2781 MEGA へコピーしたフォルダーの Redo と配下のタグ ──────────────

    fn dl(src: &str, dest: &str) -> crate::application::job_manager::DescendantLanding {
        crate::application::job_manager::DescendantLanding {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            rel_dir: vec!["Sub".to_string()],
        }
    }

    fn descendant_landings_of(
        entry: &HistoryEntry,
    ) -> HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>> {
        match &entry.record {
            OperationRecord::Copy {
                descendant_landings,
                ..
            } => descendant_landings.clone(),
            _ => panic!("Copy が返るべき"),
        }
    }

    /// `copy3` の記録に配下の着地を持たせる。
    fn with_descendant_landings(
        mut entry: HistoryEntry,
        landings: HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    ) -> HistoryEntry {
        match &mut entry.record {
            OperationRecord::Copy {
                descendant_landings,
                ..
            } => *descendant_landings = landings,
            _ => panic!("Copy が返るべき"),
        }
        entry
    }

    /// MEGA へコピーした `Sub`（頂点 `OLDTOP01`・子 `OLDFIL01`）の前向きの記録。
    fn mega_copy_entry() -> HistoryEntry {
        let mega_key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Copy {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("/DIRA0001"),
                items: vec![(
                    PathBuf::from("C:\\src\\Sub"),
                    PathBuf::from("/DIRA0001/OLDTOP01"),
                )],
                placements: ItemPlacements::default(),
                descendant_landings: HashMap::from([(
                    PathBuf::from("C:\\src\\Sub"),
                    vec![dl("C:\\src\\Sub\\a.txt", "/DIRA0001/OLDTOP01/OLDFIL01")],
                )]),
                src_names: Default::default(),
            },
            tag_changes: vec![
                TagKeyChange::Copied {
                    to: mega_key("OLDTOP01"),
                    tags: Vec::new(),
                },
                TagKeyChange::Copied {
                    to: mega_key("OLDTOP01/OLDFIL01"),
                    tags: Vec::new(),
                },
            ],
            tag_spans: Some(vec![2]),
        }
    }

    fn mega_copy_redo_info() -> TransferUndoInfo {
        let mut info = renamed_info(0, true);
        info.items = vec![(
            PathBuf::from("C:\\src\\Sub"),
            PathBuf::from("/DIRA0001/NEWTOP01"),
        )];
        info.descendant_items = HashMap::from([(
            PathBuf::from("C:\\src\\Sub"),
            vec![dl("C:\\src\\Sub\\a.txt", "/DIRA0001/NEWTOP01/NEWFIL01")],
        )]);
        info
    }

    /// #2781: MEGA へコピーしたフォルダーの Redo は作り直すのでハンドルが変わる。頂点は実績の着地、
    /// 配下は記録が控えた前回の着地と今回の着地の対から、新しいハンドルのキーへ付け替える。
    /// 落ちる条件: 記録の `descendant_landings` を読まない（配下が旧キーのまま残骸になる、または
    /// 頂点の接頭辞差し替えで実在しない `…/NEWTOP01/OLDFIL01` になる）。
    #[test]
    fn copy_redo_into_mega_retargets_descendant_tags() {
        let mega_key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let entry = mega_copy_entry();
        let info = mega_copy_redo_info();
        assert_eq!(
            history_tag_changes(&entry, false, Some(&info)),
            vec![
                TagKeyChange::Copied {
                    to: mega_key("NEWTOP01"),
                    tags: Vec::new(),
                },
                TagKeyChange::Copied {
                    to: mega_key("NEWTOP01/NEWFIL01"),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// #2781: Redo の完了で、記録の配下の着地は今回の着地へ作り直される。
    /// 落ちる条件: 作り直しを忘れる（2 回目の Redo が古い着地から付け替えようとする）。
    #[test]
    fn copy_redo_rebuilds_descendant_landings() {
        let entry = mega_copy_entry();
        let info = mega_copy_redo_info();
        let rebuilt = rebuild_copy_landings(entry.record.clone(), &info);
        let rebuilt = HistoryEntry::from(rebuilt);
        assert_eq!(
            descendant_landings_of(&rebuilt),
            info.descendant_items,
            "記録の配下の着地が今回の着地になる"
        );
        // 実績に現れない項目のエントリはそのまま残る。
        let untouched = rebuild_copy_landings(entry.record.clone(), &renamed_info(0, true));
        assert_eq!(
            descendant_landings_of(&HistoryEntry::from(untouched)),
            descendant_landings_of(&entry)
        );
    }

    /// #2781: 部分分割では、配下の着地は自分の項目の側へ付いていく（Undo の分割・Redo の分割とも）。
    /// 落ちる条件: 分割で `descendant_landings` を落とす／両側に同じものを持たせる。
    #[test]
    fn split_copy_partitions_descendant_landings() {
        let landings = HashMap::from([
            (src_of(0), vec![dl("C:\\src\\a1\\x", "/P/X0")]),
            (src_of(1), vec![dl("C:\\src\\a2\\x", "/P/X1")]),
        ]);
        let only = |i: usize| HashMap::from([(src_of(i), landings[&src_of(i)].clone())]);
        let entry = with_descendant_landings(copy3(Vec::new(), None), landings.clone());

        // Undo: 0 番だけがごみ箱へ送れた。
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, false, Some(&copy_undo_progress(&[0])))
        else {
            panic!("Partial が返るべき");
        };
        assert_eq!(descendant_landings_of(&done), only(0));
        assert_eq!(
            descendant_landings_of(&rest),
            HashMap::from([(src_of(1), landings[&src_of(1)].clone())])
        );

        // Redo: 1 番だけが作り直せた。
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, false, false, Some(&copy_redo_progress(&[1])))
        else {
            panic!("Partial が返るべき");
        };
        assert_eq!(descendant_landings_of(&done), only(1));
        assert_eq!(descendant_landings_of(&rest), only(0));
    }

    // ─── #2784 移動の後始末で消えた出所フォルダーのタグ ─────────────────────

    /// 前向きの後始末（#2029）が消したフォルダー `C:\src\Sub` の付与を落とす変更。
    fn forgotten_folder(tags: Vec<crate::domain::tag::TagId>) -> TagKeyChange {
        TagKeyChange::Forgotten {
            key: path_key(Path::new("C:\\src\\Sub")),
            tags,
        }
    }

    /// #2784: 移動のやり直しは、消えた出所フォルダーの付与を落とさない（戻しが作り直したフォルダーは
    /// やり直しの後も残る）。件数と順序は保ち、付与を空にした変更へ置き換える。当てる変更と、Undo へ
    /// 積み直す変更の両方。
    ///
    /// 落ちる条件: やり直しで `Forgotten` をそのまま当てる（実在するフォルダーのタグが消える）／
    /// 取り除いて区切り `tag_spans` と件数がずれる。
    #[test]
    fn move_redo_keeps_the_tag_of_a_folder_the_undo_recreated() {
        let red = vec![crate::domain::tag::TagId::new("red")];
        let entry = move3(
            vec![
                moved_item(0),
                forgotten_folder(red.clone()),
                moved_item(1),
                moved_item(2),
            ],
            Some(vec![2, 1, 1]),
        );
        let info = move_progress(false, &[0, 1, 2], &[]);
        let expected = vec![
            moved_item(0),
            forgotten_folder(Vec::new()),
            moved_item(1),
            moved_item(2),
        ];
        assert_eq!(history_tag_changes(&entry, false, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let pushed = s.undo_stack.last().expect("Undo へ積まれる");
        assert_eq!(pushed.tag_changes, expected);
        assert_eq!(pushed.tag_spans, Some(vec![2, 1, 1]));
    }

    /// #2784: 移動の戻しは消えたフォルダーの付与を記録どおり打ち消す（`revert` で `Copied` に
    /// なり、作り直されたフォルダーへタグが戻る）。
    ///
    /// 落ちる条件: 戻しでも付与を空にする（フォルダーのタグが戻らない）。
    #[test]
    fn move_undo_restores_the_tag_of_a_removed_folder() {
        let red = vec![crate::domain::tag::TagId::new("red")];
        let entry = move3(
            vec![
                moved_item(0),
                forgotten_folder(red),
                moved_item(1),
                moved_item(2),
            ],
            Some(vec![2, 1, 1]),
        );
        let info = move_progress(true, &[0, 1, 2], &[]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    /// #2784（PR#2793 レビュー P2）: Box など ID 型 FS の出所で消えたフォルダーは、Undo の戻し転送が
    /// 作り直すと新しい ID になる。落としたタグの戻し先（`Forgotten::key`）を、戻し転送が `src_parent`
    /// の下へ同じ階層で作り直した先（`ensured_dirs`）へ付け替える。パス型の消えたフォルダーと、
    /// 作り直した先の分からないフォルダーは記録どおり。
    ///
    /// 落ちる条件: 旧 ID のキーへ戻す（作り直したフォルダーが未タグのまま旧キーが残骸として蘇る）／
    /// やり直しでも付け替える。
    #[test]
    fn move_undo_rekeys_a_removed_flat_id_folder_to_the_recreated_id() {
        let key = |s: &str| VirtualPath::from_string(s).to_canonical_url();
        let red = vec![crate::domain::tag::TagId::new("red")];
        let forgotten = |k: String| TagKeyChange::Forgotten {
            key: k,
            tags: red.clone(),
        };
        let mut entry = move3(
            vec![
                moved_item(0),
                forgotten(key("box://old_sub")),
                forgotten(key("box://old_s")),
                forgotten(path_key(Path::new("C:\\src\\Local"))),
                moved_item(1),
                moved_item(2),
            ],
            Some(vec![4, 1, 1]),
        );
        let OperationRecord::Move { removed_dirs, .. } = &mut entry.record else {
            unreachable!()
        };
        let dir = |path: &str, rel: &[&str]| RemovedDir {
            path: PathBuf::from(path),
            rel_dir: rel.iter().map(|s| s.to_string()).collect(),
        };
        *removed_dirs = vec![
            dir("box://old_sub", &["Sub"]),
            dir("box://old_s", &["Sub", "S"]),
            dir("C:\\src\\Local", &["Local"]),
        ];
        let mut info = move_progress(true, &[0, 1, 2], &[]);
        info.ensured_dirs = HashMap::from([
            (vec!["Sub".to_string()], PathBuf::from("box://new_sub")),
            // 作り直した ID が裸で返る形（#2508 の 2 回目以降の戻しと同じ）。
            (
                vec!["Sub".to_string(), "S".to_string()],
                PathBuf::from("new_s"),
            ),
            (vec!["Local".to_string()], PathBuf::from("C:\\src\\Local")),
        ]);

        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![
                moved_item(0),
                forgotten(key("box://new_sub")),
                forgotten(key("box://new_s")),
                forgotten(path_key(Path::new("C:\\src\\Local"))),
                moved_item(1),
                moved_item(2),
            ]
        );
        // 作り直した先が実績に無ければ記録どおり。
        info.ensured_dirs.clear();
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            entry.tag_changes
        );
    }

    // ─── #2499 移動の Undo / Redo が別名に着地したときのタグ ─────────────────

    fn path_key(p: &Path) -> String {
        crate::domain::virtual_path::VirtualPath::Physical(p.to_path_buf()).to_canonical_url()
    }

    /// 項目 `i` の付け替え（`src -> dest`）。
    fn moved_item(i: usize) -> TagKeyChange {
        TagKeyChange::Moved {
            from: path_key(&src_of(i)),
            to: path_key(&dest_of(i)),
            tags: Vec::new(),
        }
    }

    fn moved_keys(from: &str, to: &str) -> TagKeyChange {
        TagKeyChange::Moved {
            from: path_key(Path::new(from)),
            to: path_key(Path::new(to)),
            tags: Vec::new(),
        }
    }

    /// #2499: 戻しが `a1 (2).txt` に着地したら、当てる付け替えも積み直す付け替えも着地へ向ける。
    /// 記録どおり `a1.txt` へ当てると、戻し先に利用者が作った同名の `a1.txt` にタグが付き、戻った
    /// 実体からは外れる。着地が計画どおりの項目（1・2 番）はそのまま。
    #[test]
    fn move_undo_retargets_tags_to_the_actual_landing() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(true, &[0, 1, 2], &[(0, "C:\\src\\a1 (2).txt")]);
        let expected = vec![
            moved_keys("C:\\src\\a1 (2).txt", "C:\\dst\\a1.txt"),
            moved_item(1),
            moved_item(2),
        ];
        assert_eq!(history_tag_changes(&entry, true, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), true, Some(info));
        assert_eq!(
            s.redo_stack.last().expect("Redo へ積まれる").tag_changes,
            expected,
            "積み直す付け替えも着地へ向く（次の Redo が着地から運ぶ）"
        );
    }

    /// #2508: Google Drive からローカルへ移した項目の Undo は、戻し転送がクラウドへ作り直すので
    /// ID が変わる（実績の着地は新しい裸の ID）。当てる付け替えも積み直す付け替えも新しい ID の
    /// キーへ向ける——記録どおり旧 ID のキーへ戻すと、戻った実体にタグが付かず旧キーは残骸になる。
    #[test]
    fn move_undo_from_gdrive_rekeys_the_tag_to_the_new_id() {
        let gd_key = |id: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!("gdrive://{id}"))
                .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\a.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: Arc::new(MockFileSystem::new(vec![])),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(PathBuf::from("gdrive://old_a"), landed.clone())],
                src_parent: PathBuf::from("gdrive://folder"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![TagKeyChange::Moved {
                from: gd_key("old_a"),
                to: path_key(&landed),
                tags: Vec::new(),
            }],
            tag_spans: Some(vec![1]),
        };
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("new_a"))];
        let expected = vec![TagKeyChange::Moved {
            from: gd_key("new_a"),
            to: path_key(&landed),
            tags: Vec::new(),
        }];
        assert_eq!(history_tag_changes(&entry, true, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), true, Some(info));
        let redo = s.redo_stack.last().expect("Redo へ積まれる");
        assert_eq!(
            redo.tag_changes, expected,
            "積み直す付け替えも新しい ID（次の Redo が新しい ID のキーから外す）"
        );
        assert_eq!(
            move_items(redo),
            vec![(PathBuf::from("new_a"), landed)],
            "前提: 記録も新しい ID へ作り直される（次の戻しの計画上の着地は裸の ID）"
        );
    }

    /// #2531: Google Drive からローカルへ移したフォルダーの Undo は、配下も作り直すので子の ID も
    /// 変わる。子の付け替えは頂点の配下に無いので、ジョブが控えた配下の着地
    /// （`descendant_items`）から新しい ID のキーへ向ける。落ちる条件: 配下の着地を渡さない
    /// （子のタグが旧 ID のキーへ戻って残骸になる）。
    #[test]
    fn move_undo_retargets_descendant_tags_to_new_flat_ids() {
        let gd_key = |id: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!("gdrive://{id}"))
                .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\Top");
        let child = PathBuf::from("C:\\dst\\Top\\b.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: Arc::new(MockFileSystem::new(vec![])),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(PathBuf::from("gdrive://old_top"), landed.clone())],
                src_parent: PathBuf::from("gdrive://folder"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![TagKeyChange::Moved {
                from: gd_key("old_b"),
                to: path_key(&child),
                tags: Vec::new(),
            }],
            tag_spans: Some(vec![1]),
        };
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("new_top"))];
        info.descendant_items = HashMap::from([(
            landed,
            vec![crate::application::job_manager::DescendantLanding {
                src: child.clone(),
                dest: PathBuf::from("new_b"),
                rel_dir: vec!["Top".to_string()],
            }],
        )]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![TagKeyChange::Moved {
                from: gd_key("new_b"),
                to: path_key(&child),
                tags: Vec::new(),
            }]
        );
    }

    /// #2764: MEGA からローカルへ移したフォルダーの Undo は、戻し転送が MEGA へ作り直すので頂点も
    /// 配下もハンドルが変わる。頂点は実績の着地、配下は控えた着地から、新しいハンドルのキーへ向ける。
    /// 落ちる条件: 頂点を旧ハンドルのまま／配下を頂点の接頭辞差し替え（`…/NEWTOP01/FILE0002`）で
    /// 済ませる（実在しないキーになる）。
    #[test]
    fn move_undo_retargets_mega_tags_to_new_handles() {
        let mega_key = |tail: &str| {
            crate::domain::virtual_path::VirtualPath::from_string(&format!(
                "mega://me@example.com/DIRA0001/{tail}"
            ))
            .to_canonical_url()
        };
        let landed = PathBuf::from("C:\\dst\\Sub");
        let child = PathBuf::from("C:\\dst\\Sub\\a.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: Arc::new(MockFileSystem::new(vec![])),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(PathBuf::from("/DIRA0001/SUBC0003"), landed.clone())],
                src_parent: PathBuf::from("/DIRA0001"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![
                TagKeyChange::Moved {
                    from: mega_key("SUBC0003"),
                    to: path_key(&landed),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: mega_key("SUBC0003/FILE0002"),
                    to: path_key(&child),
                    tags: Vec::new(),
                },
            ],
            tag_spans: Some(vec![2]),
        };
        let mut info = renamed_info(0, false);
        info.items = vec![(landed.clone(), PathBuf::from("/DIRA0001/NEWTOP01"))];
        info.descendant_items = HashMap::from([(
            landed.clone(),
            vec![crate::application::job_manager::DescendantLanding {
                src: child.clone(),
                dest: PathBuf::from("/DIRA0001/NEWTOP01/NEWFIL01"),
                rel_dir: vec!["Sub".to_string()],
            }],
        )]);
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![
                TagKeyChange::Moved {
                    from: mega_key("NEWTOP01"),
                    to: path_key(&landed),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: mega_key("NEWTOP01/NEWFIL01"),
                    to: path_key(&child),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// #2499: やり直しが `C:\dst\a2 (2).txt` に着地したら、`to` 側を着地へ直して Undo へ積む。
    #[test]
    fn move_redo_retargets_tags_to_the_actual_landing() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(false, &[0, 1, 2], &[(1, "C:\\dst\\a2 (2).txt")]);
        let expected = vec![
            moved_item(0),
            moved_keys("C:\\src\\a2.txt", "C:\\dst\\a2 (2).txt"),
            moved_item(2),
        ];
        assert_eq!(history_tag_changes(&entry, false, Some(&info)), expected);

        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            s.undo_stack.last().expect("Undo へ積まれる").tag_changes,
            expected
        );
    }

    /// #2499: 項目 `a1.txt` の戻しが、同じ記録のもう 1 件の計画上の着地 `a2.txt` の名前に
    /// 着地し、`a2.txt` の戻しは `a2 (2).txt` に着地した。付け替えは連鎖しない——`a1` のタグは
    /// `a2.txt` へ、`a2` のタグは `a2 (2).txt` へ（入れ替わったり両方が `a2 (2).txt` へ寄ったり
    /// しない）。
    #[test]
    fn move_undo_landing_on_another_items_name_does_not_swap_tags() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(
            true,
            &[0, 1, 2],
            &[(0, "C:\\src\\a2.txt"), (1, "C:\\src\\a2 (2).txt")],
        );
        assert_eq!(
            history_tag_changes(&entry, true, Some(&info)),
            vec![
                moved_keys("C:\\src\\a2.txt", "C:\\dst\\a1.txt"),
                moved_keys("C:\\src\\a2 (2).txt", "C:\\dst\\a2.txt"),
                moved_item(2),
            ]
        );
    }

    /// #2499（PR#2505 レビュー P2）: 小文字で開いた `c:\work\a.txt` の移動を Undo して、シェルが
    /// 実体の綴り `C:\Work\a (2).txt` へ戻す → Redo（衝突なし）→ 戻し先に `a (2).txt` を作って
    /// もう一度 Undo（`C:\Work\a (3).txt`）。記録は作り直しで実体の綴りになり、タグのキーは
    /// 利用者の綴りのまま——2 回目の Undo でも付け替えが着地へ届く。
    #[test]
    fn move_undo_redo_undo_with_a_differently_spelled_parent_keeps_following_the_landing() {
        let src = PathBuf::from("c:\\work\\a.txt");
        let dest = PathBuf::from("C:\\dst\\a.txt");
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            record: OperationRecord::Move {
                src_fs: local_fs(),
                dest_fs: local_fs(),
                dest_dir: PathBuf::from("C:\\dst"),
                items: vec![(src.clone(), dest.clone())],
                src_parent: PathBuf::from("c:\\work"),
                placements: ItemPlacements::default(),
                undo_placements: ItemPlacements::default(),
                acl_snapshots: Vec::new(),
                verify: false,
                src_names: Default::default(),
                removed_dirs: Vec::new(),
            },
            tag_changes: vec![moved_keys("c:\\work\\a.txt", "C:\\dst\\a.txt")],
            tag_spans: Some(vec![1]),
        };
        let info = |from: &Path, to: &str| {
            let mut info = renamed_info(0, false);
            info.items = vec![(from.to_path_buf(), PathBuf::from(to))];
            info
        };
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(entry),
            true,
            Some(info(&dest, "C:\\Work\\a (2).txt")),
        );
        let redo = s.redo_stack.pop().expect("Redo へ積まれる");
        assert_eq!(
            move_items(&redo),
            vec![(PathBuf::from("C:\\Work\\a (2).txt"), dest.clone())],
            "前提: 記録は実体の綴りへ作り直される"
        );
        complete_history(
            &mut s,
            JobHistoryContext::Redo(redo),
            true,
            Some(info(Path::new("C:\\Work\\a (2).txt"), "C:\\dst\\a.txt")),
        );
        let undo = s.undo_stack.pop().expect("Undo へ積まれる");
        complete_history(
            &mut s,
            JobHistoryContext::Undo(undo),
            true,
            Some(info(&dest, "C:\\Work\\a (3).txt")),
        );
        assert_eq!(
            s.redo_stack.last().expect("Redo へ積まれる").tag_changes,
            vec![moved_keys("c:\\work\\a (3).txt", "C:\\dst\\a.txt")]
        );
    }

    /// 移動記録の付随情報（項目・配置・アクセス権の控えのパス）を比べられる形で取り出す。
    #[allow(clippy::type_complexity)]
    fn move_parts(
        entry: &HistoryEntry,
    ) -> (
        Vec<(PathBuf, PathBuf)>,
        HashMap<PathBuf, Vec<String>>,
        HashMap<PathBuf, String>,
        HashMap<PathBuf, Vec<String>>,
        HashMap<PathBuf, String>,
        Vec<PathBuf>,
    ) {
        let OperationRecord::Move {
            items,
            placements,
            undo_placements,
            acl_snapshots,
            ..
        } = &entry.record
        else {
            panic!("Move が返るべき");
        };
        (
            items.clone(),
            placements.rel_dirs.clone(),
            placements.dest_names.clone(),
            undo_placements.rel_dirs.clone(),
            undo_placements.dest_names.clone(),
            acl_snapshots.iter().map(|s| s.path.clone()).collect(),
        )
    }

    /// #2507: 戻し・やり直しの着地が記録と大小文字だけ違う（シェルは実体の綴りで返す）なら、
    /// 同じ着地とみなして記録を作り直さない。別名として扱うと、記録だけが実体の綴りへ書き換わって
    /// タグのキーとずれ、要らない配置の付け替えが走る（`rebuild_copy_landings` と同じ見方）。
    #[test]
    fn move_case_only_landing_keeps_the_record() {
        for (undo, landed) in [(true, "C:\\SRC\\A1.TXT"), (false, "C:\\DST\\A1.TXT")] {
            let original = move_parts(&move3(Vec::new(), None));
            let mut s = UndoState::default();
            let ctx = if undo {
                JobHistoryContext::Undo(move3(Vec::new(), None))
            } else {
                JobHistoryContext::Redo(move3(Vec::new(), None))
            };
            complete_history(
                &mut s,
                ctx,
                true,
                Some(move_progress(undo, &[0, 1, 2], &[(0, landed)])),
            );
            let moved = if undo {
                s.redo_stack.last()
            } else {
                s.undo_stack.last()
            }
            .expect("向こう側へ積まれる");
            assert_eq!(move_parts(moved), original, "undo={undo}");
        }
    }

    /// #2507: 大小文字だけ違う着地では、当てるタグの付け替えも記録どおり（名前の綴りを着地から
    /// 拾ってキーを書き換えない）。
    #[test]
    fn move_case_only_landing_keeps_the_recorded_tag_changes() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        for (undo, landed) in [(true, "C:\\SRC\\A1.TXT"), (false, "C:\\DST\\A1.TXT")] {
            let info = move_progress(undo, &[0, 1, 2], &[(0, landed)]);
            assert_eq!(
                history_tag_changes(&entry, undo, Some(&info)),
                entry.tag_changes,
                "undo={undo}"
            );
        }
    }

    /// #2499: 部分失敗でも、運べた側（`done`）の付け替えを着地へ向けて当てる。運べなかった
    /// 項目の付け替えは元のスタックに記録どおり残る。
    #[test]
    fn partial_move_undo_retargets_only_the_done_tags() {
        let entry = move3(
            vec![moved_item(0), moved_item(1), moved_item(2)],
            Some(vec![1, 1, 1]),
        );
        let info = move_progress(true, &[0, 2], &[(0, "C:\\src\\a1 (2).txt")]);
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Undo(entry), false, Some(info));
        assert_eq!(
            s.redo_stack[0].tag_changes,
            vec![
                moved_keys("C:\\src\\a1 (2).txt", "C:\\dst\\a1.txt"),
                moved_item(2),
            ]
        );
        assert_eq!(s.undo_stack[0].tag_changes, vec![moved_item(1)]);
    }

    // ─── #2527 移動の Undo / Redo の結合と降下 ───────────────────────────────

    fn move_dir_src() -> PathBuf {
        PathBuf::from("C:\\S\\a")
    }

    fn move_dir_dest() -> PathBuf {
        PathBuf::from("C:\\D\\a")
    }

    /// フォルダー 1 件の移動記録（`C:\S\a -> C:\D\a`）。付随情報は空。
    fn move_dir_entry() -> HistoryEntry {
        OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs: local_fs(),
            dest_dir: PathBuf::from("C:\\D"),
            items: vec![(move_dir_src(), move_dir_dest())],
            src_parent: PathBuf::from("C:\\S"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
        .into()
    }

    /// 実績 `items`（左は送ったパス）と、既存物へ着地した `overwritten` を載せた完了通知。
    fn move_info(items: Vec<(PathBuf, PathBuf)>, overwritten: Vec<PathBuf>) -> TransferUndoInfo {
        let mut info = renamed_info(0, false);
        info.items = items;
        info.overwrote = !overwritten.is_empty();
        info.overwritten = overwritten;
        info
    }

    fn is_move_opaque(entry: &HistoryEntry) -> bool {
        matches!(
            entry.record,
            OperationRecord::Opaque {
                op_type: file_op::MOVE_ITEMS
            }
        )
    }

    type RelDirs = Vec<(PathBuf, Vec<String>)>;

    /// 移動記録の前向きの配置と戻し先の配置（`rel_dirs`）を、キーを並べ替えて取り出す。
    fn move_rel_dirs(entry: &HistoryEntry) -> (RelDirs, RelDirs) {
        let (_, fwd, fwd_names, back, back_names, _) = move_parts(entry);
        assert!(
            fwd_names.is_empty() && back_names.is_empty(),
            "子に dest_names は入れない"
        );
        let sorted = |m: HashMap<PathBuf, Vec<String>>| {
            let mut v: Vec<_> = m.into_iter().collect();
            v.sort();
            v
        };
        (sorted(fwd), sorted(back))
    }

    /// #2527: シェルが既存フォルダーへ無言で結合した移動の Redo（実績は `(S\a, D\a)` で
    /// `overwritten` に `S\a`）は、取り消せない変更。記録の宛先 `D\a` は利用者の既存フォルダーで、
    /// Undo へ移すと次の `Z` が利用者の `D\a\u.txt` まで `S\a` へ運ぶ。`Opaque` を積み、Redo にも
    /// 残さない（次の `Y` が同じ結合をやり直す）。何も積まないと直後の `Z` が無関係な操作を取り消す。
    #[test]
    fn move_redo_merged_into_existing_folder_is_not_undoable() {
        let info = move_info(
            vec![(move_dir_src(), move_dir_dest())],
            vec![move_dir_src()],
        );
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Redo(move_dir_entry()),
                success,
                Some(info.clone()),
            );
            assert_eq!(s.undo_stack.len(), 1, "success={success}");
            assert!(is_move_opaque(&s.undo_stack[0]), "success={success}");
            assert!(s.redo_stack.is_empty(), "success={success}");
        }
    }

    /// FS 跨ぎの移動記録（#2532）。出所はローカル、宛先はローカルでない FS（`as_shell_actionable()`
    /// が `None`、WebDAV 等のサーバーパス）。項目は `(S\a, /D/a)` と `(S\b, /D/b)`。
    fn cross_fs_move_entry() -> HistoryEntry {
        let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(
            dest_fs.as_shell_actionable().is_none(),
            "宛先がローカルでない前提"
        );
        OperationRecord::Move {
            src_fs: local_fs(),
            dest_fs,
            dest_dir: PathBuf::from("/D"),
            items: vec![
                (PathBuf::from("C:\\S\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("/D/b")),
            ],
            src_parent: PathBuf::from("C:\\S"),
            placements: ItemPlacements::default(),
            undo_placements: ItemPlacements::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
        .into()
    }

    /// #2532: FS 跨ぎの移動のやり直しで、2 項目のうち `S\a` だけが既存フォルダー `/D/a` へ結合した
    /// （ストリーミング経路が `overwritten` に出所を積む）。結合した項目だけが記録から外れ、
    /// 新しく運んだ `S\b` は Undo へ移る。落ちる条件: FS 跨ぎの実績で着地の突き合わせを外す
    /// （`/D/a` が Undo に載り、次の `Z` が利用者の中身ごと `S\a` へ運ぶ）／全体を `Opaque` に倒す
    /// （取り消せる `S\b` まで Undo できなくなる）。
    #[test]
    fn cross_fs_move_redo_drops_only_the_landed_item() {
        let info = move_info(
            vec![
                (PathBuf::from("C:\\S\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("/D/b")),
            ],
            vec![PathBuf::from("C:\\S\\a")],
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(cross_fs_move_entry()),
            true,
            Some(info),
        );
        assert_eq!(s.undo_stack.len(), 1);
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(PathBuf::from("C:\\S\\b"), PathBuf::from("/D/b"))]
        );
        assert!(s.redo_stack.is_empty());
    }

    /// #2532: Undo の向き。戻し転送（宛先 FS → ローカル）の出所は記録の宛先なので、ストリーミング
    /// 経路が `overwritten` に積むのは `/D/a`（送った側）で、戻し先 `S\a` に利用者が置いた物へ
    /// 結合している。両項目とも結合なら Redo には `Opaque` を積み、Undo には残さない。落ちる条件:
    /// Undo の向きで送った側（宛先パス）との突き合わせを外す（次の `Y` が利用者の `S\a` の中身まで
    /// `/D` へ運ぶ）。
    #[test]
    fn cross_fs_move_undo_landed_into_existing_source_is_not_redoable() {
        let info = move_info(
            vec![
                (PathBuf::from("/D/a"), PathBuf::from("C:\\S\\a")),
                (PathBuf::from("/D/b"), PathBuf::from("C:\\S\\b")),
            ],
            vec![PathBuf::from("/D/a"), PathBuf::from("/D/b")],
        );
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Undo(cross_fs_move_entry()),
                success,
                Some(info.clone()),
            );
            assert_eq!(s.redo_stack.len(), 1, "success={success}");
            assert!(is_move_opaque(&s.redo_stack[0]), "success={success}");
            assert!(s.undo_stack.is_empty(), "success={success}");
        }
    }

    /// #2527: 2 項目のうち結合した 1 件（`S\a`）だけが記録から外れ、普通に運べた項目は Undo へ移る。
    #[test]
    fn move_redo_drops_only_the_merged_item() {
        let mut entry = move_dir_entry();
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("Move が返るべき");
        };
        items.push((PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")));
        let info = move_info(
            vec![
                (move_dir_src(), move_dir_dest()),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")),
            ],
            vec![move_dir_src()],
        );
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b"))]
        );
        assert!(s.redo_stack.is_empty());
    }

    /// 降りた Redo の実績（`S\a` 自身は載らず、配下の子だけが載る）。
    fn move_redo_descended_info(children: &[&str]) -> TransferUndoInfo {
        move_info(
            children
                .iter()
                .map(|c| (move_dir_src().join(c), move_dir_dest().join(c)))
                .collect(),
            Vec::new(),
        )
    }

    /// #2527: 無人モードの Redo が衝突したフォルダーへ降りて子を運んだ。記録は運んだ子へ展開して
    /// Undo へ積む——`(S\a, D\a)` のままだと、次の `Z` が利用者の既存フォルダー `D\a` を中身ごと
    /// `S\a` へ運ぶ。子の配置は次の `Y` / `Z` が同じ場所へ運ぶよう `a`（`sub`）のセグメントを持つ
    /// （前向きは出所キー、戻し先は宛先キー）。Redo には何も残さない。
    #[test]
    fn move_redo_descended_folder_expands_to_moved_children() {
        let info = move_redo_descended_info(&["x.txt", "sub\\y.txt"]);
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move_dir_entry()),
            true,
            Some(info),
        );
        assert!(s.redo_stack.is_empty());
        let done = &s.undo_stack[0];
        let x = (move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"));
        let y = (
            move_dir_src().join("sub\\y.txt"),
            move_dir_dest().join("sub\\y.txt"),
        );
        assert_eq!(move_items(done), vec![x.clone(), y.clone()]);
        let rel = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let (fwd, back) = move_rel_dirs(done);
        let sorted = |mut v: RelDirs| {
            v.sort();
            v
        };
        assert_eq!(
            fwd,
            sorted(vec![
                (x.0.clone(), rel(&["a"])),
                (y.0.clone(), rel(&["a", "sub"]))
            ])
        );
        assert_eq!(
            back,
            sorted(vec![(x.1, rel(&["a"])), (y.1, rel(&["a", "sub"]))])
        );
    }

    /// #2527: フォルダー自身が別の名前で置かれる配置（`dest_names`）なら、子のセグメントはその名前
    /// （前向きは `placements.dest_names`、戻しは `undo_placements.dest_names`）。宛先のパスの末尾は
    /// 使わない——記録の宛先と配置の名前が食い違うときも、次の `Y` / `Z` は配置どおりに運ぶ。
    #[test]
    fn move_redo_descended_keeps_folder_placement_names() {
        let mut entry = move_dir_entry();
        let OperationRecord::Move {
            items,
            placements,
            undo_placements,
            ..
        } = &mut entry.record
        else {
            panic!("Move が返るべき");
        };
        items[0].1 = PathBuf::from("C:\\D\\b (2)");
        placements
            .dest_names
            .insert(move_dir_src(), "b".to_string());
        undo_placements
            .dest_names
            .insert(PathBuf::from("C:\\D\\b (2)"), "a-orig".to_string());
        let info = move_info(
            vec![(
                move_dir_src().join("x.txt"),
                PathBuf::from("C:\\D\\b (2)\\x.txt"),
            )],
            Vec::new(),
        );
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let (fwd, back) = move_rel_dirs(&s.undo_stack[0]);
        assert_eq!(
            fwd,
            vec![(move_dir_src().join("x.txt"), vec!["b".to_string()])]
        );
        assert_eq!(
            back,
            vec![(
                PathBuf::from("C:\\D\\b (2)\\x.txt"),
                vec!["a-orig".to_string()]
            )]
        );
    }

    /// #2527: 降りた先の子が［両方残す］で別名（`x - コピー.txt`）に着地したら、次の `Z` の対象は
    /// その着地で、次の戻し先の名前は元の名前（`x.txt`）。展開した子が後段の作り直し
    /// （`rebuild_move_landings`）を通ることを固定する（配置のキーも着地へ付け替わる）。
    #[test]
    fn move_redo_descended_leaf_renamed_restores_original_name() {
        let landed = move_dir_dest().join("x - コピー.txt");
        let info = move_info(
            vec![(move_dir_src().join("x.txt"), landed.clone())],
            Vec::new(),
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move_dir_entry()),
            true,
            Some(info),
        );
        let done = &s.undo_stack[0];
        assert_eq!(
            move_items(done),
            vec![(move_dir_src().join("x.txt"), landed.clone())]
        );
        let (_, _, _, back_rel, back_names, _) = move_parts(done);
        assert_eq!(back_names.get(&landed).map(String::as_str), Some("x.txt"));
        assert_eq!(back_rel.get(&landed), Some(&vec!["a".to_string()]));
    }

    /// #2527: 降りて 1 件だけ運び、他の子はスキップした。スキップした子は実績に載らず展開されない
    /// ——記録は運んだ 1 件だけで、Redo には何も残らない（`S\a` を残すと次の `Y` が運び済みの
    /// 子を含めて投入前チェックで破棄される）。
    #[test]
    fn move_redo_descended_skipped_children_stay_out() {
        let info = move_redo_descended_info(&["x.txt"]);
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(move_dir_entry()),
            true,
            Some(info),
        );
        assert_eq!(
            move_items(&s.undo_stack[0]),
            vec![(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"))]
        );
        assert!(s.redo_stack.is_empty());
    }

    /// #2527: Undo も同型。戻し先 `S\a` に利用者が置いた物があり、シェルが無言で結合した
    /// （実績 `(D\a, S\a)`、`overwritten` に `D\a`）。Redo へ移すと次の `Y` が利用者の `S\a\v.txt`
    /// まで `D` へ運ぶ。`Opaque` を Redo へ積み、Undo には残さない。
    #[test]
    fn move_undo_merged_into_existing_source_is_not_redoable() {
        let info = move_info(
            vec![(move_dir_dest(), move_dir_src())],
            vec![move_dir_dest()],
        );
        for success in [true, false] {
            let mut s = UndoState::default();
            complete_history(
                &mut s,
                JobHistoryContext::Undo(move_dir_entry()),
                success,
                Some(info.clone()),
            );
            assert_eq!(s.redo_stack.len(), 1, "success={success}");
            assert!(is_move_opaque(&s.redo_stack[0]), "success={success}");
            assert!(s.undo_stack.is_empty(), "success={success}");
        }
    }

    /// #2527: Undo が降りた（戻し先の同名フォルダーへ子を運んだ）場合も展開する。子は
    /// `(S\a\x.txt, D\a\x.txt)` で、Redo へ積む。
    #[test]
    fn move_undo_descended_folder_expands_to_moved_children() {
        let info = move_info(
            vec![(move_dir_dest().join("x.txt"), move_dir_src().join("x.txt"))],
            Vec::new(),
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Undo(move_dir_entry()),
            true,
            Some(info),
        );
        assert!(s.undo_stack.is_empty());
        assert_eq!(
            move_items(&s.redo_stack[0]),
            vec![(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"))]
        );
    }

    /// #2527: 降りた Redo のタグの付け替えは、運んだ子の配下のものだけを Undo へ積む。降りた
    /// フォルダー自身（`S\a -> D\a`）とスキップした子（`skip.txt`）の付け替えは捨てる——当てると
    /// 利用者の既存フォルダー・ファイルにタグが付く。区切りは子ごと（1 件）。当てるタグ
    /// （`follow_tags` が使う `history_tag_changes`）も同じ。
    #[test]
    fn move_redo_descended_partitions_tags_to_children() {
        let moved =
            |from: PathBuf, to: PathBuf| moved_keys(from.to_str().unwrap(), to.to_str().unwrap());
        let x = moved(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt"));
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: vec![
                moved(move_dir_src(), move_dir_dest()),
                x.clone(),
                moved(
                    move_dir_src().join("skip.txt"),
                    move_dir_dest().join("skip.txt"),
                ),
            ],
            tag_spans: Some(vec![3]),
            ..move_dir_entry()
        };
        let info = move_redo_descended_info(&["x.txt"]);
        let applied = history_applied_tag_changes(&entry, false, true, Some(&info));
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let done = &s.undo_stack[0];
        assert_eq!(done.tag_changes, vec![x]);
        assert_eq!(done.tag_spans, Some(vec![1]));
        assert_eq!(applied, done.tag_changes);
    }

    /// `S\a -> D\a` の移動記録に、フォルダー自身と配下 `x.txt` の付け替えを 1 項目ぶん載せたもの。
    fn move_dir_entry_with_tags() -> (HistoryEntry, Vec<TagKeyChange>) {
        let moved =
            |from: PathBuf, to: PathBuf| moved_keys(from.to_str().unwrap(), to.to_str().unwrap());
        let changes = vec![
            moved(move_dir_src(), move_dir_dest()),
            moved(move_dir_src().join("x.txt"), move_dir_dest().join("x.txt")),
        ];
        let entry = HistoryEntry {
            meta: EntryMeta::default(),
            tag_changes: changes.clone(),
            tag_spans: Some(vec![2]),
            ..move_dir_entry()
        };
        (entry, changes)
    }

    /// #2527（セルフレビュー medium）: 結合した項目は記録に載せないが、中身は実際に運ばれている。
    /// 今回の完了では付け替えを当てる——当てないと、運んだ `x.txt` のタグがもう無い `S\a\x.txt` の
    /// キーに残る。記録（Undo に積んだ `Opaque`）には残さない。Undo 向きの結合も同じ。
    #[test]
    fn move_merged_item_tags_follow_the_moved_content() {
        let (entry, changes) = move_dir_entry_with_tags();
        let redo = move_info(
            vec![(move_dir_src(), move_dir_dest())],
            vec![move_dir_src()],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&redo)),
            changes
        );
        let mut s = UndoState::default();
        complete_history(
            &mut s,
            JobHistoryContext::Redo(entry.clone()),
            true,
            Some(redo),
        );
        assert!(s.undo_stack[0].tag_changes.is_empty());

        let undo = move_info(
            vec![(move_dir_dest(), move_dir_src())],
            vec![move_dir_dest()],
        );
        assert_eq!(
            history_applied_tag_changes(&entry, true, true, Some(&undo)),
            changes
        );
    }

    /// #2527: 結合した項目と普通に運べた項目が混ざっても、当てるのは両方のぶん（運べた項目は記録
    /// 経由、結合した項目は記録の外から）。区切りが整合しなければ結合した項目のぶんは当てない。
    #[test]
    fn move_merged_item_tags_are_applied_alongside_done_items() {
        let (mut entry, changes) = move_dir_entry_with_tags();
        let b = moved_keys("C:\\S\\b", "C:\\D\\b");
        let OperationRecord::Move { items, .. } = &mut entry.record else {
            panic!("Move が返るべき");
        };
        items.push((PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")));
        entry.tag_changes.push(b.clone());
        entry.tag_spans = Some(vec![2, 1]);
        let info = move_info(
            vec![
                (move_dir_src(), move_dir_dest()),
                (PathBuf::from("C:\\S\\b"), PathBuf::from("C:\\D\\b")),
            ],
            vec![move_dir_src()],
        );
        let mut want = vec![b.clone()];
        want.extend(changes);
        assert_eq!(
            history_applied_tag_changes(&entry, false, true, Some(&info)),
            want
        );
        entry.tag_spans = None;
        assert!(history_applied_tag_changes(&entry, false, true, Some(&info)).is_empty());
    }

    /// #2527（セルフレビュー medium）: 降りた Redo は子ごとに権限を調整し、調整前の控えを子の出所
    /// キーで実績に積む。展開した記録へ写さないと、次の `Z` で子の権限が戻らない。降りたフォルダー
    /// 自身の控え（記録側）と、展開しなかった子の控えは載せない。
    #[test]
    fn move_redo_descended_carries_the_children_acl_snapshots() {
        let snapshot = |p: PathBuf| crate::domain::acl::AclSnapshot {
            path: p,
            acl: Vec::new(),
            protected: true,
        };
        let mut entry = move_dir_entry();
        let OperationRecord::Move { acl_snapshots, .. } = &mut entry.record else {
            panic!("Move が返るべき");
        };
        acl_snapshots.push(snapshot(move_dir_src()));
        let mut info = move_redo_descended_info(&["x.txt"]);
        info.acl_snapshots = vec![
            snapshot(move_dir_src().join("x.txt")),
            snapshot(PathBuf::from("C:\\elsewhere\\z.txt")),
        ];
        let mut s = UndoState::default();
        complete_history(&mut s, JobHistoryContext::Redo(entry), true, Some(info));
        let OperationRecord::Move { acl_snapshots, .. } = &s.undo_stack[0].record else {
            panic!("Move が返るべき");
        };
        let paths: Vec<&PathBuf> = acl_snapshots.iter().map(|s| &s.path).collect();
        assert_eq!(paths, vec![&move_dir_src().join("x.txt")]);
    }

    // ─── #2366 リネームの Undo / Redo が FS へ運ぶ意図 ──────────────────────

    /// `perform_undo` / `perform_redo` で `record` を走らせ、FS の `rename_batch` が受け取った
    /// 意図を返す。単独リネームも `RenameJob` が `rename_batch` 1 件として走らせるので同じ
    /// 観測点で見える。
    fn intents_after(
        record: impl FnOnce(Arc<MockFileSystem>) -> OperationRecord,
        redo: bool,
    ) -> Vec<crate::domain::file_system::RenameIntent> {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // 投入前判定（`targets_present`）が対象の実在を見るので、記録に出てくるパスは置いておく。
        let fs = Arc::new(
            MockFileSystem::new(vec![
                "C:\\d\\dot.",
                "C:\\d\\dot._x",
                "C:\\d\\old1.txt",
                "C:\\d\\old2.txt",
                "C:\\d\\new1.txt",
                "C:\\d\\new2.txt",
            ])
            .shell_actionable(),
        );
        let record = record(fs.clone());
        if redo {
            state.ui.undo.redo_stack.push(record.into());
            UndoController::perform_redo(&mut state, window);
        } else {
            state.ui.undo.undo_stack.push(record.into());
            UndoController::perform_undo(&mut state, window);
        }
        crate::tests::wait::until(
            || !fs.rename_batch_intents().is_empty(),
            "リネームの Undo / Redo ジョブ",
        );
        fs.rename_batch_intents()
    }

    /// #2366: Undo の戻しは `RestoreName`（改名前に実在した名前。異常名でも弾かない）、
    /// Redo は `NewName`。`submit_reverse` に `NewName` を渡すと戻し先の検証で毎回失敗する。
    #[test]
    fn single_rename_undo_restores_and_redo_creates() {
        use crate::domain::file_system::RenameIntent;
        let record = |fs: Arc<MockFileSystem>| OperationRecord::Rename {
            fs,
            old_path: PathBuf::from("C:\\d\\dot."),
            old_name: "dot.".to_string(),
            new_path: PathBuf::from("C:\\d\\dot._x"),
            new_name: "dot._x".to_string(),
        };
        assert_eq!(
            intents_after(record, false),
            vec![RenameIntent::RestoreName]
        );
        assert_eq!(intents_after(record, true), vec![RenameIntent::NewName]);
    }

    /// #2366: 一括リネームも同じ（Undo は `RestoreName`、Redo は `NewName`）。
    #[test]
    fn batch_rename_undo_restores_and_redo_creates() {
        use crate::domain::file_system::RenameIntent;
        let record = |fs: Arc<MockFileSystem>| batch_rename_record(fs);
        assert_eq!(
            intents_after(record, false),
            vec![RenameIntent::RestoreName]
        );
        assert_eq!(intents_after(record, true), vec![RenameIntent::NewName]);
    }

    // ─── #703 perform_undo/perform_redo の in-flight ガード統合テスト ─────────────

    /// `perform_undo`/`perform_redo` を叩くための最小 `WindowState` を組む。
    /// `command_handler` テストの `TestSetup` を踏襲した重量級コンストラクタ。一時ファイルは
    /// config ストアの実体がテスト中に生存する必要があるため呼び出し側で保持する。
    pub(super) fn make_window_state() -> (WindowState, TempConfig) {
        use crate::domain::config::AppConfig;
        use crate::tests::mocks::{CapturingFileOperationNotifier, MockFactory};

        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let config = AppConfig::default();
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let registered_folder_manager =
            Arc::new(crate::application::registered_folder_manager::RegisteredFolderManager::new());
        let config_file = TempConfig::new();
        let config_store = config_file.shared();

        let state = WindowState::new(
            &config,
            fs.clone(),
            fs.clone(), // shell_fs
            None,       // sharepoint_fs
            history_manager,
            registered_folder_manager,
            config_store,
            Box::new(MockFactory),
            vec![], // providers
            Arc::new(crate::application::archive_encoding::ArchiveEncoding::default()),
            Arc::new(crate::application::archive_password::ArchivePassword::new()),
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            crate::domain::google_export::ExportFormatCell::default(),
            None, // onedrive_business_fs
            None, // onedrive_personal_fs
            None, // google_drive_fs
            None, // dropbox_fs
            None, // box_fs
        );
        (state, config_file)
    }

    #[test]
    fn perform_undo_is_noop_while_history_job_in_flight() {
        // in-flight な Undo ジョブがある間は、実行可能（Ready）なレコードが先頭にあっても
        // `perform_undo` はガードで即 return し、スタック/pending を一切変更しない（#561/#703）。
        // ガードの early-return を除去すると classify が Ready を返して undo_stack.pop() が走り、
        // 下の `undo_stack` 長の assert が失敗する（退行検出）。
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());

        // Ready 判定になるレコード（ローカル FS＋new_path 存在の Rename）を先頭へ。
        state
            .ui
            .undo
            .undo_stack
            .push(rename_rec(local_with(vec!["C:\\new.txt"])).into());
        // in-flight な Undo ジョブを pending に登録（ガードのトリガ）。
        state.ui.undo.pending.insert(
            JobId::from_raw(700),
            JobHistoryContext::Undo(opaque().into()),
        );

        UndoController::perform_undo(&mut state, window);

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "ガードで no-op のため undo_stack は pop されない"
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "新規ジョブは投入されず pending は in-flight ジョブ 1 件のまま"
        );
    }

    #[test]
    fn perform_redo_is_noop_while_history_job_in_flight() {
        // perform_undo と対称。in-flight な履歴ジョブがある間は `perform_redo` もガードで即 return し、
        // redo_stack/pending を変更しない（#561/#703）。ガード除去で redo_stack.pop() が走り失敗する。
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());

        // Ready 判定になるレコード（Redo は old_path を参照するため old_path 存在の Rename）。
        state
            .ui
            .undo
            .redo_stack
            .push(rename_rec(local_with(vec!["C:\\old.txt"])).into());
        // in-flight な Redo ジョブを pending に登録（ガードのトリガ）。
        state.ui.undo.pending.insert(
            JobId::from_raw(701),
            JobHistoryContext::Redo(opaque().into()),
        );

        UndoController::perform_redo(&mut state, window);

        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "ガードで no-op のため redo_stack は pop されない"
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "新規ジョブは投入されず pending は in-flight ジョブ 1 件のまま"
        );
    }

    /// #1427: 複製の Undo は生成物を**全件**ごみ箱へ送る。
    ///
    /// 1 件目だけ／最後の 1 件だけを消す形へ変えるとここが赤になる。単一複製の頃は `Create` の
    /// Undo が 1 件を消していたので、件数を数えていない実装でも緑になってしまう。
    #[test]
    fn undo_of_a_duplicate_deletes_every_created_item() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let created = ["C:\\dir\\a~1.txt", "C:\\dir\\b~1.txt"];
        let fs = Arc::new(MockFileSystem::new(created.to_vec()).shell_actionable());
        state.ui.undo.undo_stack.push(
            OperationRecord::Duplicate {
                fs: fs.clone(),
                items: vec![
                    DuplicateRecordItem {
                        item: dup_item("C:\\dir\\a.txt", "a~1.txt"),
                        created: PathBuf::from(created[0]),
                    },
                    DuplicateRecordItem {
                        item: dup_item("C:\\dir\\b.txt", "b~1.txt"),
                        created: PathBuf::from(created[1]),
                    },
                ],
            }
            .into(),
        );

        UndoController::perform_undo(&mut state, window);

        crate::tests::wait::until(
            || {
                fs.get_calls().iter().any(|c| {
                    matches!(
                        c,
                        crate::tests::mocks::file_system_mock::CallLog::DeleteItems(_)
                    )
                })
            },
            "複製の Undo による削除ジョブ",
        );
        let deleted = fs
            .get_calls()
            .into_iter()
            .find_map(|c| match c {
                crate::tests::mocks::file_system_mock::CallLog::DeleteItems(paths) => Some(paths),
                _ => None,
            })
            .expect("削除ジョブが投入されるべき");
        assert_eq!(
            deleted,
            created.iter().map(PathBuf::from).collect::<Vec<_>>(),
            "生成物を全件ごみ箱へ送ること"
        );
    }

    // ─── 属性/タイムスタンプ一括変更（#939）───────────────────────────────

    fn attr_item(path: &str, old: u32, new: u32) -> AttrChangeItem {
        AttrChangeItem {
            path: PathBuf::from(path),
            old_attributes: old,
            new_attributes: new,
        }
    }

    /// Undo/Redo は `old ^ new`（変えたビット）を mask にしてジョブを組む（#1464）。
    /// mask の外（例: 外部で後から付いた暗号化 E）を古い記録の値で上書きしないため。
    #[test]
    fn attr_undo_redo_entries_carry_changed_bits_as_mask() {
        const H: u32 = 0x2;
        const E: u32 = 0x4000;
        // 隠しを付けた操作（旧: 0 → 新: H）。
        let it = attr_item("C:\\a.txt", 0, H);
        assert_eq!(it.undo_entry(), (PathBuf::from("C:\\a.txt"), 0, H));
        assert_eq!(it.redo_entry(), (PathBuf::from("C:\\a.txt"), H, H));
        // E は触っていないので mask に入らない。
        assert_eq!(it.undo_entry().2 & E, 0);
        assert_eq!(it.redo_entry().2 & E, 0);
    }

    /// 属性は対象が空でなければ可逆。タイムスタンプ側（#1621）と**揃えない**のは意図的。
    ///
    /// 旧属性は必ず実測値（列挙の `dwFileAttributes`）で、`FILE_ATTRIBUTE_NORMAL`（0x80）が
    /// 立つため 0 にはならない（`local_filesystem::tests::enumerated_attributes_are_never_zero`）。
    /// そのうえ 0 を書き戻す Undo も「全属性クリア」という実変更で、日時側のような黙った no-op に
    /// ならない。だから「旧値が空か」を見る判定を足す余地が無い。
    #[test]
    fn set_attributes_undoable_only_when_nonempty() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        // 0x20 = FILE_ATTRIBUTE_ARCHIVE, 0x21 = + READONLY
        let nonempty = OperationRecord::SetAttributes {
            fs: fs.clone(),
            items: vec![attr_item("C:\\a.txt", 0x20, 0x21)],
        };
        assert!(nonempty.is_undoable());

        assert!(
            OperationRecord::SetAttributes {
                fs: fs.clone(),
                items: vec![attr_item("C:\\a.txt", 0, 0x21)],
            }
            .is_undoable(),
            "旧属性 0 も「全属性を落とす」実変更なので可逆のまま（日時側と揃えない）"
        );

        let empty = OperationRecord::SetAttributes { fs, items: vec![] };
        assert!(!empty.is_undoable());
    }

    fn ts(secs: u64) -> Option<std::time::SystemTime> {
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
    }

    fn ts_item(path: &str, old: FileTimestamps, new: FileTimestamps) -> TimestampChangeItem {
        TimestampChangeItem {
            path: PathBuf::from(path),
            name: path.to_string(),
            old,
            new,
        }
    }

    fn ts_record(items: Vec<TimestampChangeItem>) -> OperationRecord {
        OperationRecord::UpdateTimestamps {
            fs: Arc::new(MockFileSystem::new(vec![])),
            items,
        }
    }

    /// #1621: 可逆条件は「対象が空でない」だけでは足りず、**変更した種別の旧値がある**こと。
    ///
    /// 旧値の無い項目を可逆と見なすと、Undo は `update_timestamps(None, None, None)` ＝成功扱いの
    /// no-op になり、失敗もエラーも出ないまま履歴だけが 1 段進む（利用者には「取り消した」と見える）。
    /// 変更しなかった種別の旧値は要らない（ジョブが据え置くだけで戻すものが無い）。
    #[test]
    fn update_timestamps_undoable_only_when_changed_kinds_have_old_values() {
        let changed_modified = FileTimestamps {
            modified: ts(200),
            ..Default::default()
        };

        assert!(
            ts_record(vec![ts_item(
                "C:\\a.txt",
                FileTimestamps {
                    modified: ts(100),
                    ..Default::default()
                },
                changed_modified,
            )])
            .is_undoable(),
            "変更した種別の旧値があれば可逆（未変更の created/accessed が None でも構わない）"
        );

        assert!(
            !ts_record(vec![ts_item(
                "C:\\a.txt",
                FileTimestamps::default(),
                changed_modified,
            )])
            .is_undoable(),
            "旧値が無ければ不可（GD が modifiedTime を返さない項目の形）"
        );

        assert!(!ts_record(vec![]).is_undoable(), "対象が空なら不可（#939）");
    }

    /// #1621: 判定は 3 種それぞれに効く。1 種でも旧値が欠ければ可逆と見なさない。
    ///
    /// ローカル FS でも `read_timestamps` は「取得できない種別のみ `None`」を返す契約なので、
    /// 作成/アクセス日時だけが欠ける形は起こりうる。
    #[test]
    fn update_timestamps_old_value_is_required_for_each_kind() {
        let new = FileTimestamps {
            created: ts(10),
            modified: ts(20),
            accessed: ts(30),
        };
        let full_old = FileTimestamps {
            created: ts(1),
            modified: ts(2),
            accessed: ts(3),
        };
        let rec = |old| ts_record(vec![ts_item("C:\\a.txt", old, new)]);

        assert!(rec(full_old).is_undoable(), "3 種とも旧値があれば可逆");

        for (kind, old) in [
            (
                "created",
                FileTimestamps {
                    created: None,
                    ..full_old
                },
            ),
            (
                "modified",
                FileTimestamps {
                    modified: None,
                    ..full_old
                },
            ),
            (
                "accessed",
                FileTimestamps {
                    accessed: None,
                    ..full_old
                },
            ),
        ] {
            assert!(
                !rec(old).is_undoable(),
                "{kind} の旧値が欠けたら可逆と見なしてはならない"
            );
        }
    }

    /// #1621: 1 件でも旧値が欠けたら**操作ごと**不可。
    ///
    /// 欠けた項目だけ落として残りを戻すと、黙って一部を残す点で no-op と同じ不誠実になる。
    /// 記録自体は残るので厳密逆順は保たれ、`Z` は「取り消せません」と返す。
    #[test]
    fn update_timestamps_not_undoable_when_any_item_lacks_its_old_value() {
        let new = FileTimestamps {
            modified: ts(200),
            ..Default::default()
        };
        let with_old = FileTimestamps {
            modified: ts(100),
            ..Default::default()
        };

        assert!(
            ts_record(vec![
                ts_item("C:\\a.txt", with_old, new),
                ts_item("C:\\b.txt", with_old, new),
            ])
            .is_undoable(),
            "全項目に旧値があれば可逆"
        );

        assert!(
            !ts_record(vec![
                ts_item("C:\\a.txt", with_old, new),
                ts_item("C:\\b.txt", FileTimestamps::default(), new),
            ])
            .is_undoable(),
            "2 件中 1 件でも旧値が欠けたら操作ごと不可"
        );
    }

    #[test]
    fn bulk_change_target_paths_are_item_paths_both_directions() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1), attr_item("C:\\b.txt", 0, 2)],
        };
        let expected = vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")];
        for dir in [HistoryDirection::Undo, HistoryDirection::Redo] {
            let (_, paths) = target_paths(&rec, dir).expect("bulk change は対象パスを返す");
            assert_eq!(paths, expected);
        }
    }

    /// 失敗・キャンセルで終わった一括変更の実績。ジョブは適用できたパスを載せ、`clean` を偽で返す
    /// （`write_applied_subset`）。
    fn failed_info(paths: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            clean: false,
            ..applied_info(paths)
        }
    }

    /// 全件適用できたときの実績（`TransferUndoInfo`）。一括変更は `(path, path)` 対で運ぶ。
    fn applied_info(paths: &[&str]) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: paths
                .iter()
                .map(|p| (PathBuf::from(p), PathBuf::from(p)))
                .collect(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    #[test]
    fn set_attributes_lifecycle_forward_then_undo_then_redo() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1)],
        };
        let mut s = UndoState::default();

        // Forward 成功 → undo_stack へ昇格（Opaque ではなく実レコード）。
        let fwd = JobId::from_raw(940);
        s.pending
            .insert(fwd, JobHistoryContext::ForwardBulkChange(rec));
        s.apply_completion(fwd, true, Some(applied_info(&["C:\\a.txt"])), Vec::new());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(
            s.undo_stack.last().map(|e| &e.record),
            Some(OperationRecord::SetAttributes { .. })
        ));

        // Undo 成功 → redo_stack へ移動。
        let undo_id = JobId::from_raw(941);
        let popped = s.undo_stack.pop().unwrap();
        s.pending.insert(undo_id, JobHistoryContext::Undo(popped));
        s.apply_completion(undo_id, true, None, Vec::new());
        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);

        // Redo 成功 → undo_stack へ戻る。
        let redo_id = JobId::from_raw(942);
        let popped = s.redo_stack.pop().unwrap();
        s.pending.insert(redo_id, JobHistoryContext::Redo(popped));
        s.apply_completion(redo_id, true, None, Vec::new());
        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn bulk_change_records_only_applied_subset_on_partial_failure() {
        // 3 件投入し 2 件だけ適用できて失敗したケース。**失敗でも**適用済み 2 件だけを記録する。
        // 記録しないと部分変更が履歴に残らず次の Undo が 1 つ前の操作を取り消し、全件記録すると
        // 適用されなかった項目まで Redo で変更してしまう（#939）。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![
                attr_item("C:\\a.txt", 0, 1),
                attr_item("C:\\b.txt", 0, 1),
                attr_item("C:\\c.txt", 0, 1),
            ],
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(950);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(
            id,
            false,
            Some(applied_info(&["C:\\a.txt", "C:\\b.txt"])),
            Vec::new(),
        );

        assert_eq!(s.undo_stack.len(), 1, "失敗でも適用済み分は記録する");
        match s.undo_stack.last().map(|e| &e.record) {
            Some(OperationRecord::SetAttributes { items, .. }) => {
                let paths: Vec<&PathBuf> = items.iter().map(|i| &i.path).collect();
                assert_eq!(
                    paths,
                    vec![&PathBuf::from("C:\\a.txt"), &PathBuf::from("C:\\b.txt")],
                    "適用できた 2 件だけに絞られる"
                );
            }
            other => panic!("unexpected record: {}", other.is_some()),
        }
    }

    #[test]
    fn bulk_change_records_nothing_when_no_item_applied() {
        // 1 件も適用できていなければ実変更が無いので記録しない（古い Undo を塞がない）。
        let rec = ts_record(vec![ts_item(
            "C:\\a.txt",
            FileTimestamps {
                modified: ts(100),
                ..Default::default()
            },
            FileTimestamps {
                modified: ts(200),
                ..Default::default()
            },
        )]);
        let mut s = UndoState::default();
        let id = JobId::from_raw(951);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(id, false, Some(applied_info(&[])), Vec::new());

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn bulk_change_cancelled_keeps_applied_subset_undoable() {
        // 途中キャンセル（成功扱いでない完了）でも適用済み分は取り消せる（#939）。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = OperationRecord::SetAttributes {
            fs,
            items: vec![attr_item("C:\\a.txt", 0, 1), attr_item("C:\\b.txt", 0, 1)],
        };
        let mut s = UndoState::default();
        // 既存の redo 系列は新たな前向き変更で無効化される。
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(952);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));

        s.apply_completion(id, false, Some(applied_info(&["C:\\a.txt"])), Vec::new());

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty(), "実変更があったので redo は無効化");
    }

    /// 一括変更の記録が持つ項目のパス（`SetAttributes` / `UpdateTimestamps`）。
    fn bulk_change_paths(record: &OperationRecord) -> Vec<PathBuf> {
        match record {
            OperationRecord::SetAttributes { items, .. } => {
                items.iter().map(|i| i.path.clone()).collect()
            }
            OperationRecord::UpdateTimestamps { items, .. } => {
                items.iter().map(|i| i.path.clone()).collect()
            }
            OperationRecord::RotateImages { items, .. } => items.clone(),
            _ => panic!("一括変更の記録ではない"),
        }
    }

    /// a / b / c の 3 件を持つ属性・タイムスタンプの一括変更記録。
    fn bulk_change_records_abc() -> Vec<OperationRecord> {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = ["C:\\a.txt", "C:\\b.txt", "C:\\c.txt"];
        let old = FileTimestamps {
            modified: ts(100),
            ..Default::default()
        };
        let new = FileTimestamps {
            modified: ts(200),
            ..Default::default()
        };
        vec![
            OperationRecord::SetAttributes {
                fs,
                items: paths.iter().map(|p| attr_item(p, 0, 1)).collect(),
            },
            ts_record(paths.iter().map(|p| ts_item(p, old, new)).collect()),
            // 画像の回転（#2016）も同じ「適用できたパスの (p, p)」で分ける。
            OperationRecord::RotateImages {
                fs: Arc::new(MockFileSystem::new(vec![])),
                items: paths.iter().map(PathBuf::from).collect(),
                turn: crate::application::image_rotate::QuarterTurn::Clockwise,
            },
        ]
    }

    /// 画像の回転（#2016）の前向き: 回せた分だけに絞り、向きはそのまま持つ。1 件も回せなければ
    /// 積まない。落ちる条件: 無劣化で回せず触らなかった項目まで Undo で逆へ回す／向きを落とす。
    #[test]
    fn rotate_images_records_only_rotated_items_with_the_turn() {
        use crate::application::image_rotate::QuarterTurn;
        let rec = OperationRecord::RotateImages {
            fs: local_fs(),
            items: vec![PathBuf::from("C:\\a.jpg"), PathBuf::from("C:\\b.jpg")],
            turn: QuarterTurn::CounterClockwise,
        };
        let mut s = UndoState::default();
        let id = JobId::from_raw(2016);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec.clone()));
        s.apply_completion(id, true, Some(applied_info(&["C:\\b.jpg"])), Vec::new());
        match s.undo_stack.last().map(|e| &e.record) {
            Some(OperationRecord::RotateImages { items, turn, .. }) => {
                assert_eq!(items, &vec![PathBuf::from("C:\\b.jpg")]);
                assert_eq!(*turn, QuarterTurn::CounterClockwise);
            }
            _ => panic!("回転の記録が積まれていない"),
        }
        assert!(s.undo_stack[0].is_undoable());

        let mut s = UndoState::default();
        let id = JobId::from_raw(2017);
        s.pending
            .insert(id, JobHistoryContext::ForwardBulkChange(rec));
        s.apply_completion(id, true, Some(applied_info(&[])), Vec::new());
        assert!(s.undo_stack.is_empty(), "1 件も回せなければ積まない");
    }

    /// 回転の Undo / Redo は**成功で返っても**実績で分ける（セルフレビュー M1）。外部で向きの
    /// タグや形式が変わって回らなかった項目は失敗に数えられず、全体を移すと回っていない項目が
    /// 向こうの記録に載る。落ちる条件: 成功のときに `Whole` を返す。
    #[test]
    fn rotate_images_undo_redo_splits_even_on_success() {
        use crate::application::image_rotate::QuarterTurn;
        let entry = HistoryEntry::from(OperationRecord::RotateImages {
            fs: local_fs(),
            items: vec![PathBuf::from("C:\\a.jpg"), PathBuf::from("C:\\b.jpg")],
            turn: QuarterTurn::Clockwise,
        });
        let info = applied_info(&["C:\\a.jpg"]);
        for undo in [true, false] {
            let HistoryOutcome::Partial { done, rest } =
                split_history_outcome(&entry, undo, true, Some(&info))
            else {
                panic!("成功でも実績で分ける（undo = {undo}）");
            };
            assert_eq!(
                bulk_change_paths(&done.record),
                vec![PathBuf::from("C:\\a.jpg")]
            );
            assert_eq!(
                bulk_change_paths(&rest.record),
                vec![PathBuf::from("C:\\b.jpg")]
            );
        }
        let all = applied_info(&["C:\\a.jpg", "C:\\b.jpg"]);
        assert!(matches!(
            split_history_outcome(&entry, true, true, Some(&all)),
            HistoryOutcome::Whole
        ));
    }

    /// 書き戻しは実ファイルへの `ReplaceFileW` なので、ローカル FS の記録だけが可逆。
    #[test]
    fn rotate_images_undoable_only_locally_and_when_nonempty() {
        use crate::application::image_rotate::QuarterTurn;
        let rec = |fs, items: Vec<PathBuf>| OperationRecord::RotateImages {
            fs,
            items,
            turn: QuarterTurn::Clockwise,
        };
        assert!(rec(local_fs(), vec![PathBuf::from("C:\\a.jpg")]).is_undoable());
        assert!(!rec(local_fs(), vec![]).is_undoable());
        assert!(
            !rec(
                Arc::new(MockFileSystem::new(vec![])),
                vec![PathBuf::from("C:\\a.jpg")]
            )
            .is_undoable()
        );
    }

    #[test]
    fn bulk_change_undo_redo_partial_failure_splits_done_and_rest() {
        // #2675: 一括変更の Undo / Redo が b だけで失敗し a と c が適用できたら、a と c を向こう側、
        // b を元の側へ分ける。全体を元へ戻すと、動いた a と c がどの記録にも載らない。
        let info = failed_info(&["C:\\a.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            for undo in [true, false] {
                let entry = HistoryEntry::from(record.clone());
                let HistoryOutcome::Partial { done, rest } =
                    split_history_outcome(&entry, undo, false, Some(&info))
                else {
                    panic!("部分失敗は分ける（undo = {undo}）");
                };
                assert_eq!(
                    bulk_change_paths(&done.record),
                    vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")],
                    "適用できた a と c が向こう側（undo = {undo}）"
                );
                assert_eq!(
                    bulk_change_paths(&rest.record),
                    vec![PathBuf::from("C:\\b.txt")],
                    "失敗した b が元の側（undo = {undo}）"
                );
            }
        }
    }

    #[test]
    fn bulk_change_undo_redo_failure_with_none_or_all_done_is_unchanged_or_whole() {
        // 0 件は従来どおり記録全体を元へ（`Unchanged`）、全件は全体を向こうへ（`Whole`）。
        let none = failed_info(&[]);
        let all = failed_info(&["C:\\a.txt", "C:\\b.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            for undo in [true, false] {
                let entry = HistoryEntry::from(record.clone());
                assert!(
                    matches!(
                        split_history_outcome(&entry, undo, false, Some(&none)),
                        HistoryOutcome::Unchanged
                    ),
                    "0 件は Unchanged（undo = {undo}）"
                );
                assert!(
                    matches!(
                        split_history_outcome(&entry, undo, false, Some(&all)),
                        HistoryOutcome::Whole
                    ),
                    "全件は Whole（undo = {undo}）"
                );
            }
        }
    }

    #[test]
    fn bulk_change_partial_undo_redo_moves_done_across_stacks() {
        // #2675: Redo が一部だけ通ったら、やり直せた分が Undo スタックへ積まれ、次の `Z` が
        // 1 つ前の操作でなくそれを取り消す。Undo の一部成功も対称に、戻せた分が Redo へ。
        let info = failed_info(&["C:\\a.txt", "C:\\c.txt"]);
        for record in bulk_change_records_abc() {
            // Redo の部分成功。
            let mut s = UndoState::default();
            s.undo_stack.push(opaque().into()); // 一括変更より前の操作。
            let id = JobId::from_raw(2675);
            s.pending.insert(
                id,
                JobHistoryContext::Redo(HistoryEntry::from(record.clone())),
            );
            s.apply_completion(id, false, Some(info.clone()), Vec::new());
            assert_eq!(
                s.undo_stack.len(),
                2,
                "やり直せた分が Undo スタックの先頭へ"
            );
            assert_eq!(
                bulk_change_paths(&s.undo_stack[1].record),
                vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
            );
            assert_eq!(s.redo_stack.len(), 1);
            assert_eq!(
                bulk_change_paths(&s.redo_stack[0].record),
                vec![PathBuf::from("C:\\b.txt")]
            );

            // Undo の部分成功。
            let mut s = UndoState::default();
            let id = JobId::from_raw(2676);
            s.pending
                .insert(id, JobHistoryContext::Undo(HistoryEntry::from(record)));
            s.apply_completion(id, false, Some(info.clone()), Vec::new());
            assert_eq!(s.redo_stack.len(), 1, "戻せた分が Redo スタックへ");
            assert_eq!(
                bulk_change_paths(&s.redo_stack[0].record),
                vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
            );
            assert_eq!(
                s.undo_stack.len(),
                1,
                "戻せなかった分が Undo スタックに残る"
            );
            assert_eq!(
                bulk_change_paths(&s.undo_stack[0].record),
                vec![PathBuf::from("C:\\b.txt")]
            );
        }
    }

    // ─── #1079 新規ファイル作成（完了時にレコード確定） ──────────────────────

    fn pending_create(fs: Arc<dyn FileSystem>) -> PendingCreateFile {
        PendingCreateFile {
            fs,
            parent: PathBuf::from("C:\\dir"),
            base_name: "New File".to_string(),
        }
    }

    /// ジョブが載せた `(親ディレクトリ, 生成物の実パス)` の実績。
    fn created_info(created: &str) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(PathBuf::from("C:\\dir"), PathBuf::from(created))],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// 一意名の解決がワーカースレッドへ移っても、Undo は生成物を特定できること（#541 の要件）。
    /// 特定するのは合成パスではなく **FS が返した実パス**。
    #[test]
    fn create_file_record_uses_path_reported_by_job() {
        let rec = build_create_file_record(
            pending_create(local_fs()),
            Some(created_info("C:\\dir\\New File (2)")),
        );
        match &rec {
            OperationRecord::Create {
                created,
                name,
                kind,
                ..
            } => {
                assert_eq!(created, &PathBuf::from("C:\\dir\\New File (2)"));
                assert_eq!(name, "New File (2)", "Redo 用の名前は実パス由来");
                assert!(
                    matches!(kind, CreateKind::File { parent } if parent == &PathBuf::from("C:\\dir"))
                );
            }
            _ => panic!("Create が返るべき"),
        }
        assert!(rec.is_undoable(), "ローカル FS の生成は取り消せるべき");
    }

    /// id 系クラウド（Box/GD）では実パスが id になる。`dir.join(name)` で合成していた旧実装は
    /// `box://0\New File` という無効パスを記録していた（#774 / #1079）。
    #[test]
    fn create_file_record_keeps_id_based_path_intact() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = build_create_file_record(
            PendingCreateFile {
                fs,
                parent: PathBuf::from("box://0"),
                base_name: "New File".to_string(),
            },
            Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: vec![(PathBuf::from("box://0"), PathBuf::from("box://12345"))],
                clean: true,
                overwrote: false,
                overwritten: Vec::new(),
                move_source_retained: false,
                changed_any: false,
                deleted_paths: Vec::new(),
                deleted_src_fs: Vec::new(),
                acl_snapshots: Vec::new(),
                descended_placements: std::collections::HashMap::new(),
                descendant_items: Default::default(),
                retained_sources: Default::default(),
                item_src_fs: Vec::new(),
            }),
        );
        match &rec {
            OperationRecord::Create { created, .. } => {
                assert_eq!(created, &PathBuf::from("box://12345"));
            }
            _ => panic!("Create が返るべき"),
        }
    }

    /// 実績が取れなければ生成物を特定できないので `Opaque` にとどめる。**記録は落とさない**
    /// ——落とすと履歴に穴が空き、次の `Z` が 1 つ前の操作を取り消す。
    #[test]
    fn create_file_without_outcome_records_opaque() {
        let rec = build_create_file_record(pending_create(local_fs()), None);
        assert!(matches!(
            rec,
            OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::CREATE_FILE
            }
        ));
        assert!(!rec.is_undoable());
    }

    #[test]
    fn create_file_success_pushes_record_and_clears_redo() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque().into());
        let id = JobId::from_raw(1079);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardCreateFile(pending_create(local_fs())),
        );

        assert!(s.apply_completion(
            id,
            true,
            Some(created_info("C:\\dir\\New File")),
            Vec::new()
        ));

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty(), "前向き操作で redo 系列は無効化");
    }

    /// Redo（再作成）で別名になったら、レコードの `created` も追随すること（#1079）。
    ///
    /// Undo と Redo の間にユーザーが同名ファイルを作っていると、一意名の解決はジョブ側なので
    /// 生まれるのは `New File (2)`。追随しないと次の `Z` が**ユーザーのファイルの方**を
    /// ごみ箱へ送る。
    #[test]
    fn create_file_redo_follows_the_newly_resolved_name() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1081);
        let record = OperationRecord::Create {
            fs: local_fs(),
            created: PathBuf::from("C:\\dir\\New File"),
            name: "New File".to_string(),
            kind: CreateKind::File {
                parent: PathBuf::from("C:\\dir"),
            },
        };
        s.pending.insert(id, JobHistoryContext::Redo(record.into()));

        // 再作成では既存の "New File" を避けて "New File (2)" が生まれた。
        s.apply_completion(
            id,
            true,
            Some(created_info("C:\\dir\\New File (2)")),
            Vec::new(),
        );

        match &s.undo_stack[0].record {
            OperationRecord::Create { created, name, .. } => {
                assert_eq!(created, &PathBuf::from("C:\\dir\\New File (2)"));
                assert_eq!(name, "New File (2)");
            }
            _ => panic!("Create が返るべき"),
        }
    }

    /// 実績を載せない完了で Redo レコードを取り落とさないこと。`Opaque` へ落とすと、まだ
    /// 生きている Undo 対象が履歴から消える。
    #[test]
    fn create_file_redo_without_outcome_keeps_original_record() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1082);
        s.pending.insert(
            id,
            JobHistoryContext::Redo(
                OperationRecord::Create {
                    fs: local_fs(),
                    created: PathBuf::from("C:\\dir\\New File"),
                    name: "New File".to_string(),
                    kind: CreateKind::File {
                        parent: PathBuf::from("C:\\dir"),
                    },
                }
                .into(),
            ),
        );

        s.apply_completion(id, true, None, Vec::new());

        match &s.undo_stack[0].record {
            OperationRecord::Create { created, .. } => {
                assert_eq!(created, &PathBuf::from("C:\\dir\\New File"));
            }
            _ => panic!("元の Create が保たれるべき"),
        }
    }

    /// 作成に失敗したら生成物は無いので何も積まない（`Z` が存在しないパスを消しにいかない）。
    #[test]
    fn create_file_failure_records_nothing() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(1080);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardCreateFile(pending_create(local_fs())),
        );

        assert!(s.apply_completion(id, false, None, Vec::new()));

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    // ─── 仮想ごみ箱（#1434）───────────────────────────────────────────

    /// 退避の実績を載せた削除の完了通知。`virtual_trashed` は `(元パス, 退避先)`。
    fn virtual_delete_info(
        virtual_trashed: &[(&str, &str)],
        local: Arc<dyn FileSystem>,
    ) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trashed: virtual_trashed
                .iter()
                .map(|(s, t)| (PathBuf::from(s), PathBuf::from(t)))
                .collect(),
            virtual_trash_fs: Some(crate::application::job_manager::SourceFs(local)),
            trash_gone: Vec::new(),
            deleted_paths: virtual_trashed
                .iter()
                .map(|(s, _)| PathBuf::from(s))
                .collect(),
            clean: true,
            changed_any: true,
            ..Default::default()
        }
    }

    fn virtual_delete_record(
        fs: Arc<dyn FileSystem>,
        local: Arc<dyn FileSystem>,
        items: &[(&str, &str)],
    ) -> OperationRecord {
        OperationRecord::Delete {
            fs,
            paths: items.iter().map(|(s, _)| PathBuf::from(s)).collect(),
            names: items
                .iter()
                .map(|(s, _)| name_of(Path::new(s), String::new()))
                .collect(),
            trash_paths: Vec::new(),
            virtual_trash: Some(VirtualTrashRecord {
                local_fs: local,
                items: items
                    .iter()
                    .map(|(s, t)| (PathBuf::from(s), PathBuf::from(t)))
                    .collect(),
            }),
        }
    }

    /// ごみ箱能力の無い FS の削除でも、退避できた分は可逆な記録になり、記録は退避できた分へ
    /// 絞られる。退避の材料を捨てる（取り消せない）・投入した全件を載せる、で落ちる。
    #[test]
    fn build_delete_record_virtual_items_are_undoable_without_shell() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        assert!(remote.as_shell_actionable().is_none());
        let pd = PendingDelete {
            fs: Some(remote.clone()),
            paths: vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/locked.txt")],
            names: vec!["a.txt".into(), "locked.txt".into()],
        };
        let rec = build_delete_record(
            pd,
            Some(virtual_delete_info(
                &[("/r/a.txt", "C:\\vt\\e\\0\\a.txt")],
                local,
            )),
        );
        match &rec {
            OperationRecord::Delete {
                paths,
                names,
                trash_paths,
                virtual_trash: Some(v),
                ..
            } => {
                assert_eq!(paths, &vec![PathBuf::from("/r/a.txt")]);
                assert_eq!(names, &vec!["a.txt".to_string()]);
                assert!(trash_paths.is_empty());
                assert_eq!(
                    v.items,
                    vec![(
                        PathBuf::from("/r/a.txt"),
                        PathBuf::from("C:\\vt\\e\\0\\a.txt")
                    )]
                );
            }
            _ => panic!("退避の材料を持つ Delete になるべき"),
        }
        assert!(rec.is_undoable(), "ごみ箱能力が無くても退避分は戻せる");
    }

    /// 戻し転送で［スキップ］された項目（成功で返る）は Undo 側に残し、戻せた分だけを Redo 側へ
    /// 移す。全体を移す（残った項目が取り消せなくなる）で落ちる。
    #[test]
    fn virtual_delete_undo_splits_skipped_items_even_on_success() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let entry = history(virtual_delete_record(
            remote,
            local,
            &[
                ("/r/a.txt", "C:\\vt\\e\\0\\a.txt"),
                ("/r/b.txt", "C:\\vt\\e\\0\\b.txt"),
            ],
        ));
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("/r/a.txt"),
                PathBuf::from("C:\\vt\\e\\0\\a.txt"),
            )],
            changed_any: true,
            clean: true,
            ..Default::default()
        };
        let HistoryOutcome::Partial { done, rest } =
            split_history_outcome(&entry, true, true, Some(&info))
        else {
            panic!("戻せた分と残りに分かれるべき");
        };
        let paths_of = |e: &HistoryEntry| match &e.record {
            OperationRecord::Delete {
                paths,
                virtual_trash: Some(v),
                ..
            } => (paths.clone(), v.items.len()),
            _ => panic!("Delete のまま"),
        };
        assert_eq!(paths_of(&done), (vec![PathBuf::from("/r/a.txt")], 1));
        assert_eq!(paths_of(&rest), (vec![PathBuf::from("/r/b.txt")], 1));
    }

    /// 投入前の存在確認は**退避先**で行う（期限切れで掃除された退避単位の記録は破棄する）。
    /// 元の FS（リモート）で確かめる・確かめない、で落ちる。
    #[test]
    fn virtual_delete_undo_checks_the_trash_copy_on_the_local_fs() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let rec = virtual_delete_record(
            remote,
            local.clone(),
            &[("/r/a.txt", "C:\\vt\\e\\0\\a.txt")],
        );
        let (fs, paths) = target_paths(&rec, HistoryDirection::Undo).expect("確かめる対象");
        assert!(Arc::ptr_eq(fs, &local), "退避先の FS で確かめる");
        assert_eq!(paths, vec![PathBuf::from("C:\\vt\\e\\0\\a.txt")]);
        assert!(
            !targets_present(&rec, HistoryDirection::Undo),
            "退避先に無ければ不在"
        );
    }

    /// `Z` は退避先から元の場所へ戻すジョブを投入する。シェルの `restore_items` へ回す・
    /// 何も投入しない、で落ちる。
    #[test]
    fn undo_virtual_delete_dispatches_restore_virtual_trash() {
        let (mut state, _cfg) = make_window_state();
        let window = HWND(std::ptr::null_mut());
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("e").join("0").join("a.txt");
        std::fs::create_dir_all(trash.parent().unwrap()).unwrap();
        std::fs::write(&trash, b"hi").unwrap();
        let remote = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> =
            Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
        state.ui.undo.undo_stack.push(
            virtual_delete_record(
                remote.clone(),
                local,
                &[("/r/a.txt", trash.to_str().unwrap())],
            )
            .into(),
        );

        UndoController::perform_undo(&mut state, window);

        crate::tests::wait::until(
            || remote.get_write_data(Path::new("/r/a.txt")).is_some(),
            "退避先からの戻し",
        );
        assert_eq!(
            remote.get_write_data(Path::new("/r/a.txt")).as_deref(),
            Some(&b"hi"[..])
        );
        assert!(
            !remote.get_calls().iter().any(|c| matches!(
                c,
                crate::tests::mocks::file_system_mock::CallLog::RestoreItems(_)
            )),
            "シェルの復元へは回さない"
        );
    }

    /// 別名に着地した戻し（［両方残す］）は、やり直しの対象を**着地したパス**へ付け替えて
    /// Redo 側へ移す。元パス（利用者が残した既存物）のまま移す、で落ちる。
    #[test]
    fn virtual_delete_undo_relands_the_redo_target_on_a_renamed_restore() {
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let trash = PathBuf::from("C:/vt/e/0/a.txt");
        let entry = history(virtual_delete_record(
            remote,
            local,
            &[("/r/a.txt", trash.to_str().unwrap())],
        ));
        let info = TransferUndoInfo {
            items: vec![(PathBuf::from("/r/a~1.txt"), trash)],
            changed_any: true,
            clean: true,
            ..Default::default()
        };
        let HistoryOutcome::Rewritten { done } =
            split_history_outcome(&entry, true, true, Some(&info))
        else {
            panic!("付け替えた記録で Redo 側へ移るべき");
        };
        match &done.record {
            OperationRecord::Delete { paths, names, .. } => {
                assert_eq!(paths, &vec![PathBuf::from("/r/a~1.txt")]);
                assert_eq!(names, &vec!["a~1.txt".to_string()]);
            }
            _ => panic!("Delete のまま"),
        }
    }
}
