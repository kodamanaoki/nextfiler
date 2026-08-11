//! ユーザー定義コマンドのエイリアス層（#1344）。
//!
//! `[[user_commands]]`（#867）の各登録に付けた英単語名（`alias`）を、内蔵コマンドと
//! **同じ語空間**へ載せる。パレット（`:`）の候補として第一級に並び、`[keybindings]` からも
//! 名指しできる。
//!
//! # 採否をここ 1 か所へ寄せる理由
//!
//! パレットとキー割当が別々に採否を判定すると、「パレットには出るのにキーからは動かない」
//! 「内蔵に負けたはずの語がキーからだけ効く」というずれが出る。どちらも [`resolve`] を通す。
//!
//! # 内蔵が勝つ
//!
//! 内蔵コマンドの語空間（コマンド名＋エイリアス、#1355 で全体一意）と衝突するエイリアスは
//! **採用しない**。逆にユーザー側を勝たせると `copy` や `delete` を黙って外部ツールへ
//! 差し替えられてしまい、破壊的操作の取り違えが診断できない。落とした語は
//! [`AliasConflict`] として返し、呼び出し側が `log::warn!` や設定ダイアログの検証に使う。

use crate::domain::config::AppConfig;
use crate::presentation::command_registry::{COMMANDS, is_well_formed_word, normalize_word};
use crate::presentation::components::menu;
use std::collections::HashSet;
use std::sync::OnceLock;

/// パレット・キー割当から名指しできるユーザー定義コマンド 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    /// `config.user_commands()`（実行できる登録だけの列）での並び順。
    pub index: usize,
    /// 実行時に送る `WM_COMMAND` の id（[`menu::USER_CMD_FIRST`] + [`index`](Self::index)）。
    ///
    /// ランチャーのポップアップが振るのと**同じ id** で、受け側も同じ経路（`user_cmd_index`
    /// → `run_by_index`）へ合流する。パレットは打鍵のたびにその時点の設定から組み直すため、
    /// 並び順 index を使っても陳腐化しない（陳腐化するのはキー割当だけで、そちらは
    /// [`menu::USER_ALIAS_CMD_FIRST`] の帯が受け持つ）。
    pub id: usize,
    /// 設定に書かれたままのエイリアス。
    pub alias: String,
    /// ランチャーにも出る表示名。パレットの行の左側になる。
    pub display: String,
}

/// エイリアスを採用できない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasProblem {
    /// 語形が規約（`^[a-z0-9]+(-[a-z0-9]+)*$`）に反する。
    Malformed,
    /// 内蔵コマンドの語空間（コマンド名・エイリアス）と衝突する。
    Builtin,
    /// 先に出たユーザー定義コマンドのエイリアスと衝突する（先に書いたほうが勝つ）。
    Duplicate,
    /// 帯（[`menu::USER_CMD_CAPACITY`]）に載らない位置にあり、そもそも id を振れない。
    OutOfBand,
}

impl AliasProblem {
    /// 理由を説明する i18n キー（`user-command-alias-*`）。
    pub fn message_key(self) -> &'static str {
        match self {
            AliasProblem::Malformed => "user-command-alias-malformed",
            AliasProblem::Builtin => "user-command-alias-builtin",
            AliasProblem::Duplicate => "user-command-alias-duplicate",
            AliasProblem::OutOfBand => "user-command-alias-out-of-band",
        }
    }
}

/// 採用できなかったエイリアス 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasConflict {
    /// 設定に書かれたままのエイリアス。
    pub alias: String,
    /// その登録の表示名（どの行の話かを利用者へ示すため）。
    pub display: String,
    /// 落とした理由。
    pub problem: AliasProblem,
}

/// 内蔵コマンドの語空間（コマンド名＋エイリアス）を正規化した集合。
///
/// `COMMANDS` は静的なので 1 度だけ組む。パレットは打鍵のたびに [`resolve`] を呼ぶため、
/// ここで 256 語を毎回正規化すると 1 打鍵ごとに同じ確保を繰り返すことになる。
fn builtin_words() -> &'static HashSet<String> {
    static WORDS: OnceLock<HashSet<String>> = OnceLock::new();
    WORDS.get_or_init(|| {
        COMMANDS
            .iter()
            .flat_map(|c| std::iter::once(c.name).chain(c.aliases.iter().copied()))
            .map(normalize_word)
            .collect()
    })
}

/// 設定から、名指しできる登録と採用できなかったエイリアスを一度に求める（#1344）。
///
/// 走査するのは `config.user_commands()`——**ランチャーが並べるのと同じ列**で、index も
/// そこ基準である。別の列（`config.user_commands` の生の配列）を使うと、表示名や実行
/// ファイルを欠く編集途中の登録が index をずらし、パレットから選んだのと違うコマンドが
/// 起動する。
///
/// エイリアスを持たない登録は、採用にも衝突にも数えない（従来どおりランチャー専用）。
pub fn resolve(config: &AppConfig) -> (Vec<UserEntry>, Vec<AliasConflict>) {
    let mut entries: Vec<UserEntry> = Vec::new();
    let mut conflicts: Vec<AliasConflict> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();

    for (index, entry) in config.user_commands().iter().enumerate() {
        let Some(alias) = entry.alias() else {
            continue;
        };
        let display = entry.display_name().unwrap_or_default().to_string();
        let mut reject = |problem| {
            conflicts.push(AliasConflict {
                alias: alias.to_string(),
                display: display.clone(),
                problem,
            })
        };

        let word = match classify(alias, &taken) {
            Ok(word) => word,
            Err(problem) => {
                reject(problem);
                continue;
            }
        };
        if index >= menu::USER_CMD_CAPACITY {
            reject(AliasProblem::OutOfBand);
            continue;
        }
        taken.insert(word);

        entries.push(UserEntry {
            index,
            id: menu::USER_CMD_FIRST + index,
            alias: alias.to_string(),
            display,
        });
    }

    (entries, conflicts)
}

/// エイリアス 1 件が使えるかを判定し、使えるなら正規化した語を返す。
///
/// `taken` は**既に他の登録が押さえている**正規化済みの語。[`resolve`] と設定ダイアログの
/// 入力チェックが同じこの関数を通ることで、「ダイアログは通したのにパレットに出ない」
/// （またはその逆）が起きない。
fn classify(alias: &str, taken: &HashSet<String>) -> Result<String, AliasProblem> {
    if !is_well_formed_word(alias) {
        return Err(AliasProblem::Malformed);
    }
    let word = normalize_word(alias);
    if builtin_words().contains(&word) {
        return Err(AliasProblem::Builtin);
    }
    if taken.contains(&word) {
        return Err(AliasProblem::Duplicate);
    }
    Ok(word)
}

/// エイリアス 1 件を、他の登録が使っている `taken` と突き合わせて検証する（#1344）。
///
/// 設定ダイアログの入力チェック用。使えるなら `None`、駄目ならその理由を返す。
/// 帯の上限（[`AliasProblem::OutOfBand`]）はここでは見ない——登録の位置は入力欄の値では
/// なく一覧の並びで決まるため。
///
/// `taken` は**そのまま集合にしない**。[`resolve`] が押さえるのは採用できた語だけなので、
/// 手書きの config に紛れ込んだ使えないエイリアス（語形不正・内蔵と衝突）を数えると、
/// 実際には空いている語を「別のユーザーコマンドが使っています」と拒んでしまう。
/// [`resolve`] とまったく同じ順序で積み上げて揃える。
pub fn validate_alias(alias: &str, taken: &[String]) -> Option<AliasProblem> {
    let mut effective: HashSet<String> = HashSet::new();
    for other in taken {
        if let Ok(word) = classify(other, &effective) {
            effective.insert(word);
        }
    }
    classify(alias, &effective).err()
}

/// 名指しできる登録だけを返す（[`resolve`] の採用ぶん）。
pub fn user_entries(config: &AppConfig) -> Vec<UserEntry> {
    resolve(config).0
}

/// エイリアスから登録を引く。区切り（`-` / `_`）と大文字小文字は無視する。
///
/// キー押下時の解決に使う。**その時点の設定**から引き直すので、設定ダイアログで並べ替えても
/// 指す先は変わらない。採用されなかったエイリアス（内蔵と衝突・語形不正）は `None`——
/// パレットに出ないものがキーからだけ動く、という食い違いを作らないため。
pub fn find_by_alias(config: &AppConfig, alias: &str) -> Option<UserEntry> {
    let want = normalize_word(alias);
    (!want.is_empty())
        .then(|| {
            user_entries(config)
                .into_iter()
                .find(|e| normalize_word(&e.alias) == want)
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;

    /// エイリアス付きの登録 1 件。
    fn entry(name: &str, alias: Option<&str>) -> UserCommandConfig {
        UserCommandConfig {
            name: Some(name.to_string()),
            alias: alias.map(str::to_string),
            program: Some("tool.exe".to_string()),
            ..Default::default()
        }
    }

    fn config_with(entries: Vec<UserCommandConfig>) -> AppConfig {
        AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        }
    }

    /// エイリアスを書いた登録だけが名指しの対象になり、id はランチャーと同じ帯で振られる。
    #[test]
    fn only_aliased_entries_become_addressable() {
        let config = config_with(vec![
            entry("差分", Some("winmerge")),
            entry("エディター", None),
            entry("端末", Some("term")),
        ]);
        let (entries, conflicts) = resolve(&config);

        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.index, e.id, e.alias.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (0, menu::USER_CMD_FIRST, "winmerge"),
                // エイリアスの無い登録も index は消費する（ランチャーの並びと一致させる）。
                (2, menu::USER_CMD_FIRST + 2, "term"),
            ]
        );
    }

    /// 実行できない登録（表示名か実行ファイルを欠く）は index を消費しない。
    ///
    /// ここが `config.user_commands()` ではなく生の配列を見ていると、編集途中の空行が
    /// index をずらし「パレットで選んだのと違うコマンドが起動する」形で現れる。
    #[test]
    fn unrunnable_entries_do_not_shift_the_index() {
        let config = config_with(vec![
            UserCommandConfig {
                name: Some("打ちかけ".to_string()),
                alias: Some("wip".to_string()),
                ..Default::default()
            },
            entry("差分", Some("winmerge")),
        ]);
        let (entries, _) = resolve(&config);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].alias, "winmerge");
        assert_eq!(entries[0].id, menu::USER_CMD_FIRST);
    }

    /// 内蔵コマンドの語空間と衝突するエイリアスは採用しない（内蔵が勝つ）。
    ///
    /// コマンド名（`copy`）でもエイリアス（`cp`）でも同じ。照合はハイフンを落とした形なので、
    /// `newfolder` は `new-folder` と同じ語とみなす（大文字の綴りは語形の段で先に落ちるため、
    /// ここまで来ない）。
    #[test]
    fn builtin_words_win() {
        for alias in ["copy", "cp", "newfolder", "new-folder"] {
            let config = config_with(vec![entry("横取り", Some(alias))]);
            let (entries, conflicts) = resolve(&config);
            assert!(entries.is_empty(), "'{alias}' が採用されている");
            assert_eq!(
                conflicts.iter().map(|c| c.problem).collect::<Vec<_>>(),
                vec![AliasProblem::Builtin],
                "'{alias}'"
            );
        }
    }

    /// ユーザー定義どうしの重複は先に書いたほうが勝つ。
    #[test]
    fn the_first_of_duplicate_aliases_wins() {
        let config = config_with(vec![
            entry("こちら", Some("tool")),
            // 区切りだけ違う綴りも同じ語。
            entry("あちら", Some("t-o-o-l")),
        ]);
        let (entries, conflicts) = resolve(&config);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display, "こちら");
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].problem, AliasProblem::Duplicate);
        assert_eq!(conflicts[0].display, "あちら");
    }

    /// 語形が規約に反するエイリアスは採用しない。
    #[test]
    fn malformed_aliases_are_rejected() {
        for alias in [
            "Tool",
            "my tool",
            "tool_x",
            "-tool",
            "tool-",
            "a--b",
            "ツール",
        ] {
            let config = config_with(vec![entry("登録", Some(alias))]);
            let (entries, conflicts) = resolve(&config);
            assert!(entries.is_empty(), "'{alias}' が採用されている");
            assert_eq!(
                conflicts.iter().map(|c| c.problem).collect::<Vec<_>>(),
                vec![AliasProblem::Malformed],
                "'{alias}'"
            );
        }
    }

    /// 帯に載らない位置の登録はエイリアスを持てない（id を振れないため）。
    #[test]
    fn entries_beyond_the_band_cannot_be_addressed() {
        let mut entries: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| entry(&format!("登録{i}"), None))
            .collect();
        entries.push(entry("溢れた", Some("overflow")));

        let (accepted, conflicts) = resolve(&config_with(entries));
        assert!(accepted.is_empty());
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].problem, AliasProblem::OutOfBand);
    }

    /// エイリアスからの引き当ては区切りと大文字小文字を無視し、採用ぶんだけを返す。
    #[test]
    fn find_by_alias_matches_the_registry_rules() {
        let config = config_with(vec![
            entry("差分", Some("win-merge")),
            entry("横取り", Some("copy")),
        ]);

        assert_eq!(
            find_by_alias(&config, "winmerge").map(|e| e.display),
            Some("差分".to_string())
        );
        assert_eq!(
            find_by_alias(&config, "WIN_MERGE").map(|e| e.display),
            Some("差分".to_string())
        );
        // 内蔵に負けた語はキーからも引けない（パレットとの食い違いを作らない）。
        assert_eq!(find_by_alias(&config, "copy"), None);
        assert_eq!(find_by_alias(&config, ""), None);
        assert_eq!(find_by_alias(&config, "unknown"), None);
    }

    /// 設定ダイアログの入力チェックは [`resolve`] と同じ判定を返す。
    #[test]
    fn validate_alias_agrees_with_resolve() {
        assert_eq!(validate_alias("win-merge", &[]), None);
        assert_eq!(
            validate_alias("Win Merge", &[]),
            Some(AliasProblem::Malformed)
        );
        assert_eq!(validate_alias("copy", &[]), Some(AliasProblem::Builtin));
        assert_eq!(
            validate_alias("tool", &["t-o-o-l".to_string()]),
            Some(AliasProblem::Duplicate)
        );
    }

    /// 使えないエイリアスは `taken` に数えない（その語は空いている）。
    ///
    /// `resolve` が押さえるのは採用できた語だけなので、ここで生の文字列を数えると
    /// 「手書きの config に `TOOL` と書いてある」だけで `tool` が拒まれる——実際には
    /// `TOOL` は語形の段で落ちており、`tool` は誰も使っていない。
    #[test]
    fn unusable_aliases_do_not_reserve_their_word() {
        // 語形の段で落ちる綴り。
        assert_eq!(validate_alias("tool", &["TOOL".to_string()]), None);
        // 内蔵と衝突して落ちる綴り（`copy` を押さえた登録は存在しないのと同じ）。
        assert_eq!(validate_alias("tool", &["copy".to_string()]), None);
    }

    /// 登録が無い設定でも空を返すだけで、問題として数えない。
    #[test]
    fn an_empty_config_yields_nothing() {
        let (entries, conflicts) = resolve(&AppConfig::default());
        assert!(entries.is_empty());
        assert!(conflicts.is_empty());
    }
}
