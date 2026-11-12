//! Pins that the OAuth callback pages are drawn in **the locale at that moment** (#1658, #1659).
//!
//! # What this protects
//!
//! At filing, the page had Japanese written directly in its HTML, and even in the en locale it
//! showed `認証が完了しました`. Only `<title>` was in English, `Authentication Complete`, so
//! **the locale was split within a single page**.
//!
//! `tests/browser_page_i18n_test.rs` scans the source statically and checks that "the literals
//! that go to the browser have no Japanese", but its judgment is confined to a single literal, so
//! splitting the markup and the wording into separate literals slips through. This one looks at
//! **the page actually drawn**, so it does not depend on how it is assembled.
//!
//! There are 3 pages, one per outcome (success, denied, failed; #1659). **All 3 are checked under
//! the same conditions** — "success is polished while failure is sloppy" was exactly the reason
//! #1659 was filed, so the check is not shaped to look at only one of them.
//!
//! # Why this is a separate test file
//!
//! There is **one i18n loader for the whole process** (`i18n::LOADER`), and this test switches it
//! with `change_language`. Running in parallel with other tests in the same binary would change the
//! language they read from under them. Integration tests run as separate processes per file, so
//! this one file is given to itself to isolate it (the same reason and the same shape as
//! `tests/error_locale_deferral_test.rs`, with only one test).

use nextfiler::infrastructure::auth::oauth_callback_page::{CallbackOutcome, response_for};
use nextfiler::infrastructure::i18n::{self, APP_NAME, contains_japanese};

/// One outcome and its heading in en, ja, zh-CN, de, ko, es, pt-BR and fr.
type Case = (
    CallbackOutcome,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

/// The outcomes, and the wording that should appear in the heading in each locale.
///
/// **The wording itself is written out** as a vacuity guard. `fl!` returns the key as it is when
/// the loader is uninitialized, so "en has no Japanese" alone would pass even if the catalog could
/// not be drawn from.
fn cases() -> Vec<Case> {
    vec![
        (
            CallbackOutcome::Success("the-code".to_string()),
            "Authentication complete",
            "認証が完了しました",
            "身份验证完成",
            "Authentifizierung abgeschlossen",
            "인증 완료",
            "Autenticación completada",
            "Autenticação concluída",
            "Authentification terminée",
        ),
        (
            CallbackOutcome::Denied,
            "Authentication canceled",
            "認証をキャンセルしました",
            "身份验证已取消",
            "Authentifizierung abgebrochen",
            "인증이 취소됨",
            "Autenticación cancelada",
            "Autenticação cancelada",
            "Authentification annulée",
        ),
        (
            CallbackOutcome::Failed("boom".to_string()),
            "Authentication could not be completed",
            "認証を完了できませんでした",
            "无法完成身份验证",
            "Die Authentifizierung konnte nicht abgeschlossen werden",
            "인증을 완료할 수 없음",
            "No se pudo completar la autenticación",
            "Não foi possível concluir a autenticação",
            // The page escapes the apostrophe (`&#39;`).
            "L&#39;authentification n&#39;a pas pu être terminée",
        ),
    ]
}

#[test]
fn every_page_is_rendered_in_the_current_locale() {
    for (outcome, en_title, ja_title, zh_title, de_title, ko_title, es_title, pt_title, fr_title) in
        cases()
    {
        // --- en ---
        i18n::change_language(Some("en".to_string())).expect("switching to en should succeed");
        let en = response_for(&outcome);

        // The phenomenon at filing itself. Japanese showed even after switching to en.
        assert!(
            !contains_japanese(&en),
            "{outcome:?}: Japanese is left in the page of the en locale:\n{en}"
        );
        assert!(
            en.contains(en_title),
            "{outcome:?}: the en wording was not drawn from the catalog:\n{en}"
        );
        assert!(
            en.contains("It is safe to close this tab manually."),
            "{outcome:?}: the en hint was not drawn from the catalog:\n{en}"
        );
        assert!(
            en.contains("lang=\"en\""),
            "{outcome:?}: the lang attribute is not en"
        );

        // --- ja ---
        i18n::change_language(Some("ja".to_string())).expect("switching to ja should succeed");
        let ja = response_for(&outcome);

        assert!(
            ja.contains(ja_title),
            "{outcome:?}: the ja wording was not drawn from the catalog:\n{ja}"
        );
        assert!(
            ja.contains("このタブは手動で閉じても安全です。"),
            "{outcome:?}: the ja hint was not drawn from the catalog:\n{ja}"
        );
        assert!(
            ja.contains("lang=\"ja\""),
            "{outcome:?}: the lang attribute is not ja"
        );
        assert_ne!(
            en, ja,
            "{outcome:?}: the page did not change although the language was switched"
        );

        // --- zh-CN --- The first tag with a region: `<html lang>` carries all of it (#2600, #2958).
        i18n::change_language(Some("zh-CN".to_string()))
            .expect("switching to zh-CN should succeed");
        let zh = response_for(&outcome);

        assert!(
            zh.contains(zh_title),
            "{outcome:?}: the zh-CN wording was not drawn from the catalog:\n{zh}"
        );
        assert!(
            zh.contains("可以手动关闭此标签页。"),
            "{outcome:?}: the zh-CN hint was not drawn from the catalog:\n{zh}"
        );
        assert!(
            zh.contains("lang=\"zh-CN\""),
            "{outcome:?}: the lang attribute is not zh-CN"
        );

        // --- de ---
        i18n::change_language(Some("de".to_string())).expect("switching to de should succeed");
        let de = response_for(&outcome);

        assert!(
            de.contains(de_title),
            "{outcome:?}: the de wording was not drawn from the catalog:\n{de}"
        );
        assert!(
            de.contains("Sie können diese Registerkarte bedenkenlos manuell schließen."),
            "{outcome:?}: the de hint was not drawn from the catalog:\n{de}"
        );
        assert!(
            de.contains("lang=\"de\""),
            "{outcome:?}: the lang attribute is not de"
        );

        // --- ko ---
        i18n::change_language(Some("ko".to_string())).expect("switching to ko should succeed");
        let ko = response_for(&outcome);

        assert!(
            ko.contains(ko_title),
            "{outcome:?}: the ko wording was not drawn from the catalog:\n{ko}"
        );
        assert!(
            ko.contains("이 탭은 직접 닫아도 됩니다."),
            "{outcome:?}: the ko hint was not drawn from the catalog:\n{ko}"
        );
        assert!(
            ko.contains("lang=\"ko\""),
            "{outcome:?}: the lang attribute is not ko"
        );

        // --- es ---
        i18n::change_language(Some("es".to_string())).expect("switching to es should succeed");
        let es = response_for(&outcome);

        assert!(
            es.contains(es_title),
            "{outcome:?}: the es wording was not drawn from the catalog:\n{es}"
        );
        assert!(
            es.contains("Puede cerrar esta pestaña manualmente."),
            "{outcome:?}: the es hint was not drawn from the catalog:\n{es}"
        );
        assert!(
            es.contains("lang=\"es\""),
            "{outcome:?}: the lang attribute is not es"
        );

        // --- pt-BR ---
        i18n::change_language(Some("pt-BR".to_string()))
            .expect("switching to pt-BR should succeed");
        let pt = response_for(&outcome);

        assert!(
            pt.contains(pt_title),
            "{outcome:?}: the pt-BR wording was not drawn from the catalog:\n{pt}"
        );
        assert!(
            pt.contains("Você pode fechar esta guia manualmente."),
            "{outcome:?}: the pt-BR hint was not drawn from the catalog:\n{pt}"
        );
        assert!(
            pt.contains("lang=\"pt-BR\""),
            "{outcome:?}: the lang attribute is not pt-BR"
        );

        // --- fr ---
        i18n::change_language(Some("fr".to_string())).expect("switching to fr should succeed");
        let fr = response_for(&outcome);

        assert!(
            fr.contains(fr_title),
            "{outcome:?}: the fr wording was not drawn from the catalog:\n{fr}"
        );
        assert!(
            fr.contains("Vous pouvez fermer cet onglet manuellement."),
            "{outcome:?}: the fr hint was not drawn from the catalog:\n{fr}"
        );
        assert!(
            fr.contains("lang=\"fr\""),
            "{outcome:?}: the lang attribute is not fr"
        );

        // `<title>` and the heading come from the same key. Translated separately, forgetting to
        // translate only one of them splits the locale within a single page (the cause of the
        // filing).
        for (locale, page) in [
            ("en", &en),
            ("ja", &ja),
            ("zh-CN", &zh),
            ("de", &de),
            ("ko", &ko),
            ("es", &es),
            ("pt-BR", &pt),
            ("fr", &fr),
        ] {
            let title = between(page, "<title>", "</title>");
            let heading = heading(page);
            assert_eq!(
                title, heading,
                "{outcome:?} / {locale}: the wording of <title> and the heading differ"
            );
            assert!(
                !title.is_empty(),
                "{outcome:?} / {locale}: <title> is empty"
            );
        }

        // The application name matches the spelling of `APP_NAME` (at filing the f was written in
        // lower case).
        for (locale, page) in [
            ("en", &en),
            ("ja", &ja),
            ("zh-CN", &zh),
            ("de", &de),
            ("ko", &ko),
            ("es", &es),
            ("pt-BR", &pt),
            ("fr", &fr),
        ] {
            assert!(
                page.contains(APP_NAME),
                "{outcome:?} / {locale}: the product name {APP_NAME} does not appear in the page:\n{page}"
            );
        }

        // The declared length matches the byte length of the body. Counting by characters cuts
        // the body off midway (a Japanese character is 3 bytes). **Check this with the
        // translated text in place** — the unit test draws only key names because the loader is
        // uninitialized, so the amount of multibyte text is orders of magnitude smaller (by
        // measurement the mutation is caught by the glyphs ✓ / ✕ alone, but we do not lean on
        // that).
        for (locale, response) in [
            ("en", &en),
            ("ja", &ja),
            ("zh-CN", &zh),
            ("de", &de),
            ("ko", &ko),
            ("es", &es),
            ("pt-BR", &pt),
            ("fr", &fr),
        ] {
            let (headers, body) = response.split_once("\r\n\r\n").unwrap_or_else(|| {
                panic!("{outcome:?} / {locale}: the headers and the body are not separated")
            });
            let declared = headers
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap_or_else(|| panic!("{outcome:?} / {locale}: no Content-Length"));
            assert_eq!(
                declared
                    .parse::<usize>()
                    .expect("Content-Length should be a number"),
                body.len(),
                "{outcome:?} / {locale}: the declared length differs from the byte length of the body (is it counting characters?)"
            );
        }
    }

    // The 3 pages have **distinct headings**. Even if one key were mistaken for another, the checks
    // above would pass, because they only see "that wording is shown".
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
        "the headings per outcome are duplicated (a key was mistaken for another): {headings:?}"
    );

    the_snapshot_holds_still_while_the_page_is_built();
}

/// **The locale snapshot is not swapped out** while the page is being built (the review finding
/// of PR #1669).
///
/// If the 3 wordings and `<html lang>` are drawn separately, a page with en and ja mixed appears
/// at the very moment `change_language` slips in between. This page is built on a worker thread
/// that waits up to 120 seconds for the OAuth callback, and the user can change the language in
/// the settings dialog while it waits, so it is not an armchair concern. `page_for` takes the
/// read guard only once with `i18n::with_loader` and produces all 4 from inside it.
///
/// # Why the race itself is not poked at
///
/// At first a test was written as "draw several hundred pages while switching the language on
/// another thread, and check that none is mixed". **It stayed green under mutation testing** —
/// `change_language` parses the catalog afresh every time, so each call takes milliseconds, while
/// the 4 reads take microseconds, and the probability that a switch lands exactly in that gap is
/// too low. Even running 40 switches, it stayed green all 3 times against the shape that was
/// pointed out (an implementation that reads in 4 separate steps). **A check that does not fail is
/// not put in place**, so the mechanism — "a swap does not complete while a guard is held" — is
/// pinned deterministically.
///
/// Note that **an implementation that lets go of the guard early inside `with_loader` cannot be
/// written** — what `f` receives is a reference pointing into the guard, so the borrow checker
/// does not allow it. So the guarantee that "the snapshot does not move" lies in the type, and
/// what this check pins is that **that entrance is actually being passed through**, and the
/// premise that a swap does not complete while the `RwLock` has a reader. The remaining shape of
/// regression is "stop using `with_loader` and call `fl!` directly 3 times", which is warned
/// against in the doc of `page_for` (not pinned by machine).
fn the_snapshot_holds_still_while_the_page_is_built() {
    let (switcher, finished_inside_the_snapshot) = i18n::with_loader(|loader| {
        assert!(loader.is_some(), "the loader should be initialized here");
        let switcher = std::thread::spawn(|| i18n::change_language(Some("ja".to_string())));
        // `change_language` builds the catalog and then waits for the write lock. Give it enough
        // time for the build to finish, then check that it has still not completed.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let finished = switcher.is_finished();
        (switcher, finished)
    });

    switcher
        .join()
        .expect("the switcher thread panicked")
        .expect("switching should succeed after the guard is released");

    assert!(
        !finished_inside_the_snapshot,
        "change_language got through while the snapshot was held.\n\
         The locale can be swapped midway through a page (en and ja get mixed within one page)"
    );
}
/// The contents of `<h2 …>`.
///
/// It counts from the `>` of the opening tag, so this does not turn red when the heading's style
/// changes (placing a copy of the attributes would make the test fail just by touching the
/// implementation's look).
fn heading(page: &str) -> &str {
    let inner = between(page, "<h2", "</h2>");
    inner
        .split_once('>')
        .unwrap_or_else(|| panic!("the opening tag of <h2 is not closed:\n{inner}"))
        .1
}

/// The first part of `page` that is sandwiched between `open` and `close`.
fn between<'a>(page: &'a str, open: &str, close: &str) -> &'a str {
    let rest = page
        .split_once(open)
        .unwrap_or_else(|| panic!("{open} not found:\n{page}"))
        .1;
    rest.split_once(close)
        .unwrap_or_else(|| panic!("{close} not found:\n{page}"))
        .0
}
