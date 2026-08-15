//! OAuth のコールバックのページが**その時点のロケール**で描かれることを固定する
//! （#1658・#1659）。
//!
//! # 何を守るか
//!
//! 起票時のページは HTML に日本語が直書きされていて、en ロケールでも
//! 「認証が完了しました」と出た。`<title>` だけが `Authentication Complete` と英語で、
//! **1 枚の中でロケールが割れて**いた。
//!
//! `tests/browser_page_i18n_test.rs` はソースを静的に走査して「ブラウザーへ渡るリテラルに
//! 日本語が無いこと」を見るが、判定がリテラル 1 個に閉じるので、マークアップと文言を別の
//! リテラルへ割れば素通りする。ここは**実際に描いたページ**を見るので、組み立て方に依らない。
//!
//! ページは結果ごとに 3 枚ある（成功・拒否・失敗。#1659）。**3 枚とも同じ条件で見る**——
//! 成功だけ整っていて失敗が雑、というのが #1659 の起票理由そのものなので、片方だけを
//! 見る形にはしない。
//!
//! # なぜ独立したテストファイルなのか
//!
//! i18n のローダーは**プロセス全体で 1 つ**（`i18n::LOADER`）で、ここでは `change_language` で
//! それを切り替える。同じバイナリ内の他のテストと並行に走ると、相手が読む言語を横から
//! 変えてしまう。結合テストはファイルごとに別プロセスなので、この 1 ファイルを専有させて
//! 隔離する（`tests/error_locale_deferral_test.rs` と同じ理由・同じ形で、テストは 1 本だけ）。

use nextfiler::infrastructure::auth::oauth_callback_page::{CallbackOutcome, response_for};
use nextfiler::infrastructure::i18n::{self, APP_NAME, contains_japanese};

/// 結果と、それぞれのロケールで見出しに出るはずの文言。
///
/// **文言そのものを書く**のは空回り防止のため。`fl!` はローダー未初期化ならキーをそのまま
/// 返すので、「en に日本語が無い」だけならカタログが引けていなくても通ってしまう。
fn cases() -> Vec<(CallbackOutcome, &'static str, &'static str)> {
    vec![
        (
            CallbackOutcome::Success("the-code".to_string()),
            "Authentication complete",
            "認証が完了しました",
        ),
        (
            CallbackOutcome::Denied,
            "Authentication cancelled",
            "認証をキャンセルしました",
        ),
        (
            CallbackOutcome::Failed("boom".to_string()),
            "Authentication could not be completed",
            "認証を完了できませんでした",
        ),
    ]
}

#[test]
fn every_page_is_rendered_in_the_current_locale() {
    for (outcome, en_title, ja_title) in cases() {
        // --- en ---
        i18n::change_language(Some("en".to_string())).expect("en へ切り替えられるはず");
        let en = response_for(&outcome);

        // 起票時の現象そのもの。en に切り替えても日本語が出ていた。
        assert!(
            !contains_japanese(&en),
            "{outcome:?}: en ロケールのページに日本語が残っている:\n{en}"
        );
        assert!(
            en.contains(en_title),
            "{outcome:?}: en の文言がカタログから引けていない:\n{en}"
        );
        assert!(
            en.contains("It is safe to close this tab manually."),
            "{outcome:?}: en の hint がカタログから引けていない:\n{en}"
        );
        assert!(
            en.contains("lang=\"en\""),
            "{outcome:?}: lang 属性が en になっていない"
        );

        // --- ja ---
        i18n::change_language(Some("ja".to_string())).expect("ja へ切り替えられるはず");
        let ja = response_for(&outcome);

        assert!(
            ja.contains(ja_title),
            "{outcome:?}: ja の文言がカタログから引けていない:\n{ja}"
        );
        assert!(
            ja.contains("このタブは手動で閉じても安全です。"),
            "{outcome:?}: ja の hint がカタログから引けていない:\n{ja}"
        );
        assert!(
            ja.contains("lang=\"ja\""),
            "{outcome:?}: lang 属性が ja になっていない"
        );
        assert_ne!(
            en, ja,
            "{outcome:?}: 言語を切り替えたのにページが変わっていない"
        );

        // `<title>` と見出しは同じキーから来る。別々に訳すと、片方だけ訳し忘れたときに
        // 1 枚の中でロケールが割れる（起票の原因）。
        for (locale, page) in [("en", &en), ("ja", &ja)] {
            let title = between(page, "<title>", "</title>");
            let heading = heading(page);
            assert_eq!(
                title, heading,
                "{outcome:?} / {locale}: <title> と見出しの文言が食い違っている"
            );
            assert!(!title.is_empty(), "{outcome:?} / {locale}: <title> が空");
        }

        // アプリ名は `APP_NAME` と綴りを揃える（起票時は `Nextfiler` と書かれていた）。
        for (locale, page) in [("en", &en), ("ja", &ja)] {
            assert!(
                page.contains(APP_NAME),
                "{outcome:?} / {locale}: ページに製品名 {APP_NAME} が出ていない:\n{page}"
            );
        }

        // 申告した長さが本文のバイト長と合っていること。文字数で数えると本文が途中で切れる
        // （日本語は 1 文字 3 バイト）。**ここは訳文が載った状態で見る**——単体テストは
        // ローダー未初期化でキー名しか描かないので、多バイトの量が桁違いに少ない
        // （実測では字形の ✓ / ✕ だけでも変異は捕まるが、それに寄りかからない）。
        for (locale, response) in [("en", &en), ("ja", &ja)] {
            let (headers, body) = response.split_once("\r\n\r\n").unwrap_or_else(|| {
                panic!("{outcome:?} / {locale}: ヘッダーと本文が分かれていない")
            });
            let declared = headers
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap_or_else(|| panic!("{outcome:?} / {locale}: Content-Length が無い"));
            assert_eq!(
                declared
                    .parse::<usize>()
                    .expect("Content-Length は数値のはず"),
                body.len(),
                "{outcome:?} / {locale}: 申告した長さが本文のバイト長と違う（文字数で数えていないか）"
            );
        }
    }

    // 3 枚が**別々の見出し**を持つこと。片方のキーをもう片方に取り違えても、上の検査は
    // 「その文言が出ている」ことしか見ないので通ってしまう。
    let headings: Vec<String> = cases()
        .iter()
        .map(|(outcome, ..)| heading(&response_for(outcome)).to_string())
        .collect();
    let mut unique = headings.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        headings.len(),
        "結果ごとの見出しが重複している（キーの取り違え）: {headings:?}"
    );

    the_snapshot_holds_still_while_the_page_is_built();
}

/// ページを組み立てている間、**ロケールのスナップショットが差し替わらない**こと
/// （PR #1669 のレビュー指摘）。
///
/// 文言 3 件と `<html lang>` を別々に引くと、その合間に `change_language` が入った瞬間だけ
/// en と ja が混ざったページが出る。このページは OAuth のコールバックを最大 120 秒待つ
/// ワーカースレッドで組み立てられ、利用者は待っている間に設定ダイアログで言語を変えられるので、
/// 机上の話ではない。`page_for` は `i18n::with_loader` で read guard を 1 回だけ取り、
/// 4 つともその中から出す。
///
/// # なぜ競合そのものを突かないのか
///
/// 最初は「別スレッドで言語を切り替えながら数百枚描き、混ざったものが無いこと」を書いた。
/// **それは変異検証で緑のままだった**——`change_language` はカタログを毎回構文解析するので
/// 1 回あたりミリ秒単位、対して 4 回の読み取りはマイクロ秒単位で、切り替えがちょうどその
/// 隙間に落ちる確率が低すぎる。切り替え 40 回ぶん回しても、指摘の形（4 回に分けて読む実装）で
/// 3 回とも緑だった。**落ちない検査は置かない**ので、機構のほう——「guard を持っている間は
/// 差し替えが完了しない」——を決定論的に固定する。
///
/// なお **`with_loader` の中で guard を先に手放す実装は書けない**——`f` が受け取るのは guard の
/// 中を指す参照なので、借用検査が通さない。したがって「スナップショットが動かない」ことの保証は
/// 型のほうにあり、この検査が押さえているのは**その入口を実際に通っている**ことと、
/// `RwLock` が読み手を持っている間は差し替えが完了しないという前提のほう。
/// 残る退行の形は「`with_loader` を使うのをやめて `fl!` を直接 3 回呼ぶ」で、そこは
/// `page_for` の doc で釘を刺してある（機械では押さえられていない）。
fn the_snapshot_holds_still_while_the_page_is_built() {
    let (switcher, finished_inside_the_snapshot) = i18n::with_loader(|loader| {
        assert!(loader.is_some(), "ここではローダーが初期化されているはず");
        let switcher = std::thread::spawn(|| i18n::change_language(Some("ja".to_string())));
        // `change_language` はカタログを組み立ててから write lock を待つ。組み立てが終わる
        // だけの時間を与えたうえで、まだ完了していないことを見る。
        std::thread::sleep(std::time::Duration::from_millis(200));
        let finished = switcher.is_finished();
        (switcher, finished)
    });

    switcher
        .join()
        .expect("切り替えスレッドが panic した")
        .expect("guard を手放した後は切り替えられるはず");

    assert!(
        !finished_inside_the_snapshot,
        "スナップショットを持っている間に change_language が通ってしまった。\n\
         ページの途中でロケールが差し替わりうる（1 枚の中で en と ja が混ざる）"
    );
}
/// `<h2 …>` の中身。
///
/// 開きタグの `>` から数えるので、見出しのスタイルを変えてもここは赤くならない
/// （属性の写しを置くと、実装の見た目を触っただけでテストが落ちる）。
fn heading(page: &str) -> &str {
    let inner = between(page, "<h2", "</h2>");
    inner
        .split_once('>')
        .unwrap_or_else(|| panic!("<h2 の開きタグが閉じていない:\n{inner}"))
        .1
}

/// `page` の中で `open` と `close` に挟まれた最初の部分。
fn between<'a>(page: &'a str, open: &str, close: &str) -> &'a str {
    let rest = page
        .split_once(open)
        .unwrap_or_else(|| panic!("{open} が見つからない:\n{page}"))
        .1;
    rest.split_once(close)
        .unwrap_or_else(|| panic!("{close} が見つからない:\n{page}"))
        .0
}
