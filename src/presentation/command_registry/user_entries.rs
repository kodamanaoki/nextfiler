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

use crate::domain::config::{AppConfig, UserCommandConfig};
use crate::presentation::command_registry::{COMMANDS, is_well_formed_word, normalize_word};
use crate::presentation::components::menu;
use std::collections::HashSet;
use std::sync::OnceLock;

/// パレット・キー割当から名指しできるユーザー定義コマンド 1 件。
///
/// **並び順 index は「今この設定の中での位置」でしかなく、登録の同一性ではない。** ここから
/// 実行へ渡すのは常に [`alias`](Self::alias) のほうで、index は採否の判定（帯の上限）と
/// ランチャーとの突き合わせにしか使わない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    /// `config.user_commands()`（実行できる登録だけの列）での並び順。
    pub index: usize,
    /// 設定に書かれたままのエイリアス。**登録を指す唯一の安定した識別子**。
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
    /// `config.user_commands()`（実行できる登録だけの列）での並び順。
    ///
    /// [`UserEntry::index`] と同じ基準。同じエイリアスが複数行に現れうるので、どの行の話かは
    /// 文字列ではなくここで特定する（設定ダイアログが「この行は採用されたか」を引くのに使う）。
    pub index: usize,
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
/// ここで全語を毎回正規化すると 1 打鍵ごとに同じ確保を繰り返すことになる。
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
                index,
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

/// 編集後の登録を**元の位置へ差し込んだ全体**を [`resolve`] に通し、その行のエイリアスが
/// 採用されるかを見る（#1344）。使えるなら `None`、駄目ならその理由を返す。
///
/// 設定ダイアログの入力チェック用。`entries` は編集前の全登録（`config.user_commands` の
/// 生の配列）、`editing` は編集中の行の位置（追加なら `None`）、`candidate` は保存しようと
/// している登録。
///
/// **判定を自前で組み立て直さず [`resolve`] を通すのが肝**（PR #1534 レビュー P2 ×2）。
/// 「他の行の alias を集めて先頭から分類する」形にすると、レジストリの実効列と 3 つずれる:
///
/// 1. 実行できない行（`program` 欠落など）を数えてしまう——実行時はその行を無視するので、
///    別の runnable な行が同じ語を使えるのに UI だけが Duplicate として拒む
/// 2. 重複の**先頭**（実効側で勝っている行）を編集すると、後ろの負けた行を先勝ち扱いして
///    しまい、内容を変えていないのに保存できなくなる
/// 3. 帯の上限（[`AliasProblem::OutOfBand`]）を見られない——登録の位置は入力欄の値ではなく
///    一覧の並びで決まるため。64 件目を越える位置に付けたエイリアスは `resolve` が黙って
///    捨てるので、UI が受理すると「保存できたのにパレットにもキーにも出てこない」になる
pub fn validate_in_context(
    entries: &[UserCommandConfig],
    editing: Option<usize>,
    candidate: &UserCommandConfig,
) -> Option<AliasProblem> {
    let alias = candidate.alias()?;

    // 候補を差し込んだ「保存したらこうなる」全体を作る。
    let mut all = entries.to_vec();
    let pos = match editing.filter(|i| *i < all.len()) {
        Some(i) => {
            all[i] = candidate.clone();
            i
        }
        None => {
            all.push(candidate.clone());
            all.len() - 1
        }
    };

    // 候補自身が実行できない登録なら `resolve` の列に載らない。語形と内蔵だけ見ておく
    // （必須欄の検査が先に走るのでダイアログからは通常ここへ来ない）。
    if !all[pos].is_runnable() {
        return classify(alias, &HashSet::new()).err();
    }

    // 実行できる登録だけの列での位置。`resolve` が振る index と同じ基準。
    let runnable_index = all[..pos].iter().filter(|e| e.is_runnable()).count();
    let config = AppConfig {
        user_commands: Some(all),
        ..Default::default()
    };
    let (accepted, conflicts) = resolve(&config);
    if accepted.iter().any(|e| e.index == runnable_index) {
        return None;
    }
    conflicts
        .iter()
        .find(|c| c.index == runnable_index)
        .map(|c| c.problem)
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

/// アドレス欄で確定した文字列が指すユーザー定義コマンド（#1538）。指していなければ `None`
/// ——呼び出し側は**従来どおりパスとして**解決する。
///
/// Total Commander の Alias 相当で、`np` と打って Enter すればエディターが起動する。エイリアス
/// を打鍵しただけで任意の外部プロセスが起動する経路なので、判定はここ 1 か所に置く。
///
/// # 誤爆を抑える 3 つの条件
///
/// 1. **語形が規約（[`is_well_formed_word`]）に一致すること。** `\` `/` `:` `.` `%` `~`・空白・
///    大文字を含む入力は構造的に対象外になる。「パスとして解決できなかったから起動する」
///    のではなく「**パスの形をしていないから起動する**」——解決の失敗を材料にすると、打ち
///    間違えたパスがそのまま外部プロセス起動へ落ちる。**渡された文字列をここで整えない**
///    （前後の空白すら落とさない）のもこの条件の一部で、門の手前で入力を作り変えると
///    「対象外」の集合が呼び出し側の正規化と食い違う（PR #1647 レビュー P2）
/// 2. **完全一致だけ。** 引き当ては [`find_by_alias`]＝パレット・`[keybindings]` と同じ規則で、
///    パレットの前方一致・部分一致スコアリング（[`best_score`]）は通さない
/// 3. **登録されているエイリアスだけ。** エイリアスを書くこと自体がこの機能への同意になる
///    （`alias` は任意欄, #1344）。書いていなければ何も起きない
///
/// # ファイルシステムを触らない
///
/// 「同名のフォルダーが実在すればそちらを優先」は判定に**入れない**。実在確認（`Path::exists`
/// 等）は到達不能なネットワークドライブで UI スレッドを数十秒止める（#881 / #1192 で実測）。
/// パス優先は形で決める。アドレス欄の Enter は正規化を先に通すため、1 文字の入力は
/// ドライブレター補完（`n` → `N:\`）が勝ち、ここへ来る時点で語形から外れている。
///
/// # 設定の読み込みを遅らせる
///
/// `load_config` を**クロージャで**受けるのは、語形の門を設定の読み込みより手前に置くため。
/// `ConfigRepository::load` はキャッシュを持たず `config.toml` の読み込みと TOML 解析が走る
/// ので、パスを打つたびにそれを走らせない。
///
/// [`best_score`]: crate::presentation::command_registry::best_score
pub fn address_input_command(
    input: &str,
    load_config: impl FnOnce() -> AppConfig,
) -> Option<UserEntry> {
    if !is_well_formed_word(input) {
        return None;
    }
    find_by_alias(&load_config(), input)
}

/// 内蔵コマンドの列（#1536）の 1 要素を実行できない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepProblem {
    /// 内蔵コマンドの語空間（コマンド名・エイリアス）に無い名前。ユーザーコマンドの
    /// エイリアスもここに入る——列に書けるのは内蔵コマンドだけである。
    Unknown(String),
    /// 内蔵コマンドだが、名指しで実行できない（パレット非掲載＝`WM_COMMAND` 未配線）。
    NotRunnable(String),
}

impl StepProblem {
    /// 理由を説明する i18n キー（`user-command-step-*`）。
    pub fn message_key(&self) -> &'static str {
        match self {
            StepProblem::Unknown(_) => "user-command-step-unknown",
            StepProblem::NotRunnable(_) => "user-command-step-not-runnable",
        }
    }

    /// 問題のあった名前（書かれたまま）。
    pub fn name(&self) -> &str {
        match self {
            StepProblem::Unknown(name) | StepProblem::NotRunnable(name) => name,
        }
    }
}

/// 内蔵コマンドの列（#1536）を、実行する内蔵コマンドへ**一括で**解決する。
///
/// 1 つでも解決できない名前があれば最初のものを返し、列の実行は 1 歩も始めない
/// （途中まで動いてから止まると、利用者は何が済んだかを画面から辿るしかない）。
/// 実行時と設定ダイアログの入力チェックが同じこの関数を通る——別々に判定すると
/// 「保存できたのに動かない」がずれとして出る（[`resolve`] と同じ理由）。
///
/// 照合は [`by_name`](super::by_name)＝パレット・`[keybindings]` と同じ規則（区切りと
/// 大小を無視し、エイリアスも引く）。名指しで実行できるのはパレットに掲載された
/// コマンドだけなので、非掲載は [`StepProblem::NotRunnable`] として拒む。
pub fn resolve_steps(steps: &[&str]) -> Result<Vec<&'static super::Command>, StepProblem> {
    steps
        .iter()
        .map(|&step| match super::by_name(step) {
            Some(command) if command.in_palette => Ok(command),
            Some(_) => Err(StepProblem::NotRunnable(step.to_string())),
            None => Err(StepProblem::Unknown(step.to_string())),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;

    /// 列（#1536）は内蔵コマンドへ一括で解決する。1 つでも引けなければ最初の名前を返す。
    /// ユーザーコマンドのエイリアスは内蔵ではないので引けない（再帰させない）。
    #[test]
    fn resolve_steps_resolves_builtin_names_all_or_nothing() {
        let resolved = resolve_steps(&["select-all", "Clipboard_Copy"]).expect("resolve");
        assert_eq!(
            resolved.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![menu::IDM_EDIT_SELECT_ALL, menu::IDM_CLIPBOARD_COPY],
            "区切りと大小は無視する"
        );

        assert_eq!(
            resolve_steps(&["select-all", "win-merge", "no-such"]).err(),
            Some(StepProblem::Unknown("win-merge".to_string())),
            "最初に引けなかった名前を返す"
        );

        let hidden = COMMANDS
            .iter()
            .find(|c| !c.in_palette)
            .expect("パレット非掲載のコマンドがある");
        assert_eq!(
            resolve_steps(&[hidden.name]).err(),
            Some(StepProblem::NotRunnable(hidden.name.to_string()))
        );
    }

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

    /// エイリアスを書いた登録だけが名指しの対象になる。index はランチャーの並びと一致する。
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
                .map(|e| (e.index, e.alias.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (0, "winmerge"),
                // エイリアスの無い登録も index は消費する（ランチャーの並びと一致させる）。
                (2, "term"),
            ]
        );
    }

    /// アドレス欄に打った語は、登録済みのエイリアスと完全一致したときだけコマンドを指す（#1538）。
    #[test]
    fn address_input_runs_only_on_a_registered_alias() {
        let config = || config_with(vec![entry("エディター", Some("np"))]);

        assert_eq!(
            address_input_command("np", config).map(|e| e.alias),
            Some("np".to_string())
        );
        // 前後の空白は落とさない。ここで整えると、呼び出し側の正規化が「パスの形」と見た
        // 入力を後から語へ戻すことになる（PR #1647 レビュー P2）。
        assert!(address_input_command("  np  ", config).is_none());
        assert!(address_input_command("np ", config).is_none());
        // 区切りの詰め方は `find_by_alias` と同じ（パレット・キー割当と同じ語空間）。
        let hyphened = || config_with(vec![entry("差分", Some("win-merge"))]);
        assert!(address_input_command("winmerge", hyphened).is_some());
        // 登録の無い語はコマンドを指さない＝従来どおりパスとして解決される。
        assert!(address_input_command("zzz", config).is_none());
    }

    /// パスの形をした入力は、エイリアスと一致しうる綴りを含んでいても起動対象にならない（#1538）。
    ///
    /// **「パスとして解決できなかったから起動する」ではなく「パスの形をしていないから起動する」。**
    /// 解決の失敗を材料にすると、打ち間違えたパスがそのまま外部プロセス起動へ落ちる。
    #[test]
    fn path_shaped_input_never_runs_a_command() {
        let config = || {
            config_with(vec![
                entry("エディター", Some("np")),
                entry("端末", Some("term")),
            ])
        };

        for input in [
            "C:\\np",
            "np\\",
            "np/",
            "\\\\server\\np",
            "sftp://host/np",
            "search://C:/?q=np",
            ".np",
            "np.txt",
            "%TEMP%",
            "~np",
            "np term",
            " np ",
            " np",
            "NP",
            "np_",
            "",
            "   ",
        ] {
            assert!(
                address_input_command(input, config).is_none(),
                "'{input}' が起動対象になっている"
            );
        }
    }

    /// 語形の門は設定の読み込みより手前にある（#1538）。
    ///
    /// `ConfigRepository::load` はキャッシュを持たず `config.toml` の読み込みと TOML 解析が走る。
    /// パスを打つたびにそれを走らせないことを、呼ばれた回数で固定する。
    #[test]
    fn a_path_shaped_input_does_not_read_the_config() {
        let loads = std::cell::Cell::new(0);
        let load = |input: &str| {
            address_input_command(input, || {
                loads.set(loads.get() + 1);
                config_with(vec![entry("エディター", Some("np"))])
            })
        };

        assert!(load("C:\\Users\\user").is_none());
        assert!(load("gdrive://root:Google%20Drive").is_none());
        assert_eq!(loads.get(), 0, "パス入力で設定を読んでいる");

        assert!(load("np").is_some());
        assert_eq!(loads.get(), 1);
    }

    /// パレットに出ないエイリアスは打鍵からも動かない（#1538）。
    ///
    /// 引き当てを [`find_by_alias`] に委ねている以上、内蔵と衝突した語・語形不正・帯の上限外は
    /// ここでも採用されない。別の引き当てを書くと「パレットには無いのにアドレス欄からだけ
    /// 起動する」語ができる。
    #[test]
    fn aliases_the_palette_dropped_do_not_run_from_the_address_bar() {
        // 内蔵の `copy` と衝突するので採用されない（内蔵が勝つ）。
        let shadowing = || config_with(vec![entry("横取り", Some("copy"))]);
        assert!(address_input_command("copy", shadowing).is_none());

        // 重複は先に書いたほうが勝ち、負けた側の表示名では引けない。
        let duplicated = || {
            config_with(vec![
                entry("こちら", Some("tool")),
                entry("あちら", Some("t-o-o-l")),
            ])
        };
        assert_eq!(
            address_input_command("tool", duplicated).map(|e| e.display),
            Some("こちら".to_string())
        );
    }

    /// 実行できない登録（表示名を欠く・実行ファイルと steps のちょうど一方を持たない）は index を消費しない。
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
        assert_eq!(entries[0].index, 0);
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

    // ===== 設定ダイアログの入力チェック（PR #1534 レビュー P2 ×2）=====

    /// 追加しようとしている登録 1 件。
    fn candidate(alias: &str) -> UserCommandConfig {
        entry("候補", Some(alias))
    }

    /// 素の判定（語形・内蔵・重複）は [`resolve`] と一致する。
    #[test]
    fn validate_in_context_agrees_with_resolve() {
        assert_eq!(
            validate_in_context(&[], None, &candidate("win-merge")),
            None
        );
        assert_eq!(
            validate_in_context(&[], None, &candidate("Win Merge")),
            Some(AliasProblem::Malformed)
        );
        assert_eq!(
            validate_in_context(&[], None, &candidate("copy")),
            Some(AliasProblem::Builtin)
        );
        assert_eq!(
            validate_in_context(&[entry("既存", Some("t-o-o-l"))], None, &candidate("tool")),
            Some(AliasProblem::Duplicate)
        );
        // エイリアスを付けない登録は検査そのものが不要。
        assert_eq!(validate_in_context(&[], None, &entry("無名", None)), None);
    }

    /// **実行できない行はその語を押さえない。**
    ///
    /// `resolve` が走査するのは `config.user_commands()`（実行できる行だけ）なので、手書きの
    /// config に `program` を欠いた `alias = "tool"` があっても、実行時は別の runnable な行が
    /// `tool` を使える。UI だけが Duplicate として拒むと、保存できない理由が実態と食い違う。
    #[test]
    fn an_unrunnable_row_does_not_reserve_its_alias() {
        let broken = UserCommandConfig {
            name: Some("打ちかけ".to_string()),
            alias: Some("tool".to_string()),
            ..Default::default() // program 無し = 実行できない
        };
        assert_eq!(
            validate_in_context(&[broken], None, &candidate("tool")),
            None
        );
    }

    /// **重複の先頭（実効側で勝っている行）は、内容を変えなくても保存できる。**
    ///
    /// 「自分以外の alias を集める」形だと、後ろの負けた行を先勝ち扱いしてしまい、
    /// エイリアスを変えずに引数だけ直したときに自分自身の語で拒まれる。
    #[test]
    fn the_winning_row_of_a_duplicate_pair_can_still_be_saved() {
        let rows = vec![entry("勝ち", Some("tool")), entry("負け", Some("tool"))];
        // 先頭（index 0）は実効側で採用されている行。編集しても通る。
        assert_eq!(
            validate_in_context(&rows, Some(0), &candidate("tool")),
            None
        );
        // 後ろ（index 1）は元から負けている行。こちらは Duplicate のまま。
        assert_eq!(
            validate_in_context(&rows, Some(1), &candidate("tool")),
            Some(AliasProblem::Duplicate)
        );
    }

    /// **帯の上限もここで弾く。**
    ///
    /// 64 件目を越える位置に付けたエイリアスは `resolve` が `OutOfBand` で捨てるので、UI が
    /// 受理すると「保存できたのにパレットにもキー割当にも出てこない」になる。
    #[test]
    fn a_row_beyond_the_band_is_rejected_at_input_time() {
        let full: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| entry(&format!("登録{i}"), None))
            .collect();
        assert_eq!(
            validate_in_context(&full, None, &candidate("overflow")),
            Some(AliasProblem::OutOfBand)
        );
        // 1 件少なければちょうど収まる（境界の向きを取り違えていないこと）。
        assert_eq!(
            validate_in_context(&full[..full.len() - 1], None, &candidate("overflow")),
            None
        );
    }

    /// 登録が無い設定でも空を返すだけで、問題として数えない。
    #[test]
    fn an_empty_config_yields_nothing() {
        let (entries, conflicts) = resolve(&AppConfig::default());
        assert!(entries.is_empty());
        assert!(conflicts.is_empty());
    }
}
