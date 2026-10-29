//! Argument template of user-defined external commands (launcher) (#867).
//!
//! Launches an external tool that the user registered in the settings, passing the selected files
//! as arguments (equivalent to the "external command" of Daina Filer and the `B` launcher of
//! AFxW). This module owns **how the template is read** only; substituting the actual values and
//! starting the process is done by
//! [`user_command_launch`](crate::infrastructure::user_command_launch).
//!
//! The split exists because the values to substitute are Windows paths (an `OsStr`, which is not
//! necessarily valid UTF-16), and the command line has to be assembled as UTF-16 without going
//! through a `String` (#877). Interpreting the template itself is string manipulation, so it lives
//! here, where it can be verified with a table.
//!
//! # Macros
//!
//! A spelling that starts with `$` marks a substitution position. `$$` is a literal `$`. An unknown
//! spelling (such as `$Z`) is passed through as a literal without substitution — a `$` can appear
//! in the options of an external tool, and making it an error would mean "you cannot write a
//! spelling that NextFiler does not know".
//!
//! `%NAME%` is an environment variable reference (#1537). Expansion applies to **the literal parts
//! of the template only** and is not applied to values substituted by a macro — so that paths
//! containing `%` in a file name are not broken. `NAME` is a non-empty string that contains no `%`,
//! no whitespace and no `$`; a `%` that does not satisfy this (`100%`, `50% off`) is passed through
//! as a literal. An undefined variable comes out as `%NAME%` unchanged.
//!
//! # Exposure in context menus (#1440)
//!
//! Each registration holds, as a [`ContextMenuScope`], which context menus it is shown in. This
//! module owns **the vocabulary of scopes and how the settings strings are read** only; the actual
//! listing is done by the side that builds the menus.

/// Generates the spelling of each macro, the key of its description, and whether it is
/// multi-valued from **one place**.
///
/// If the list ([`CommandMacro::ALL`]) and the spellings were written separately, adding a macro
/// and updating only one of them would still pass type checking. Adding one line here makes the
/// parser, the macro legend of the settings dialog and the documentation check test all follow.
macro_rules! command_macros {
    ($( $variant:ident => $spelling:literal, $desc_key:literal, $multi:literal, $per_item:literal, $doc:literal );* $(;)?) => {
        /// A macro that can be written in the argument template.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum CommandMacro {
            $( #[doc = $doc] $variant, )*
        }

        impl CommandMacro {
            /// All macros (in declaration order). The legend of the settings dialog is also listed
            /// in this order.
            pub const ALL: &'static [CommandMacro] = &[ $( CommandMacro::$variant, )* ];

            /// The spelling written in the template (including the `$`).
            pub const fn spelling(self) -> &'static str {
                match self { $( CommandMacro::$variant => $spelling, )* }
            }

            /// The i18n key used for the description of the meaning (`user-command-macro-*`).
            ///
            /// The domain does not look up i18n (the dependency direction of the layers), so all it
            /// holds is the key string. The actual resolution is done by the display side (the
            /// legend of the settings dialog).
            pub const fn description_key(self) -> &'static str {
                match self { $( CommandMacro::$variant => $desc_key, )* }
            }

            /// Whether one expansion spreads into **multiple values** (the list of checked items).
            ///
            /// Where only a single value can be accepted, such as the working directory, it is
            /// unusable only **when it actually spreads into two or more** (#2395). In the cases
            /// that fall to one value (when one or fewer items are checked; each round of `$MF`
            /// under `per_item`; a tree origin too) it is a legitimate single path, so the check is
            /// done on the number of values, not on this attribute
            /// (`user_command_launch::working_dir_conflict`).
            pub const fn is_multi_valued(self) -> bool {
                match self { $( CommandMacro::$variant => $multi, )* }
            }

            /// Whether this macro points at **an item of the list** (#1345). Macros that point at a
            /// place (a folder) are false.
            ///
            /// This decides whether `per_item` (a registration that launches once per checked item)
            /// actually iterates. Even if a registration that uses no item-pointing macro is
            /// launched N times, every launch is unrelated to the item, and the result is just N
            /// identical processes side by side.
            ///
            /// This is a separate axis from [`is_multi_valued`](Self::is_multi_valued). `$MF` is
            /// "spreads into multiple values" and "points at an item", `$F` is "a single value" and
            /// "points at an item", and `$D` is neither. If one is used as a paraphrase of the
            /// other, it drifts silently in the form that only the registration that writes `$MF`
            /// does not iterate (or the registration with only `$D` iterates).
            pub const fn is_per_item(self) -> bool {
                match self { $( CommandMacro::$variant => $per_item, )* }
            }
        }
    };
}

command_macros! {
    FullPath  => "$F",  "user-command-macro-full-path",  false, true,  "Full path of the cursor item.";
    Name      => "$N",  "user-command-macro-name",       false, true,  "Name of the cursor item (including the extension).";
    Dir       => "$D",  "user-command-macro-dir",        false, false, "Current folder of the active pane.";
    Marked    => "$MF", "user-command-macro-marked",     true,  true,  "All checked items (the cursor item if none is checked).";
    OtherPane => "$O",  "user-command-macro-other-pane", false, false, "Current folder of the opposite pane.";
    // The item, input and app location of the opposite pane all make per_item false. per_item
    // iterates only over the checked items of the active pane, and these values stay fixed even
    // when iterating.
    OtherFullPath => "$OF", "user-command-macro-other-full-path", false, false, "Full path of the cursor item of the opposite pane (#1537).";
    OtherName => "$OC", "user-command-macro-other-name", false, false, "Name of the cursor item of the opposite pane (including the extension, #1537).";
    OtherStem => "$OX", "user-command-macro-other-stem", false, false, "Name of the cursor item of the opposite pane without the extension (#1537).";
    OtherMarked => "$MO", "user-command-macro-other-marked", true, false, "All checked items of the opposite pane (the cursor item if none is checked, #1537).";
    Input => "$I", "user-command-macro-input", false, false, "String asked for in the input dialog at run time (#1537).";
    AppDir => "$~", "user-command-macro-app-dir", false, false, "Folder that contains the NextFiler executable (#1537).";
}

impl CommandMacro {
    /// Whether this macro's value does not come from the selection state and is **asked of the
    /// user right before launch** (#1537).
    ///
    /// The value does not exist before asking, so it has to be excluded from the availability
    /// check "is there a value" (`has_value`). Otherwise a registration with only `$I` would
    /// always be unlaunchable.
    pub const fn is_prompted(self) -> bool {
        matches!(self, CommandMacro::Input)
    }
}

/// Generates the scopes of the context menus from **one place** (#1440).
///
/// It is a macro for the same reason as the macro (`command_macros!`). The spelling written in the
/// settings, the checkboxes of the settings dialog and the documentation check follow just by
/// adding one line here. If they were written separately, there would be a scope that "can be
/// written in the settings but cannot be chosen in the dialog".
macro_rules! context_menu_scopes {
    ($( $variant:ident => $key:literal, $label_key:literal, $doc:literal );* $(;)?) => {
        /// A context menu in which user commands can be shown (#1440).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ContextMenuScope {
            $( #[doc = $doc] $variant, )*
        }

        impl ContextMenuScope {
            /// All scopes (in declaration order). The checkboxes of the settings dialog are also
            /// listed in this order.
            pub const ALL: &'static [ContextMenuScope] = &[ $( ContextMenuScope::$variant, )* ];

            /// The spelling written in the settings (`context_menus`).
            pub const fn config_key(self) -> &'static str {
                match self { $( ContextMenuScope::$variant => $key, )* }
            }

            /// The i18n key shown on the checkbox of the settings dialog (`user-command-scope-*`).
            ///
            /// The domain does not look up i18n (the dependency direction of the layers), so all it
            /// holds is the key string.
            pub const fn label_key(self) -> &'static str {
                match self { $( ContextMenuScope::$variant => $label_key, )* }
            }

            /// Looks up the scope from the spelling in the settings. Case and surrounding
            /// whitespace are ignored.
            pub fn from_config_key(value: &str) -> Option<ContextMenuScope> {
                let value = value.trim();
                ContextMenuScope::ALL
                    .iter()
                    .copied()
                    .find(|scope| value.eq_ignore_ascii_case(scope.config_key()))
            }
        }
    };
}

context_menu_scopes! {
    Item       => "item",       "user-command-scope-item",       "Menu shown when right-clicking an **item** of the list.";
    Background => "background", "user-command-scope-background", "Menu shown when right-clicking the **blank area** of the list.";
    Tree       => "tree",       "user-command-scope-tree",       "Menu shown when right-clicking the folder **tree** (#1735). The target of the macros is the selected node, not the list.";
    Tab        => "tab",        "user-command-scope-tab",        "Menu shown when right-clicking a **tab** (#1734). The target of the macros is the folder of the tab that was clicked, which is not necessarily the active tab.";
}

/// Reads a sequence of spellings written in the settings as a set of scopes (in declaration order,
/// without duplicates) (#1440).
///
/// **Unknown spellings are dropped silently.** If the type of the setting were
/// `Vec<ContextMenuScope>` and serde decided, a single misspelling would make the parse of the
/// whole `config.toml` fail, and the settings that fell back to the default would overwrite the
/// original at the next save (#1446). Losing one place to expose a command is far lighter than
/// losing the entire settings. The checkboxes of the settings dialog are the route that spares
/// users from memorizing the spellings.
pub fn parse_context_menus(values: &[String]) -> Vec<ContextMenuScope> {
    ContextMenuScope::ALL
        .iter()
        .copied()
        .filter(|scope| {
            values
                .iter()
                .any(|value| ContextMenuScope::from_config_key(value) == Some(*scope))
        })
        .collect()
}

/// One element of the result of reading an argument template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// A string emitted as is (the form after `$$` is folded into `$`).
    Literal(String),
    /// A position where a value is substituted.
    Macro(CommandMacro),
    /// An environment variable reference `%NAME%` (#1537). NAME is a non-empty string that does not
    /// contain `%`.
    ///
    /// Whether it is defined is not judged here. The infrastructure resolves it, and if it is
    /// undefined `%NAME%` is emitted unchanged.
    Env(String),
}

/// Cuts the environment variable name out of the string right after a `%` (the `NAME` of
/// `%NAME%`).
///
/// Everything up to the paired `%` is the NAME candidate. If there is no pair, or it is empty or
/// contains whitespace, it is not regarded as an environment variable (the caller makes only the
/// leading `%` a literal and rescans from the next `%`, so as to pick up PATH in `50% %PATH%`). A
/// name containing `$` is not regarded as an environment variable either, so that `$F` in `%$F%`
/// is not swallowed as a NAME.
fn env_name(after_percent: &str) -> Option<&str> {
    after_percent
        .find('%')
        .map(|end| &after_percent[..end])
        .filter(|name| {
            !name.is_empty() && !name.contains(char::is_whitespace) && !name.contains('$')
        })
}

/// Cuts out only `%NAME%` (`$` is not interpreted). Used to apply environment variable expansion
/// to a string that has no macros, such as the executable field. The cutting rule is the same as
/// [`parse_template`].
pub fn parse_env_only(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut literal = String::new();
    let mut rest = text;

    while let Some(at) = rest.find('%') {
        literal.push_str(&rest[..at]);
        let after_percent = &rest[at + 1..];
        match env_name(after_percent) {
            Some(name) => {
                if !literal.is_empty() {
                    tokens.push(Token::Literal(std::mem::take(&mut literal)));
                }
                tokens.push(Token::Env(name.to_string()));
                rest = &after_percent[name.len() + 1..];
            }
            None => {
                literal.push('%');
                rest = after_percent;
            }
        }
    }

    literal.push_str(rest);
    if !literal.is_empty() {
        tokens.push(Token::Literal(literal));
    }
    tokens
}

/// Decomposes an argument template into a sequence of tokens.
///
/// `%NAME%` is cut out as an environment variable reference ([`Token::Env`]).
/// Macro matching **prefers the longer spelling**. As with `$O` and `$OF` / `$OC` / `$OX` (#1537),
/// there are spellings where one is a prefix of another, and settling on the shorter one would
/// split `$OF` into `$O` + `F` (in practice the rule that rejects a match when an identifier
/// continues right after it also applies, so if either one breaks the other still protects; the
/// same reason as [`ArchiveFormat::matched_extension`]).
///
/// Spellings are case-insensitive. A registration is written by hand by the user, and when `$f` is
/// typed, substituting as intended is less surprising than silently passing it to the external
/// tool as a literal.
///
/// [`ArchiveFormat::matched_extension`]: crate::domain::archive_format::ArchiveFormat::matched_extension
pub fn parse_template(template: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut literal = String::new();
    let mut rest = template;

    while let Some(at) = rest.find(['$', '%']) {
        literal.push_str(&rest[..at]);
        let after = &rest[at..];

        if let Some(after_percent) = after.strip_prefix('%') {
            let name = env_name(after_percent);
            match name {
                Some(name) => {
                    if !literal.is_empty() {
                        tokens.push(Token::Literal(std::mem::take(&mut literal)));
                    }
                    tokens.push(Token::Env(name.to_string()));
                    rest = &after_percent[name.len() + 1..];
                }
                None => {
                    literal.push('%');
                    rest = after_percent;
                }
            }
            continue;
        }

        if let Some(escaped) = after.strip_prefix("$$") {
            literal.push('$');
            rest = escaped;
            continue;
        }

        match matched_macro(after) {
            Some((command_macro, matched_len)) => {
                if !literal.is_empty() {
                    tokens.push(Token::Literal(std::mem::take(&mut literal)));
                }
                tokens.push(Token::Macro(command_macro));
                rest = &after[matched_len..];
            }
            None => {
                // An unknown spelling is a literal. Advance by just the one `$` character and
                // continue scanning.
                literal.push('$');
                rest = &after[1..];
            }
        }
    }

    literal.push_str(rest);
    if !literal.is_empty() {
        tokens.push(Token::Literal(literal));
    }
    tokens
}

/// The macro that matches the head of `text`, and the byte length of its spelling.
///
/// **It is not regarded as a match if an identifier continues right after the spelling (an ASCII
/// alphanumeric or `_`)** (PR #1286 review P2). If it settled on the prefix alone, `$FOO`, which
/// should be a literal, would split into `$F` + `OO`, and `-D$FOO` would silently turn into a
/// different argument that contains the selected path (the external tool would run on an
/// unintended target). Conversely, a run like `$D$N` or a separator like `$F.txt` is expanded as
/// before, because neither `$` nor `.` continues an identifier.
fn matched_macro(text: &str) -> Option<(CommandMacro, usize)> {
    CommandMacro::ALL
        .iter()
        .copied()
        .filter_map(|command_macro| {
            let spelling = command_macro.spelling();
            let head = text.get(..spelling.len())?;
            if !head.eq_ignore_ascii_case(spelling) {
                return None;
            }
            let continues = text[spelling.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            (!continues).then_some((command_macro, spelling.len()))
        })
        .max_by_key(|(_, len)| *len)
}

/// The macros that a token sequence uses (in declaration order, without duplicates).
///
/// Used to check before launch "whether that value exists right now". The absence of the value of
/// a macro that is not used is no obstacle (a command with only `$D` can run even without a cursor
/// row).
pub fn macros_used(tokens: &[Token]) -> Vec<CommandMacro> {
    CommandMacro::ALL
        .iter()
        .copied()
        .filter(|command_macro| {
            tokens
                .iter()
                .any(|token| matches!(token, Token::Macro(m) if m == command_macro))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(text: &str) -> Token {
        Token::Literal(text.to_string())
    }

    /// Pins down how templates are read in one table (#867).
    ///
    /// The boundary between literals and macros, the escape of `$$` and the handling of unknown
    /// spellings show up, whichever one breaks, only in the form of "the arguments passed to the
    /// external tool silently change" (the launch itself succeeds).
    #[test]
    fn templates_split_into_literals_and_macros() {
        // (description, template, expected token sequence)
        let cases: Vec<(&str, &str, Vec<Token>)> = vec![
            ("an empty template is empty", "", vec![]),
            (
                "a macro only",
                "$F",
                vec![Token::Macro(CommandMacro::FullPath)],
            ),
            ("a literal only", "--diff", vec![literal("--diff")]),
            (
                "a combination of an option and a macro",
                "-n $F",
                vec![literal("-n "), Token::Macro(CommandMacro::FullPath)],
            ),
            (
                "consecutive macros are still split",
                "$D$N",
                vec![
                    Token::Macro(CommandMacro::Dir),
                    Token::Macro(CommandMacro::Name),
                ],
            ),
            (
                "a multi-valued macro is also one token",
                "$MF",
                vec![Token::Macro(CommandMacro::Marked)],
            ),
            (
                "$OF is the full path in the opposite pane",
                "$OF",
                vec![Token::Macro(CommandMacro::OtherFullPath)],
            ),
            (
                "lowercase is matched too",
                "$oc",
                vec![Token::Macro(CommandMacro::OtherName)],
            ),
            (
                "$OX is the name without the extension in the opposite pane",
                "$OX",
                vec![Token::Macro(CommandMacro::OtherStem)],
            ),
            (
                "$MO is the checked items of the opposite pane",
                "$MO",
                vec![Token::Macro(CommandMacro::OtherMarked)],
            ),
            ("$I: input", "$I", vec![Token::Macro(CommandMacro::Input)]),
            (
                "$~ is the folder of the app",
                "$~",
                vec![Token::Macro(CommandMacro::AppDir)],
            ),
            (
                "a literal after $~ continues",
                "$~\\tools",
                vec![Token::Macro(CommandMacro::AppDir), literal("\\tools")],
            ),
            (
                "if whitespace follows $O right after it, it stops at $O",
                "$O F",
                vec![Token::Macro(CommandMacro::OtherPane), literal(" F")],
            ),
            ("$OFX is an unknown word", "$OFX", vec![literal("$OFX")]),
            ("$IN is an unknown word", "$IN", vec![literal("$IN")]),
            (
                "an environment variable reference",
                "%PATH%",
                vec![Token::Env("PATH".to_string())],
            ),
            (
                "literals before and after an environment variable",
                "a%X%b",
                vec![literal("a"), Token::Env("X".to_string()), literal("b")],
            ),
            (
                "a name with whitespace is not an environment variable; rescan from the next %",
                "50% %PATH%",
                vec![literal("50% "), Token::Env("PATH".to_string())],
            ),
            ("%% is a literal (empty NAME)", "%%", vec![literal("%%")]),
            ("an unpaired % is a literal", "100%", vec![literal("100%")]),
            (
                "a % right after a macro does not continue an identifier",
                "$F%X%",
                vec![
                    Token::Macro(CommandMacro::FullPath),
                    Token::Env("X".to_string()),
                ],
            ),
            (
                "a name with parentheses is picked up too",
                "%ProgramFiles(x86)%",
                vec![Token::Env("ProgramFiles(x86)".to_string())],
            ),
            (
                "a name containing $ is not an environment variable; the macro stays alive",
                "%$F%",
                vec![
                    literal("%"),
                    Token::Macro(CommandMacro::FullPath),
                    literal("%"),
                ],
            ),
            (
                "an environment variable after $$ stays alive",
                "$$%X%",
                vec![literal("$"), Token::Env("X".to_string())],
            ),
            ("$$ folds into one $ character", "$$F", vec![literal("$F")]),
            (
                "a macro right after $$ stays alive",
                "$$ $F",
                vec![literal("$ "), Token::Macro(CommandMacro::FullPath)],
            ),
            (
                "an unknown spelling is passed through as a literal",
                "-D$JAVA_HOME",
                vec![literal("-D$JAVA_HOME")],
            ),
            // An unknown word that **starts with** the spelling of a known macro (PR #1286 review
            // P2). If it settled on the prefix alone, it would split into `$F` + `OO`, and
            // `-D$FOO` would turn into a different argument containing the selected path.
            (
                "an unknown word starting with a known macro is a literal as a whole",
                "$FOO",
                vec![literal("$FOO")],
            ),
            ("$FILE is the same", "-D$FILE", vec![literal("-D$FILE")]),
            ("$DIR is the same", "$DIR", vec![literal("$DIR")]),
            (
                "a longer spelling continues the same way",
                "$MFX",
                vec![literal("$MFX")],
            ),
            ("digits make an unknown word", "$F1", vec![literal("$F1")]),
            ("`_` continues a name", "$D_TMP", vec![literal("$D_TMP")]),
            (
                "a macro after an unknown word stays alive",
                "$FOO $D",
                vec![literal("$FOO "), Token::Macro(CommandMacro::Dir)],
            ),
            (
                "expands when a non-identifier character follows (appending an extension)",
                "$F.bak",
                vec![Token::Macro(CommandMacro::FullPath), literal(".bak")],
            ),
            (
                "expands when Japanese follows",
                "$F を開く",
                vec![Token::Macro(CommandMacro::FullPath), literal(" を開く")],
            ),
            (
                "a bare $ at the end is also a literal",
                "a$",
                vec![literal("a$")],
            ),
            (
                "a lowercase spelling is the same macro",
                "$f",
                vec![Token::Macro(CommandMacro::FullPath)],
            ),
            (
                "literals are concatenated into one token",
                "a$$b$F",
                vec![literal("a$b"), Token::Macro(CommandMacro::FullPath)],
            ),
        ];

        for (desc, template, expected) in cases {
            assert_eq!(parse_template(template), expected, "{desc}");
        }
    }

    /// Boundaries are not broken even by a template that contains multibyte characters.
    ///
    /// Because the position of `$` is handled in bytes, when Japanese comes right before it
    /// `&rest[..dollar]` could split a character boundary (a split panics, so it shows up as a
    /// failure rather than a silent error).
    #[test]
    fn multibyte_literals_survive() {
        assert_eq!(
            parse_template("説明 $F を開く"),
            vec![
                literal("説明 "),
                Token::Macro(CommandMacro::FullPath),
                literal(" を開く"),
            ]
        );
    }

    /// The longer one wins even when spellings overlap as prefixes (`$OF` does not split into `$O`
    /// + `F`, #1537).
    ///
    /// The spelling of each macro is checked not by "whether it is a prefix of any other" but by
    /// **whether it can actually be looked up by the longest match**.
    #[test]
    fn the_longest_spelling_wins() {
        for command_macro in CommandMacro::ALL {
            let matched = matched_macro(command_macro.spelling());
            assert_eq!(
                matched.map(|(m, _)| m),
                Some(*command_macro),
                "{} should be looked up as itself",
                command_macro.spelling()
            );
        }
    }

    /// Spellings are unique and always start with `$`.
    #[test]
    fn spellings_are_unique_and_prefixed() {
        let mut seen: Vec<&str> = Vec::new();
        for command_macro in CommandMacro::ALL {
            let spelling = command_macro.spelling();
            assert!(spelling.starts_with('$'), "{spelling} should start with $");
            assert!(
                !seen.contains(&spelling),
                "the spelling {spelling} is duplicated"
            );
            seen.push(spelling);
        }
    }

    // ===== Scopes of the context menus (#1440) =====

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    /// Reads the spellings in the settings as scopes (#1440).
    ///
    /// **Unset or an empty array means "show nowhere"** — the meaning of this default is that a
    /// conventional registration (a settings file that does not write `context_menus`) does not
    /// appear in a context menu on its own.
    #[test]
    fn context_menu_keys_map_to_scopes() {
        use ContextMenuScope::{Background, Item, Tab, Tree};

        // (description, spellings written in the settings, expected scopes)
        let cases: Vec<(&str, Vec<String>, Vec<ContextMenuScope>)> = vec![
            ("an empty array shows nowhere", keys(&[]), vec![]),
            ("item only", keys(&["item"]), vec![Item]),
            ("background only", keys(&["background"]), vec![Background]),
            ("tree only", keys(&["tree"]), vec![Tree]),
            ("tab only", keys(&["tab"]), vec![Tab]),
            (
                "both",
                keys(&["item", "background"]),
                vec![Item, Background],
            ),
            // The order is **declaration order**, not the written order. The listing order does
            // not fluctuate with how the settings are written.
            (
                "declaration order regardless of the written order",
                keys(&["tab", "tree", "background", "item"]),
                vec![Item, Background, Tree, Tab],
            ),
            ("duplicates are folded", keys(&["item", "item"]), vec![Item]),
            // Settings are accepted by hand-writing, so variation in spelling is absorbed.
            (
                "case is ignored",
                keys(&["Item", "BACKGROUND", "Tree", "TAB"]),
                vec![Item, Background, Tree, Tab],
            ),
            ("whitespace is trimmed", keys(&["  item  "]), vec![Item]),
            // Drop only the unknown spelling and keep the rest. If the whole parse fell here, the
            // settings would fall back to the default entirely and the next save would erase the
            // original (#1446). **Choose a spelling that exists nowhere right now** — the `"tab"`
            // that used to be placed here became known in #1734 (if an unknown example silently
            // becomes known, this row stops measuring "drop the unknown"). The present example is
            // the plural of the known `"tab"`, and as long as the spelling convention is singular
            // it cannot become a key. It also measures **whether the matching has loosened into
            // prefix matching or fuzzy matching**.
            ("an unknown spelling is dropped", keys(&["tabs"]), vec![]),
            (
                "the rest stays alive even when an unknown one is mixed in",
                keys(&["tabs", "item", "tree"]),
                vec![Item, Tree],
            ),
            ("empty string is dropped", keys(&["", "item"]), vec![Item]),
        ];

        for (desc, values, expected) in cases {
            assert_eq!(parse_context_menus(&values), expected, "{desc}");
        }
    }

    /// Spellings are unique and follow the word-form convention (lowercase letters and hyphens).
    ///
    /// Prevents a spelling that is hard to write in TOML (whitespace, uppercase) from slipping in
    /// when a scope is added.
    #[test]
    fn scope_keys_are_unique_and_well_formed() {
        let mut seen: Vec<&str> = Vec::new();
        for scope in ContextMenuScope::ALL {
            let key = scope.config_key();
            assert!(
                !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{key} should be written with lowercase letters, digits and hyphens"
            );
            assert!(!seen.contains(&key), "the spelling {key} is duplicated");
            seen.push(key);
            // It can be looked up by its own spelling (the round trip of `from_config_key` and
            // `config_key`).
            assert_eq!(ContextMenuScope::from_config_key(key), Some(*scope));
        }
    }

    /// Returns only the macros in use, in declaration order (duplicates are folded).
    #[test]
    fn macros_used_lists_each_macro_once_in_declaration_order() {
        let tokens = parse_template("$O $F $F $D");
        assert_eq!(
            macros_used(&tokens),
            vec![
                CommandMacro::FullPath,
                CommandMacro::Dir,
                CommandMacro::OtherPane,
            ]
        );
        assert!(macros_used(&parse_template("--all")).is_empty());
    }

    /// Pins down the classification of "macros that point at an item" by naming every macro
    /// (#1345).
    ///
    /// This value decides whether `per_item` iterates, so a mistake shows symptoms in both
    /// directions — making `$MF` false gives "launches only once even though `per_item` is
    /// written", and making `$D` true gives "a registration that just passes a folder is launched
    /// N times". Both launch successfully, so in the running app they cannot be told apart from
    /// "maybe that is the spec".
    ///
    /// It also pins down that this is **not a paraphrase of `is_multi_valued`** (`$F` is a single
    /// value but points at an item, and `$MF` is true for both). If one is substituted for the
    /// other, a registration that writes only `$F` silently stops iterating.
    #[test]
    fn per_item_macros_are_the_ones_that_point_at_a_list_item() {
        // (macro, whether it points at an item, whether it spreads into multiple values)
        let cases = [
            (CommandMacro::FullPath, true, false),
            (CommandMacro::Name, true, false),
            (CommandMacro::Dir, false, false),
            (CommandMacro::Marked, true, true),
            (CommandMacro::OtherPane, false, false),
            (CommandMacro::OtherFullPath, false, false),
            (CommandMacro::OtherName, false, false),
            (CommandMacro::OtherStem, false, false),
            (CommandMacro::OtherMarked, false, true),
            (CommandMacro::Input, false, false),
            (CommandMacro::AppDir, false, false),
        ];
        assert_eq!(
            cases.len(),
            CommandMacro::ALL.len(),
            "when a macro is added, add it to this table too"
        );

        for (command_macro, per_item, multi) in cases {
            assert_eq!(
                command_macro.is_per_item(),
                per_item,
                "is_per_item of {}",
                command_macro.spelling()
            );
            assert_eq!(
                command_macro.is_multi_valued(),
                multi,
                "is_multi_valued of {}",
                command_macro.spelling()
            );
        }
    }

    /// `parse_env_only`, for the executable field, makes **the same cuts** as `parse_template` for
    /// input that contains no `$` (#1537). The judgment for one `%` shares `env_name`, but the way
    /// tokens are accumulated exists in two places, so the agreement of the two is pinned here.
    #[test]
    fn env_only_parsing_matches_the_template_parser_without_dollars() {
        for text in [
            "",
            "plain",
            "%X%",
            "a%X%b",
            "50% %PATH%",
            "%%",
            "%%PATH%",
            "100%",
            "%ProgramFiles(x86)%\\x.exe",
            "%A%%B%",
            "% X %",
        ] {
            assert_eq!(parse_env_only(text), parse_template(text), "{text}");
        }
    }

    #[test]
    fn only_input_is_prompted() {
        for command_macro in CommandMacro::ALL {
            assert_eq!(
                command_macro.is_prompted(),
                *command_macro == CommandMacro::Input,
                "is_prompted of {}",
                command_macro.spelling()
            );
        }
    }
}
