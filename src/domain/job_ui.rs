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
        }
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
        }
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

    /// 次の [`resolve`](Self::resolve) が delegate へ尋ねるか。
    ///
    /// 「すべて〜」が確定した後は尋ねないので、呼び出し側は
    /// [`ConflictInfo`] の**収集そのものを省ける**。収集は FS によっては往復
    /// （`get_item` / 子の列挙 / PROPFIND）になるため、尋ねないと分かっている項目のぶんまで
    /// 払うと、多数選択の一括コピーでそのまま無駄な往復の山になる。省くときは
    /// [`ConflictInfo::named`] を渡せばよい（結果は名前を見ずに決まる）。
    pub fn will_ask(&self) -> bool {
        !(self.skip_all || self.keep_both_all || self.overwrite_all)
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
        if self.skip_all {
            return ConflictResolution::Skip;
        }
        if self.keep_both_all {
            return ConflictResolution::KeepBoth;
        }
        if self.overwrite_all {
            return ConflictResolution::Overwrite;
        }
        match self.delegate.ask_overwrite(conflict, self.multiple) {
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
    fn will_ask_turns_off_once_an_all_choice_is_locked_in() {
        // 「すべて〜」が確定したら尋ねない＝比較材料を集める必要も無い。ここが常に true を
        // 返すと、100 件の一括コピーで 100 件ぶんの往復を無駄に払う。
        for all in [
            OverwriteChoice::OverwriteAll,
            OverwriteChoice::SkipAll,
            OverwriteChoice::KeepBothAll,
        ] {
            let d = delegate(all);
            let mut r = ConflictResolver::new(&d, true);
            assert!(r.will_ask(), "{all:?}: 1 件目は尋ねる");
            r.resolve(&info("a"));
            assert!(!r.will_ask(), "{all:?}: 2 件目以降は尋ねない");
        }
        // 単発の選択は状態を残さないので、次の項目でも尋ねる。
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        assert!(r.will_ask());
        // 事前承認済み（#940）は最初から尋ねない。
        assert!(!ConflictResolver::preapproved(&d).will_ask());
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

    #[test]
    fn noop_delegate_always_overwrites() {
        let d = NoopJobUiDelegate;
        assert_eq!(
            d.ask_overwrite(&info("a"), true),
            OverwriteChoice::Overwrite
        );
    }
}
