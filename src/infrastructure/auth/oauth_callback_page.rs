//! The page returned to the user's browser on an OAuth callback (#1658, #1659).
//!
//! # Why a module
//!
//! Originally the HTML was written directly inside `login` of [`super::oauth_token_provider`], and
//! the display strings (3 sentences) were Japanese literals. `make_auth_service` hands a single
//! `OAuthTokenProvider` to 5 kinds (SharePoint / Personal OneDrive / Google Drive / Dropbox / Box),
//! so Japanese appeared even in the en locale on a route that **is always passed through whenever
//! an OAuth sign-in succeeds**. On top of that, only the `<title>` was in English
//! (`Authentication Complete`), so the locale was split within a single page.
//!
//! Gathering the responsibility of building the page here closes the boundary "wording is in the
//! catalog, markup is in Rust" within one file.
//!
//! # One page per outcome (#1659)
//!
//! When the issue was filed, **there was a page only on success**. When the authorization code
//! could not be extracted, the caller returned early with `return`, and the `stream` was dropped
//! without reaching `write_all`, so the browser received an empty response and showed something
//! like "This page isn't working". The typical case was the user declining on the consent screen,
//! and **a normal operation of the user's own will makes the browser look broken**.
//!
//! So the interpretation result of the callback is made into a single type, [`CallbackOutcome`],
//! and [`response_for`] returns a page **over its whole domain**. The `match` is exhaustive, so
//! adding an outcome does not compile until its page is written. The point is to eliminate "a
//! route that returns no answer" by the type; not leaving the caller room to bail out with `?` is
//! the responsibility of the [`super::oauth_token_provider`] side (its `interpret_callback` does
//! not return a `Result`).
//!
//! # Where the locale is taken from
//!
//! It is taken from **the app's setting language** (`fl!` = `i18n::LOADER`). The request's
//! `Accept-Language` is not looked at — this page appears as the continuation of the user pressing
//! "Sign in" in the app, so matching the language of the app's screens is more natural and does not
//! confuse even if the browser's language is different. `<html lang>` is also emitted from the
//! same source, so screen-reader output and display do not drift apart.
//!
//! **The locale is read in one snapshot** (`i18n::with_loader`). The details are written at
//! [`page_for`].
//!
//! # Catalog values are plain text
//!
//! The markup exists **only in this file**. The catalog side does not even have a `<br>`, and the
//! 2 sentences are split into separate keys. Values are inserted after going through
//! [`escape_html`], so the page does not break even if a translation contains `<` or `&` (a "do not
//! put them in" convention cannot be kept by machine, so the side that does not break is chosen).
//!
//! The `<title>` and the heading of the body look up **the same key**. With separate keys, if only
//! one of them were forgotten in translation the locale would be split within a single page — that
//! is the very cause of the issue, so it is eliminated by the structure.

use crate::infrastructure::i18n;

/// The result of interpreting the callback request.
///
/// **Both the choice of page and the app-side error kind come from this single type.** The
/// branching is gathered in one place so that when one is added the other is not forgotten. The
/// mapping to the app side is held by [`super::oauth_token_provider`] (the domain's error type is
/// not this module's concern).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackOutcome {
    /// The authorization code was received. `0` is the code itself.
    Success(String),
    /// The user declined or canceled on the consent screen (`error=access_denied`).
    ///
    /// **It is not a failure.** The wording of the page does not urge a retry either, and on the
    /// app side it becomes `AppError::AuthenticationCancelled` (`severity()` is `Notice`).
    Denied,
    /// The authorization code could not be obtained. `0` is a detail for developers (the
    /// `error_description` the service returned, or a URL parse error).
    ///
    /// **This detail is not shown on the page.** It is an untranslatable string of external origin,
    /// and showing it would not change the user's next move. The app side holds it as
    /// `AppError::AuthenticationError`, so the cause can be read in the app's notification (the same
    /// string is not shown twice, on the page and in the app).
    Failed(String),
}

/// The HTTP response (status line, headers, body) returned to the browser on receiving the
/// callback.
///
/// # Why `200 OK` for every outcome
///
/// What failed is the **authorization**, not HTTP. The request was accepted and a meaningful page
/// is returned. Even with a `4xx`, what the user sees is the same body, and only the branching
/// grows.
///
/// # Why the length is stated explicitly
///
/// For a response without `Content-Length`, the end of the body is determined only by **the
/// connection closing**. It does reach the browser in practice because the implementation lets go
/// of the connection right after writing the response, but it is a form in which the browser cannot
/// tell whether it was cut off midway or came all the way. The purpose of this page is "to always
/// show the user something", so no ambiguity is left. `Connection: close` conveys the reality of
/// this server, "it is over once one is received", as it is, and prevents the browser from waiting
/// in expectation of keep-alive.
pub fn response_for(outcome: &CallbackOutcome) -> String {
    let body = page_for(outcome);
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        // The byte length, not the character count. In a Japanese page one character is 3 bytes.
        len = body.len(),
    )
}

/// The relay page of the token (implicit) flow (pCloud, #2534).
///
/// The token flow returns the token in the URL **fragment** (`#access_token=…`). The browser does
/// not send the fragment to the server, so only a request without a query reaches the redirect
/// target (`/`). The JS of this page sends the fragment to `/cb` as the **body of a `POST`**, and
/// only with that second request does the token reach this side. The result page that `/cb`
/// returns is then written into this document.
///
/// # Why not a URL (#3219)
///
/// Originally the page navigated to `/cb?<fragment>` with `location.replace`. That kept the back
/// button away from the token, but the browser history records every URL navigated to, so a second
/// entry with the token in its query stayed in the history (and with history sync on, in the
/// browser account). No URL carries the token now: `fetch` does not navigate, and
/// `history.replaceState` rewrites the address bar to the bare `/`.
///
/// **The redirect URL itself still stays in the history.** pCloud navigates the browser to
/// `/#access_token=…`, and Edge and Chrome record that visit before any script runs —
/// `replaceState` changes the current entry but not the recorded visit (measured in #3219 with the
/// History database of both). A page cannot delete history, so this is a limit of the token flow,
/// which pCloud requires without a `client_secret`.
///
/// **No cookies are sent** (`credentials: 'omit'`). Cookies for `localhost` do not tell ports
/// apart, so another local development server's cookies would otherwise ride along and use up the
/// listener's request limit, which the headers and the body share.
///
/// **It carries no wording.** It is replaced by the next page before it is displayed, so there is
/// nothing to translate (the result page is emitted by [`response_for`] on the `/cb` side). When
/// the `POST` itself fails (the listener is gone, or something blocks the request), the page
/// shows the same `!` glyph as the failure page rather than staying blank; the app reports the
/// cause when its own deadline ends.
pub fn relay_response() -> String {
    const BODY: &str = "<!DOCTYPE html>\
        <html><head><meta charset=\"utf-8\">\
        <script>\
        var fragment = location.hash.slice(1);\
        history.replaceState(null, '', '/');\
        fetch('/cb', {method: 'POST', body: fragment, credentials: 'omit'})\
        .then(function (response) { return response.text(); })\
        .then(function (page) { document.open(); document.write(page); document.close(); })\
        .catch(function () { document.body.textContent = '!'; });\
        </script>\
        </head><body style=\"font-family: sans-serif; font-size: 4rem; color: #ef4444; text-align: center;\"></body></html>";
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {len}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         \r\n\
         {BODY}",
        len = BODY.len(),
    )
}

/// The response to a request that is not an authorization response (such as `/favicon.ico`, which
/// the browser fetches on its own).
///
/// The token flow's listener **keeps accepting connections until the authorization response
/// arrives**, so it returns something to these as well and closes (if it were dropped without a
/// reply, some browsers would retry and clog the listener).
pub fn not_found_response() -> String {
    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
}

/// The default language code to put in `<html lang>`.
///
/// It is emitted when i18n is not initialized. It is the same value as the `fallback_language` of
/// `i18n.toml`, but that one is only embedded into `fl!` at build time and cannot be read at run
/// time, so the two **happen to coincide as separate constants**. Leaving this empty would make an
/// invalid attribute `lang=""`, so something is always emitted.
const FALLBACK_LANG: &str = "en";

/// Resolves a catalog key by writing it only once.
///
/// `fl!` accepts only a literal ID and cannot be called when uninitialized (unit tests, a poisoned
/// lock). Written naively, the same key name would be lined up in both the `Some` and `None` arms,
/// and **if only one were fixed they would drift silently**. As a macro, the key is needed only
/// once.
///
/// `$loader` is expected to be the `Option<&FluentLanguageLoader>` that [`i18n::with_loader`]
/// passes. However many times it is expanded within the same guard, the snapshot being looked at is
/// one.
macro_rules! catalog_text {
    ($loader:expr, $key:literal) => {
        match $loader {
            Some(loader) => i18n_embed_fl::fl!(loader, $key),
            // Uninitialized. Emit the key as it is, like `fl!`.
            None => $key.to_string(),
        }
    };
}

/// The look of the page for each outcome.
///
/// **Outcomes are not told apart by color alone.** The glyph (`glyph`) changes too — so that
/// success and failure can still be told apart when the color is lost to high contrast, color
/// vision characteristics or monochrome printing (the same as the color policy of the app itself).
#[derive(Clone, Copy)]
struct Look {
    glyph: &'static str,
    color: &'static str,
    /// Whether to close the tab automatically.
    ///
    /// **It is not closed on the failure side.** The purpose of this page is to tell what happened,
    /// so it is pointless if it vanishes before being read. On success there is nothing to tell, so
    /// it may be closed.
    auto_close: bool,
}

impl Look {
    fn of(outcome: &CallbackOutcome) -> Self {
        match outcome {
            CallbackOutcome::Success(_) => Self {
                glyph: "✓",
                color: "#10b981",
                auto_close: true,
            },
            // Declining is the user's choice and not an abnormality, so it is not made red.
            CallbackOutcome::Denied => Self {
                glyph: "✕",
                color: "#6b7280",
                auto_close: false,
            },
            CallbackOutcome::Failed(_) => Self {
                glyph: "!",
                color: "#ef4444",
                auto_close: false,
            },
        }
    }
}

/// The HTML corresponding to the outcome.
///
/// **The loader is read only once** ([`i18n::with_loader`]). If `fl!` were called 3 times and
/// `current_language_code()` separately, the lock would be taken again 4 times, and if the user
/// switched the language in the settings dialog in between, **the wording and `lang` would
/// disagree within a single page** — this page is built on a worker thread that waits up to 120
/// seconds for the OAuth callback, so there is real room for a switch to slip in (pointed out in
/// the review of PR #1669). All four are emitted from the same snapshot.
fn page_for(outcome: &CallbackOutcome) -> String {
    i18n::with_loader(|loader| {
        let lang = loader
            .and_then(i18n::language_code)
            .unwrap_or_else(|| FALLBACK_LANG.to_string());
        let (title, message) = match outcome {
            CallbackOutcome::Success(_) => (
                catalog_text!(loader, "auth-callback-success-title"),
                catalog_text!(loader, "auth-callback-success-message"),
            ),
            CallbackOutcome::Denied => (
                catalog_text!(loader, "auth-callback-denied-title"),
                catalog_text!(loader, "auth-callback-denied-message"),
            ),
            CallbackOutcome::Failed(_) => (
                catalog_text!(loader, "auth-callback-failed-title"),
                catalog_text!(loader, "auth-callback-failed-message"),
            ),
        };
        // The same sentence for every outcome (the tab may be closed by hand).
        let hint = catalog_text!(loader, "auth-callback-close-hint");
        page(Look::of(outcome), &lang, &title, &message, &hint)
    })
}

/// The script that closes the tab automatically. It is inserted only when [`Look::auto_close`] is
/// true.
const AUTO_CLOSE_SCRIPT: &str =
    "<script>setTimeout(function() { window.close(); }, 1500);</script>";

/// Receives the wording and builds one page. **Do not put Japanese literals here**
/// (`tests/browser_page_i18n_test.rs` fails on it).
///
/// It is assumed that all four arguments **come from the same snapshot** ([`page_for`]).
fn page(look: Look, lang: &str, title: &str, message: &str, hint: &str) -> String {
    format!(
        "<!DOCTYPE html>\
        <html lang=\"{lang}\">\
        <head><meta charset=\"utf-8\"><title>{title}</title></head>\
        <body style=\"font-family: sans-serif; display: flex; align-items: center; justify-content: center; height: 100vh; margin: 0; background-color: #f3f4f6;\">\
            <div style=\"text-align: center; padding: 2.5rem; background: white; border-radius: 12px; box-shadow: 0 10px 15px -3px rgba(0,0,0,0.1); max-width: 400px; width: 90%;\">\
                <div style=\"color: {color}; font-size: 4rem; line-height: 1; margin-bottom: 1rem;\">{glyph}</div>\
                <h2 style=\"color: #111827; margin-bottom: 0.5rem;\">{title}</h2>\
                <p style=\"color: #4b5563; font-size: 1.1rem; line-height: 1.5;\">{message}<br>{hint}</p>\
                {script}\
            </div>\
        </body>\
        </html>",
        lang = escape_html(lang),
        title = escape_html(title),
        message = escape_html(message),
        hint = escape_html(hint),
        color = look.color,
        glyph = look.glyph,
        script = if look.auto_close {
            AUTO_CLOSE_SCRIPT
        } else {
            ""
        },
    )
}

/// Converts a value into a form that is safe as HTML text / an attribute value.
///
/// `s3_filesystem::xml` has an `escape_text` of the same shape, but that one is private, and sharing
/// it would bind the XML generation and the HTML generation of S3 to a single function. The choice
/// of entities also differs — the XML `&apos;` is an entity that HTML4 lacks and passes through
/// unchanged in old interpreters, so here the numeric reference (`&#39;`) is emitted.
fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All kinds of outcomes. **When a new outcome is added, add it here** (the
    /// `every_outcome_is_covered_here` below fails on a forgotten one).
    fn every_outcome() -> Vec<CallbackOutcome> {
        vec![
            CallbackOutcome::Success("the-code".to_string()),
            CallbackOutcome::Denied,
            CallbackOutcome::Failed("boom".to_string()),
        ]
    }

    /// [`every_outcome`] misses nothing.
    ///
    /// The contents of a `Vec` are not checked for exhaustiveness, so a `match` is interposed to
    /// have the type keep watch. Adding an outcome makes this `match` a compile error, and one
    /// cannot proceed until the list is fixed.
    #[test]
    fn every_outcome_is_covered_here() {
        let mut seen = [false; 3];
        for outcome in every_outcome() {
            let index = match outcome {
                CallbackOutcome::Success(_) => 0,
                CallbackOutcome::Denied => 1,
                CallbackOutcome::Failed(_) => 2,
            };
            seen[index] = true;
        }
        assert!(
            seen.iter().all(|&s| s),
            "every_outcome() does not list every kind: {seen:?}"
        );
    }

    /// **An answer is returned to the browser for every outcome** (the main point of #1659).
    ///
    /// When the issue was filed there was no page other than success, and the browser received an
    /// empty response. This only checks that "a page exists". That there is no route that exits
    /// with `?` without writing is checked by the socket-level tests on the `oauth_token_provider`
    /// side.
    #[test]
    fn every_outcome_answers_the_browser_with_a_page() {
        for outcome in every_outcome() {
            let response = response_for(&outcome);
            let (headers, body) = response
                .split_once("\r\n\r\n")
                .unwrap_or_else(|| panic!("{outcome:?}: no blank line between headers and body"));
            assert!(
                headers.starts_with("HTTP/1.1 200 OK\r\n"),
                "{outcome:?}: wrong status line: {headers:?}"
            );
            assert!(
                headers.contains("Content-Type: text/html; charset=utf-8"),
                "{outcome:?}: Content-Type is missing: {headers:?}"
            );
            assert!(
                body.starts_with("<!DOCTYPE html>") && body.ends_with("</html>"),
                "{outcome:?}: the body is not an HTML document:\n{body}"
            );
            // The length is counted in **bytes**. Counted in characters, only the Japanese page
            // would have its body cut off midway (1 character = 3 bytes) — a breakage that shows
            // up only in a locale, so it is pinned by machine.
            assert!(
                headers.contains(&format!("Content-Length: {}", body.len())),
                "{outcome:?}: Content-Length does not match the byte length of the body (body is {} bytes): {headers:?}",
                body.len()
            );
        }
    }

    /// The failure-side page **does not close before being read**.
    ///
    /// If the auto-close of the success page were reused as it is, the tab would vanish before
    /// telling what happened — and the very reason this page was added would be gone.
    #[test]
    fn only_the_success_page_closes_itself() {
        for outcome in every_outcome() {
            let closes = response_for(&outcome).contains("window.close()");
            let expected = matches!(outcome, CallbackOutcome::Success(_));
            assert_eq!(
                closes, expected,
                "{outcome:?}: auto-close differs from the expectation (only success closes)"
            );
        }
    }

    /// **The glyph differs** per outcome (not relying on color alone).
    #[test]
    fn the_outcomes_are_told_apart_by_shape_not_only_by_color() {
        let glyphs: Vec<&str> = every_outcome()
            .iter()
            .map(|outcome| Look::of(outcome).glyph)
            .collect();
        let mut unique = glyphs.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            glyphs.len(),
            "glyphs are duplicated (they cannot be told apart once the color is lost): {glyphs:?}"
        );
    }

    /// The failure detail (a string from the service) does not leak into the page.
    ///
    /// It is an untranslatable string of external origin, and showing it would not change the
    /// user's next move. The cause is held by the app-side notification as
    /// `AppError::AuthenticationError`.
    #[test]
    fn the_failure_detail_stays_out_of_the_page() {
        let detail = "AADSTS65004: user declined ...";
        let page = response_for(&CallbackOutcome::Failed(detail.to_string()));
        assert!(
            !page.contains("AADSTS65004"),
            "a detail from the service appears on the page:\n{page}"
        );
    }

    #[test]
    fn escape_html_neutralizes_markup_and_quotes() {
        assert_eq!(
            escape_html(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert_eq!(escape_html("plain text"), "plain text");
    }

    /// The page does not break even if a catalog value contains markup.
    ///
    /// Anyone can add a translation later, so it cannot be protected by a convention of "do not
    /// write `<` in a value".
    #[test]
    fn catalog_values_cannot_inject_markup() {
        let html = page(
            Look::of(&CallbackOutcome::Denied),
            "en",
            "<script>alert(1)</script>",
            "a & b",
            "\"quoted\"",
        );
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "a catalog value is inserted in a form that is interpreted as a tag: {html}"
        );
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("a &amp; b"));
        assert!(html.contains("&quot;quoted&quot;"));
    }

    /// The heading and the title come from the same wording (the locale does not split within a
    /// single page).
    #[test]
    fn the_title_and_the_heading_come_from_the_same_text() {
        let html = page(
            Look::of(&CallbackOutcome::Success(String::new())),
            "en",
            "Signed in",
            "back to the app",
            "safe to close",
        );
        assert!(html.contains("<title>Signed in</title>"));
        assert!(html.contains(">Signed in</h2>"));
    }

    /// `<html lang>` never becomes empty.
    ///
    /// **The i18n loader is not touched here.** `i18n::LOADER` is a single one for the whole process,
    /// so calling `init` / `change_language` would change the language that other tests in the same
    /// binary read from the side (the tests of `presentation::breadcrumb` depend on "the key is
    /// returned as it is when uninitialized"). The contents per locale are checked by
    /// `tests/auth_callback_page_locale_test.rs`, which runs in a dedicated process.
    #[test]
    fn the_lang_attribute_is_never_empty() {
        for outcome in every_outcome() {
            let html = page_for(&outcome);
            let lang = html
                .split_once("<html lang=\"")
                .unwrap_or_else(|| panic!("{outcome:?}: the lang attribute is missing"))
                .1
                .split_once('"')
                .unwrap_or_else(|| panic!("{outcome:?}: the lang attribute is not closed"))
                .0;
            assert!(
                !lang.is_empty(),
                "{outcome:?}: the lang attribute is empty:\n{html}"
            );
        }
    }
}
