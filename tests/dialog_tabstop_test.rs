//! ダイアログのコントロールが Tab 巡回から外れるのを、書き方の側で防げていることを検証する（#1682）。
//!
//! #1665（共通ヘルパーの OK / キャンセル）と #1682（ヘルパーを使わない 25 か所）は同じ事故だった
//! ——`WS_TABSTOP` を `.style()` の一部として手で書く決まりだったので、書き忘れが黙って通った。
//! しかも「対話コントロールなのに連鎖内に `WS_TABSTOP` が無い」を機械で数えても使えない。
//! スタイルを変数へ組んでから `.style(edit_style)` と渡す書き方（`sftp_connect_dialog.rs` ほか）を
//! 拾えず、**変数側には付いている**ものを偽陽性として数えるからだった。
//!
//! そこで `ControlBuilder` は `WS_TABSTOP` を**クラスから自動で付ける**ようにし、外すときだけ
//! `.no_tab_stop(理由)` を書く形にした。ここで縛るのはその前提——`.style()` へ `WS_TABSTOP` を
//! 書き戻す裏口が開いていないこと（`the_style_bag_no_longer_carries_a_tab_stop`）と、クラスが
//! ビルダーの判断できる形で渡されていること（`every_class_is_one_the_builder_can_judge`）の 2 つ。
//! 場所を名指ししないので、次に足されるダイアログにもそのまま効く。
//!
//! 「付けたビットが実際にウィンドウへ乗るか」は
//! `src/presentation/dialogs/control_builder.rs` の単体テストが実物の `HWND` で測っている。

use std::fs;
use std::path::{Path, PathBuf};

/// 検査対象。`ControlBuilder` の呼び出しはすべてこの下にある。
const DIALOGS_DIR: &str = "src/presentation/dialogs";

/// `WS_TABSTOP` を書いてよい唯一の場所（自動付与の実装そのもの）。
const TAB_STOP_OWNER: &str = "control_builder.rs";

/// `.class()` へ渡してよい値。ビルダーは**クラス名**で巡回対象かを決めるので、
/// ここに無い形（変数渡しなど）が現れたら判断が効かなくなる。増やすときは
/// `control_builder.rs` の `TAB_STOP_CLASSES` を一緒に見直すこと。
const KNOWN_CLASSES: [&str; 9] = [
    "w!(\"BUTTON\")",
    "w!(\"EDIT\")",
    "w!(\"COMBOBOX\")",
    "w!(\"LISTBOX\")",
    "w!(\"STATIC\")",
    "w!(\"msctls_progress32\")",
    "WC_LISTVIEWW",
    "WC_TREEVIEWW",
    "UPDOWN_CLASS",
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
fn production_part(text: &str) -> Vec<&str> {
    let all: Vec<&str> = text.lines().collect();
    let cut = all.windows(2).position(|w| {
        w[0].trim_start().starts_with("#[cfg(test)]") && w[1].trim_start().starts_with("mod ")
    });
    match cut {
        Some(i) => all[..i].to_vec(),
        None => all,
    }
}

/// 行のその位置がコメントの中か。文書としての言及は禁じない。
fn only_in_comment(line: &str, needle_at: usize) -> bool {
    line.find("//").is_some_and(|c| c < needle_at)
}

/// `WS_TABSTOP` を `.style()` へ書き戻せてしまうと、変数に隠れて判別できない元の状態に戻る。
/// 自動付与と二重になっても動いてしまうぶん、気付く機会が無い。
#[test]
fn the_style_bag_no_longer_carries_a_tab_stop() {
    let mut offenders = Vec::new();

    for (name, text) in dialog_sources() {
        if name == TAB_STOP_OWNER {
            continue;
        }
        for (i, line) in production_part(&text).into_iter().enumerate() {
            let Some(at) = line.find("WS_TABSTOP") else {
                continue;
            };
            if only_in_comment(line, at) {
                continue;
            }
            offenders.push(format!("{name}:{}: {}", i + 1, line.trim()));
        }
    }

    assert!(
        offenders.is_empty(),
        "`WS_TABSTOP` は `ControlBuilder` がクラスから付ける。\
         スタイルへ書かず、外したいときだけ `.no_tab_stop(理由)` を使うこと:\n{}",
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
