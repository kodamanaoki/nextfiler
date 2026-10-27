use std::io;
use thiserror::Error;

/// [`AppError`] が運ぶ詳細文（#1652）。
///
/// **エラーを生成した時点でローカライズしない。** 言語変更は再起動なしで即時適用され
/// （`i18n::change_language`）、ジョブはワーカースレッドで走るので、生成と表示の間に切り替えが
/// 挟まる窓がある。生成時に解決すると、外側のメッセージだけが新しい言語になり詳細文が古い言語
/// のまま残る（PR #1655 のレビュー指摘）。そこで**キーと引数のまま運び、解決は表示時**に行う。
///
/// 解決するのは presentation 層（`ErrorPresenter::localize`）。domain は他のどの層にも
/// 依存しないので、ここから i18n は呼べない（`guide.md` 1.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorDetail {
    /// 開発者が書いた文言。カタログのキーと、そこへ差し込む引数だけを持つ。
    ///
    /// **引数も [`ErrorDetail`]**（#2363）。別のエラーの文言を差し込む包み型（`cause` を持つ
    /// 部分失敗など、[`AppError::as_detail`]）では引数そのものが訳す文言になりうるので、解決済みの
    /// 文字列で持つと入れ子の側を表示時に解決できない。
    Localized {
        key: &'static str,
        args: Vec<(&'static str, ErrorDetail)>,
    },
    /// 翻訳できない文字列。OS / 外部 API 由来のメッセージ（`e.to_string()`、エラー JSON）や、
    /// パス・項目名のようにそもそも訳す対象でないもの。
    Raw(String),
}

impl ErrorDetail {
    /// 引数を取らないカタログのキー。
    pub fn key(key: &'static str) -> Self {
        Self::Localized {
            key,
            args: Vec::new(),
        }
    }

    /// 引数付きのカタログのキー。可変部（OS 由来のメッセージなど）はここへ渡す。引数は訳す
    /// 対象でないので [`ErrorDetail::Raw`] として運ぶ。
    pub fn key_with(key: &'static str, args: Vec<(&'static str, String)>) -> Self {
        Self::Localized {
            key,
            args: args
                .into_iter()
                .map(|(name, value)| (name, Self::Raw(value)))
                .collect(),
        }
    }
}

impl From<String> for ErrorDetail {
    fn from(text: String) -> Self {
        Self::Raw(text)
    }
}

impl From<&str> for ErrorDetail {
    fn from(text: &str) -> Self {
        Self::Raw(text.to_string())
    }
}

/// `thiserror` が生成する [`AppError`] の `Display` から呼ばれる。ここでは**解決しない**
/// ——domain から i18n を呼べないうえ、`Display` はログ用だから。
///
/// したがって `Localized` はキーを出す。**`e.to_string()` を利用者へ見せてはいけない**
/// （生のキーが画面に出る）。ユーザー向けの文言は必ず `ErrorPresenter::localize` を通すこと。
///
/// **引数も一緒に出す**（`key [name=value, …]`）。捨てると、失敗をログにしか出さない経路で
/// 診断情報が消える——`jump_list` はジャンプリストの更新失敗を `log::debug!("… {error}")` の
/// 1 行だけで扱うので、`("message", <Win32 のエラー>)` を落とすと**何が起きたのか追えなくなる**
/// （PR #1655 のレビュー指摘）。`fl!` で解決していた頃はこの値が本文に入っていたので、
/// 遅延解決で生じた診断上の退行だった。
impl std::fmt::Display for ErrorDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Localized { key, args } => {
                write!(f, "{key}")?;
                let mut separator = " [";
                for (name, value) in args {
                    write!(f, "{separator}{name}={value}")?;
                    separator = ", ";
                }
                if !args.is_empty() {
                    write!(f, "]")?;
                }
                Ok(())
            }
            Self::Raw(text) => write!(f, "{text}"),
        }
    }
}

#[derive(Error, Debug)]
pub enum AppError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    #[error("Path not found: {0}")]
    PathNotFound(String),

    #[error("File already exists: {0}")]
    AlreadyExists(String),

    #[error("Authentication error: {0}")]
    AuthenticationError(ErrorDetail),
    #[error("Authentication cancelled")]
    AuthenticationCancelled,
    /// 認証に必要な資格情報（client_id / client_secret 等）が未登録。
    /// `0` は対象サービス名（例: "Google Drive"）。
    ///
    /// クラウド（OAuth）の client_id / client_secret 用。接続型 FS は
    /// [`AppError::ConnectionNotRegistered`] を使う（#2720）。
    #[error("Credentials not configured: {0}")]
    CredentialsNotConfigured(String),
    /// 接続型 FS（SFTP/FTP/WebDAV/S3/Seafile）で、そのエンドポイントの接続プロファイルが無い、
    /// または資格情報が保存されていない（#2720）。`0` はエンドポイント表記 `scheme://host:port`
    /// （ユーザー名は含めない）。
    ///
    /// 「プロファイル無し」と「資格情報無し」は利用者の次の一手（ネットワークメニューから接続）が
    /// 同じなので 1 つにまとめる。
    #[error("Connection not registered: {0}")]
    ConnectionNotRegistered(String),
    /// 同じエンドポイントに接続が複数保存されていて、アドレスからどれか決められない
    /// （S3 / Seafile。#2720）。
    #[error("Ambiguous connection: {endpoint} has {count} saved connections")]
    ConnectionAmbiguous { endpoint: String, count: usize },
    /// `wpd://` のデバイス（スマホ・カメラ）が今つながっていない（#1401）。`0` はデバイス名。
    ///
    /// [`AppError::ConnectionNotRegistered`] と分けるのは、**利用者の次の一手が違う**から。
    /// あちらは接続ダイアログへ誘導するが、WPD に保存する接続は無く、ケーブルをつなぎ直す
    /// （端末側で「ファイル転送」を選び直す）しかない。つなげば再試行で通るので
    /// トースト（`Recoverable`）。
    #[error("Device not connected: {0}")]
    DeviceNotConnected(String),
    /// `wpd://` のデバイスがつながってはいるが開けない（#2760）。占有中（`ERROR_BUSY`）か
    /// 応答しない（`ERROR_DEVICE_UNREACHABLE`・`E_WPD_DEVICE_IS_HUNG`・`ERROR_SEM_TIMEOUT`）。
    /// `0` はデバイス名。画面ロックではこれにならない（開く処理は成功する。実機で実測）。
    ///
    /// [`AppError::DeviceNotConnected`] と分けるのは、**利用者の次の一手が違う**から。
    /// ケーブルはつながっている。他アプリを閉じる・それでもだめならロック解除と抜き差し。
    /// 再試行で通りうるのでトースト（`Recoverable`）。
    #[error("Device not responding: {0}")]
    DeviceUnresponsive(String),
    /// `wpd://` のデバイスが別の転送の途中で、読み取り（一覧・メタデータ・ダウンロード開始）を
    /// `ERROR_BUSY` で拒み、短い待ちのやり直しでも通らなかった（#2759）。`0` はデバイス名。
    /// 実機で拒まれ続けたのは、読むのを止めたダウンロードのストリームがあるときの、別セッションの
    /// ダウンロード開始（wpd.md §7.1）。
    ///
    /// [`AppError::DeviceUnresponsive`] と分けるのは、**利用者の次の一手が違う**から。
    /// 端末は正常で、転送が終われば通る（抜き差しは要らない）。トースト（`Recoverable`）。
    /// 切断ではないので [`is_connection_lost`](crate::domain::connection_provider::is_connection_lost)
    /// には乗せない。
    #[error("Device busy: {0}")]
    DeviceBusy(String),
    #[error("Unauthorized: token is invalid or expired")]
    Unauthorized,
    /// このファイルシステムは切断／削除で無効化済み（#1593）。`0` は対象エンドポイント
    /// （例: `"davs://nas.local:5006"`）。
    ///
    /// [`AppError::ConnectionNotRegistered`] と分けるのは、**利用者の次の一手が違う**から。
    /// あちらは「まだ繋いでいない」＝接続ダイアログへ誘導すべき状態で、ナビゲーションは
    /// それを見て接続フローへフォールバックする。こちらは「たった今そこを手放した」＝
    /// 誘導すべき先は無く、既に配られた `Arc` を掴んだままの実行中ジョブが後始末で
    /// 触りにきたときに出る。フォールバックが誤発火して**切断した直後に接続ダイアログが
    /// 開く**のを避けるため、型で区別する。
    #[error("File system retired: {0}")]
    FileSystemRetired(String),
    /// その場所の [`FileSystem`](crate::domain::FileSystem) をまだ解決できていない（#1802）。
    /// `0` は解決が失敗した理由（未ログイン・未接続など）。
    ///
    /// [`AppError::FileSystemRetired`] と違い、**一度も繋がっていない**状態を表す。前回終了時に
    /// 開いていたクラウド／接続型のタブを、ログインしないまま復元したときがこれ。
    ///
    /// # 利用者から見た振る舞いは内側と同じ
    ///
    /// [`message_key`](Self::message_key) / [`message_args`](Self::message_args) /
    /// [`severity`](Self::severity) は**内側へ委譲する**。同じ場所をアドレス欄に直接打った
    /// ときと文言が変わってしまうと、「タブから開いたときだけ違うことを言う」という
    /// 本件（#1802）と同じ形の食い違いを作ることになる。バリアントで振り分ける判定
    /// （`presence_from_app_error` など）も [`root_cause`](Self::root_cause) 越しに見ること。
    ///
    /// この包みが在るのは、埋め草の FS が**同じ失敗を何度も所有権つきで返す**必要があるため
    /// （`AppError` は `Io(io::Error)` を持つので `Clone` できない）。ログには
    /// `Unresolved(...)` として残り、「解決を経ずに掴んでいた」ことが後から分かる。
    #[error("Location is unresolved: {0}")]
    Unresolved(std::sync::Arc<AppError>),
    /// 認可されたアクセストークンのスコープ（権限）が不足している。
    /// サイレントリフレッシュでは解消せず、強制再同意（ログアウト→再ログイン）を要する。
    /// `0` は対象サービス名（例: "Google Drive"）。
    #[error("Authorization scope insufficient: {0}")]
    AuthorizationScopeInsufficient(String),

    #[error("Invalid path: {0}")]
    InvalidPath(ErrorDetail),

    /// `scheme://` の形をしているが、どのスキームにも対応していない場所（#1302）。
    /// `0` は `://` まで含めたスキーム部（例: `"dropbox://"`）。
    ///
    /// これを [`AppError::InvalidPath`] や、ローカル FS まで届いた結果の
    /// [`AppError::InvalidFileName`] と分けるのは、**利用者の次の一手が違う**から。
    /// 「パスの綴りが悪い」のではなく「その入り口が存在しない」ので、綴りを直しても
    /// 直らない。入力が URL だったことに触れないメッセージを出さないための型。
    #[error("Unsupported scheme: {0}")]
    UnsupportedScheme(String),

    /// `http://` / `https://` だが、対応クラウド（SharePoint / OneDrive / Dropbox）の
    /// いずれとしても解釈できない URL（#1302）。`0` は入力された URL 全体。
    ///
    /// [`AppError::UnsupportedScheme`] と分けるのは、https 自体は対応しているためで、
    /// 「このスキームには対応していません: https://」と言うと事実に反する。対応可否は
    /// スキームではなく URL（ホスト）で決まる、という違いをそのまま型にする。
    #[error("Unsupported URL: {0}")]
    UnsupportedUrl(String),

    /// 不透明な共有リンク（`/:f:/s/…` / `/:f:/g/…` / `1drv.ms/…`）の配下を、**名前で**
    /// 指そうとした（#1808）。`0` は入力された子の綴り。
    ///
    /// 共有リンクは「その 1 個の項目への locator」であって、子を連結できるパス URL では
    /// ない。連結した値は綴りが何であれ共有リンクと判定され続けるため、FS は解決済みの
    /// item ではなく**「別の共有 URL」**として `/shares/{id}` へ投げる（`parent()` が
    /// `None` を返すのと対、#1796）。
    ///
    /// [`AppError::UnsupportedUrl`] や [`AppError::PathNotFound`] と分けるのは、**利用者の
    /// 次の一手が違う**から。URL や名前の綴りが悪いのではないので、打ち直しても直らない。
    /// 案内すべきは「共有リンクをまず開いて、一覧から項目を選ぶ」——一覧の行は Graph の
    /// `webUrl` を持っており、そこからなら配下へ入れる。
    #[error("Sharing links have no addressable children: {0}")]
    SharingLinkHasNoChildren(String),

    /// `/$ラベル` で指されたボリュームラベルのドライブが無い（#1461）。`0` はラベル。
    #[error("No drive has the volume label: {0}")]
    VolumeLabelNotFound(String),

    /// `/$ラベル` に一致するドライブが複数ある（#1461）。どれを指すか決められないので
    /// 先頭を黙って選ばず、候補のルート（`"E:\\"` 形式）を添えて利用者に選ばせる。
    #[error("Several drives have the volume label {label}: {roots:?}")]
    VolumeLabelAmbiguous { label: String, roots: Vec<String> },

    /// 後続パスを付けられない場所（URL 型クラウドなど）へのエイリアスに、続くパスが
    /// 付いていた（#1461）。`0` はエイリアス名。
    #[error("Alias target cannot take a sub path: {0}")]
    AliasSubpathUnsupported(String),

    /// エイリアスの形をした入力に一致する登録・内蔵名が無い（#2706）。書き込みを伴う
    /// 宛先ダイアログでは、ルート相対へ落とさずこれで止める。`0` はエイリアス名（`~` を含む）。
    #[error("No folder alias matches: {0}")]
    LocationAliasNotFound(String),

    /// 共有リンクが指す項目が**自分のアカウントの中に無い**（#1806）。`0` は共有リンクの URL。
    ///
    /// Dropbox の `sharing/get_shared_link_metadata` が返す `path_lower` は、「リンク先が
    /// 認証中の利用者の Dropbox にあり、**かつ**リンクの作成者がその利用者である」ときだけ
    /// 現れる。他人が作った共有リンクは自分のパス空間に居場所を持たないので、
    /// `…/home/{パス}` へ翻訳する経路がそもそも存在しない。
    ///
    /// [`AppError::UnsupportedUrl`] と分けるのは、**URL の綴りは正しい**から。打ち直しても
    /// 直らないので、案内すべきは「ブラウザーで開く」であって「URL を確かめる」ではない。
    #[error("Shared link is not in your account: {0}")]
    SharingLinkNotInAccount(String),

    #[error("Invalid file name: {0}")]
    InvalidFileName(String),

    /// ごみ箱へ送れない名前の項目を、ごみ箱送りとして削除しようとした（#1706）。
    /// `0` は対象の名前（[`summarize_names`] で組む）。
    ///
    /// ごみ箱はシェルの機能で、末尾ピリオド / スペースの名前と裸の予約デバイス名は
    /// `IShellItem` を作れない＝シェルに渡せない（実測）。**恒久削除へ黙って倒さない**ために
    /// 型で返す——「ごみ箱へ移動します」と尋ねた後で戻せない削除をするのは、利用者が
    /// 答えた問いと違うことをすることになる。
    ///
    /// # トーストではなくモーダル（`Blocking`）
    ///
    /// 「次の一手がある＝トースト」の分類に当てはまりそうに見えるが、**トーストには入らない**。
    /// 当時のトーストは幅 320 論理 px の単一行・`DT_END_ELLIPSIS` で、実機では
    /// 「ごみ箱へ送れません（Shift+Delete」までで切れ、**肝心の次の一手と対象名が読めなかった**
    /// （#1706 の実機検証で確認。トーストは #2772 で折り返すようになった）。しかも症状は「選んだうち何件かが消えない」で、気付かれずに
    /// 同じ操作を繰り返させる。伝えるべき情報が入る器で出す。
    #[error("Cannot move to the recycle bin: {0}")]
    UntrashableName(String),

    /// 仮想ごみ箱（#1434）へ退避する項目の合計サイズが上限を超えるため、**何も消さずに**止めた。
    /// `names` は対象の名前（[`summarize_names`] で組む）、`limit` は上限の表示文字列。
    /// 次の一手（Shift+Delete）が本文に入るので [`AppError::UntrashableName`] と同じくモーダル。
    #[error("Items exceed the virtual trash limit ({limit}): {names}")]
    VirtualTrashTooLarge { names: String, limit: String },

    /// 削除を要求した項目のうち、**消えないまま残ったもの**がある（#1706 / PR#1721 のレビュー
    /// 指摘）。`0` は残った項目の名前（[`summarize_names`] で組む）。
    ///
    /// シェルの削除は 1 回の `IFileOperation` に複数項目を積むため、**1 件でも積めていれば
    /// `PerformOperations()` は成功する**。積めなかった項目を捨てると、呼び出し側は全件消えた
    /// ものとして扱い（履歴にも載る）、利用者には「消したのに残っている」だけが残る。
    ///
    /// 原因を名乗らないのは、積めない理由が 1 つに決まらないから——削除するまでの間に実体が
    /// 消えた（[`AppError::PathNotFound`] 相当）ことも、ロックや権限で `DeleteItem` が拒まれた
    /// ことも同じ形で届く。**確かなのは「これは消えていない」だけ**なので、そこだけを言う。
    ///
    /// 部分的にでも消えている以上、利用者が次に何をするかは一覧を見て決める。器に入る文言で
    /// 確実に届ける必要があるので [`AppError::UntrashableName`] と同じくモーダル。
    #[error("Some items were not deleted: {0}")]
    ItemsNotDeleted(String),

    /// [`AppError::ItemsNotDeleted`] のうち、シェルがアクセス拒否を返し、昇格の再試行（Windows の
    /// 「管理者の権限が必要です」の確認）でも消えなかった場合（#1450）。昇格の不足とは限らない
    /// （管理者にも拒否を与える ACL もある）ので、文言は原因を断定しない。保持者を名指しできたときは
    /// [`AppError::ItemsNotDeletedInUse`] を優先する。
    #[error("Some items were not deleted (administrator permission required): {0}")]
    ItemsNotDeletedAccessDenied(String),

    /// シェルを通らない書き込み（`docs/dev/specs/operations/elevation.md` §6）で、ローカルの場所が
    /// アクセス拒否になった（#2343）。中身は対象パスの表示文字列。NextFiler は昇格できない。
    /// 原因は昇格の不足とは限らない（管理者にも拒否を与える ACL もある）ので、文言は断定しない。
    /// ネットワークの場所では使わない（昇格しても直らない）。読み取りの拒否には使わない——
    /// 書き込み箇所でだけ infrastructure の `local_filesystem::write_denied` が作る。
    #[error("Write access denied: {0}")]
    WriteAccessDenied(String),

    /// [`AppError::ItemsNotDeleted`] と同じ「消えなかった」欠陥のうち、Restart Manager が
    /// **誰が掴んでいるかを名指しできた**場合（#1348）。`names` は消えなかった項目名
    /// （[`summarize_names`]）、`apps` は「ファイル名: 保持者一覧」を項目ごとに改行で
    /// 連結した文字列（[`crate::domain::file_system::format_lock_holders`] で 1 項目分を畳む）。
    ///
    /// 名指しできなければ（照会失敗・対応コードでない・保持者ゼロ）この型は使わず、従来どおり
    /// [`AppError::ItemsNotDeleted`] へ落ちる——原因を言えないのに専用の文言だけ出すと、
    /// 「使用中のはずのアプリ名」が空欄のまま来て逆に不親切になる。
    #[error("Some items were not deleted because they are in use: {names}")]
    ItemsNotDeletedInUse { names: String, apps: String },

    /// 自前 Win32 経路（`LocalFileSystem::open_write` / `rename_without_shell` /
    /// `delete_without_shell`）で、単一の項目の作成・改名・削除が**共有違反**コードで失敗し、
    /// Restart Manager が保持者を名指しできた場合（#1348）。`name` は対象の名前、`apps` は
    /// 保持者一覧（[`crate::domain::file_system::format_lock_holders`] で畳んだもの）。
    ///
    /// [`AppError::ItemsNotDeletedInUse`] は**複数項目・シェル経由**の削除に対する型
    /// （`names` は複数名の要約、判定は共有違反とアクセス拒否の両方を含む広義の使用中）
    /// なのに対し、[`AppError::FileInUse`] は**単一項目・シェルを通らない**経路（異常名の
    /// 削除・改名、`std::fs::File::create` での上書き）に対する型で、判定は共有違反だけに
    /// 絞る（`restart_manager::is_sharing_code`）——アクセス拒否は ACL 起因のこともあり、
    /// 保持者が見つかっても「このアプリが原因」と断定できないため（#1348 self-review M2）。
    /// 名指しできなければ（共有違反でない・照会失敗・保持者ゼロ）この型は使わず、従来どおり
    /// [`AppError::Io`] へ落ちる。
    ///
    /// # severity は [`AppError::Io`] と同じ（`Blocking`。明示の分岐ではなく既定へ委譲）
    ///
    /// 置き換え元がそのまま `AppError::Io` だった経路なので、深刻度の分類を変える理由が無い
    /// ——単一項目の I/O エラーは利用者の確認/対応を要する（`ErrorSeverity` の定義）。
    #[error("{name} is in use: {apps}")]
    FileInUse { name: String, apps: String },

    /// コピー / 移動 / 複製で、**転送できなかった項目**がある（#1720）。`0` は対象の名前
    /// （[`summarize_names`] で組む）。
    ///
    /// [`AppError::ItemsNotDeleted`] と同じ形の欠陥に対する型で、シェルの転送も 1 回の
    /// `IFileOperation` に複数項目を積むため、**1 件でも積めていれば `PerformOperations()` は
    /// 成功する**。積めなかった項目を捨てると「コピーしたのに宛先に無い」「移動したつもりが
    /// 元のまま」が無言で起きる。
    ///
    /// 原因を名乗らないのは、積めない理由が 1 つに決まらないから——シェルで指せない名前
    /// （末尾ピリオド / スペース・裸の予約デバイス名）も、転送するまでの間に実体が消えたことも、
    /// ロックで拒まれたことも同じ形で届く。**確かなのは「これは転送されていない」だけ**。
    ///
    /// 文言が操作の動詞（コピー / 移動 / 複製）を名乗らないのは、この 3 つの入口が同じ型を返す
    /// ため。動詞はタイトル（`error-title-with-op`）が既に持っている。
    ///
    /// [`AppError::ItemsNotDeleted`] と同じくモーダル（`Blocking`）。症状が「選んだうち何件かが
    /// 宛先に無い」で、気付かれずに同じ操作を繰り返させるうえ、次の一手（名前を変更する）まで
    /// 含めると当時のトーストの 1 行には入らなかった（#1706 の実機検証。トーストは #2772 で折り返すようになった）。
    #[error("Some items were not transferred: {0}")]
    ItemsNotTransferred(String),

    /// 属性変更の部分失敗（#2668）。`names` は失敗した項目名（[`summarize_names`]）、`cause` は
    /// 最初の失敗、`mixed` は失敗の原因（`as_detail()`）が揃わないとき true。原因が複数ありうるので
    /// 最初の失敗の原因だけを添え、`mixed` で文言を切り替える。名前一覧はトーストに入らない
    /// のでモーダル（既定の `Blocking`、#1706 と同じ理由）。
    #[error("Attributes were not changed: {names} (cause: {cause})")]
    AttributesNotChanged {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// タイムスタンプ変更の部分失敗（#2672）。`names` / `cause` / `mixed` の意味と、モーダルである
    /// 理由は [`AppError::AttributesNotChanged`] と同じ。
    #[error("Timestamps were not changed: {names} (cause: {cause})")]
    TimestampsNotChanged {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// テキストの文字コード変換（#1369）: 変換元の文字コードとして欠けなく読めないバイト列を含む。
    /// `encoding` は変換元の文字コードの表示名（固有名詞なので訳さない）。
    #[error("The text is not valid {encoding}")]
    TextUndecodable { encoding: String },

    /// テキストの文字コード変換（#1369）: 変換先の文字コードで表せない文字を含む。`ch` は最初の
    /// 1 文字、`target` は変換先の表示名（固有名詞なので訳さない）。
    #[error("Cannot represent '{ch}' in {target}")]
    TextUnmappable { ch: String, target: String },

    /// テキストの文字コード変換（#1369）: 変換できる上限（`limit_mib` MiB）を超えている。
    #[error("The file is larger than {limit_mib} MiB")]
    TextFileTooLarge { limit_mib: u64 },

    /// テキスト変換の部分失敗（#1369）。`names` / `cause` / `mixed` の意味と、モーダルである
    /// 理由は [`AppError::AttributesNotChanged`] と同じ。
    #[error("Text files were not converted: {names} (cause: {cause})")]
    TextNotConverted {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// 画像回転の部分失敗（#2016）。`names` / `cause` / `mixed` の意味と、モーダルである
    /// 理由は [`AppError::AttributesNotChanged`] と同じ。
    #[error("Images were not rotated: {names} (cause: {cause})")]
    ImageNotRotated {
        names: String,
        cause: std::sync::Arc<AppError>,
        mixed: bool,
    },

    /// 画像を回せなかった（#2016）。WIC が読めない・書けない（壊れた画像・中身と拡張子の
    /// 食い違いなど）か、置き換えの段階で他のプログラムが使用中だった。元のファイルは変わらない。
    #[error("Could not rotate the image: {0}")]
    ImageRotateFailed(String),

    /// 回そうとした画像がリンク（シンボリックリンク・不透明なリパースポイント）だった（#2016）。
    /// 書き戻しの `ReplaceFileW` はリンクそのものを通常のファイルへ置き換えてしまうので、触らずに
    /// 断る。選択時の判定（コマンドの入口）を通らない Undo / Redo・再エンコードの確認からの
    /// 頼み直しもここで止まる。
    #[error("Links cannot be rotated: {0}")]
    ImageRotateLink(String),

    /// 暗号化の解除（`DecryptFileW`）がアクセス拒否で失敗した（#2668）。他ユーザーが暗号化した
    /// 項目では EFS の鍵（証明書）が無いので、管理者として実行しても解除できない。
    /// [`AppError::WriteAccessDenied`] の昇格案内は誤誘導になるため分ける。ACL による書き込み
    /// 拒否も同じコードで届き区別できないので、文言は原因を断定しない。開発機（Home）では
    /// EFS が使えず実機未実測。
    #[error("Cannot decrypt: the encryption key is not available or write access is denied")]
    DecryptKeyUnavailable,

    /// **転送そのものは終わったのに、アクセス権の調整だけが失敗した**（#1583）。`0` は対象の
    /// 名前（[`summarize_names`] で組む）。
    ///
    /// [`AppError::ItemsNotTransferred`] と分けるのは、**起きたことが正反対**だから。あちらは
    /// 「宛先に無い」で、こちらは「宛先にあるが権限が意図と違う」。同じ型に畳むと、運べている
    /// ものを運べなかったと言うことになり、利用者は転送をやり直す——やり直しても権限は直らない。
    ///
    /// 次の一手も違う。名前を変えても解決せず、直すのは Windows のプロパティか、設定を戻して
    /// から運び直すか。**モーダル**（既定の `Blocking`）にしてあるのは、症状が
    /// 「見た目は成功しているのに権限だけ食い違う」で、気付かれないまま私的なフォルダーが
    /// 読める状態や、共有側の権限が付かない状態が残るため（#1476 の実測が示した両方向の事故）。
    #[error("Access control was not adjusted: {0}")]
    AclNotAdjusted(String),

    /// 転送の**宛先**がシェルで指せない名前を含んでいる（#1720）。`0` は原因になっている
    /// フォルダー名（パス中で最初に該当したセグメント）。
    ///
    /// [`AppError::ItemsNotTransferred`] と分けるのは、**直す対象が違う**から。転送元なら
    /// 「その項目の名前」を変えればよいが、宛先が原因のときに同じ案内を出すと、利用者は
    /// 転送しようとしているファイルの名前を見て——そこは何ともないので——**何度でも同じ操作を
    /// 繰り返す**。名指しするのは宛先のフォルダー名にする。
    ///
    /// 起きるのは祖先だけが異常名の宛先（`dotdir.\sub`）。葉が異常名なら
    /// [`AppError::InvalidFileName`] が先に止める。
    #[error("Destination cannot be addressed: {0}")]
    UnaddressableDestination(String),

    #[error("Operation cancelled")]
    OperationCancelled,

    #[error("Archive error: {0}")]
    ArchiveError(ErrorDetail),

    /// 上限付き読み取り（[`ArchiveProvider::read_entry_bounded`]）で、エントリが上限を
    /// 超えていて先頭だけを取り出せなかった（#1094）。逐次読みできない形式（RAR）で発生する。
    /// `0` はエントリのアーカイブ内パス。
    ///
    /// 「上限超過」であることを型で伝えるためだけの区別で、汎用の
    /// [`AppError::ArchiveError`] とは分ける。呼び出し側は用途に応じた文言
    /// （ネストしたアーカイブなら `archive-nested-too-large`）へ変換できる。
    ///
    /// [`ArchiveProvider::read_entry_bounded`]: crate::domain::archive_provider::ArchiveProvider::read_entry_bounded
    #[error("Archive entry exceeds the read limit: {0}")]
    ArchiveEntryTooLarge(String),

    /// 展開コマンドが対象書庫の形式を扱えない（#1275）。`0` は書庫のファイル名。
    ///
    /// 展開できるのは作成できる 7 形式（[`ArchiveFormat`]）だけで、閲覧だけできる
    /// `.rar` / `.iso` / `.lzh` / `.cab` / 単体圧縮はここへ落ちる。汎用の
    /// [`AppError::ArchiveError`] と分けるのは、これが**破損ではなく未対応**であり
    /// 「`archive://` として開けば中身は取り出せる」と案内すべき唯一のケースだから。
    ///
    /// [`ArchiveFormat`]: crate::domain::archive_format::ArchiveFormat
    #[error("Unsupported archive format for extraction: {0}")]
    UnsupportedArchiveFormat(String),

    /// 暗号化された書庫を鍵なしで開こうとした（#1397）。`0` は書庫のファイル名。
    ///
    /// 「鍵が要る」ことを型で伝えるためだけの区別で、汎用の [`AppError::ArchiveError`] とは
    /// 分ける。**呼び出し側がプロンプトを出して再試行できる唯一の合図**だからで、破損
    /// （`ArchiveError`）に混ぜると再試行の可否を判断できない。利用者がプロンプトを
    /// キャンセルした場合もここへ落ちる（何も書かずに終わった、という結果は同じ）。
    #[error("Archive requires a password: {0}")]
    ArchivePasswordRequired(String),

    /// 渡した鍵では書庫を復号できなかった（#1397）。`0` は書庫のファイル名。
    ///
    /// [`AppError::ArchivePasswordRequired`] と分けるのは文言のためだけではない——
    /// 「まだ尋ねていない」と「尋ねた答えが違った」では、次に出すプロンプトの文言も、
    /// 預かっている鍵を捨てるべきかどうかも変わる。
    #[error("Incorrect password for archive: {0}")]
    ArchivePasswordIncorrect(String),

    /// 復号はできたのに、中身が整合性検査を通らなかった（#1397）。`0` は書庫のファイル名。
    ///
    /// [`AppError::ArchivePasswordIncorrect`] と**分けるのが要点**。鍵が既に認証されている
    /// （ZIP のパスワード検証値、7z のヘッダー暗号化）状態で内容の照合に失敗するのは、
    /// 正しい鍵で書庫が壊れているか、実 I/O エラーのどちらか。これを「パスワードが違います」に
    /// 倒すと、**同じ正しい鍵を入れ続ける限り再入力を促され続ける**。
    #[error("Archive contents failed the integrity check: {0}")]
    ArchiveIntegrityFailed(String),

    /// パスワードを掛けられない形式で書庫を作ろうとした（#1650）。`0` は形式の表示ラベル。
    ///
    /// tar 系には形式そのものに暗号化が無い。UI は
    /// [`ArchiveFormat::supports_password`](crate::domain::archive_format::ArchiveFormat::supports_password)
    /// を見てパスワード欄を無効化するが、**名前欄へ直接打った拡張子は形式の選択より優先される**
    /// （`ArchiveFormat::resolve_for_name`）ため、鍵を入れたまま `backup.tar` と打つ経路が残る。
    /// そこで黙って平文の書庫を書くのは、利用者が暗号化したつもりでいる以上、実害のある失敗。
    #[error("Archive format does not support passwords: {0}")]
    ArchivePasswordUnsupportedFormat(String),

    /// 指定した分割サイズでは 1 回の分割で作るパートが多すぎる（#868）。
    /// `0` は指定されたサイズの表示（`10` / `10 MB` など、ユーザーが打った綴りそのもの）。
    ///
    /// 上限（[`MAX_PARTS`]）そのものが目的ではなく、**単位の打ち間違いを事故にしない**ため
    /// のもの。「10 MB」のつもりで `10` と打つと 10 バイト刻みになり、桁違いの数のファイルが
    /// 生まれる。サイズを打ち直せば進めるためトースト（Recoverable）。
    ///
    /// [`MAX_PARTS`]: crate::domain::split_size::MAX_PARTS
    #[error("Too many parts for the given split size: {0}")]
    SplitTooManyParts(String),

    /// 結合しようとした連番の途中が欠けている（#868）。`0` は**最初に見つからなかった**
    /// パート名（`report.pdf.003` 等）。
    ///
    /// 欠けたところで打ち切って結合すると、**エラーも出さずに中身が途中までのファイル**が
    /// できる。それが起きないよう、先頭から最大番号までが揃っていなければ 1 バイトも書かない。
    /// 足りないパートを揃えれば進めるためトースト（Recoverable）。
    #[error("Missing part in the sequence: {0}")]
    SplitPartsMissing(String),

    /// 結合しようとした連番に**同じ名前のパートが複数ある**（#868）。`0` は重複しているパート名。
    ///
    /// Google Drive は同じフォルダーに完全に同じ名前の項目を複数置ける（#466 / #774）。列挙順で
    /// 片方を選ぶと、別々の分割のパートが混ざった「成功したように見える壊れた出力」ができる。
    /// どちらを読むべきか決められない以上、書き始めない。重複を解消すれば進めるためトースト
    /// （Recoverable）。
    #[error("Ambiguous duplicate part in the sequence: {0}")]
    SplitPartsAmbiguous(String),

    #[error("Configuration error: {0}")]
    ConfigError(String),

    #[error("Unknown error: {0}")]
    Unknown(ErrorDetail),

    #[error("Internal error: {0}")]
    InternalError(ErrorDetail),

    #[error("SharePoint error: {0}")]
    SharePointError(String),
    #[error("OneDrive error: {0}")]
    OneDriveError(String),
    #[error("Google Drive error: {0}")]
    GoogleDriveError(String),
    /// Google Drive の項目にダウンロードできる本体データが無い（#1868）。
    ///
    /// Google ドキュメント / スプレッドシート / スライド等（`application/vnd.google-apps.*`）は
    /// Drive 上でのみ編集でき、バイト列としては存在しない。それでも一覧では通常のファイルと
    /// 同じように並ぶ（`to_file_item` は folder 以外を一律 `FileType::File` にする）ため、
    /// クロス FS コピー・外部への D&D／貼り付け・ハッシュ検証・ファイル分割・重複走査が
    /// そのまま `open_read` を通る。
    ///
    /// **止まるのは「Drive の外へ持ち出す」操作だけ。** 同じアカウント内のコピー・移動・改名は
    /// サーバーサイドの API（`files.copy` / `addParents` の PATCH）で成立し、本体バイトを
    /// 読まないのでここへ来ない。文言もそう書くこと——「コピーできません」と言い切ると、
    /// Drive 内のフォルダー間で動かせないという**事実と違うこと**を伝える。
    ///
    /// **[`AppError::GoogleDriveError`] と分けるのは、利用者の次の一手が違うから。** Drive は
    /// この拒否を 403 で返す（実測 2026-08-26: `reason: fileNotDownloadable`）が、
    /// [`AppError::AuthorizationScopeInsufficient`] も 403 で、生 JSON のまま出すと
    /// **再ログインすれば直るように読める**。何度ログインし直しても直らない。
    ///
    /// 出し方は**モーダル**（`Blocking`）。理由は
    /// [`severity`](Self::severity) の test（`google_drive_not_downloadable_is_blocking_…`）に
    /// 実測ごと書いてある。
    ///
    /// `0` は**利用者へ示す項目の名前**（PR#1876 レビュー P2）。名前が要るのは、この文言が
    /// 「その項目をブラウザーで開いて書き出せ」と指示するものだから——フォルダー配下や複数
    /// 選択でネイティブ形式に当たると、**どれを書き出せばいいのか分からない**まま止まる。
    ///
    /// **`None` は「名前を解決できなかった」。** Drive の FS 境界パスは `gdrive://{id}` の
    /// 不透明 id なので、名前は別に引くしかない（[`check_drive_response`] は id を知らない
    /// ので `None` で組み、名前を引ける `open_read` が入れ替える）。**id を埋めて代用しない**
    /// ——`1a2B3c…` を見せるのは利用者にとって雑音でしかない（#1427 と同じ理由）ので、
    /// 引けなかったときは名前に触れない文言へ倒す。
    ///
    /// [`check_drive_response`]: crate::infrastructure::google_drive_filesystem::provider::check_drive_response
    #[error("Google Drive item has no binary content to download: {0:?}")]
    GoogleDriveNotDownloadable(Option<String>),
    /// Google ネイティブ形式の書き出し（`files/{id}/export`）が上限を超えた（#1874）。
    ///
    /// Drive は `export` を 10 MB までに制限しており、超えると 403 `exportSizeLimitExceeded`
    /// を返す。**[`AppError::GoogleDriveNotDownloadable`] と同じ 403 だが、利用者の次の一手が
    /// 違う**——あちらは「Drive の外へは持ち出せない種別」で何度試しても変わらないが、こちらは
    /// 「大きすぎて変換できない」であって、その項目自体はブラウザーからダウンロードできる。
    /// 分けずに生 JSON へ落とすと、#1868 が閉じた「403 を再ログインで直ると読ませる」穴を
    /// もう一度開けることになる。
    ///
    /// `0` は利用者へ示す項目の名前。`None` は解決できなかった場合で、規約は
    /// [`AppError::GoogleDriveNotDownloadable`] と同じ（**id では代用しない**）。
    #[error("Google Drive export exceeds the size limit: {0:?}")]
    GoogleDriveExportTooLarge(Option<String>),
    #[error("Dropbox error: {0}")]
    DropboxError(String),
    #[error("Box error: {0}")]
    BoxError(String),
    /// pCloud API のエラー（#2534）。pCloud は失敗でも HTTP 200 を返し、本文の `result` で
    /// 成否を伝える。ここに載せるのは認証切れ（→ `Unauthorized`）・不在（→ `PathNotFound`）に
    /// 写像できなかった残りの失敗。
    #[error("pCloud error: {0}")]
    PCloudError(String),
    /// MEGA API のエラー（#2536）。MEGA の API は失敗でも HTTP 200 を返し、本文の負数コードで
    /// 成否を伝える。ここに載せるのは不在（→ `PathNotFound`）・権限（→ `PermissionDenied`）・
    /// 既存（→ `AlreadyExists`）・セッション切れ（→ `Unauthorized`）に写像できなかった残りの失敗
    /// （容量・転送クォータ、整合性、アカウント凍結など）。
    #[error("MEGA error: {0}")]
    MegaError(String),
    #[error("Unsupported operation")]
    Unsupported,

    /// `search://` の検索を、その基底と条件の組では実行できない（#652 / #1301）。
    /// `0` は**表示用にローカライズ済みの理由文**（「クラウドでは内容検索を使えません」等）。
    /// 他の多くのバリアントが英語の内部メッセージを差し込むのと違い、これはそのままユーザーへ
    /// 見せる文になる。
    ///
    /// 生成元は 2 つあり、区別は「何が使えないか」に対応する:
    ///
    /// - **場所**: 検索スキームの解決（`SearchSchemeProvider`）。どのバックエンドも基底を
    ///   引き受けなかったときの出口。
    /// - **条件**: 検索バックエンドの `create`（`CloudSearchBackend`）。条件の可否は基底 FS の
    ///   能力宣言に尋ねないと分からず、その解決には認証が要るため、レジストリの段階では
    ///   決められない（#1301）。
    ///
    /// 検索語や条件を変えれば進めるため、操作をブロックしないトースト（`Recoverable`）にする。
    #[error("Search is not supported here: {0}")]
    SearchUnsupported(ErrorDetail),

    /// 宛先に同名項目があり上書きを選んだが、その保存先が上書きに対応していない
    /// （コピー #1102 / 移動 #1124）。`0` は対象の項目名。
    ///
    /// Microsoft Graph の `@microsoft.graph.conflictBehavior=replace` は
    /// **ファイルにしか効かず**（フォルダーの衝突は `fail` 扱い）、**OneDrive Consumer
    /// では パラメーター自体が非対応**。どちらも「上書きを頼んだのに Graph 側で必ず失敗する」
    /// 組み合わせなので、無駄な往復と生の API エラーを見せる代わりに、投げる前にこの
    /// エラーで止める。スキップ・別名へ切り替えれば進めるためトースト（Recoverable）。
    #[error("Overwrite is not supported for: {0}")]
    OverwriteUnsupported(String),

    /// シェル名前空間の項目が**列挙に対応していない**（#1572）。`0` は表示名（取れなければ解析名）。
    ///
    /// シェルには「解析名としては解決できるのに、列挙ハンドラーへバインドできない」項目がある。
    /// 実測（開発機・2026-08-12）:
    ///
    /// - `::{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}`（スタートメニュー用の「コントロール パネル」）
    ///   と一部のコントロールパネルアプレット（「インターネット オプション」等） → `0x80070490`
    /// - `.lnk` / `.url` などのファイル項目 → `0x80004005`
    ///
    /// [`AppError::Io`] と分けるのは、**これが入出力の失敗ではなく非対応**だから。生の COM
    /// メッセージ（"Failed to bind to enum handler: 要素が見つかりません。 (0x80070490)"）を
    /// モーダルで見せても利用者の次の一手にはつながらない。戻れば済むのでトースト
    /// （`Recoverable`）にし、HRESULT は診断用にログへ残す。
    ///
    /// なお `BHID_SFObject` → `IShellFolder::EnumObjects` の別経路でも結果は変わらない
    /// （実測でデスクトップ配下 120 件超の可否・件数が両経路で完全一致）。
    #[error("Shell location cannot be listed: {0}")]
    ShellEnumUnsupported(String),

    /// ごみ箱の項目を開こうとした（#1672）。ごみ箱の項目は**開く対象ではない**——Explorer も
    /// 中へ降りず、削除済みファイルを実行もしない。
    ///
    /// 引数を持たないのは、**利用者に見せられる名前がこの経路には無い**ため。遷移先として
    /// 渡ってくるのは `C:\$Recycle.Bin\{SID}\$R02NTE6` の内部表現で、`file_name()` を取っても
    /// `$R02NTE6` という難読名にしかならない（元の名前はシェルの `SIGDN_PARENTRELATIVEFORUI`
    /// にしか無い, #1564）。内部表現を文言に出さないこと自体が本 Issue の主旨なので、
    /// 名前は載せずに次の一手（元に戻す）だけを伝える。
    ///
    /// 止めるだけで復帰は不要なのでトースト（`Recoverable`）。
    #[error("Recycle Bin items cannot be opened")]
    RecycleBinItemNotOpenable,

    /// ごみ箱からの復元で、対象の一部（または全部）を戻せなかった（#563 / #1326）。
    /// `0` は戻せなかった件数。
    ///
    /// 元の場所が失われている項目は Explorer でも復元できず、複数選択のうち一部だけが
    /// この状態になりうる。件数を型で運ぶのは、**メッセージを組む側を i18n の内側に置く**
    /// ため——以前は日本語の文を [`AppError::PathNotFound`] へ入れており、英語ロケールでは
    /// 「Path not found: ごみ箱内に復元対象が…」と混ざったうえ、パスでないものをパスとして
    /// 提示していた。
    #[error("Failed to restore {0} item(s) from the Recycle Bin")]
    RestoreFailed(usize),

    /// ごみ箱の項目の恒久削除で、対象の一部（または全部）が**ごみ箱に見つからなかった**
    /// （#1600）。`0` は見つからなかった件数。
    ///
    /// 一覧を開いてから実行するまでの間に、Explorer 等が先に消していると起きる。
    /// **シェルの確認ダイアログで「いいえ」を選んだ場合はここに来ない**——その選択でも
    /// `IContextMenu::InvokeCommand` は成功を返し、消えたかどうかは戻り値に出ない（実測）。
    /// キャンセルは失敗ではないので、区別できない以上「見つからなかった」だけを数える。
    #[error("Failed to permanently delete {0} item(s) from the Recycle Bin")]
    RecycleBinDeleteFailed(usize),

    /// 外部アプリ（デスクトップ Office / 既定ブラウザー）の起動に失敗した（#857）。
    /// 文字列は起動しようとした URI スキーム（`ms-excel` 等）。スキーム未登録＝
    /// 対象アプリ未インストールが主因のため、操作はブロックせずトーストで知らせる。
    #[error("Failed to open externally: {0}")]
    ExternalOpenFailed(String),

    /// 管理者として起動しようとして、UAC の同意以外の理由で失敗した（#1360）。
    /// 文字列は Win32 の失敗理由（表示用）。
    ///
    /// [`AppError::ExternalOpenFailed`] と分けるのは、あちらの文言が
    /// 「対応するアプリがインストールされているか確認してください」だから——**未インストール
    /// ではない**（グループポリシーで昇格が禁止されている等）失敗にこれを出すと、
    /// 利用者を存在しない原因の調査へ送ってしまう。未インストールで全候補が尽きたときは
    /// あちらのまま。
    ///
    /// UAC で「いいえ」を選んだ場合はここに来ない——利用者の意思であって失敗ではないので、
    /// 起動側が `TerminalLaunch::Cancelled` として通知せずに終える。
    #[error("Failed to launch elevated: {0}")]
    ElevationFailed(String),

    /// 管理者として起動できる**信頼できる実体**が無かった（#1360 / PR #1629）。
    ///
    /// 候補は見つかったが、実体を非管理者が差し替えられる場所にあったため昇格に使わなかった、
    /// という状態。[`AppError::ExternalOpenFailed`] の「インストールされているか確認して
    /// ください」では**実体は在ったのに使わなかった**ことが伝わらず、利用者を存在しない
    /// 原因の調査へ送ってしまう。
    #[error("No trustworthy program to launch elevated")]
    ElevationUntrusted,

    /// 外部アプリ／ブラウザーで開くための URL をそもそも用意できない（#858）。
    /// アーカイブ内など Web URL を持たない場所の項目や、URL を解決できなかった項目。
    /// 「起動を試みて失敗した」[`AppError::ExternalOpenFailed`] とは区別する。
    /// 実行が無反応に見えるのを防ぐための通知専用で、操作自体はブロックしない。
    #[error("No external open target available")]
    ExternalOpenUnavailable,

    /// `edit` 動詞（`E`）に応えるアプリが拡張子へ関連付けられていない（#1886）。
    ///
    /// [`AppError::Io`] と**分けるのは、これが入出力の失敗ではなく関連付けの不在**だから。
    /// `ShellExecuteW` は `edit` を持たない拡張子に対して 31（`SE_ERR_NOASSOC`）を返す
    /// （同一環境の実測。関連付けの無い拡張子でモーダルは出ない）。畳んだままにすると
    /// トーストが「入出力エラーが発生しました: ShellExecuteW failed with error code: 31」に
    /// なり、利用者が次に取れる行動（関連付けを設定する）へ結び付かない。
    ///
    /// 引数を持たない。**拡張子を載せても次の一手は変わらない**うえ、対象は常にカーソル行の
    /// 1 件で、利用者はどのファイルに対して押したかを見ている。
    ///
    /// 開かなかっただけで操作はブロックしないのでトースト（`Recoverable`）。
    #[error("No application is associated with the edit action")]
    EditActionUnavailable,

    /// ショートカット（`.lnk`）の参照先に到達できない（リンク切れ、#1054）。
    /// `0` は表示用の参照先パス。シェルへ委ねると修復ダイアログが出てしまうため、
    /// 自前で通知する。開けなかっただけで操作はブロックしないのでトースト。
    #[error("Shortcut target not found: {0}")]
    ShortcutTargetNotFound(String),

    /// シンボリックリンクの作成に必要な特権が無い（#1342。os error 1314 = ERROR_PRIVILEGE_NOT_HELD）。
    /// 開発者モードを有効にするか管理者で起動すれば作れる。操作をブロックしないのでトースト。
    #[error("Creating a symbolic link requires developer mode or elevation")]
    LinkPrivilegeRequired,
    /// ハードリンクの出所と宛先が別ボリューム（#1342。os error 17 = ERROR_NOT_SAME_DEVICE）。
    #[error("Hard links can only be created within the same volume")]
    HardLinkAcrossVolumes,
    /// リンクの宛先で「上書き」した既存がリンク先そのもの（#1342、PR#2095 レビュー P1）。
    /// 1 ペインの宛先初期値は出所のフォルダー自身なので、既定のまま上書きを選ぶと起きる。
    /// 置き換えると元データを失う（ハードリンクなら元を消して作成失敗、シンボリックなら
    /// 自己参照）ので断る。`0` は項目名。スキップ・別名で進めるのでトースト。
    #[error("Cannot replace the link target with a link to itself: {0}")]
    LinkReplacesSource(String),
    /// リンクの「上書き」が失敗し、退避した既存を元の名前 `name` へ戻せなかった（#2359）。
    /// 既存は `kept_as` という名前で宛先に残っている。`cause` は置き換えを止めた元の失敗。
    ///
    /// 戻せないのは、戻し先が埋まっている（ジャンクションの器を消せずに残した——実測——、
    /// 他のプロセスが同じ名前を作った）か、改名そのものが拒まれたとき。`kept_as` は退避名
    /// （`名前.replaced`）。包まずに `cause` だけを返すと、利用者は自分のファイルの名前が
    /// 変わったことを知る手段が無い（以前は戻しの失敗がログにしか出なかった）。
    ///
    /// 利用者のファイルの名前が変わっているので、読ませるためにモーダル（`Blocking`）。
    /// [`root_cause`](Self::root_cause) は剥がさない——振り分けは原因でなくこの状態で行う。
    ///
    /// `link_left` は、巻き戻しで作ったリンク自体も消せず、それが元の名前に残っている（または
    /// 残っているかもしれない）として実績に載せたとき（#2362・#2369）だけ `Some`（#2365）。
    /// 文言で「元の名前にあるのは作ったリンク」であることと消せなかった理由を知らせる。
    /// 照合できたなら `confirmed`、照会が失敗して確かめられなかったなら「残っている可能性」
    /// として知らせる。別の項目に入れ替わっていた・確かに無いときは実績に載らないので `None`。
    #[error(
        "Could not put {name} back; it was kept as {kept_as}: {cause}{}",
        link_left_suffix(.link_left.as_ref())
    )]
    LinkReplaceKeptAside {
        name: String,
        kept_as: String,
        cause: std::sync::Arc<AppError>,
        link_left: Option<LeftLink>,
    },

    /// リンク作成の「元に戻す」で、消さずに残したリンクがある（#2369）。
    ///
    /// Undo は作成直後の控え（`LinkIdentity`）と今の項目を照合し、**同じ項目だと確かめられた
    /// ものだけ**をごみ箱へ送る。残すのは 2 種類:
    ///
    /// - `replaced` … 別の項目に入れ替わっていた。消すと利用者の（他のプロセスが作った）項目を
    ///   消してしまう。Undo としては片付いた扱い（再実行しても同じ結果）。
    /// - `held` … 照会が失敗して同一性を確かめられなかった。消さずに Undo 側へ残すので、接続が
    ///   戻ってから再度「元に戻す」で消せる。
    ///
    /// どちらも空文字列なら無い（両方空では作らない）。値は名前を [`summarize_names`] で
    /// 畳んだ文字列。
    ///
    /// 操作は続行できるが**モーダル**（`Blocking`）。どのリンクを残したかと、`held` の次の一手
    /// （接続が戻ってから再度「元に戻す」）を読ませる通知で、トーストには入りきらない——実機で
    /// 測ると（2026-10-03）「元に戻すで、次のリンクは別の項目に置き換わっていたた…」で切れ、
    /// 名前が読めなかった（#1706 / #1868 と同じ理由）。
    #[error("Some links were not removed by undo{}{}", link_undo_part("replaced by another item", .replaced), link_undo_part("could not be checked", .held))]
    LinkUndoIncomplete { replaced: String, held: String },

    #[error("SMB connection error: {message}")]
    SmbConnectionError {
        message: ErrorDetail,
        win32_code: Option<u32>,
    },

    #[error("SMB authentication error: {server}")]
    SmbAuthError { server: String },

    #[error("SMB timeout: {server}")]
    SmbTimeout { server: String },

    /// 列挙の前の到達性プローブで、サーバーから応答が無いと分かった（#1376）。
    /// OS の長いタイムアウトを待たずに失敗させるためのもので、再試行で直りうる。
    #[error("Network unreachable: {server}")]
    NetworkUnreachable { server: String },
}

/// エラーの深刻度（回復可能性）。UI 側の通知経路（トースト vs モーダルダイアログ）を
/// 決定する単一の基準として使う。`ErrorPresenter::notify_parts` が本値で分岐する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSeverity {
    /// ユーザー起因のキャンセル等、失敗ではない情報的通知。→ 情報トースト（非ブロッキング）。
    Notice,
    /// 別名での再試行・非対応の通知など、操作をブロックしない回復可能なエラー。→ エラートースト。
    Recoverable,
    /// 操作が続行不能で、ユーザーの確認/対応を要するエラー。→ モーダルダイアログ。
    Blocking,
}

/// エラーメッセージに載せる名前の並びを組む（#1706）。
///
/// **上限を持たせるのはメッセージの器に上限があるから。** 選択は何百件にもなりうるので、
/// そのまま `join` するとモーダルが画面外まで伸びる。先頭 [`NAME_LIST_LIMIT`] 件までを挙げ、
/// 残りは `…` で示す（`…` は訳が要らないので、件数を訳文へ差し込む形にしない）。
///
/// 作る側が複数あると片方だけ上限を持つことになるので、ここを唯一の作り方にする。
pub fn summarize_names<I, S>(names: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::new();
    let mut extra = false;
    for name in names {
        if out.len() == NAME_LIST_LIMIT {
            extra = true;
            break;
        }
        out.push(name.as_ref().to_string());
    }
    let joined = out.join(", ");
    if extra {
        format!("{joined}, …")
    } else {
        joined
    }
}

/// [`summarize_names`] が挙げる名前の上限。
const NAME_LIST_LIMIT: usize = 5;

/// リンクの置き換えの巻き戻しで消せずに元の名前に残ったリンク（#2365。
/// [`AppError::LinkReplaceKeptAside`] の `link_left`）。
#[derive(Debug)]
pub struct LeftLink {
    /// リンクを消せなかった理由。
    pub cause: std::sync::Arc<AppError>,
    /// 「元に戻す」でこのリンクを消せるか。実績には載っていても、失敗した Redo はそもそも
    /// Undo 履歴に載らない（`split_history_outcome`）ので、Redo の失敗だけが `false` にする
    /// （同じジョブで先に置き換えが成功していても、残ったリンクは置き換えたリンクとは別に
    /// 履歴へ載る。#2380）。
    /// 載っただけで「元に戻すで消せる」と書くと、利用者は効かない Undo を探すことになる。
    pub undoable: bool,
    /// 元の名前にあるのが作ったリンクだと照合できたか。`false` は照会が失敗して確かめられ
    /// なかった——残っていない可能性もある（#2369）。
    pub confirmed: bool,
}

/// [`AppError::LinkUndoIncomplete`] の `Display` の 1 区画。空なら空文字列。
fn link_undo_part(reason: &str, names: &str) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!("; {reason}: {names}")
    }
}

/// [`AppError::LinkReplaceKeptAside`] の `Display`（ログ・完了通知の生文言）で、巻き戻しで
/// 消せずに残ったリンクを添える接尾辞（#2365）。残っていなければ空。
fn link_left_suffix(link_left: Option<&LeftLink>) -> String {
    match link_left {
        Some(left) if left.confirmed => format!(
            "; the created link is left under the original name{}: {}",
            if left.undoable {
                " (undo removes it)"
            } else {
                ""
            },
            left.cause
        ),
        Some(left) => format!(
            "; the created link may be left under the original name (could not be checked){}: {}",
            if left.undoable {
                " (undo removes it if it is still there)"
            } else {
                ""
            },
            left.cause
        ),
        None => String::new(),
    }
}

impl AppError {
    /// `io::Error` を `AppError` へ戻す。**書き込み手段（`Write`）越しに運ばれた `AppError` は
    /// 包みを外して元へ戻す**（#1477）。
    ///
    /// `Write::flush` は `io::Error` しか返せないので、flush で確定する書き込み手段（書庫の
    /// `StagedWriter`）は `io::Error::other(AppError)` に包んで返す。flush を受ける側が
    /// `AppError::Io` で包み直すと、文言は `Display`（ログ用、i18n キーがそのまま出る）を通って
    /// 利用者へ届く。**flush の失敗はここを通すこと**。
    pub fn from_io(e: io::Error) -> Self {
        if !e.get_ref().is_some_and(|inner| inner.is::<AppError>()) {
            return AppError::Io(e);
        }
        match e.into_inner().map(|inner| inner.downcast::<AppError>()) {
            Some(Ok(app)) => *app,
            // 直前に型を確かめているので来ない。来ても失敗を捨てない。
            Some(Err(other)) => AppError::Io(io::Error::other(other)),
            None => AppError::Io(io::Error::other("I/O error")),
        }
    }

    /// 包みを剥がした**本当の失敗理由**を返す（#1802）。包んでいなければ自分自身。
    ///
    /// [`AppError::Unresolved`] は「解決を経ずに掴んでいた」という素性を運ぶだけの包みなので、
    /// **バリアントで振り分ける判定はすべてここを通す**。素通しにすると、同じ理由でも
    /// タブ経由かアドレス欄経由かで分岐が変わる——`presence_from_app_error` がその実例で、
    /// 包んだままだと「確かに無い」が「判定不能」に化ける。
    ///
    /// 例外は「照会した結果」を畳む `exists_from_lookup`（#2163）。包みを作る埋め草は照会を
    /// していないので、そこでは素性そのものが「分からない」の根拠になる。
    pub fn root_cause(&self) -> &AppError {
        match self {
            AppError::Unresolved(inner) => inner.root_cause(),
            other => other,
        }
    }

    /// このエラーの文言を、**別のエラーの文言へ差し込む詳細文**として返す（#2359）。
    ///
    /// 解決は表示時に行う（[`ErrorDetail`] の規約）。引数に訳す文言（`AuthenticationError` の
    /// 詳細文、包まれた部分失敗の `cause` など）が入れ子になっていても、キーのまま運ぶ——
    /// 以前（#2359）は引数が解決済みの文字列しか持てず、その場合はログ用の `Display` へ落として
    /// 生のキーが画面に出ていた（#2363）。
    pub fn as_detail(&self) -> ErrorDetail {
        ErrorDetail::Localized {
            key: self.message_key(),
            args: self.message_args(),
        }
    }

    /// i18n メッセージキーを返します。バリアント→キーの写像はここを唯一の源とし、
    /// 通知側（`ErrorPresenter`）で再列挙しないこと。
    pub fn message_key(&self) -> &'static str {
        match self {
            // 包みは利用者に見せない。同じ場所をアドレス欄へ直接打ったときと同じ文言にする。
            AppError::Unresolved(inner) => inner.message_key(),
            AppError::Io(_) => "error-io",
            AppError::PermissionDenied(_) => "error-permission-denied",
            AppError::PathNotFound(_) => "error-path-not-found",
            AppError::AlreadyExists(_) => "error-already-exists",
            AppError::AuthenticationError(_) => "error-authentication",
            AppError::AuthenticationCancelled => "error-authentication-cancelled",
            // Dropbox は secret を持たず（PKCE）、登録先も設定一覧の `dropbox.client_id` なので、
            // 「client_id / client_secret を設定ダイアログの「{service}」で」という共通の文言が当たらない（#2821）。
            AppError::CredentialsNotConfigured(service)
                if service == crate::domain::auth::ServiceType::Dropbox.brand_name() =>
            {
                "error-credentials-not-configured-dropbox"
            }
            AppError::CredentialsNotConfigured(_) => "error-credentials-not-configured",
            AppError::ConnectionNotRegistered(_) => "error-connection-not-registered",
            AppError::ConnectionAmbiguous { .. } => "error-connection-ambiguous",
            AppError::DeviceNotConnected(_) => "error-device-not-connected",
            AppError::DeviceUnresponsive(_) => "error-device-unresponsive",
            AppError::DeviceBusy(_) => "error-device-busy",
            AppError::Unauthorized => "error-unauthorized",
            AppError::FileSystemRetired(_) => "error-filesystem-retired",
            AppError::AuthorizationScopeInsufficient(_) => "error-scope-insufficient",
            AppError::InvalidPath(_) => "error-invalid-path",
            AppError::UnsupportedScheme(_) => "error-unsupported-scheme",
            AppError::UnsupportedUrl(_) => "error-unsupported-url",
            AppError::SharingLinkHasNoChildren(_) => "error-sharing-link-no-children",
            AppError::VolumeLabelNotFound(_) => "error-volume-label-not-found",
            AppError::VolumeLabelAmbiguous { .. } => "error-volume-label-ambiguous",
            AppError::AliasSubpathUnsupported(_) => "error-alias-subpath-unsupported",
            // `~` に「`\` で始めて」は当てはまらない（`\~` にしても意味が無い）。比較を文字で
            // 書くのは、この関数の文字列リテラルがすべてカタログのキーとして検査されるため。
            AppError::LocationAliasNotFound(alias) if alias.starts_with('~') => {
                "error-location-alias-not-found"
            }
            AppError::LocationAliasNotFound(_) => "error-location-alias-not-found-root-hint",
            AppError::SharingLinkNotInAccount(_) => "error-sharing-link-not-in-account",
            AppError::InvalidFileName(_) => "error-invalid-file-name",
            AppError::UntrashableName(_) => "error-untrashable-name",
            AppError::VirtualTrashTooLarge { .. } => "error-virtual-trash-too-large",
            AppError::ItemsNotDeleted(_) => "error-items-not-deleted",
            AppError::ItemsNotDeletedAccessDenied(_) => "error-items-not-deleted-access-denied",
            AppError::WriteAccessDenied(_) => "error-write-access-denied",
            AppError::ItemsNotDeletedInUse { .. } => "error-items-not-deleted-in-use",
            AppError::FileInUse { .. } => "error-file-in-use",
            AppError::ItemsNotTransferred(_) => "error-items-not-transferred",
            AppError::AttributesNotChanged { mixed: false, .. } => "error-attributes-not-changed",
            AppError::AttributesNotChanged { mixed: true, .. } => {
                "error-attributes-not-changed-mixed"
            }
            AppError::TimestampsNotChanged { mixed: false, .. } => "error-timestamps-not-changed",
            AppError::TimestampsNotChanged { mixed: true, .. } => {
                "error-timestamps-not-changed-mixed"
            }
            AppError::TextUndecodable { .. } => "error-text-undecodable",
            AppError::TextUnmappable { .. } => "error-text-unmappable",
            AppError::TextFileTooLarge { .. } => "error-text-file-too-large",
            AppError::TextNotConverted { mixed: false, .. } => "error-text-not-converted",
            AppError::TextNotConverted { mixed: true, .. } => "error-text-not-converted-mixed",
            AppError::ImageNotRotated { mixed: false, .. } => "error-image-not-rotated",
            AppError::ImageNotRotated { mixed: true, .. } => "error-image-not-rotated-mixed",
            AppError::ImageRotateFailed(_) => "error-image-rotate-failed",
            AppError::ImageRotateLink(_) => "error-image-rotate-link",
            AppError::DecryptKeyUnavailable => "error-decrypt-key-unavailable",
            AppError::AclNotAdjusted(_) => "error-acl-not-adjusted",
            AppError::UnaddressableDestination(_) => "error-unaddressable-destination",
            AppError::OperationCancelled => "error-operation-cancelled",
            AppError::ArchiveError(_) => "error-archive",
            AppError::ArchiveEntryTooLarge(_) => "error-archive-entry-too-large",
            AppError::UnsupportedArchiveFormat(_) => "error-archive-format-unsupported",
            AppError::ArchivePasswordRequired(_) => "error-archive-password-required",
            AppError::ArchivePasswordIncorrect(_) => "error-archive-password-incorrect",
            AppError::ArchiveIntegrityFailed(_) => "error-archive-integrity-failed",
            AppError::ArchivePasswordUnsupportedFormat(_) => {
                "error-archive-password-unsupported-format"
            }
            AppError::SplitTooManyParts(_) => "error-split-too-many-parts",
            AppError::SplitPartsMissing(_) => "error-split-parts-missing",
            AppError::SplitPartsAmbiguous(_) => "error-split-parts-ambiguous",
            AppError::ConfigError(_) => "error-config",
            AppError::Unknown(_) => "error-unknown",
            AppError::InternalError(_) => "error-internal",
            AppError::SharePointError(_) => "error-sharepoint",
            AppError::OneDriveError(_) => "error-onedrive",
            AppError::GoogleDriveError(_) => "error-google-drive",
            AppError::GoogleDriveNotDownloadable(name) => match name {
                Some(_) => "error-google-drive-not-downloadable-named",
                None => "error-google-drive-not-downloadable",
            },
            AppError::GoogleDriveExportTooLarge(name) => match name {
                Some(_) => "error-google-drive-export-too-large-named",
                None => "error-google-drive-export-too-large",
            },
            AppError::DropboxError(_) => "error-dropbox",
            AppError::BoxError(_) => "error-box",
            AppError::PCloudError(_) => "error-pcloud",
            AppError::MegaError(_) => "error-mega",
            AppError::Unsupported => "error-unsupported",
            AppError::SearchUnsupported(_) => "error-search-unsupported",
            AppError::OverwriteUnsupported(_) => "error-overwrite-unsupported",
            AppError::ShellEnumUnsupported(_) => "error-shell-enum-unsupported",
            AppError::RecycleBinItemNotOpenable => "error-recycle-bin-item-not-openable",
            AppError::RestoreFailed(_) => "error-restore-failed",
            AppError::RecycleBinDeleteFailed(_) => "error-recycle-bin-delete-failed",
            AppError::ExternalOpenFailed(_) => "error-external-open",
            AppError::ElevationFailed(_) => "error-elevation-failed",
            AppError::ElevationUntrusted => "error-elevation-untrusted",
            AppError::ExternalOpenUnavailable => "error-external-open-unavailable",
            AppError::EditActionUnavailable => "error-edit-action-unavailable",
            AppError::ShortcutTargetNotFound(_) => "error-shortcut-target-not-found",
            AppError::LinkPrivilegeRequired => "error-link-privilege-required",
            AppError::HardLinkAcrossVolumes => "error-hardlink-across-volumes",
            AppError::LinkReplacesSource(_) => "error-link-replaces-source",
            AppError::LinkReplaceKeptAside {
                link_left: None, ..
            } => "error-link-replace-kept-aside",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: true,
                        confirmed: true,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-left",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: false,
                        confirmed: true,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-left-no-undo",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: true,
                        confirmed: false,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-maybe-left",
            AppError::LinkReplaceKeptAside {
                link_left:
                    Some(LeftLink {
                        undoable: false,
                        confirmed: false,
                        ..
                    }),
                ..
            } => "error-link-replace-kept-aside-link-maybe-left-no-undo",
            AppError::LinkUndoIncomplete { replaced, held } => {
                match (replaced.is_empty(), held.is_empty()) {
                    (false, true) => "error-link-undo-replaced",
                    (true, false) => "error-link-undo-held",
                    (false, false) => "error-link-undo-replaced-and-held",
                    // 作り手（`UndoLinksJob`）は両方空では作らない（作ると文言の引数が欠ける）。
                    (true, true) => {
                        debug_assert!(false, "LinkUndoIncomplete は replaced か held を持つ");
                        "error-link-undo-replaced-and-held"
                    }
                }
            }
            AppError::SmbConnectionError { .. } => "error-smb-connection",
            AppError::SmbAuthError { .. } => "error-smb-auth",
            AppError::SmbTimeout { .. } => "error-smb-timeout",
            AppError::NetworkUnreachable { .. } => "error-network-unreachable",
        }
    }

    /// i18n メッセージへ差し込む名前付き引数（`{$name}` プレースホルダ）を返します。
    /// `message_key()` と対を成し、`ErrorPresenter::localize` が現在のロケールで解決する。
    /// 引数を取らないメッセージは空スライス相当（空 `Vec`）を返す。
    ///
    /// **値は [`ErrorDetail`] であって解決済みの文字列ではない**（#1652）。開発者が書いた
    /// 文言はキーのまま運び、解決は表示時に行う——生成時に解決すると、言語切り替えを
    /// またいだときに外側だけが新しい言語になって混在する。パス・項目名のように訳す対象で
    /// ないものは [`ErrorDetail::Raw`]。
    pub fn message_args(&self) -> Vec<(&'static str, ErrorDetail)> {
        match self {
            // キーを内側から取る以上、引数も内側から取らないと差し込みが噛み合わない。
            AppError::Unresolved(inner) => inner.message_args(),
            AppError::Io(e) => vec![("message", e.to_string().into())],
            AppError::PermissionDenied(p) => vec![("message", p.clone().into())],
            AppError::PathNotFound(p) => vec![("message", p.clone().into())],
            AppError::AlreadyExists(p) => vec![("message", p.clone().into())],
            AppError::AuthenticationError(m) => vec![("message", m.clone())],
            AppError::AuthenticationCancelled => vec![],
            AppError::CredentialsNotConfigured(service) => {
                vec![("service", service.clone().into())]
            }
            AppError::ConnectionNotRegistered(endpoint) => {
                vec![("endpoint", endpoint.clone().into())]
            }
            AppError::ConnectionAmbiguous { endpoint, count } => vec![
                ("endpoint", endpoint.clone().into()),
                ("count", count.to_string().into()),
            ],
            AppError::DeviceNotConnected(name) => vec![("name", name.clone().into())],
            AppError::DeviceUnresponsive(name) => vec![("name", name.clone().into())],
            AppError::DeviceBusy(name) => vec![("name", name.clone().into())],
            // 専用キー `error-unauthorized` を持つので差し込む引数は無い（#1652）。以前は
            // `error-authentication` に固定文言 "Unauthorized" を差し込んでおり、ja でも
            // 「認証エラー: Unauthorized」と英語が漏れていた。
            AppError::Unauthorized => vec![],
            AppError::FileSystemRetired(endpoint) => vec![("endpoint", endpoint.clone().into())],
            AppError::AuthorizationScopeInsufficient(service) => {
                vec![("service", service.clone().into())]
            }
            AppError::InvalidPath(p) => vec![("message", p.clone())],
            AppError::UnsupportedScheme(scheme) => vec![("scheme", scheme.clone().into())],
            AppError::UnsupportedUrl(url) => vec![("url", url.clone().into())],
            AppError::SharingLinkHasNoChildren(name) => vec![("name", name.clone().into())],
            AppError::VolumeLabelNotFound(label) => vec![("label", label.clone().into())],
            AppError::VolumeLabelAmbiguous { label, roots } => {
                vec![
                    ("label", label.clone().into()),
                    ("roots", roots.join(", ").into()),
                ]
            }
            AppError::AliasSubpathUnsupported(alias) => vec![("alias", alias.clone().into())],
            AppError::LocationAliasNotFound(alias) => vec![("alias", alias.clone().into())],
            AppError::SharingLinkNotInAccount(url) => vec![("url", url.clone().into())],
            AppError::InvalidFileName(n) => vec![("name", n.clone().into())],
            AppError::UntrashableName(names) => vec![("names", names.clone().into())],
            AppError::VirtualTrashTooLarge { names, limit } => vec![
                ("names", names.clone().into()),
                ("limit", limit.clone().into()),
            ],
            AppError::ItemsNotDeleted(names) => vec![("names", names.clone().into())],
            AppError::ItemsNotDeletedAccessDenied(names) => vec![("names", names.clone().into())],
            AppError::WriteAccessDenied(path) => vec![("path", path.clone().into())],
            AppError::ItemsNotDeletedInUse { names, apps } => {
                vec![
                    ("names", names.clone().into()),
                    ("apps", apps.clone().into()),
                ]
            }
            AppError::FileInUse { name, apps } => {
                vec![("name", name.clone().into()), ("apps", apps.clone().into())]
            }
            AppError::ItemsNotTransferred(names) => vec![("names", names.clone().into())],
            AppError::AttributesNotChanged { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::TimestampsNotChanged { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::TextUndecodable { encoding } => vec![("encoding", encoding.clone().into())],
            AppError::TextUnmappable { ch, target } => {
                vec![("ch", ch.clone().into()), ("target", target.clone().into())]
            }
            AppError::TextFileTooLarge { limit_mib } => {
                vec![("limit_mib", limit_mib.to_string().into())]
            }
            AppError::TextNotConverted { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::ImageNotRotated { names, cause, .. } => {
                vec![
                    ("names", names.clone().into()),
                    ("cause", cause.as_detail()),
                ]
            }
            AppError::ImageRotateFailed(name) => vec![("name", name.clone().into())],
            AppError::ImageRotateLink(name) => vec![("name", name.clone().into())],
            AppError::DecryptKeyUnavailable => vec![],
            AppError::AclNotAdjusted(names) => vec![("names", names.clone().into())],
            AppError::UnaddressableDestination(name) => vec![("name", name.clone().into())],
            AppError::OperationCancelled => vec![],
            AppError::ArchiveError(m) => vec![("message", m.clone())],
            AppError::ArchiveEntryTooLarge(name) => vec![("name", name.clone().into())],
            AppError::UnsupportedArchiveFormat(name) => vec![("name", name.clone().into())],
            // #1397 の 3 バリアントは書庫のファイル名を `{$name}` へ差し込むだけなので
            // `Raw` のまま（訳す対象ではない）。
            AppError::ArchivePasswordRequired(name) => vec![("name", name.clone().into())],
            AppError::ArchivePasswordIncorrect(name) => vec![("name", name.clone().into())],
            AppError::ArchiveIntegrityFailed(name) => vec![("name", name.clone().into())],
            // 形式ラベル（"TAR (.tar)"）は固有名詞なので訳さない＝`Raw`。
            AppError::ArchivePasswordUnsupportedFormat(format) => {
                vec![("format", format.clone().into())]
            }
            AppError::SplitTooManyParts(size) => vec![("size", size.clone().into())],
            AppError::SplitPartsMissing(name) => vec![("name", name.clone().into())],
            AppError::SplitPartsAmbiguous(name) => vec![("name", name.clone().into())],
            AppError::ConfigError(m) => vec![("message", m.clone().into())],
            AppError::Unknown(m) => vec![("message", m.clone())],
            AppError::InternalError(m) => vec![("message", m.clone())],
            AppError::SharePointError(m) => vec![("message", m.clone().into())],
            AppError::OneDriveError(m) => vec![("message", m.clone().into())],
            AppError::GoogleDriveError(m) => vec![("message", m.clone().into())],
            AppError::GoogleDriveNotDownloadable(name) => match name {
                Some(n) => vec![("name", n.clone().into())],
                None => vec![],
            },
            AppError::GoogleDriveExportTooLarge(name) => match name {
                Some(n) => vec![("name", n.clone().into())],
                None => vec![],
            },
            AppError::DropboxError(m) => vec![("message", m.clone().into())],
            AppError::BoxError(m) => vec![("message", m.clone().into())],
            AppError::PCloudError(m) => vec![("message", m.clone().into())],
            AppError::MegaError(m) => vec![("message", m.clone().into())],
            AppError::Unsupported => vec![],
            AppError::SearchUnsupported(reason) => vec![("message", reason.clone())],
            AppError::OverwriteUnsupported(name) => vec![("name", name.clone().into())],
            AppError::ShellEnumUnsupported(name) => vec![("name", name.clone().into())],
            AppError::RecycleBinItemNotOpenable => vec![],
            AppError::RestoreFailed(count) => vec![("count", count.to_string().into())],
            AppError::RecycleBinDeleteFailed(count) => vec![("count", count.to_string().into())],
            AppError::ExternalOpenFailed(scheme) => vec![("scheme", scheme.clone().into())],
            AppError::ElevationFailed(message) => vec![("message", message.clone().into())],
            AppError::ElevationUntrusted => vec![],
            AppError::ExternalOpenUnavailable => vec![],
            AppError::EditActionUnavailable => vec![],
            AppError::ShortcutTargetNotFound(path) => vec![("path", path.clone().into())],
            AppError::LinkPrivilegeRequired => vec![],
            AppError::HardLinkAcrossVolumes => vec![],
            AppError::LinkReplacesSource(name) => vec![("name", name.clone().into())],
            AppError::LinkReplaceKeptAside {
                name,
                kept_as,
                cause,
                link_left,
            } => {
                let mut args = vec![
                    ("name", name.clone().into()),
                    ("kept_as", kept_as.clone().into()),
                    ("cause", cause.as_detail()),
                ];
                if let Some(left) = link_left {
                    args.push(("link_cause", left.cause.as_detail()));
                }
                args
            }
            AppError::LinkUndoIncomplete { replaced, held } => {
                let mut args = Vec::new();
                if !replaced.is_empty() {
                    args.push(("replaced", replaced.clone().into()));
                }
                if !held.is_empty() {
                    args.push(("held", held.clone().into()));
                }
                args
            }
            AppError::SmbConnectionError { message, .. } => vec![("message", message.clone())],
            AppError::SmbAuthError { server } => vec![("server", server.clone().into())],
            AppError::SmbTimeout { server } => vec![("server", server.clone().into())],
            AppError::NetworkUnreachable { server } => vec![("server", server.clone().into())],
        }
    }

    /// エラーの深刻度（回復可能性）を返します。UI の通知経路選択の単一基準。
    ///
    /// - `Notice`: ユーザー起因のキャンセル。失敗ではないため情報トースト。
    /// - `Recoverable`: 別名再試行や非対応通知など、操作をブロックしないエラー。エラートースト。
    /// - `Blocking`: それ以外の続行不能エラー。モーダルダイアログで確認を促す。
    pub fn severity(&self) -> ErrorSeverity {
        match self {
            // 出し方も内側に合わせる。包みで一律 `Blocking` にすると、キャンセル由来の理由が
            // タブ経由のときだけモーダルになる。
            AppError::Unresolved(inner) => inner.severity(),
            AppError::OperationCancelled | AppError::AuthenticationCancelled => {
                ErrorSeverity::Notice
            }
            AppError::AlreadyExists(_)
            | AppError::Unsupported
            | AppError::SearchUnsupported(_)
            | AppError::OverwriteUnsupported(_)
            | AppError::ShellEnumUnsupported(_)
            | AppError::RecycleBinItemNotOpenable
            | AppError::ExternalOpenFailed(_)
            | AppError::ElevationFailed(_)
            | AppError::ElevationUntrusted
            | AppError::ExternalOpenUnavailable
            | AppError::EditActionUnavailable
            | AppError::ShortcutTargetNotFound(_)
            | AppError::LinkPrivilegeRequired
            | AppError::HardLinkAcrossVolumes
            | AppError::LinkReplacesSource(_)
            | AppError::SplitTooManyParts(_)
            | AppError::SplitPartsMissing(_)
            // 無効化済み FS への操作は、利用者が自分で切断・削除した結果なので確認を求めない
            // （#1593）。モーダルにすると、接続を消した直後に実行中ジョブの数だけダイアログが
            // 積み上がる。
            | AppError::FileSystemRetired(_)
            // 応答の無いサーバーは利用者が電源やケーブルを直せば再試行で通る。モーダルで止めない。
            | AppError::NetworkUnreachable { .. }
            // デバイスはケーブルをつなぎ直せば再試行で通る（#1401）。
            | AppError::DeviceNotConnected(_)
            // 占有中・応答なしのデバイスも、ロック解除や他アプリを閉じれば再試行で通る（#2760）。
            | AppError::DeviceUnresponsive(_)
            // 別の転送の途中のデバイスは、転送が終われば再試行で通る（#2759）。
            | AppError::DeviceBusy(_)
            | AppError::SplitPartsAmbiguous(_) => ErrorSeverity::Recoverable,
            _ => ErrorSeverity::Blocking,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Write::flush` 越しに運ばれた `AppError` は元の形へ戻る（#1477）。`Io` に包んだままだと
    /// 書庫の書き換え失敗が i18n キーの生文字列で利用者へ出る。
    #[test]
    fn from_io_unwraps_an_app_error_carried_through_a_writer() {
        // 比べるのは「包む前と同じ詳細が戻るか」で、キーの文言そのものではない。
        let detail = ErrorDetail::key("error-detail-archive-write-replace-failed");
        let carried = io::Error::other(AppError::ArchiveError(detail.clone()));
        match AppError::from_io(carried) {
            AppError::ArchiveError(back) => assert_eq!(back, detail),
            other => panic!("ArchiveError のキーが戻るべき: {other:?}"),
        }
        // ふつうの I/O 失敗は従来どおり `Io`。
        let plain = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(
            matches!(AppError::from_io(plain), AppError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
    }

    /// ログ用の `Display` が**引数まで**出すこと（#1652 / PR #1655 のレビュー指摘）。
    ///
    /// 失敗をログにしか出さない経路がある——`jump_list` の更新失敗は
    /// `log::debug!("… {error}")` の 1 行だけで、`("message", <Win32 のエラー>)` を落とすと
    /// 何が起きたのか追えなくなる。ロケールに依存しない形（キー + `name=value`）で残す。
    #[test]
    fn display_keeps_the_detail_arguments_for_logs() {
        let err = AppError::InternalError(ErrorDetail::key_with(
            "error-detail-jump-list-update-failed",
            vec![(
                "message",
                "The system cannot find the file (0x2)".to_string(),
            )],
        ));
        assert_eq!(
            err.to_string(),
            "Internal error: error-detail-jump-list-update-failed \
             [message=The system cannot find the file (0x2)]"
        );

        // 引数が複数あるときは `, ` 区切り。順序は `message_args()` の並びのまま。
        let smb = ErrorDetail::key_with(
            "error-detail-smb-other",
            vec![
                ("code", "53".to_string()),
                ("path", r"\\srv\share".to_string()),
            ],
        );
        assert_eq!(
            smb.to_string(),
            r"error-detail-smb-other [code=53, path=\\srv\share]"
        );

        // 引数を取らないキーは余計な括弧を付けない。
        assert_eq!(
            ErrorDetail::key("error-detail-not-signed-in").to_string(),
            "error-detail-not-signed-in"
        );
        // `Raw` はそのまま（訳す対象でない OS／外部由来の文字列）。
        assert_eq!(
            ErrorDetail::Raw("exit status 128".into()).to_string(),
            "exit status 128"
        );
    }

    #[test]
    fn severity_classifies_cancellations_as_notice() {
        assert_eq!(
            AppError::OperationCancelled.severity(),
            ErrorSeverity::Notice
        );
        assert_eq!(
            AppError::AuthenticationCancelled.severity(),
            ErrorSeverity::Notice
        );
    }

    #[test]
    fn severity_classifies_recoverable_errors() {
        assert_eq!(
            AppError::AlreadyExists("x".into()).severity(),
            ErrorSeverity::Recoverable
        );
        assert_eq!(AppError::Unsupported.severity(), ErrorSeverity::Recoverable);
        // 列挙に対応しないシェル項目（#1572）。戻れば済むのでモーダルで止めない。
        // 実測で該当したシェル項目（日本語環境の「コントロール パネル」等）は
        // `ShellEnumUnsupported` の doc コメントに挙げてある。ここは表示名の中身に依らないので
        // ASCII の値で足りる（`AppError::*` の引数に日本語リテラルを置かない、#1652）。
        assert_eq!(
            AppError::ShellEnumUnsupported("Control Panel".into()).severity(),
            ErrorSeverity::Recoverable
        );
        // ごみ箱の項目を開こうとした（#1672）。操作を止めるだけで復帰は不要なのでトースト。
        // モーダルにすると、削除済み項目が並ぶ一覧で Enter を押すたびに OK を押す羽目になる。
        assert_eq!(
            AppError::RecycleBinItemNotOpenable.severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// リンク作成の失敗は操作をブロックしないのでトースト（#1342）。
    #[test]
    fn severity_classifies_link_failures_as_recoverable() {
        assert_eq!(
            AppError::LinkPrivilegeRequired.severity(),
            ErrorSeverity::Recoverable
        );
        assert_eq!(
            AppError::HardLinkAcrossVolumes.severity(),
            ErrorSeverity::Recoverable
        );
        assert_eq!(
            AppError::LinkReplacesSource("a.txt".into()).severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// 既存を元の名前へ戻せなかった通知は**モーダル**で、原因が回復可能な種類でも変わらない
    /// （#2359）。利用者のファイルの名前が変わっているので、トーストで流すと気付けない。
    #[test]
    fn link_replace_kept_aside_is_blocking_even_for_a_recoverable_cause() {
        let err = AppError::LinkReplaceKeptAside {
            name: "j".into(),
            kept_as: "j.replaced".into(),
            cause: std::sync::Arc::new(AppError::LinkPrivilegeRequired),
            link_left: None,
        };
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        assert!(
            matches!(err.root_cause(), AppError::LinkReplaceKeptAside { .. }),
            "原因へ剥がさない"
        );
    }

    /// 原因の文言はキーのまま運ばれ、表示時に解決される（#2359。#1652 の規約）。
    /// 原因の引数（OS のメッセージ）も落とさない。
    #[test]
    fn link_replace_kept_aside_carries_the_cause_as_a_key() {
        let err = AppError::LinkReplaceKeptAside {
            name: "j".into(),
            kept_as: "j.replaced".into(),
            cause: std::sync::Arc::new(AppError::Io(std::io::Error::other("denied"))),
            link_left: None,
        };
        let args = err.message_args();
        let cause = args
            .iter()
            .find(|(name, _)| *name == "cause")
            .map(|(_, d)| d.clone())
            .expect("cause 引数があること");
        assert_eq!(
            cause,
            ErrorDetail::key_with("error-io", vec![("message", "denied".to_string())])
        );
        assert!(args.contains(&("kept_as", ErrorDetail::Raw("j.replaced".into()))));
        assert!(args.contains(&("name", ErrorDetail::Raw("j".into()))));
        // リンクが残っていないときは、リンクに触れない文言のまま（#2365）。
        assert_eq!(err.message_key(), "error-link-replace-kept-aside");
        assert!(!args.iter().any(|(name, _)| *name == "link_cause"));
        assert!(!err.to_string().contains("link is left"));
    }

    /// 巻き戻しで作ったリンクも消せずに残ったときは、それを知らせる文言へ切り替え、リンクを
    /// 消せなかった理由もキーのまま運ぶ（#2365）。元の失敗の引数は変わらない。
    /// Undo で消せないとき（`undoable == false`）は、それを約束しない文言へ分ける。
    #[test]
    fn link_replace_kept_aside_with_a_left_link_names_the_link_and_why() {
        let kept_aside = |undoable| AppError::LinkReplaceKeptAside {
            name: "j".into(),
            kept_as: "j.replaced".into(),
            cause: std::sync::Arc::new(AppError::Io(std::io::Error::other("in use"))),
            link_left: Some(LeftLink {
                cause: std::sync::Arc::new(AppError::Io(std::io::Error::other("access denied"))),
                undoable,
                confirmed: true,
            }),
        };
        let no_undo = kept_aside(false);
        assert_eq!(
            no_undo.message_key(),
            "error-link-replace-kept-aside-link-left-no-undo"
        );
        assert!(
            !no_undo.to_string().contains("undo"),
            "{}",
            no_undo.to_string()
        );
        assert_eq!(no_undo.message_args(), kept_aside(true).message_args());

        let err = kept_aside(true);
        assert_eq!(err.message_key(), "error-link-replace-kept-aside-link-left");
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        let args = err.message_args();
        let detail = |arg: &str| {
            args.iter()
                .find(|(name, _)| *name == arg)
                .map(|(_, d)| d.clone())
        };
        assert_eq!(
            detail("link_cause"),
            Some(ErrorDetail::key_with(
                "error-io",
                vec![("message", "access denied".to_string())]
            ))
        );
        assert_eq!(
            detail("cause"),
            Some(ErrorDetail::key_with(
                "error-io",
                vec![("message", "in use".to_string())]
            ))
        );
        let display = err.to_string();
        assert!(
            display.starts_with("Could not put j back; it was kept as j.replaced: ")
                && display.contains("in use")
                && display.contains("the created link is left under the original name")
                && display.ends_with("access denied"),
            "ログ用の文言にもリンクの残存と理由を添えること: {display}"
        );
    }

    /// 両言語の文言が、`LinkReplaceKeptAside` の渡す引数をすべて参照していること（#2365）。
    /// キーの書き漏れや引数名の誤記（`{$link_cause}` が解決されずに出る）で落ちる。
    #[test]
    fn link_replace_kept_aside_messages_use_every_arg_in_both_locales() {
        let sources = [
            ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
            ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
        ];
        // (キー, 残ったリンクの (Undo 可否, 照合済みか)（None は残っていない）)
        let cases = [
            ("error-link-replace-kept-aside", None),
            (
                "error-link-replace-kept-aside-link-left",
                Some((true, true)),
            ),
            (
                "error-link-replace-kept-aside-link-left-no-undo",
                Some((false, true)),
            ),
            (
                "error-link-replace-kept-aside-link-maybe-left",
                Some((true, false)),
            ),
            (
                "error-link-replace-kept-aside-link-maybe-left-no-undo",
                Some((false, false)),
            ),
        ];
        for (key, undoable) in cases {
            let err = AppError::LinkReplaceKeptAside {
                name: "j".into(),
                kept_as: "j.replaced".into(),
                cause: std::sync::Arc::new(AppError::LinkPrivilegeRequired),
                link_left: undoable.map(|(undoable, confirmed)| LeftLink {
                    cause: std::sync::Arc::new(AppError::LinkPrivilegeRequired),
                    undoable,
                    confirmed,
                }),
            };
            assert_eq!(err.message_key(), key);
            for (locale, src) in sources {
                let prefix = format!("{key} = ");
                let line = src
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{locale} に {key} があること"));
                for (arg, _) in err.message_args() {
                    assert!(
                        line.contains(&format!("{{${arg}}}")),
                        "{locale} の {key} が {arg} を参照すること: {line}"
                    );
                }
                // 「元に戻す」で消せると書くのは、消せるときだけ。
                let promises_undo = line.contains("元に戻す") || line.contains("Undo");
                assert_eq!(
                    promises_undo,
                    undoable.is_some_and(|(undoable, _)| undoable),
                    "{locale} の {key}: {line}"
                );
            }
        }
    }

    /// `LinkUndoIncomplete` が残した種類で文言を選び、両言語の文言がその引数をすべて参照して
    /// いること（#2369）。キーの取り違え・引数名の誤記で落ちる。重大度は**モーダル**——残した
    /// リンクの名前と次の一手が当時のトーストでは切れて読めなかった（実機で測った。バリアントの doc。
    /// #2772 でトーストは折り返すようになったが、判断はモーダルのまま）。
    /// トーストへ戻す退行で落ちる。
    #[test]
    fn link_undo_incomplete_picks_a_key_and_both_locales_use_its_args() {
        let sources = [
            ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
            ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
        ];
        let cases = [
            ("a.txt", "", "error-link-undo-replaced"),
            ("", "b.txt", "error-link-undo-held"),
            ("a.txt", "b.txt", "error-link-undo-replaced-and-held"),
        ];
        for (replaced, held, key) in cases {
            let err = AppError::LinkUndoIncomplete {
                replaced: replaced.into(),
                held: held.into(),
            };
            assert_eq!(err.message_key(), key);
            assert_eq!(err.severity(), ErrorSeverity::Blocking);
            assert_eq!(
                err.message_args().len(),
                usize::from(!replaced.is_empty()) + usize::from(!held.is_empty())
            );
            for (locale, src) in sources {
                let prefix = format!("{key} = ");
                let line = src
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{locale} に {key} があること"));
                for (arg, _) in err.message_args() {
                    assert!(
                        line.contains(&format!("{{${arg}}}")),
                        "{locale} の {key} が {arg} を参照すること: {line}"
                    );
                }
            }
        }
    }

    /// 原因の引数に訳す文言が入れ子になっていても、`as_detail` はキーのまま運ぶ（#2363）。
    /// 以前はログ用の `Display` へ落としており、利用者には生のキーが出ていた。
    #[test]
    fn as_detail_keeps_nested_localized_args() {
        let inner = AppError::AuthenticationError(ErrorDetail::key("error-detail-not-signed-in"));
        assert_eq!(
            inner.as_detail(),
            ErrorDetail::Localized {
                key: "error-authentication",
                args: vec![("message", ErrorDetail::key("error-detail-not-signed-in"))],
            }
        );

        // 包み型の中の包み型でも、入れ子はそのまま辿れる。
        let wrapped = AppError::TextNotConverted {
            names: "a.txt".into(),
            cause: std::sync::Arc::new(inner),
            mixed: false,
        };
        let ErrorDetail::Localized { key, args } = wrapped.as_detail() else {
            panic!("包み型の文言が Raw へ潰れている");
        };
        assert_eq!(key, wrapped.message_key());
        assert!(args.contains(&(
            "cause",
            ErrorDetail::Localized {
                key: "error-authentication",
                args: vec![("message", ErrorDetail::key("error-detail-not-signed-in"))],
            }
        )));
    }

    /// ログ用の `Display` は入れ子の引数も落とさずに出す（診断情報を残す, PR #1655 と同じ理由）。
    #[test]
    fn display_renders_nested_detail_args() {
        let inner = AppError::InternalError(ErrorDetail::key_with(
            "error-detail-jump-list-update-failed",
            vec![("message", "denied".to_string())],
        ));
        assert_eq!(
            inner.as_detail().to_string(),
            "error-internal [message=error-detail-jump-list-update-failed [message=denied]]"
        );

        // 包み型の `cause` も、内側の引数まで出る。
        let wrapped = AppError::TextNotConverted {
            names: "a.txt".into(),
            cause: std::sync::Arc::new(inner),
            mixed: false,
        };
        assert_eq!(
            wrapped.as_detail().to_string(),
            "error-text-not-converted [names=a.txt, cause=error-internal \
             [message=error-detail-jump-list-update-failed [message=denied]]]"
        );
    }

    /// ごみ箱へ送れない項目の通知は**モーダル**（#1706）。
    ///
    /// 「次の一手があるからトースト」に見えるが、その次の一手（`Shift+Delete`）が本文に
    /// 入りきらなかった。当時のトーストは幅 320 論理 px の単一行・`DT_END_ELLIPSIS` で、実機では
    /// 「ごみ箱へ送れません（Shift+Delete」までで切れた（#2772 でトーストは折り返すようになった）。**器に入らない案内は案内にならない。**
    #[test]
    fn untrashable_name_is_blocking_because_the_hint_must_be_readable() {
        assert_eq!(
            AppError::UntrashableName("dot.".into()).severity(),
            ErrorSeverity::Blocking
        );
        assert_eq!(
            AppError::VirtualTrashTooLarge {
                names: "a".into(),
                limit: "1 GiB".into()
            }
            .severity(),
            ErrorSeverity::Blocking
        );
    }

    /// Drive のネイティブ形式の通知も**モーダル**（#1868）。
    ///
    /// 「ブラウザーで書き出せば持ち出せる＝次の一手があるからトースト」に見えるが、#1706 と
    /// 同じ理由で入りきらない。**実機で測った**（2026-08-26。実 Google Drive の
    /// `EU5 オスマン序盤戦略解説` をローカルへコピー）ところ、`NextFilerToast` は
    /// 「この項目はダウンロードできる本体データ」で切れ、**何のファイルの話かも次の一手も
    /// 読めなかった**。
    ///
    /// **モーダルにしても積み上がらない。** `cross_fs_copy_items` は最初のエラーで打ち切って
    /// 返すので、ネイティブ形式が何件混ざったフォルダーでもエラーは 1 回きり。「一覧に混ざる
    /// ぶんだけダイアログが出る」というのは（この test を書いた最初の版で書いた）思い込みで、
    /// コードを読むまで確かめていなかった。
    #[test]
    fn google_drive_not_downloadable_is_blocking_because_the_hint_must_be_readable() {
        assert_eq!(
            AppError::GoogleDriveNotDownloadable(Some("doc".into())).severity(),
            ErrorSeverity::Blocking
        );
        assert_eq!(
            AppError::GoogleDriveNotDownloadable(None).severity(),
            ErrorSeverity::Blocking
        );
    }

    /// 名前が在るかどうかで**文言そのものを切り替える**（PR#1876 レビュー P2）。
    ///
    /// 名前を差し込む口を 1 つ用意して空文字を流す形にはしない——「「」はダウンロード
    /// できません」という壊れた文が出る。引けなかったときは名前に触れない文言へ倒すので、
    /// キーごと分ける。
    #[test]
    fn google_drive_not_downloadable_names_the_item_when_it_is_known() {
        let named = AppError::GoogleDriveNotDownloadable(Some("EU5".into()));
        assert_eq!(
            named.message_key(),
            "error-google-drive-not-downloadable-named"
        );
        assert_eq!(named.message_args(), vec![("name", "EU5".into())]);

        let unnamed = AppError::GoogleDriveNotDownloadable(None);
        assert_eq!(unnamed.message_key(), "error-google-drive-not-downloadable");
        assert!(unnamed.message_args().is_empty());
    }

    /// 属性変更の部分失敗（#2668）。原因は内側の `as_detail()` で運び、`mixed` でキーが
    /// 切り替わる。名前一覧はトーストに入らないのでモーダル。
    #[test]
    fn attributes_not_changed_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::AttributesNotChanged {
            names: "b.txt".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-attributes-not-changed");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.txt".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(
            make(true).message_key(),
            "error-attributes-not-changed-mixed"
        );
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// タイムスタンプ変更の部分失敗（#2672）。形は `AttributesNotChanged` と同じ。
    #[test]
    fn timestamps_not_changed_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::TimestampsNotChanged {
            names: "b.txt".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-timestamps-not-changed");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.txt".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(
            make(true).message_key(),
            "error-timestamps-not-changed-mixed"
        );
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// テキスト変換の部分失敗（#1369）。形は `TimestampsNotChanged` と同じ。
    #[test]
    fn text_not_converted_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::TextNotConverted {
            names: "b.txt".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-text-not-converted");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.txt".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(make(true).message_key(), "error-text-not-converted-mixed");
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// 画像回転の部分失敗（#2016）。形は `TextNotConverted` と同じ。
    #[test]
    fn image_not_rotated_carries_cause_and_switches_key_on_mixed() {
        let make = |mixed| AppError::ImageNotRotated {
            names: "b.jpg".into(),
            cause: std::sync::Arc::new(AppError::Unsupported),
            mixed,
        };
        let plain = make(false);
        assert_eq!(plain.message_key(), "error-image-not-rotated");
        assert_eq!(
            plain.message_args(),
            vec![
                ("names", "b.jpg".into()),
                ("cause", AppError::Unsupported.as_detail()),
            ]
        );
        assert_eq!(make(true).message_key(), "error-image-not-rotated-mixed");
        assert_eq!(plain.severity(), ErrorSeverity::Blocking);
        assert_eq!(make(true).severity(), ErrorSeverity::Blocking);
    }

    /// 暗号化の解除の拒否は引数なし・モーダル（#2668）。
    #[test]
    fn decrypt_key_unavailable_has_no_args_and_is_blocking() {
        let e = AppError::DecryptKeyUnavailable;
        assert_eq!(e.message_key(), "error-decrypt-key-unavailable");
        assert!(e.message_args().is_empty());
        assert_eq!(e.severity(), ErrorSeverity::Blocking);
    }

    /// 転送できなかった項目の通知も**モーダル**（#1720）。
    ///
    /// 症状が「選んだうち何件かが宛先に無い」で、気付かれないまま同じ操作を繰り返させる。
    /// 次の一手（名前を変更する）まで含めると当時のトーストの単一行には入らなかった（#1706 の実機検証。トーストは #2772 で折り返すようになった）。
    /// 文言は ja / en の両方に要る——片方だけだと、そのロケールでキーがそのまま出る。
    #[test]
    fn items_not_transferred_is_blocking_and_localized() {
        assert_eq!(
            AppError::ItemsNotTransferred("dot.".into()).severity(),
            ErrorSeverity::Blocking
        );
        let err = AppError::ItemsNotTransferred("dot., CON".into());
        assert_eq!(err.message_key(), "error-items-not-transferred");
        assert_eq!(
            err.message_args(),
            vec![("names", ErrorDetail::Raw("dot., CON".into()))]
        );
        // 宛先が原因のときは**別の文言**（直す対象がフォルダー名なので、転送元の案内では
        // 何ともない名前へ利用者を向かわせる）。
        let dest_err = AppError::UnaddressableDestination("dotdir.".into());
        assert_eq!(dest_err.severity(), ErrorSeverity::Blocking);
        assert_eq!(dest_err.message_key(), "error-unaddressable-destination");
        assert_eq!(
            dest_err.message_args(),
            vec![("name", ErrorDetail::Raw("dotdir.".into()))]
        );

        for (locale, ftl) in [
            ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
            ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
        ] {
            for key in [
                "error-items-not-transferred =",
                "error-unaddressable-destination =",
            ] {
                assert!(
                    ftl.lines().any(|line| line.starts_with(key)),
                    "{locale} に {key} が無い"
                );
            }
        }
    }

    /// 名前の並びは上限つきで組む（#1706）。選択は何百件にもなりうる。
    #[test]
    fn summarize_names_caps_the_list() {
        assert_eq!(summarize_names(Vec::<String>::new()), "");
        assert_eq!(summarize_names(["a", "b"]), "a, b");
        // 上限ちょうどは `…` を付けない（付けると「まだ在る」と嘘になる）。
        assert_eq!(summarize_names(["a", "b", "c", "d", "e"]), "a, b, c, d, e");
        assert_eq!(
            summarize_names(["a", "b", "c", "d", "e", "f"]),
            "a, b, c, d, e, …"
        );
    }

    /// ごみ箱の項目を開けない旨の文言に**差し込む値は無い**（#1672）。
    ///
    /// 渡ってくるのは `C:\$Recycle.Bin\{SID}\$R02NTE6` という内部表現で、そこから取れる名前は
    /// 難読名にしかならない。内部表現を見せないことが本 Issue の主旨なので、引数を持たせない
    /// こと自体が仕様。
    #[test]
    fn recycle_bin_item_not_openable_carries_no_arguments() {
        assert_eq!(AppError::RecycleBinItemNotOpenable.message_args(), vec![]);
        assert_eq!(
            AppError::RecycleBinItemNotOpenable.message_key(),
            "error-recycle-bin-item-not-openable"
        );
    }

    #[test]
    fn severity_defaults_to_blocking() {
        for err in [
            AppError::PermissionDenied("p".into()),
            AppError::PathNotFound("p".into()),
            // 未対応スキーム／URL は入力し直しを促すためモーダルで止める（#1302）。現行の
            // 「無効なファイル名です」ダイアログと同じ出方のまま、文言だけを直す位置づけ。
            AppError::UnsupportedScheme("dropbox://".into()),
            AppError::UnsupportedUrl("https://example.com/".into()),
            AppError::AuthenticationError("a".into()),
            AppError::CredentialsNotConfigured("Google Drive".into()),
            AppError::ConnectionNotRegistered("sftp://h:22".into()),
            AppError::ConnectionAmbiguous {
                endpoint: "s3://h:443".into(),
                count: 2,
            },
            AppError::Unauthorized,
            AppError::AuthorizationScopeInsufficient("Google Drive".into()),
            AppError::GoogleDriveError("g".into()),
            AppError::SmbTimeout { server: "s".into() },
        ] {
            assert_eq!(err.severity(), ErrorSeverity::Blocking, "for {err:?}");
        }
    }

    fn ftl_line(ftl: &'static str, key: &str) -> &'static str {
        ftl.lines()
            .find(|l| l.starts_with(&format!("{key} =")))
            .unwrap_or_else(|| panic!("{key} が ftl に無い"))
    }

    const LOCALES: [(&str, &str); 2] = [
        ("ja", include_str!("../../assets/i18n/ja/nextfiler.ftl")),
        ("en", include_str!("../../assets/i18n/en/nextfiler.ftl")),
    ];

    /// 未接続のデバイスは接続ダイアログへ誘導しない専用の文言で、名前を差し込んでトーストで出す。
    #[test]
    fn device_not_connected_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceNotConnected("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-not-connected");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-not-connected");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    /// 占有中・応答なしのデバイスは未接続とは別の文言で、名前を差し込んでトーストで出す。
    #[test]
    fn device_unresponsive_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceUnresponsive("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-unresponsive");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-unresponsive");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    /// 転送中で読めないデバイスは応答なしとも別の文言で、名前を差し込んでトーストで出す（#2759）。
    #[test]
    fn device_busy_has_its_own_key_and_name_arg() {
        let err = AppError::DeviceBusy("Pixel 8".into());
        assert_eq!(err.message_key(), "error-device-busy");
        assert_eq!(
            err.message_args(),
            vec![("name", ErrorDetail::Raw("Pixel 8".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-device-busy");
            assert!(line.contains("{$name}"), "{locale}: {line}");
        }
    }

    #[test]
    fn connection_not_registered_has_its_own_key_and_endpoint_arg() {
        let err = AppError::ConnectionNotRegistered("sftp://h:22".into());
        assert_eq!(err.message_key(), "error-connection-not-registered");
        assert_eq!(
            err.message_args(),
            vec![("endpoint", ErrorDetail::Raw("sftp://h:22".to_string()))]
        );
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-connection-not-registered");
            assert!(line.contains("{$endpoint}"), "{locale}: {line}");
            assert!(!line.contains("client_id"), "{locale}: {line}");
        }
    }

    #[test]
    fn connection_ambiguous_carries_endpoint_and_count() {
        let err = AppError::ConnectionAmbiguous {
            endpoint: "s3://h:443".into(),
            count: 3,
        };
        assert_eq!(err.message_key(), "error-connection-ambiguous");
        assert_eq!(
            err.message_args(),
            vec![
                ("endpoint", ErrorDetail::Raw("s3://h:443".to_string())),
                ("count", ErrorDetail::Raw("3".to_string())),
            ]
        );
        assert_eq!(err.severity(), ErrorSeverity::Blocking);
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, "error-connection-ambiguous");
            assert!(line.contains("{$endpoint}"), "{locale}: {line}");
            assert!(line.contains("{$count}"), "{locale}: {line}");
            assert!(!line.contains("client_id"), "{locale}: {line}");
        }
    }

    /// クラウド（OAuth）向けの文言を接続型の分離で変えていないことの固定（#2720）。
    #[test]
    fn credentials_not_configured_wording_is_unchanged() {
        // キーは `message_key()` から取り、比べるのは値だけ（期待値にキーを直書きしない）。
        let key = AppError::CredentialsNotConfigured("Box".into()).message_key();
        let value = |ftl: &'static str| {
            ftl_line(ftl, key)
                .split_once(" = ")
                .map(|(_, v)| v)
                .expect("`key = value` の形")
        };
        assert_eq!(
            value(LOCALES[0].1),
            "{$service} の認証情報（client_id / client_secret）が登録されていません。設定ダイアログの「{$service}」で登録してください。"
        );
        assert_eq!(
            value(LOCALES[1].1),
            "{$service} credentials (client_id / client_secret) are not registered. Please register them under \"{$service}\" in the Settings dialog."
        );
    }

    /// 未構成の Dropbox は専用の文言へ振り分ける（#2821）。共通の文言は「client_secret」と
    /// 「設定ダイアログの「Dropbox」」を案内するが、Dropbox には secret も専用ページも無い。
    #[test]
    fn credentials_not_configured_dropbox_uses_app_key_wording() {
        let key = AppError::CredentialsNotConfigured("Dropbox".into()).message_key();
        assert_ne!(
            key,
            AppError::CredentialsNotConfigured("Box".into()).message_key()
        );
        for (locale, ftl) in LOCALES {
            let line = ftl_line(ftl, key);
            assert!(line.contains("dropbox.client_id"), "{locale}: {line}");
            assert!(!line.contains("client_secret"), "{locale}: {line}");
        }
    }

    #[test]
    fn severity_network_unreachable_is_recoverable() {
        let err = AppError::NetworkUnreachable { server: "s".into() };
        assert_eq!(err.severity(), ErrorSeverity::Recoverable);
        assert_eq!(err.message_key(), "error-network-unreachable");
        assert_eq!(
            err.message_args(),
            vec![("server", ErrorDetail::Raw("s".to_string()))]
        );
    }

    #[test]
    fn message_args_match_placeholder_names() {
        // プレースホルダを持つ代表バリアントは対応する引数名を返す。
        assert_eq!(
            AppError::InvalidFileName("bad".into()).message_args(),
            vec![("name", ErrorDetail::Raw("bad".to_string()))]
        );
        assert_eq!(
            AppError::CredentialsNotConfigured("Box".into()).message_args(),
            vec![("service", ErrorDetail::Raw("Box".to_string()))]
        );
        assert_eq!(
            AppError::SmbAuthError {
                server: "srv".into()
            }
            .message_args(),
            vec![("server", ErrorDetail::Raw("srv".to_string()))]
        );
        // スコープ不足はサービス名を service 引数へ差し込む。
        assert_eq!(
            AppError::AuthorizationScopeInsufficient("Google Drive".into()).message_args(),
            vec![("service", ErrorDetail::Raw("Google Drive".to_string()))]
        );
        // 未対応スキームは `scheme`、未対応 URL は `url`（#1302）。差し込み先が違うので
        // 片方の引数名でもう片方のメッセージを埋めると `{$...}` が生のまま出る。
        assert_eq!(
            AppError::UnsupportedScheme("dropbox://".into()).message_args(),
            vec![("scheme", ErrorDetail::Raw("dropbox://".to_string()))]
        );
        assert_eq!(
            AppError::UnsupportedUrl("https://example.com/x".into()).message_args(),
            vec![("url", ErrorDetail::Raw("https://example.com/x".to_string()))]
        );
        // 列挙非対応のシェル項目は表示名を `name` へ差し込む（#1572）。
        assert_eq!(
            AppError::ShellEnumUnsupported("Control Panel".into()).message_args(),
            vec![("name", ErrorDetail::Raw("Control Panel".to_string()))]
        );
        // 復元できなかった件数は `count`（#1326）。文そのものを載せる型（`PathNotFound`）を
        // 流用していた頃は、英語ロケールでも日本語の文が「パス」として出ていた。
        assert_eq!(
            AppError::RestoreFailed(3).message_args(),
            vec![("count", ErrorDetail::Raw("3".to_string()))]
        );
        // 引数を取らないバリアントは空。
        assert!(AppError::OperationCancelled.message_args().is_empty());
        // Unauthorized は専用キーを持つので引数を取らない（#1652）。`error-authentication` へ
        // 固定文言 "Unauthorized" を差し込んでいた頃は ja でも英語が本文へ出ていた。
        assert_eq!(AppError::Unauthorized.message_key(), "error-unauthorized");
        assert!(AppError::Unauthorized.message_args().is_empty());
    }

    // ─── 解決を経ずに掴んでいた場所の包み — #1802 ────────────────────────────

    /// **利用者から見た振る舞いは内側と完全に同じ。**
    ///
    /// 同じ場所をアドレス欄へ直接打ったときと文言が変わると、「タブから開いたときだけ違うことを
    /// 言う」という #1802 と同じ形の食い違いを新しく作ることになる。キー・引数・出し方の 3 つは
    /// 別々に潰せるので、3 つとも見る。
    #[test]
    fn unresolved_speaks_with_the_voice_of_the_reason_it_wraps() {
        // `AppError` は `Io(io::Error)` を持つので `Clone` できない。同じ値を 2 つ作るために
        // ファクトリで持つ（この不便さが `Unresolved` が `Arc` を包む理由そのもの）。
        let reasons: [fn() -> AppError; 4] = [
            || AppError::DropboxError("Dropbox is not configured or not logged in".to_string()),
            || AppError::ConnectionNotRegistered("sftp://nas.local:22".to_string()),
            || AppError::PathNotFound("gdrive://id3".to_string()),
            // キャンセル由来は `Notice`。包みで一律 `Blocking` にすると、ここだけ
            // モーダルダイアログに化ける。
            || AppError::OperationCancelled,
        ];
        for make in reasons {
            let inner = make();
            let wrapped = AppError::Unresolved(std::sync::Arc::new(make()));
            assert_eq!(
                wrapped.message_key(),
                inner.message_key(),
                "キーが内側と違う: {inner:?}"
            );
            assert_eq!(
                wrapped.message_args(),
                inner.message_args(),
                "引数が内側と違う: {inner:?}"
            );
            assert_eq!(
                wrapped.severity(),
                inner.severity(),
                "出し方が内側と違う: {inner:?}"
            );
        }
    }

    /// バリアントで振り分ける判定は [`AppError::root_cause`] を通す。包みは何重でも剥がれる
    /// （`prepare_refresh` が引き直しに失敗すると、包みを作り直す形になるため）。
    #[test]
    fn root_cause_peels_every_wrapper() {
        let bare = AppError::PathNotFound("gdrive://id3".to_string());
        assert!(matches!(bare.root_cause(), AppError::PathNotFound(_)));

        let once = AppError::Unresolved(std::sync::Arc::new(AppError::PathNotFound(
            "gdrive://id3".to_string(),
        )));
        assert!(matches!(once.root_cause(), AppError::PathNotFound(_)));

        let twice = AppError::Unresolved(std::sync::Arc::new(once));
        assert!(matches!(twice.root_cause(), AppError::PathNotFound(_)));
    }

    /// ログには包みが見える。「解決を経ずに掴んでいた」ことは診断の手がかりなので、
    /// 利用者向けの文言と違って畳まない。
    #[test]
    fn display_keeps_the_unresolved_provenance_for_logs() {
        let err = AppError::Unresolved(std::sync::Arc::new(AppError::DropboxError(
            "Dropbox is not configured or not logged in".to_string(),
        )));
        assert_eq!(
            err.to_string(),
            "Location is unresolved: Dropbox error: \
             Dropbox is not configured or not logged in"
        );
    }
}
