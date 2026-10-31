use crate::domain::error::AppError;
use i18n_embed::DesktopLanguageRequester;
use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use rust_embed::RustEmbed;
use std::str::FromStr;
use std::sync::RwLock;
use unic_langid::LanguageIdentifier;

#[derive(RustEmbed)]
#[folder = "assets/i18n"]
struct Localizations;

pub static LOADER: RwLock<Option<FluentLanguageLoader>> = RwLock::new(None);

pub use crate::presentation::constants::APP_NAME;

fn build_loader(language: Option<String>) -> Result<FluentLanguageLoader, AppError> {
    let loader = fluent_language_loader!();

    let requested_languages = if let Some(lang_code) = language {
        match LanguageIdentifier::from_str(&lang_code) {
            Ok(lang_id) => vec![lang_id],
            Err(e) => {
                log::error!(
                    "Invalid language code configured: {}. Using system default. Error: {}",
                    lang_code,
                    e
                );
                DesktopLanguageRequester::requested_languages()
            }
        }
    } else {
        DesktopLanguageRequester::requested_languages()
    };
    let _ = i18n_embed::select(&loader, &Localizations, &requested_languages);
    loader.set_use_isolating(false);

    Ok(loader)
}

pub fn init(language: Option<String>) -> Result<(), AppError> {
    let loader = build_loader(language)?;
    let mut guard = LOADER
        .write()
        .map_err(|_| AppError::InternalError("I18N LOADER lock poisoned".into()))?;
    if guard.is_some() {
        return Err(AppError::InternalError(
            "I18N LOADER already initialized".into(),
        ));
    }
    *guard = Some(loader);
    Ok(())
}

/// 実行時に言語を切り替える。既存のローダーを新しい言語設定で置き換える。
pub fn change_language(language: Option<String>) -> Result<(), AppError> {
    let loader = build_loader(language)?;
    let mut guard = LOADER
        .write()
        .map_err(|_| AppError::InternalError("I18N LOADER lock poisoned".into()))?;
    *guard = Some(loader);
    Ok(())
}

/// 現在ロードされている言語コードを返す（例: "ja", "en"）。
/// i18n 未初期化の場合は None。
pub fn current_language_code() -> Option<String> {
    with_loader(|loader| language_code(loader?))
}

/// ローダーが解決している言語コード。[`with_loader`] のスナップショットの中から引くための形。
///
/// [`current_language_code`] と導出を共有する——別々に書くと、片方だけ「地域まで含める」等に
/// 変えたときに `<html lang>` と画面の言語が食い違う。
pub fn language_code(loader: &FluentLanguageLoader) -> Option<String> {
    loader
        .current_languages()
        .into_iter()
        .next()
        .map(|l| l.language.to_string())
}

/// ローダーの read guard を **1 回だけ**取り、その間に複数の文言をまとめて解決する。
///
/// `fl!` / `tr` / [`current_language_code`] は呼び出しごとに lock を取り直すので、その間に
/// [`change_language`] が挟まると**1 枚の画面の中でロケールが混ざる**。言語変更は再起動なしで
/// 即時に効き（設定ダイアログの「言語」）、OAuth のコールバック待ちのようにワーカースレッドが
/// 数十秒〜数分走る経路があるため、これは実際に起こりうる（#1658 / PR #1669 のレビュー指摘）。
/// 複数の文言と言語コードが**揃っていなければならない**場面では、ここでスナップショットを取る。
///
/// `f` には初期化済みなら `Some(loader)`、未初期化・lock 破損なら `None` が渡る。中では
/// `i18n_embed_fl::fl!(loader, "キー")` でリテラル ID を解決できる（キーの存在はコンパイル時に
/// 検証される。`fl!` マクロと同じ）。
///
/// **`f` の中で `fl!` / `tr` / `tr_args` / [`current_language_code`] を呼ばないこと。** 同じ
/// スレッドで read lock を二重に取ることになり、`RwLock` の実装によってはデッドロックする。
pub fn with_loader<T>(f: impl FnOnce(Option<&FluentLanguageLoader>) -> T) -> T {
    match LOADER.read() {
        Ok(guard) => f(guard.as_ref()),
        Err(_) => f(None),
    }
}

/// 実行時に決まるメッセージ ID（リテラルでない）を解決する。`fl!` マクロはリテラル ID しか
/// 受けないため、カタログのように動的な ID を引く場合に使う。
///
/// **失敗を返さない**ので、呼び出し側は「キーが実在すること」を別の手段で保証すること
/// （`cheat_sheet` の `every_message_key_is_translated_in_both_locales` が一例）。返る文字列は 2 通りで、混同しやすい:
///
/// - **ローダー未初期化**（単体テスト・lock 失敗）: `message_id` をそのまま返す。
/// - **初期化済みでキーが未定義**: `FluentLanguageLoader::get` が
///   `No localization for id: "..."` を返す（実測。ID そのままではない）。
pub fn tr(message_id: &str) -> String {
    match LOADER.read() {
        Ok(guard) => match guard.as_ref() {
            Some(loader) => loader.get(message_id),
            None => message_id.to_string(),
        },
        Err(_) => message_id.to_string(),
    }
}

/// 実行時に決まるメッセージ ID を、名前付き引数を差し込んで解決する。`fl!` マクロはキーも引数名も
/// コンパイル時リテラルを要求するため、`AppError` のようにバリアント→(キー, 引数) の写像を単一の
/// データ源（`AppError::message_key()` / `AppError::message_args()`）へ集約したいケースで使う。
/// 引数が空なら `tr` と同じく引数無し解決にフォールバックする。未初期化/lock 失敗時は ID を返す。
pub fn tr_args(message_id: &str, args: &[(&str, String)]) -> String {
    match LOADER.read() {
        Ok(guard) => match guard.as_ref() {
            Some(loader) => {
                if args.is_empty() {
                    loader.get(message_id)
                } else {
                    let map: std::collections::HashMap<&str, String> =
                        args.iter().map(|(k, v)| (*k, v.clone())).collect();
                    loader.get_args(message_id, map)
                }
            }
            None => message_id.to_string(),
        },
        Err(_) => message_id.to_string(),
    }
}

/// `produce` の結果が `message_id` を [`tr`] と同じ経路で解決したものか。一致すればその値を
/// `Ok` で返し、違えば実測を載せた `Err` を返す（#1663）。
///
/// # なぜ期待値を 2 回引くか
///
/// [`LOADER`] は**プロセス全体で 1 つ**で、単体テストでは未初期化のことが多い。未初期化なら
/// `fl!` / `tr` はメッセージ ID をそのまま返すので、`assert_eq!(actual, "some-key")` と書けば
/// 緑になる——が、同じテストバイナリでは多くのテストが `crate::tests::i18n::init_i18n` で
/// 初期化するので、そちらが先に走ると訳文が返ってテスト順で落ちる。
///
/// 期待値を `tr` で作れば「両辺とも未解決／両辺とも訳文」で揃う……のは**期待値と実値を同じ
/// 状態で引けたときだけ**で、両者は別々に lock を取るため、その合間に `init` が完了すると
/// 片方だけ訳文になる（PR #1679 のレビュー指摘）。窓は狭いが、消えてはいない。
///
/// そこで `produce` の**前後**で期待値を引き、どちらかと一致すればよいことにする。切り替えが
/// 挟まっても、2 回のうち一方は必ず `produce` と同じ状態で引けている。
///
/// # 何を見ていないか
///
/// 引数を差し込むメッセージ（`fl!("…", n = 1)`）は [`tr`] では引けないので対象外。同じ形が
/// 要るなら、呼び出し側で期待値を前後 2 回引く（`file_operation_logic` の
/// `test_get_operation_name_unknown` が一例）。
pub fn resolved_like(message_id: &str, produce: impl FnOnce() -> String) -> Result<String, String> {
    let before = tr(message_id);
    let actual = produce();
    let after = tr(message_id);
    if actual == before || actual == after {
        return Ok(actual);
    }
    Err(format!(
        "{actual:?} は {message_id:?} の解決結果ではない（前 {before:?} / 後 {after:?}）"
    ))
}

/// Helper macro to get localized string
#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {{
        match $crate::infrastructure::i18n::LOADER.read() {
            Ok(guard) => match guard.as_ref() {
                Some(loader) => i18n_embed_fl::fl!(loader, $message_id),
                None => $message_id.to_string(),
            },
            Err(_) => $message_id.to_string(),
        }
    }};

    ($message_id:literal, $($args:expr),*) => {{
        match $crate::infrastructure::i18n::LOADER.read() {
            Ok(guard) => match guard.as_ref() {
                Some(loader) => i18n_embed_fl::fl!(loader, $message_id, $($args),*),
                None => $message_id.to_string(),
            },
            Err(_) => $message_id.to_string(),
        }
    }};
}

/// 画面に出る日本語の表記を揃える用語 `(正しい形, 誤って書かれやすい接頭辞)`。
///
/// カタログに表示文字列を持たない用語は [`JA_DOC_TERMS`] にある。分けてある理由は
/// そちらに書いた。
///
/// #1595 では「登録フォルダー」13 か所のうち `dialog-settings-category-bookmarks` と
/// `error-mutex-poison-registered` の 2 件だけが長音符を落としており、**設定ダイアログの中で**
/// ツリーのカテゴリ名とダイアログタイトルが食い違っていた。キーの整合を見るテストは値を
/// 読まないので、この種のずれは新しいキーを足すたびに黙って入る。
///
/// #1598 で残りの割れ——複合語の「フォルダ比較」「フォルダツリー」と `toolbar-mkdir` の
/// 「新規フォルダ」——も長音符ありへ揃えたので、**「フォルダー」は語ごとの取り決めではなく
/// 一般則として書ける**。「登録フォルダー」の行はこれに包含されるため畳んだ。
///
/// 語ごとに違う扱いをする用語が出たら行を足す。ただし**誤形は正形の真の接頭辞でなければ
/// ならない**（[`term_usage`] が「その位置から正形が始まるか」で判定するため）。
/// 「フォルダ比較 → フォルダー比較」のように語中で割れる形はこの表に載らない——**割れる
/// 直前まで**を 1 行にするのが正しい書き方で、そのほうが行末の `新規フォルダ`（誤形を
/// `フォルダ[^ー]` と書いて測ると行末が見えない）まで拾える。
///
/// #1632 の「フィルター」も同じ形で足した。カタログの 4 件中 `placeholder-no-filter-match`
/// だけが長音符ありで、**絞り込みが 0 件になった瞬間**にビュー中央のプレースホルダーと
/// アドレスバーの cue banner が食い違っていた（#1595 と同型）。
///
/// **正形は「カタカナ語には現在の表記基準どおり長音符を付ける」という原則で決まる。**
/// 多数派がどちらかでは決めない。この原則は表の制約とも向きが一致する——誤形が正形の
/// 真の接頭辞になる向き（長音符を足す側）だけがここに書けるので、「フィルタ」を正に
/// すると機構ごと作り直しになる。#1632 の実測では長音符なしが 97%（422 か所中 409）
/// だったが、少数派の「フィルター」へ寄せて 402 か所を機械置換し、残る 7 か所は
/// 言い換えた。
///
/// #1636 の「ビューアー」「ブラウザー」も同じ原則で足した。この 2 語は #1595 / #1598 /
/// #1632 と違って**カタログの中では割れていない**（7 件・2 件とも長音符なし）。割れて
/// いたのは文書との間で、利用者向けの `docs/user/installation.md` の「既定のブラウザー」と
/// 認証ダイアログの「ブラウザで認証を完了してください」が食い違っていた。長音符なし
/// 284 か所（ビューア 92・ブラウザ 192）を機械置換し、**言い換えが要る派生語は 0 件**
/// ——「ビューアアプリ」9 か所は「ビューアーアプリ」へそのまま伸ばせる。
///
/// 誤形を数えるときは `ビューア(?!ー)` のように**否定先読みで測る**。`[^ー]` は行末に
/// マッチしないうえ（上の `新規フォルダ` と同じ穴）、既に正形で書けている箇所を二重に
/// 伸ばす（「ビューアー」→「ビューアーー」）のも防げない。
///
/// 長音符を足せない派生語（`フィルタリング`）は #1607 と同じく**データ側を寄せた**——
/// 「フィルター処理」「絞り込み」へ言い換えてあり、除外は 1 つも持たない。ファイル
/// ダイアログの種別やキーイベントの一般名詞も同じ表記へ揃える（語ごとの取り決めではない）。
///
/// # 誰が読むか
///
/// - `ja_catalog_uses_consistent_terminology`（このファイル）: ja カタログの表示文字列。
///   **この表だけを読む**——[`JA_DOC_TERMS`] の語はカタログに無いのが正しい状態なので、
///   混ぜると空回りガードが常時赤になる。
/// - `markdown_uses_consistent_terminology`（`tests/user_docs_test.rs`）: リポジトリ内の
///   すべての Markdown（#1607）。**両方の表を読む**。
///
/// `src/` のコメントは検査しない。長音符を落とせない箇所——`term_usage` の説明が誤形を
/// **例として引用**しているこの doc コメント自身と、CP932 のバイト列から復号された期待値
/// （`local_filesystem/archive.rs`）——を通すには allowlist が要り、それは検査を弱める。
/// コメントは画面にも文書にも出ないので、#1595 / #1598 の実害（画面と文書の食い違い）は
/// 上の 2 つで押さえられる。
///
/// ただし**カタログに載っていない表示文字列にはどちらのテストも届かない**。#1636 で
/// `auth/oauth_token_provider.rs` の `"ブラウザーの起動に失敗しました"`（`AppError` に
/// 直書き）が該当し、手で揃えた。
///
/// この `AppError` の穴は #1652 で塞いだ——payload に直書きされていた 26 か所を
/// `error-detail-*` キーへ移し、`tests/error_message_i18n_test.rs` が
/// 「`AppError::<バリアント>` に続く括弧の中に日本語の文字列リテラルが無いこと」を縛る。
/// 表記のゆれではなく**そもそも訳されていない**という一段深い問題だったので、`JA_TERMS`
/// ではなく専用の検査で押さえている。
///
/// #1658 で同じ穴の別の面——**利用者のブラウザーへ返す HTML**（OAuth の完了ページ）——も塞いだ。
/// `tests/browser_page_i18n_test.rs` が「ブラウザーへ渡る文字列リテラルに日本語が無いこと」を
/// 見る。こちらは場所ではなく**内容**で対象を決めるので、次に別のファイルでページを組み立てても
/// 効く。したがって現在、`src/` の日本語リテラルのうち検査の対象になるのは
/// 「`AppError` / `ErrorDetail` の payload」と「ブラウザーへ渡るもの」の 2 つで、残り
/// （テストの assert 文言など、画面に出ないもの）はどの検査の対象でもない。
pub const JA_TERMS: &[(&str, &str)] = &[
    ("フォルダー", "フォルダ"),
    ("フィルター", "フィルタ"),
    ("ビューアー", "ビューア"),
    ("ブラウザー", "ブラウザ"),
    // #1490 で「エディター」がカタログの表示文字列になった。それまでは文書とコードの中
    // だけの語で、`エディター` 24 / `エディタ` 14 に割れていた——**表示に出た瞬間に
    // 兄弟の「ビューアー」と並んで見える**（設定ツリーの隣り合うカテゴリ）ので、
    // 割れたままにできない。
    ("エディター", "エディタ"),
];

/// 画面には出ないが文書とコードで表記を揃える用語（#1637）。書式は [`JA_TERMS`] と同じ。
///
/// # なぜ表を分けるか
///
/// [`JA_TERMS`] の各行はカタログ検査と Markdown 検査の**両方**が空回りガード
/// （`occurrences > 0`）を掛ける。ここに載る 4 語はカタログに 1 件も無いのが**正しい状態**
/// なので、同じ表に混ぜるとカタログ検査が常時赤になる。ガードを緩めて逃げると、既存の
/// 4 語がカタログから消えたときに気付けなくなる——守りたいものが違うので、表のほうを
/// 分ける。
///
/// この分割自体は `ja_doc_terms_are_absent_from_the_catalog` が裏取りする。**将来この語が
/// 表示文字列になったらそのテストが赤になり、[`JA_TERMS`] へ移す契機が自動で来る。**
/// 分類を宣言しただけで実測と突き合わせないと、宣言のほうが黙って古くなる。
///
/// # なぜ縛るか
///
/// 4 語とも画面に出ないので、#1595 / #1598 / #1632 が押さえた実害（同じものを指す文言が
/// 画面と文書で食い違う）は生じない。#1637 は「縛らないと決める」のも成立する選択肢として
/// 起票されたが、縛れなかった原因は用語の性質ではなく**空回りガードがカタログ限定だった
/// という機構の穴**なので、そちらを直した。文書の中だけでも割れは実際に起きていて、
/// **同じファイルの中で混在している文書が 4 つあった**——`keybindings_guide.md`（ハンドラー
/// 2 / ハンドラ 4）・`architecture/async_message_flow.md`（6 / 1）・`specs/ui/listview.md`
/// （コントローラー 3 / コントローラ 2）・`architecture.md`（プロバイダー 1 / プロバイダ 2）。
/// #1595 / #1598 が画面で踏んだ「同じものを指す文言が場所ごとに割れる」形が、文書の中でも
/// そのまま起きていた。
///
/// # 正形の決め方
///
/// [`JA_TERMS`] と同じ原則——**カタカナ語には現在の表記基準どおり長音符を付ける**（#1636）。
/// この 4 語は**語ごとに多数派が違う**（docs ではプロバイダーが 43/16 で優勢、ハンドラは
/// 逆に 32/20 で長音符なしが優勢、コントローラは 4/4 の同数）ので、多数派で決める方針では
/// そもそも決まらない。原則で決めれば割れない。
///
/// 誤形 407 か所（docs 63・src 339・ftl のコメント 1・ps1 4）を否定先読み `語(?!ー)` で
/// 機械置換した。**長音符を足せない派生語は 0 件**——「パラメータ化」「コントローラファイル」
/// もそのまま伸ばせるので、[`JA_TERMS`] の `フィルタリング` のような言い換えは要らず、
/// 除外も 1 つも持たない。
///
/// `src/` に検査を掛けないのは #1607 と同じ（データ側は揃えるが縛らない）。この 4 語で
/// 長音符を落とせない箇所は無いが、検査を掛けると `src/` 全体が対象になり、#1607 が
/// allowlist を避けた判断がそのまま効く——**すぐ上の説明と下の表そのものが誤形を含む**
/// （表の第 2 要素は誤形のリテラルなので、機械置換に掛けると [`term_usage`] の接頭辞
/// assert で落ちる）。
///
/// `コントローラー` は #2857 で外した。D3 の英訳（#2856 の `specs/ui`・#2857 の
/// `specs/operations`）で Markdown 上の最後の出現が無くなり、空回りガードが赤になったため。
/// 残る 3 語を Markdown 側で縛り続けるかは D3 の仕上げ（#2858）で決める
/// （`english_policy.md` §2）。
pub const JA_DOC_TERMS: &[(&str, &str)] = &[
    ("プロバイダー", "プロバイダ"),
    ("ハンドラー", "ハンドラ"),
    ("パラメーター", "パラメータ"),
];

/// [`JA_TERMS`] の 1 行について、`text` 内の `(出現数, 違反数)` を数える。
///
/// 出現数は誤形の接頭辞が現れた回数で、正しく書けている箇所も含む——**用語そのものが
/// 消えたときに検査が空回りするのを呼び出し側が落とせるようにするため**。
///
/// 表の書き間違い（接頭辞になっていない・両者が同じ）はここで落とす。呼び出し側に置くと、
/// 呼び出し側が増えたときに片方で書き忘れて検査が素通りする。
pub fn term_usage(text: &str, canonical: &str, prefix: &str) -> (usize, usize) {
    assert!(
        canonical.starts_with(prefix) && canonical != prefix,
        "JA_TERMS の `{prefix}` は `{canonical}` の真の接頭辞でなければならない"
    );
    let mut occurrences = 0usize;
    let mut violations = 0usize;
    for (at, _) in text.match_indices(prefix) {
        occurrences += 1;
        if !text[at..].starts_with(canonical) {
            violations += 1;
        }
    }
    (occurrences, violations)
}

/// `text` の中で `name` を大小無視で探し、`(バイト位置, 実際の綴り)` を返す。
///
/// `to_lowercase()` した写しで位置を取ると、長さの変わる文字（`İ` など）が 1 つ入るだけで
/// 以降の位置が元の文字列とずれる。元の文字列の上だけで見る。
///
/// # 誰が読むか
///
/// - `the_catalog_spells_the_product_name_the_same_way_everywhere`（このファイル）:
///   カタログの**表示文字列**に出る製品名が [`APP_NAME`] と一致すること。
/// - `the_product_name_is_spelled_one_of_three_ways`（`tests/product_name_test.rs`）:
///   リポジトリ全体の綴りが 3 つの正形のどれかであること（#1662）。
///
/// 許される綴りは文脈で違う（カタログは [`APP_NAME`] のみ、リポジトリ全体は小文字・大文字も
/// 正当）ので**方針は各検査が持つ**が、「どこに何と書かれているか」を読む部分を 2 つに割ると
/// 片方だけ緩めてももう片方が緑のままになる（#1625 と同じ形）。読み手はここ 1 つに保つ。
pub fn spellings_of<'a>(text: &'a str, name: &str) -> Vec<(usize, &'a str)> {
    let mut out = Vec::new();
    for at in 0..text.len() {
        if !text.is_char_boundary(at) || !text.is_char_boundary(at + name.len()) {
            continue;
        }
        let candidate = &text[at..at + name.len()];
        if candidate.eq_ignore_ascii_case(name) {
            out.push((at, candidate));
        }
    }
    out
}

/// `text` に日本語の表示に使う文字（ひらがな・カタカナ・漢字・和文の約物・全角形）が
/// 含まれるか。
///
/// # 誰が読むか
///
/// - `error_detail_messages_are_translated_in_the_reference_locale`（このファイル）:
///   en カタログの `error-detail-*` に日本語が写されていないこと。
/// - `app_error_payloads_carry_no_japanese_literals`（`tests/error_message_i18n_test.rs`）:
///   `AppError` の payload に日本語リテラルが直書きされていないこと。
///
/// 2 か所で同じ「日本語かどうか」を判定するので、符号位置の表は 1 つにしてある——片方だけ
/// 範囲を足すと、もう片方が同じ文字を素通しする（#1607 で `term_usage` を共有したのと同じ形）。
pub fn contains_japanese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c as u32,
            0x3000..=0x303F   // 和文の約物（　、。「」〜）
            | 0x3040..=0x309F // ひらがな
            | 0x30A0..=0x30FF // カタカナ
            | 0x3400..=0x4DBF // CJK 統合漢字 拡張 A
            | 0x4E00..=0x9FFF // CJK 統合漢字
            | 0xF900..=0xFAFF // CJK 互換漢字
            | 0xFF01..=0xFF60 // 全角 ASCII
            | 0xFF66..=0xFF9F // 半角カタカナ
        )
    })
}

/// メニュー文言のアクセスキー表記（末尾の `(&X)`）を読む、検査専用の共有部品（#1666）。
///
/// 読み手を使う側が 2 か所ある——カタログだけで測れる規約（このファイルの検査群）と、
/// 「どの項目が同じメニューに並ぶか」を知らないと測れない重複（[`components::menu`] の検査）。
/// 表記の読み取りを両方へ書くと、**片方だけ緩めてももう片方が緑のまま**になる（門番を 2 か所に
/// 割ると片方を外しても通る、#1625 と同じ形）ので、読み手はここ 1 つに保つ。
///
/// [`components::menu`]: crate::presentation::components::menu
#[cfg(test)]
pub(crate) mod menu_access_key {
    use std::collections::BTreeMap;

    /// 文言の末尾に置かれたアクセスキー表記から文字を取る。`ネットワーク(&N)` なら `'N'`。
    ///
    /// **末尾にアンカーして測る**のが要点。`(&` を含むかどうかで測ると
    /// `OneDrive (&Personal) Login` のように括弧が語の一部である文言を「表記あり」と読んで
    /// しまう（#1666 の起票時に実在した形）。末尾の省略記号（`...` / `…`）は表記の外側なので
    /// 先に落とす。
    ///
    /// インライン形式（`&Network`）と、末尾表記のほかに `&` が残っている文言は `None`。
    /// 「アクセスキーが末尾の 1 か所に閉じている」ことまで含めてここで判定する。
    pub(crate) fn of(label: &str) -> Option<char> {
        let trimmed = label.trim_end_matches(['.', '…', ' ', '\u{3000}']);
        let (head, key) = trimmed.strip_suffix(')')?.rsplit_once("(&")?;
        let mut keys = key.chars();
        let access_key = keys.next()?;
        if keys.next().is_some() || !access_key.is_ascii_alphanumeric() || head.contains('&') {
            return None;
        }
        Some(access_key)
    }

    /// ロケールごとの `menu-*` の表示文字列。
    ///
    /// グローバルのローダー（[`init`](super::init)）は触らない——初期化順に依存するテストは
    /// 並行実行で稀に落ちる（#1663）。
    pub(crate) fn labels_by_locale() -> BTreeMap<String, BTreeMap<String, String>> {
        super::tests::locales()
            .into_iter()
            .map(|locale| {
                let labels = super::tests::message_texts(&locale)
                    .into_iter()
                    .filter(|(key, _)| key.starts_with("menu-"))
                    .collect();
                (locale, labels)
            })
            .collect()
    }
}

/// カタログ間のキー整合検証（#697）。
///
/// `fl!` はコンパイル時にキーの存在を検証するがフォールバック言語のカタログだけが対象で、
/// もう一方への追加漏れは実行時 fallback で静かに通る。`tr` / `tr_args` に至っては未定義キーを
/// そのまま画面に出す。ここでは埋め込み済みの ftl を実際の FTL パーサーで解析し、
/// 全ロケールのキー集合と各メッセージが参照する変数の集合が一致することを検証する。
#[cfg(test)]
mod tests {
    use super::{
        APP_NAME, JA_DOC_TERMS, JA_TERMS, Localizations, contains_japanese, spellings_of,
        term_usage,
    };
    use fluent_syntax::ast;
    use std::collections::{BTreeMap, BTreeSet};

    /// 基準ロケール。他のロケールはすべてこれと同じキー集合を持たなければならない。
    const REFERENCE_LOCALE: &str = "en";

    /// メッセージ ID → そのメッセージが参照する変数名の集合。
    ///
    /// 属性は `id.attr`、term は `-id` という ID で同じ空間に載せる（現時点の ftl は
    /// どちらも使っていないが、使い始めた時点で自動的に検証対象になる）。
    type Catalog = BTreeMap<String, BTreeSet<String>>;

    /// 埋め込まれた ftl を `(ロケール, パス)` として列挙する。ロケールはディレクトリ名。
    fn embedded_catalogs() -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = Localizations::iter()
            .filter(|path| path.ends_with(".ftl"))
            .filter_map(|path| {
                let locale = path.split('/').next()?.to_string();
                Some((locale, path.to_string()))
            })
            .collect();
        files.sort();
        files
    }

    pub(super) fn locales() -> BTreeSet<String> {
        embedded_catalogs()
            .into_iter()
            .map(|(locale, _)| locale)
            .collect()
    }

    /// 基準ロケールと突き合わせる相手のロケール一覧。
    ///
    /// 相手が 1 つも無いと以降の比較ループが空回りして**カタログを消すほど緑になる**ため、
    /// 基準ロケールの存在と併せてここで落とす。
    fn comparison_locales() -> Vec<String> {
        let locales = locales();
        assert!(
            locales.contains(REFERENCE_LOCALE),
            "基準ロケール {REFERENCE_LOCALE} のカタログが埋め込まれていない: {locales:?}"
        );
        let others: Vec<String> = locales
            .into_iter()
            .filter(|locale| locale != REFERENCE_LOCALE)
            .collect();
        assert!(
            !others.is_empty(),
            "{REFERENCE_LOCALE} と突き合わせるロケールが 1 つも無い"
        );
        others
    }

    fn read_source(path: &str) -> String {
        let file = Localizations::get(path)
            .unwrap_or_else(|| panic!("埋め込まれているはずの {path} を取得できない"));
        String::from_utf8(file.data.into_owned())
            .unwrap_or_else(|e| panic!("{path} が UTF-8 でない: {e}"))
    }

    fn parse_source<'a>(path: &str, source: &'a str) -> ast::Resource<&'a str> {
        match fluent_syntax::parser::parse(source) {
            Ok(resource) => resource,
            Err((_, errors)) => panic!("{path}: FTL の構文エラー: {errors:?}"),
        }
    }

    /// ロケール 1 つ分の収集結果。
    #[derive(Default)]
    struct LocaleCatalog {
        /// キー比較・変数比較に使うフラットなキー空間（`id` / `id.attr` / `-term`）。
        entries: Catalog,
        /// `FluentBundle` と同じ ID 空間。message と term は **同じ表**に、term も
        /// 先頭の `-` を外した素の名前で入る（`fluent_bundle::FluentBundle::add_resource`）。
        /// 重複判定はフラットなキー空間ではなくこちらで行う必要がある。値を持たず属性だけの
        /// メッセージは `entries` に親 ID が現れず、属性名が食い違えば衝突を取り逃がすため。
        entry_ids: BTreeSet<String>,
        /// 同じ ID を二度定義した箇所。`add_resource` は **先の定義を残して後の定義を捨て**、
        /// i18n-embed は `FluentError` をログに出すだけなので、実行時には黙って消える。
        duplicates: Vec<String>,
    }

    /// ロケール配下の全 ftl をひとつのカタログにまとめる。
    fn catalog_for(locale: &str) -> LocaleCatalog {
        let mut collected = LocaleCatalog::default();
        for (file_locale, path) in embedded_catalogs() {
            if file_locale != locale {
                continue;
            }
            let source = read_source(&path);
            let resource = parse_source(&path, &source);
            collect_entries(&resource, &mut collected);
        }
        collected
    }

    fn collect_entries(resource: &ast::Resource<&str>, collected: &mut LocaleCatalog) {
        for entry in &resource.body {
            // `id` は変数比較用のフラットなキー、`bundle_id` は FluentBundle の ID 空間。
            let (id, bundle_id, value, attributes) = match entry {
                ast::Entry::Message(message) => (
                    message.id.name.to_string(),
                    message.id.name.to_string(),
                    message.value.as_ref(),
                    &message.attributes,
                ),
                ast::Entry::Term(term) => (
                    format!("-{}", term.id.name),
                    term.id.name.to_string(),
                    Some(&term.value),
                    &term.attributes,
                ),
                _ => continue,
            };
            if !collected.entry_ids.insert(bundle_id.clone()) {
                collected.duplicates.push(bundle_id);
            }
            if let Some(pattern) = value {
                collected.entries.insert(id.clone(), variables_in(pattern));
            }
            // 属性名の重複も同じく先勝ちで黙って消えるが、こちらはエントリ内で閉じているので
            // エントリ単位で見る（重複エントリぶんが二重計上されないように）。
            let mut seen_attributes = BTreeSet::new();
            for attribute in attributes {
                let key = format!("{id}.{}", attribute.id.name);
                if !seen_attributes.insert(attribute.id.name) {
                    collected.duplicates.push(key.clone());
                }
                collected
                    .entries
                    .insert(key, variables_in(&attribute.value));
            }
        }
    }

    fn variables_in(pattern: &ast::Pattern<&str>) -> BTreeSet<String> {
        let mut variables = BTreeSet::new();
        collect_pattern(pattern, &mut variables);
        variables
    }

    fn collect_pattern(pattern: &ast::Pattern<&str>, variables: &mut BTreeSet<String>) {
        for element in &pattern.elements {
            if let ast::PatternElement::Placeable { expression } = element {
                collect_expression(expression, variables);
            }
        }
    }

    fn collect_expression(expression: &ast::Expression<&str>, variables: &mut BTreeSet<String>) {
        match expression {
            ast::Expression::Inline(inline) => collect_inline(inline, variables),
            ast::Expression::Select { selector, variants } => {
                collect_inline(selector, variables);
                for variant in variants {
                    collect_pattern(&variant.value, variables);
                }
            }
        }
    }

    fn collect_inline(inline: &ast::InlineExpression<&str>, variables: &mut BTreeSet<String>) {
        match inline {
            ast::InlineExpression::VariableReference { id } => {
                variables.insert(id.name.to_string());
            }
            ast::InlineExpression::FunctionReference { arguments, .. } => {
                collect_arguments(arguments, variables)
            }
            ast::InlineExpression::TermReference {
                arguments: Some(arguments),
                ..
            } => collect_arguments(arguments, variables),
            ast::InlineExpression::Placeable { expression } => {
                collect_expression(expression, variables)
            }
            ast::InlineExpression::StringLiteral { .. }
            | ast::InlineExpression::NumberLiteral { .. }
            | ast::InlineExpression::MessageReference { .. }
            | ast::InlineExpression::TermReference { .. } => {}
        }
    }

    fn collect_arguments(arguments: &ast::CallArguments<&str>, variables: &mut BTreeSet<String>) {
        for positional in &arguments.positional {
            collect_inline(positional, variables);
        }
        for named in &arguments.named {
            collect_inline(&named.value, variables);
        }
    }

    /// ロケール配下の全 ftl から `ID → 画面に出るリテラル文字列` を集める。
    ///
    /// 上のキー・変数の検証はメッセージの**中身**を見ないので、値だけを見る検査はここから引く。
    /// 拾う範囲は resolver が画面へ出すものに合わせる（[`collect_inline_text`] に一覧がある）。
    pub(super) fn message_texts(locale: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (file_locale, path) in embedded_catalogs() {
            if file_locale != locale {
                continue;
            }
            let source = read_source(&path);
            out.extend(texts_in_source(&path, &source));
        }
        out
    }

    /// ftl 1 本ぶんの `ID → 表示文字列`。
    fn texts_in_source(path: &str, source: &str) -> BTreeMap<String, String> {
        let resource = parse_source(path, source);
        let mut out = BTreeMap::new();
        for entry in &resource.body {
            let (id, value, attributes) = match entry {
                ast::Entry::Message(message) => (
                    message.id.name.to_string(),
                    message.value.as_ref(),
                    &message.attributes,
                ),
                ast::Entry::Term(term) => (
                    format!("-{}", term.id.name),
                    Some(&term.value),
                    &term.attributes,
                ),
                _ => continue,
            };
            if let Some(pattern) = value {
                out.insert(id.clone(), text_in(pattern));
            }
            for attribute in attributes {
                out.insert(
                    format!("{id}.{}", attribute.id.name),
                    text_in(&attribute.value),
                );
            }
        }
        out
    }

    fn text_in(pattern: &ast::Pattern<&str>) -> String {
        let mut text = String::new();
        collect_text(pattern, &mut text);
        text
    }

    fn collect_text(pattern: &ast::Pattern<&str>, text: &mut String) {
        for element in &pattern.elements {
            match element {
                ast::PatternElement::TextElement { value } => text.push_str(value),
                ast::PatternElement::Placeable { expression } => {
                    collect_expression_text(expression, text)
                }
            }
        }
    }

    fn collect_expression_text(expression: &ast::Expression<&str>, text: &mut String) {
        match expression {
            ast::Expression::Inline(inline) => collect_inline_text(inline, text),
            // select の各バリアントはどれも表示され得るので、改行で区切って 1 本に連結する
            // （連結部が語の途中に見えて誤検出にならないように）。
            ast::Expression::Select { variants, .. } => {
                for variant in variants {
                    text.push('\n');
                    collect_text(&variant.value, text);
                }
            }
        }
    }

    /// インライン式のうち **resolver が文字列として画面へ出すもの**だけを拾う。
    ///
    /// catch-all で書くと、拾わない選択が意図なのか取りこぼしなのか区別が付かなくなる
    /// ——実際 PR#1599 のレビューで、文字列リテラル（`key = { "登録フォルダ" }` は
    /// そのまま表示される有効な書き方）を黙って捨てているのを指摘された。全変種を明示して、
    /// 拾わないものには理由を書く。
    fn collect_inline_text(inline: &ast::InlineExpression<&str>, text: &mut String) {
        match inline {
            ast::InlineExpression::StringLiteral { value } => {
                text.push_str(&unescape_string_literal(value))
            }
            // `{ { $n -> ... } }` のような入れ子。中の文言も表示される。
            ast::InlineExpression::Placeable { expression } => {
                collect_expression_text(expression, text)
            }
            // 参照先のメッセージ／term は同じカタログの別エントリとして個別に検査される
            // （ここで展開すると同じ文言を二重に数えることになる）。
            ast::InlineExpression::MessageReference { .. }
            | ast::InlineExpression::TermReference { .. } => {}
            // 変数の値は実行時に決まり、数値はロケール依存の書式で出る。関数の引数は
            // 書式の指定であって表示される文言ではない。いずれもカタログ上の文言を持たない。
            ast::InlineExpression::VariableReference { .. }
            | ast::InlineExpression::NumberLiteral { .. }
            | ast::InlineExpression::FunctionReference { .. } => {}
        }
    }

    /// Fluent の文字列リテラルのエスケープを resolver と同じ形へ戻す。
    ///
    /// 構文上許されるのは `\\` / `\"` / `\uHHHH` / `\UHHHHHH` の 4 種類だけで、それ以外は
    /// パースで落ちるためここへは来ない。戻さないと `登...` と書かれた誤表記を
    /// 素通しする。
    fn unescape_string_literal(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('u') => push_code_point(&mut chars, 4, &mut out),
                Some('U') => push_code_point(&mut chars, 6, &mut out),
                Some(escaped) => out.push(escaped),
                None => out.push('\\'),
            }
        }
        out
    }

    fn push_code_point(chars: &mut std::str::Chars<'_>, digits: usize, out: &mut String) {
        let hex: String = chars.by_ref().take(digits).collect();
        match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
            Some(c) => out.push(c),
            // サロゲート等の不正なコードポイントは resolver も U+FFFD にする。
            None => out.push('\u{FFFD}'),
        }
    }

    /// [`collect_text`] が resolver の出す文言を取りこぼさないこと。
    ///
    /// **この収集が静かに漏らすと、下の用語検査も同じぶんだけ緩む**（漏れた書き方で誤表記を
    /// 足しても違反 0 件で通る）。カタログ本体に検査専用のメッセージは置けないので、
    /// ここだけ小さな ftl をその場で解析して形ごとに固定する。
    #[test]
    fn collect_text_covers_what_the_resolver_displays() {
        const SOURCE: &str = r#"plain = 登録フォルダー
literal = { "登録フォルダー" }
escaped = { "\u767B録フォルダ\U0030FC" }
quoted = { "\"登録フォルダー\"" }
nested = { { "登録フォルダー" } }
variable = { $n }
selected = { $n ->
    [one] 登録フォルダー
   *[other] 登録フォルダーたち
}
-term = 登録フォルダー
"#;
        let texts = texts_in_source("<collect_text の検査用>", SOURCE);
        let got = |key: &str| {
            texts
                .get(key)
                .unwrap_or_else(|| panic!("{key} を読めていない: {:?}", texts.keys()))
                .as_str()
        };

        assert_eq!(got("plain"), "登録フォルダー");
        assert_eq!(
            got("literal"),
            "登録フォルダー",
            "文字列リテラルも表示される"
        );
        // `\uHHHH` と `\UHHHHHH` の両方。戻さないと誤表記を素通しする。
        assert_eq!(got("escaped"), "登録フォルダー", "エスケープを戻していない");
        assert_eq!(got("quoted"), "\"登録フォルダー\"", "`\\\"` を戻していない");
        assert_eq!(
            got("nested"),
            "登録フォルダー",
            "入れ子の placeable を辿れていない"
        );
        assert_eq!(got("-term"), "登録フォルダー");
        // 変数の値は実行時に決まるので、カタログ側には文言が無い。
        assert_eq!(got("variable"), "");
        // バリアントはどれも表示され得るので全部拾い、改行で区切る。
        assert_eq!(got("selected"), "\n登録フォルダー\n登録フォルダーたち");
    }

    /// ja カタログの表示文字列が [`JA_TERMS`] の表記で統一されていること。
    #[test]
    fn ja_catalog_uses_consistent_terminology() {
        let texts = message_texts("ja");
        assert!(
            !texts.is_empty(),
            "ja カタログから 1 件もメッセージを読めなかった"
        );

        let mut violations = Vec::new();
        for (canonical, prefix) in JA_TERMS {
            let mut occurrences = 0usize;
            for (key, text) in &texts {
                let (found, wrong) = term_usage(text, canonical, prefix);
                occurrences += found;
                for _ in 0..wrong {
                    violations.push(format!("  {key} = {text}"));
                }
            }
            // 用語がカタログから消えると違反 0 件で緑になる。空回りはここで落とす。
            assert!(
                occurrences > 0,
                "`{prefix}` が ja カタログに 1 件も無い。用語を変えたなら JA_TERMS も追随させる"
            );
        }
        assert!(
            violations.is_empty(),
            "ja カタログの用語がゆれている。JA_TERMS の表記へ揃える:\n{}",
            violations.join("\n")
        );
    }

    /// [`JA_DOC_TERMS`] の語が ja カタログの表示文字列に 1 件も無いこと（#1637）。
    ///
    /// 表を 2 つに分けた根拠そのものを固定する。**この語が画面に出るようになったらここが
    /// 赤になり、[`JA_TERMS`] へ移す契機になる**——移さないままだと、カタログ側は誰も
    /// 見ていないので画面と文書が割れても気付けない（#1595 / #1598 が実際に踏んだ形）。
    ///
    /// 誤形・正形のどちらでも落とす。「プロバイダー」が表示文字列として現れた場合、
    /// 表記は正しくても分類が古くなっている。
    #[test]
    fn ja_doc_terms_are_absent_from_the_catalog() {
        let texts = message_texts("ja");
        assert!(
            !texts.is_empty(),
            "ja カタログから 1 件もメッセージを読めなかった"
        );

        let mut found = Vec::new();
        for (canonical, prefix) in JA_DOC_TERMS {
            for (key, text) in &texts {
                // 正形も誤形も接頭辞で拾える（正形は誤形で始まる）。
                if text.contains(prefix) {
                    found.push(format!("  {key} = {text}（`{canonical}`）"));
                }
            }
        }
        assert!(
            found.is_empty(),
            "JA_DOC_TERMS の語が ja カタログの表示文字列に現れた。画面に出るようになったなら\n\
             JA_TERMS へ移すこと（カタログ検査の対象になる）:\n{}",
            found.join("\n")
        );
    }

    /// 2 つの用語表が同じ語を二重に持たないこと（#1637）。
    ///
    /// 重複すると Markdown 検査が同じ違反を 2 回報告するだけでなく、**カタログ側で縛るべき
    /// 語を「文書だけ」の表へ書いてしまった取り違えが静かに通る**。
    #[test]
    fn the_two_term_tables_are_disjoint() {
        for (_, doc_prefix) in JA_DOC_TERMS {
            for (_, ui_prefix) in JA_TERMS {
                assert_ne!(
                    doc_prefix, ui_prefix,
                    "`{doc_prefix}` が JA_TERMS と JA_DOC_TERMS の両方にある"
                );
            }
        }
    }

    /// アクセスキーを持たないことが正しい `menu-*`。
    ///
    /// **選べない項目だけ**が載る。`menu-tags-empty` は「タグがありません」のプレースホルダーで、
    /// 無効項目として並ぶ（`add_disabled_item`）ため打鍵で選ばれることがない。実行できる項目を
    /// ここへ足すと、その項目のアクセスキーが黙って消せるようになる。
    const MENU_KEYS_WITHOUT_ACCESS_KEY: &[&str] = &["menu-tags-empty"];

    /// [`menu_access_key::of`] が**末尾の表記だけ**を読むこと（#1666）。
    ///
    /// この読み手が緩むと、下のメニュー検査 3 本と `components::menu` の重複検査が同じぶんだけ
    /// 緩む（緩んだ形の文言を足しても違反 0 件で通る）。形ごとにここで固定する。
    #[test]
    fn access_keys_are_read_only_from_the_end_of_the_label() {
        use super::menu_access_key::of;
        assert_eq!(of("ネットワーク(&N)"), Some('N'));
        assert_eq!(of("Network(&N)"), Some('N'));
        // 省略記号は表記の外側。`...` と `…` の両方がカタログにある。
        assert_eq!(of("ファイルの分割(&S)..."), Some('S'));
        assert_eq!(of("書庫の文字コードを指定(&Z)…"), Some('Z'));
        // 数字も割り当ててある（`menu-s3-connect` ほか）。
        assert_eq!(of("Group by Name(&1)"), Some('1'));
        // インライン形式は「表記が無い」と読む。これが #1666 で画面から消えていた形。
        assert_eq!(of("&Network"), None);
        assert_eq!(of("Open in File E&xplorer"), None);
        // 括弧が語の一部の文言。`(&` を含むかで測ると通ってしまう（起票時に実在した）。
        assert_eq!(of("OneDrive (&Personal) Login"), None);
        // 末尾に表記があっても、ほかに `&` が残っているものは通さない。
        assert_eq!(of("Ta&gs(&G)"), None);
        assert_eq!(of("アクセスキー無し"), None);
        assert_eq!(of("末尾が閉じていない(&N"), None);
        assert_eq!(of(""), None);
    }

    /// すべてのロケールの `menu-*` が末尾 `(&X)` のアクセスキー表記を持つこと（#1666）。
    ///
    /// 形式で**画面上の見え方が変わる**のが理由。`(&N)` は `&` が消えて `(N)` が文字として
    /// 残るので常時見えるが、インライン `&` は下線頼みになり、メニューバーは Alt を押すまで、
    /// 自前描画のポップアップ（`LABEL_TEXT_FLAGS` が `DT_HIDEPREFIX` 固定）に至っては
    /// **一切**下線を出さない。起票時の en は 24 件がインライン形式で、英語のポップアップでは
    /// アクセスキーの手がかりが画面上に皆無だった。
    #[test]
    fn menu_labels_carry_a_trailing_access_key() {
        let labels_by_locale = super::menu_access_key::labels_by_locale();
        assert!(
            labels_by_locale.len() >= 2,
            "突き合わせるロケールが足りない: {:?}",
            labels_by_locale.keys().collect::<Vec<_>>()
        );

        let mut violations = Vec::new();
        for (locale, labels) in &labels_by_locale {
            // 空回り防止。キーの命名を変えたならこの下限も一緒に直す。
            assert!(
                labels.len() >= 90,
                "{locale} カタログの `menu-*` が {} 件しかない",
                labels.len()
            );
            for (key, label) in labels {
                if MENU_KEYS_WITHOUT_ACCESS_KEY.contains(&key.as_str()) {
                    assert!(
                        !label.contains('&'),
                        "  {locale}/{key} = {label}（許可リストにあるのにアクセスキーがある）"
                    );
                    continue;
                }
                if super::menu_access_key::of(label).is_none() {
                    violations.push(format!("  {locale}/{key} = {label}"));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "メニュー文言は末尾 `(&X)` の形にすること（インライン `&` は画面に出ない）:\n{}",
            violations.join("\n")
        );
    }

    /// 同じキーのアクセスキーがロケール間で一致すること（#1666）。
    ///
    /// 割り当てが割れていると、言語を切り替えただけで同じ操作の打鍵が変わる。起票時は
    /// `menu-cloud-manage` が ja だけ `(&M)` を持ち en は無し、ログアウト 5 件は ja がサービスの
    /// 頭文字・en が `Lo&gout` の `G` と、**有無と文字の両方**が食い違っていた。
    #[test]
    fn menu_access_keys_agree_across_locales() {
        let labels_by_locale = super::menu_access_key::labels_by_locale();
        let reference = labels_by_locale
            .get(REFERENCE_LOCALE)
            .unwrap_or_else(|| panic!("基準ロケール {REFERENCE_LOCALE} の `menu-*` が読めない"));

        let mut violations = Vec::new();
        for (locale, labels) in &labels_by_locale {
            if locale == REFERENCE_LOCALE {
                continue;
            }
            for (key, label) in labels {
                // キー集合そのものの食い違いは `all_locales_have_identical_message_keys` が見る。
                let Some(reference_label) = reference.get(key) else {
                    continue;
                };
                if super::menu_access_key::of(reference_label) != super::menu_access_key::of(label)
                {
                    violations.push(format!(
                        "  {key}: {REFERENCE_LOCALE} = {reference_label} / {locale} = {label}"
                    ));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "アクセスキーがロケール間で食い違っている:\n{}",
            violations.join("\n")
        );
    }

    /// ログインとログアウトが同じアクセスキーを持つこと（#1666）。
    ///
    /// この 2 つは**メニューの同じ位置に差し替わる**（認証状態を見て `WM_INITMENUPOPUP` が
    /// 入れ替える）。文字が違うと、同じ場所を同じキーで押せるかどうかが接続状態で変わる。
    /// メニューバーのレイアウト（`MENUBAR`）にはログイン側しか載らないため、重複検査も
    /// **ここが揃っていることを前提に**ログイン側だけを見ている。
    #[test]
    fn login_and_logout_share_their_access_key() {
        let labels_by_locale = super::menu_access_key::labels_by_locale();
        let mut pairs = 0usize;
        let mut violations = Vec::new();
        for (locale, labels) in &labels_by_locale {
            for (key, login) in labels {
                let Some(stem) = key.strip_suffix("-login") else {
                    continue;
                };
                let logout_key = format!("{stem}-logout");
                let Some(logout) = labels.get(&logout_key) else {
                    violations.push(format!("  {locale}/{key} に対応する {logout_key} が無い"));
                    continue;
                };
                pairs += 1;
                if super::menu_access_key::of(login) != super::menu_access_key::of(logout) {
                    violations.push(format!("  {locale}: {login} / {logout}"));
                }
            }
        }
        // 空回り防止。クラウド 5 系統ぶんがロケールごとに並ぶ。
        assert!(pairs >= 10, "ログイン/ログアウトの対が {pairs} 組しかない");
        assert!(
            violations.is_empty(),
            "同じ位置に差し替わる項目のアクセスキーが揃っていない:\n{}",
            violations.join("\n")
        );
    }

    /// `AppError` の payload へ差し込む詳細文（`error-detail-*`、#1652）が基準ロケールで
    /// **訳されている**こと。
    ///
    /// `tests/error_message_i18n_test.rs` はコード側に日本語リテラルを置かせないが、キーを
    /// 足すついでに **en の値へ日本語をそのまま写す**のは止められない。それをやると payload を
    /// カタログへ移した意味が消え、#1652 の現象（en ロケールで日本語が出る）がそのまま戻る。
    ///
    /// 対象を `error-detail-*` に絞るのは、en カタログ全体には**意図した日本語**があるため
    /// （`settings-migemo-description` の「決算資料.xlsx」は、ローマ字入力で日本語ファイル名が
    /// 引けるという説明そのもの）。全体へ広げると allowlist が要り、除外は検出漏れ側へ倒れる。
    #[test]
    fn error_detail_messages_are_translated_in_the_reference_locale() {
        let texts = message_texts(REFERENCE_LOCALE);
        let details: Vec<(&String, &String)> = texts
            .iter()
            .filter(|(key, _)| key.starts_with("error-detail-"))
            .collect();
        // 空回り防止。キーの命名を変えたなら、この下限も一緒に直す。
        assert!(
            details.len() >= 20,
            "{REFERENCE_LOCALE} カタログの `error-detail-*` が {} 件しかない。\
             命名を変えたならこの検査も追随させる",
            details.len()
        );
        let untranslated: Vec<String> = details
            .iter()
            .filter(|(_, text)| contains_japanese(text))
            .map(|(key, text)| format!("  {key} = {text}"))
            .collect();
        assert!(
            untranslated.is_empty(),
            "{REFERENCE_LOCALE} カタログの `error-detail-*` に日本語が残っている。\
             payload をカタログへ移した意味が消える:\n{}",
            untranslated.join("\n")
        );
    }

    /// カタログの表示文字列に出る製品名が [`APP_NAME`] と綴りまで一致すること（#1658）。
    ///
    /// 製品名は固有名詞なので変数にせず値へ直書きする規約（`ipc-forward-failed-message` /
    /// `settings-transfer-*` など 12 か所）。**書けるということは間違って書けるということ**で、
    /// #1658 の OAuth 完了ページは実際に f が小文字で書かれていた。カタログの値は全部が
    /// 表示文字列なので、ここは例外なく [`APP_NAME`] と一致してよい。
    ///
    /// リポジトリ全体の綴りは `tests/product_name_test.rs` が別に固定している（#1662）。
    /// あちらは実行ファイル名やクレート名の小文字・環境変数名の大文字も正当と認めるため、
    /// **「表示文字列は [`APP_NAME`] ちょうど」という強い規約はここでしか測れない**。
    #[test]
    fn the_catalog_spells_the_product_name_the_same_way_everywhere() {
        let mut occurrences = 0usize;
        let mut wrong = Vec::new();
        for locale in locales() {
            for (key, text) in message_texts(&locale) {
                for (at, found) in spellings_of(&text, APP_NAME) {
                    occurrences += 1;
                    if found != APP_NAME {
                        wrong.push(format!("  {locale}: {key} = {text}（{at} 文字目 {found}）"));
                    }
                }
            }
        }
        // 用語がカタログから消えると違反 0 件で緑になる。空回りはここで落とす。
        assert!(
            occurrences > 0,
            "カタログの表示文字列に製品名が 1 件も無い。検査が空回りしている"
        );
        assert!(
            wrong.is_empty(),
            "カタログの製品名が `{APP_NAME}` と一致しない:\n{}",
            wrong.join("\n")
        );
    }

    /// [`contains_japanese`] が画面に出る字種を拾えること。
    #[test]
    fn contains_japanese_covers_the_scripts_that_reach_the_screen() {
        for text in [
            "ひらがな",
            "カタカナ",
            "漢字",
            "（）", // 全角括弧
            "ｶﾀｶﾅ", // 半角カタカナ
            "、",   // 読点
        ] {
            assert!(
                contains_japanese(text),
                "{text:?} を日本語と判定できていない"
            );
        }
        for text in ["Not signed in", "SMB error (Win32=53)", "", "C:\\Users\\x"] {
            assert!(
                !contains_japanese(text),
                "{text:?} を誤って日本語と判定した"
            );
        }
    }

    #[test]
    fn catalogs_parse_without_syntax_errors() {
        let files = embedded_catalogs();
        assert!(!files.is_empty(), "埋め込まれた ftl が 1 件も無い");
        for (_, path) in files {
            let source = read_source(&path);
            let resource = parse_source(&path, &source);
            let junk: Vec<&str> = resource
                .body
                .iter()
                .filter_map(|entry| match entry {
                    ast::Entry::Junk { content } => Some(*content),
                    _ => None,
                })
                .collect();
            assert!(junk.is_empty(), "{path}: 解釈できない断片がある: {junk:?}");
        }
    }

    #[test]
    fn catalogs_have_no_duplicate_message_ids() {
        for locale in locales() {
            let duplicates = catalog_for(&locale).duplicates;
            assert!(
                duplicates.is_empty(),
                "{locale}: ID が重複している（先の定義が残り、後の定義は黙って捨てられる）: {duplicates:?}"
            );
        }
    }

    #[test]
    fn all_locales_have_identical_message_keys() {
        let reference = catalog_for(REFERENCE_LOCALE).entries;
        assert!(
            !reference.is_empty(),
            "基準ロケール {REFERENCE_LOCALE} のカタログが空"
        );
        for locale in comparison_locales() {
            let target = catalog_for(&locale).entries;
            let missing: Vec<&String> = reference
                .keys()
                .filter(|key| !target.contains_key(*key))
                .collect();
            let extra: Vec<&String> = target
                .keys()
                .filter(|key| !reference.contains_key(*key))
                .collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{locale} と {REFERENCE_LOCALE} でキーが一致しない\n  {locale} に不足: {missing:#?}\n  {locale} にのみ存在: {extra:#?}"
            );
        }
    }

    /// サービス名を差し込まなければならないメッセージ（キー, 必須変数）。
    ///
    /// `auth-dialog-*` は元々 SharePoint 固定の文言で、どのクラウドのログインでも
    /// 「SharePoint ログイン / Microsoft のログイン画面」と出ていた（#1515）。
    const SERVICE_DEPENDENT_MESSAGES: &[(&str, &str)] = &[
        ("auth-dialog-title", "service"),
        ("auth-dialog-description", "service"),
    ];

    /// [`SERVICE_DEPENDENT_MESSAGES`] が全ロケールで変数を参照し続けていることを検証する。
    ///
    /// [`shared_messages_have_identical_variables`] は「ロケール間で一致」しか見ないため、
    /// 全ロケールを揃って固定文言へ戻す退行は拾えない。
    #[test]
    fn service_dependent_messages_reference_their_variable() {
        for locale in locales() {
            let entries = catalog_for(&locale).entries;
            for (key, variable) in SERVICE_DEPENDENT_MESSAGES {
                let variables = entries
                    .get(*key)
                    .unwrap_or_else(|| panic!("{locale}: {key} が無い"));
                assert!(
                    variables.contains(*variable),
                    "{locale}: {key} が {{${variable}}} を参照していない（サービス名が固定文言に戻っている）: {variables:?}"
                );
            }
        }
    }

    #[test]
    fn shared_messages_have_identical_variables() {
        let reference = catalog_for(REFERENCE_LOCALE).entries;
        assert!(
            !reference.is_empty(),
            "基準ロケール {REFERENCE_LOCALE} のカタログが空"
        );
        for locale in comparison_locales() {
            let target = catalog_for(&locale).entries;
            let mut mismatches = Vec::new();
            for (key, expected) in &reference {
                if let Some(actual) = target.get(key)
                    && actual != expected
                {
                    mismatches.push(format!(
                        "{key}: {REFERENCE_LOCALE}={expected:?} / {locale}={actual:?}"
                    ));
                }
            }
            assert!(
                mismatches.is_empty(),
                "{locale} と {REFERENCE_LOCALE} で参照する変数が一致しない\n{}",
                mismatches.join("\n")
            );
        }
    }
}
