//! ダイアログのコントロールが Tab 巡回から外れるのを、書き方の側で防げていることを検証する（#1682）。
//!
//! #1665（共通ヘルパーの OK / キャンセル）と #1682（ヘルパーを使わない 25 か所）は同じ事故だった
//! ——`WS_TABSTOP` を `.style()` の一部として手で書く決まりだったので、書き忘れが黙って通った。
//! しかも「対話コントロールなのに連鎖内に `WS_TABSTOP` が無い」を機械で数えても使えない。
//! スタイルを変数へ組んでから `.style(edit_style)` と渡す書き方（`sftp_connect_dialog.rs` ほか）を
//! 拾えず、**変数側には付いている**ものを偽陽性として数えるからだった。
//!
//! そこで `ControlBuilder` は `WS_TABSTOP` を**クラスから自動で付ける**ようにし、外すときだけ
//! `.no_tab_stop(理由)` を書く形にした。ここで縛るのはその前提——ビルダーが持つビットを
//! `.style()` / `.ex_style()` へ書き戻す裏口が開いていないこと
//! （`the_style_bag_no_longer_carries_builder_owned_bits`）と、クラスがビルダーの判断できる形で
//! 渡されていること（`every_class_is_one_the_builder_can_judge`）の 2 つ。
//! 場所を名指ししないので、次に足されるダイアログにもそのまま効く。
//!
//! #1681 の `WS_EX_CONTROLPARENT`（子を載せる入れ物の宣言）も同じ表に載せてある——こちらは
//! 「付け忘れ」ですらなく、**子は `WS_TABSTOP` を持っているのに親が到達経路を塞ぐ**形だった。
//!
//! #1697 の `WS_GROUP`（矢印キーの群の境界）も同じ表にある。こちらの事故は**閉じ忘れ**で、
//! 境界が無いと群はコンテナを越えて伸び、設定パネルの末尾から下矢印で OK / キャンセル /
//! カテゴリツリーへ抜けていた。閉じる位置を 1 か所ずつ手で決める形だと、パネルを足すたびに
//! 同じ判断が要る——既定を「閉じる」にして、続けるものだけが `.group_member(理由)` を書く。
//!
//! 「付けたビットが実際にウィンドウへ乗るか」は
//! `src/presentation/dialogs/control_builder.rs` の単体テストが実物の `HWND` で測っている。

use std::fs;
use std::path::{Path, PathBuf};

/// 検査対象。`ControlBuilder` の呼び出しはすべてこの下にある。
const DIALOGS_DIR: &str = "src/presentation/dialogs";

/// ビルダーが持つビットを書いてよい唯一の場所（付与の実装そのもの）。
const STYLE_BIT_OWNER: &str = "control_builder.rs";

/// `ControlBuilder` の外で書いてはいけないスタイルビットと、代わりに使う書き方。
///
/// どれも**スタイルの袋に紛れると判別できなくなる**ものだけを載せる。ビルダーが宣言的な
/// API で面倒を見るので、呼び出し側はビットを知らなくてよい。
const BUILDER_OWNED_BITS: [(&str, &str); 3] = [
    (
        "WS_TABSTOP",
        "クラスから自動で付く。巡回から外すときだけ `.no_tab_stop(理由)` を書く（#1682）",
    ),
    (
        "WS_EX_CONTROLPARENT",
        "子コントロールを載せる入れ物は `.hosts_controls()` で宣言する（#1681）",
    ),
    (
        "WS_GROUP",
        "既定で付いて群を閉じる。前の群に続けるときだけ `.group_member(理由)` を書く（#1697）",
    ),
];

/// 右揃えのボタン帯を組むときに必ず通る関数。**帯を作った証拠**として使う。
const BUTTON_ROW_MARKER: &str = "calc_right_aligned_buttons";

/// ボタン帯の 2 個目以降が宣言すべきもの。共通ヘルパーは自分で宣言しているので、
/// それを呼んでいるファイルは自分で書く必要が無い。
const BUTTON_ROW_DECLARATIONS: [&str; 2] = ["GroupMember::Button", "create_ok_cancel_buttons"];

/// [`BUTTON_ROW_MARKER`] を使わず、x 座標を自前で計算してボタンを並べているダイアログ。
///
/// マーカーで拾えないので名指しで押さえる。**この一覧は「拾い漏らす側」へ倒れる**
/// （新しく手組みの帯を作った人が足し忘れると無検査になる）ため、
/// [`a_row_of_buttons_declares_which_ones_continue_the_group`] のほうで「マーカーで拾えた
/// ファイル数」の下限も併せて見て、走査そのものが死んだ場合に気付けるようにしてある。
///
/// 幅の揃わない帯（`about_dialog` の「リポジトリを開く」＋「閉じる」）や、本体の帯とは別に
/// 小さなボタンを横並びにするもの（`tag_manage_dialog`）がここに入る。
const MANUAL_BUTTON_ROWS: [&str; 3] = [
    "about_dialog.rs",
    "registered_folder_dialog.rs",
    "tag_manage_dialog.rs",
];

/// [`BUTTON_ROW_MARKER`] で帯と判定できるファイル数の下限（実測 25）。
///
/// 陽性対照。`only_in_comment` の行境界計算が壊れて全ファイルが「帯ではない」に倒れても、
/// `offenders.is_empty()` だけでは緑のまま通ってしまう（#1411 でこの検査の拾う範囲を
/// **狭める**変更を入れたので、次に触るときの安全網として置く）。
const MIN_DETECTED_BUTTON_ROWS: usize = 20;

/// `.class()` へ渡してよい値。ビルダーは**クラス名**で巡回対象かを決めるので、
/// ここに無い形（変数渡しなど）が現れたら判断が効かなくなる。増やすときは
/// `control_builder.rs` の `TAB_STOP_CLASSES` を一緒に見直すこと。
const KNOWN_CLASSES: [&str; 10] = [
    "w!(\"BUTTON\")",
    "w!(\"EDIT\")",
    "w!(\"COMBOBOX\")",
    "w!(\"LISTBOX\")",
    "w!(\"STATIC\")",
    "w!(\"msctls_progress32\")",
    "WC_LISTVIEWW",
    "WC_TREEVIEWW",
    "UPDOWN_CLASS",
    "HOTKEY_CLASSW",
];

fn dialogs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(DIALOGS_DIR)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("ダイアログのディレクトリを読めない") {
        let path = entry.expect("ディレクトリ項目を読めない").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn dialog_sources() -> Vec<(String, String)> {
    let dir = dialogs_dir();
    let mut files = Vec::new();
    collect_rs_files(&dir, &mut files);
    assert!(
        files.len() > 30,
        "ダイアログのソースが {} 件しか見つからない。検査対象のパスがずれている",
        files.len()
    );
    files
        .into_iter()
        .map(|p| {
            let name = p
                .strip_prefix(&dir)
                .expect("対象ディレクトリ配下でない")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&p).expect("ソースを読めない");
            (name, text)
        })
        .collect()
}

/// テストモジュールを落とした製品コード部分。検証用の窓を素の `CreateWindowExW` で建てている
/// テストは `WS_TABSTOP` を自分で書く必要があるので、対象から外す。
///
/// 関数に付いた `#[cfg(test)]` で切ってしまわないよう、`mod` が続くものだけを境界にする。
/// `pub mod` も同じ扱い——検証用の足場を他のテストへ配るときはこの形になる
/// （`settings_dialog/panel.rs` の `test_support`）。
fn production_part(text: &str) -> Vec<&str> {
    let all: Vec<&str> = text.lines().collect();
    let is_test_mod = |line: &str| {
        let t = line.trim_start();
        t.starts_with("mod ") || t.starts_with("pub mod ")
    };
    let cut = all
        .windows(2)
        .position(|w| w[0].trim_start().starts_with("#[cfg(test)]") && is_test_mod(w[1]));
    match cut {
        Some(i) => all[..i].to_vec(),
        None => all,
    }
}

/// 行のその位置がコメントの中か。文書としての言及は禁じない。
fn only_in_comment(line: &str, needle_at: usize) -> bool {
    line.find("//").is_some_and(|c| c < needle_at)
}

/// ビルダーが持つビットをスタイルへ書き戻せてしまうと、変数に隠れて判別できない元の状態に
/// 戻る。付与と二重になっても動いてしまうぶん、気付く機会が無い。
#[test]
fn the_style_bag_no_longer_carries_builder_owned_bits() {
    let mut offenders = Vec::new();

    for (name, text) in dialog_sources() {
        if name == STYLE_BIT_OWNER {
            continue;
        }
        for (i, line) in production_part(&text).into_iter().enumerate() {
            for (bit, instead) in BUILDER_OWNED_BITS {
                let Some(at) = line.find(bit) else {
                    continue;
                };
                if only_in_comment(line, at) {
                    continue;
                }
                offenders.push(format!("{name}:{}: {} — {instead}", i + 1, line.trim()));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "`ControlBuilder` が持つスタイルビットを呼び出し側で書いている:\n{}",
        offenders.join("\n")
    );
}

/// ビルダーの自動付与はクラス名を見て決める。判断できない形でクラスが渡されると、
/// 対話コントロールが黙って巡回から外れる（`takes_tab_stop` が `false` を返す）。
#[test]
fn every_class_is_one_the_builder_can_judge() {
    let mut unknown = Vec::new();

    for (name, text) in dialog_sources() {
        for (i, line) in production_part(&text).into_iter().enumerate() {
            let Some(at) = line.find(".class(") else {
                continue;
            };
            if only_in_comment(line, at) {
                continue;
            }
            let rest = &line[at + ".class(".len()..];
            let Some(end) = matching_paren(rest) else {
                unknown.push(format!("{name}:{}: 括弧の対応を取れない", i + 1));
                continue;
            };
            let arg = rest[..end].trim().trim_start_matches("windows::core::");
            if !KNOWN_CLASSES.contains(&arg) {
                unknown.push(format!("{name}:{}: {arg}", i + 1));
            }
        }
    }

    assert!(
        unknown.is_empty(),
        "`.class()` にビルダーの知らない値が渡っている。`control_builder.rs` の \
         `TAB_STOP_CLASSES` と、このテストの `KNOWN_CLASSES` を更新すること:\n{}",
        unknown.join("\n")
    );
}

/// ボタンを 2 個以上並べたダイアログは、2 個目以降が同じ群に属することを宣言している（#1697）。
///
/// `WS_GROUP` の既定化は**全コントロール**に効くので、宣言を書かないと帯の各ボタンが
/// 1 要素の群になり、**矢印キーで隣のボタンへ移れなくなる**（Win32 の作法から外れる）。
/// 数え方は `calc_right_aligned_buttons` の**個数引数**——帯を右揃えに置く唯一の関数なので、
/// 場所を名指しせずに「帯を作ったファイル」を拾える。
///
/// この関数を使わずに x 座標を自前で計算する帯（`about_dialog` のように幅が不揃いなもの）は
/// マーカーで拾えないので、[`MANUAL_BUTTON_ROWS`] に名指しで並べて同じ宣言を要求する。
///
/// **文書としての言及は帯ではない**（#1411）。`BUTTON_W` の doc コメントはこの関数を
/// 名指しして「幅を 2 か所に持つな」と書いてあるが、そこにも綴りが現れる。その位置では
/// `button_count_arg` が個数を取り出せず `None`（= 1 個ではない）に倒れるため、
/// **ボタンが 1 個しかないダイアログまで帯と誤認**していた。他の 2 つの検査と同じく
/// [`only_in_comment`] を通す——落とすのはコメント中の綴りだけなので、実際の呼び出しは
/// 従来どおり全部見る。
///
/// ただしこの除外で `about_dialog` は「帯を持つファイル」の集合から外れた。以前は
/// **doc コメントの言及だけで偶然拾われていた**（`GroupMember::Button` を消せば赤になった）
/// ので、名指しの一覧はその偶然を意図に置き換えたもの。走査そのものが死んだ場合に
/// 気付けるよう、拾えたファイル数の下限（[`MIN_DETECTED_BUTTON_ROWS`]）も併せて見る。
#[test]
fn a_row_of_buttons_declares_which_ones_continue_the_group() {
    let mut offenders = Vec::new();
    let mut detected = 0usize;
    let mut seen_manual = Vec::new();

    for (name, text) in dialog_sources() {
        if name == "dialog_helper.rs" {
            continue; // 帯を組む関数そのもの（個数は呼び出し側が決める）
        }
        let production = production_part(&text).join("\n");
        let has_marker_row = production.match_indices(BUTTON_ROW_MARKER).any(|(at, _)| {
            let line_start = production[..at].rfind('\n').map_or(0, |n| n + 1);
            let line_end = production[at..]
                .find('\n')
                .map_or(production.len(), |n| at + n);
            if only_in_comment(&production[line_start..line_end], at - line_start) {
                return false;
            }
            button_count_arg(&production[at..]).is_none_or(|count| count != "1")
        });
        if has_marker_row {
            detected += 1;
        }
        let is_manual = MANUAL_BUTTON_ROWS.contains(&name.as_str());
        if is_manual {
            seen_manual.push(name.clone());
        }
        if !has_marker_row && !is_manual {
            continue;
        }
        if BUTTON_ROW_DECLARATIONS
            .iter()
            .any(|d| production.contains(d))
        {
            continue;
        }
        offenders.push(name);
    }

    assert!(
        offenders.is_empty(),
        "ボタンを 2 個以上並べているのに、2 個目以降の `.group_member(GroupMember::Button)` が \
         書かれていない（矢印キーで隣のボタンへ移れなくなる。#1697）:\n{}",
        offenders.join("\n")
    );
    // 名指しの一覧が実在のファイルを指していること。改名・移設で綴りが外れると、
    // そのファイルは黙って無検査になる。
    seen_manual.sort();
    let mut expected: Vec<String> = MANUAL_BUTTON_ROWS.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        seen_manual, expected,
        "`MANUAL_BUTTON_ROWS` が実在しないファイルを指している（改名・移設の取り残し）"
    );
    // 陽性対照。走査が壊れて全ファイルが「帯ではない」に倒れても上の assert は緑になる。
    assert!(
        detected >= MIN_DETECTED_BUTTON_ROWS,
        "マーカーで帯と判定できたのが {detected} 件しかない（下限 {MIN_DETECTED_BUTTON_ROWS}）。\
         走査が壊れて何も見ていない可能性がある"
    );
}

/// `calc_right_aligned_buttons(...)` の 2 番目の引数（ボタンの個数）を返す。
///
/// 引数自身が `s(DIALOG_WIDTH, dpi)` のように括弧とカンマを含むので、**入れ子を数えて**
/// 最上位のカンマだけで割る（最初の `)` で切ると幅の引数の途中で切れる）。
fn button_count_arg(from_marker: &str) -> Option<&str> {
    let open = from_marker.find('(')?;
    let args = &from_marker[open + 1..];
    let end = matching_paren(args)?;
    let args = &args[..end];

    let mut depth = 0usize;
    let mut parts = Vec::new();
    let mut start = 0usize;
    for (i, c) in args.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(args[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(args[start..].trim());
    parts.get(1).copied()
}

/// `.class(` の直後から数えて、対応する `)` の位置を返す。
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}
