//! COM の初期化/解放が [`ComScope`] の 1 箇所だけに閉じていることを検証する（#1592）。
//!
//! #1592 の時点で、同じことをする書き方が 4 通りに分裂していた。
//!
//! | 形 | 解放条件 | 結果 |
//! | --- | --- | --- |
//! | `ComScope` | `is_ok()`（`S_OK` / `S_FALSE`） | 正しい |
//! | 自前 `ComGuard`（3 箇所） | 無条件 | 失敗時も解放する＝**過剰解放** |
//! | ダイアログのフォルダー選択（5 箇所） | `hr == S_OK` のみ | `S_FALSE` で解放しない＝**解放漏れ** |
//! | テストの自前 `with_com`（2 箇所） | `is_ok()` | 契約は同じだが実装が重複 |
//!
//! 契約そのものは `ComScope` 側のテスト（`src/infrastructure/com_scope.rs`）が
//! 初期化カウントの実測で守る。ここが守るのは**契約が 1 つしか無いこと**——別の場所で
//! `CoInitializeEx` を呼び始めたら、その時点で 2 つ目の契約が生まれる。上の 4 形は
//! いずれも別々の作業の副産物として入り込んだもので、レビューでは気付けなかった。
//!
//! **`OleInitialize` / `OleUninitialize` は対象外。** メインウィンドウ（UI スレッド）が使う
//! 別の API 対で、D&D の `RegisterDragDrop` の前提でもあるため `ComScope` では表せない。
//! そちらは `main_window.rs` が `is_ok()` で判定して対称に解放している。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 初期化 API の名前。
///
/// `Ex` なしの旧 API も併せて塞ぐ。STA 固定で戻り値の意味は同じなので、そちらで書かれた
/// 自前ガードも**同じ 2 種のバグ**を持ちうる。長い名前を含む行は短い名前も含むが、目印は
/// 名前の直後の開き括弧まで見るので二重には数えない（長い側は名前の後に `Ex` が来る）。
///
/// **呼び出しの目印（名前 + 開き括弧）はソースに書かず実行時に組み立てる。** 書くと
/// この検査自身のファイルが呼び出し箇所として引っ掛かり、自分を守るための除外が要る。
/// 一度この形で自分を検出させて、目印の作り方が効いていることは確かめてある。
const INIT_NAMES: [&str; 2] = ["CoInitializeEx", "CoInitialize"];

/// 解放 API の名前。
const UNINIT_NAMES: [&str; 1] = ["CoUninitialize"];

/// COM の初期化/解放を持つことを許す唯一のファイル（リポジトリルートからの相対、区切りは `/`）。
const OWNER: &str = "src/infrastructure/com_scope.rs";

/// 走査対象のディレクトリ。`build.rs` は単独ファイルなので別に足す。
const SCAN_DIRS: [&str; 2] = ["src", "tests"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 1 ファイル分の出現状況。
#[derive(Default, Debug, PartialEq)]
struct Occurrences {
    /// 初期化の呼び出し（名前の直後が開き括弧の行）。
    init_calls: usize,
    /// 解放の呼び出し（同上）。
    uninit_calls: usize,
    /// 名前は出るが呼び出しの形ではない行（doc コメントの言及・import・この検査の定数）。
    mentions: usize,
}

impl Occurrences {
    fn calls(&self) -> usize {
        self.init_calls + self.uninit_calls
    }

    fn is_empty(&self) -> bool {
        self.calls() == 0 && self.mentions == 0
    }
}

/// 走査結果。キーはリポジトリルートからの相対パス（区切りは `/`）。
fn scan() -> BTreeMap<String, Occurrences> {
    let root = repo_root();
    let mut files = Vec::new();
    for dir in SCAN_DIRS {
        collect_rs_files(&root.join(dir), &mut files);
    }
    let build_rs = root.join("build.rs");
    if build_rs.is_file() {
        files.push(build_rs);
    }

    // 走査が空振りしていないこと。パスの組み立てを間違えると 0 ファイルでも「呼び出しは
    // OWNER だけ」が成立してしまう。
    assert!(
        files.len() > 100,
        "走査結果が {} ファイルしかない。走査対象の組み立てに失敗している可能性がある",
        files.len()
    );

    let init_calls: Vec<String> = INIT_NAMES.iter().map(|name| format!("{name}(")).collect();
    let uninit_calls: Vec<String> = UNINIT_NAMES.iter().map(|name| format!("{name}(")).collect();
    let any_name = |line: &str| {
        INIT_NAMES
            .iter()
            .chain(UNINIT_NAMES.iter())
            .any(|name| line.contains(name))
    };

    let mut found = BTreeMap::new();
    for path in files {
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        if !any_name(&text) {
            continue;
        }
        let mut occurrences = Occurrences::default();
        for line in text.lines() {
            let is_init_call = init_calls.iter().any(|needle| line.contains(needle));
            let is_uninit_call = uninit_calls.iter().any(|needle| line.contains(needle));
            if is_init_call {
                occurrences.init_calls += 1;
            }
            if is_uninit_call {
                occurrences.uninit_calls += 1;
            }
            // 呼び出しでない出現も数える。落とさずに数えておくことで、失敗時に
            // 「呼び出しなのか言及なのか」を人が読み分けられる。
            if !is_init_call && !is_uninit_call && any_name(line) {
                occurrences.mentions += 1;
            }
        }
        if !occurrences.is_empty() {
            found.insert(relative(&root, &path), occurrences);
        }
    }
    found
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// COM の初期化 / 解放を**呼ぶ**のは [`OWNER`] だけ。
///
/// ここが落ちたら、その場で自前のガードを書くのではなく
/// `crate::infrastructure::com_scope::ComScope` を使う（`let _com = ComScope::new();`）。
#[test]
fn com_initialization_is_confined_to_com_scope() {
    let found = scan();
    let offenders: Vec<String> = found
        .iter()
        .filter(|(path, occurrences)| path.as_str() != OWNER && occurrences.calls() > 0)
        .map(|(path, occurrences)| {
            format!(
                "  {path}: 初期化 {} 回 / 解放 {} 回",
                occurrences.init_calls, occurrences.uninit_calls
            )
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "COM の初期化/解放は {OWNER} の `ComScope` に集約する（#1592）。\n\
         次の箇所が直接呼んでいる:\n{}\n\
         `let _com = ComScope::new();` へ置き換えること。",
        offenders.join("\n")
    );
}

/// [`OWNER`] 側に実際の呼び出しが在ること。
///
/// 上の検査は「OWNER 以外に呼び出しが無い」しか言わないので、`com_scope.rs` が移動・改名・
/// 空振りになったときに**何も守らないまま緑になる**。集約先が生きていることを別に確かめる。
#[test]
fn com_scope_still_owns_the_initialization() {
    let found = scan();
    let owner = found.get(OWNER).unwrap_or_else(|| {
        panic!(
            "{OWNER} に COM の初期化/解放が見つからない。集約先が移動したなら OWNER を更新すること"
        )
    });
    assert!(
        owner.init_calls > 0 && owner.uninit_calls > 0,
        "{OWNER} に初期化と解放の呼び出しが揃っているべき: {owner:?}"
    );
}
