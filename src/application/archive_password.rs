//! 暗号化書庫のパスワード（#1397）。
//!
//! パスワード付きの ZIP / 7z / rar を展開・閲覧するには、書庫ごとに違う鍵を持ち回る必要がある。
//! ここはその預かり所で、構造は [`ArchiveEncoding`] とまったく同じ——**書庫 1 つ単位**の値を
//! 1 つの解決器が持ち、それを閲覧側（provider）と展開側（`LocalFileSystem`）へ**同じ `Arc` で
//! 配る**（#1502 の「1 つの解決器を配る」）。展開のために 1 度入れた鍵で、そのまま一覧も
//! プレビューも読めるのはこの形のため。片側だけに配ると「展開はできるのに中身が見えない」
//! （あるいはその逆）が生まれる。
//!
//! [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
//!
//! # 尋ねるのは利用者が始めた経路だけ
//!
//! ここは**預かるだけで尋ねない**。プロンプトを出すのは利用者が明示的に始めた 4 経路
//! ——展開コマンドと書庫から外へのコピー／移動（#2187。どちらも
//! [`ArchivePasswordSource`](crate::domain::file_system::ArchivePasswordSource) を渡される）、
//! `archive://` を開こうとして「鍵が要る」で失敗したナビゲーション、明示コマンド
//! 「書庫のパスワードを入力」（#2177）——だけである。provider は預かっている鍵を黙って
//! 使うだけで、無ければ従来どおり失敗する。経路ごとの預け方は [`ArchivePassword::set`] を参照。
//!
//! provider 自身に尋ねさせると、サムネイル生成・内容検索・ネストした書庫への進入といった
//! **利用者が始めていない走査**からモーダルが飛び出す。どれもワーカースレッドから
//! `read_entry` を引くので、「今どのフォルダーを見ているか」とは無関係に、何件でも、
//! 予告なく出うる。尋ねる経路を数え上げられる形にしておくのがこの分担の目的である。
//!
//! # 値をどこにも書き出さない
//!
//! - **設定ファイルへ書かない。** セッション限り（[`ArchiveEncoding`] の上書きと同じ扱い）。
//!   恒久的に覚える仕組みは資格情報ストア（DPAPI）の領分で、書庫 1 つのための一時的な鍵とは
//!   要求が違う。
//! - **ログへ出さない。** この型は [`std::fmt::Debug`] を実装しない。導出すると
//!   `{:?}` 1 つで平文が混ざり、`log::debug!` の 1 行で流出する。
//! - **照合キーに使わない。** 表を引くキーは書庫のパス（UTF-16 のまま）で、パスワードは
//!   値の側にしか現れない。
//!
//! # キーは物理パスではなく書庫の同一性（#1972）
//!
//! 引き当てのキーは [`identity_of`] が作る [`ArchiveIdentity`]——**物理の根と、その中を
//! 辿る成分列**——である。物理の書庫を直に開くなら成分列は空で、`outer.zip` の中の
//! `inner.7z` なら根が `outer.zip`・成分列が `[inner.7z]` になる。
//!
//! **1 本のパスへ畳まない**（PR#1976 レビュー P1）。根は Windows のパスなので大文字小文字を
//! 畳むが、書庫の中の名前は書庫が決めた文字列で provider は完全一致で列挙する——同じ
//! `outer.zip` の中に `secret.zip` と `SECRET.ZIP` が両方在って別々に開ける。比較規則は
//! [`same_archive_identity`] が 1 か所で持つ。
//!
//! [`ArchiveIdentity`]: crate::domain::archive_identity::ArchiveIdentity
//!
//! 物理パスで引けないのは、**内側の書庫に物理パスが無い**ため。ネストした書庫は
//! `ArchiveSchemeProvider` が一時ファイルへ書き出してから provider へ渡すので、provider が
//! 受け取るのは `tempfile::tempdir()` が開くたびに作る**別々のパス**になる。そこへ預けても
//! 次の開き直しには効かず、鍵を入れても開けないまま同じプロンプトが出続けた（#1972）。
//!
//! provider の契約（「受け取った物理パスで引く」）は変えない——[`ArchiveProvider`] の
//! 5 メソッドすべてが物理パス 1 本を受け取る形で、production の実装 11 件すべてがそれに
//! 乗っている。代わりに
//! **一時パスを同一性の別名として預かり所が知る**（[`ArchivePassword::alias`]）。別名を登録
//! するのは書き出した当人（[`ArchiveFileSystemFactory`]）で、生存期間はその書庫を読む
//! `FileSystem` と同じ。**鍵そのものは複製しない**ので、平文の置き場所は増えない。
//!
//! [`ArchiveProvider`]: crate::domain::archive_provider::ArchiveProvider
//! [`ArchiveFileSystemFactory`]: crate::domain::archive_provider::ArchiveFileSystemFactory

use crate::domain::archive_identity::ArchiveIdentity;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use std::sync::{Arc, RwLock};

/// 書庫の**同一性**（#1972）。鍵を預ける側と引く側が使う**唯一のキーの作り方**。
///
/// 根（`Physical(p)` までさかのぼった物理パス）と、その中を辿る成分列を別々に持つ
/// （[`ArchiveIdentity`](crate::domain::archive_identity::ArchiveIdentity)）。畳まない理由は
/// [`same_archive_identity`] を参照。
///
/// # 通常成分だけで表せない名前は鍵を持てない
///
/// **書庫の中の名前は書庫を作った側が決める。** 内部パスが通常成分（`Component::Normal`）
/// だけで表せないなら、この関数は `None` を返す——その書庫は鍵の対象外になる（尋ねられず、
/// 預けられない）。
///
/// **落とす（無視する）のでは足りない**（PR#1976 レビュー P1）。`C:/secret.zip` から
/// `Prefix` と `RootDir` を捨てると `secret.zip` になり、**同じ書庫の中に並んでいる通常の
/// `secret.zip` と同じキー**になる。ZIP は `C:` を合成ディレクトリとして列挙するのでどちらも
/// 進入でき、通常のほうへ入れた鍵が細工されたほうの provider へ渡る——書庫の外へ出るまでも
/// なく、`#1563` が守っている「鍵を指していない書庫へ漏らさない」境界が内側で破れる。
/// エスケープして畳まずに含める手もあるが、**衝突しない形かどうかがエスケープの実装に
/// 依存する**。ここは「表せないものは持てない」で線を引く。
///
/// 失うのは、`./x` や `..` を含む名前のエントリで鍵を使えることだけである。暗号化に対応して
/// いる形式（ZIP / 7z / rar）でその綴りが現れるのは異常な書庫に限られる。
///
/// **[`ArchiveEncodingController::root_archive`] とは別物**（あちらは根の物理書庫まで畳む）。
/// エンコーディング（#1502）の上書きは根の復号結果として内側の名前ごと変えるので根が正しく、
/// 鍵は書庫 1 つずつ違うのでここが正しい。用途が違うキーを共有すると、外側の鍵と内側の鍵が
/// 同じ書庫として畳まれる。
///
/// [`ArchiveEncodingController::root_archive`]:
///     crate::presentation::windows::window_state::ArchiveEncodingController::root_archive
pub fn identity_of(archive: &VirtualPath) -> Option<ArchiveIdentity> {
    match archive {
        VirtualPath::Physical(path) => Some(ArchiveIdentity::physical(path.clone())),
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => {
            let mut identity = identity_of(archive_path)?;
            for component in internal_path.components() {
                let std::path::Component::Normal(name) = component else {
                    return None;
                };
                identity = identity.join(name);
            }
            Some(identity)
        }
        _ => None,
    }
}

/// 2 つの同一性が**同じ書庫**を指すか（PR#1976 レビュー P1）。
///
/// **領域ごとに規則が違う。** 根は Windows のパスなので序数・大文字小文字非区別で比べ
/// （[`path_identity::same_path`]）、書庫の中の成分は書庫が決めた名前なので**そのまま**
/// 比べる。`OsStr` の `==` は Windows では UTF-16 コードユニット列の完全一致なので、
/// 大文字小文字も未対サロゲート（#1563）も区別する。
///
/// 全体を 1 本のパスへ畳んで非区別で比べると、同じ `outer.zip` の中に並ぶ `secret.zip` と
/// `SECRET.ZIP`（provider は完全一致で列挙するので**両方開ける**）が同じ書庫になり、片方の
/// 鍵がもう片方へ渡る。
///
/// [`path_identity::same_path`]: crate::infrastructure::path_identity::same_path
pub fn same_archive_identity(left: &ArchiveIdentity, right: &ArchiveIdentity) -> bool {
    use crate::infrastructure::path_identity;

    path_identity::same_path(left.root(), right.root()) && left.inside() == right.inside()
}

/// 書庫ごとのパスワードの預かり所（#1397）。アプリ全体で **ただ 1 つ**作る。
///
/// [`Debug`](std::fmt::Debug) は**意図的に実装しない**（モジュールの説明を参照）。
#[derive(Default)]
pub struct ArchivePassword {
    /// 物理アーカイブパスの UTF-16 列（無変換）とパスワードの対。
    ///
    /// **`HashMap` にしない。** 「同じ書庫か」は Windows の序数・大文字小文字非区別の比較器
    /// （[`path_identity::same_wide`]）で決まり、それと整合するハッシュを作る手段が無いため、
    /// 線形に突き合わせる。件数は**利用者がこのセッションで鍵を入れた書庫の数**（通常 0〜数件）
    /// で、1 件も無ければ比較そのものが走らない。
    ///
    /// [`path_identity::same_wide`]: crate::infrastructure::path_identity::same_wide
    entries: RwLock<Vec<(ArchiveIdentity, String)>>,
    /// ネストした書庫を読むために書き出した**一時パス**と、その書庫の同一性の対（#1972）。
    ///
    /// [`password_for`](Self::password_for) は引く前にここで読み替える。**鍵は入っていない**
    /// ——値の側にあるのはパスだけで、平文の置き場所は `entries` 1 つのままである。
    ///
    /// 伸び続けない: 登録は [`ArchivePassword::alias`] が返す guard の生存期間だけで、その
    /// guard は書庫を読む `FileSystem` が持つ。同時に生きるのは開いている書庫の数（タブ数程度）。
    ///
    /// キー側は**実在の一時パス**なので Windows の規則（`same_wide`）で引く。値側は書庫の
    /// 同一性で、そちらの比較規則は [`same_archive_identity`] が持つ。
    aliases: RwLock<Vec<(Vec<u16>, ArchiveIdentity)>>,
}

impl ArchivePassword {
    /// 空の預かり所を作る。
    pub fn new() -> Self {
        Self::default()
    }

    /// `archive_path` に預かっている鍵（無ければ `None`）。
    ///
    /// **尋ねない。** 呼び出し側が provider（黙って使う）か、プロンプトを持つ経路かに関わらず、
    /// ここは覚えている値を返すだけである。
    ///
    /// 渡すのは provider が受け取った**物理パス**でよい。ネストした書庫の一時パスは
    /// [`alias`](Self::alias) で登録された同一性へ読み替えてから引く（#1972）。
    pub fn password_for(&self, archive_path: &Path) -> Option<String> {
        if self.entries.read().ok()?.is_empty() {
            // 鍵を 1 つも預かっていないのが通常の状態。比較器を呼ばずに抜ける（別名の
            // 読み替えより先に抜ける——読み替えた先にも預かりは無い）。
            return None;
        }
        self.password_for_identity(&self.identity_for(archive_path))
    }

    /// `identity` に預かっている鍵（無ければ `None`）。
    ///
    /// 鍵を預けた側（プロンプト）が「何を預けたか」を確かめる入口。provider 側は物理パスしか
    /// 持たないので [`password_for`](Self::password_for) を使う。
    pub fn password_for_identity(&self, identity: &ArchiveIdentity) -> Option<String> {
        let entries = self.entries.read().ok()?;
        entries
            .iter()
            .find(|(stored, _)| same_archive_identity(stored, identity))
            .map(|(_, password)| password.clone())
    }

    /// provider が受け取った物理パス（ネストなら一時パス）を、別名が登録されていれば書庫の
    /// 同一性へ読み替える（#1972）。読み替えが無ければ、その物理パスそのものを指す同一性になる。
    ///
    /// 別名が生きているのは、その書庫を読む [`FileSystem`](crate::domain::file_system::FileSystem)
    /// と同じ期間（#1972）なので、**その FS を持っている呼び出し側が引く分には必ず当たる**
    /// （書庫内書庫への `open_read_with_password` のコピー元も同じ FS が引くので当たる、#2187）。
    ///
    /// **1 段しか辿らない。** 同一性は [`identity_of`] が `VirtualPath` から直に組み立てるので、
    /// 多段ネストでも「一時パス → その書庫の同一性」の 1 対で足りる。連鎖させると、別名の
    /// 登録順という関係の無いものが答えを左右する。
    pub fn identity_for(&self, physical: &Path) -> ArchiveIdentity {
        use crate::infrastructure::path_identity;

        let fallback = || ArchiveIdentity::physical(physical.to_path_buf());
        let Ok(aliases) = self.aliases.read() else {
            return fallback();
        };
        let wide = path_identity::wide(physical);
        aliases
            .iter()
            .find(|(temp, _)| path_identity::same_wide(temp, &wide))
            .map(|(_, identity)| identity.clone())
            .unwrap_or_else(fallback)
    }

    /// ネストした書庫を書き出した `physical`（一時パス）を、その書庫の `identity` の別名として
    /// 登録する（#1972）。**戻り値の guard が落ちるまで**有効。
    ///
    /// 呼ぶのは書き出した当人だけ（[`ArchiveFileSystemFactory::create`]）。guard はその書庫を
    /// 読む `FileSystem` が持つので、一時ファイルが消えるのと同時に別名も消える。
    ///
    /// [`ArchiveFileSystemFactory::create`]:
    ///     crate::domain::archive_provider::ArchiveFileSystemFactory::create
    pub fn alias(
        store: &Arc<Self>,
        physical: &Path,
        identity: &ArchiveIdentity,
    ) -> ArchiveAliasGuard {
        use crate::infrastructure::path_identity;

        let physical = path_identity::wide(physical);
        if let Ok(mut aliases) = store.aliases.write() {
            // 一時パスは開くたびに新しいので通常は重複しないが、同じ綴りが 2 つ残ると
            // どちらが当たるかが並び順まかせになる（`set` と同じ規律）。
            aliases.retain(|(temp, _)| !path_identity::same_wide(temp, &physical));
            aliases.push((physical.clone(), identity.clone()));
        }
        ArchiveAliasGuard {
            store: store.clone(),
            physical,
        }
    }

    /// 別名を外す（[`ArchiveAliasGuard`] の `Drop` から）。
    fn remove_alias(&self, physical: &[u16]) {
        use crate::infrastructure::path_identity;

        if let Ok(mut aliases) = self.aliases.write() {
            aliases.retain(|(temp, _)| !path_identity::same_wide(temp, physical));
        }
    }

    /// `archive_path` の鍵を預ける（`None` で忘れる）。
    ///
    /// **渡すのは同一性（[`identity_of`]）だけ**。[`password_for`](Self::password_for) と違い
    /// ここは別名を読み替えない（#1972）——一時パスを渡すと、**二度と現れないパスへ平文が
    /// 固定され**、別名が消えた後も表に残る。別名は「引くときだけの読み替え」であって、
    /// 預け先を増やすものではない。一時パスしか持たない呼び出し側は
    /// [`identity_for`](Self::identity_for) で読み替えてから渡す。
    ///
    /// # 預け方は経路によって 2 通り（#2188）
    ///
    /// 誤った鍵が残ったままだと、次の一覧・プレビューがその鍵で失敗し続けて「1 度間違えると
    /// その書庫は開けないまま」になる。**鍵を試す経路（展開・列挙・コピー／移動）は、自分が
    /// 試して拒否された鍵を必ず自分で捨てる**。ただし**いつ預けるか**は、鍵を試す手段が預かり所を
    /// 通るかどうかで分かれる。
    ///
    /// - **確かめてから預ける**——展開（`with_archive_password`）。形式へ鍵を直接渡して試せる
    ///   ので、通った鍵だけを `ArchivePasswordSource::accept` で預ける。拒否された鍵は
    ///   `JobArchivePassword::password` が `retry` で尋ねる直前に捨てる。
    /// - **預けてから試す**——provider が預かり所からしか鍵を受け取らない
    ///   （[`password_for`](Self::password_for)）ため、確かめる手段が「預けてもう 1 度読む」こと
    ///   そのものである経路:
    ///   - 列挙の失敗から来るプロンプト（`DirectoryListingController::open_archive_password`）は
    ///     預けて開き直し、次の失敗が `ArchivePasswordIncorrect` で戻ったら**尋ねる直前**に
    ///     捨てる（#1961。投函時に捨てると、別ペインが先に答えた正しい鍵まで巻き添えになる）。
    ///   - 書庫から外へのコピー／移動（`ArchiveFileSystem::open_read_with_password`、#2187）は
    ///     仮に預けて読み直し、通れば `accept` で確定、拒否されれば**同じ関数の中で**捨てる。
    ///     他の入口が預けていた鍵で失敗した周も拒否として扱い、その鍵も捨てる。
    ///
    /// **明示コマンド（`ArchivePasswordController::open_entry`、#2177）だけは試さずに預けて
    /// 終わる**——鍵を試すのは次にその書庫を読む経路で、捨てるのもその経路の仕事になる。
    /// 一覧が読めば `Incorrect` で列挙側が捨て、コピーが読めば上の規律で捨てるが、
    /// **プレビューは捨てない**（`read_entry` は黙って失敗するだけ）。ZIP / 7z / rar5 なら
    /// 「預かっているパスワードが違います」（`MetaReason::ArchivePasswordIncorrect`）が出て
    /// 同じコマンドで上書きすればよい。**RAR4 の中身だけ暗号化は検証値を持たない**ので誤鍵は
    /// `ArchiveError`（#2151）になり、プレビューは汎用の「生成できませんでした」のまま誤鍵が
    /// 残り続ける——一覧はヘッダー平文で鍵に関わらず通るため、その書庫をコピーするか利用者が
    /// 上書きするまで捨てられない。
    pub fn set(&self, identity: &ArchiveIdentity, password: Option<String>) {
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        // 既存の綴りが残っていると、次の引き当てでどちらが当たるか分からなくなる。
        // 預けるときも忘れるときも、まず同じ書庫を指す項目を全部落としてから入れ直す。
        entries.retain(|(stored, _)| !same_archive_identity(stored, identity));
        if let Some(password) = password {
            entries.push((identity.clone(), password));
        }
    }

    /// 鍵を 1 つも預かっていないか。**テストが「どこにも残っていない」を確かめるための入口**で、
    /// 本番の判断には使わない（本番は必ず書庫を指定して [`password_for`](Self::password_for) を引く）。
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.read().map(|e| e.is_empty()).unwrap_or(true)
    }

    /// 登録中の別名の件数。**テストが「guard と一緒に消える」を確かめるための入口**。
    #[cfg(test)]
    pub(crate) fn alias_count(&self) -> usize {
        self.aliases.read().map(|a| a.len()).unwrap_or(0)
    }
}

/// [`ArchivePassword::alias`] の登録を生かしておく引換券（#1972）。
///
/// **落とすと別名も消える。** ネストした書庫の一時ファイルは、それを読む `FileSystem` と
/// 同時に消える——別名だけが残ると、二度と現れないパスの項目が溜まっていく。
pub struct ArchiveAliasGuard {
    store: Arc<ArchivePassword>,
    /// 登録した一時パス（UTF-16 のまま。[`ArchivePassword::aliases`] のキーと同じ形）。
    physical: Vec<u16>,
}

impl Drop for ArchiveAliasGuard {
    fn drop(&mut self) {
        self.store.remove_alias(&self.physical);
    }
}

/// 展開ジョブと、書庫から外へのコピー／移動（#2187）が使う調達先（#1397）。
/// **預かり所と尋ね先を束ねる唯一の場所**。
///
/// 展開側（infrastructure）は「鍵をどこから得ているか」を知らないので、覚えている値を返すのか
/// 利用者へ尋ねるのかの判断はここにしかない。判断は 2 行に尽きる:
///
/// - `retry` が偽なら**まず預かっている鍵**。ここで尋ねてしまうと、覚えているのに毎回訊く。
/// - `retry` が真なら**預かりを捨ててから尋ねる**。捨てないと、拒否された鍵がそのまま次の
///   一覧・プレビューでも使われ続け、その書庫は開けないままになる。
pub struct JobArchivePassword<'a> {
    store: &'a ArchivePassword,
    ui: &'a dyn crate::domain::job_ui::JobUiDelegate,
}

impl<'a> JobArchivePassword<'a> {
    pub fn new(
        store: &'a ArchivePassword,
        ui: &'a dyn crate::domain::job_ui::JobUiDelegate,
    ) -> Self {
        Self { store, ui }
    }
}

impl crate::domain::file_system::ArchivePasswordSource for JobArchivePassword<'_> {
    fn password(&self, archive_path: &Path, retry: bool) -> Option<String> {
        // 展開（物理書庫）とコピー／移動（`ArchiveFileSystem`。ネストなら一時パス、#2187）の
        // 両方から呼ばれるので、預かり所の別名で同一性へ読み替える。物理書庫は読み替えても
        // 結果が同じなので、展開の挙動はこれまでと変わらない。
        let identity = self.store.identity_for(archive_path);
        if !retry && let Some(stored) = self.store.password_for_identity(&identity) {
            return Some(stored);
        }
        if retry {
            self.store.set(&identity, None);
        }
        // 尋ねるときに渡すのは**ファイル名だけ**。ダイアログはどの書庫かを示せればよく、
        // フルパスを出すと長いパスでレイアウトが崩れる。
        let name = archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.ui.ask_archive_password(&name, retry)
    }

    fn accept(&self, archive_path: &Path, password: &str) {
        self.store.set(
            &self.store.identity_for(archive_path),
            Some(password.to_string()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::ArchivePasswordSource;
    use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// 物理書庫を指す同一性（鍵を預ける側のキー）。
    fn archive(path: &str) -> ArchiveIdentity {
        ArchiveIdentity::physical(PathBuf::from(path))
    }

    /// 同一性を見比べやすい形へ分解する（根と、書庫の中の成分列）。
    fn parts(identity: &ArchiveIdentity) -> (PathBuf, Vec<String>) {
        (
            identity.root().to_path_buf(),
            identity
                .inside()
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect(),
        )
    }

    #[test]
    fn nothing_is_remembered_until_something_is_stored() {
        let store = ArchivePassword::new();
        assert!(store.is_empty());
        assert_eq!(store.password_for(Path::new(r"C:\a.zip")), None);
    }

    /// 鍵は**書庫 1 つ単位**。ほかの書庫へ漏れない。
    #[test]
    fn a_password_applies_only_to_the_archive_it_was_stored_on() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\secret.zip"), Some("hunter2".to_string()));

        assert_eq!(
            store.password_for(Path::new(r"C:\secret.zip")),
            Some("hunter2".to_string())
        );
        assert_eq!(store.password_for(Path::new(r"C:\other.zip")), None);
    }

    /// 忘れるのは「空文字を入れる」ではなく**表から消す**。空文字を残すと、鍵なしで開ける
    /// 書庫と「鍵は預かっているが空」の区別が付かなくなる。
    #[test]
    fn forgetting_removes_the_entry() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\a.zip"), Some("pw".to_string()));
        store.set(&archive(r"C:\a.zip"), None);

        assert_eq!(store.password_for(Path::new(r"C:\a.zip")), None);
        assert!(store.is_empty());
    }

    /// **別の綴りで入れ直しても、指す先は 1 つに保たれる。** 表は線形に突き合わせるので、
    /// 同じ書庫を指す項目が 2 つ残ると「どちらが当たるか」が並び順まかせになる。
    #[test]
    fn storing_again_with_different_casing_replaces_the_entry() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\Temp\A.zip"), Some("old".to_string()));
        store.set(&archive(r"c:\temp\a.zip"), Some("new".to_string()));

        assert_eq!(
            store.password_for(Path::new(r"C:\Temp\A.zip")),
            Some("new".to_string())
        );
        assert_eq!(
            store.password_for(Path::new(r"c:\temp\a.zip")),
            Some("new".to_string())
        );

        store.set(&archive(r"C:\TEMP\A.ZIP"), None);
        assert!(
            store.is_empty(),
            "綴り違いで忘れたのに片方の項目が残っている"
        );
    }

    /// UI が指したパスと provider が受け取るパスで綴りが揺れても同じ書庫として引けること
    /// （#1502 の `lookup_ignores_path_case` と同じ材料。非 ASCII も畳む）。
    #[test]
    fn lookup_ignores_path_case() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\ärchiv\a.zip"), Some("pw".to_string()));
        assert_eq!(
            store.password_for(Path::new(r"C:\Ärchiv\a.zip")),
            Some("pw".to_string()),
            "手入力の表記で入れた鍵が、実体表記の展開に届いていない"
        );
    }

    /// 未対サロゲートを含むパス。`lead` を変えると、`String` を経由する実装では
    /// **同じ `U+FFFD` へ潰れて区別できなくなる**別々のパスになる（#1563 の材料）。
    fn lone_surrogate_archive(lead: u16) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// **未対サロゲートだけが違う 2 つの書庫は別物として扱う**（#1563 の契約 × #1397）。
    ///
    /// 引き当てキーを `to_string_lossy()` で作ると両方 `U+FFFD` へ潰れて同じ書庫に見え、
    /// 片方に入れた鍵が**もう片方の展開にも使われる**。鍵は打ち間違いを起こしうる値なので、
    /// 漏れた先で「合っているように見えて実は別の書庫の鍵」という状態を作らせない。
    #[test]
    fn archives_differing_only_in_a_lone_surrogate_are_distinct() {
        let a = lone_surrogate_archive(0xD800);
        let b = lone_surrogate_archive(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "前提: lossy 変換では区別できない 2 つのパス"
        );

        let store = ArchivePassword::new();
        store.set(
            &ArchiveIdentity::physical(a.clone()),
            Some("pw".to_string()),
        );
        assert_eq!(store.password_for(&a), Some("pw".to_string()));
        assert_eq!(
            store.password_for(&b),
            None,
            "指していない書庫へ鍵が漏れている"
        );
    }

    /// 空のパスワード（鍵なしの書庫を明示）も値として預かれる。`None`（未預かり）と混ぜない。
    #[test]
    fn an_empty_password_is_still_a_stored_value() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\a.zip"), Some(String::new()));
        assert_eq!(
            store.password_for(Path::new(r"C:\a.zip")),
            Some(String::new())
        );
        assert!(!store.is_empty());
    }

    /// 尋ねられた `(名前, retry)` を記録し、用意した答えを順に返す委譲先。
    struct RecordingUi {
        asked: Mutex<Vec<(String, bool)>>,
        answers: Mutex<Vec<Option<String>>>,
    }

    impl RecordingUi {
        fn new(answers: Vec<Option<String>>) -> Self {
            Self {
                asked: Mutex::new(Vec::new()),
                // 先頭から取り出すので逆順に積む。
                answers: Mutex::new(answers.into_iter().rev().collect()),
            }
        }

        fn asked(&self) -> Vec<(String, bool)> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl JobUiDelegate for RecordingUi {
        fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
            OverwriteChoice::Overwrite
        }

        fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> {
            self.asked
                .lock()
                .unwrap()
                .push((archive_name.to_string(), retry));
            self.answers.lock().unwrap().pop().flatten()
        }
    }

    /// **覚えている鍵があるあいだは尋ねない。** 尋ねてしまうと、同じ書庫を続けて展開・閲覧する
    /// たびにプロンプトが出る。
    #[test]
    fn a_stored_password_is_reused_without_asking() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(
            &ArchiveIdentity::physical(archive.clone()),
            Some("pw".to_string()),
        );

        let ui = RecordingUi::new(vec![]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, false), Some("pw".to_string()));
        assert!(ui.asked().is_empty(), "覚えているのに尋ねている");
    }

    /// 覚えていなければ尋ね、**渡す名前はファイル名だけ**（パス全体ではない）。
    #[test]
    fn an_unknown_archive_is_asked_about_by_file_name() {
        let store = ArchivePassword::new();
        let ui = RecordingUi::new(vec![Some("typed".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(
            source.password(Path::new(r"C:\deep\path\secret.zip"), false),
            Some("typed".to_string())
        );
        assert_eq!(ui.asked(), vec![("secret.zip".to_string(), false)]);
    }

    /// **尋ねただけでは覚えない。** 入力された時点で覚えると、打ち間違いが次の一覧・
    /// プレビューへ引き継がれ、その書庫が開けないままになる。
    #[test]
    fn asking_alone_does_not_store_the_answer() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        let ui = RecordingUi::new(vec![Some("typed".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        source.password(&archive, false);
        assert!(store.is_empty(), "通ったか分からない鍵を覚えている");

        source.accept(&archive, "typed");
        assert_eq!(store.password_for(&archive), Some("typed".to_string()));
    }

    /// **拒否された鍵は覚えたまま尋ねない。** 捨てないと、この書庫は以後の一覧・プレビューでも
    /// 同じ鍵で失敗し続け、指定し直す手段が無くなる。
    #[test]
    fn a_rejected_password_is_forgotten_before_asking_again() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(
            &ArchiveIdentity::physical(archive.clone()),
            Some("wrong".to_string()),
        );

        let ui = RecordingUi::new(vec![Some("right".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, true), Some("right".to_string()));
        assert_eq!(ui.asked(), vec![("secret.zip".to_string(), true)]);
        assert!(
            store.is_empty(),
            "拒否された鍵が預かりに残っている（次の閲覧も同じ鍵で失敗する）"
        );
    }

    /// 中断（`None`）は覚えるものが何も無い。前に預かっていた鍵も戻さない。
    #[test]
    fn a_cancelled_prompt_leaves_nothing_stored() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(
            &ArchiveIdentity::physical(archive.clone()),
            Some("wrong".to_string()),
        );

        let ui = RecordingUi::new(vec![None]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, true), None);
        assert!(store.is_empty());
    }

    // ─── 書庫の同一性と一時パスの別名（#1972） ─────────────────────────────

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    /// 物理書庫はパスがそのまま同一性（今までの引き当てが変わらない）。
    #[test]
    fn a_physical_archive_is_identified_by_its_own_path() {
        let identity = identity_of(&physical(r"C:\work\a.zip")).expect("物理書庫の同一性");
        assert_eq!(
            parts(&identity),
            (PathBuf::from(r"C:\work\a.zip"), Vec::new())
        );
        assert!(identity.is_physical());
    }

    /// ネストは**内側まで含めて**1 つの書庫を指す。根まで畳むと、外側の鍵と内側の鍵が
    /// 同じ書庫になる。
    #[test]
    fn a_nested_archive_is_identified_down_to_the_inner_one() {
        let inner = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\outer.zip"),
            PathBuf::from("inner.7z"),
        );
        assert_eq!(
            parts(&identity_of(&inner).expect("ネストした書庫の同一性")),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["inner.7z".to_string()]
            )
        );
    }

    /// 多段でも段ごとに違う書庫になる（各段が自分の鍵を持てる）。
    #[test]
    fn each_level_of_a_deeply_nested_chain_is_a_different_archive() {
        let mid = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\outer.zip"),
            PathBuf::from("mid.zip"),
        );
        let inner = VirtualPath::Archive {
            archive_path: Box::new(mid.clone()),
            internal_path: PathBuf::from("inner.7z"),
        };

        let mid_identity = identity_of(&mid).expect("中間の書庫");
        let inner_identity = identity_of(&inner).expect("内側の書庫");
        assert_eq!(
            parts(&mid_identity),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["mid.zip".to_string()]
            )
        );
        assert_eq!(
            parts(&inner_identity),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["mid.zip".to_string(), "inner.7z".to_string()]
            )
        );
        assert!(!same_archive_identity(&mid_identity, &inner_identity));
    }

    /// **書庫の中の名前で、鍵のキーを書庫の外へ持ち出せない**（#1972）。
    ///
    /// エントリ名は書庫を作った側が決める。`PathBuf::join` は絶対パスで置き換わるので、
    /// 継ぎ足す形のままだと `C:/secret.zip` という名前のエントリ 1 つで、利用者が実在の
    /// `C:\secret.zip` へ入れた鍵が細工された書庫の側で使われてしまう。
    #[test]
    fn an_absolute_entry_name_has_no_identity() {
        let crafted = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\evil.zip"),
            PathBuf::from(r"C:\secret.zip"),
        );

        assert!(
            identity_of(&crafted).is_none(),
            "通常成分だけで表せない名前に鍵のキーを与えている"
        );
    }

    /// `..` も同じ扱い（1 つ外の書庫の鍵を指せてしまう）。
    #[test]
    fn a_parent_component_in_an_entry_name_has_no_identity() {
        let crafted = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from(r"C:\work\outer.zip"),
                PathBuf::from("mid.zip"),
            )),
            internal_path: PathBuf::from(r"..\..\secret.7z"),
        };

        assert!(identity_of(&crafted).is_none());
    }

    /// **親の段に異常成分があれば、その内側も鍵を持てない**。段ごとに判定して内側だけ通すと、
    /// 細工された中間の書庫の中身が通常の経路と同じキーへ落ちる。
    #[test]
    fn an_abnormal_component_anywhere_in_the_chain_removes_the_identity() {
        let crafted = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from(r"C:\work\outer.zip"),
                PathBuf::from(r"C:/mid.zip"),
            )),
            internal_path: PathBuf::from("inner.7z"),
        };

        assert!(identity_of(&crafted).is_none());
    }
    /// **同じ書庫の中でも、細工された名前を通常のエントリと同じキーへ畳まない**
    /// （PR#1976 レビュー P1）。
    ///
    /// `outer.zip` の中に `secret.zip`（通常）と `C:/secret.zip`（細工）が並んでいると、
    /// 後者は ZIP の列挙で `C:` という合成ディレクトリの下に現れて**進入できる**。非通常成分を
    /// 落とすだけだと両者が同じ同一性になり、通常のほうへ入れた鍵が細工されたほうの provider
    /// へ渡る——この関数が守っている「鍵を指していない書庫へ漏らさない」境界が、書庫の外へ
    /// 出るまでもなく内側で破れる。
    #[test]
    fn a_crafted_entry_name_does_not_share_a_key_with_a_sibling() {
        let outer = PathBuf::from(r"C:\work\outer.zip");
        let normal = identity_of(&VirtualPath::from_archive(
            outer.clone(),
            PathBuf::from("secret.zip"),
        ));
        let crafted = identity_of(&VirtualPath::from_archive(
            outer,
            PathBuf::from(r"C:/secret.zip"),
        ));

        assert_eq!(
            parts(&normal.expect("通常のエントリは同一性を持てる")),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["secret.zip".to_string()]
            )
        );
        assert!(
            crafted.is_none(),
            "細工されたエントリ名に鍵のキーを与えている（通常のエントリと畳まりうる）"
        );
    }

    /// **同じ書庫の中では大文字小文字を区別する**（PR#1976 レビュー P1 の 2 件目）。
    ///
    /// 物理パスは Windows の規則で `C:\A.ZIP` と `c:\a.zip` が同じファイルだが、書庫の中の
    /// 名前は書庫が決めた文字列で、provider は完全一致で列挙・検索する——つまり同じ
    /// `outer.zip` の中に `secret.zip` と `SECRET.ZIP` が**両方在って別々に開ける**。
    /// 全体を 1 本のパスへ畳んで非区別で比べると、片方へ入れた鍵がもう片方の provider へ渡り、
    /// 片方の入れ直しでもう片方の鍵まで消える。
    #[test]
    fn two_entries_differing_only_in_case_do_not_share_a_key() {
        let outer = PathBuf::from(r"C:\work\outer.zip");
        let lower = identity_of(&VirtualPath::from_archive(
            outer.clone(),
            PathBuf::from("secret.zip"),
        ))
        .expect("通常のエントリ");
        let upper = identity_of(&VirtualPath::from_archive(
            outer,
            PathBuf::from("SECRET.ZIP"),
        ))
        .expect("大文字のエントリ");

        assert!(
            !same_archive_identity(&lower, &upper),
            "同じ書庫の中の別のエントリが同じ鍵キーになっている"
        );

        let store = ArchivePassword::new();
        store.set(&lower, Some("hunter2".to_string()));
        assert_eq!(
            store.password_for_identity(&upper),
            None,
            "指していない書庫へ鍵が漏れている"
        );

        // 片方を忘れても、もう片方の鍵は残る（入れ直しが巻き添えにしない）。
        store.set(&upper, Some("swordfish".to_string()));
        store.set(&upper, None);
        assert_eq!(
            store.password_for_identity(&lower),
            Some("hunter2".to_string()),
            "別のエントリの入れ直しで鍵が消えている"
        );
    }

    /// **根の綴り揺れは今までどおり畳む**（#1502 と同じ規則）。中を区別するようにしても、
    /// 物理パスの側の非区別は失わない。
    #[test]
    fn the_physical_root_still_folds_case_for_a_nested_archive() {
        let lower = identity_of(&VirtualPath::from_archive(
            PathBuf::from(r"c:\work\outer.zip"),
            PathBuf::from("inner.7z"),
        ))
        .unwrap();
        let upper = identity_of(&VirtualPath::from_archive(
            PathBuf::from(r"C:\WORK\OUTER.ZIP"),
            PathBuf::from("inner.7z"),
        ))
        .unwrap();

        assert!(
            same_archive_identity(&lower, &upper),
            "同じ物理書庫を指す 2 つの綴りが別の書庫として扱われている"
        );
    }

    /// 書庫ではないパス（クラウド等）には同一性が無い。
    #[test]
    fn a_path_that_is_not_an_archive_has_no_identity() {
        assert!(identity_of(&VirtualPath::Shell("::{GUID}".to_string())).is_none());
    }

    /// **別名を張った一時パスから、同一性へ預けた鍵が引ける**（#1972 の本題）。
    #[test]
    fn a_temporary_path_resolves_to_the_archive_it_was_spilled_from() {
        let store = Arc::new(ArchivePassword::new());
        let identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        store.set(&identity, Some("hunter2".to_string()));

        assert_eq!(
            store.password_for(&temp),
            None,
            "別名を張る前から引けている"
        );

        let guard = ArchivePassword::alias(&store, &temp, &identity);
        assert_eq!(store.password_for(&temp), Some("hunter2".to_string()));

        drop(guard);
        assert_eq!(
            store.password_for(&temp),
            None,
            "guard を落としても別名が残っている"
        );
    }

    /// **別名は鍵を複製しない。** 忘れさせるのは同一性 1 か所で、別名の側に写しが残ると
    /// 拒否された鍵が生き延びる。
    #[test]
    fn forgetting_the_key_reaches_the_aliased_path_too() {
        let store = Arc::new(ArchivePassword::new());
        let identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        store.set(&identity, Some("wrong".to_string()));
        let _guard = ArchivePassword::alias(&store, &temp, &identity);

        store.set(&identity, None);

        assert_eq!(store.password_for(&temp), None);
        assert!(store.is_empty(), "別名の側に鍵の写しが残っている");
    }

    /// 別名は張った一時パスにしか効かない（別の書庫の一時パスへ漏れない）。
    #[test]
    fn an_alias_applies_only_to_the_path_it_was_registered_for() {
        let store = Arc::new(ArchivePassword::new());
        let identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        store.set(&identity, Some("hunter2".to_string()));
        let _guard =
            ArchivePassword::alias(&store, Path::new(r"C:\Temp\abc123\inner.7z"), &identity);

        assert_eq!(
            store.password_for(Path::new(r"C:\Temp\def456\inner.7z")),
            None,
            "別の展開で作られた一時パスへ鍵が漏れている"
        );
    }

    /// **`JobArchivePassword` は一時パスを別名で同一性へ読み替えて引く・預ける**（#2187）。
    ///
    /// コピー／移動が渡すのはネストした書庫の一時パス（`ArchiveFileSystem::archive_path`）
    /// なので、`ArchiveIdentity::physical(temp_path)` で預けると二度と現れないパスへ固定される
    /// （[`ArchivePassword::set`] の doc の注記）。`identity_for` を経由することで、通った鍵は
    /// **書庫の同一性**へ預かり、一時パスそのものへは残らないことを固定する。
    #[test]
    fn job_password_resolves_alias_for_retry_and_accept() {
        let store = Arc::new(ArchivePassword::new());
        let nested_identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        let guard = ArchivePassword::alias(&store, &temp, &nested_identity);

        let ui = RecordingUi::new(vec![]);
        let source = JobArchivePassword::new(&store, &ui);
        source.accept(&temp, "k");

        assert_eq!(
            store.password_for_identity(&nested_identity),
            Some("k".to_string()),
            "受け入れた鍵が書庫の同一性へ預かられていない"
        );
        assert_eq!(
            store.password_for_identity(&ArchiveIdentity::physical(temp.clone())),
            None,
            "一時パスそのものへ鍵が固定されている（二度と現れないパス）"
        );

        let ui = RecordingUi::new(vec![None]);
        let source = JobArchivePassword::new(&store, &ui);
        assert_eq!(source.password(&temp, true), None, "UI は None を答える");
        assert_eq!(
            store.password_for_identity(&nested_identity),
            None,
            "拒否された鍵が同一性の預かりに残っている"
        );

        drop(guard);
    }

    /// 同じ一時パスを張り直しても項目は 1 つ（引き当てが並び順まかせにならない）。
    #[test]
    fn registering_the_same_temporary_path_again_replaces_the_alias() {
        let store = Arc::new(ArchivePassword::new());
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        let first = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\a.zip"),
            vec![OsString::from("inner.7z")],
        );
        let second = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\b.zip"),
            vec![OsString::from("inner.7z")],
        );
        store.set(&second, Some("hunter2".to_string()));

        let _a = ArchivePassword::alias(&store, &temp, &first);
        let _b = ArchivePassword::alias(&store, &temp, &second);

        assert_eq!(store.alias_count(), 1);
        assert_eq!(store.password_for(&temp), Some("hunter2".to_string()));
    }
}
