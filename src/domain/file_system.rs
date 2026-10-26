use super::archive_format::{CompressOptions, ExtractOptions};
use super::error::{AppError, ErrorDetail};
use super::google_export::GoogleNativeKind;
use super::virtual_path::{SearchQuery, VirtualPath};
use super::visibility_filter::VisibilityFilter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum FileType {
    File,
    Directory,
    Symlink,
    Archive,
    ParentDir,
    ShellNamespace,
    Unknown,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        matches!(self, FileType::Directory | FileType::ParentDir)
    }
}

/// [`FileType`] の 2 値（`File` / `Directory`）へ丸めると失われる、FS 固有の項目種別（#1873）。
///
/// **[`FileType`] に variant を足さない。** `FileType::` の参照は `src` だけで 766 か所あるが、
/// 種別で分岐する `match` はそのうち数本で、**大半は等値比較と
/// [`is_dir`](FileType::is_dir)**（実測 2026-08-26）。つまり variant を足しても
/// コンパイラは漏れを教えず、`matches!(file_type, FileType::File | FileType::Archive)`
/// のような既存の比較が**静かに false 側へ倒れる**——ブックマークは「ファイルとして扱うのが
/// 正しい」項目なので、それは退行にしかならない。細分はこの独立した軸へ載せ、
/// **知りたい 1 か所だけが見る**。
///
/// **[`FileType::Symlink`] も再利用しない。** あちらは「参照先を辿る前に止まるべき項目」という
/// 意味で読まれており（重複検索の走査除外・D&D 収集の除外）、そこへブックマークを混ぜると
/// #1858 で届くようにしたコピー・移動・削除が黙って対象外になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSubkind {
    /// 外部 URL を指すブックマーク（Box の `web_link`、#1858）。
    ///
    /// 中身はファイルの実体ではなく URL で、Box Web の経路も `/web_link/{id}` と別
    /// （#1859。取り違えると Box 内の 404 ページになる）。
    Bookmark,
    /// Drive 上でしか実体を持たない Google ネイティブ形式（#1874）。
    ///
    /// 中身はバイト列として存在せず、`?alt=media` は 403 を返す（#1868）。外へ運ぶには
    /// `export` で**別の形式へ変換する**しかなく、そのとき宛先には拡張子の付いた別の名前が
    /// できる。**その名前を決めるのはコピーを組み立てる側**（`copy_one_item` / D&D の記述子）
    /// なので、種別を一覧が運んでこないと決めようがない——`gdrive://{id}` は不透明 id で、
    /// 名前も mime も含まない。
    ///
    /// [`GoogleNativeKind`] を内側に持つのは、種別ごとに書き出す形式が違うため
    /// （ドキュメント→docx / スプレッドシート→xlsx / …）。**書き出せない**ネイティブ形式
    /// （フォーム・サイト等）はこの subkind を持たず、#1868 の診断へ落ちたままになる。
    GoogleNative(GoogleNativeKind),
}

/// 「この項目は変換して書き出す」と決まったときの、宛先の名前と要求する形式（#1874）。
///
/// [`ExportableFileSystem::export_plan`] だけが作る。**計画を作れる＝その FS が
/// [`open_export`](ExportableFileSystem::open_export) を実装している**、という対で読むこと
/// ——計画だけ返して開けない FS は、宛先の名前を変えてから失敗する形になる（#1846 で
/// 「宣言と実装が割れると黙って成功する」を見たのと同じ穴の裏返し）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPlan {
    /// 宛先に作る名前。元の名前に拡張子を足したもの（`メモ` → `メモ.docx`）。
    ///
    /// **衝突判定・別名採番・`create_file` はすべてこの名前で行う。** 元の名前で判定すると、
    /// 宛先に既に `メモ.docx` が在っても衝突として拾えず、上書きの確認を出さないまま
    /// 上書きしてしまう。
    pub file_name: String,
    /// 要求する形式（`export?mimeType=` の値）。
    pub mime_type: &'static str,
}

/// ファイルシステムが名前をどこまで同一視するか（#970 / #1162）。
///
/// [`FileSystem::name_equivalence`] が宣言し、名前やパスの同一性を判定する側
/// （一括リネームの衝突検出、クラウド転送の宛先衝突検出など）が [`key`](Self::key) /
/// [`name_key`](Self::name_key) で比較キーを作る。判定側が独自に小文字化すると FS の実態と
/// ずれるため、正規化はこの型に集約する。
///
/// **宣言は「区別しない」側へ倒しすぎないこと。** 実態より粗く畳むと、別物どうしが衝突と
/// 読まれて上書きの後始末が**無関係なファイルを消す**（[`RestCloudFileSystem`] の
/// `commit_replace` は「既存」を削除する）。逆に細かすぎる宣言は衝突の見落としで、行き着く先は
/// API の 409 エラー——実体は失われない。迷ったら細かい側が安全。
///
/// [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameEquivalence {
    /// 表記どおりに区別する（`sftp://` / `ftp://` / `webdav://` のサーバー側、Google Drive）。
    /// `readme.txt` と `README.TXT` は別々に共存できる。
    Exact,
    /// 大小を区別しない（Windows ローカル、OneDrive / SharePoint / Dropbox）。
    /// `readme.txt` と `README.TXT` は同一の名前を指す。
    IgnoreCase,
    /// 大小に加えて分音記号も区別しない（Box）。
    /// `Test.txt` と `tèst.txt` は同一フォルダーに共存できない。
    IgnoreCaseAndAccents,
}

impl NameEquivalence {
    /// 2 つの FS の規則を突き合わせ、**区別が細かいほう**を返す（フォルダー比較 / 同期）。
    ///
    /// 区別する FS（`sftp://` / `ftp://` / `webdav://`）では `README` と `readme` が別ファイルと
    /// して共存でき、畳んで索引を作ると片方が上書きで消えて残りが「欠落」に見えてしまう。
    /// 粗いほうへ倒すと実在する差分を取りこぼすため、常に細かい側を採る。
    pub fn stricter(self, other: Self) -> Self {
        if self.granularity() >= other.granularity() {
            self
        } else {
            other
        }
    }

    /// 区別の細かさ。大きいほど多くの名前を別物として扱う（[`stricter`](Self::stricter) 用）。
    fn granularity(self) -> u8 {
        match self {
            Self::Exact => 2,
            Self::IgnoreCase => 1,
            Self::IgnoreCaseAndAccents => 0,
        }
    }

    /// パスを同一性比較用のキーへ正規化する。
    ///
    /// 区切りを `/` に揃えてから [`name_key`](Self::name_key) と同じ規則で畳む。同じ集合を
    /// 作る側と引く側が別々に正規化するとキーがずれて既存パスを取りこぼすため、双方が必ずこの
    /// メソッドを通ること。
    ///
    /// **区切りを揃えるのは必須**: リモート FS（`sftp://` / `ftp://` / `webdav://`）のパスは
    /// `/` 区切りだが、`Path::join` は Windows の区切り `\` を挿入する
    /// （`/d/a.txt` の親へ `B.TXT` を足すと `/d\B.TXT`）。`Path` 同士の比較は区切りを同一視
    /// するので気づきにくいが、**文字列キーはこれで必ず食い違う**。揃えないと、リモート FS
    /// では既存ファイル衝突をどのキーでも引けない。
    pub fn key(self, path: &Path) -> String {
        self.name_key(&path.to_string_lossy().replace('\\', "/"))
    }

    /// **1 セグメントの実名**を同一性比較用のキーへ正規化する（#1153）。
    ///
    /// [`key`](Self::key) と違い区切りの正規化は行わない。名前の中の `/` `\` は
    /// （そもそも大半の FS が受け付けないが）区切りではなく実文字として扱う。
    pub fn name_key(self, name: &str) -> String {
        match self {
            Self::Exact => name.to_string(),
            Self::IgnoreCase => name.to_lowercase(),
            Self::IgnoreCaseAndAccents => strip_diacritics(name).to_lowercase(),
        }
    }
}

/// NFD 展開して結合分音記号（U+0300–U+036F）を落とす（#1162）。
///
/// **この 1 ブロックしか落とさないのは意図的。** ここは Box の「アクセント非区別」に追随する
/// ためのもので、`è` → `e`・`ă` → `a`（ピンイン声調も同じブロック）が対象。畳む範囲を広げると
/// 別物を衝突と読む危険が増し、上書きが無関係なファイルを消しうる（[`NameEquivalence`] の注記）。
///
/// 特に**日本語の濁点・半濁点は落とさない**: NFD で `が` は `か` + U+3099 になるが、U+3099 は
/// このブロックの外なので `か.txt` と `が.txt` は別名のまま残る。
fn strip_diacritics(s: &str) -> String {
    icu_normalizer::DecomposingNormalizer::new_nfd()
        .normalize(s)
        .chars()
        .filter(|c| !matches!(c, '\u{0300}'..='\u{036F}'))
        .collect()
}

/// `ProgressInfo` のバイト値が何を表すか（#904）。
///
/// 転送速度・残り時間を出せるかはこの区別で決まる。バーの割合表示だけならどれでも同じに
/// 見えるが、**`Ratio` を実バイトとして読むと「3 B/秒」のような無意味な速度になる**ため、
/// 進捗を出す側が必ず明示する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteProgressScope {
    /// ジョブ全体の総量／処理済み量。残り時間をそのまま算出できる。
    Job,
    /// 処理中の 1 項目分。ジョブが単一項目のときだけ残り時間を算出できる
    /// （複数項目では「残りの項目が何バイトあるか」を知る手段がない）。
    Item,
    /// バイトではない代用スケール（Graph サーバーサイドコピーの百分率など）。
    /// バーの割合表示にだけ使い、速度・残り時間には使わない。
    Ratio,
    /// 総量を算出中で、バイト値はまだ無い（両方 0）。フォルダーを含むローカル転送は
    /// 分母の確定に再帰走査が要り、それを待たずに転送を始めるため（#1234）。
    /// バーは動かせないが、**空欄のまま黙るのとは違う**ことを UI が示せるよう
    /// [`Item`](Self::Item) と区別する。走査が終われば [`Job`](Self::Job) へ、
    /// 諦めれば [`Item`](Self::Item) の 0 へ落ちる。
    Calculating,
    /// 運ぶ対象を集めている最中（降下・マスクの展開、`flatten_descend`）。バイト値は 0 で、
    /// `total_items` はそれまでに見つかった件数。展開がメタデータを 1 件ずつ読む（#2577）などで
    /// 長引いたときだけ送られ、UI はこれで進捗ダイアログを出す——処理件数が 0 のままでは
    /// ダイアログが出ず、キャンセルの手段も見えないため。
    Collecting,
    /// コピー後の検証段階（#1387）。バイト値は**検証段階の**ジョブ全体の総量／処理済み量
    /// （出所と宛先の両方を読むので、対象ファイルの合計の 2 倍）で、[`Job`](Self::Job) と同じく
    /// 残り時間を出せる。`Job` と分けるのは、UI が段階の切り替わり（操作名に「検証中」を添え、
    /// 速度の推定をやり直す）を知るため——コピー段階の値と同じ顔で届くと、総量が急に
    /// 変わった進捗として読まれる。
    Verify,
}

#[derive(Debug, Clone)]
pub struct ProgressInfo {
    pub total_items: usize,
    pub processed_items: usize,
    pub total_bytes: u64,
    pub processed_bytes: u64,
    pub current_item_name: String,
    /// `total_bytes` / `processed_bytes` の意味づけ（#904）。バイト進捗を持たない
    /// （両方 0 の）通知では [`ByteProgressScope::Item`] を入れておけばよい。
    pub byte_scope: ByteProgressScope,
}

/// 再帰列挙の起点から見た、その項目の所在フォルダー（#1303）。
///
/// # なぜセグメント列を正にするのか（#1645）
///
/// 表示だけなら区切りで連結した 1 本の文字列で足りるが、**階層再現コピーはこの値で宛先に
/// フォルダーを作る**ので、境界がどこだったかを後から復元できなければならない。連結した
/// 文字列を区切りで割り直す形は、**名前に区切りを含められる FS で壊れる**——Google Drive は
/// フォルダー名に `/` を置けるので、`2024/Q1` という 1 つのフォルダーが `2024` → `Q1` の
/// 2 段として作られ、しかも割った各片は実名として妥当なので検査でも気付けない。
///
/// そこで**セグメント列を正**とし、表示用の文字列はそこから導く。2 つを別々に持たせないのは、
/// 片方だけ更新される形を作らないため（#1727 の「対を数える」）。
///
/// # 割り戻せない頭を持つ「絶対所在」（#1772）
///
/// タグ集約（`tag://{id}`）のように**起点を持たない**一覧では、所在は絶対になる。その頭
/// ——ドライブルート `C:\`・サーバールート `sftp://alice@host:22/`・SharePoint のライブラリ
/// ルート——は区切りで割り戻せない。`://` は区切りの 2 連なので、割ると空セグメントが落ちて
/// `sftp:/host/…` に化ける。
///
/// そこで頭だけを [`root`](Self::root) として**セグメントの外**へ置き、名前の列はそのまま
/// 保つ。表示は `(root, segments)` から [`compose`] 1 か所で導くので、2 つが別々に更新される
/// 形（#1727 の「対を数える」）にはならない。
///
/// **`root` を持つ所在は表示専用**で、階層再現コピー（#1645）の配置には使わない
/// （[`placement_segments`] が明示的に落とす）。絶対所在を宛先の下へ再現しても意味が無い。
///
/// # 名前の列だけでは足りない場所がある（#1947）
///
/// セグメントは**名前の列**なので、Google Drive / Box の正規 URL が要求する `id:name` の対を
/// 表せない。フラット ID のクラウドを基点にした検索では、これが「行から祖先を復元できない」
/// という形で効いてくる——自動付与ルールの場所の限定（#1455）が基点でしか判定できず、
/// 基点より深い限定が一致しなくなる。
///
/// そこで**所在フォルダーそのものの正規ロケーション**を [`location`](Self::location) として
/// 併せて運ぶ。フォルダー単位で 1 つ作って `Arc` で共有するので、項目ごとの費用は増えない。
/// **表示にも階層再現（#1645）にも使わない**——あちらの材料は今までどおりセグメント列で、
/// ここは「この所在はどこか」を後段が正確に言えるようにするためだけの値である。
#[derive(Debug, Clone)]
pub struct RelativeLocation {
    /// 区切りで割り戻せない**表示専用の頭**（#1772）。`Some` なら絶対所在で、相対所在
    /// （検索結果）は `None`。
    root: Option<Arc<str>>,
    segments: Arc<[Arc<str>]>,
    /// [`root`](Self::root) と [`segments`](Self::segments) を区切りで連結した表示用の値。
    /// 「場所」列（#653）が 1 行ごとに組み直さずに済むよう保持する。
    display: Arc<str>,
    /// この所在フォルダーの**正規ロケーション**（#1947）。組めない場所では `None`。
    location: Option<Arc<VirtualPath>>,
    /// 組み立てに使った区切り文字（#1400）。[`under`](Self::under) が別の所在と連結して
    /// [`display`](Self::display) を組み直すときに要る。
    separator: char,
}

impl RelativeLocation {
    /// 起点から降りてきた**名前の列**から作る。空なら `None`（＝所在は起点そのもの）。
    ///
    /// 走査で階層を降りる列挙（[`SearchFileSystem`] / Box の祖先チェーン）はこちらを使う。
    /// 名前がそのまま届くので、区切りを含む名前でも境界を失わない。
    ///
    /// [`SearchFileSystem`]: crate::infrastructure::search_filesystem::SearchFileSystem
    pub fn new(segments: Vec<Arc<str>>, separator: char) -> Option<Self> {
        Self::build(None, segments, separator)
    }

    /// 起点を持たない一覧（タグ集約, #1772）の**絶対所在**を作る。
    ///
    /// `root` は区切りで割り戻せない頭（ドライブルート・サーバールート・ライブラリルート）。
    /// `segments` はその下の名前の列で、**空でもよい**——所在が `root` そのもの
    /// （ドライブ直下・サーバールート直下）のときに空になる。`root` が空文字なら
    /// [`new`](Self::new) と同じ相対所在になる。
    pub fn absolute(root: &str, segments: Vec<Arc<str>>, separator: char) -> Option<Self> {
        let root = (!root.is_empty()).then(|| Arc::from(root));
        Self::build(root, segments, separator)
    }

    /// 唯一の実体。`root` も `segments` も空なら `None`（＝所在なし）。
    fn build(root: Option<Arc<str>>, segments: Vec<Arc<str>>, separator: char) -> Option<Self> {
        if root.is_none() && segments.is_empty() {
            return None;
        }
        let display = compose(root.as_deref(), &segments, separator);
        Some(Self {
            root,
            segments: Arc::from(segments),
            display: Arc::from(display),
            location: None,
            separator,
        })
    }

    /// この所在の下へ 1 段降りた所在を作る（走査が階層を降りるときに使う）。
    ///
    /// `location` は**降りた先のフォルダー**の正規ロケーション（#1947）。引数で受け取るのは
    /// 導出が application 層（`child_location_of`）にあって domain から呼べないからだが、
    /// **既定値を置かずに毎回書かせる**意図もある——再帰の 1 段で黙って落ちると、そこから
    /// 下だけが所在を失い、深い階層でだけ場所の限定が外れる（#1947 そのもの）。導出できない
    /// 場所では `None` を渡す。親の `location` を引き継いではならない（1 段ずれる）。
    pub fn child(
        parent: Option<&Self>,
        name: &str,
        separator: char,
        location: Option<VirtualPath>,
    ) -> Option<Self> {
        let mut segments: Vec<Arc<str>> = parent.map(|p| p.segments.to_vec()).unwrap_or_default();
        segments.push(Arc::from(name));
        Some(Self::new(segments, separator)?.with_location(location))
    }

    /// この所在フォルダーの正規ロケーション（#1947）を載せる。
    ///
    /// [`child`](Self::child) 以外の producer（Box のサーバーサイド検索）はこちらを使う。
    /// 載せなければ `None` のままで、後段は今までどおり基点で代表する側へ倒れる。
    pub fn with_location(mut self, location: Option<VirtualPath>) -> Self {
        self.location = location.map(Arc::new);
        self
    }

    /// **区切りで連結済みの文字列**から作る。空（または区切りだけ）なら `None`。
    ///
    /// 使ってよいのは、**名前にその区切りを含められないと分かっている FS だけ**——サーバーが
    /// 返すパス（Dropbox の `path_display` / Graph の item path）由来の経路がこれに当たる。
    /// どちらの API も名前に `/` を許さないので、`/` で割るのは可逆である。名前に区切りを
    /// 置ける FS（Google Drive）でこれを使ってはならない。境界を復元できず、
    /// [`new`](Self::new) が防いでいる取り違えがそのまま戻る。
    pub fn from_joined(joined: &str, separator: char) -> Option<Self> {
        let segments: Vec<Arc<str>> = joined
            .split(separator)
            .filter(|s| !s.is_empty())
            .map(Arc::from)
            .collect();
        Self::new(segments, separator)
    }

    /// 所在を構成するフォルダー名の列（起点／[`root`](Self::root) に近い順）。
    ///
    /// 相対所在（`root` が `None`）では**空にならない**。絶対所在（#1772）では、所在が
    /// `root` そのものであるとき空になる。
    pub fn segments(&self) -> &[Arc<str>] {
        &self.segments
    }

    /// 区切りで割り戻せない頭（#1772）。`Some` なら**絶対所在**＝表示専用で、
    /// 階層再現（#1645）の配置には使わない。
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// 「場所」列（#653）へ出す表示用の値。
    pub fn display(&self) -> &str {
        &self.display
    }

    /// この所在フォルダーの**正規ロケーション**（#1947）。列挙が運べなかったなら `None`。
    ///
    /// 読むのは、行だけでは祖先を復元できない場所で「その項目がどこにあるか」を正確に
    /// 言う必要がある側——自動付与ルールの場所の限定を判定する
    /// [`scope_witness`](crate::application::navigator::scope_witness)。表示（`display`）と
    /// 階層再現（#1645）はこの値を見ない。
    pub fn location(&self) -> Option<&VirtualPath> {
        self.location.as_deref()
    }

    /// `prefix` の下にこの所在を連結する（複数フォルダー基点検索 #1400）。
    ///
    /// `prefix` は基点（`in:` の 1 要素）が検索の宛先から見てどこにあるかを表す所在、
    /// `self` はその基点を起点にした走査で得た所在。組んだ結果の segments は
    /// `prefix` のセグメント列に `self` のセグメント列を続けたもの。表示専用の頭
    /// （[`root`](Self::root)）は `prefix` のものを引き継ぐ——`self` は `prefix` を起点にした
    /// 走査で作られるため、絶対所在の頭を持つとしても `prefix` 側にしか無い。
    ///
    /// [`location`](Self::location) は `self` のものだけを使う。`self` が持たないときに
    /// `prefix`（起点フォルダー）の値へ落とすと、`self` の段数ぶん浅い所在を名乗ることになる
    /// ——[`child`](Self::child) が親の値を引き継がないのと同じ理由で、深い項目を場所の限定
    /// （#1455）の内側だと誤って言う。導出できなかったことは `None` のまま伝える。
    pub fn under(&self, prefix: &RelativeLocation) -> RelativeLocation {
        let mut segments: Vec<Arc<str>> = prefix.segments.to_vec();
        segments.extend(self.segments.iter().cloned());
        let separator = self.separator;
        let display = compose(prefix.root.as_deref(), &segments, separator);
        RelativeLocation {
            root: prefix.root.clone(),
            segments: Arc::from(segments),
            display: Arc::from(display),
            location: self.location.clone(),
            separator,
        }
    }
}

/// 表示用の値を `(root, segments)` から組む。**[`RelativeLocation::display`] を作る唯一の
/// 場所**（#1772）——ここが 2 か所に割れると、片方だけ直した時点で表示と実体がずれる。
///
/// `root` が既に区切りで終わっている（ドライブルート `C:\`・サーバールート `…:22/`）ときに
/// 区切りを二重に置かない。セグメントが無ければ `root` 単独になり、その末尾の区切りは落とす
/// ——「場所」列に出すのは `C:\` ではなく `C:`。
fn compose(root: Option<&str>, segments: &[Arc<str>], separator: char) -> String {
    let joined = segments
        .iter()
        .map(|s| s.as_ref())
        .collect::<Vec<_>>()
        .join(&separator.to_string());
    match root {
        None => joined,
        Some(root) if segments.is_empty() => root.trim_end_matches(separator).to_string(),
        Some(root) if root.ends_with(separator) => format!("{root}{joined}"),
        Some(root) => format!("{root}{separator}{joined}"),
    }
}

#[derive(Debug, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub file_type: FileType,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
    /// 作成日時（#1500）。**持たない FS は `None`**。
    ///
    /// 列挙で自然に得られる属性なので `FileItem` のフィールドとして持つ（方式 A。
    /// `docs/dev/development/columns_and_roles.md` の「FileItem メタデータの拡張方針」）。
    /// ローカル FS は `WIN32_FIND_DATAW.ftCreationTime` から**追加 I/O ゼロ**で埋め、シェル
    /// 名前空間は既に開いているプロパティストアの `PKEY_DateCreated` から埋める。クラウドは
    /// 既に投げている要求のフィールドを 1 つ増やすだけで埋まる（#1748。Graph は
    /// `createdDateTime`・Google Drive は `createdTime`・Box は `created_at`・WebDAV は
    /// `DAV:creationdate`）。
    ///
    /// `None` になるのは**概念を持たない FS**（S3・SFTP/FTP・書庫・Dropbox・合成項目）と、
    /// **値を持たない個々の項目**（WebDAV の任意プロパティを返さないサーバー等）。供給する/しない
    /// の一覧と理由は `docs/dev/development/filesystem_requirements.md` にある。
    pub created: Option<SystemTime>,
    /// **Win32 の `FILE_ATTRIBUTE_*` のビット集合**。持たない FS は 0 を入れる。
    ///
    /// FS 固有のフラグを生で載せてはならない。シェルの `SFGAO_*` は
    /// `SFGAO_CANMOVE == FILE_ATTRIBUTE_HIDDEN == 0x2` のように**ビット値が衝突する**ため、
    /// 生で載せると [`is_hidden`](Self::is_hidden) が誤判定してごみ箱の一覧が丸ごと消えた
    /// （#1564）。変換は各 FS 実装の責任。
    pub attributes: u32,
    /// `FILE_ATTRIBUTE_REPARSE_POINT` が立っているときだけ意味を持つ reparse tag。
    /// 持たない FS／不明は 0。ローカル FS は `WIN32_FIND_DATAW.dwReserved0` から追加 I/O
    /// ゼロで埋める（#1481）。
    pub reparse_tag: u32,
    /// **再帰列挙の起点から見た、この項目の所在フォルダー**（#1303）。
    ///
    /// 起点直下の項目と、起点＝表示フォルダーである通常の一覧では `None`。検索結果
    /// （`search://`）の「場所」列（#653）は
    /// [`RelativeLocation::display`] を表示し、階層再現コピー（#1645）は
    /// [`RelativeLocation::segments`] で宛先にフォルダーを作る。
    ///
    /// **所在を決めるのは列挙する側**という契約にしてある。項目の `path` から親を辿る
    /// 復元は、フラット id のクラウド FS（`gdrive://{id}` / `box://{id}`）では原理的に
    /// できない——id から親へ遡る手段が無い。走査は降りてきた道を知っているので、そこで
    /// 名前チェーンを組むほうが全 FS で同じ 1 本の経路になる。
    ///
    /// フォルダー単位で 1 本作って同じフォルダーの全項目で共有できるよう内部を `Arc` にして
    /// ある（大量ヒットでも確保がヒット件数でなくフォルダー数で済む）。
    pub relative_dir: Option<RelativeLocation>,
    /// [`file_type`](Self::file_type) の 2 値へ丸めると失われる種別（#1873）。**持たない FS は
    /// `None`**。
    ///
    /// 列挙の応答に最初から入っている属性なので `FileItem` のフィールドとして持つ（方式 A。
    /// `docs/dev/development/columns_and_roles.md` の「FileItem メタデータの拡張方針」）。
    /// 供給するのは今のところ Box だけで、`type == "web_link"` に
    /// [`ItemSubkind::Bookmark`] を載せる。
    ///
    /// **これが無いと presentation 側で種別を復元する手が無い。** パスコピー（#863）は `V`
    /// 押下から同期で走る UI スレッドの処理で、複数選択なら 1 件ごとに API 往復することに
    /// なるため、列挙のときに一緒に運ぶしかない（#1859 が実行経路だけ直せて
    /// パスコピーを直せなかったのがこの形）。
    pub subkind: Option<ItemSubkind>,
}

impl FileItem {
    pub fn new(
        name: String,
        path: PathBuf,
        file_type: FileType,
        size: u64,
        last_modified: Option<SystemTime>,
        attributes: u32,
    ) -> Self {
        Self {
            name,
            path,
            file_type,
            size,
            last_modified,
            created: None,
            attributes,
            reparse_tag: 0,
            relative_dir: None,
            subkind: None,
        }
    }

    /// 所在フォルダー [`relative_dir`](Self::relative_dir) を載せる（#1303）。再帰列挙
    /// （`SearchFileSystem` の走査）と、サーバーサイド検索を持つ FS だけが呼ぶ。
    /// `rel` は同じフォルダーの全項目で使い回す。
    pub fn with_relative_dir(mut self, rel: Option<RelativeLocation>) -> Self {
        self.relative_dir = rel;
        self
    }

    /// 作成日時 [`created`](Self::created) を載せる（#1500）。供給できる FS だけが呼ぶ。
    ///
    /// [`new`](Self::new) の引数にせず後付けのビルダーにしてあるのは、`FileItem::new` の
    /// 呼び出しが 240 か所あり、その大半（作成日時の概念を持たない FS・合成項目・テスト補助）が
    /// `None` を渡すだけになるため。**呼ばない = `None`** が既定で正しい。
    pub fn with_created(mut self, created: Option<SystemTime>) -> Self {
        self.created = created;
        self
    }

    /// reparse tag [`reparse_tag`](Self::reparse_tag) を載せる（#1481）。供給できる FS だけが呼ぶ。
    /// [`with_created`](Self::with_created) と同じく、呼ばない = 0（不明）が既定。
    pub fn with_reparse_tag(mut self, tag: u32) -> Self {
        self.reparse_tag = tag;
        self
    }

    /// 細分種別 [`subkind`](Self::subkind) を載せる（#1873）。表せる FS だけが呼ぶ。
    ///
    /// [`with_created`](Self::with_created) と同じく後付けのビルダーにしてあるのは、
    /// **呼ばない = `None`** が全 FS の既定として正しいため。`FileItem` を作り直す層
    /// （タグ集約ビュー）は、落とすとその一覧からのパスコピーだけが壊れるので明示的に運ぶ。
    pub fn with_subkind(mut self, subkind: Option<ItemSubkind>) -> Self {
        self.subkind = subkind;
        self
    }

    pub fn is_dir(&self) -> bool {
        self.file_type == FileType::Directory
    }

    /// 拡張子（先頭のドットを含まない。大文字小文字は元のまま）。持たなければ `None`。
    ///
    /// **判定は `path` ではなく [`name`](Self::name) から行う。** Google Drive / Box のような
    /// フラット ID の FS では `path` が `gdrive://{id}` / `box://{id}` という不透明な識別子で、
    /// 拡張子を持たない（あるいは ID に紛れ込んだ `.` を拡張子と誤読する）。実名は `name` にしか
    /// 無いため、拡張子で振る舞いを変える判定（拡張子別色分け #865・検索の `type=` フィルター #650）は
    /// すべてここを通す。
    ///
    /// 大文字小文字は畳まない。呼び出し側の照合方法（そのまま引く / 小文字化して引く）に委ねる
    /// ことで、行ごとに走る経路が無駄な確保を避けられるようにしてある。
    pub fn extension_str(&self) -> Option<&str> {
        std::path::Path::new(&self.name)
            .extension()
            .and_then(|e| e.to_str())
    }

    /// 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）か（#835）。ローカル FS とシェル名前空間
    /// （`ShellFileSystem`）が属性ビットを立て、クラウド/アーカイブは `attributes == 0` のため
    /// 常に false。`..`（`ParentDir`）は合成時にディレクトリ属性のみを持つため false。
    /// domain 層を windows crate へ依存させないため、定数値
    /// （`FILE_ATTRIBUTE_HIDDEN == 0x2`）を直接照合する。
    pub fn is_hidden(&self) -> bool {
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
        self.attributes & FILE_ATTRIBUTE_HIDDEN != 0
    }

    /// reparse point（ディレクトリジャンクション / シンボリックリンク / ボリュームマウント
    /// ポイント）か。
    ///
    /// `LocalFileSystem` はジャンクションも通常の `Directory` として返すため、再帰走査は
    /// これで弾かないと junction cycle（例: `C:\Users\...\Application Data`）に入って
    /// 終わらなくなる。`is_hidden` と同じ理由で定数値
    /// （`FILE_ATTRIBUTE_REPARSE_POINT == 0x400`）を直接照合する。
    ///
    /// **再帰走査が reparse を属性で「降りない／飛ばす」のは、Cloud Files（OneDrive / iCloud）と
    /// WOF を取りこぼさないことを確かめたうえでの判断である（#2397）。** ただし走査ごとに使う
    /// 判定は下の 3 分類のとおりで、子を運ぶ走査は透過 tag を飛ばさない
    /// [`Self::is_opaque_reparse_point`] で判定する（#2402）。本アプリのプロセス既定の
    /// プレースホルダー互換モードは `PHCM_DISGUISE_PLACEHOLDER` で、`list_directory`
    /// （`FindFirstFileW`）では次のように見える（2026-10-03 実測。Everything 経由の検索結果も同じ）。
    ///
    /// | 項目 | 既定モードの属性 | reparse |
    /// |---|---|---|
    /// | OneDrive のフォルダー（ピン留め含む） | `0x10` / `0x31` | 無し |
    /// | ハイドレート済みファイル | `0x20` | 無し |
    /// | 未ハイドレート（クラウドのみ）ファイル | `0x400020`（`RECALL_ON_DATA_ACCESS`） | 無し |
    /// | 常にこのデバイスに保持（ピン留め）ファイル | `0x180020` | 無し |
    /// | WOF 圧縮（`compact`）ファイル | `0x20` | 無し |
    /// | AppExecLink（`WindowsApps` の `*.exe`） | `0x420`・tag `0x8000001B` | 有り |
    ///
    /// Cloud Files（OneDrive / iCloud）と WOF は reparse に見えないので、ここで止めても中身は
    /// 落ちない。AppExecLink（0 バイトのスタブで、読むと 1920）は既定モードでも見えるが、
    /// 中身を読めないのでコピー系が飛ばすのは正しい（フォルダーサイズは数える。下の混合型）。
    /// pwsh / `fsutil` で `0x9000601A` が
    /// 見えるのは expose モードだからで、根拠にしない。expose へ切り替えるのは `sync_status.rs`
    /// の中だけで、それ以外のファイルへ広げないことを `tests/placeholder_mode_test.rs` が縛る。
    ///
    /// **Cloud Files 以外の名前代理でない tag は、既定モードでもそのまま見える（#2402）。**
    /// 既定モードで reparse を隠すのは cldflt の互換モードだけで、アプリの API は NTFS の
    /// 属性と tag を加工しない。tag を `FSCTL_SET_REPARSE_POINT` で合成して `list_directory` で
    /// 測った（2026-10-03。`\\localhost\C$` 越しの SMB でも、tag が EaSize に載って同じだった）。
    ///
    /// | tag | ファイル | フォルダー | 読む |
    /// |---|---|---|---|
    /// | 重複除去 `0x80000013`・DFS `0x8000000A`・DFSR・HSM・HSM2・SIS・StorageSync・WCI・ProjFS | `0x420`＋tag | `0x410`＋tag | 担当フィルターが無いと 1920 |
    /// | AF_UNIX `0x80000023`（実物のソケット） | `0x420`＋tag | — | 1920 |
    ///
    /// 本物の重複除去 / DFS はこの環境（Windows 11 Home）に無く未実測だが、フィルターも
    /// 隠さないことは外部の報告が裏付ける（hashdeep が Server 2012 の重複除去ファイルを
    /// `0x80000013` の reparse として飛ばした。Windows の SMB サーバーは DFS link の tag を
    /// EaSize に入れて返す）。そこで、**子をファイル・フォルダーを問わず飛ばす走査**
    /// （コピー・降下集約・同期・重複検索・D&D の収集）は、中身を透過的に読める tag
    /// （[`is_transparent_reparse_tag`]）を飛ばさない [`Self::is_opaque_reparse_point`] で判定する。
    ///
    /// **フォルダーへ降りるかだけを決める走査**（属性一括変更・表示プロパティ・エクスポート・
    /// 検索・タイムスタンプ転写・空フォルダー検索）と、起点の後始末の安全策は、この判定のまま
    /// でよい。透過 tag のうちフォルダーに付くのは Cloud Files だけで（重複除去・WOF はファイル
    /// 専用）、それは既定モードでは上の表のとおり reparse に見えないからである。
    ///
    /// **フォルダーサイズはこの 2 分類のどちらでもない混合型**（#2409）。フォルダーは
    /// [`Self::is_opaque_reparse_point`] で降りるかを決め、ファイルは名前代理だけを
    /// [`Self::is_link_reparse_point`] で飛ばす（数えるだけで中身を読まないので、AppExecLink 等も
    /// 0 バイトとして数えてよい）。
    pub fn is_reparse_point(&self) -> bool {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    /// 名前代理の reparse point（リンク。tag 不明を含む）か。フォルダーサイズがファイルを数えずに
    /// 飛ばす判定（#1481）。
    ///
    /// ジャンクション（0xA0000003）・シンボリックリンク（0xA000000C）・WSL（0xA000001D）等の
    /// 名前代理（`IsReparseTagNameSurrogate`: tag の bit 29）だけが対象。名前代理でない
    /// reparse point（クラウドのプレースホルダー 0x9000601A 等・WOF・重複除去・DFS 0x8000000A・
    /// AppExecLink 0x8000001B 等）はここでは false。
    /// tag が 0（不明。tag を持たない FS を
    /// 含む）は従来どおりリンクとみなす保守側に倒す。
    ///
    /// 使うのはフォルダーサイズの**ファイル**の判定だけ（数えるだけで中身を読まないので、
    /// AppExecLink を 0 バイトとして数えてよい）。フォルダーへ降りるかは、フォルダーサイズも
    /// [`Self::is_opaque_reparse_point`] で決める（#2409。DFS link へ降りると別の共有を数える）。
    ///
    /// ただし本アプリの既定モードでは Cloud Files と WOF はそもそも reparse に見えない
    /// （[`Self::is_reparse_point`] の表）。この判定と `is_reparse_point()` で結果が分かれるのは、
    /// 既定モードでも見える名前代理でない tag（実測で確かめたのは AppExecLink だけ）である。
    pub fn is_link_reparse_point(&self) -> bool {
        const NAME_SURROGATE: u32 = 0x2000_0000;
        self.is_reparse_point() && (self.reparse_tag == 0 || self.reparse_tag & NAME_SURROGATE != 0)
    }

    /// 再帰走査が**降りない／運ばない** reparse point か（#2402）。中身を透過的に読める tag
    /// （[`is_transparent_reparse_tag`]）以外のすべてで、[`Self::is_link_reparse_point`] を含む。
    ///
    /// 名前代理でない tag でも、DFS・HSM・AppExecLink・AF_UNIX・WSL の特殊ファイル・未知の
    /// tag はここで true（飛ばす側）。担当フィルターが無ければ読むと 1920 になり、DFS は別の
    /// 共有へのマウントに相当し、HSM は読むとテープやクラウドからの取り戻しが走る。tag が 0
    /// （不明。tag を持たない FS を含む）も保守側で true。
    pub fn is_opaque_reparse_point(&self) -> bool {
        self.is_reparse_point() && !is_transparent_reparse_tag(self.reparse_tag)
    }
}

/// 中身を透過的に読める（担当フィルターが実体として見せる）reparse tag か（#2402）。
///
/// 重複除去 `0x80000013`（ファイルの中身はチャンクストアから dedup.sys が組み立てる）・WOF
/// `0x80000017`（wof.sys はどの Windows にもある）・Cloud Files の 16 種
/// （`IO_REPARSE_TAG_CLOUD`〜`CLOUD_F` = `0x9000_X01A`）だけ。本アプリの既定モードでは
/// WOF と Cloud Files は reparse に見えない（[`FileItem::is_reparse_point`] の表）ので、
/// 実際に効くのは重複除去で、残り 2 つは expose へ切り替わったときの保険。
///
/// 足してよいのは、読めば実体の中身が返る tag だけ。重複除去と WOF は読む以上の副作用が無い。
/// Cloud Files は未ダウンロードのプレースホルダーを読むとクラウドから取り戻しが走るが、
/// 既定モードでは reparse に見えず、**走査は今も普通のファイルとして読んで取り戻している**
/// ので、expose になってもそれと同じ扱いに揃えるために入れてある。取り戻しの副作用がある
/// tag で入れてよいのはこの Cloud Files だけで、既定モードで reparse に見える HSM / Azure
/// File Sync は入れない（走査がテープやクラウドからの取り戻しを新たに起こす）。DFS
/// （`0x8000000A`。別の共有へ入る）も入れない。
///
/// 担当フィルターが無い環境の重複除去 tag（重複除去ボリュームを Windows 11 へ付け替えた等）は
/// 読むと 1920 になる。コピーではその子で失敗として止まる（以前は黙って Skipped だった）。
/// 黙って落とすより見える失敗を選んでいる。
pub fn is_transparent_reparse_tag(tag: u32) -> bool {
    const DEDUP: u32 = 0x8000_0013;
    const WOF: u32 = 0x8000_0017;
    // CLOUD〜CLOUD_F は bit 12〜15 だけが違う。
    const CLOUD_MASK: u32 = 0xFFFF_0FFF;
    const CLOUD: u32 = 0x9000_001A;
    tag == DEDUP || tag == WOF || tag & CLOUD_MASK == CLOUD
}

/// FS がタイムスタンプ変更をどこまで受け付けるか（#939）。
///
/// 一括タイムスタンプ変更ダイアログは、この能力で各日時フィールドの有効/無効を切り替える。
/// ローカルは 3 種すべて、Google Drive は更新日時のみ、その他クラウド/アーカイブは非対応。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampSupport {
    /// タイムスタンプ変更に非対応（該当フィールドはすべて無効化）。
    None,
    /// 更新日時（modified）のみ変更可能。作成/アクセス日時は無効化。
    ModifiedOnly,
    /// 作成/更新/アクセスの 3 種すべて変更可能。
    All,
}

/// ファイルの 3 種タイムスタンプ（#939）。
///
/// `FileItem` は列挙で得られる `last_modified` / `created`（#1500）しか持たないため、
/// アクセス日時を含む全種を取得する用途（ダイアログの初期値・Undo の旧値捕捉）に使う。
/// 取得できない種別は `None`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileTimestamps {
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

impl FileTimestamps {
    /// 値を持つ種別の集合。絶対指定では「新しい値がある種別」＝「変更する種別」なので、
    /// [`TimestampKinds`] を要求する側へはここから渡す（判定を呼び出し側で書き直さない）。
    pub fn kinds(&self) -> TimestampKinds {
        TimestampKinds {
            created: self.created.is_some(),
            modified: self.modified.is_some(),
            accessed: self.accessed.is_some(),
        }
    }
}

/// **どの日時を変更するか**の集合（#1465）。
///
/// [`FileTimestamps`] の `Option` は「入れる値」なので、値が決まる前——相対シフトのように
/// 項目ごとに新日時が変わる指定——では変更対象を表せない。「変えるかどうか」と「何を入れるか」
/// を別の型に分けておくと、旧日時の捕捉（Undo 用）のように**どちらのモードでも同じ**処理が
/// 1 つで済む。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimestampKinds {
    pub created: bool,
    pub modified: bool,
    pub accessed: bool,
}

impl TimestampKinds {
    /// 1 つでも変更する種別があるか。1 つも無ければ操作そのものが no-op になる。
    pub fn any(&self) -> bool {
        self.created || self.modified || self.accessed
    }
}

/// 列挙された項目のバッチ受け取り先。
///
/// `list_directory` は走査を進めながら、得られた項目を 1 回以上の
/// `push_batch` 呼び出しに分けて渡す。実装は呼ばれるたびに追記する。
/// 全件を 1 つの `Vec` で受け取りたい呼び出し側は [`collect_directory`] を使う。
pub trait ListingSink {
    fn push_batch(&mut self, items: Vec<FileItem>);

    /// この列挙の表示の規則（#2338）。再帰する列挙（検索・平坦化）は、これが落とす
    /// フォルダーの配下へ降りない——行を落とすだけでは、隠しフォルダーの中身が一覧に出る。
    /// 規則を持たない受け取り先（既定）は `None`＝降下を絞らない。
    fn visibility(&self) -> Option<&VisibilityFilter> {
        None
    }
}

/// 受け取った項目をすべて 1 つの `Vec` に蓄積する [`ListingSink`]。
/// [`collect_directory`] の内部実装に使う。
#[derive(Default)]
pub struct VecSink {
    pub items: Vec<FileItem>,
}

impl ListingSink for VecSink {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        self.items.extend(items);
    }
}

/// `list_directory` をストリーミングではなく従来どおり全件 `Vec` で受け取るヘルパー。
/// 内部で [`VecSink`] を使い、キャンセルトークンは渡さない。
pub fn collect_directory(fs: &dyn FileSystem, path: &Path) -> Result<Vec<FileItem>, AppError> {
    let mut sink = VecSink::default();
    fs.list_directory(path, &mut sink, None)?;
    Ok(sink.items)
}

/// 委譲ラッパー（[`FileSystem::delegation_base`]）を剥がす段数の上限。
///
/// 実際の入れ子は 1 段（`search://` の基底が実 FS）で、手打ちの `search://search://…` でも
/// せいぜい数段。自分自身を基底として返す実装を書いてしまっても回り続けないよう蓋をする。
const MAX_DELEGATION_DEPTH: usize = 8;

/// 同一性判定で実際に見る FS ＝ [`FileSystem::delegation_base`] を辿り切った先（#1763）。
///
/// 上限に当たったら**辿り切れていない**ので、返す値は「基底」ではなく途中のラッパーになる
/// ＝ 同一性の答えが黙って狂う。実装の誤り（循環する `delegation_base`）でしか起きないため、
/// リリースでは打ち切って進みつつ、デバッグでは落として気付けるようにする。
fn identity_base(fs: &dyn FileSystem) -> &dyn FileSystem {
    let mut current = fs;
    for _ in 0..MAX_DELEGATION_DEPTH {
        match current.delegation_base() {
            Some(base) => current = base,
            None => return current,
        }
    }
    debug_assert!(
        false,
        "delegation_base が {MAX_DELEGATION_DEPTH} 段で終わらない（循環している疑い）"
    );
    current
}

/// 並列実行の可否を決める資源キー（#1475）。
///
/// キーが交わらないジョブどうしは並走できる（並走させるかどうかの判断は `JobManager` の
/// ディスパッチャの仕事）。ここが決めるのは「どのキーになるか」だけ。
///
/// **この型は比較器を持たない。** `PartialEq` / `Hash` を derive していないので、素の等値
/// 比較には使えない。文字列で表すキー（[`Volume`](Self::Volume) / [`Share`](Self::Share)）は
/// 大文字小文字を区別せずに比べる契約（`\\SERVER\Share` と `\\server\share` は同じ共有）で、
/// 比較器（ordinal な大小無視比較）は `JobManager` 側（application 層）が
/// `infrastructure::path_identity::same_wide` で持つ。素の `Vec<u16>` の等値で比べる形にすると、
/// 綴りの大小だけが違う別名を誤って別キーと判定し、同一デバイスへの同時書き込みが起きる。
#[derive(Clone)]
pub enum ResourceKey {
    /// ローカルボリューム。`\\?\Volume{GUID}\` 形式の UTF-16 列（NUL 終端なし）。
    Volume(Vec<u16>),
    /// ネットワーク共有。`\\server\share` 形式の UTF-16 列（NUL 終端なし）。サーバー名だけでは
    /// 共有ごとの帯域を区別できず、フルパスでは同じ共有が割れるため、この粒度で持つ。
    Share(Vec<u16>),
    /// FS インスタンス（＝アカウント）そのものがキー。クラウド / 接続型 FS の既定
    /// （[`FileSystem::resource_key`] の既定 `None` から [`resource_key_of`] が組み立てる）。
    /// 値は [`identity_base`] で委譲ラッパーを剥がした後の基底の番地
    /// （[`is_same_filesystem`] と同じ取り方）。
    Instance(usize),
    /// 解決に失敗した、または宣言しない FS の既定値。**他のあらゆるキー（`All` 自身も含む）と
    /// 競合する**——空のキーやパス文字列の代用より安全側（常に直列）に倒す。同じ実体を別キーと
    /// 誤認して同時実行させるより、無関係なジョブを直列化してしまう方がまだ安全である。
    All,
}

/// 文字列のキーは綴りで出す（UTF-16 のコードユニット列のままでは、ログでもテストの失敗
/// メッセージでも読めない）。表示用なので lossy でよい——同一性の判定には使わない。
impl std::fmt::Debug for ResourceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Volume(text) => write!(f, "Volume({:?})", String::from_utf16_lossy(text)),
            Self::Share(text) => write!(f, "Share({:?})", String::from_utf16_lossy(text)),
            Self::Instance(addr) => write!(f, "Instance({addr:#x})"),
            Self::All => write!(f, "All"),
        }
    }
}

/// Returns true if `a` and `b` are the **same filesystem instance**.
///
/// Uses pointer (instance) identity only. Two independently-constructed
/// instances of the same concrete type (e.g. a personal and a work OneDrive
/// account) are intentionally treated as *different* filesystems, so that
/// cross-account copies fall back to streaming via `cross_fs_copy_items`
/// instead of attempting a server-side copy across accounts.
///
/// **委譲ラッパーは先に剥がす**（#1763）。[`FileSystem::delegation_base`] を名乗る FS
/// （検索結果の `SearchFileSystem`）は読み書きも OS シェル操作も基底へそのまま流すので、
/// ラッパー自身の番地で答えると「基底が同じなのに別の FS」になる。剥がすのは委譲の層だけで、
/// 上の「別インスタンスは別 FS」は剥がした後の基底どうしにそのまま効く。
pub fn is_same_filesystem(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    let (a, b) = (identity_base(a), identity_base(b));
    std::ptr::eq(
        a as *const dyn FileSystem as *const (),
        b as *const dyn FileSystem as *const (),
    )
}

/// `a` と `b` が**同じ保存先**を指すか（#1477）。[`is_same_filesystem`] に加えて、同じ物理書庫を
/// 背負う別インスタンスも同一とみなす。**自己転送・冗長転送の判定にだけ使う**（ネイティブ転送の
/// 判定は従来どおりインスタンス同一性）。
pub fn is_same_store(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    if is_same_filesystem(a, b) {
        return true;
    }
    match (backing_file_of(a), backing_file_of(b)) {
        (Some(x), Some(y)) => same_physical_path(x, y),
        _ => false,
    }
}

/// `fs` が背負う物理ファイル。名乗るのは委譲ラッパー自身でも基底でもよい——検索結果の
/// `SearchFileSystem` は書庫 FS を包んでも自分では名乗らない（基底が答える）。
fn backing_file_of(fs: &dyn FileSystem) -> Option<&Path> {
    fs.backing_file()
        .or_else(|| identity_base(fs).backing_file())
}

/// 物理パスをコンポーネント列へ割る（区切りは `/` `\` の両方、大小無視、空要素は捨てる）。
fn physical_components(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['/', '\\'])
        .filter(|c| !c.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// 2 つの物理パスが同じか（区切り `/` と `\` を同一視、大小無視, #1477）。
pub fn same_physical_path(a: &Path, b: &Path) -> bool {
    physical_components(a) == physical_components(b)
}

/// `path` が `ancestor` そのもの、またはその配下か（コンポーネント単位・大小無視, #1477）。
/// `C:\work` は `C:\workspace\a.zip` を含まない。
pub fn physical_path_contains(ancestor: &Path, path: &Path) -> bool {
    let (anc, p) = (physical_components(ancestor), physical_components(path));
    !anc.is_empty() && p.starts_with(&anc)
}

/// 項目の照会（`stat` / `HEAD` / `get_metadata`）の結果を [`FileSystem::try_exists`] の形へ
/// 畳む（#2139）。
///
/// 「確かに無い」と言えるのは [`AppError::PathNotFound`] だけ——404 / `NoSuchKey` /
/// `NoSuchFile` を各 FS がそこへ写している。それ以外の `Err`（通信断・認証切れ・権限・
/// サーバー障害）は「分からない」なので理由ごと上げる。ここで `is_ok()` に畳むと、掃除
/// （`is_confirmed_missing`）が瞬断の瞬間に `sftp://` 等のキーを「実体なし」に数える。
///
/// 包み（[`AppError::Unresolved`]）は**剥がさない**（#2163）。[`AppError::root_cause`] で
/// 剥がす判定（`presence_from_app_error`、#1310）と違い、ここは「照会した結果」を畳む
/// 関数で、`Unresolved` を作る唯一の FS（`UnresolvedFileSystem`）は照会をしていない——
/// 抱えているのは解決時に掴んだ理由で、今の実在を測っていない。剥がすと、起動時に書庫
/// ファイルが無かったタブの埋め草が `Ok(false)`＝恒久削除の根拠に化ける。
pub fn exists_from_lookup<T>(lookup: Result<T, AppError>) -> Result<bool, AppError> {
    match lookup {
        Ok(_) => Ok(true),
        Err(AppError::PathNotFound(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// [`FileSystem::resource_key`] を委譲ラッパー越しに解決する（#1475）。
///
/// 委譲ラッパー（[`FileSystem::delegation_base`]）は [`identity_base`] で剥がしてから引く
/// ——[`is_same_filesystem`] と同じ理由で、基底が答えるべきキーをラッパー自身の番地で
/// 代用すると「基底が同じなのに別のキー」になる。基底が `resource_key` を宣言しなければ
/// （クラウド / 接続型の既定）、基底自身の番地を [`is_same_filesystem`] と同じ取り方で
/// [`ResourceKey::Instance`] にする。
pub fn resource_key_of(fs: &dyn FileSystem, path: &Path) -> ResourceKey {
    let base = identity_base(fs);
    base.resource_key(path).unwrap_or(ResourceKey::Instance(
        base as *const dyn FileSystem as *const () as usize,
    ))
}

/// `a` と `b` が **同じ OS シェルバックエンド**へ項目を渡すか（#1278）。
///
/// [`is_same_filesystem`] では足りない場面がある。[`FileSystem::as_shell_actionable`] を
/// **委譲する** FS があるためで、検索結果（`search://`）の `SearchFileSystem` は
/// 基底 FS の能力をそのまま返す。FS 自身の同一性で見ると、基底がローカル実体 FS
/// であっても「別の FS」と判定され、項目が OS のパスを持つのに弾かれてしまう。
///
/// 逆に「どちらも `as_shell_actionable` を持つ」だけでは緩すぎる。ごみ箱の
/// `ShellFileSystem` もこの能力を持つが、項目のパスはシェルの解析名で
/// 外部プロセスへ渡せる OS のパスではない。**同一インスタンスまで**見て区別する。
pub fn is_same_shell_backend(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    match (a.as_shell_actionable(), b.as_shell_actionable()) {
        (Some(x), Some(y)) => std::ptr::eq(
            x as *const dyn ShellActionFileSystem as *const (),
            y as *const dyn ShellActionFileSystem as *const (),
        ),
        _ => false,
    }
}

/// ファイル実体の識別子（[`FileSystem::file_identity`]）。同じ値なら同じ実体——パスが違っても
/// （junction・ドライブ割り当てと UNC・ハードリンク）同じ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// ボリュームのシリアル番号。FileId はボリュームの中でしか一意でない。
    pub volume_serial: u64,
    /// ボリューム内の FileId（128 ビット）。
    pub file_id: u128,
}

/// Abstract interactions with the file system
pub trait FileSystem: Send + Sync {
    /// List items in the directory.
    ///
    /// 走査中の項目は `sink` に 1 回以上のバッチで渡す。`cancel` がセットされた場合は
    /// 走査を中断し `Err(AppError::OperationCancelled)` を返してよい（細粒度キャンセル）。
    /// 全件を `Vec` で得たい場合は [`collect_directory`] を使う。
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;

    /// Check if path exists
    fn exists(&self, path: &Path) -> bool;

    /// `path` が在るかを、**分からなかった場合を `Err` で返す**形で確かめる（#2127）。
    ///
    /// [`exists`](Self::exists) はこの `Err` を `false` へ畳んだ互換形。「無い」を根拠に
    /// 後戻りできない動作（表示中フォルダーの消滅判定・タグの掃除）をする側はこちらを使い、
    /// `Err` を「分からない」＝在る側に倒す。既定は `exists` の結果を `Ok` で包むだけで、
    /// 上書きしているのは失敗を `Err` で答えられる FS——書庫（provider の
    /// `exists` が `Result`、#2127）・ローカル（`GetFileAttributesW` の 3 値振り分け、#2140）・
    /// 接続型 / REST / S3 / WebDAV（`stat` / `HEAD` の `Result` を [`exists_from_lookup`] に
    /// 通す、#2139）・Graph（`exists_async` が項目 GET の 404 だけを `Ok(false)` に写す）——と、
    /// 委譲先の答えをそのまま通す横断ラッパー（`search://` / `tag://`）、そして解決の失敗を
    /// 理由ごと `Err` で返す未解決の埋め草（`UnresolvedFileSystem`、#2163）。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        Ok(self.exists(path))
    }

    /// `list_directory` が返した並び順をそのまま表示すべきか（#656）。
    ///
    /// 既定は `false`（表示順ソートを適用）。クラウドセクション（`cloud://`）のような
    /// 固定配置の合成リスティングだけが `true` を返し、呼び出し側は
    /// `sort_in_display_order` を省略する。
    fn preserves_listing_order(&self) -> bool {
        false
    }

    /// Get parent directory
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        path.parent().map(|p| p.to_path_buf())
    }

    /// List available drives
    fn list_drives(&self) -> Result<Vec<String>, AppError>;

    /// Get a single file item by path
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError>;

    /// Get display name for a path
    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .or_else(|| {
                // For root paths like C:\, return the path string itself
                if path.is_absolute() {
                    Some(path.to_string_lossy().to_string())
                } else {
                    None
                }
            })
    }

    /// 共有リンク等を正規 URL に解決する。解決不要な場合は None を返す。
    /// SharePoint の共有リンク（/:f:/s/ 等）を実際のフォルダー URL に変換するために使う。
    fn resolve_canonical_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// パスをファイルシステム上の実際の表記（大文字小文字含む）に正規化して返す。
    /// 対応していないファイルシステムでは入力をそのまま返す。
    ///
    /// 接続型 FS（SFTP）はサーバーの `realpath` を呼ぶ。realpath がリンクを解決するサーバー
    /// （OpenSSH 等。SFTP v3 の仕様が保証するのは `.`/`..` の正規化だけ）では**シンボリックリンクも
    /// 解決する**（#2805）。その FS では 1 往復かかるので、接続型 FS に対しては UI スレッドから呼ばないこと。解決
    /// できないときは入力をそのまま返す。
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    /// 綴りの違う 2 つのパス `a` / `b` が、この FS 上の**同じ項目**を指すかを確かめる（#2804）。
    /// [`canonicalize_path`](Self::canonicalize_path) どうしの比較が外れたときだけ呼ぶ追加の判定で、
    /// 呼び出し側は「衝突の相手が出所自身か」（`copy_one_item`）。両方とも実在する前提で呼ぶ。
    ///
    /// 大小を区別しないサーバー（Windows ホストの SFTP 等）は大小だけ違う綴りを同じ項目へ解決するが、
    /// 宣言（[`name_equivalence`](Self::name_equivalence)）は接続前に決まり、`realpath` も
    /// 入力どおりの綴りを返す（実測）。実表記を返すのは列挙だけなので、通信して確かめる FS が
    /// override する。**往復を払うのは衝突した項目だけ**——UI スレッドから呼ばない。
    ///
    /// 既定は `Ok(false)`（判定できない＝従来どおり別物として扱う）。
    fn aliases_same_entry(&self, _a: &Path, _b: &Path) -> Result<bool, AppError> {
        Ok(false)
    }

    /// `path` の場所がファイルシステム上の実フォルダーに対応するなら、その絶対パスを返す
    /// （#2299）。対応しない場所は `None`。Shell では名前空間のルート（デスクトップ。
    /// `SFGAO_FILESYSTEM` は立つが親を持たず、一覧に PC・ごみ箱等が並ぶ）も `None`。
    fn filesystem_location(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// FS 境界パス `path` の**正規ロケーション**を返す（#2714）。仮想ごみ箱の manifest が元の場所を
    /// 再起動後に引き当てるために使う。返す値は `Navigator::resolve_fs` / `SchemeProvider::resolve` が
    /// 同じ FS へ解決できる identity（host / port / secure / user）を持つこと。
    /// 仮想ごみ箱を使わない（または場所を表せない）FS は `None`。
    fn item_location(&self, _path: &Path) -> Option<VirtualPath> {
        None
    }

    /// `path` が名前空間の場所の**別名**なら、その正規の解析名を返す（#2416）。正規化が要らない
    /// 場所は `None`。Shell では `shell:RecycleBinFolder` → `::{645FF040-…}` のように、
    /// [`filesystem_location`](Self::filesystem_location) が `None` の場所を `::{CLSID}` 形へ写す。
    fn namespace_parsing_name(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// 名前をどこまで同一視する FS か（#970 / #1162）。
    ///
    /// 既定は [`NameEquivalence::IgnoreCase`]（Windows ローカル FS の挙動）。大小を区別する
    /// サーバー（`sftp://` / `ftp://` / `webdav://`）が [`NameEquivalence::Exact`] を返し、
    /// パス同一性を判定する側（一括リネームの衝突検出）が判定を切り替える。これが実態と
    /// ずれると、大小のみ変わる改名で既存ファイルとの衝突を検出できない。
    ///
    /// OneDrive / SharePoint / Dropbox は既定のままでよい。Box は大小に加えて分音記号も
    /// 区別しないため [`NameEquivalence::IgnoreCaseAndAccents`]（#1162）。Google Drive は
    /// 同名ファイルの共存自体を許すため、パスキーによる衝突検出では扱えず能力ベースの
    /// 一意名解決（#774）の領分となる——畳まない [`NameEquivalence::Exact`] を返す。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::IgnoreCase
    }

    /// Open a path for reading bytes
    fn open_read(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Read operation is not supported by this file system",
        )))
    }

    /// 先頭 `limit` バイトまでを読む読み取りストリームを返す（#1091）。
    ///
    /// 「先頭 N バイトだけ欲しい」用途（プレビュー・リンクファイルの解決・内容検索）はこちらを
    /// 使う。`limit` を超えるバイトは**転送も展開もしない**のが契約で、返るストリームが
    /// `limit` バイトを超えて読めてはならない。
    ///
    /// 既定実装は [`open_read`](Self::open_read) + [`take`](std::io::Read::take)。これで足りるのは
    /// `open_read` が**遅延ストリーム**を返す FS（ローカル・クラウド・接続型）だけで、途中で
    /// drop すれば以降の転送は起きない。`open_read` が実体を丸ごと構築してから返す FS
    /// （[`ArchiveFileSystem`](crate::infrastructure::archive_filesystem::ArchiveFileSystem) は
    /// エントリ全体を `Vec<u8>` へ展開してから `Cursor` を返す）は、戻ってきた時点で手遅れなので
    /// **このメソッドを上書きすること**。他 FS へ `open_read` を委譲する FS
    /// （[`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem)）も、
    /// 委譲先の上書きを殺さないよう同じく転送すること。
    ///
    /// `cancel` は読み口が止められる FS（書庫: NAS の一過性エラーからの再開待ち・tar 系の
    /// エントリ境界）へ届ける（#2108）。既定実装は見ない——遅延ストリームを返す FS は途中で
    /// drop すれば止まる。呼び出し側は持っているトークンを必ず渡し、無い経路（UI スレッドの
    /// ネスト進入・プレビュー・リンク解決）だけ `None`。
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        Ok(Box::new(std::io::Read::take(self.open_read(path)?, limit)))
    }

    /// `paths` の各エントリを**先頭 `limit` バイトまで**まとめて読み、`on_entry` へ届ける（#2636）。
    ///
    /// `index` は `paths` の添字で、**各添字にちょうど 1 回**届ける（順は任意）。`limit` と
    /// `cancel` の意味は [`open_read_bounded`](Self::open_read_bounded) と同じ。
    ///
    /// 既定実装は各件 `self.open_read_bounded(path, limit, cancel)` を読み切る（読みの失敗は
    /// [`AppError::Io`]）。各件の前に `cancel` が立っていれば、残りすべてへ
    /// [`AppError::OperationCancelled`] を届けて終える。
    ///
    /// ソリッド書庫は 1 件ずつ開くと N 件で O(N²) になるので、書庫 FS は上書きして 1 パスで
    /// 復号する。他 FS へ委譲する FS（検索結果・タグ一覧）は、既定実装が**自分の**
    /// `open_read_bounded` を呼ぶので転送しなくても正しい。
    fn read_many_bounded(
        &self,
        paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        for (index, path) in paths.iter().enumerate() {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                for rest in index..paths.len() {
                    on_entry(rest, Err(AppError::OperationCancelled));
                }
                return;
            }
            let result = self
                .open_read_bounded(path, limit, cancel)
                .and_then(|mut reader| {
                    let mut buffer = Vec::new();
                    std::io::Read::read_to_end(&mut reader, &mut buffer).map_err(AppError::Io)?;
                    Ok(buffer)
                });
            on_entry(index, result);
        }
    }

    /// コピー後の検証（#1387）で、**書いたばかりの宛先**を読み直す読み取りストリーム。
    ///
    /// 書いた直後に普通に開くと、読みは書き込みで載ったキャッシュから返り、記憶装置へ届いた
    /// バイト列ではなく**書いたつもりのバイト列**を照合することになる。キャッシュを迂回できる
    /// FS（ローカル）はこれを上書きする。既定実装は [`open_read`](Self::open_read)——クラウド・
    /// 接続型はサーバーから読み直すので、それで記憶装置側の値になる。
    ///
    /// 他 FS へ `open_read` を委譲する FS は、委譲先の上書きを殺さないよう同じく転送すること
    /// （`open_read_bounded` と同じ注意）。
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.open_read(path)
    }

    /// [`open_read`](Self::open_read) の、暗号化書庫の鍵を調達しながら開ける版（#2187）。
    ///
    /// `source` は [`PasswordSource`]。`None` を渡した経路は尋ねない——既定実装は `source` を
    /// 見ずに `open_read` へ落ちる（鍵の要らない FS はこれで足りる）。
    ///
    /// **尋ねてよいのは利用者が明示的に始めた経路（コピー／移動ジョブ）だけ。** プレビュー・
    /// 内容検索・ネスト進入は従来どおり `open_read` / `open_read_bounded` を使い、この入口を
    /// 呼ばない——理由は [`ArchivePasswordSource`] の doc を参照（利用者が始めていない走査から
    /// モーダルが飛び出す）。
    ///
    /// 他 FS へ `open_read` を委譲する FS（[`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem)・
    /// [`TagAggregateFileSystem`](crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem)）
    /// も、委譲先の上書きを殺さないよう同じく転送すること（`open_read_bounded` と同じ注意）
    /// ——既定のままだと、検索結果・タグ一覧を出所にしたコピーだけ鍵を尋ねなくなる。
    fn open_read_with_password(
        &self,
        path: &Path,
        _source: PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.open_read(path)
    }

    /// `path` の実体の識別子（ボリュームのシリアル番号と FileId）。取れない FS・取れないとき
    /// （一覧に載るだけの疑似パス・クラウド・失敗・FileId が全ゼロ）は `None`。
    ///
    /// パスが違っても同じ実体に届く別名（junction・ディレクトリ symlink 経由、ドライブ割り当てと
    /// UNC、ハードリンク）を見分けるためのもの。**`None` は「別物」の意味ではない**——呼び出し側は
    /// `None` どうしを同一視も区別もせず、パスの比較だけに頼る。ハンドルを開くので UI スレッドから
    /// 呼ばないこと（到達不能な NAS で長くブロックしうる）。
    fn file_identity(&self, _path: &Path) -> Option<FileIdentity> {
        None
    }

    // ========== Capabilities (Accessors) ==========

    /// この FS が**能力を丸ごと委譲するラッパー**なら、その基底 FS（#1763）。既定は `None`。
    ///
    /// 下の `as_*` を「別の FS インスタンスへそのまま転送する」FS——現状は検索結果の
    /// `SearchFileSystem` だけ——がここで基底を名乗る。読み書きも OS シェル操作も実際には
    /// 基底が行うのに、[`is_same_filesystem`] の同一性だけがラッパー自身の番地で答えると、
    /// **基底がまったく同じでも「別の FS」になる**。冗長（no-op）ガード・自己/子孫への move
    /// 拒否・D&D の既定 move・ネイティブ転送の振り分けが、検索結果を出所にした途端に軒並み
    /// 効かなくなっていたのがその実害（#1763）。
    ///
    /// 名乗るのは**委譲の層だけ**で、[`is_same_filesystem`] の「別インスタンスは別 FS」という
    /// 規約（別アカウント間のサーバーサイド copy を防ぐための意図的な設計）はそのまま残る
    /// ——個人 OneDrive を基底にした検索は職場 OneDrive とは依然として別 FS になる。
    ///
    /// 入れ子（手打ちでのみ到達する `search://search://…`）は
    /// [`is_same_filesystem`] 側が繰り返し剥がすので、実装は**自分の 1 段下**を返せばよい。
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        None
    }

    /// この FS 全体が載っている**物理ファイル**（物理書庫の書庫 FS なら書庫ファイルのパス）。#1477。
    /// 書庫 FS はペインごとに別インスタンスなので、ポインター比較（[`is_same_filesystem`]）では
    /// 同じ書庫を 2 つのペインで開いたときに「別の FS」になり、自己転送ガードが効かない。
    /// 既定は `None`。ネストした書庫（一時コピー）は `None`。
    fn backing_file(&self) -> Option<&Path> {
        None
    }

    /// 並列実行の可否を決める資源キー（#1475）。`None` は「FS インスタンスそのものがキー」
    /// （クラウド / 接続型の既定）。ローカル実体と書庫だけが上書きする。
    fn resource_key(&self, _path: &Path) -> Option<ResourceKey> {
        None
    }

    /// Get as writable file system if supported
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        None
    }

    /// Get as compressible file system if supported
    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        None
    }

    /// Get as shell actionable file system if supported
    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        None
    }

    /// 外部アプリ／ブラウザーで開くための Web URL を提供できる FS を返す（#857 / #858）。既定 `None`
    /// （＝ローカル実体を持たず Web URL も持たない FS）。OS シェルで直接実行できない
    /// クラウド FS が `Some` を返し、実行経路は `as_shell_actionable()` が `None` のときの
    /// フォールバックとしてここを使う。
    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        None
    }

    /// 本体バイトを持たない項目を変換して書き出せる FS を返す（#1874）。既定 `None`
    /// （＝どの項目もそのまま [`open_read`](Self::open_read) で運べる FS）。
    ///
    /// **`Some` を返すことは「必ず変換する」ではない。** 変換するかは項目ごとに
    /// [`ExportableFileSystem::export_plan`] が答える（Drive でも通常のファイルは `None`）。
    /// 見に行くのは変換が意味を持つ経路——コピーと外部への D&D／貼り付け——だけで、
    /// ハッシュ検証・ファイル分割・重複走査は `open_read` を直に呼び、
    /// 書き出せない項目は #1868 の診断のまま止まる。
    fn as_exportable(&self) -> Option<&dyn ExportableFileSystem> {
        None
    }

    /// サーバーサイド検索 API を持つ FS を返す（#1301）。既定 `None`（＝配下を自前で走査
    /// するしかない FS）。クラウド FS が `Some` を返し、検索バックエンドはこれがあるときだけ
    /// 1 リクエストの検索へ切り替える（無ければ従来どおり `list_directory` の再帰走査）。
    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        None
    }

    /// フォルダーの外部変更を監視できる FS を返す（#693）。監視の受け皿（ケイパビリティ）で、
    /// presentation はこれ経由で監視を張る（Win32 watcher への直接依存を排除）。既定 `None`
    /// （監視不可＝呼び出し側は監視なしへフォールバック）。ローカル FS のみ Some を返し、
    /// クラウドは将来 delta/longpoll 実装をここに差し込める。
    fn as_watchable(&self) -> Option<&dyn crate::domain::watcher::WatchableFileSystem> {
        None
    }

    /// 検索結果一覧を起点フォルダーの監視イベントで追従させられる FS を返す（#2250）。既定
    /// `None`（＝この検索は追従不可。呼び出し側は監視なし＝手動 F5 へフォールバックする）。
    ///
    /// `Some` を返すのは `SearchFileSystem` のうち、走査（再帰 walk・外部索引）で結果を
    /// 集めており、かつ基底 FS が [`as_watchable`](Self::as_watchable) を持つ場合のみ。
    /// サーバーサイド検索（`Server` 戦略）や空フォルダー条件（`empty=folders`）の検索は
    /// 対象外（各実装の doc を参照）。
    fn as_live_search(&self) -> Option<&dyn crate::domain::live_search::LiveSearchFileSystem> {
        None
    }

    /// VirtualPath を補完して返す。デフォルトはそのまま返す。
    /// Google Drive など、パスに親情報が必要な FS がオーバーライドする。
    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        path
    }

    /// **このインスタンスを以後使わせない**（#1593）。既定は no-op。
    ///
    /// 接続の切断・削除やクラウドのログアウトで、ホルダーがキャッシュから外す**のと同じ場所**で
    /// 呼ぶ。`Arc<dyn FileSystem>` は既にタブ・実行中ジョブへ配られており、ホルダーから外しても
    /// 配った先には届かない。retire は配った先ごと無効化するための唯一の手段で、以後この
    /// インスタンス経由の操作は [`AppError::FileSystemRetired`] で失敗しなければならない。
    ///
    /// **retire したインスタンスは復活しない。** 切断後に同じエンドポイントを開き直すと、
    /// ホルダーが保存済みプロファイルから**新しい**インスタンスを作る（`resolve`）。
    ///
    /// # 実装が要るのはどれか
    ///
    /// **資格情報やセッションを自分で保持している FS だけ**が実装する。接続型 FS
    /// （SFTP / FTP / WebDAV / S3）がそれで、キャッシュから外しても HTTP クライアントが
    /// 資格情報ごと、プールがセッションごと生き残るため、ここで塞がないと手放したはずの
    /// 接続で操作が通ってしまう。
    ///
    /// クラウド FS（SharePoint / OneDrive / Google Drive / Dropbox / Box）は実装しない。
    /// 資格情報を持つのは共有の `AuthService` の側で、`logout()` がメモリ上のトークンと保存
    /// 領域の両方を消すため、旧 `Arc` からの操作はトークン取得の時点で認証エラーになる
    /// （`cloud_logged_out_filesystem_cannot_reach_the_service` が固定している）。
    /// ローカル・アーカイブ・疑似 FS は無効化される概念そのものを持たない。
    fn retire(&self) {}

    /// この FS が「まだ解決できていない場所」の埋め草なら、解決が失敗した理由（#1802）。
    ///
    /// 前回終了時に開いていたクラウド／接続型のタブは、ログイン・接続の前に復元されうる。
    /// そのときスキーム解決は失敗するが、タブは何らかの `FileSystem` を持たなければ成立
    /// しない。ローカル FS で埋めると**そのタブだけ別の場所を見に行く**（タブ名は境界パスの
    /// 綴りになり、列挙は URL をローカルパスとして受けて「無効なファイル名です」になる）ので、
    /// 代わりに理由を抱えた埋め草を挟む。
    ///
    /// 実装するのは `UnresolvedFileSystem` だけ。呼ぶ側は「引き直すべきか」の判定に使う
    /// （[`Navigator::prepare_refresh`] がログイン後の復帰のために引き直す）。
    ///
    /// [`Navigator::prepare_refresh`]: crate::application::navigator::Navigator::prepare_refresh
    fn unresolved_cause(&self) -> Option<Arc<AppError>> {
        None
    }
}

/// ネイティブ copy/move で実際に作られたトップレベル宛先 1 件の捕捉結果（#560）。
///
/// `src` は出所のトップレベルパス、`dest` は OS が実際に作成した宛先パス
/// （競合で自動リネームされた場合はリネーム後の実パス）。`overwrote` は既存ファイルを
/// 上書きしたか（上書きが起きた操作は逆操作で旧内容を失うため Undo 対象外。#576）。
///
/// [`WritableFileSystem::copy_items`] / [`move_items`](WritableFileSystem::move_items) が
/// トップレベル項目ごとに返す。実宛先を捕捉できない FS（クラウド等）は空 `Vec` を返し、
/// 呼び出し側はそれを非可逆（Undo 対象外）として扱う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferDest {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub overwrote: bool,
}

/// 転送で**宛先に届かなかった** 1 項目（#1904）。
///
/// トップレベルとは限らない——シェルの `IFileOperationProgressSink` は配下の葉にも
/// イベントを寄越すので（実測。`transfer_outcome_probe`）、フォルダーの中で 1 件だけ
/// 失敗した場合はその葉が入る。利用者が見たいのは「どのファイルが運ばれなかったか」で、
/// トップレベルへ畳むと 900 件のうち 1 件という情報が消える。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedItem {
    /// 出所のパス（その項目の出所 FS 上）。再試行の材料。
    pub src: PathBuf,
    /// 一覧に出す**表示名**。
    ///
    /// **`src` から導いてはいけない**。フラット id 系（Google Drive の `gdrive://{id}`、Box）
    /// では `file_name()` が id を返すので、一覧の名前欄に `1A2b3C…` が並ぶ。名前を知って
    /// いるのは列挙した側（`FileItem::name`）なので、そこから運ぶ。
    ///
    /// 実パスがそのまま名前になる FS（ローカル）では `file_name()` と一致する。
    pub name: String,
    /// この項目が属していた**投入時トップレベル項目**の出所パス。
    ///
    /// **`src` から辿ってはいけない。** フラット id 系ではフォルダー `gdrive://PARENT` の子が
    /// `gdrive://CHILD` になり、パスの包含関係が成立しない——`starts_with` で親を探すと
    /// 1 件も見つからず、一覧から「再試行」を押しても**何も起きないボタン**になる。
    /// 関係を知っているのは走査した側なので、そこから運ぶ。
    ///
    /// トップレベル項目自身なら `src` と同じ。
    pub top_src: PathBuf,
    /// 宛先の下に切るサブフォルダーのセグメント列（[`TransferSource::rel_dir`] と同じ意味）。
    ///
    /// **トップレベル項目が宛先で名乗る名前から始まる**——`dest_name` があればそれ、無ければ
    /// 実名。`box` を運んで `box/inner/b.txt` が残ったなら `["box", "inner"]`——再試行の
    /// 着地点が `宛先/box/inner/b.txt` になる。`box` を別名 `renamed`（#1473）で運んだなら
    /// `["renamed", "inner"]`（実名を積むと、別名で作った器ではなく存在しない `宛先/box/` へ
    /// 落ちる。#2246）。空 ＝ 宛先直下（トップレベル項目そのもの）。
    ///
    /// **名乗る名前は要求した名前ではなく、宛先に実際に作られた名前。** 無人モードの「両方
    /// 残す」ではシェルが器ごと別名（`box - コピー` 等。綴りは OS とロケール次第）で作ることが
    /// あり（出所フォルダー × 宛先ファイル、出所がジャンクション）、そのときの配下の行は
    /// `["box - コピー", "inner"]`——`box` を積むと再試行が利用者の既存 `宛先/box/` へ混ざる
    /// （#2257）。途中の段が改名された場合も同じで、ローカルのネイティブ転送は捕捉した実宛先
    /// から組む。
    ///
    /// 記録する経路はこの規約でそろえてある: ストリーミング転送の `copy_one_item`
    /// （`placed_name`）、ローカル同士のネイティブ転送の `attribute_to_top_level`
    /// （投入時の `dest_names` と対にしたトップレベル列）、集中複写 / 保持フィルター /
    /// 除外の分解を行う `flatten_descend`（`base`）。
    ///
    /// # 読み方は引き当てた owner の `descend` が決める
    ///
    /// 列の形は同じでも、**意味は行ではなく [`top_src`](Self::top_src) で引き当てた owner
    /// （`TransferSource`。展開後の項目 → 投入時の項目の順に探す）の `descend` で決まる**。
    /// 上の「サブフォルダー」は `descend` が [`Descend::Flatten`] 以外のとき。
    ///
    /// owner が [`Descend::Flatten`] になる行——集中複写 / 集中移動（#1984）で**展開の段階**に
    /// 出た行と、その起点そのものの行——では、同じ列が**畳み済み接頭辞**になる。先頭は器の
    /// 宛先名、続きは降りた枝のフォルダー名で、宛先にサブフォルダーは切らずに**名前の頭へ
    /// 畳む**——`["img", "broken"]` の `x.png` は `宛先/img_broken_x.png` へ戻る
    /// （サブフォルダーとして読んで `宛先/img/broken/` を作ると、この機能が避けている形に
    /// なる）。空は**起点そのもの**（引けなかった / 列挙できなかった起点のフォルダー
    /// ——PR#2027 / #2233）で、器の宛先名は owner のものを採る。`Flatten` が載るのは
    /// フォルダーだけなので、集中複写で直接マークしたファイルの行はこの読み方に入らない
    /// （owner は `descend` なしで、通常の分岐が `dest_name` を引き継ぐ）。
    ///
    /// 同じジョブでも、展開で畳んだファイルが**転送の段階**で失敗・スキップした行は別の形で、
    /// `top_src` がそのファイル自身なので展開後の項目（`descend` なし・畳んだ `dest_name`）に
    /// 引き当たる。`rel_dir` は空で、畳んだ名前は owner の `dest_name` の側にある——ここに
    /// 接頭辞を積むとサブフォルダーとして読まれ、名前も二重に畳まれる。
    ///
    /// - 読み替える箇所: `transfer_report_controller::retry_sources` が `descend` で分岐し、
    ///   畳む側は `descended_retry`。
    /// - 記録する箇所: `flatten_descend::folded_prefix` / `failed_listing_prefix`。
    ///   名前に反して集中複写専用ではなく、保持フィルター（#2229）と除外（#1406）の展開も
    ///   同じ関数で積む——そちらは `descend` を持たないので、サブフォルダーとして読まれる。
    pub rel_dir: Vec<String>,
    /// 運べたが検証で問題になった項目（#1387）が宛先で実際に名乗っている名前。出所の名前と
    /// 違うときだけ `Some`。再試行はこの名前の宛先へ書き直す——元の名前で再投入すると、
    /// 「両方残す」で残した既存のほうを上書きしうる。
    pub landed_name: Option<String>,
    pub kind: UnfinishedKind,
}

impl UnfinishedItem {
    /// **トップレベル項目**をパスから組む。名前はパスの末尾なので、実パス系の FS でだけ使う
    /// （フラット id 系は [`name`](Self::name) の規約どおり列挙側の名前を渡すこと）。
    pub fn from_path(src: PathBuf, kind: UnfinishedKind) -> Self {
        let name = src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            top_src: src.clone(),
            src,
            name,
            rel_dir: Vec::new(),
            landed_name: None,
            kind,
        }
    }
}

/// コピー後の検証（#1387）で読み直す 1 ファイルの対。転送が**実際に書いた**ものだけを表す。
///
/// 一覧（[`UnfinishedItem`]）へ載せうるので、再試行の材料（`top_src` / `rel_dir`）も同じ意味で
/// 持つ。**パスから導かない**——フラット id 系では親子が包含関係に無く、ローカルでも配下の
/// ファイルを `from_paths` で組むと再試行が宛先の直下へ置き直してしまう。関係を知っている
/// 転送側（シェルの捕捉なら `attribute_to_top_level`、ストリーミングなら降りている側）が組む。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyPair {
    /// 出所の境界パス（出所 FS 上）。
    pub src: PathBuf,
    /// 実際の着地（宛先 FS 上。ID ベース FS では実 ID）。
    pub dest: PathBuf,
    /// 一覧に出す表示名（[`UnfinishedItem::name`] と同じ規約）。
    pub name: String,
    /// 宛先で実際に名乗っている名前。フラット id の FS では `dest` のパス末尾が id なので、
    /// パスから導かない。
    pub dest_name: String,
    /// [`UnfinishedItem::top_src`] と同じ意味。
    pub top_src: PathBuf,
    /// [`UnfinishedItem::rel_dir`] と同じ意味。
    pub rel_dir: Vec<String>,
}

impl VerifyPair {
    /// トップレベル項目そのものの対から組む（名前は出所の末尾・`top_src` は出所・`rel_dir` は空）。
    /// 配下の項目には使わない（型の doc を参照）。
    pub fn from_paths(src: PathBuf, dest: PathBuf) -> Self {
        let name = src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned();
        let dest_name = dest
            .file_name()
            .unwrap_or(dest.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            top_src: src.clone(),
            src,
            dest,
            name,
            dest_name,
            rel_dir: Vec::new(),
        }
    }

    /// 一覧の行へ落とす。
    pub fn into_unfinished(self, kind: UnfinishedKind) -> UnfinishedItem {
        let landed_name = (self.dest_name != self.name).then_some(self.dest_name);
        UnfinishedItem {
            src: self.src,
            name: self.name,
            top_src: self.top_src,
            rel_dir: self.rel_dir,
            landed_name,
            kind,
        }
    }
}

/// [`UnfinishedItem`] の理由の種別（#1904）。
///
/// **「意図して運ばなかった」と「運ぶつもりで運べなかった」を畳まない。** 前者は利用者が
/// 選んだ方針どおりの結果で、再試行の既定も後者とは違う（前者は「今度は個別に決めたい」、
/// 後者は「もう一度試したい」）。同じ一覧に並べても理由の列で見分けが付く形にしておく。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnfinishedKind {
    /// 方針どおり**意図して**運ばなかった。無人モードのスキップ・「新しい方を残す」で既存が
    /// 新しかった項目・利用者が確認ダイアログでスキップを選んだ項目。
    Skipped,
    /// 運ぶつもりで運べなかった。`detail` は原因（[`FailureDetail`] 参照）。
    Failed { detail: FailureDetail },
    /// 運ばれたかどうかが**分からない**。捕捉そのものを取り逃がした場合に入る。
    ///
    /// 「無事だった」側へ畳まないのは、在ること≠届くことだから（#1659 と同じ規約）。
    /// 空の一覧を出して「全部運べました」と読ませるより、取れないことが分かる形で残す。
    Unknown,
    /// 運ぶ前に転送が止まり、**一度も試していない**。入るのは次の 3 種:
    ///
    /// - FS 跨ぎの転送が同じトップレベル項目の中の別の項目で失敗したとき、まだ取り出して
    ///   いなかった配下（#2632。`src != top_src`）。
    /// - FS 跨ぎの転送が失敗したとき、それより後ろのトップレベル項目（#2638。`src == top_src`）。
    /// - 転送がどの経路で失敗しても（ネイティブ・宛先の中間フォルダーの作成を含む）、まだ着手して
    ///   いなかった出所グループの項目（#2638。`src == top_src`）。この場合、一覧に「失敗」の行が
    ///   無いまま未試行の行だけが並ぶことがある（失敗したグループが項目別の顛末を返さないとき）。
    ///
    /// `Failed` と畳まないのは、この項目自体には何の問題も無いから。`Unknown` と畳まないのは、
    /// 運ばれていないことが確かだから。失敗した葉の行だけを再試行すると木が欠けるので、
    /// これを並べて一緒に選べるようにする。
    NotAttempted,
    /// 運べたが、コピー後の検証（#1387）で出所と宛先の中身が**一致しなかった**。
    ///
    /// 改ざん・破損を疑わせる強い主張なので、両側を最後まで読めて比べた結果にだけ使う
    /// （読めなかったものは [`VerifyUnreadable`](Self::VerifyUnreadable)。#879 の教訓）。
    VerifyMismatch,
    /// 運べたが、コピー後の検証で出所か宛先を**読めず**、比べられなかった。
    VerifyUnreadable { detail: FailureDetail },
    /// 運べたが、ファイル単位の着地を名指せない転送（サーバー内コピー）だったので検証して
    /// いない。黙って飛ばすと「検証を選んだのに検証されていない」が見えなくなる。
    NotVerified,
}

/// 失敗の原因（#1904）。**訳せるものと訳せないものを分ける。**
///
/// 一覧の理由の列には両方が並ぶ——ローカル経路は OS が名乗った文言、FS 跨ぎは
/// [`AppError`](crate::domain::error::AppError) が理由を持つ。後者を
/// `to_string()` で潰すと、`Display` が返す**英語固定の開発者向け文字列**
/// （`#[error("Permission denied: {0}")]`）がそのまま画面へ出る。表示は
/// `ErrorPresenter::localize_parts` を通す規約（#1652）なので、解決に必要な
/// `(キー, 引数)` のまま運ぶ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureDetail {
    /// 訳せない文言（OS が返したメッセージ）。そのまま出す。
    Raw(String),
    /// アプリのエラー。表示のたびに現在のロケールで解決する。
    ///
    /// 文字列へ潰さず `(キー, 引数)` で持つのは、**結果を持ち回ると言語切り替えに
    /// 追随しない**から（`ViewPlaceholder` と同じ理由）。
    Localized {
        key: &'static str,
        args: Vec<(&'static str, crate::domain::error::ErrorDetail)>,
    },
}

impl FailureDetail {
    /// [`AppError`](crate::domain::error::AppError) から組む。写像の源は
    /// `message_key()` / `message_args()` の 1 か所だけ（ここで再列挙しない）。
    pub fn of(error: &crate::domain::error::AppError) -> Self {
        Self::Localized {
            key: error.message_key(),
            args: error.message_args(),
        }
    }

    /// 説明を持たない失敗（原因を名乗れなかったもの）。
    pub fn none() -> Self {
        Self::Raw(String::new())
    }
}

/// 削除・上書き失敗の原因になり得る、ファイルを掴んでいるプロセス 1 件（#1348）。
///
/// infrastructure の Restart Manager 照会が引く。名前が取れないケース（サービス等）もある
/// ため `name` は空になり得る——表示側は [`format_lock_holders`] で `"PID n"` に落とす。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolder {
    pub pid: u32,
    pub name: String,
}

/// [`LockHolder`] の一覧を、利用者への一言で表示できる形へ畳む。
///
/// 各要素は `"名前 (PID n)"`。名前が空（前後の空白を落として空）なら `"PID n"` だけにする
/// ——Restart Manager がサービスやシステムプロセスに空文字列を返すことがあるため。
/// 5 件を超えたら先頭 5 件までにして `", …"` を付ける。ロックしているプロセスは Explorer の
/// 複数タブや常駐ツールで簡単に 2 桁になり得るので、一言に収まらない一覧をそのまま並べると
/// 本来伝えたい「開いているものを閉じてほしい」が読めなくなる。
pub fn format_lock_holders(holders: &[LockHolder]) -> String {
    const MAX_SHOWN: usize = 5;
    let truncated = holders.len() > MAX_SHOWN;
    let shown = &holders[..holders.len().min(MAX_SHOWN)];
    let mut parts: Vec<String> = shown
        .iter()
        .map(|h| {
            let name = h.name.trim();
            if name.is_empty() {
                format!("PID {}", h.pid)
            } else {
                format!("{} (PID {})", name, h.pid)
            }
        })
        .collect();
    if truncated {
        parts.push("…".to_string());
    }
    parts.join(", ")
}

/// ネイティブコピー 1 回ぶんの実績（#1720 / #1854 / #1904）。
///
/// [`WritableFileSystem::copy_items_partial`] が返す。**方針は載せない**——ここに在るのは
/// 「この転送で何が起きたか」だけで、それを使うかどうかはジョブ層が設定を見て決める。
/// 設定（`file_operations.preserve_dir_timestamps`）を FS 境界の向こうへ渡すと、宛先 FS の
/// 中に「設定 OFF でも日時が戻る」経路を作りかねない。
///
/// **移動も同じ型を返す**（#1904）。[`reproduced_dir_times`](Self::reproduced_dir_times) が
/// 埋まるのは宛先 FS が階層を作り直したときだけで、移動は既存オブジェクトの親を付け替える
/// ——Google Drive のサーバーサイド移動もフォルダー id をそのまま動かすので、器が新しく
/// 作られることが無い。かつては「常に空の欄を `move_items_partial` へ足しても意味を持たない」
/// として型を分けていたが、[`unfinished`](Self::unfinished) は移動でも同じだけ意味を持つ
/// ——**運ばれなかった項目は、コピーより移動でこそ知りたい**（出所が消えたのか残ったのかが
/// そこで決まる）。空の欄 1 つと引き換えに、同じ問いへの答えを 2 つの型に割らない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeCopyOutcome {
    /// トップレベル項目ごとの実宛先（#560 / #1720）。実宛先を捕捉できない FS では空。
    pub dests: Vec<TransferDest>,
    /// この転送が**再現した**フォルダーの `(実宛先, 出所の更新日時)`（#1854）。
    ///
    /// **親が必ず子より先**に並ぶ（[`transfer_timestamps::apply_modified`] が逆順に適用する
    /// ための前提）。埋めるのは、サーバーサイド転送でフォルダーを受け付けず
    /// **器の作成＋配下のコピー**で階層を再現する FS（Google Drive。#1844）だけ。器を作った
    /// のは FS 自身なので、`create_dir` が返した実 id をそのまま持てる——転送前に採った相対
    /// セグメント列から指す形（[`transfer_timestamps::collect_source_dir_times`]）は、フラット
    /// id 系では合成したパスが無効な id になるため成立しない。
    ///
    /// 収集に往復は増えない。出所の更新日時は、器を作るために元から引いているメタデータと
    /// 配下の列挙が返した値をそのまま使う。
    ///
    /// [`transfer_timestamps::apply_modified`]:
    ///     crate::application::job_manager::transfer_timestamps::apply_modified
    /// [`transfer_timestamps::collect_source_dir_times`]:
    ///     crate::application::job_manager::transfer_timestamps::collect_source_dir_times
    pub reproduced_dir_times: Vec<(PathBuf, SystemTime)>,
    /// **宛先に届かなかった項目**（#1904）。スキップ・失敗を区別して持つ。
    ///
    /// `dests` の裏返しではない——`dests` はトップレベル項目ごとの実宛先（Undo の材料）で、
    /// こちらは配下の葉も含む「運ばれなかったもの」の列。捕捉に対応しない FS は空を返し、
    /// 呼び出し側は「取れなかった」として扱う（空＝全部運べた、ではない）。
    pub unfinished: Vec<UnfinishedItem>,
    /// シェルが実際に書いた `(出所, 実宛先)` の対（#1387。コピー後の検証の材料）。
    ///
    /// 配下を含み、**フォルダーも含む**（ファイルだけへの絞り込みはジョブ層の仕事）。
    /// `None` は、この FS がファイル単位の着地を名指せないこと（サーバー内コピーなど）と、
    /// 呼び出し側が要求しなかったこと（`copy_items_partial` の `collect_verify_pairs` が偽）を表す。
    /// `Some(空)` は「1 件も書かなかった」を表し、`None` とは別の意味を持つ。
    pub verify_pairs: Option<Vec<VerifyPair>>,
    /// 着地をファイル単位で名指せない転送（サーバー内コピー）が、**実際に送った**トップレベル
    /// 項目の出所（投入した `srcs` の要素そのもの。#1387）。
    ///
    /// コピー後の検証が「未検証」として報せる材料。
    ///
    /// - `Some(list)`: FS が実際に送った項目を控えた（衝突でスキップした項目は入らない）。
    /// - `None`: この FS は控えていない。呼び出し側は安全側に倒し、転送が成功したなら
    ///   投入した項目の全件を「未検証」として扱う（控えない FS を黙って成功させない）。
    ///
    /// `Default` は `None`。
    pub server_copied: Option<Vec<PathBuf>>,
}

impl NativeCopyOutcome {
    /// 階層を再現しない FS の実績（`dests` だけを持つ）。
    pub fn from_dests(dests: Vec<TransferDest>) -> Self {
        Self {
            dests,
            reproduced_dir_times: Vec::new(),
            unfinished: Vec::new(),
            verify_pairs: None,
            server_copied: None,
        }
    }
}

/// `Result<Vec<TransferDest>, _>` を「実績」と「結果」の対へ開く（#1720）。
///
/// `Err` は実績を持てないので空の実績になる。部分成功を返せる FS が
/// [`WritableFileSystem::copy_items_partial`] を override するときの**既定側**の意味を
/// 1 か所に置くための関数で、既定実装 2 つが同じ変換を書き写さないようにする。
pub fn split_transfer_result(
    result: Result<Vec<TransferDest>, AppError>,
) -> (Vec<TransferDest>, Result<(), AppError>) {
    match result {
        Ok(dests) => (dests, Ok(())),
        Err(e) => (Vec::new(), Err(e)),
    }
}

/// 削除でごみ箱に送られたトップレベル項目 1 件の捕捉結果（#563）。
///
/// `src` は削除した元パス（Redo の再削除・進捗表示に使う）、`trash` は OS がごみ箱内に
/// 作成したシェルパス（Undo の復元に使う。`restore_items` が再パースできる形式）。
///
/// [`WritableFileSystem::delete_items`] がトップレベル項目ごとに返す。ごみ箱内パスを
/// 捕捉できない FS（クラウド等）は空 `Vec` を返し、呼び出し側はそれを非可逆
/// （Undo 対象外）として扱う。
///
/// ID ベースでごみ箱送りが ID を変えない FS（Google Drive）は `trash == src` を返す。
/// 復元は [`WritableFileSystem::restore_trashed`]（#2712）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedItem {
    pub src: PathBuf,
    pub trash: PathBuf,
}

/// 削除が**実際に何をしたか**（#1764）。
///
/// `Result` は「成功」と「実績」を同じ枠に載せているので、`Err` にすると消えた分が
/// ジョブ層へ届かない——履歴に何も載らず、直後の Undo が**一つ前の無関係な操作**を
/// 取り消す（#1720 と同じ失敗条件）。実績はこちらへ分けて必ず返す。
///
/// **3 つの枠は役割が違う。**
///
/// - [`trashed`](Self::trashed) … **復元の材料**。捕捉できたごみ箱内パスで、Undo の鍵になる。
/// - [`deleted`](Self::deleted) … **消えたものの同一性**。材料を持たない FS でも埋まる。
/// - [`deleted_any`](Self::deleted_any) … **実変更の印**。同一性を名指しできない実変更でも真。
///
/// 件数で「消えたか」を測ってはいけないのはこのため（#1757）——空の `trashed` は「何も
/// 起きなかった」ではなく「材料が無い」を意味することがある（恒久削除はごみ箱内パスが
/// そもそも生まれず、捕捉非対応の FS は成功しても空を返す）。
///
/// # なぜ `deleted` と `deleted_any` を兼ねないか
///
/// 兼ねると**どちらかの側で必ず嘘になる**。`deleted` は消費者（履歴の絞り込み・タグ追従）が
/// 「この項目に触ってよい」と読む枠なので**控えめ**でなければならない——実際には残っている
/// 項目を載せると、実在するファイルのタグが黙って消える。一方 `deleted_any` は「履歴を
/// 飛び越えさせない」ための枠なので**強気**でなければならない——名指しできないだけで実体が
/// 失われていることがある（フォルダーの配下だけ消えた／捕捉そのものが立たなかった）。
///
/// したがって `deleted_any == true && deleted.is_empty()` は正常な状態で、「何かは失われたが
/// どれとは言えない」を表す。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteOutcome {
    /// 捕捉できたトップレベル項目の `(元パス, ごみ箱内パス)`。捕捉非対応の FS・恒久削除は空。
    pub trashed: Vec<TrashedItem>,
    /// **消えたと確かに言えるトップレベル項目**（呼び出し側が渡したパスのまま）。
    pub deleted: Vec<PathBuf>,
    /// この削除で実体が 1 件以上消えたか。[`deleted`](Self::deleted) が空でも真になりうる。
    pub deleted_any: bool,
}

impl DeleteOutcome {
    /// 何も起きなかった（実績なし）。
    pub fn none() -> Self {
        Self::default()
    }

    /// 削除の実績を組む。**この規則は 1 か所にしか置かない**（各 FS が書き写すと片方だけ
    /// 直し忘れる。#1645 の教訓）。
    ///
    /// - `Ok` は**そのグループの全件を消した**という [`WritableFileSystem::delete_items`] の
    ///   契約なので、捕捉の有無を問わず `requested` 全件が実績になる。件数から導くと、
    ///   捕捉非対応の FS の成功した削除が「何も起きなかった」に化ける（#1757）。
    /// - `Err` のときだけ実際の材料を見る。`deleted` は**名指しできたものだけ**、`destroyed`
    ///   は**名指しできない実変更があったか**（フォルダーの配下だけ消えた等）。
    pub fn from_progress(
        requested: &[PathBuf],
        deleted: Vec<PathBuf>,
        destroyed: bool,
        trashed: Vec<TrashedItem>,
        result: &Result<(), AppError>,
    ) -> Self {
        if result.is_ok() {
            return Self {
                trashed,
                deleted: requested.to_vec(),
                deleted_any: true,
            };
        }
        Self {
            trashed,
            deleted_any: destroyed || !deleted.is_empty(),
            deleted,
        }
    }

    /// **復元の材料を持たない FS**（クラウド・接続型）の実績を組む。
    /// 意味は [`from_progress`](Self::from_progress) と同じで、材料が無い分だけ短い。
    pub fn without_material(
        requested: &[PathBuf],
        deleted: Vec<PathBuf>,
        destroyed: bool,
        result: &Result<(), AppError>,
    ) -> Self {
        Self::from_progress(requested, deleted, destroyed, Vec::new(), result)
    }
}

/// ごみ箱からの復元の実績（#1784）。
///
/// # なぜ `Result` と別に返すか
///
/// 復元はシェルの `undelete` verb に委ねるので、**戻り値が「やったか」を表さない**。ごみ箱が
/// 空でも、衝突ダイアログをキャンセルされても `Ok` が返る（#1765 で `SHEmptyRecycleBin` /
/// `delete` verb について実測したのと同じ形）。`Result` だけを見て履歴へ積むと、何もして
/// いない操作で `Z` が塞がれる——`Opaque` は取り消せないので `perform_undo` が消費せず、
/// **その手前の Undo へ永久に届かなくなる**。
///
/// # なぜ枠が 1 つだけか
///
/// 復元は逆操作を持たない `Opaque` として積む（元の場所を取り出す機構を持たないし、
/// 「すべて元に戻す」は対象がシェルの列挙結果で逆操作の対象集合を持てない）。記録に要るのは
/// **1 件でも実際に戻ったか**だけなので、削除の [`DeleteOutcome`] のような「材料」「同一性」は
/// 要らない。印は**強気に**立てる——確認そのものに失敗したものを「何も起きなかった」へ
/// 畳むと、直後の `Z` が一つ前の無関係な操作を取り消す（#1764 と同じ規則）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// この復元で 1 件でも実体が元の場所へ戻ったか。
    pub restored_any: bool,
}

/// サーバー側ごみ箱からの復元（[`WritableFileSystem::restore_trashed`]、#2712）の項目別の実績。
///
/// [`RestoreOutcome`] の「1 件でも」では足りない——Undo は**項目ごとの結末**で履歴を動かす。
/// - `restored`: 戻せた項目（渡されたパスのまま）。Redo 側の記録へ移す（A 失敗・B 成功で
///   記録全体を Undo 側へ戻すと、戻った B が Redo に載らない）。
/// - `gone`: [`AppError::PathNotFound`] で返った項目＝ごみ箱からも確かに無い（もう戻せない）。
///   記録から外す。外さないと同じ記録が Undo スタックの先頭に居座り、`Z` が永久に同じ
///   エラーを返して、それより古い履歴へ届かない。
///
/// それ以外の失敗・キャンセルで未処理の項目はどちらにも入らない（一時的な失敗かもしれないので、
/// 記録に残して再試行できるようにする）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrashRestoreOutcome {
    pub restored: Vec<PathBuf>,
    pub gone: Vec<PathBuf>,
}

impl RestoreOutcome {
    /// 何も起きなかった（実績なし）。
    pub fn none() -> Self {
        Self::default()
    }

    /// 1 件以上戻った。
    pub fn restored() -> Self {
        Self { restored_any: true }
    }
}

/// 恒久削除を保証できない FS へ恒久削除を要求されたときのエラー（#862）。
///
/// [`WritableFileSystem::delete_items_permanently`] と
/// [`delete_items_permanently_partial`](WritableFileSystem::delete_items_permanently_partial)
/// の両方が返すので 1 か所に置く——文言が割れると、呼び出し側が経路によって別の理由を見る。
pub fn unsupported_permanent_delete_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support permanent delete",
    ))
}

/// ごみ箱からの復元に対応しない FS へ [`WritableFileSystem::restore_trashed`] を要求された
/// ときのエラー（#2712）。
pub fn unsupported_trash_restore_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support trash restore",
    ))
}

/// `Result<Vec<TrashedItem>, _>` を「実績」と「結果」の対へ開く（#1764）。
///
/// 部分成功を返せる FS が [`WritableFileSystem::delete_items_partial`] を override するときの
/// **既定側**の意味を 1 か所に置くための関数で、既定実装 2 つが同じ変換を書き写さないように
/// する（[`split_transfer_result`] と同じ役割）。既定は部分成功を表せないので、`Err` の実績は
/// 空になる。
pub fn split_delete_result(
    requested: &[PathBuf],
    result: Result<Vec<TrashedItem>, AppError>,
) -> (DeleteOutcome, Result<(), AppError>) {
    match result {
        Ok(trashed) => (
            DeleteOutcome::from_progress(requested, Vec::new(), false, trashed, &Ok(())),
            Ok(()),
        ),
        Err(e) => (DeleteOutcome::none(), Err(e)),
    }
}

/// 転送した項目を宛先のどこへ置くか（#1645 / #1479）。
///
/// 選択を [`TransferSource`] へ組み立てるときに 1 回だけ効き、以降はジョブ層が
/// [`TransferSource::rel_dir`] と [`TransferSource::dest_name`] だけを見る。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TransferPlacement {
    /// 宛先ディレクトリの直下へ置く（従来の配置）。
    #[default]
    Flat,
    /// 一覧が載せた所在（[`FileItem::relative_dir`]）を**名前へ畳んで**宛先の直下へ置く
    /// （集中複写 / 集中移動。あふw 相当。#1479）。
    ///
    /// [`KeepFolders`](Self::KeepFolders) と対の向きで、**収集は同じ・配置だけが違う**。
    /// あちらは所在をサブフォルダーとして切り、こちらは所在を区切り文字で連結して名前の頭に
    /// 付ける（`2024\a.txt` → `2024_a.txt`）。散在した項目を 1 か所へ集めつつ、由来の階層を
    /// 名前として残し、別フォルダーの同名ファイル同士が衝突しないようにする。
    ///
    /// 所在を載せていない一覧（通常のフォルダー・`pinned://`）では [`Flat`](Self::Flat) と
    /// 同じ結果になる。区切り文字は設定で変えられる（`AppConfig::flatten_separator`）。
    Flatten,
    /// 一覧が載せた所在（[`FileItem::relative_dir`]）を宛先の下に再現する
    /// （階層再現コピー / 移動。PPx `-keepdir` 相当）。
    ///
    /// **所在を決めるのは列挙する側**という [`FileItem::relative_dir`] の契約にそのまま乗る。
    /// 選択のパスから共通祖先を割り出す形は採らない——フラット ID のクラウド FS
    /// （`gdrive://{id}` / `box://{id}`）では親を辿れず、ドライブや FS が混ざれば祖先自体が
    /// 存在しない。所在を載せていない一覧（通常のフォルダー・`pinned://`）では
    /// [`Flat`](Self::Flat) と同じ配置になる。
    KeepFolders,
}

/// 転送の入口でフォルダーを展開する指示（#1984 / #1439）。ジョブ層が `group_transfer_items` の
/// 前で行う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Descend {
    /// 配下全階層のファイルを 1 件 1 項目へ展開し、宛先で名乗る名前を `separator` で畳む
    /// （#1984 集中複写 / 集中移動）。
    Flatten { separator: char },
    /// 直下の子（ファイルもフォルダーも）をそのまま 1 件 1 項目にして親へ運び、空になった器を
    /// 消す（#1439 引き上げ）。名前は畳まない。
    Lift,
}

/// フォルダーの配下を絞る条件（#2229 / #1451 / #1406）。[`TransferSource::subtree`] に載る。
#[derive(Clone, Debug)]
pub enum SubtreeFilter {
    /// 保持フィルター（#2229）/ 条件付きコピー・移動（#1451）の包含マスク。照合語に
    /// **一致するものだけ**を配下から運ぶ。
    Include(String),
    /// 除外パターン（#1406）。配下のうち一致する項目を運ばない。
    Exclude(crate::domain::exclude_patterns::ExcludePatterns),
}

/// コピー/移動の対象 1 件（#1644）。
///
/// `path` は**その項目を持つ FS の境界形**、`name` は進捗ダイアログ用の表示名（#467。
/// `gdrive://{id}` のようにパスから実名を導けない FS で使う）、`fs` はその項目の**出所 FS**。
///
/// # なぜ FS を項目ごとに持つのか
///
/// 合成一覧（`pinned://`、将来の `tag://`）の項目は**それぞれ別の場所の実体**を指しており、
/// 1 回の選択がローカルとクラウドにまたがりうる。ジョブ側は
/// `group_transfer_items` で FS ごとに束ね直して実行するので、
/// 転送の可否判定（[`evaluate_drop`](crate::domain::drop_target::evaluate_drop)）も
/// **項目ごとの FS** を見なければ答えを間違える——「いずれか 1 つが読み取り専用なら move 不可」
/// と「宛先と同じ FS の項目についてだけ自己/子孫を見る」は、代表 1 つでは表せない。
///
/// 単一 FS の呼び出し元（通常の一覧・ツリー・`CF_HDROP`）は [`Self::all_from`] で作る。
///
/// # 宛先の下で切るサブフォルダー（#1645）
///
/// `rel_dir` は宛先ディレクトリの下に切るサブフォルダーの**セグメント列**で、空なら宛先直下
/// （従来の平坦な配置）。階層再現コピー（PPx `-keepdir` 相当）だけがここを埋める。
/// ジョブ側は `(出所 FS, rel_dir)` で束ね直し、グループごとに `dest/rel_dir` を作ってから
/// 既存の一括転送へ渡す。
///
/// # 宛先で名乗る名前（#1479）
///
/// `dest_name` は宛先に置くときの名前で、`None` なら出所の名前のまま（従来）。集中複写 /
/// 集中移動（[`TransferPlacement::Flatten`]）だけがここを埋める。
#[derive(Clone)]
pub struct TransferSource {
    pub path: PathBuf,
    pub name: String,
    pub fs: Arc<dyn FileSystem>,
    /// 宛先の下に切るサブフォルダーのセグメント列（#1645）。空 ＝ 宛先直下。
    ///
    /// 各セグメントは [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name)
    /// を満たす実名でなければならない。作るのは [`Self::with_rel_dir`] だけにしてあり、
    /// そこで満たさない綴りを落とす。
    pub rel_dir: Vec<String>,
    /// 宛先で名乗る名前（#1479）。`None` ＝ 出所の名前のまま。
    ///
    /// [`is_generatable_name`](crate::domain::file_name::is_generatable_name) を満たす名前で
    /// なければならない。作るのは [`Self::with_flattened_name`] と [`Self::with_new_name`]
    /// （#1473 別名でコピー / 移動）の 2 つだけにしてあり、そこで満たさない綴りを落とす
    /// （[`rel_dir`](Self::rel_dir) と同じ構え）。**`rel_dir` より条件が厳しい**
    /// ——あちらは既にある名前を宛先の 1 段として指すだけだが、こちらは**新しい名前を作る**ので、
    /// Windows が許さない綴り（`* ? " < > |` 等）を作らない側へ倒す（レビュー P2）。
    pub dest_name: Option<String>,
    /// 転送の入口でフォルダーを展開する指示（#1984 / #1439）。`None` ＝ 展開しない。
    ///
    /// [`Descend::Flatten`] は「配下全階層のファイルを 1 件 1 項目へ展開し、宛先で名乗る名前を
    /// `separator` で畳む」（集中複写 / 集中移動）。[`Descend::Lift`] は「直下の子をそのまま
    /// 1 段上へ運ぶ」（#1439 引き上げ）——1 段だけで名前は畳まない。どちらも展開そのものは
    /// ジョブ層が `group_transfer_items` の**前**で行う——ローカル同士のネイティブ転送
    /// （`copy_items_partial`）はトップレベル項目のままシェルへ渡るので、`copy_one_item` の
    /// 中で降りる形ではその経路を通らない。
    ///
    /// 載せるのは `apply_placement`（[`TransferPlacement::Flatten`] かつディレクトリの項目）
    /// だけ。ファイルへ載せないのは、`is_redundant_transfer` が降下対象を「決して冗長でない」
    /// と扱うため——ファイルにも載せると、出所の親を宛先にした素の転送が門番を素通りする。
    pub descend: Option<Descend>,
    /// フォルダーの配下を絞る条件（[`SubtreeFilter`]）。`Some` ならこの条件で配下を絞って
    /// 展開する——[`SubtreeFilter::Include`] は保持フィルター（#2229）/ 条件付きコピー・
    /// 移動（#1451）の照合語、[`SubtreeFilter::Exclude`] は除外パターン（#1406。配下で
    /// 一致する項目を運ばない。展開は `flatten_descend` が行う）。
    ///
    /// トップレベルでファイルそのものに付いていても絞らない——利用者が明示的に選んだ項目は
    /// 条件の有無に関わらず運ぶ。載せるのはフォルダーの項目だけ（UI 側の規約）。
    /// **例外（#2577）**: 条件付きの操作（#1451 / #2240）の条件がメタデータ条件（`width:` 等）を
    /// 含むときは、UI スレッドで値を読めないため直接選んだファイルにも包含マスクを載せ、展開
    /// （`flatten_descend::expand_descended`）がそのマスクを評価して不一致のファイルを落とす。
    /// メタデータ条件を読まないマスクがファイルに付いていても従来どおり絞らない。
    /// [`Descend::Lift`] と併用しても無視される（引き上げは配下を列挙する操作ではない）。
    pub subtree: Option<SubtreeFilter>,
}

impl TransferSource {
    /// 全項目が同一 FS の `(パス列, 表示名列)` から項目列を作る。
    ///
    /// 表示名が足りない分はパスの `file_name()` で埋める（呼び出し元が名前を持たない
    /// `CF_HDROP` 経路のため）。配置は宛先直下（`rel_dir` は空）。
    pub fn all_from(
        paths: Vec<PathBuf>,
        mut names: Vec<String>,
        fs: &Arc<dyn FileSystem>,
    ) -> Vec<Self> {
        names.resize_with(paths.len(), String::new);
        paths
            .into_iter()
            .zip(names)
            .map(|(path, name)| {
                let name = if name.is_empty() {
                    path.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                } else {
                    name
                };
                Self {
                    path,
                    name,
                    fs: fs.clone(),
                    rel_dir: Vec::new(),
                    dest_name: None,
                    descend: None,
                    subtree: None,
                }
            })
            .collect()
    }

    /// 一覧が載せた所在（[`FileItem::relative_dir`]）を、宛先の下に切るサブフォルダーとして
    /// 載せる（#1645）。`None` なら宛先直下のまま。
    ///
    /// **受け取るのは [`RelativeLocation`] であって表示用の文字列ではない。** 連結済みの文字列を
    /// 区切りで割り直すと、名前に区切りを置ける FS（Google Drive）で境界を取り違える
    /// ——理由は [`RelativeLocation`] の説明にある。
    ///
    /// セグメントに [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name)
    /// を満たさない綴りが 1 つでもあれば**所在ごと捨てて宛先直下へ置く**。名前に `:` や区切りを
    /// 許す FS から来た所在は、宛先ではフォルダー名にできない（`report.pdf:x` は代替データ
    /// ストリーム、`a/b` は 2 段）。半端に整形して**別の場所へ書く**より、従来どおりの配置へ
    /// 倒して同名衝突を上書き確認へ委ねるほうが安全側になる。
    pub fn with_rel_dir(mut self, rel: Option<&RelativeLocation>) -> Self {
        self.rel_dir = rel.map(placement_segments).unwrap_or_default();
        self
    }

    /// **検証済みの**セグメント列をそのまま写す（#1645）。
    ///
    /// 使うのは次の 2 つだけ:
    ///
    /// - Undo/Redo が記録から前向き転送を組み直す経路。記録に載っている列は
    ///   [`Self::with_rel_dir`] を通っており、実名としての検査は済んでいる。所在の文字列は
    ///   記録に残らない（FS ごとの区切りを含む表示用の形なので、往復させる価値が無い）ため、
    ///   そこへ `with_rel_dir` を通す形にはできない。
    /// - 自動仕分け（#1368）。列は宛先の直下にある仕分け先フォルダーの名前 1 段で、照合
    ///   （`similar_name`）と投入元の両方が
    ///   [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name) で絞っている。
    pub fn with_rel_segments(mut self, rel_dir: Vec<String>) -> Self {
        self.rel_dir = rel_dir;
        self
    }

    /// 一覧が載せた所在（[`FileItem::relative_dir`]）を**名前へ畳んで**載せる（#1479）。
    /// `None`（所在なし）や畳めない所在なら出所の名前のまま。
    ///
    /// 名前は [`Self::name`] ではなく引数の `name` から組む——[`Self::name`] は進捗ダイアログ用の
    /// 表示名で、フラット id の FS では実名と一致しない保証が無い。呼び出し側が一覧の項目名を
    /// 渡す。
    ///
    /// 判断の実体は [`flatten_name`]。
    pub fn with_flattened_name(
        mut self,
        rel: Option<&RelativeLocation>,
        name: &str,
        separator: char,
    ) -> Self {
        self.dest_name = rel.and_then(|rel| flatten_name(rel, name, separator));
        self
    }

    /// **検証済みの**宛先名をそのまま写す（#1479）。使うのは Undo/Redo が記録から前向き転送を
    /// 組み直す経路だけで、理由は [`Self::with_rel_segments`] と同じ。
    pub fn with_dest_name(mut self, dest_name: Option<String>) -> Self {
        self.dest_name = dest_name;
        self
    }

    /// 利用者が打った**新しい名前**を宛先名として載せる（#1473 別名でコピー / 移動）。
    ///
    /// [`is_generatable_name`](crate::domain::file_name::is_generatable_name) を満たさなければ
    /// `None`——集中複写（[`Self::with_flattened_name`]）が満たさない綴りを「出所の名前のまま」
    /// へ倒すのに対し、こちらは**利用者が名指しした名前**なので黙って元の名前で運ぶわけには
    /// いかず、呼び出し側が断って知らせる。検査を 1 か所に置くのは `dest_name` の契約
    /// （検証済みの名前しか載らない）を守るため。
    pub fn with_new_name(self, name: &str) -> Option<Self> {
        crate::domain::file_name::is_generatable_name(name)
            .then(|| self.with_dest_name(Some(name.to_string())))
    }

    /// 転送の入口で展開する指示を載せる（#1984 / #1439）。`None` なら展開しない（従来）。
    ///
    /// 載せるのは `apply_placement` 1 か所。指示であって材料ではないので、検証は無い
    /// ——区切りの綴りは `AppConfig::flatten_separator` が 1 か所で解いた後の値が来る。
    pub fn with_descend(mut self, descend: Option<Descend>) -> Self {
        self.descend = descend;
        self
    }

    /// フォルダーの配下を絞る条件を載せる（[`SubtreeFilter`]、#2229 / #1451 / #1406）。
    /// `None` なら絞らない（従来）。
    pub fn with_subtree(mut self, subtree: Option<SubtreeFilter>) -> Self {
        self.subtree = subtree;
        self
    }

    /// 保持フィルター（#2229）/ 条件付きコピー・移動（#1451）の照合語。[`SubtreeFilter::Include`]
    /// のときだけ `Some`（[`SubtreeFilter::Exclude`] や未設定なら `None`）。
    pub fn include_mask(&self) -> Option<&str> {
        match &self.subtree {
            Some(SubtreeFilter::Include(mask)) => Some(mask.as_str()),
            _ => None,
        }
    }

    /// 項目列からパスだけを取り出す（宛先判定・進捗表示など、FS を要さない用途）。
    pub fn paths(sources: &[Self]) -> Vec<PathBuf> {
        sources.iter().map(|s| s.path.clone()).collect()
    }
}

/// 所在を宛先で切るサブフォルダー列へ直す（[`TransferSource::with_rel_dir`] の実体）。
///
/// 1 つでも宛先で実名にできないセグメントがあれば空を返す（＝宛先直下）。
///
/// # 絶対所在は配置に使わない（#1772）
///
/// 起点を持たない一覧（タグ集約 `tag://{id}`）の所在は絶対で、宛先の下に再現しても意味が
/// 無い——一覧は素のコピー / 移動へ倒す（`docs/dev/specs/ui/tags.md`）。
///
/// **これを「`C:` が実名にならないこと」に頼らない。** 以前はセグメント列の先頭が `C:` に
/// なるおかげで下の実名検査が落としていたが、それは偶然であって規則ではなかった——
/// 割り戻せない頭を [`RelativeLocation::root`] へ移した時点で残りは `work` / `docs` と
/// いう実名として通ってしまう（#1757 の「ガードとして効いていたのが偶然なら、形を変えた
/// 時点でその偶然は消える」）。だから所在の側の宣言で落とす。
fn placement_segments(rel: &RelativeLocation) -> Vec<String> {
    if rel.root().is_some() {
        return Vec::new();
    }
    if rel
        .segments()
        .iter()
        .any(|s| !crate::domain::fs_boundary_path::is_plain_child_name(s))
    {
        log::warn!(
            "所在 {:?} に宛先で実名にできないセグメントがあるため宛先直下へ置く",
            rel.display()
        );
        return Vec::new();
    }
    rel.segments().iter().map(|s| s.to_string()).collect()
}

/// `srcs` の `index` 番目が**宛先で名乗る名前**を返す（#1479）。
///
/// `dest_names` を受け取る FS 実装が「この項目は改名するのか」を決める唯一の場所。列ごと
/// `None`（改名しない呼び出し）・要素ごと `None`（この項目は出所の名前のまま）・範囲外
/// （呼び出し元が短い列を渡した）のいずれも `fallback` へ倒す。
///
/// **各実装が `get` と 2 段の `Option` を書き下ろさない**ためにここへ出してある——同じ 3 分岐を
/// 6 つの FS で書くと、1 つだけ範囲外を `panic` にする実装が混ざる。
pub fn dest_name_at(dest_names: Option<&[Option<String>]>, index: usize, fallback: &str) -> String {
    dest_names
        .and_then(|names| names.get(index))
        .and_then(|name| name.clone())
        .unwrap_or_else(|| fallback.to_string())
}

/// [`dest_name_at`] の「**付け直す名前**」版（#1479）。出所と同じ名前なら `None`。
///
/// `new_name: Option<&str>`（`None` ＝ 名前を変えない要求）という形で改名を受ける provider
/// 経路——クラウドの `copy_one` / `move_one`、WebDAV の `Destination`、S3 のキー——はこちらを
/// 使う。「両方残す」の別名（衝突解決）と同じ引数へ合流するので、**先に衝突解決の別名を見て、
/// 無いときだけこちらへ倒す**こと。
pub fn dest_rename_at(
    dest_names: Option<&[Option<String>]>,
    index: usize,
    source_name: &str,
) -> Option<String> {
    dest_names
        .and_then(|names| names.get(index))
        .and_then(|name| name.as_deref())
        .filter(|name| *name != source_name)
        .map(str::to_string)
}

/// 所在を名前の頭へ畳んだ宛先名を組む（[`TransferSource::with_flattened_name`] の実体、#1479）。
///
/// `2024\Q1` に在る `a.txt` は、区切りが `_` なら `2024_Q1_a.txt` になる。畳めないときは
/// `None` ＝ 出所の名前のまま。
///
/// # 組むのはセグメント列から
///
/// [`RelativeLocation::display`] を使わない。あちらは FS ごとの区切りで連結した**表示用**の値
/// で、名前に区切りを置ける FS（Google Drive）では `2024/Q1` という 1 つのフォルダーが 2 段に
/// 見える（#1772 / #1645 レビュー P2）。セグメント列が正。
///
/// # 畳まない 3 つの場合
///
/// 1. **絶対所在**（[`RelativeLocation::root`] を持つ。タグ集約 `tag://{id}`, #1772）。
///    ドライブレターやサーバー URL を名前の頭に付けても意味が無い。[`placement_segments`] が
///    階層再現で落とすのと同じ判断で、**同じ理由なので同じ場所では書かない**——あちらは
///    セグメント列を返す関数で、こちらは名前を組む関数。
/// 2. **所在が空**（起点直下）。畳むものが無いので出所の名前のまま。
/// 3. **組んだ名前が宛先でファイル名にならない**。判定は
///    [`is_generatable_name`](crate::domain::file_name::is_generatable_name) の 1 か所で、
///    `/` `\` `:` だけでなく `* ? " < > |`・制御文字・末尾のドット / スペース・255 UTF-16 単位
///    超えまで見る（#1479 レビュー P2）。**`is_plain_child_name` では足りない**——Google Drive
///    はフォルダー名に `*` を置けるので、`a*b` に在る `x.txt` を畳んだ `a*b_x.txt` があちらの
///    検査を通ってしまい、ローカルへの転送が新名の時点で失敗する。半端に整形して**別の名前で
///    書く**より、従来どおりの名前へ倒して衝突を上書き確認へ委ねるほうが安全側
///    （[`TransferSource::with_rel_dir`] と同じ構え）。
fn flatten_name(rel: &RelativeLocation, name: &str, separator: char) -> Option<String> {
    if rel.root().is_some() || rel.segments().is_empty() {
        return None;
    }
    let parts: Vec<&str> = rel.segments().iter().map(|s| s.as_ref()).collect();
    let flattened = join_flattened(&parts, name, separator);
    if flattened.is_none() {
        log::warn!(
            "所在 {:?} と名前 {name:?} を区切り {separator:?} で畳むと宛先で名前にならないため出所の名前のまま置く",
            rel.display()
        );
    }
    flattened
}

/// 頭の列と名前を区切りで連結し、**宛先で名前にできる綴りのときだけ**返す（#1479 / #1984）。
///
/// 畳んだ名前を作る経路は 2 つ（一覧が載せた所在から畳む #1479 と、マークしたフォルダーの
/// 配下から畳む #1984）あるが、**綴りの検査はここ 1 か所**にしてある。2 か所に置くと、
/// 片方だけ検査を緩めたときに Windows が許さない名前が黙って作られる。
fn join_flattened(parts: &[&str], name: &str, separator: char) -> Option<String> {
    let mut flattened = String::new();
    for part in parts {
        flattened.push_str(part);
        flattened.push(separator);
    }
    flattened.push_str(name);
    if !crate::domain::file_name::is_generatable_name(&flattened) {
        return None;
    }
    Some(flattened)
}

/// 降下集約（#1984）で、マークしたフォルダーの配下のファイルが**宛先で名乗る名前**を組む。
///
/// - `base` … マークしたフォルダーが宛先で名乗る名前。畳んだ名前
///   （[`TransferSource::dest_name`]。検索結果のように一覧が所在を載せている場合）か、
///   載せていなければ**FS が返した実名**。呼び出し側（ジョブ層）が決める。
/// - `sub_dirs` … そのフォルダーから見た、そのファイルの所在の名前の列。直下なら空。
/// - `name` … ファイルの実名。
///
/// 起点は**マークしたフォルダーの親**（＝一覧の起点）に取る。フォルダー自身の名前を
/// 頭に残すのは、別々のフォルダーの同じ相対位置にある同名ファイルを割るため——
/// `img/a/x.png` と `doc/a/x.png` を両方マークして 1 つの宛先へ集めても衝突しない。
///
/// `None` は「畳めない＝出所の名前のまま宛先直下へ置く」。半端に整形して別の名前で書くより、
/// 従来どおりの配置へ倒して同名衝突を上書き確認へ委ねるほうが安全側になる
/// （[`TransferSource::with_rel_dir`] と同じ構え）。
pub fn descended_flatten_name(
    base: &str,
    sub_dirs: &[String],
    name: &str,
    separator: char,
) -> Option<String> {
    let mut parts: Vec<&str> = Vec::with_capacity(sub_dirs.len() + 1);
    parts.push(base);
    parts.extend(sub_dirs.iter().map(String::as_str));
    let flattened = join_flattened(&parts, name, separator);
    if flattened.is_none() {
        log::warn!(
            "器 {base:?} と所在 {sub_dirs:?} と名前 {name:?} を区切り {separator:?} で畳むと宛先で名前にならないため出所の名前のまま置く"
        );
    }
    flattened
}

/// 降下集約（#1984）の転送で、ジョブが実際にトップレベルとして扱った項目 1 件の配置（#2033）。
///
/// 記録側（`build_transfer_record`）が Undo / Redo の配置をここから写す。**綴りを割って導く形の
/// 置き換え**——#2030 は実績パスの `strip_prefix` で導いていたが、それが成立するのは境界パスの
/// セグメントが復号済みの実名である FS だけだった。展開時（`expand_descended`）に FS が返した
/// 実名をそのまま運べば、パーセントエンコード済みの URL（SharePoint / OneDrive / Dropbox）でも
/// 親子に包含関係の無いフラット id（Google Drive / Box）でも同じ経路で扱える。
#[derive(Debug, Clone)]
pub struct DescendedPlacement {
    /// 宛先で名乗った名前（[`TransferSource::dest_name`]）。`None` ＝ 出所の名前のまま。Redo が使う。
    pub dest_name: Option<String>,
    /// 宛先の下に切ったサブフォルダー（[`TransferSource::rel_dir`]）。Redo が使う。
    pub dest_rel_dir: Vec<String>,
    /// 出所での居場所。**`None` ＝ 導けない**で、記録側はそれを見て転送ごと非可逆へ倒す。
    pub origin: Option<DescendOrigin>,
    /// 投入したトップレベル項目の FS 境界パス（[`TransferSource::path`]）。展開しなかった
    /// 項目では自分自身。タグ追従（#1319）が投入時の表（キーはトップレベルの出所パス）から
    /// 子のキーを組むための結び。
    pub top_src: PathBuf,
}

/// 降下集約で運ばれた項目が**出所でどこに居たか**（#2033）。move の Undo の戻し先になる。
#[derive(Debug, Clone)]
pub struct DescendOrigin {
    /// **投入したトップレベル項目の親**（＝ move の戻し先 `src_parent`）から見た、その項目の親
    /// までの実名セグメント列。空 ＝ 戻し先の直下。
    pub rel_dir: Vec<String>,
    /// 出所での実名。`TransferSource::name`（進捗ダイアログ用の表示名）ではなく、列挙 /
    /// `get_item` が返した名前を使う。
    pub name: String,
}

impl std::fmt::Debug for TransferSource {
    /// `fs` はトレイトオブジェクトで `Debug` を持たないため、インスタンス同一性の代わりに
    /// ポインタを出す（グループ分けの検証でどの FS だったかを追えるようにする）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferSource")
            .field("path", &self.path)
            .field("name", &self.name)
            .field("fs", &Arc::as_ptr(&self.fs).cast::<()>())
            .field("rel_dir", &self.rel_dir)
            .field("descend", &self.descend)
            .finish()
    }
}

/// OS シェルのアクション（実行、プロパティ表示など）を実行するための能力
pub trait ShellActionFileSystem: Send + Sync {
    /// デフォルトのアクション（通常は「開く」）でアイテムを実行します
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// 「編集」アクションでアイテムを開きます
    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// OSのプロパティダイアログを表示します
    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// ごみ箱内のアイテムを元のパスへ復元します（IContextMenu 経由）
    ///
    /// **実績を [`RestoreOutcome`] で別に返す**（#1784）。理由はそちらのドキュメントのとおりで、
    /// `Result` は「やったか」を表さない。Undo 由来の復元は実績を要さない（pending 文脈が
    /// 履歴を決める）ので捨ててよい。
    fn restore_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>);

    /// ごみ箱の**全項目**を元のパスへ復元します（#1326）。
    ///
    /// [`restore_items`](Self::restore_items) と違い復元対象のパスを受け取らない。ごみ箱の
    /// 列挙そのものが対象の決定なので、一覧ビューに見えている項目（表示フィルターで減りうる）
    /// ではなく**シェルの列挙結果**を使う。実績を別に返す理由は
    /// [`restore_items`](Self::restore_items) と同じ。
    fn restore_all_items(&self, window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>);

    /// ごみ箱を空にします（#1326）。
    ///
    /// 恒久削除だがアプリ側では確認しない。シェルが件数入りの確認ダイアログと進捗表示を
    /// 出すため、自前の確認を重ねると同じ問いを 2 回することになる。
    ///
    /// **実績を [`DeleteOutcome`] で別に返す**（#1765）。この経路はジョブを起こさない同期実行で
    /// 完了通知を持たないため、履歴へ積むかどうかはここで返す実績だけが決める。シェルの確認を
    /// キャンセルしても `Ok` が返る（`SHEmptyRecycleBin` は
    /// `HRESULT_FROM_WIN32(ERROR_CANCELLED)` を返し、実装がそれを成功として畳む）ので、
    /// **`Result` だけを見ると「何もしていない操作」で `Z` が塞がれる**。
    ///
    /// 返る実績のうち意味があるのは [`DeleteOutcome::deleted_any`] だけ——対象を名指ししない
    /// 操作なので [`deleted`](DeleteOutcome::deleted) は常に空になる。
    fn empty_recycle_bin(&self, window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>);

    /// ごみ箱内の**選択項目**を恒久削除します（シェルの `delete` verb, #1600）。
    ///
    /// 名前を [`WritableFileSystem::delete_items_permanently`] と揃えないのは、**別物だから**。
    /// あちらは任意の FS の項目をごみ箱を経由せず消す操作で、ごみ箱の中では成立しない
    /// （`ShellFileSystem` は `as_writable()` を持たない）。同名にすると、どちらを指しているか
    /// 呼び出し側の型を追わないと分からなくなる。
    ///
    /// [`WritableFileSystem::delete_items`](WritableFileSystem::delete_items) ではなくここに
    /// あるのは、ごみ箱の項目を消せるのがシェル名前空間の verb 経由だけだから。項目の
    /// 実体パス（`C:\$Recycle.Bin\…\$R…`）をローカル FS で消すと、対になる `$I…`
    /// （元のパスと削除日時のメタデータ）が取り残される。`ShellFileSystem` に
    /// `WritableFileSystem` を実装しないのはこの理由に加え、**ごみ箱項目に `rename` verb が
    /// 無い**ため（実測の verb は `undelete` / `cut` / `delete` / `properties` の 4 つだけ）。
    ///
    /// **確認はシェルが出すのでアプリ側では重ねない**（[`empty_recycle_bin`](Self::empty_recycle_bin)
    /// と同じ扱い）。`CMIC_MASK_FLAG_NO_UI` を立てても確認ダイアログは抑止されない（実測）。
    /// そのダイアログは「はい」でも「いいえ」でも `InvokeCommand` が `Ok` を返すため、
    /// **戻り値からキャンセルと成功は区別できない**。`Err` になるのは verb の実行自体に
    /// 失敗したとき、および `paths` の一部がごみ箱に見つからなかったときだけ。
    ///
    /// だから**実績は戻り値ではなく実体を見て決める**（#1765）。`InvokeCommand` は同期で、
    /// 返った時点で消えた項目の実体（`C:\$Recycle.Bin\…\$R…`）は既に無い（実測）。
    /// [`DeleteOutcome`] を `Result` と**別枠で**返すのは、一部がごみ箱に見つからず `Err` に
    /// なるときでも、消えた分の実績が呼び出し側へ届かなければならないため（#1764 と同じ理由。
    /// 届かないと直後の Undo が一つ前の無関係な操作を取り消す）。
    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>);
}

/// ファイルを外部アプリ／ブラウザーで開くための Web URL を提供する能力（#857 / #858）。
///
/// OS シェルで直接実行できない FS（クラウド）が実装する。実行（Enter / ダブルクリック）は
/// まず [`ShellActionFileSystem`] を試し、無ければこの能力へフォールバックする。
///
/// **URL は用途ごとに 2 本に分かれる**（#858）。同じ項目でもデスクトップ Office に渡すべき
/// URL とブラウザーに渡すべき URL が別物になるサービスがあるため:
///
/// - 個人用 OneDrive: Office 用は WebDAV エンドポイント `https://d.docs.live.net/{CID}/{path}`
///   （ブラウザーで開くと認証を求められるかダウンロードになる）、ブラウザー用は Graph の `webUrl`
/// - Google Drive / Dropbox / Box: ブラウザー用しか存在しない（`document_url` は既定の `Err`）
/// - SharePoint / OneDrive for Business: 項目パス自体が両方を兼ねる
///
/// どちらも「取得に API 呼び出しを要する FS がある」ため失敗しうる同期メソッドとする。
/// URL を持たない項目は `Err` を返す（`Ok("")` は返さない）。
pub trait WebOpenableFileSystem: Send + Sync {
    /// `path`（FS 境界のパス）を **既定ブラウザーで表示する**ための `https://` URL を返す。
    ///
    /// この能力を公開する FS は必ず実装する（ブラウザー表示は最後のフォールバック先であり、
    /// これが無いと実行が無反応になるため）。
    fn browser_url(&self, path: &Path) -> Result<String, AppError>;

    /// `path` を **デスクトップ Office で開く**ための直リンク（`https://`）を返す。
    ///
    /// [`crate::domain::office_uri::office_open_uri`] が `ms-excel:ofe|u|<url>` 等に包む前提の
    /// URL で、ドキュメント実体を指していなければならない（Web ビューアー URL は不可）。
    /// 直リンクを持たないサービスは既定のまま（`Err`）にしておけば、実行はブラウザー経路へ
    /// フォールバックする。
    fn document_url(&self, _path: &Path) -> Result<String, AppError> {
        Err(AppError::ExternalOpenUnavailable)
    }
}

/// 本体バイトを持たない項目を、**別の形式へ変換して**書き出す能力（#1874）。
///
/// Google Drive のネイティブ形式（`application/vnd.google-apps.*`）だけが実際に引き受ける。
/// Drive 上でしか実体を持たないため [`FileSystem::open_read`] は 403 になり（#1868）、
/// 中身を外へ運ぶには `files/{id}/export?mimeType=…` を撃つしかない。
///
/// # `open_read` に混ぜない理由
///
/// 変換は**コピーの意味論を「同じものを運ぶ」から「変換して書き出す」へ変える**。宛先には
/// 拡張子の付いた別の名前ができ、バイト列は出所と一致しない。これが意味を持つのは
/// [`FileSystem::open_read`] を通る 5 経路のうち**コピーと外部への D&D／貼り付けだけ**で、
/// 残る 3 つ——ハッシュ検証（変換後のバイト列を検証しても出所の同一性を言えない）・
/// ファイル分割（分割したいのは持っていないバイト列ではない）・重複走査（変換結果どうしを
/// 比べても Drive 上の重複は分からない）——は**変換されないほうが正しい**。
///
/// `open_read` を書き換えると 5 経路が一律に変換へ倒れる。能力を別に立てて
/// [`FileSystem::as_exportable`] を見に行った経路だけが変換する形にすれば、どの経路が
/// 変換するかが**分岐ではなく型で**決まる。
///
/// # 2 つのメソッドは対で読む
///
/// [`export_plan`](Self::export_plan) が `Some` を返す項目は、必ず
/// [`open_export`](Self::open_export) で開けなければならない。計画だけ返して開けない実装は、
/// **宛先の名前を変えてから失敗する**——利用者から見ると「拡張子の付いた名前で失敗した」に
/// なり、何が起きたのか分からない。
pub trait ExportableFileSystem: Send + Sync {
    /// `name` の項目が変換して書き出すものなら、その計画。**そのまま運べる項目は `None`**。
    ///
    /// 判定材料は**列挙が既に運んできた 2 つだけ**——往復を足さない。呼ぶのは
    /// `copy_one_item`（`get_item` の直後）と D&D の記述子収集（`list_directory` が返した値を
    /// そのまま）で、どちらも項目のメタデータを手にしている。ここで 1 往復増やすと、
    /// **変換の対象でないファイル 1 件ごとにも**その往復が乗る。
    ///
    /// [`FileItem`] ではなく 2 つの材料で受けるのは、D&D の収集が [`FileItem`] を保持して
    /// いないため（相対表示名へ畳んだ軽い型で持ち回る）。**呼び出し側に材料を答えさせる**のは
    /// [`BoxItemKind::from_item`](crate::domain::cloud_web_url::BoxItemKind::from_item) と
    /// 同じ形（#1873）。
    ///
    /// 種別は [`FileItem::subkind`] が運んでくる。`gdrive://{id}` は不透明 id で mime を
    /// 含まないため、パスから引き直すことはできない。
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan>;

    /// [`export_plan`](Self::export_plan) が返した計画に沿って本体を開く。
    ///
    /// 戻り値の `Option<u64>` は**応答が名乗った実バイト数**（`Content-Length`）。
    /// 一覧の [`FileItem::size`] は使えない——Drive はネイティブ形式にも `size` を返すが、
    /// それは本体バイトの量ではなく、`export` の実バイト数とは桁が違う（実測 2026-08-26:
    /// document の一覧値 25,403 に対し docx は 3,032,344 ＝約 119 倍）。ここで採れなければ
    /// `None` を返し、呼び出し側は「総量不明」として扱う——**推測した値で埋めない**。
    fn open_export(
        &self,
        path: &Path,
        plan: &ExportPlan,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError>;
}

/// サーバーサイドの検索 API で配下を検索する能力（#1301）。
///
/// クラウド（OneDrive / SharePoint / Dropbox / Box / Google Drive）は自前の検索エンドポイントを
/// 持ち、多くは本文も索引している。これを使えば `search://` の再帰走査（1 フォルダーにつき
/// 1 往復）が 1 リクエストのページングに変わり、同時に内容検索（`content:`, #800）も成立する。
///
/// **能力の宣言はこの trait だけが持つ。** 検索バックエンド側に「どのサービスが何に対応して
/// いるか」の表を置くと、実装の宣言と二重管理になって必ずドリフトする。バックエンドは
/// [`FileSystem::as_searchable`] と [`supports_search`](Self::supports_search) の答えにのみ従い、
/// 偽なら再帰走査へフォールバックする。
pub trait SearchableFileSystem: Send + Sync {
    /// `base`（FS 境界の表記）を起点に `query` をサーバーサイド検索で引き受けられるか。
    ///
    /// **`base` も見る**のは、配下限定検索の可否がサービスによっては起点に依存するため。
    /// Google Drive の `q` は `'{id}' in parents`（直下のみ）しか書けず、サブツリー限定に
    /// できない——ドライブルートが起点のときだけ「限定不要」として成立する。
    ///
    /// 表現できない条件は偽を返すこと（黙って落とさない）。空フォルダー条件
    /// （`empty:folders`, #941）は配下の再帰的な構成を見ないと決まらず、どのサービスの
    /// 検索 API でも表現できない。
    ///
    /// **認証状態を見てはならない**（[`SearchBackendProvider::supports`] と同じ理由）。
    /// 未ログインは検索を実行する時点で通常のナビゲーションと同じエラーとして現れる。
    ///
    /// [`SearchBackendProvider::supports`]: crate::domain::search_backend::SearchBackendProvider::supports
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool;

    /// `base` 配下を検索し、一致した項目を `sink` へ流す。
    ///
    /// 呼び出し元は [`supports_search`](Self::supports_search) が真のときのみ呼ぶ。契約は
    /// [`FileSystem::list_directory`] と同じで、結果は 1 回以上のバッチで渡し、`cancel` が
    /// セットされたら `Err(AppError::OperationCancelled)` を返してよい。**ページごとに
    /// push しキャンセルを見ること**——検索は全ページ揃うまで待つと逐次表示にならない。
    ///
    /// 返す `FileItem.path` は、その FS が `list_directory` / `open_read` へそのまま渡せる
    /// 形でなければならない（検索結果からの操作はすべて基底 FS へ委譲されるため）。
    ///
    /// サーバーの語義は [`SearchQuery`] と一致しない（`type:` や `after:` を正確に表現
    /// できない、語の分かち書きが違う 等）。**メタデータ条件の最終判定は呼び出し元の
    /// [`SearchMatcher`](crate::domain::virtual_path::SearchMatcher) が行う**ので、実装は
    /// 「サーバーで絞れるだけ絞る」でよく、絞り切れなくてもよい。
    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;
}

/// [`WritableFileSystem::remove_empty_dir`] の結果（#2029）。
///
/// `Removed` = 消した。`Unsupported` = この FS はこの原語を持たない（何もしていない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyDirRemoval {
    /// 空のディレクトリを実際に消した。
    Removed,
    /// この FS はこの原語を持たない。呼び出し側は「消せなかった」ではなく「対応していない」
    /// として扱う（何もしていないので状態は変わっていない）。
    Unsupported,
}

/// [`WritableFileSystem::rename_batch`] の結果（#2346）。
///
/// `Result` と分けてあるのは、**エラーで終わっても一部は改名されている**から。`?` で抜けると
/// 改名できた分が履歴（Undo）へ載らない。
#[derive(Debug)]
pub struct RenameBatchOutcome {
    /// 実際に改名できた項目の添字（`items` 内。昇順）。
    pub renamed: Vec<usize>,
    /// 改名できた項目のうち、**FS が実際の宛先を知っている**ものの宛先（添字 → パス。#2353）。
    ///
    /// 計画上の名前（親 + 新しい名前）と違うことがある——ローカルのシェル経路は
    /// `FOF_RENAMEONCOLLISION` で、既存の `b.txt` へ改名すると `b (2).txt` を作る。Undo が
    /// 計画上の `b.txt` を戻すと、**衝突した他人のファイル**を改名してしまう（実測）。
    ///
    /// 載っていない項目は「計画どおり」とみなす。実宛先を報告できない FS（既定の逐次実装）で
    /// 計画上のパスを埋めないのは、ID ベースの FS では計画上のパスの組み方が呼び出し側ごとに
    /// 違い、ここで決め打ちすると呼び出し側の組み方を上書きしてしまうため。
    pub actual_paths: std::collections::HashMap<usize, PathBuf>,
    /// 最初の失敗またはキャンセル。全件成功なら `None`。
    pub error: Option<AppError>,
}

/// [`WritableFileSystem::rename_batch`] の新しい名前が何かの意図（#2366）。
///
/// 名前の検証をどこまで厳しくするかを決める。異常名（末尾ピリオド / スペース、裸の予約名）は
/// 「作らせない」が「実在するなら戻せる」でなければならず、同じ検証では両立しない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameIntent {
    /// 利用者がこれから作る名前。作成時の検証で弾く。
    NewName,
    /// Undo で改名前に実在した名前へ戻す。実在した以上、名前の形では弾かない（#2366）。
    RestoreName,
}

/// [`WritableFileSystem::rename_batch`] の既定実装の本体（#2346）。項目ごとに `rename` を呼ぶ
/// 逐次実行で、各項目の前に `cancel` を見て、最初の失敗で停止する。
///
/// 関数に出してあるのは、`rename_batch` を上書きする FS（テスト用モックを含む）が
/// **上書きしない分の挙動をここへ委ねられる**ようにするため（既定の挙動を写して持つと、
/// 既定実装を直したときに片方だけ取り残される）。
///
/// `intent` を受け取らないのは、異常名の規則（[`RenameIntent`]）がローカル FS 固有で、
/// 既定の `rename` にはそれを緩める手段が無いため。
pub fn rename_batch_sequentially<F: WritableFileSystem + ?Sized>(
    fs: &F,
    items: &[(PathBuf, String)],
    owner: Option<isize>,
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
) -> RenameBatchOutcome {
    let mut renamed = Vec::new();
    for (index, (target, new_name)) in items.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return RenameBatchOutcome {
                renamed,
                actual_paths: Default::default(),
                error: Some(AppError::OperationCancelled),
            };
        }
        match fs.rename(target, new_name, owner) {
            Ok(()) => {
                renamed.push(index);
                if let Some(p) = progress {
                    p(ProgressInfo {
                        total_items: items.len(),
                        processed_items: renamed.len(),
                        total_bytes: 0,
                        processed_bytes: 0,
                        current_item_name: new_name.clone(),
                        byte_scope: ByteProgressScope::Item,
                    });
                }
            }
            Err(err) => {
                return RenameBatchOutcome {
                    renamed,
                    actual_paths: Default::default(),
                    error: Some(err),
                };
            }
        }
    }
    RenameBatchOutcome {
        renamed,
        actual_paths: Default::default(),
        error: None,
    }
}

/// Operations that modify the file system
pub trait WritableFileSystem: Send + Sync {
    /// Create a directory named `name` directly under `parent_path`.
    ///
    /// **`name` は連結せずに渡すこと**（#1855）。以前はここが「作るフォルダー自身のフルパス」
    /// 1 本で、実装側が `Path::file_name()` / `Path::parent()` で名前と親へ割り戻していた。
    /// **フラット id 系の FS では、その割り戻しが名前の中の区切りで壊れる**——Google Drive は
    /// 項目名に `/` と `\` を許すので、`join_child("PARENT_ID", "a/b")` が組んだ
    /// `PARENT_ID/a/b` は名前 `b`・親 `PARENT_ID/a`（実在しない id）に割れ、`POST /files` が
    /// 404 になる。同じトレイトの [`create_file`](Self::create_file) /
    /// [`rename`](Self::rename) / [`resolve_existing`](Self::resolve_existing) は最初から
    /// 名前を別引数で受けており、`create_dir` だけがこの形から外れていた。
    ///
    /// パスベースの FS（ローカル・SFTP / FTP / WebDAV・S3・Graph・Dropbox）では `/` `\` が
    /// 本物の区切りなので、実装側が [`join_child`] で連結し直してよい。区切りを含む名前を
    /// 弾くのはここの仕事ではない——**受け付けるかはサーバーが決める**。
    ///
    /// Returns the **real path / id** of the created directory — the location that was
    /// actually created, which may or may not equal `{parent_path}/{name}`. Path-based
    /// file systems may normalize it (`LocalFileSystem` turns a drive-relative `X:new`
    /// into `X:\new`, #958); id-based clouds (Google Drive) return the newly assigned id.
    /// Callers must use this value as the parent of any children copied into it, never a
    /// synthesized `{parent}/{name}` (that would be an invalid id there, and an
    /// un-normalized path would carry a broken separator).
    ///
    /// **呼ぶのは [`create_dir`](Self::create_dir) だけ。** 直に呼ぶと空の名前を弾く関門を
    /// 飛ばすことになる。
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError>;

    /// [`create_dir_impl`](Self::create_dir_impl) の唯一の入口。**空の名前をここで弾く**
    /// （#1871）。
    ///
    /// 空はどの FS にも存在し得ない名前なので、受け付けるかをサーバーに委ねる余地が無い
    /// （区切りを含む名前とはそこが違う——あちらは Drive では正当な実名なので、境界で一律に
    /// 落としてはいけない）。にもかかわらず素通しすると、**落ち方が FS ごとに割れる**うえに
    /// 一部は落ちすらしない:
    ///
    /// - **S3 は黙って別のものを作る。** `join_key` が空の名前を吸収するため、マーカーの
    ///   キーがバケット直下では `/` だけ・キー配下では**親自身のキー**になる。前者は `/` と
    ///   いう名前の実体を残し、後者は何も増えないのに成功として報告される
    /// - ローカルは `C:\a`.join("") が `C:\a\` になり、`file_name()` が `a` へ化けて
    ///   **利用者が打っていない名前**で `AlreadyExists("a")` を出す
    /// - WebDAV は親を `MKCOL` して 405、SFTP / FTP は親を `mkdir` して EEXIST
    ///
    /// 関門を提供メソッドへ置くのは、実装が 7 本あり、各所へ書き写すと 1 か所直した時点で
    /// 残りが取り残されるから（#1753 / #1794 の `resolve_context` と同型）。
    ///
    /// **オーバーライドしないこと。**
    fn create_dir(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if name.is_empty() {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-no-folder-name",
            )));
        }
        self.create_dir_impl(parent_path, name, owner)
    }

    /// Whether a file entity must be created (to obtain a write handle / real id)
    /// before bytes can be written via [`open_write`](Self::open_write).
    ///
    /// Default `false` (path-based file systems write directly to the target path).
    /// Id-based clouds (Google Drive) return `true`: the cross-FS copy path then
    /// calls [`create_file`](Self::create_file) first and writes to the returned id.
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// 境界パスの区間が表示名でなく項目の同一性（MEGA のノードハンドル）で、書き込みで着いた項目の
    /// 境界パスを [`landed_identity`](Self::landed_identity) で引き直せる FS か（#2763）。
    ///
    /// 真なら、跨 FS のストリーミング転送（`copy_one_item`）は実績（頂点と配下の着地）を必ず同一性の
    /// 形で記録し、配下の着地も控える。タグ追従はその実績から宛先キーを組む——ジョブ層が書き込み前に
    /// 組む `親/名前` の合成パスは、この FS では一覧の行のキーにならない。
    fn reports_landed_identity(&self) -> bool {
        false
    }

    /// `written`（`open_write` に渡したパス）へ書いて着いた項目の、同一性の形の境界パス（#2763）。
    /// 導けなければ `None`。[`reports_landed_identity`](Self::reports_landed_identity) が真の FS だけが
    /// 実装する。**書き込みを終えた同じスレッドで、次の書き込みの前に**呼ぶ（その書き込みを指す）。
    /// **通信しない**（書き込みの直後に手元の状態から引く）。フォルダーは `create_dir` の戻り値が
    /// 既に同一性の形なので呼ばない。
    fn landed_identity(&self, _written: &Path) -> Option<PathBuf> {
        None
    }

    /// Whether this filesystem can perform a native, same-instance transfer
    /// (server-side / OS-level [`copy_items`](Self::copy_items) /
    /// [`move_items`](Self::move_items)) instead of streaming bytes through
    /// `cross_fs_copy_items`.
    ///
    /// Default `true`. A writable filesystem with no native transfer
    /// implementation returns `false`, which routes even same-instance copies
    /// through the streaming path just like a cross-filesystem copy.
    fn supports_native_transfer(&self) -> bool {
        true
    }

    /// Whether, when carrying a file within the same instance
    /// ([`is_same_filesystem`]), the source read must be closed before the write
    /// can start (#2796).
    ///
    /// Default `false`. When `true`, the streaming transfer first reads the whole
    /// source into a temporary file and drops the reader before opening the
    /// destination. WPD accepts only one request per device at a time and rejects
    /// `begin_upload` / renames (the set-aside rename of an overwrite) with
    /// `ERROR_BUSY` while a download stream is still open.
    fn needs_source_closed_before_write(&self) -> bool {
        false
    }

    /// Whether a native [`move_items`](Self::move_items) of `srcs` into `dest`
    /// rewrites the data (copy then delete) instead of relinking it in place
    /// (#2621).
    ///
    /// A move that rewrites the data can leave a damaged destination behind,
    /// so a verified move routes it through "copy → verify → delete only the
    /// matched sources" instead of handing the whole move to the native call
    /// (which deletes the sources before anything can be compared).
    ///
    /// Default `false`: moves that complete inside one account's server are
    /// not verified (most relink the item; S3's is a server-side copy +
    /// delete, which never passes the bytes through this process either).
    /// The local filesystem answers `true` when any source sits on a different
    /// volume than `dest`. When in doubt, answer `true` — the cost is a slower
    /// move, not a lost source.
    fn native_move_rewrites_data(&self, _srcs: &[PathBuf], _dest: &Path) -> bool {
        false
    }

    /// If an item named `name` already exists directly under `dir`, return its
    /// real path / id (the handle to overwrite); otherwise `None`.
    ///
    /// Default `Ok(None)`: path-based file systems rely on the cross-FS copy
    /// orchestrator's generic `exists(synthesized_path)` check instead. Id-based
    /// clouds (Google Drive) override this to list `dir` and match by name,
    /// since a synthesized path is not a valid id (`exists` would always be false).
    fn resolve_existing(&self, _dir: &Path, _name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// Create a new file
    /// Returns the path of the created file
    ///
    /// `owner` is the parent window for any confirmation / elevation UI the shell shows.
    /// Only user-initiated creations pass it; creations in the middle of a transfer pass
    /// `None` (#2344).
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError>;

    /// Rename an item
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError>;

    /// 管理者の権限の確認・UAC を**出さずに**改名する（#2347）。権限が足りなければ昇格を
    /// 提案せずアクセス拒否で失敗する。
    ///
    /// 用途は「後続の書き込みが昇格できない」と分かっている手順の前段——リンクで置き換える
    /// ときの退避（`job_manager::jobs::replace_existing_with_link`）。リンクの作成は直接 API で
    /// 昇格できないので、退避だけ昇格させると利用者が承認しても作成で止まり、巻き戻しでもう一度
    /// 承認を求めることになる。
    ///
    /// 既定は [`rename`](Self::rename)（owner なし）。昇格の UI を出すのはシェル経由で改名する
    /// ローカル FS だけで、そこだけが override する。
    fn rename_without_elevation(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        self.rename(target, new_name, None)
    }

    /// 複数項目を改名する（一括リネーム。#2346）。`items` は `(対象, 新しい名前)`。
    ///
    /// 戻り値は**実際に改名できた項目の添字**と最初のエラー（[`RenameBatchOutcome`]）。
    ///
    /// 既定実装は項目ごとに [`rename`](Self::rename) を呼ぶ逐次実行で、各項目の前に `cancel` を
    /// 見て、**最初の失敗で停止**する（成功分は `renamed` に残る。自動ロールバックはしない）。
    /// 成功するたびに `progress` へ完了件数を送る。
    ///
    /// `intent` は新しい名前の検証の厳しさ（[`RenameIntent`]）。既定実装は使わない（異常名の
    /// 規則はローカル FS 固有）。
    ///
    /// ローカル FS は 1 回のシェル操作にまとめて上書きする（#2346）。項目ごとに操作を分けると、
    /// 管理者の権限が要る場所では「名前を変更するには管理者の権限が必要です」の確認と UAC が
    /// 項目数だけ出る。まとめると確認は 1 回（「すべてに適用」つき）で済む。その代わり
    /// 「1 件目の失敗で止まる」は**この既定実装だけの性質**になり、ローカル FS は失敗があっても
    /// 利用者の選択（スキップ / 続行）でシェルが残りを続ける。
    fn rename_batch(
        &self,
        items: &[(PathBuf, String)],
        _intent: RenameIntent,
        owner: Option<isize>,
        cancel: Option<&AtomicBool>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> RenameBatchOutcome {
        rename_batch_sequentially(self, items, owner, cancel, progress)
    }

    /// batch delete
    ///
    /// `names` は `paths` と同順の表示名（`names[i]` が `paths[i]` の実名）。進捗ダイアログに
    /// 出す名前として使う。階層パスの FS は `paths` から `file_name()` で実名を導けるため無視
    /// してよいが、Google Drive はフラットな `gdrive://{id}` パスから実名を復元できないため、
    /// 選択時点で保持していた実名をここで受け取り進捗に表示する（#467）。
    ///
    /// 削除したトップレベル項目ごとに `(元パス, ごみ箱内パス)`（[`TrashedItem`]）を返す。ごみ箱内
    /// パスは Delete の Undo（復元）の鍵になる（#563）。ごみ箱内パスを捕捉できない FS（恒久削除・
    /// クラウド等）は空 `Vec` を返し、呼び出し側はその削除を非可逆（Undo 対象外）として扱う。
    ///
    /// ID ベースでごみ箱送りが ID を変えない FS（Google Drive）は `trash == src` を返し、
    /// 復元は [`restore_trashed`](Self::restore_trashed)（#2712）。
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError>;

    /// [`delete_items`](Self::delete_items) の「**失敗しても実績を返す**」版（#1764）。
    ///
    /// 削除は 1 回で全項目を扱うため、**エラーで終わっても一部は消えている**でありうる
    /// （シェルは 1 件でも積めれば `PerformOperations()` が成功し、積めなかった項目だけが
    /// 取りこぼしとして返る。クラウドは 1 件ずつ消していく途中で落ちる）。`Err` にすると
    /// 消えた項目が [`DeleteOutcome`] ごとジョブ層へ届かず、履歴に何も載らないまま
    /// 直後の Undo が**一つ前の無関係な操作**を取り消す（#1720 / #1758 と同じ失敗条件）。
    ///
    /// 既定は [`delete_items`](Self::delete_items) への委譲（成功＝全件・失敗＝実績なし）。
    /// **部分成功を返せる FS だけが override する**。ジョブ層はこちらを呼ぶこと。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        split_delete_result(
            paths,
            self.delete_items(paths, names, owner, progress_callback, cancellation_token),
        )
    }

    /// [`create_file`](Self::create_file) が**既存の実体を変えない**と保証できるか（#1391 / #2627）。
    ///
    /// 同じ名前が既にあるとき、次のどちらかで返せるなら真:
    ///
    /// - (a) 既存に触らず `AppError::AlreadyExists` を返す。
    /// - (b) 既存とは**別の新しい実体**を作ってそのハンドルを返す（Google Drive: 同名でも別 id に
    ///   なる。既存は変わらず、後始末は返した id だけを消すので他者の物に触れない。同名が並ぶ点は
    ///   検証側が `Ambiguous` で扱う）。
    ///
    /// **既存を空にする・既存のハンドルを返す**実装は不可。
    ///
    /// **既定は `false`（保証できない）**。`create_file` の契約は「作る」だけで、既存の実体の
    /// 扱いは FS ごとに違う。条件を付けない作成（SFTP の `CREATE | TRUNCATE`、FTP の空の STOR、
    /// WebDAV / S3 の空の PUT）は**既存のファイルを空にして成功を返す**。各 FS は条件付き
    /// 作成（SFTP の `O_EXCL`・WebDAV / S3 の `If-None-Match: *`・Graph の `conflictBehavior=fail`・
    /// Dropbox の `strict_conflict`）で既存を拒否することを実装と実測で確かめた場合だけ `true` を
    /// 宣言する（#2627）。FTP は標準の排他的作成が無いので `false` のまま。
    ///
    /// WebDAV / S3 / SFTP の保証は、**サーバーが条件付き要求（`If-None-Match` / `O_EXCL`）を
    /// 正しく扱う**ことが前提。条件を無視するサーバーでは既存を上書きしうる（確認したのは
    /// wsgidav / Nextcloud / MinIO / OpenSSH。#2627）。
    ///
    /// 「作ったものだけを自分の物として後始末する」処理（チェックサムファイルの作成）はこれが
    /// 真の FS でしか成り立たない。偽の FS で同じことをすると、確認と作成の間に現れた他者の
    /// ファイルを切り詰め、失敗時には消す。
    fn supports_exclusive_create(&self) -> bool {
        false
    }

    /// この FS が「ごみ箱を経由しない恒久削除」を保証できるか（#862）。
    ///
    /// **既定は `false`（保証できない）**。`true` を宣言してよいのは、
    /// [`delete_items_permanently`](Self::delete_items_permanently) が確実に復元不能な削除に
    /// なる FS だけ:
    ///
    /// - `LocalFileSystem`: `FOF_ALLOWUNDO` を外して削除する（override 済み）
    /// - WebDAV / SFTP / FTP: プロトコルにごみ箱の概念が無く、削除は常に恒久
    /// - Google Drive: `DELETE /files/{id}`（完全削除用。通常削除は trash へ送る、#2712）は
    ///   trash をバイパスして完全削除する
    ///
    /// 逆に、通常の削除がサーバー側のごみ箱送りになる FS は `false` のままにすること
    /// （OneDrive / SharePoint の `DELETE driveItem` は recycle bin 行き、Box の
    /// `DELETE /files|folders/{id}` と Dropbox の `files/delete_v2` は trash 行き）。
    /// ここで嘘をつくと、UI が「元に戻せません」と断言し Undo 文脈も捨てる一方で実際には
    /// 復元可能、というズレが生じる。呼び出し側（UI）はこの宣言が `false` の FS では
    /// 恒久削除を要求せず、通常削除へ倒す。
    fn supports_permanent_delete(&self) -> bool {
        false
    }

    /// `path` の項目の通常削除を**仮想ごみ箱**（ローカルの退避フォルダーへの移動。#1434）に
    /// 置き換えてよいか。既定は `false`＝opt-in。
    ///
    /// 真を宣言してよいのは、(1) 通常削除が恒久で、サーバー / OS 側に NextFiler が戻せる
    /// ごみ箱が無く、かつ (2) パスから元の親を導ける（パス型の）FS だけ。ID ベースの FS
    /// （Google Drive 等。サーバー側ごみ箱で戻す、#2712）や、削除がサーバー側のごみ箱送りになる FS は
    /// 偽のままにする。
    ///
    /// 項目ごとに変わりうる（`LocalFileSystem` は場所＝UNC・ネットワークドライブ・リムーバブルか
    /// で決まる）ので、FS 全体の宣言である `supports_permanent_delete` と違い `path` を取る。
    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        false
    }

    /// `delete_items` がサーバー側ごみ箱へ送り、返した [`TrashedItem::trash`] を
    /// [`restore_trashed`](Self::restore_trashed) で元へ戻せるか（#2712）。**既定は `false`**。
    ///
    /// 真を宣言してよいのは、ごみ箱送りの結果から復元の鍵（[`TrashedItem::trash`]）を得られる FS
    /// だけ。Google Drive は trash してもファイル ID が変わらないので鍵が元パスと同じになる。
    /// 復元 API を持たない FS や、鍵を得られない FS は偽のままにする。
    /// 嘘をつくと、Undo が復元できない項目を「戻せる」と履歴に積む。
    fn supports_trash_restore(&self) -> bool {
        false
    }

    /// サーバー側ごみ箱の項目を元へ戻す（#2712）。`items` は [`delete_items`](Self::delete_items) が
    /// 返した [`TrashedItem`]。`src` は削除前の元パス（復元前に元の場所の衝突を確かめるため）、
    /// `trash` は復元の鍵（FS が項目を指すのに使う）。Google Drive のように `trash == src` の FS
    /// もあれば、鍵が元パスと別物になる FS もある。
    ///
    /// 戻り値の [`TrashRestoreOutcome`] は**鍵（`trash`）で**返す（履歴の照合が鍵で行われるため）。
    ///
    /// **途中で失敗しても残りを続ける**。項目別の実績を [`TrashRestoreOutcome`] で返し、
    /// 失敗があれば**最初の失敗**を `Err` で返す（実績は `Result` と別に返す。#1784）。
    /// キャンセルは各項目の前に確認する。
    ///
    /// `names` は [`delete_items`](Self::delete_items) と同じ意味（`paths` と同順の表示名）。
    /// ID がフラットな FS が進捗に実名を出すために使う（#467）。
    ///
    /// 既定は未対応エラー（[`supports_trash_restore`](Self::supports_trash_restore) を宣言した
    /// FS だけが override する）。
    fn restore_trashed(
        &self,
        _items: &[TrashedItem],
        _names: Option<&[String]>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        (
            TrashRestoreOutcome::default(),
            Err(unsupported_trash_restore_err()),
        )
    }

    /// この項目をごみ箱へ送れるか（#1706）。既定は真。
    ///
    /// `supports_permanent_delete` が **FS 全体**の性質を宣言するのに対し、こちらは
    /// **項目ごと**に変わる。`LocalFileSystem` では名前の形で決まる——ごみ箱はシェルの機能で、
    /// 末尾ピリオド / スペースの名前と裸の予約デバイス名はシェルに渡す `IShellItem` を
    /// 作れないため、その項目だけごみ箱へ送れない。
    ///
    /// 呼び出し側（UI）はこれが偽の項目を**ごみ箱送りの対象から外す**。外さずに投げても
    /// [`AppError::UntrashableName`] で止まるだけで恒久削除には化けないが、それだと選択に
    /// 1 件混ざっただけで残り全部が消せなくなる。
    fn can_move_to_trash(&self, _path: &Path) -> bool {
        true
    }

    /// ごみ箱を経由しない恒久削除（#862）。引数の意味は
    /// [`delete_items`](Self::delete_items) と同じ。
    ///
    /// 復元手段が残らないため [`TrashedItem`] は返さない。戻り値が `()` であること自体が
    /// 「この削除は Undo 対象外」を表す。
    ///
    /// 既定実装は [`supports_permanent_delete`](Self::supports_permanent_delete) を宣言済みの
    /// FS についてのみ `delete_items` へ委譲する（それらは通常の削除が元から恒久削除のため）。
    /// 未宣言の FS では未対応エラーを返し、ごみ箱送りを恒久削除として通してしまうことを防ぐ。
    /// `LocalFileSystem` は `FOF_ALLOWUNDO` を外すためこれを override する。
    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        if !self.supports_permanent_delete() {
            return Err(unsupported_permanent_delete_err());
        }
        self.delete_items(paths, names, owner, progress_callback, cancellation_token)
            .map(|_| ())
    }

    /// [`delete_items_permanently`](Self::delete_items_permanently) の「失敗しても実績を返す」版
    /// （#1764）。意味は [`delete_items_partial`](Self::delete_items_partial) と同じ。
    ///
    /// 恒久削除は復元の材料を持たない（ごみ箱内パスが生まれない）ので、
    /// [`DeleteOutcome::trashed`] は常に空——返る意味があるのは
    /// [`DeleteOutcome::deleted_any`] だけ。それでも返す価値があるのは、**戻せない形で
    /// 実体が失われたこと自体を履歴へ載せる**ため（#1758 / #541 の柱）。
    ///
    /// 既定は [`delete_items_permanently`](Self::delete_items_permanently) への委譲
    /// （成功＝全件・失敗＝実績なし）。**`delete_items_partial` へ委譲してはいけない**——
    /// `LocalFileSystem` のように恒久削除だけを別実装で持つ FS では、それだとごみ箱送りに
    /// 化ける。部分成功を返せる FS は**両方**を override すること。
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        match self.delete_items_permanently(
            paths,
            names,
            owner,
            progress_callback,
            cancellation_token,
        ) {
            // 復元の材料は無いので `trashed` は空のまま。同一性と実変更の印だけを返す。
            Ok(()) => (
                DeleteOutcome::without_material(paths, Vec::new(), false, &Ok(())),
                Ok(()),
            ),
            Err(e) => (DeleteOutcome::none(), Err(e)),
        }
    }

    /// 確認と UAC を**出さずに**恒久削除する（#2368）。権限が足りなければ昇格を提案せず
    /// 失敗する。[`rename_without_elevation`](Self::rename_without_elevation) と対。
    ///
    /// 用途はリンク置き換えの退避の削除と巻き戻しのリンク撤去
    /// （`job_manager::jobs::replace_existing_with_link`）。リンクの作成は直接 API で昇格
    /// できないので、削除だけ昇格させても利用者が承認する意味が無い。
    ///
    /// 既定は [`delete_items_permanently`](Self::delete_items_permanently)（owner・進捗・
    /// キャンセルなし）への委譲。昇格の UI を出すローカル FS だけが override する。
    fn delete_permanently_without_elevation(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        self.delete_items_permanently(paths, None, None, None, None)
    }

    /// batch copy
    ///
    /// `owner` はネイティブ操作（Win32 `IFileOperation` 等）へ渡す親ウィンドウハンドル。
    /// `conflict` はコピー先に同名ファイルが存在したときの上書き確認を委譲する先（クラウド FS で
    /// 使用。ネイティブ FS は自前の競合 UI を持つため無視してよい）。ジョブ側で 1 つ生成した
    /// `ConflictResolver` を注入することで、「すべて上書き/スキップ」状態をジョブ横断で共有する。
    ///
    /// `names` は `srcs` と同順の表示名。意味は [`delete_items`](Self::delete_items) と同じ（#467）。
    ///
    /// `dest_names` は `srcs` と同順の**宛先で名乗る名前**（#1479）。`None`（列ごと / 要素ごとの
    /// どちらでも）なら出所の名前のまま置く＝従来の挙動。集中複写 / 集中移動
    /// （[`TransferPlacement::Flatten`]）だけがここを埋める。各要素は
    /// [`is_generatable_name`](crate::domain::file_name::is_generatable_name) を満たすことが
    /// 保証されている（[`TransferSource::with_flattened_name`] が落とす）ので、**受け取った側で
    /// 名前を検証し直す必要はない**。
    ///
    /// **改名して置くのはトップレベル項目だけ**。フォルダーを渡したときに中身の名前は変わらない。
    ///
    /// コピーしたトップレベル項目ごとに実宛先と上書き有無（[`TransferDest`]）を返す。Undo 基盤が
    /// この結果から逆操作（宛先の削除）を構築する（#560）。競合（同名宛先）は OS のネイティブ確認
    /// （置換/スキップ/比較）とフォルダーマージに委ねる（Explorer 準拠, #576）。実宛先を捕捉できない
    /// FS（クラウド等）は空 `Vec` を返し、呼び出し側はそのコピーを非可逆（Undo 対象外）として扱う。
    #[allow(clippy::too_many_arguments)]
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError>;

    /// batch move
    ///
    /// 引数・戻り値の意味は [`copy_items`](Self::copy_items) と同じ。
    #[allow(clippy::too_many_arguments)]
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError>;

    /// [`copy_items`](Self::copy_items) の「**失敗しても実績を返す**」版（#1720）。
    ///
    /// 転送は 1 回で全項目を扱うため、**エラーで終わっても一部は転送済み**でありうる
    /// （シェルは 1 件でも積めれば `PerformOperations()` が成功し、積めなかった項目だけが
    /// 取りこぼしとして返る）。`Result` は成功と実績を同じ枠に載せているので、`Err` にすると
    /// 転送済み項目の [`TransferDest`] がジョブ層へ届かない——履歴に何も載らず、直後の Undo が
    /// **一つ前の無関係な操作**を取り消す（#544 が FS 跨ぎ経路で
    /// `cross_fs_copy_items` の `(outcomes, result)` を返しているのと同じ理由）。
    ///
    /// 既定は [`copy_items`](Self::copy_items) への委譲（失敗＝実績なし）。**部分成功を返せる FS
    /// だけが override する**。ジョブ層はこちらを呼ぶこと。
    ///
    /// 戻り値が [`NativeCopyOutcome`] なのは、Undo 用の実宛先とは**別に**、この転送が再現した
    /// フォルダーの更新日時をジョブ層へ渡すため（#1854）。`copy_items` のほうは変えていない
    /// ——階層を再現する FS はここを override するので、両方に同じ欄を足す必要が無い。
    ///
    /// `collect_verify_pairs` が `true` のときだけ、ファイル単位の着地
    /// （[`NativeCopyOutcome::verify_pairs`]）を組む（#1387）。組むには捕捉した全件の帰属計算が
    /// 要るので、検証しない転送には払わせない。
    #[allow(clippy::too_many_arguments)]
    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let (dests, result) = split_transfer_result(self.copy_items(
            srcs,
            names,
            dest_names,
            dest,
            owner,
            conflict,
            progress_callback,
            cancellation_token,
        ));
        (NativeCopyOutcome::from_dests(dests), result)
    }

    /// [`move_items`](Self::move_items) の「失敗しても実績を返す」版（#1720）。
    /// 意味は [`copy_items_partial`](Self::copy_items_partial) と同じ。
    ///
    /// **戻り値が [`NativeCopyOutcome`] になったのは #1904 から。** それまでは
    /// `Vec<TransferDest>` で、理由は「[`reproduced_dir_times`] が移動では常に空だから」
    /// だった。運ばれなかった項目（[`unfinished`]）は移動でも同じだけ意味を持つので、
    /// 空の欄 1 つを避けるために型を分けておく理由が無くなった。
    ///
    /// [`reproduced_dir_times`]: NativeCopyOutcome::reproduced_dir_times
    /// [`unfinished`]: NativeCopyOutcome::unfinished
    #[allow(clippy::too_many_arguments)]
    fn move_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let (dests, result) = split_transfer_result(self.move_items(
            srcs,
            names,
            dest_names,
            dest,
            owner,
            conflict,
            progress_callback,
            cancellation_token,
        ));
        (NativeCopyOutcome::from_dests(dests), result)
    }

    /// 転送し終えた宛先のアクセス権を `action` に従って調整する（#1583）。
    ///
    /// **既定はアクセス権を持たない FS の答え**——何もせず空のスナップショットを返す。ローカル
    /// FS だけが override する。呼び出し側（ジョブ層）は FS の種類を判定しない。
    ///
    /// 対象は `dests`（この転送で実際に作られた / 動いたトップレベル項目）だけで、**配下へは
    /// 降りない**。継承 ACE の伝播は OS が行い、閉じたい事故——コピーで継承の遮断が外れる /
    /// 移動で移動先の権限が付いてこない——はどちらもトップレベルの遮断と明示 ACE で決まる。
    /// 配下まで書き換えようとすると、フォルダーマージでスキップされた既存項目や「両方残す」で
    /// 改名された項目を相対パスで引き当ててしまい、**この操作が触っていないファイルの権限を
    /// 書き換える**——[`TransferDest`] が捕捉できるのはトップレベルぶんだけなので、対を数えて
    /// 除外することができない。
    ///
    /// [`TransferDest::overwrote`] が立った項目は**対象外**。既存オブジェクトを上書きした側で、
    /// そこに元からあった権限を利用者の指示なく書き換えることになるため。
    ///
    /// 第 1 要素は書き換えた項目の**調整前**のアクセス権。移動の Undo が
    /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore) で書き戻すのに使う。
    /// コピーは Undo で宛先ごと消えるので呼び出し側が捨ててよい。
    ///
    /// **失敗しても、そこまでに書き換えたぶんのスナップショットを返す**（#1720 と同じ形）。
    /// `Result` へ畳むと、途中で失敗した調整の「もう書き換えてしまった項目」が呼び出し側へ
    /// 届かず、Undo が戻せなくなる。
    fn adjust_transfer_acl(
        &self,
        dests: &[TransferDest],
        action: &crate::domain::acl::AclAction,
    ) -> (Vec<crate::domain::acl::AclSnapshot>, Result<(), AppError>) {
        let _ = (dests, action);
        (Vec::new(), Ok(()))
    }

    /// 空のディレクトリを 1 つ消す（#2029）。**空でなければ必ず `Err`**。
    ///
    /// 子を消す実装は禁止（`remove_dir_all` 相当を書いてはならない）。「空か」を先に列挙して
    /// 確かめてから再帰削除を呼ぶ形も禁止——確認と削除の間に競争が入り、列挙が返さなかった子・
    /// 方針どおりスキップした子・運べなかった子が残っていても消えてしまう。成立するのは
    /// 削除そのものが空でないと失敗する原語（ローカルの `remove_dir`、SFTP の `RMDIR`、FTP の
    /// `RMD`、Box の非再帰 `DELETE /folders/{id}`）か、削除が子に一切触れない構造（S3 の
    /// マーカーキー）だけ。
    ///
    /// **既定は「持たない」＝何もしない。** 消せないことは失うことではない（#2029）。再帰削除
    /// しか持たない FS は override しない。対応 FS の一覧はここには書かない
    /// （`docs/dev/development/filesystem_requirements.md` が持つ。#1862 と同じ理由）。
    ///
    /// 用途: 降下集約（#1984）の移動が運び終えたあとに開いた出所フォルダーを深い順に消す
    /// （`job_manager::flatten_descend::remove_emptied_sources`）。#1439（サブフォルダー内容の
    /// 引き上げ）も同じ原語に乗る。
    ///
    /// reparse point（ジャンクション / シンボリックリンク）はリンク先が空でなくても消えてしまう
    /// ので、**リンクを持つ FS はリンクに対して `Err` を返すこと**。
    fn remove_empty_dir(&self, path: &Path) -> Result<EmptyDirRemoval, AppError> {
        let _ = path;
        Ok(EmptyDirRemoval::Unsupported)
    }

    /// duplicate item
    ///
    /// `dest_dir` は複製を配置するフォルダー。階層パスの FS は `src.parent()` から
    /// 導出できるが、Google Drive はフラットな `gdrive://{id}` パスを使い `src.parent()`
    /// が意味を持たないため、複製先フォルダーを明示的に渡す必要がある。
    ///
    /// `cancellation_token` は中止の旗（#2066）。ローカルはシェル転送の
    /// `IFileOperationProgressSink` で見るので**項目 1 件の内部**で止まる。子を 1 つずつ運ぶ
    /// FS（REST クラウド／S3）は子の間で見る。1 往復で終わる FS（接続型・WebDAV）は見ない
    /// ——止める手段が無い。**サーバー側で運ぶ FS（Graph）も見ない**——旗で監視を打ち切っても
    /// コピーは向こうで進み、「中止」と言った後に宛先が現れて実績にも載らない。止められない
    /// ものを中止と言わない。呼び出し側（`DuplicateJob`）は項目の間でも自分で旗を見る。
    ///
    /// 戻り値の `.0` は**この呼び出しが宛先に作った項目**の FS 境界形のパス（フラット ID の FS
    /// は実 id を含む形）。成功なら生成物（`Ok` のとき必ず `Some`）で、中止・失敗なら途中まで
    /// 作られた部分生成物、何も作っていなければ `None`。**呼ぶ前から在った項目を返してはならない**
    /// （Undo がそれをごみ箱へ送る）。`.1` は従来どおりの結果（PR#2067 レビュー P1）。
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>);

    /// Update timestamps of a file or directory
    ///
    /// リンク（Windows のリパースポイント等）を持つ FS では、リンク自体の日時を変更し、
    /// リンク先の実体には触れないこと（#1402）。読み取り側の
    /// [`read_timestamps`](Self::read_timestamps) と対象を揃える必要がある。
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError>;

    /// Set file attributes
    ///
    /// **`attributes` は全ビットの絶対値**として扱われる。ローカル FS では圧縮 `C` / 暗号化 `E` の
    /// 差分で実処理（解凍・復号を含む）が走るので、`C` / `E` を落とした値を渡すと黙って解凍・復号
    /// する（#1464）。一覧や記録の値から書くなら、変えるビットだけを指定できる
    /// [`set_attributes_masked`](Self::set_attributes_masked) を使う。
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError>;

    /// `mask` に立っているビットだけを `attributes` の値にし、それ以外のビットは呼んだ時点の
    /// 実際の属性を保つ。一覧や Undo 記録の値が古くても、操作が触らなかった属性
    /// （圧縮・暗号化など、変えると実処理が走るもの）を書き換えないため（#1464）。
    ///
    /// 既定は [`set_attributes`](Self::set_attributes) へ委ねる。属性ビットを持たない FS は
    /// 今までどおり。
    fn set_attributes_masked(
        &self,
        path: &Path,
        attributes: u32,
        mask: u32,
    ) -> Result<(), AppError> {
        let _ = mask;
        self.set_attributes(path, attributes)
    }

    /// この FS がタイムスタンプ変更をどこまで受け付けるか（#939）。
    ///
    /// 既定は [`TimestampSupport::None`]（非対応）。一括タイムスタンプ変更ダイアログの
    /// フィールド活性制御に使う。
    ///
    /// **ここに FS 名を並べない**（#1862）。宣言を持つのは各実装で、文書側の一覧は
    /// `docs/dev/specs/ui/dialogs/properties.md` の §4.3 の表だけにしてある——散らした
    /// 写しは #1828（SFTP / FTP）・#1847（Box）で 2 回続けて取り残され、利用者向けの
    /// 文書は実装と逆のことを書いていた。表と宣言の一致は
    /// `tests/timestamp_support_doc_test.rs` が測る。
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::None
    }

    /// この FS が属性（読み取り専用/隠し/システム/アーカイブ）の変更を受け付けるか（#939）。
    ///
    /// 既定 `false`。ローカル FS のみ `true`。クラウド/アーカイブは属性ビットを持たないため非対応。
    fn supports_attribute_change(&self) -> bool {
        false
    }

    /// この FS が `Zone.Identifier`（Mark of the Web）の除去を受け付けるか（#1373）。
    ///
    /// 既定 `false`。**ここに FS 名を並べない**（[`timestamp_change_support`](Self::timestamp_change_support)
    /// の doc と同じ規約）。
    fn supports_zone_identifier_removal(&self) -> bool {
        false
    }

    /// `path` の `Zone.Identifier` ストリームを削除する（#1373）。消したら `Ok(true)`、
    /// 元から無ければ `Ok(false)`。既定は非対応。
    fn remove_zone_identifier(&self, _path: &Path) -> Result<bool, AppError> {
        Err(AppError::Unsupported)
    }

    /// リンク（シンボリックリンク / ハードリンク / ジャンクション）を作れるか（#1342）。
    /// 既定は偽。真を返す FS は [`create_link`](Self::create_link) を実装する。
    fn supports_link_creation(&self) -> bool {
        false
    }

    /// `dest_dir` 直下に `name` という名前で `target` を指すリンクを作り、**実際に作った場所**を
    /// 返す（`create_dir` と同じ規約: 呼び出し側は合成した `{dest_dir}/{name}` ではなく戻り値を
    /// 使う）。`target` は絶対パス。`LinkKind::Symbolic { relative: true }` のときは実装側が
    /// 相対形へ変換して保存する（変換できない＝別ドライブ等なら絶対のまま）。既定は
    /// `ErrorKind::Unsupported` の `AppError::Io`。
    fn create_link(
        &self,
        _dest_dir: &Path,
        _name: &str,
        _target: &Path,
        _kind: crate::domain::link::LinkKind,
    ) -> Result<PathBuf, AppError> {
        Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "File system does not support link creation",
        )))
    }

    /// 指定パスの 3 種タイムスタンプを読み取る（#939）。
    ///
    /// ダイアログの初期値表示と Undo の旧値捕捉に使う。`FileItem` が持たない作成/アクセス日時を
    /// 得る唯一の経路。既定は [`AppError::Unsupported`]。ローカル FS のみ実装し、
    /// [`timestamp_change_support`](Self::timestamp_change_support) が `None` 以外を返す FS は
    /// 該当種別を `Some` で返すべき。リンクを持つ FS では
    /// [`update_timestamps`](Self::update_timestamps) と同じくリンク自体の日時を返す（#1402）。
    fn read_timestamps(&self, _path: &Path) -> Result<FileTimestamps, AppError> {
        Err(AppError::Unsupported)
    }

    /// Open a path for writing bytes.
    /// `size_hint` is the expected total byte count of the file being written;
    /// implementations may use it to select an optimal upload strategy (e.g.
    /// resumable upload sessions for large files).
    /// `progress_callback` is called with the number of bytes confirmed uploaded
    /// to the server after each chunk. `cancellation_token` allows the upload
    /// to be interrupted between chunks.
    fn open_write(
        &self,
        _path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Write operation is not supported by this file system",
        )))
    }

    /// 既存ファイルの中身を置き換える書き込み口（#1369）。作らない・属性を変えない。
    ///
    /// ローカルの [`open_write`](Self::open_write) は `File::create`（CREATE_ALWAYS）で、隠し属性の
    /// ファイルにはアクセス拒否で失敗し、成功しても既存の属性をクリアする。テキストの文字コード
    /// 変換のように「同じファイルの中身だけ」を書き換える用途はこちらを使う。既定は
    /// `open_write` と同じ（属性を保つ保証が要る FS は上書きする）。
    fn open_overwrite_existing(
        &self,
        path: &Path,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.open_write(path, None, None, None)
    }

    /// 一連の書き込み（転送ジョブ 1 回ぶん）を始める（#1477）。`commit_write_batch` と**必ず対で**呼ぶ。
    /// 入れ子にしてよい（実装は深さを数え、最外の commit で確定する）。
    /// 既定は何もしない。全体を書き直す形式（書庫）だけが、間の書き込みを仮置きして commit でまとめて確定する。
    /// `Err` を返したら、呼び出し側はこの一連の書き込みを始めない（commit も呼ばない）。
    fn begin_write_batch(&self) -> Result<(), AppError> {
        Ok(())
    }

    /// [`begin_write_batch`](Self::begin_write_batch) 以降の書き込みを確定する（#1477）。`Err` なら**仮置きした書き込みは
    /// 1 件も確定していない**のが契約（呼び出し側は、その間に成功したと報告していた項目を失敗へ戻す）。
    /// キャンセル・途中失敗で一連の書き込みを打ち切ったときも呼ぶ（書き終えた分は確定する。自動ロールバックしない方針）。
    fn commit_write_batch(&self) -> Result<(), AppError> {
        Ok(())
    }
}

/// 暗号化された書庫の鍵を、展開の途中で調達する先（#1397）。
///
/// 実装は「預かっている鍵を返す」と「利用者へ尋ねる」の両方を担う。展開側（infrastructure）は
/// **鍵をどこから得ているかを知らない**——覚えている値なのか、いま入力された値なのかで
/// 展開の手順は変わらないため。
///
/// この型を渡された経路だけがプロンプトを出せる。**渡さない経路（provider の `read_entry` 等）は
/// 尋ねずに失敗する**のが分担で、理由は
/// [`ArchivePassword`](crate::application::archive_password::ArchivePassword) の説明にある。
pub trait ArchivePasswordSource: Send + Sync {
    /// `archive_path` を開くのに使う鍵。`None` なら調達できなかった（利用者がキャンセルした）。
    ///
    /// `retry` は**直前に返した鍵が拒否された**ことを表す。真のときは覚えている値をそのまま
    /// 返してはいけない（同じ値で無限に往復する）。
    fn password(&self, archive_path: &Path, retry: bool) -> Option<String>;

    /// `password` が実際に通ったことを伝える。
    ///
    /// **覚えてよい値が確定するのはここだけ。** 入力された時点で覚えると、打ち間違いが
    /// そのまま次の一覧・プレビューへ引き継がれ、その書庫が開けないままになる。
    fn accept(&self, archive_path: &Path, password: &str);
}

/// 展開へ渡すパスワード調達先（省略可）。`None` の経路は暗号化書庫を開けない。
pub type PasswordSource<'a> = Option<&'a dyn ArchivePasswordSource>;

/// Operations for compression and extraction
pub trait CompressibleFileSystem: Send + Sync {
    /// Compress items into a single archive
    ///
    /// `options` は UI で選ばれた指定（形式 #866 / パスワード #1650）で、`dest` の拡張子とは
    /// 独立に効く。宛先名から推測しないのは、`backup.old` のように形式を表さない名前を
    /// 付けても選んだ形式で書けるようにするため。
    ///
    /// [`CompressOptions::password`] が `Some` のとき、実装は**必ず暗号化して書くか失敗する**。
    /// 鍵を無視して平文で書いてはいけない——利用者は暗号化したつもりでいる。
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        options: &CompressOptions,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;

    /// Extract an archive to a destination
    ///
    /// `password_source` は暗号化書庫（#1397）の鍵の調達先。`None` を渡した経路では、
    /// 暗号化された書庫は [`AppError::ArchivePasswordRequired`] で終わる。
    ///
    /// `options` は UI で選ばれた展開の指定（#1364）。
    /// [`ExtractOptions::skip_single_root`] が真でも**剥がせる書庫かどうかは実装が決める**
    /// ——「中身が単一のフォルダーだけ」を判定できるのは書庫を開いた側だけである。
    #[allow(clippy::too_many_arguments)]
    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        password_source: PasswordSource<'_>,
        options: ExtractOptions,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // ---- is_link_reparse_point（#1481）----

    /// 名前代理の tag だけがリンク。クラウド・WOF などの実体 reparse は false、tag 不明（0）は
    /// 保守側でリンク、属性なしは tag があっても false。
    #[test]
    fn is_link_reparse_point_checks_name_surrogate_bit() {
        const REPARSE: u32 = 0x400;
        let item = |attrs: u32, tag: u32| {
            FileItem::new("x".into(), "x".into(), FileType::File, 0, None, attrs)
                .with_reparse_tag(tag)
        };
        assert!(item(REPARSE, 0).is_link_reparse_point());
        assert!(item(REPARSE, 0xA000_0003).is_link_reparse_point());
        assert!(item(REPARSE, 0xA000_000C).is_link_reparse_point());
        assert!(!item(REPARSE, 0x9000_601A).is_link_reparse_point());
        assert!(!item(REPARSE, 0x8000_0017).is_link_reparse_point());
        assert!(!item(0, 0xA000_0003).is_link_reparse_point());
    }

    // ---- is_transparent_reparse_tag / is_opaque_reparse_point（#2402）----

    /// 透過扱いは重複除去・WOF・Cloud Files の 16 種だけ。DFS・HSM・取り戻し系・読めない
    /// スタブ・名前代理・不明（0）は飛ばす側。
    ///
    /// 落ちる条件: 許可リストを広げる（DFS / HSM を入れる等）、Cloud のマスクを崩す。
    #[test]
    fn transparent_reparse_tags_are_dedup_wof_and_cloud_only() {
        for tag in [
            0x8000_0013, // 重複除去
            0x8000_0017, // WOF
            0x9000_001A, // CLOUD
            0x9000_601A, // CLOUD_6（OneDrive）
            0x9000_F01A, // CLOUD_F
        ] {
            assert!(is_transparent_reparse_tag(tag), "{tag:#x} は透過のはず");
        }
        for tag in [
            0,
            0x8000_000A, // DFS
            0xC000_0004, // HSM
            0x8000_0006, // HSM2
            0x8000_001E, // Azure File Sync
            0x8000_001B, // AppExecLink
            0x8000_0023, // AF_UNIX
            0x9000_001C, // ProjFS
            0xA000_0003, // ジャンクション
            0xA000_000C, // シンボリックリンク
            0x9001_601A, // Cloud に似た別 tag
        ] {
            assert!(
                !is_transparent_reparse_tag(tag),
                "{tag:#x} は透過でないはず"
            );
        }
    }

    /// 走査が飛ばすのは「reparse かつ透過でない」もの。属性なしは tag があっても false、tag 不明
    /// （0）は保守側で true、リンクはすべて含む。
    #[test]
    fn is_opaque_reparse_point_skips_all_but_transparent_tags() {
        const REPARSE: u32 = 0x400;
        let item = |attrs: u32, tag: u32| {
            FileItem::new("x".into(), "x".into(), FileType::File, 0, None, attrs)
                .with_reparse_tag(tag)
        };
        assert!(item(REPARSE, 0).is_opaque_reparse_point());
        assert!(item(REPARSE, 0xA000_0003).is_opaque_reparse_point());
        assert!(item(REPARSE, 0x8000_001B).is_opaque_reparse_point());
        assert!(item(REPARSE, 0x8000_000A).is_opaque_reparse_point());
        assert!(!item(REPARSE, 0x8000_0013).is_opaque_reparse_point());
        assert!(!item(REPARSE, 0x9000_601A).is_opaque_reparse_point());
        assert!(!item(0, 0x8000_001B).is_opaque_reparse_point());
    }

    // ---- exists_from_lookup（#2139）----

    /// `false` に畳んでよいのは `PathNotFound` だけ。通信断・認証切れを `Ok(false)` にすると
    /// タグ掃除が瞬断で「実体なし」に数える（#2127 / #2140 と同型）。
    #[test]
    fn exists_from_lookup_folds_only_path_not_found_to_false() {
        assert!(exists_from_lookup(Ok(())).unwrap());
        assert!(
            !exists_from_lookup::<()>(Err(AppError::PathNotFound("sftp://h/x".into()))).unwrap()
        );
        // 包みは剥がさない（#2163）。`Unresolved` を作る埋め草は照会をしていないので、内側が
        // `PathNotFound` でも「確かに無い」ではない。
        let unknown = [
            AppError::Unresolved(Arc::new(AppError::PathNotFound("sftp://h/x".into()))),
            AppError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "refused",
            )),
            AppError::Unauthorized,
            AppError::PermissionDenied("sftp://h/x".into()),
            AppError::DropboxError("HTTP 500".into()),
        ];
        for e in unknown {
            let kind = format!("{e:?}");
            assert!(
                exists_from_lookup::<()>(Err(e)).is_err(),
                "{kind} は「分からない」なので Err のまま"
            );
        }
    }

    // ---- create_dir の関門（#1871）----

    /// 空の名前は**フックへ届く前に**弾く（#1871）。
    ///
    /// 届いてしまうと FS ごとにばらばらの落ち方をする——S3 は `join_key` が空を吸収して
    /// `/` だけのオブジェクトを置き、ローカルは親の名前で `AlreadyExists` を出す。関門は
    /// この提供メソッド 1 本なので、測るのも「`create_dir_impl` へ委譲しないこと」の 1 点でよい。
    #[test]
    fn create_dir_rejects_an_empty_name_before_reaching_the_implementation() {
        let fs = crate::tests::mocks::MockFileSystem::new(vec![]);
        let err = fs
            .create_dir(Path::new("/parent"), "", None)
            .expect_err("空の名前は失敗すること");
        assert!(
            matches!(err, AppError::InvalidPath(_)),
            "InvalidPath で返ること: {err:?}"
        );
        assert_eq!(
            *fs.calls.lock().unwrap(),
            Vec::new(),
            "実装まで届いていないこと"
        );
    }

    /// 空でなければ **`(親, 名前)` をそのまま**委譲する（#1871）。
    ///
    /// 区切りを含む名前も素通しする——受け付けるかはサーバーが決めることで、境界で一律に
    /// 落とすと Google Drive の正当な実名（`2024/Q1`）が作れなくなる（#1855）。
    #[test]
    fn create_dir_passes_a_non_empty_name_through_verbatim() {
        let fs = crate::tests::mocks::MockFileSystem::new(vec![]);
        fs.create_dir(Path::new("/parent"), "2024/Q1", None)
            .expect("空でなければ通ること");
        assert_eq!(
            *fs.calls.lock().unwrap(),
            vec![crate::tests::mocks::CallLog::CreateDir(
                PathBuf::from("/parent"),
                "2024/Q1".to_string()
            )]
        );
    }

    // ---- 所在（RelativeLocation, #1303 / #1645）----

    /// 表示用の値はセグメント列から導く。区切りは基底で決まる（ローカル `\` / クラウド `/`）。
    #[test]
    fn a_location_renders_its_segments_with_the_separator() {
        let local = RelativeLocation::new(vec![Arc::from("src"), Arc::from("a")], '\\')
            .expect("空でない所在");
        assert_eq!(local.display(), "src\\a");
        assert_eq!(local.segments(), [Arc::from("src"), Arc::from("a")]);

        let cloud = RelativeLocation::new(vec![Arc::from("Work"), Arc::from("Sub")], '/')
            .expect("空でない");
        assert_eq!(cloud.display(), "Work/Sub");
    }

    /// 空のセグメント列は「所在＝起点そのもの」。`None` で表す（「場所」列は空欄）。
    #[test]
    fn an_empty_location_is_none() {
        assert!(RelativeLocation::new(Vec::new(), '/').is_none());
        assert!(RelativeLocation::from_joined("", '/').is_none());
        assert!(RelativeLocation::from_joined("///", '/').is_none());
    }

    /// **名前に区切りが入っていても境界を失わない**（#1645 レビュー）。
    ///
    /// Google Drive はフォルダー名に `/` を置ける。`new` は名前を 1 セグメントとして受け取るので
    /// `segments()` は 1 件のまま——ここが 2 件になると、階層再現が元と別の場所へ書く。
    /// 表示用の値だけは区切りと見分けが付かなくなるが、それは表示の限界であって配置には効かない。
    #[test]
    fn a_segment_may_contain_the_separator_without_splitting() {
        let location =
            RelativeLocation::new(vec![Arc::from("2024/Q1")], '/').expect("空でない所在");
        assert_eq!(location.segments().len(), 1);
        assert_eq!(location.segments()[0].as_ref(), "2024/Q1");
        assert_eq!(location.display(), "2024/Q1");
    }

    /// [`RelativeLocation::child`] は 1 段だけ足す。走査が階層を降りるときの唯一の作り方。
    #[test]
    fn child_appends_one_segment() {
        let root = RelativeLocation::child(None, "src", '\\', None).expect("空でない所在");
        assert_eq!(root.segments(), [Arc::from("src")]);
        let nested = RelativeLocation::child(Some(&root), "a", '\\', None).expect("空でない所在");
        assert_eq!(nested.segments(), [Arc::from("src"), Arc::from("a")]);
        assert_eq!(nested.display(), "src\\a");
        // 親は変わらない（フォルダーごとに 1 本作って共有する使い方の前提）。
        assert_eq!(root.segments().len(), 1);
    }

    /// 正規ロケーション（#1947）は**その段のもの**で、親から引き継がない。
    ///
    /// 引き継ぐと 1 段ずれた場所を指し、しかも実在するロケーションなので受け取り側では
    /// 気付けない。段ごとに渡させる形（[`RelativeLocation::child`] の第 4 引数）が答え。
    #[test]
    fn a_child_carries_its_own_canonical_location() {
        let root = RelativeLocation::child(
            None,
            "src",
            '\\',
            Some(VirtualPath::from_string(r"C:\work\src")),
        )
        .expect("空でない所在");
        assert_eq!(
            root.location().map(|l| l.to_canonical_url()),
            Some("file:///C:/work/src".to_string())
        );

        // 渡さなければ載らない（従来どおりの倒し方へ落ちる）。
        let bare = RelativeLocation::child(Some(&root), "a", '\\', None).expect("空でない所在");
        assert!(bare.location().is_none(), "親の値を引き継いではならない");

        // 所在そのもの（セグメント列）は載せ方に依らない。
        assert_eq!(bare.segments(), [Arc::from("src"), Arc::from("a")]);
    }

    /// [`RelativeLocation::with_location`] は [`RelativeLocation::child`] を通らない producer
    /// （Box のサーバーサイド検索）の口。セグメント列と表示は変えない。
    #[test]
    fn with_location_attaches_without_touching_the_segments() {
        let base = RelativeLocation::new(vec![Arc::from("報告")], '/').expect("空でない所在");
        let located = base
            .clone()
            .with_location(Some(VirtualPath::from_string("box://0:Box/1:報告")));
        assert_eq!(located.segments(), base.segments());
        assert_eq!(located.display(), base.display());
        assert_eq!(
            located.location().map(|l| l.to_canonical_url()),
            Some(VirtualPath::from_string("box://0:Box/1:報告").to_canonical_url())
        );
        assert!(base.location().is_none(), "元の値は変わらない");
    }

    /// [`RelativeLocation::under`] は `prefix` のセグメント列の下へ `self` を続け、
    /// 表示は連結し直す（複数フォルダー基点検索 #1400）。
    #[test]
    fn relative_location_under_prefixes_segments_and_keeps_location() {
        let prefix = RelativeLocation::new(vec![Arc::from("Documents")], '\\').expect("空でない");
        let inner = RelativeLocation::new(vec![Arc::from("sub"), Arc::from("file.txt")], '\\')
            .expect("空でない");
        let combined = inner.under(&prefix);
        assert_eq!(
            combined.segments(),
            [
                Arc::from("Documents"),
                Arc::from("sub"),
                Arc::from("file.txt")
            ]
        );
        assert_eq!(combined.display(), "Documents\\sub\\file.txt");

        // self の location があればそちらを優先する。
        let inner_with_location = inner
            .clone()
            .with_location(Some(VirtualPath::from_string(r"C:\work\sub\file.txt")));
        let combined = inner_with_location.under(&prefix);
        assert_eq!(
            combined.location().map(|l| l.to_canonical_url()),
            Some(VirtualPath::from_string(r"C:\work\sub\file.txt").to_canonical_url())
        );

        // self に location が無ければ None のまま。prefix（起点）の値へ落とすと、`sub` の段ぶん
        // 浅い所在を名乗り、場所の限定（#1455）を誤って満たす。
        let prefix_with_location = prefix
            .clone()
            .with_location(Some(VirtualPath::from_string(r"C:\work\Documents")));
        let combined = inner.under(&prefix_with_location);
        assert!(
            combined.location().is_none(),
            "導出できなかった所在は起点へ落とさない"
        );
    }

    /// [`RelativeLocation::from_joined`] は連結済みの文字列を割る。**区切りを名前に含められない
    /// FS 専用**（Dropbox の `path_display` / Graph の item path）で、そこでは可逆。
    #[test]
    fn from_joined_splits_a_server_path() {
        let location = RelativeLocation::from_joined("Work/Sub", '/').expect("空でない所在");
        assert_eq!(location.segments(), [Arc::from("Work"), Arc::from("Sub")]);
        assert_eq!(location.display(), "Work/Sub");
    }

    // ---- 絶対所在（root 付き, #1772）----

    /// **割り戻せない頭は root に載せ、表示はそこから導く。**
    ///
    /// 頭が区切りで終わっているかで連結の仕方が変わる（ドライブルート `C:\` は持ち、
    /// SharePoint のライブラリルートは持たない）。ここを 1 か所に閉じていないと、
    /// 片方だけ `C:\\work` / `…Documents Reports` のように崩れる。
    #[test]
    fn an_absolute_location_composes_its_root_with_the_segments() {
        let drive =
            RelativeLocation::absolute(r"C:\", vec![Arc::from("work"), Arc::from("docs")], '\\')
                .expect("空でない所在");
        assert_eq!(drive.display(), r"C:\work\docs");
        assert_eq!(drive.root(), Some(r"C:\"));
        assert_eq!(drive.segments(), [Arc::from("work"), Arc::from("docs")]);

        let server = RelativeLocation::absolute(
            "sftp://alice@example.com:22/",
            vec![Arc::from("home"), Arc::from("alice")],
            '/',
        )
        .expect("空でない所在");
        assert_eq!(server.display(), "sftp://alice@example.com:22/home/alice");

        // 区切りで終わらない頭（SharePoint のライブラリルート / UNC 共有ルート）には足す。
        let library = RelativeLocation::absolute(
            "https://contoso.sharepoint.com/sites/Team/Shared Documents",
            vec![Arc::from("Reports")],
            '/',
        )
        .expect("空でない所在");
        assert_eq!(
            library.display(),
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports"
        );
    }

    /// **セグメントが空でも所在になる**（#1772）。所在が root そのもののとき——ドライブ直下・
    /// サーバールート直下——で、末尾の区切りは表示から落とす（`C:\` ではなく `C:`）。
    ///
    /// `root` を持たない相対所在（検索結果）は従来どおり空なら `None`。
    #[test]
    fn a_root_only_location_drops_its_trailing_separator() {
        let drive = RelativeLocation::absolute(r"C:\", Vec::new(), '\\').expect("空でない所在");
        assert_eq!(drive.display(), "C:");
        assert!(drive.segments().is_empty());

        let server = RelativeLocation::absolute("sftp://alice@example.com:22/", Vec::new(), '/')
            .expect("空でない所在");
        assert_eq!(server.display(), "sftp://alice@example.com:22");

        // 頭も名前も無ければ所在は無い。
        assert!(RelativeLocation::absolute("", Vec::new(), '/').is_none());
        // 頭が空なら相対所在（`new` と同じ）。
        let relative =
            RelativeLocation::absolute("", vec![Arc::from("Work")], '/').expect("空でない所在");
        assert_eq!(relative.root(), None);
        assert_eq!(relative.display(), "Work");
    }

    /// **絶対所在は階層再現（#1645）の配置に使わない。**
    ///
    /// タグ集約の一覧は素のコピー / 移動へ倒す（`docs/dev/specs/ui/tags.md`）。以前これを
    /// 成立させていたのは「セグメント先頭が `C:` で実名検査に落ちる」という偶然で、割り戻せない
    /// 頭を root へ移した時点で残りは `work` / `docs` という実名として通ってしまう
    /// （#1757）。**下の相対所在と対で見るのが要点**——`root` の判定ごと外すと、
    /// タグ集約からのコピーが宛先に `work\docs` を作り始める。
    #[test]
    fn an_absolute_location_never_becomes_placement_folders() {
        let absolute =
            RelativeLocation::absolute(r"C:\", vec![Arc::from("work"), Arc::from("docs")], '\\')
                .expect("空でない所在");
        assert!(
            placement_segments(&absolute).is_empty(),
            "絶対所在は宛先直下へ倒す"
        );

        // 同じセグメント列でも、起点からの相対所在（検索結果）なら配置に使う。
        let relative = RelativeLocation::new(vec![Arc::from("work"), Arc::from("docs")], '\\')
            .expect("空でない所在");
        assert_eq!(
            placement_segments(&relative),
            vec!["work".to_string(), "docs".to_string()]
        );
    }

    // ---- 降下集約が組む宛先名（descended_flatten_name, #1984）----

    /// マークしたフォルダーの名前・配下の所在・ファイル名を、この順で区切って連結する。
    ///
    /// 落ちる条件: 連結の順を間違える（器の名前が頭に来ない）／区切りを 1 つ落とす。
    #[test]
    fn descended_flatten_name_joins_the_base_the_subdirs_and_the_name() {
        assert_eq!(
            descended_flatten_name("img", &["a".to_string()], "x.png", '_'),
            Some("img_a_x.png".to_string())
        );
    }

    /// 直下のファイル（`sub_dirs` が空）は、器の名前とファイル名だけを 1 つの区切りで繋ぐ。
    ///
    /// 落ちる条件: 空の `sub_dirs` でも区切りをもう 1 つ入れてしまい `img__x.png` になる。
    #[test]
    fn descended_flatten_name_with_no_subdirs_is_the_base_and_the_name() {
        assert_eq!(
            descended_flatten_name("img", &[], "x.png", '_'),
            Some("img_x.png".to_string())
        );
    }

    /// 連結した綴りが宛先で名前にできなければ `None`（畳めない＝出所の名前のまま置く）。
    ///
    /// `?` は `is_usable_in_name` が Windows の禁止文字として落とす綴り（`file_name.rs`）。
    ///
    /// 落ちる条件: `is_generatable_name` を通さずに組み、Windows が許さない名前を作ってしまう。
    #[test]
    fn descended_flatten_name_rejects_a_spelling_the_destination_cannot_name() {
        assert_eq!(
            descended_flatten_name("img", &["a?b".to_string()], "x.png", '_'),
            None
        );
    }

    /// 別名でコピー / 移動の名前は生成規則を通ったものだけ `dest_name` に載る（#1473）。
    ///
    /// 落ちる条件: `is_generatable_name` を通さずに載せ、Windows が許さない綴り（`*`）・
    /// 予約デバイス名（`CON`）・末尾ドットが「検証済みの宛先名」としてジョブへ渡る。
    #[test]
    fn with_new_name_refuses_ungeneratable_names() {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let source = || {
            TransferSource::all_from(vec![PathBuf::from("C:\\src\\a.txt")], vec![], &fs)
                .pop()
                .expect("1 件")
        };
        let renamed = source().with_new_name("b.txt").expect("普通の名前は通る");
        assert_eq!(renamed.dest_name.as_deref(), Some("b.txt"));
        assert_eq!(renamed.name, "a.txt", "表示名は出所のまま");
        for bad in ["a*b.txt", "CON", "a.", "a ", "", "..", "x/y"] {
            assert!(
                source().with_new_name(bad).is_none(),
                "{bad:?} は宛先名にできない"
            );
        }
    }

    #[test]
    fn file_item_is_hidden_reflects_attribute_bit() {
        // #835: FILE_ATTRIBUTE_HIDDEN(0x2) ビットの有無で判定する。
        let mk = |attrs: u32, ft: FileType| {
            FileItem::new("x".into(), PathBuf::from("x"), ft, 0, None, attrs)
        };
        assert!(mk(0x2, FileType::File).is_hidden(), "隠しビットあり");
        assert!(
            mk(0x2 | 0x20, FileType::File).is_hidden(),
            "他ビットと併存しても隠し"
        );
        assert!(!mk(0, FileType::File).is_hidden(), "属性なしは非隠し");
        assert!(
            !mk(0x20, FileType::File).is_hidden(),
            "ARCHIVE のみは非隠し"
        );
        // `..`（ParentDir）はディレクトリ属性のみで合成されるため非隠し。
        assert!(!mk(0x10, FileType::ParentDir).is_hidden());
    }

    #[test]
    fn file_item_extension_comes_from_the_display_name() {
        // #865 / PR#1285 レビュー P2: フラット ID の FS（`gdrive://` / `box://`）は `path` に
        // 拡張子を持たない。実名から取ることで、パスの形に関係なく同じ答えになる。
        let mk = |name: &str, path: &str| {
            FileItem::new(name.into(), PathBuf::from(path), FileType::File, 0, None, 0)
        };
        assert_eq!(
            mk("report.pdf", "C:\\d\\report.pdf").extension_str(),
            Some("pdf")
        );
        assert_eq!(
            mk("report.pdf", "gdrive://1a2B3c").extension_str(),
            Some("pdf")
        );
        assert_eq!(mk("report.pdf", "box://123").extension_str(), Some("pdf"));
        // ID 側の `.` は拡張子ではない。
        assert_eq!(mk("README", "gdrive://abc.pdf").extension_str(), None);
        // 大文字小文字は畳まない（照合方法は呼び出し側に委ねる）。
        assert_eq!(
            mk("SETUP.EXE", "C:\\d\\SETUP.EXE").extension_str(),
            Some("EXE")
        );
        // 多段拡張子は最後の 1 つ。ドットで始まる名前は拡張子なし。
        assert_eq!(
            mk("a.tar.gz", "C:\\d\\a.tar.gz").extension_str(),
            Some("gz")
        );
        assert_eq!(mk(".gitignore", "C:\\d\\.gitignore").extension_str(), None);
        assert_eq!(mk("noext", "C:\\d\\noext").extension_str(), None);
        assert_eq!(mk("..", "C:\\d\\..").extension_str(), None);
    }

    #[test]
    fn name_equivalence_key_normalizes_only_when_insensitive() {
        // #970: 区別しない FS は小文字化、区別する FS は表記をそのまま比較キーにする。
        let upper = Path::new("C:\\d\\README.TXT");
        let lower = Path::new("C:\\d\\readme.txt");
        assert_eq!(
            NameEquivalence::IgnoreCase.key(upper),
            NameEquivalence::IgnoreCase.key(lower),
            "非区別では大小違いは同一キー"
        );
        assert_ne!(
            NameEquivalence::Exact.key(upper),
            NameEquivalence::Exact.key(lower),
            "区別する FS では別キー"
        );
        assert_eq!(
            NameEquivalence::Exact.key(upper),
            "C:/d/README.TXT",
            "区別する FS は大小を変えない（区切りだけ揃える）"
        );
    }

    /// #970: 区切りは `/` に揃える。`Path::join` は `/` 区切りのリモートパスにも Windows の
    /// `\` を挿入するため、揃えないと同じ位置を指すパスが別キーになり衝突を引けない。
    #[test]
    fn name_equivalence_key_normalizes_separators() {
        // `Path::join` が実際に作る形（`/d` + `B.TXT` → `/d\B.TXT`）と、列挙が返す形。
        let joined = Path::new("/d").join("B.TXT");
        assert_eq!(
            joined.to_string_lossy(),
            "/d\\B.TXT",
            "Windows の join は `\\` を挿入する（この前提が崩れたら本テストを見直す）"
        );
        for case in [
            NameEquivalence::Exact,
            NameEquivalence::IgnoreCase,
            NameEquivalence::IgnoreCaseAndAccents,
        ] {
            assert_eq!(
                case.key(&joined),
                case.key(Path::new("/d/B.TXT")),
                "区切り違いは同一キー: {case:?}"
            );
        }
    }

    /// #1162: Box の同値規則は大小に加えて分音記号も畳む。
    #[test]
    fn ignore_case_and_accents_folds_diacritics() {
        let box_rule = NameEquivalence::IgnoreCaseAndAccents;
        assert_eq!(
            box_rule.name_key("Test.txt"),
            box_rule.name_key("tèst.txt"),
            "大小と分音記号の両方を無視して同一キー"
        );
        assert_eq!(
            box_rule.name_key("ă.txt"),
            box_rule.name_key("A.txt"),
            "Box スタッフの挙動説明にある a / ă も同一"
        );
        assert_ne!(
            NameEquivalence::IgnoreCase.name_key("Test.txt"),
            NameEquivalence::IgnoreCase.name_key("tèst.txt"),
            "大小だけ畳む規則では別キーのまま（#1153 時点の挙動＝この Issue のバグ）"
        );
    }

    /// #1162: 合成済み（NFC）と分解済み（NFD）の同じ名前は同じキーになる。
    ///
    /// 宛先の一覧が返す表記と、こちらが送ろうとする名前の正規化形が揃っている保証は無い。
    /// ずれると衝突を取りこぼす。
    #[test]
    fn ignore_case_and_accents_matches_across_nfc_and_nfd() {
        let box_rule = NameEquivalence::IgnoreCaseAndAccents;
        let nfc = "tèst.txt"; // U+00E8
        let nfd = "te\u{0300}st.txt"; // e + U+0300
        assert_ne!(nfc, nfd, "前提: 文字列としては別物");
        assert_eq!(box_rule.name_key(nfc), box_rule.name_key(nfd));
    }

    /// #1162: 畳むのは結合分音記号（U+0300–U+036F）だけ。**日本語の濁点は落とさない。**
    ///
    /// 粗く畳みすぎると別物が衝突と読まれ、クラウド転送の上書きが無関係なファイルを消す。
    #[test]
    fn ignore_case_and_accents_keeps_japanese_voiced_marks_distinct() {
        let box_rule = NameEquivalence::IgnoreCaseAndAccents;
        assert_ne!(
            box_rule.name_key("か.txt"),
            box_rule.name_key("が.txt"),
            "NFD の濁点 U+3099 は畳む対象外"
        );
        assert_ne!(
            box_rule.name_key("ハ.txt"),
            box_rule.name_key("パ.txt"),
            "半濁点 U+309A も同じく対象外"
        );
    }

    /// #1153: `name_key` は 1 セグメントの実名が対象で、区切りの正規化は行わない
    /// （パス用の `key` との役割分担）。
    #[test]
    fn name_key_does_not_normalize_separators() {
        let case = NameEquivalence::IgnoreCase;
        assert_eq!(case.name_key("a\\b"), "a\\b");
        assert_eq!(case.key(Path::new("a\\b")), "a/b");
    }

    // Two minimal stub types with different Rust types to simulate Local vs SharePoint.
    struct FsA;
    struct FsB;

    impl FileSystem for FsA {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    impl FileSystem for FsB {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    #[test]
    fn name_equivalence_defaults_to_insensitive() {
        // #970: 既定は Windows ローカル FS の挙動。宣言しない FS は従来どおり非区別。
        let fs: Arc<dyn FileSystem> = Arc::new(FsA);
        assert_eq!(fs.name_equivalence(), NameEquivalence::IgnoreCase);
    }

    #[test]
    fn same_arc_clone_is_same_filesystem() {
        let fs: Arc<dyn FileSystem> = Arc::new(FsA);
        let clone = fs.clone();
        assert!(is_same_filesystem(fs.as_ref(), clone.as_ref()));
    }

    #[test]
    fn different_instances_of_same_type_are_not_same_filesystem() {
        // 同じ具象型でも独立に構築されたインスタンスは別 FS として扱う
        // （例: 個人 OneDrive と職場 OneDrive）。これにより別アカウント間コピーが
        // 誤ったサーバーサイド copy ではなくストリーミング経路へフォールバックする。
        let fs1: Arc<dyn FileSystem> = Arc::new(FsA);
        let fs2: Arc<dyn FileSystem> = Arc::new(FsA);
        assert!(!is_same_filesystem(fs1.as_ref(), fs2.as_ref()));
    }

    #[test]
    fn different_types_are_not_same_filesystem() {
        let local: Arc<dyn FileSystem> = Arc::new(FsA);
        let remote: Arc<dyn FileSystem> = Arc::new(FsB);
        assert!(!is_same_filesystem(local.as_ref(), remote.as_ref()));
    }

    /// 委譲ラッパー（#1763）。基底を名乗るだけで、他は何も持たない。
    struct Wrapper(Arc<dyn FileSystem>);

    impl FileSystem for Wrapper {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            unimplemented!()
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            unimplemented!()
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
        fn delegation_base(&self) -> Option<&dyn FileSystem> {
            Some(self.0.as_ref())
        }
    }

    /// 能力を基底へ委譲するラッパーは、同一性でも基底で答える（#1763）。
    ///
    /// 検索結果（`search://`）の `SearchFileSystem` がこの形。ラッパー自身の番地で答えると、
    /// 基底がまったく同じローカル FS でも「別の FS」になり、冗長（no-op）ガード・自己/子孫への
    /// move 拒否・D&D の既定 move・ネイティブ転送の振り分けが軒並み効かなくなる。
    #[test]
    fn a_delegating_wrapper_is_the_same_filesystem_as_its_base() {
        let base: Arc<dyn FileSystem> = Arc::new(FsA);
        let wrapper: Arc<dyn FileSystem> = Arc::new(Wrapper(base.clone()));

        assert!(
            is_same_filesystem(wrapper.as_ref(), base.as_ref()),
            "委譲ラッパーは基底と同一 FS"
        );
        assert!(
            is_same_filesystem(base.as_ref(), wrapper.as_ref()),
            "向きを変えても同じ"
        );
    }

    /// 剥がすのは**委譲の層だけ**で、「別インスタンスは別 FS」の規約は残る（#1763）。
    ///
    /// この歯が抜けると、個人 OneDrive を基点にした検索の結果を職場 OneDrive へ運ぶときに
    /// 別アカウント間のサーバーサイド copy を試みることになる。
    #[test]
    fn wrappers_over_different_bases_are_still_different_filesystems() {
        let base1: Arc<dyn FileSystem> = Arc::new(FsA);
        let base2: Arc<dyn FileSystem> = Arc::new(FsA);
        let wrapper1: Arc<dyn FileSystem> = Arc::new(Wrapper(base1.clone()));
        let wrapper2: Arc<dyn FileSystem> = Arc::new(Wrapper(base2));

        assert!(!is_same_filesystem(wrapper1.as_ref(), wrapper2.as_ref()));
        assert!(!is_same_filesystem(wrapper1.as_ref(), base2_ref(&wrapper2)));
        assert!(
            is_same_filesystem(wrapper1.as_ref(), base1.as_ref()),
            "自分の基底とだけ一致する"
        );
    }

    /// 上のテストで「相手の基底」を取り出すヘルパー（剥がした先を直接比べるため）。
    fn base2_ref(wrapper: &Arc<dyn FileSystem>) -> &dyn FileSystem {
        wrapper.delegation_base().expect("委譲ラッパー")
    }

    /// 入れ子の委譲も剥がし切る（手打ちでのみ到達する `search://search://…`, #1763）。
    #[test]
    fn nested_delegation_unwraps_all_the_way_down() {
        let base: Arc<dyn FileSystem> = Arc::new(FsA);
        let inner: Arc<dyn FileSystem> = Arc::new(Wrapper(base.clone()));
        let outer: Arc<dyn FileSystem> = Arc::new(Wrapper(inner));

        assert!(is_same_filesystem(outer.as_ref(), base.as_ref()));
    }

    /// 委譲ラッパー越しの資源キーは基底のキーと一致する（#1475）。ラッパー自身の番地を
    /// 使うと `resource_key_of` が同じ実体を別キーとして扱ってしまう。
    #[test]
    fn resource_key_of_unwraps_delegation_wrappers() {
        let base: Arc<dyn FileSystem> = Arc::new(FsA);
        let wrapper: Arc<dyn FileSystem> = Arc::new(Wrapper(base.clone()));

        let base_key = resource_key_of(base.as_ref(), Path::new("x"));
        let wrapper_key = resource_key_of(wrapper.as_ref(), Path::new("x"));

        match (base_key, wrapper_key) {
            (ResourceKey::Instance(a), ResourceKey::Instance(b)) => assert_eq!(a, b),
            other => panic!("Instance キーが一致するはず: {other:?}"),
        }
    }

    /// `resource_key` を宣言しない FS どうしは、別インスタンスなら別キー（#1475）。
    #[test]
    fn two_instances_get_two_keys() {
        let fs1: Arc<dyn FileSystem> = Arc::new(FsA);
        let fs2: Arc<dyn FileSystem> = Arc::new(FsA);

        let key1 = resource_key_of(fs1.as_ref(), Path::new("x"));
        let key2 = resource_key_of(fs2.as_ref(), Path::new("x"));

        match (key1, key2) {
            (ResourceKey::Instance(a), ResourceKey::Instance(b)) => assert_ne!(a, b),
            other => panic!("Instance キーが得られるはず: {other:?}"),
        }
    }

    // ---- format_lock_holders（#1348）----

    fn holder(pid: u32, name: &str) -> LockHolder {
        LockHolder {
            pid,
            name: name.to_string(),
        }
    }

    #[test]
    fn format_lock_holders_shows_one_holder() {
        assert_eq!(
            format_lock_holders(&[holder(1234, "explorer.exe")]),
            "explorer.exe (PID 1234)"
        );
    }

    /// 名前が空（空白のみ含む）なら PID だけにする。
    #[test]
    fn format_lock_holders_falls_back_to_pid_when_name_is_empty() {
        assert_eq!(format_lock_holders(&[holder(42, "")]), "PID 42");
        assert_eq!(format_lock_holders(&[holder(42, "   ")]), "PID 42");
    }

    /// 5 件を超えたら先頭 5 件までにして打ち切りを示す。
    #[test]
    fn format_lock_holders_truncates_after_five() {
        let holders: Vec<LockHolder> = (1..=6).map(|i| holder(i, &format!("proc{i}"))).collect();
        assert_eq!(
            format_lock_holders(&holders),
            "proc1 (PID 1), proc2 (PID 2), proc3 (PID 3), proc4 (PID 4), proc5 (PID 5), …"
        );
    }
}
