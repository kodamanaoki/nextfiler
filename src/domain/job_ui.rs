//! ジョブが UI へ委譲する操作（競合解決など）の抽象。
//!
//! ファイル操作ジョブはバックエンドのワーカースレッドで実行されるが、コピー/移動先に
//! 同名ファイルが存在したときの上書き確認だけは UI を伴う。`JobUiDelegate` でこの確認を
//! 委譲し、HWND 等の UI 依存を実装側（presentation の `Win32JobUiDelegate`）へ隔離する。
//! KIO の `AskUserActionInterface` / `JobUiDelegate` に相当する。

/// ユーザーが選択した上書き操作の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteChoice {
    Overwrite,
    OverwriteAll,
    Skip,
    SkipAll,
    /// 既存を残したまま、別名を付けてコピー/移動する（#801）。
    KeepBoth,
    /// 同上を以降の競合すべてに適用する。
    KeepBothAll,
    Cancel,
}

/// 「すべてに適用」状態を解決した後の、1 ファイルに対する競合解決結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Overwrite,
    Skip,
    /// 既存を残し、別名で書く。**新しい名前を決めるのは呼び出し側**——一意名の規則は
    /// `application::unique_name` が持ち、既存判定の手段（`exists` / `resolve_existing` /
    /// サーバーの `Overwrite: F`）は FS ごとに違うため、ここでは名前を運ばない。
    KeepBoth,
    Cancel,
}

/// 競合した項目の片側（コピー元またはコピー先）の比較材料（#801）。
///
/// どのフィールドも `Option` なのは、FS によって取れない値があるため（クラウドのフォルダー
/// サイズ、アーカイブ内の更新日時など）。取得できなかったフィールドは `None` のまま渡し、
/// ダイアログ側がその行を省く。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConflictSide {
    pub size: Option<u64>,
    pub modified: Option<std::time::SystemTime>,
    pub is_dir: bool,
}

impl ConflictSide {
    /// 取得済みの項目から比較材料を取り出す。
    ///
    /// 競合を検出する経路はどれも `FileItem` を手にしているので、抜き出し方はここに 1 本だけ
    /// 置く（層をまたいで同じ変換を書くと、片方だけ直したときに表示が食い違う）。
    pub fn of(item: &crate::domain::file_system::FileItem) -> Self {
        Self {
            // ディレクトリの `size` は FS によって 0 だったり未定義だったりで比較に使えない。
            size: (!item.is_dir()).then_some(item.size),
            modified: item.last_modified,
            is_dir: item.is_dir(),
        }
    }
}

/// 1 件の上書き競合について、ユーザーが判断するための材料一式（#801）。
///
/// 名前だけしか分からない経路（メタデータ取得に追加の往復が要るのに、その往復を張れない
/// FS）は [`ConflictInfo::named`] で作る。両側とも `ConflictSide::default()` になり、
/// ダイアログは従来どおり名前だけを見せる。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictInfo {
    /// これから書き込もうとしている名前（＝コピー元の名前）。
    ///
    /// **宛先にある実体の名前とは限らない。** 大小やアクセントを畳んで衝突を検出する FS
    /// （[`NameEquivalence`] が `Exact` でないもの）では、`Test.txt` を書こうとして
    /// `tèst.txt` に当たる、といったことが起きる。宛先側の実名は [`dest_name`] で取る。
    ///
    /// [`NameEquivalence`]: crate::domain::file_system::NameEquivalence
    /// [`dest_name`]: Self::dest_name
    pub name: String,
    /// 宛先に実在する項目の名前。畳んで検出したときだけ [`name`](Self::name) と食い違う。
    ///
    /// `None` は「取れなかった」——[`ConflictInfo::named`] の経路と、メタデータ取得に失敗した
    /// 経路。読むときは [`dest_name`](Self::dest_name) を通し、`name` へフォールバックする。
    pub dest_name: Option<String>,
    /// これから書き込もうとしている側。
    pub source: ConflictSide,
    /// 既に宛先にある側。
    pub dest: ConflictSide,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。ダイアログが「新しい」印を付ける判定に使う。
    ///
    /// **刻むのは [`ConflictResolver`] の 1 か所**（delegate へ尋ねる直前）。競合を検出する経路は
    /// FS ごとに散っており（クラウド・WebDAV・S3・FS 跨ぎ）、そこに設定は届いていない——
    /// 全経路へ運ぶより、どの経路も必ず通るリゾルバで刻むほうが取りこぼしが無い。
    ///
    /// 既定はここも設定の既定（2 秒）。刻まれなかった `ConflictInfo` は「設定を触っていない
    /// 利用者と同じ扱い」になるだけで、判定が壊れる向きには倒れない。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
}

impl ConflictInfo {
    /// 名前だけが分かっている競合。
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// 両側のメタデータまで揃っている競合。
    ///
    /// 宛先の実名は [`with_dest_name`](Self::with_dest_name) で足す。畳んで検出する FS では
    /// これを省くと、ダイアログが「消えるのはどれか」を言えなくなる（#1186）。
    pub fn new(name: impl Into<String>, source: ConflictSide, dest: ConflictSide) -> Self {
        Self {
            name: name.into(),
            dest_name: None,
            source,
            dest,
            timestamp_tolerance: Default::default(),
        }
    }

    /// 更新日時の許容差を刻む（#1485）。[`ConflictResolver`] が delegate へ尋ねる直前に呼ぶ。
    pub fn with_timestamp_tolerance(
        mut self,
        tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Self {
        self.timestamp_tolerance = tolerance;
        self
    }

    /// 宛先に実在する項目の名前を添える。
    ///
    /// 競合を検出した経路はどこも既存の `FileItem` を手にしているので、追加の往復は要らない。
    pub fn with_dest_name(mut self, name: impl Into<String>) -> Self {
        self.dest_name = Some(name.into());
        self
    }

    /// 宛先に実在する項目の名前。取れていなければ [`name`](Self::name) へ倒す。
    pub fn dest_name(&self) -> &str {
        self.dest_name.as_deref().unwrap_or(&self.name)
    }

    /// コピー元とコピー先で名前の表記が違うか（＝畳んで検出した競合か）。
    ///
    /// ダイアログはこれが真のときだけ両側へ実名を添える。偽のとき（普通の同名衝突）に
    /// 添えると、大多数の競合で見た目だけが冗長になる。
    pub fn names_differ(&self) -> bool {
        self.dest_name() != self.name
    }
}

/// 無人モードの既定動作（#1448）。衝突のたびに尋ねる代わりに、あらかじめ 1 つ選んでおく。
///
/// **「確認する」はここに無い**——`Option<UnattendedPolicy>` の `None` がそれで、無人モードを
/// 使わない現行挙動を表す。列挙に混ぜると「確認する」を選んだリゾルバでも
/// [`ConflictResolver::unattended`] が `Some` を返し、確認の抑止が要るかを読む側
/// （ローカル FS のフラグ写像）が毎回 1 段の分岐を書き足すことになる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnattendedPolicy {
    /// 常に上書きする。
    Overwrite,
    /// 常にスキップする（既存を残し、書かない）。
    Skip,
    /// 常に別名で書く（既存も残す）。
    KeepBoth,
    /// 出所のほうが新しければ上書きし、そうでなければスキップする。
    ///
    /// **判断材料（両側の更新日時）が揃わないときはスキップ**する。無人モードは尋ねられない
    /// ので、分からないほうへ倒すなら既存を壊さない側にするしかない。
    KeepNewer,
}

impl UnattendedPolicy {
    /// 設定の綴りから解く。**未設定・`"off"`・未知の綴りはすべて `None`＝確認する**。
    ///
    /// 未知の綴りを既定へ倒すのは他の設定（ACL・アイコン）と同じ。ここでの「既定」は
    /// 現行挙動＝確認する側で、誤記が無人の一括上書きに化けることはない。
    pub fn from_config_str(value: Option<&str>) -> Option<Self> {
        match value?.trim() {
            "overwrite" => Some(Self::Overwrite),
            "skip" => Some(Self::Skip),
            "keep-both" => Some(Self::KeepBoth),
            "newer" => Some(Self::KeepNewer),
            _ => None,
        }
    }

    /// 保存する綴り。[`from_config_str`](Self::from_config_str) と対にする。
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Overwrite => "overwrite",
            Self::Skip => "skip",
            Self::KeepBoth => "keep-both",
            Self::KeepNewer => "newer",
        }
    }

    /// 「確認する」（無人モードなし）を表す綴り。
    pub const OFF: &'static str = "off";

    /// 利用者へ並べて見せるときの並び（**単一ソース**）。先頭は `None`＝「確認する」＝
    /// 現行挙動で、以降は宣言順。
    ///
    /// 設定ダイアログの「無人モード」コンボ（#1448）と、宛先入力ダイアログの「衝突時」コンボ
    /// （#2017。その転送 1 回だけの方針）が同じこの並びを引く。`Option` を並べているのは、
    /// 「確認する」がこの列挙の値ではないから（`None` がそれ）。並びを 2 か所に持つと、
    /// 選択肢を 1 つ挟んだ瞬間に片方のラベルと保存値が入れ違う。
    ///
    /// **先頭が `None` であること**は、並びを入れ替えると設定を触っていない利用者のコピーが
    /// 黙って上書きを始めるため、テストで固定してある。
    pub const CHOICES: [Option<Self>; 5] = [
        None,
        Some(Self::Overwrite),
        Some(Self::Skip),
        Some(Self::KeepBoth),
        Some(Self::KeepNewer),
    ];
}

/// ジョブ（ワーカースレッド）が UI へ委譲する操作の抽象。
pub trait JobUiDelegate: Send + Sync {
    /// コピー/移動先に同名ファイルが存在するときの上書き選択を尋ねる。
    ///
    /// `multiple` が `true`（複数ファイル操作中）なら「以降に適用」付きで尋ねる。
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice;

    /// 暗号化された書庫のパスワードを尋ねる（#1397）。`None` は利用者の中断。
    ///
    /// `archive_name` は書庫のファイル名（パスではない）。`retry` は「直前に渡した鍵が
    /// 違っていた」で、真なら文言を入力し直しへ変える。
    ///
    /// 既定は**尋ねずに中断**。テスト用の委譲先や HWND 不在の経路が、実装を足すたびに
    /// 「勝手に何かを答える」側へ倒れないようにする（上書きの既定と違い、鍵は推測できない）。
    fn ask_archive_password(&self, _archive_name: &str, _retry: bool) -> Option<String> {
        None
    }
}

/// 何も尋ねず常に上書きする委譲先。テスト・ヘッドレス（HWND 不在）時に使う。
pub struct NoopJobUiDelegate;

impl JobUiDelegate for NoopJobUiDelegate {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        OverwriteChoice::Overwrite
    }
}

/// 競合解決の「すべてに適用」状態（`overwrite_all` / `skip_all`）を保持し、必要なときだけ
/// `JobUiDelegate` に尋ねるヘルパー。
///
/// コピー/移動ループから状態フラグの直書きを取り除くために使う。1 回の操作（複数ファイル）
/// につき 1 インスタンスを生成する。
pub struct ConflictResolver<'a> {
    delegate: &'a dyn JobUiDelegate,
    multiple: bool,
    overwrite_all: bool,
    skip_all: bool,
    /// 「以降も両方残す」（#801）。
    keep_both_all: bool,
    /// 1 度でも上書き（`Overwrite`）を解決したか。Undo 基盤（#560）が可逆性判定に使う
    /// （上書きが起きたコピー/移動は逆操作で既存を失うため Undo 対象にしない）。
    /// **`KeepBoth` では立てない**——既存を残すので逆操作で失うものが無い。
    overwrote: bool,
    /// 上書きの可否が**この操作を始める前に**ユーザーへ提示され、承認されているか（#940）。
    preapproved: bool,
    /// 無人モードの既定動作（#1448）。`None` は現行どおり delegate へ尋ねる。
    ///
    /// **リゾルバに持たせてある**のが要点。競合を解決する経路（クラウド・FS 跨ぎ・WebDAV・
    /// ローカルのネイティブ転送）はどれも既に `&mut ConflictResolver` を受け取っているので、
    /// FS の署名を 1 つも変えずに方針が全経路へ届く。
    unattended: Option<UnattendedPolicy>,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。delegate へ尋ねる直前に
    /// [`ConflictInfo`] へ刻み、ダイアログの「新しい」印がこれに従う。
    ///
    /// **無人モードの [`UnattendedPolicy::KeepNewer`] はこれを見ない**（[`keep_newer`] 参照）。
    timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
}

impl<'a> ConflictResolver<'a> {
    /// `delegate`: 上書き確認の委譲先。`multiple`: 複数ファイル操作なら `true`。
    pub fn new(delegate: &'a dyn JobUiDelegate, multiple: bool) -> Self {
        Self {
            delegate,
            multiple,
            overwrite_all: false,
            skip_all: false,
            keep_both_all: false,
            overwrote: false,
            preapproved: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
        }
    }

    /// 無人モード（#1448）のリゾルバ。衝突は `policy` で即座に解決し、delegate へは尋ねない。
    ///
    /// `multiple` を受け取るのは、方針を「確認する」へ戻す経路が無いから——このリゾルバは
    /// delegate を一度も呼ばないので `multiple` は使われないが、[`new`](Self::new) と同じ
    /// 引数で作れるほうが呼び出し側の分岐が 1 段浅くなる。
    pub fn with_unattended(
        delegate: &'a dyn JobUiDelegate,
        multiple: bool,
        policy: UnattendedPolicy,
    ) -> Self {
        Self {
            unattended: Some(policy),
            ..Self::new(delegate, multiple)
        }
    }

    /// 設定から解いた方針と許容差でリゾルバを作る。`policy` が `None` なら
    /// [`new`](Self::new) と同じ振る舞い。
    ///
    /// 「無人モードか否か」の分岐をここ 1 か所に閉じる——`CopyJob` と `MoveJob` で同じ
    /// `match` を書くと、片方だけ既定の向きを変えられる。`timestamp_tolerance`（#1485）も
    /// 同じ理由でここから配る。
    pub fn for_policy(
        delegate: &'a dyn JobUiDelegate,
        multiple: bool,
        policy: Option<UnattendedPolicy>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Self {
        let base = match policy {
            Some(policy) => Self::with_unattended(delegate, multiple, policy),
            None => Self::new(delegate, multiple),
        };
        Self {
            timestamp_tolerance,
            ..base
        }
    }

    /// 上書きを**事前承認済み**として解決するリゾルバ（フォルダー同期 #940）。
    ///
    /// 同期は「何を上書きするか」を一覧で見せて承認を得てから実行するので、実行中にもう一度
    /// 尋ねるのは二重確認になる。しかもプレビューに出した内容と実際に起きることの間に、
    /// ユーザーの追加判断という差が挟まってしまう（受け入れ基準「プレビュー＝実行内容」）。
    ///
    /// [`is_preapproved`](Self::is_preapproved) を FS 側が読み、OS のネイティブ確認 UI を
    /// 持つ FS（ローカル）もそれを抑止する。
    pub fn preapproved(delegate: &'a dyn JobUiDelegate) -> Self {
        Self {
            delegate,
            multiple: true,
            // delegate へ尋ねる経路も塞いでおく（クラウド FS はこちらを通る）。
            overwrite_all: true,
            skip_all: false,
            keep_both_all: false,
            overwrote: false,
            preapproved: true,
            // 事前承認は delegate へ尋ねないので、刻む先のダイアログが無い（#1485）。差分の
            // 判定は走査（`SyncScanJob`）が済ませており、そこには設定が届いている。
            timestamp_tolerance: Default::default(),
            // 同期は**尋ねずに上書きする**点で無人モードと似ているが、根拠が違う——
            // あちらは利用者が事前に一覧を承認した結果で、こちらは設定に書かれた既定。
            // ここへ `Overwrite` を入れると、同期がローカルのフラグ写像で無人モードと
            // 同じ枝を通り、`preapproved` を消しても緑のままになる。
            unattended: None,
        }
    }

    /// 無人モードの既定動作（#1448）。`None` は「衝突のたびに尋ねる」＝現行挙動。
    ///
    /// 自前の確認 UI を持たない FS（ローカルのネイティブ転送）が、シェルへ渡すフラグを
    /// 決めるために読む。
    pub fn unattended(&self) -> Option<UnattendedPolicy> {
        self.unattended
    }

    /// 上書きが事前承認済みか。ネイティブ転送を行う FS が、OS の上書き確認ダイアログを
    /// 出すかどうかの判断に使う。
    pub fn is_preapproved(&self) -> bool {
        self.preapproved
    }

    /// このリゾルバ経由で 1 度でも上書きが解決されたか（#560）。
    pub fn overwrote(&self) -> bool {
        self.overwrote
    }

    /// 次の [`resolve`](Self::resolve) が [`ConflictInfo`] の中身を要るか。
    ///
    /// 偽なら呼び出し側は**収集そのものを省ける**。収集は FS によっては往復
    /// （`get_item` / 子の列挙 / PROPFIND）になるため、要らないと分かっている項目のぶんまで
    /// 払うと、多数選択の一括コピーでそのまま無駄な往復の山になる。省くときは
    /// [`ConflictInfo::named`] を渡せばよい（結果は名前を見ずに決まる）。
    ///
    /// **「尋ねるか」ではない**（#1448）。無人モードの「新しい方を残す」は delegate へ
    /// 尋ねないが、両側の更新日時を比べるので材料は要る——`needs_conflict_info` という名前のまま
    /// `true` を返させると、読む側は「尋ねるのに無人？」と読めてしまうし、逆に「尋ねない＝
    /// 省いてよい」と畳むと比較材料が空になり、方針が黙って全件スキップへ倒れる。
    pub fn needs_conflict_info(&self) -> bool {
        match self.unattended {
            // 更新日時を比べるので材料が要る。
            Some(UnattendedPolicy::KeepNewer) => true,
            // 名前を見ずに答えが決まる。
            Some(_) => false,
            None => !(self.skip_all || self.keep_both_all || self.overwrite_all),
        }
    }

    /// 1 ファイル分の競合を解決する。
    ///
    /// 「すべて〜」が選択済みなら delegate には尋ねず、保持した状態から即座に解決する。
    pub fn resolve(&mut self, conflict: &ConflictInfo) -> ConflictResolution {
        let resolution = self.resolve_inner(conflict);
        if resolution == ConflictResolution::Overwrite {
            self.overwrote = true;
        }
        resolution
    }

    fn resolve_inner(&mut self, conflict: &ConflictInfo) -> ConflictResolution {
        // 無人モード（#1448）は「すべて〜」より先に見る。このリゾルバは delegate を一度も
        // 呼ばないので `skip_all` 等が立つことは無いが、順序を後ろにすると「立ちうる」と
        // 読める形になり、後から片方だけ触られる。
        if let Some(policy) = self.unattended {
            return match policy {
                UnattendedPolicy::Overwrite => ConflictResolution::Overwrite,
                UnattendedPolicy::Skip => ConflictResolution::Skip,
                UnattendedPolicy::KeepBoth => ConflictResolution::KeepBoth,
                UnattendedPolicy::KeepNewer => keep_newer(conflict),
            };
        }
        if self.skip_all {
            return ConflictResolution::Skip;
        }
        if self.keep_both_all {
            return ConflictResolution::KeepBoth;
        }
        if self.overwrite_all {
            return ConflictResolution::Overwrite;
        }
        // 許容差はここで刻む（#1485）。競合を作る側（FS 実装）に設定は届いていないので、
        // **どの経路も必ず通るこの 1 点**で足す。clone が起きるのは実際に尋ねる枝だけ。
        let conflict = conflict
            .clone()
            .with_timestamp_tolerance(self.timestamp_tolerance);
        match self.delegate.ask_overwrite(&conflict, self.multiple) {
            OverwriteChoice::Overwrite => ConflictResolution::Overwrite,
            OverwriteChoice::OverwriteAll => {
                self.overwrite_all = true;
                ConflictResolution::Overwrite
            }
            OverwriteChoice::Skip => ConflictResolution::Skip,
            OverwriteChoice::SkipAll => {
                self.skip_all = true;
                ConflictResolution::Skip
            }
            OverwriteChoice::KeepBoth => ConflictResolution::KeepBoth,
            OverwriteChoice::KeepBothAll => {
                self.keep_both_all = true;
                ConflictResolution::KeepBoth
            }
            OverwriteChoice::Cancel => ConflictResolution::Cancel,
        }
    }
}

/// 「新しい方を残す」（#1448）の 1 件ぶんの判定。
///
/// **出所が厳密に新しいときだけ上書き**する。同時刻は上書きしない——内容が同じとは限らないが、
/// 無人モードで尋ねられない以上、書き換えない側に倒すほうが失うものが無い。片方でも更新日時が
/// 取れない FS（アーカイブ内・一部のクラウド）でも同じ理由でスキップする。
///
/// # 許容差（#1485）を**見ない**理由
///
/// ローカルのネイティブ転送はこの方針をシェルの `FOFX_KEEPNEWERFILE` に預けており、許容差を
/// 渡す手段が無い（フラグは日時の比較そのものを OS がやる）。ここだけ緩めると、**同じ設定・
/// 同じ操作が宛先の種類で別物になる**——1 秒新しいファイルがローカルでは上書きされ、クラウドでは
/// スキップされる。`local_filesystem::transfer::expand_colliding_folders` がフォルダー衝突の
/// 粒度をわざわざ揃えているのと同じ理由で、ここは割らない。
///
/// 許容差が効くのは**表示側**（上書き確認ダイアログの「新しい」印）と比較・同期の判定で、
/// そこは NextFiler が自分で比べているので全 FS で同じ規則にできる。
fn keep_newer(conflict: &ConflictInfo) -> ConflictResolution {
    match (conflict.source.modified, conflict.dest.modified) {
        (Some(src), Some(dest)) if src > dest => ConflictResolution::Overwrite,
        _ => ConflictResolution::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 呼び出し回数を記録し、固定の choice を返すテスト用 delegate。
    struct CountingDelegate {
        choice: OverwriteChoice,
        calls: AtomicUsize,
    }

    impl JobUiDelegate for CountingDelegate {
        fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.choice
        }
    }

    /// テストの見通しのため、名前だけの競合を短く書くヘルパー。
    fn info(name: &str) -> ConflictInfo {
        ConflictInfo::named(name)
    }

    fn delegate(choice: OverwriteChoice) -> CountingDelegate {
        CountingDelegate {
            choice,
            calls: AtomicUsize::new(0),
        }
    }

    #[test]
    fn overwrite_all_skips_further_prompts() {
        let d = delegate(OverwriteChoice::OverwriteAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Overwrite);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "OverwriteAll 後は再度尋ねない"
        );
    }

    #[test]
    fn skip_all_skips_further_prompts() {
        let d = delegate(OverwriteChoice::SkipAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Skip);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Skip);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "SkipAll 後は再度尋ねない"
        );
    }

    #[test]
    fn single_choices_prompt_each_time() {
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, false);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Overwrite);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            2,
            "単発の Overwrite は毎回尋ねる"
        );
    }

    #[test]
    fn cancel_is_propagated() {
        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::new(&d, false);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Cancel);
    }

    #[test]
    fn overwrote_tracks_any_overwrite() {
        // 上書きを 1 度でも解決したら overwrote() は true（#560）。
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, false);
        assert!(!r.overwrote());
        r.resolve(&info("a"));
        assert!(r.overwrote());
    }

    #[test]
    fn overwrote_false_when_only_skip() {
        let d = delegate(OverwriteChoice::SkipAll);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        r.resolve(&info("b"));
        assert!(!r.overwrote(), "Skip のみなら上書きは発生していない");
    }

    #[test]
    fn keep_both_all_skips_further_prompts() {
        // 「以降に適用」は上書き/スキップと同じく KeepBoth にも効く（#801 受け入れ条件）。
        let d = delegate(OverwriteChoice::KeepBothAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::KeepBoth);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::KeepBoth);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "KeepBothAll 後は再度尋ねない"
        );
    }

    #[test]
    fn keep_both_prompts_each_time() {
        let d = delegate(OverwriteChoice::KeepBoth);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::KeepBoth);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::KeepBoth);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            2,
            "単発の KeepBoth は毎回尋ねる"
        );
    }

    #[test]
    fn keep_both_never_marks_an_overwrite() {
        // 既存を残して別名で書くので、逆操作で失うものが無い。ここを立ててしまうと
        // Undo 対象から外れる（#560）。
        let d = delegate(OverwriteChoice::KeepBothAll);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        r.resolve(&info("b"));
        assert!(!r.overwrote());
    }

    #[test]
    fn needs_conflict_info_turns_off_once_an_all_choice_is_locked_in() {
        // 「すべて〜」が確定したら尋ねない＝比較材料を集める必要も無い。ここが常に true を
        // 返すと、100 件の一括コピーで 100 件ぶんの往復を無駄に払う。
        for all in [
            OverwriteChoice::OverwriteAll,
            OverwriteChoice::SkipAll,
            OverwriteChoice::KeepBothAll,
        ] {
            let d = delegate(all);
            let mut r = ConflictResolver::new(&d, true);
            assert!(r.needs_conflict_info(), "{all:?}: 1 件目は尋ねる");
            r.resolve(&info("a"));
            assert!(!r.needs_conflict_info(), "{all:?}: 2 件目以降は尋ねない");
        }
        // 単発の選択は状態を残さないので、次の項目でも尋ねる。
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        assert!(r.needs_conflict_info());
        // 事前承認済み（#940）は最初から尋ねない。
        assert!(!ConflictResolver::preapproved(&d).needs_conflict_info());
    }

    #[test]
    fn conflict_info_carries_both_sides() {
        // 名前だけの経路は両側とも空（ダイアログはメタデータ行を省く）。
        let named = ConflictInfo::named("a.txt");
        assert_eq!(named.source, ConflictSide::default());
        assert_eq!(named.dest, ConflictSide::default());

        let source = ConflictSide {
            size: Some(10),
            modified: None,
            is_dir: false,
        };
        let dest = ConflictSide {
            size: Some(20),
            modified: None,
            is_dir: false,
        };
        let full = ConflictInfo::new("a.txt", source, dest);
        assert_eq!(full.name, "a.txt");
        assert_eq!(full.source.size, Some(10));
        assert_eq!(full.dest.size, Some(20));
    }

    #[test]
    fn the_dest_name_falls_back_to_the_source_name() {
        // 宛先の実名を取れなかった経路（`named` / メタデータ取得失敗）では、従来どおり
        // 1 つの名前で尋ねる。ここが空文字へ倒れると、ダイアログの見出しが名無しになる。
        assert_eq!(ConflictInfo::named("a.txt").dest_name(), "a.txt");
        assert!(!ConflictInfo::named("a.txt").names_differ());
        let info = ConflictInfo::new("a.txt", ConflictSide::default(), ConflictSide::default());
        assert_eq!(info.dest_name(), "a.txt");
        assert!(!info.names_differ());
    }

    #[test]
    fn a_folded_conflict_keeps_both_names() {
        // 大小・アクセントを畳んで検出した競合（#1186）。消えるのは宛先にある `tèst.txt` の
        // ほうなので、その実名が最後まで残ること。
        let info = ConflictInfo::new("Test.txt", ConflictSide::default(), ConflictSide::default())
            .with_dest_name("tèst.txt");
        assert_eq!(info.name, "Test.txt");
        assert_eq!(info.dest_name(), "tèst.txt");
        assert!(info.names_differ());
    }

    #[test]
    fn an_exact_match_is_not_reported_as_differing() {
        // 畳まずに一致した普通の衝突。実名を添えても「食い違い」にはならない
        // （ダイアログの見た目を変えない条件）。
        let info = ConflictInfo::new("a.txt", ConflictSide::default(), ConflictSide::default())
            .with_dest_name("a.txt");
        assert!(!info.names_differ());
    }

    #[test]
    fn preapproved_overwrites_without_asking() {
        // 事前承認済み（#940）は delegate へ一切尋ねない。尋ねると二重確認になり、
        // プレビューに出した内容と実際に起きることの間にユーザーの追加判断が挟まる。
        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::preapproved(&d);
        assert!(r.is_preapproved());
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Overwrite);
        assert_eq!(d.calls.load(Ordering::Relaxed), 0);
        assert!(r.overwrote());
    }

    #[test]
    fn plain_resolver_is_not_preapproved() {
        // 通常のコピー/移動は Explorer 準拠の確認を出す（#576）。既定で抑止してはならない。
        let d = delegate(OverwriteChoice::Overwrite);
        assert!(!ConflictResolver::new(&d, true).is_preapproved());
    }

    /// 更新日時つきの競合を組む（`KeepNewer` の判定用）。単位は秒。
    fn timed(src: Option<u64>, dest: Option<u64>) -> ConflictInfo {
        let at = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        ConflictInfo::new(
            "a.txt",
            ConflictSide {
                size: None,
                modified: src.map(at),
                is_dir: false,
            },
            ConflictSide {
                size: None,
                modified: dest.map(at),
                is_dir: false,
            },
        )
    }

    /// 無人モードは delegate へ**一度も**尋ねずに方針どおり答える（#1448）。
    ///
    /// delegate は `Cancel` を返すよう仕込んである——尋ねてしまえば結果が `Cancel` になるので、
    /// 「呼んでいない」と「方針どおりに答えた」の両方が同時に落ちる。
    #[test]
    fn an_unattended_policy_answers_without_asking() {
        for (policy, expected) in [
            (UnattendedPolicy::Overwrite, ConflictResolution::Overwrite),
            (UnattendedPolicy::Skip, ConflictResolution::Skip),
            (UnattendedPolicy::KeepBoth, ConflictResolution::KeepBoth),
        ] {
            let d = delegate(OverwriteChoice::Cancel);
            let mut r = ConflictResolver::with_unattended(&d, true, policy);
            assert_eq!(r.resolve(&info("a")), expected, "{policy:?}");
            assert_eq!(r.resolve(&info("b")), expected, "{policy:?}");
            assert_eq!(d.calls.load(Ordering::Relaxed), 0, "{policy:?}: 尋ねている");
        }
    }

    /// 「新しい方を残す」は出所が**厳密に新しいときだけ**上書きする（#1448）。
    ///
    /// 材料が欠けた側・同時刻をスキップへ倒すのは、無人モードでは尋ねられないから——
    /// 分からないときに上書きへ倒すと、宛先のほうが新しいファイルを黙って壊す。
    #[test]
    fn keep_newer_overwrites_only_a_strictly_newer_source() {
        let cases = [
            (
                Some(200),
                Some(100),
                ConflictResolution::Overwrite,
                "出所が新しい",
            ),
            (
                Some(100),
                Some(200),
                ConflictResolution::Skip,
                "宛先が新しい",
            ),
            (Some(100), Some(100), ConflictResolution::Skip, "同時刻"),
            (
                None,
                Some(100),
                ConflictResolution::Skip,
                "出所の日時が無い",
            ),
            (
                Some(100),
                None,
                ConflictResolution::Skip,
                "宛先の日時が無い",
            ),
            (None, None, ConflictResolution::Skip, "両側とも日時が無い"),
        ];
        for (src, dest, expected, label) in cases {
            let d = delegate(OverwriteChoice::Cancel);
            let mut r = ConflictResolver::with_unattended(&d, true, UnattendedPolicy::KeepNewer);
            assert_eq!(r.resolve(&timed(src, dest)), expected, "{label}");
            assert_eq!(d.calls.load(Ordering::Relaxed), 0, "{label}: 尋ねている");
        }
    }

    /// 「新しい方を残す」だけは比較材料が要る（#1448）。
    ///
    /// ここが他の方針と同じ `false` へ倒れると、FS 側が [`ConflictInfo::named`] を渡してきて
    /// 両側の更新日時が `None` になり、**方針が黙って全件スキップに化ける**。逆に全方針で
    /// `true` にすると、名前を見ずに答えが決まる 3 方針でも FS の往復を払う。
    #[test]
    fn only_keep_newer_needs_the_conflict_info() {
        let d = delegate(OverwriteChoice::Cancel);
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
        ] {
            assert!(
                !ConflictResolver::with_unattended(&d, true, policy).needs_conflict_info(),
                "{policy:?}"
            );
        }
        assert!(
            ConflictResolver::with_unattended(&d, true, UnattendedPolicy::KeepNewer)
                .needs_conflict_info()
        );
    }

    /// `overwrote()`（#560）は無人モードでも実際に上書きしたときだけ立つ。
    ///
    /// 立てすぎると Undo 対象から外れ、立て損ねると既存を失う操作が可逆として記録される。
    #[test]
    fn unattended_marks_an_overwrite_only_when_it_overwrites() {
        let d = delegate(OverwriteChoice::Cancel);

        let mut overwrite =
            ConflictResolver::with_unattended(&d, true, UnattendedPolicy::Overwrite);
        overwrite.resolve(&info("a"));
        assert!(overwrite.overwrote());

        for policy in [UnattendedPolicy::Skip, UnattendedPolicy::KeepBoth] {
            let mut r = ConflictResolver::with_unattended(&d, true, policy);
            r.resolve(&info("a"));
            assert!(!r.overwrote(), "{policy:?}");
        }

        let mut newer = ConflictResolver::with_unattended(&d, true, UnattendedPolicy::KeepNewer);
        newer.resolve(&timed(Some(100), Some(200)));
        assert!(
            !newer.overwrote(),
            "スキップした KeepNewer は上書きしていない"
        );
        newer.resolve(&timed(Some(200), Some(100)));
        assert!(newer.overwrote());
    }

    /// 無人モードは事前承認（#940）とは別物。取り違えると、フォルダー同期の二重確認抑止が
    /// 無人モードの設定で入れ替わる（同期は設定を読まない）。
    #[test]
    fn unattended_and_preapproved_are_separate_signals() {
        let d = delegate(OverwriteChoice::Cancel);

        let unattended = ConflictResolver::with_unattended(&d, true, UnattendedPolicy::Overwrite);
        assert_eq!(unattended.unattended(), Some(UnattendedPolicy::Overwrite));
        assert!(!unattended.is_preapproved(), "無人モードは事前承認ではない");

        let preapproved = ConflictResolver::preapproved(&d);
        assert!(preapproved.is_preapproved());
        assert_eq!(
            preapproved.unattended(),
            None,
            "事前承認は無人モードではない"
        );

        assert_eq!(ConflictResolver::new(&d, true).unattended(), None);
    }

    /// 設定から解く窓口。`None` を渡したときは [`new`](ConflictResolver::new) と同じ振る舞い
    /// （＝尋ねる）でなければならない。
    #[test]
    fn for_policy_falls_back_to_asking() {
        let d = delegate(OverwriteChoice::Overwrite);
        let mut ask = ConflictResolver::for_policy(&d, true, None, Default::default());
        assert_eq!(ask.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(d.calls.load(Ordering::Relaxed), 1, "尋ねていない");
        assert_eq!(ask.unattended(), None);

        let policy = ConflictResolver::for_policy(
            &d,
            true,
            Some(UnattendedPolicy::Skip),
            Default::default(),
        );
        assert_eq!(policy.unattended(), Some(UnattendedPolicy::Skip));
    }

    /// 更新日時の許容差はリゾルバが `ConflictInfo` へ刻んでからダイアログへ渡す（#1485）。
    ///
    /// 競合を作るのは FS 実装で、そこに設定は届いていない——**尋ねる直前の 1 点**で足す形が
    /// 崩れると、ダイアログの「新しい」印だけが設定を無視する。届いた値そのものを見るのは、
    /// 「新しい」印の出方を見るテストでは**刻み忘れと許容差 0 の設定が区別できない**ため。
    #[test]
    fn the_resolver_stamps_the_tolerance_onto_the_conflict_it_asks_about() {
        use crate::domain::timestamp_tolerance::TimestampTolerance;
        use std::sync::Mutex;

        struct Recording(Mutex<Vec<ConflictInfo>>);
        impl JobUiDelegate for Recording {
            fn ask_overwrite(&self, conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
                self.0.lock().unwrap().push(conflict.clone());
                OverwriteChoice::Skip
            }
        }

        let d = Recording(Mutex::new(Vec::new()));
        let tolerance = TimestampTolerance::from_secs(3600);
        let mut r = ConflictResolver::for_policy(&d, true, None, tolerance);
        // 競合そのものは既定の許容差を持って作られる（FS 実装は設定を知らない）。
        let raw = timed(Some(200), Some(100));
        assert_eq!(raw.timestamp_tolerance, TimestampTolerance::default());
        assert_eq!(r.resolve(&raw), ConflictResolution::Skip);

        let seen = d.0.lock().unwrap();
        assert_eq!(seen.len(), 1, "尋ねていない");
        assert_eq!(seen[0].timestamp_tolerance, tolerance, "刻まれていない");
        // 刻んだのは許容差だけで、比較材料は素通り。
        assert_eq!(seen[0].source, raw.source);
        assert_eq!(seen[0].dest, raw.dest);
        assert_eq!(seen[0].name, raw.name);
    }

    /// 「新しい方を残す」は許容差を**見ない**（#1485）。
    ///
    /// ローカル同士は `FOFX_KEEPNEWERFILE` に預けており日時を比べるのは Windows 側で、ここだけ
    /// 緩めると同じ設定・同じ操作が宛先の種類で別物になる。緩い許容差を渡しても 1 秒差で
    /// 上書きへ倒れることを固定する。
    #[test]
    fn keep_newer_ignores_the_timestamp_tolerance() {
        use crate::domain::timestamp_tolerance::TimestampTolerance;

        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::for_policy(
            &d,
            true,
            Some(UnattendedPolicy::KeepNewer),
            TimestampTolerance::from_secs(3600),
        );
        assert_eq!(
            r.resolve(&timed(Some(101), Some(100))),
            ConflictResolution::Overwrite,
            "1 秒新しいだけで上書きする（許容差に従っていない）"
        );
        assert_eq!(
            r.resolve(&timed(Some(100), Some(101))),
            ConflictResolution::Skip
        );
        assert_eq!(d.calls.load(Ordering::Relaxed), 0, "尋ねている");
    }

    /// 綴りと方針が 1 対 1 で往復する。保存側と読み側を別々に書くと、値を 1 つ足した瞬間に
    /// 「保存はできるが読めない」設定が生まれる。
    #[test]
    fn the_policy_spelling_round_trips() {
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert_eq!(
                UnattendedPolicy::from_config_str(Some(policy.as_config_str())),
                Some(policy),
                "{policy:?}"
            );
        }
    }

    /// **未設定・`"off"`・未知の綴りはすべて「確認する」へ倒れる**（#1448）。
    ///
    /// 設定ファイルは手で書けるので、打ち間違いが「知らないうちに上書きする」側へ倒れては
    /// いけない。大文字違いも未知の綴りとして扱う（`copy_acl` #1583 と同じ規約）。
    #[test]
    fn an_unreadable_spelling_falls_back_to_asking() {
        for value in [
            None,
            Some(UnattendedPolicy::OFF),
            Some("bogus"),
            Some("Overwrite"),
            Some("keep both"),
            Some(""),
        ] {
            assert_eq!(
                UnattendedPolicy::from_config_str(value),
                None,
                "{value:?} が方針として読まれている"
            );
        }
    }

    /// 並び（[`UnattendedPolicy::CHOICES`]）は**先頭が「確認する」で、方針を 1 つ残らず
    /// 含む**（#2017）。
    ///
    /// 先頭を固定するのは、設定パネルも宛先ダイアログも「範囲外は先頭へ倒す」規約で、先頭が
    /// 上書きへ変わると触っていない利用者のコピーが黙って既存を壊すため。網羅は `match` で
    /// 縛る——バリアントを足して並びへ足し忘れると、その方針は設定でもダイアログでも選べない
    /// のに `from_config_str` では読めるという穴になる。
    #[test]
    fn the_choice_list_starts_with_ask_and_covers_every_policy() {
        assert_eq!(UnattendedPolicy::CHOICES[0], None, "先頭は「確認する」");
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            // バリアントを足したらここが非網羅で落ちる。
            match policy {
                UnattendedPolicy::Overwrite
                | UnattendedPolicy::Skip
                | UnattendedPolicy::KeepBoth
                | UnattendedPolicy::KeepNewer => {}
            }
            assert!(
                UnattendedPolicy::CHOICES.contains(&Some(policy)),
                "{policy:?} が並びに無い"
            );
        }
        let distinct: std::collections::HashSet<_> = UnattendedPolicy::CHOICES
            .iter()
            .map(|c| c.map(UnattendedPolicy::as_config_str))
            .collect();
        assert_eq!(
            distinct.len(),
            UnattendedPolicy::CHOICES.len(),
            "並びに重複がある"
        );
    }

    #[test]
    fn noop_delegate_always_overwrites() {
        let d = NoopJobUiDelegate;
        assert_eq!(
            d.ask_overwrite(&info("a"), true),
            OverwriteChoice::Overwrite
        );
    }
}
