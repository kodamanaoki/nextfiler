//! Shared processing that converts a wildcard pattern (`*` / `?` / `[...]`) into a regular
//! expression.
//!
//! Shared by the search mode of batch rename (#936), the file mask of the instant filter (#859) and
//! the search term (#2217), keeping the way wildcards are read single across the whole app (because
//! users would be confused if the same `img[0-9]?.txt` meant different things in rename and in the
//! filter).

/// Converts a wildcard pattern into a regular expression and returns `(regular expression, number
/// of wildcards)`.
///
/// - `*` → `(.*)`, `?` → `(.)`: made into captures so that the replacement side can refer to
///   positions. A use that only judges a match (the filter) need not use the captures and may ignore
///   the count.
/// - `[...]` → a character class (non-capturing). A leading `!` / `^` negates. When there is no
///   closing `]`, and when the content does not hold up as a regex character class (a reversed range
///   such as `[9-0]`), the `[` is treated as a literal (rather than leaving the user stuck on an
///   error, it falls back to a plain literal search).
/// - Any other character is made literal with [`regex::escape`].
/// - The whole is anchored with `^...$` to make it a **whole-string match against the target**. With
///   a partial match, `*` would also match the empty string and add an extra replacement at the
///   end, giving counterintuitive results.
pub fn wildcard_to_regex(pattern: &str) -> (String, usize) {
    let mut out = String::from("^");
    let mut groups = 0usize;
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                out.push_str("(.*)");
                groups += 1;
                i += 1;
            }
            '?' => {
                out.push_str("(.)");
                groups += 1;
                i += 1;
            }
            '[' => match parse_char_class(&chars, i) {
                Some((class, next)) => {
                    out.push_str(&class);
                    i = next;
                }
                None => {
                    out.push_str(&regex::escape("["));
                    i += 1;
                }
            },
            c => {
                out.push_str(&regex::escape(&c.to_string()));
                i += 1;
            }
        }
    }
    out.push('$');
    (out, groups)
}

/// When `chars[start]` is `[`, converts everything up to the matching `]` into a regex character
/// class and returns `(the converted result, the next position to read)`. `None` when it is not
/// closed and when the converted result does not hold up as a regular expression (the caller falls
/// back to treating `[` as a literal).
///
/// Inside a class, `*` / `?` mean the characters themselves, not wildcards (the glob convention).
/// `\`, `^` and `]` are escaped because they have meaning on the regex side.
///
/// The content passes straight through, so a **reversed range** such as `[9-0]` fails to compile as
/// a regular expression. To avoid showing a user who knows only wildcards an internal regex term
/// like `invalid character class range`, it is trial-compiled here and rejected, aligning it with
/// the same literal treatment as an unclosed `[`. The pattern is always short and compiling itself
/// is light, so running it for every input is fine.
fn parse_char_class(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start + 1;
    let mut negated = false;
    if matches!(chars.get(i), Some('!') | Some('^')) {
        negated = true;
        i += 1;
    }
    let body_start = i;
    // A leading `]` is treated as a character (the glob convention).
    if chars.get(i) == Some(&']') {
        i += 1;
    }
    while i < chars.len() && chars[i] != ']' {
        i += 1;
    }
    if i >= chars.len() {
        return None; // not closed
    }
    let mut class = String::from("[");
    if negated {
        class.push('^');
    }
    for &c in &chars[body_start..i] {
        match c {
            '\\' | '^' | ']' | '[' => {
                class.push('\\');
                class.push(c);
            }
            other => class.push(other),
        }
    }
    class.push(']');
    // If the character class cannot be compiled on its own, this `[` cannot be used as a class.
    if regex::Regex::new(&class).is_err() {
        return None;
    }
    Some((class, i + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the pattern and checks whether it matches `input` (the number of captures is ignored).
    fn matches(pattern: &str, input: &str) -> bool {
        let (re, _) = wildcard_to_regex(pattern);
        regex::Regex::new(&re).unwrap().is_match(input)
    }

    #[test]
    fn star_matches_any_run_including_empty() {
        assert!(matches("*.txt", "a.txt"));
        assert!(matches("*.txt", ".txt"));
        assert!(!matches("*.txt", "a.txt.bak"));
    }

    #[test]
    fn question_matches_exactly_one_char() {
        assert!(matches("?.txt", "a.txt"));
        assert!(!matches("?.txt", "ab.txt"));
        assert!(!matches("?.txt", ".txt"));
    }

    #[test]
    fn pattern_is_anchored_to_whole_input() {
        assert!(matches("img", "img"));
        assert!(!matches("img", "img2"));
        assert!(!matches("img", "myimg"));
    }

    #[test]
    fn char_class_and_negation_are_honored() {
        assert!(matches("img[0-9].txt", "img3.txt"));
        assert!(!matches("img[0-9].txt", "imgx.txt"));
        assert!(matches("img[!0-9].txt", "imgx.txt"));
        assert!(!matches("img[!0-9].txt", "img3.txt"));
    }

    #[test]
    fn unclosed_class_is_literal() {
        assert!(matches("a[b", "a[b"));
        assert!(!matches("a[b", "ab"));
    }

    #[test]
    fn invalid_class_range_falls_back_to_literal() {
        assert!(matches("img[9-0].txt", "img[9-0].txt"));
        assert!(!matches("img[9-0].txt", "img5.txt"));
    }

    #[test]
    fn regex_metacharacters_are_escaped() {
        assert!(matches("a.b", "a.b"));
        assert!(!matches("a.b", "axb"));
        assert!(matches("(x)+", "(x)+"));
    }

    #[test]
    fn group_count_follows_wildcard_occurrences() {
        assert_eq!(wildcard_to_regex("plain").1, 0);
        assert_eq!(wildcard_to_regex("*_*").1, 2);
        assert_eq!(wildcard_to_regex("?*?").1, 3);
        // A character class is not made into a capture.
        assert_eq!(wildcard_to_regex("[0-9]*").1, 1);
    }
}
