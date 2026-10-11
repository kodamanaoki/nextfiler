//! [`SearchQuery`] → Everything 1.4 の検索文字列（#651）。
//!
//! 写像は 2026-09-14 に開発機の Everything 1.4.1.1032 へ IPC で直接投げて確定した
//! （`docs/dev/development/search_backends.md` の「Everything バックエンド」に表がある）:
//!
//! | 条件 | Everything 構文 | 根拠 |
//! | --- | --- | --- |
//! | 基底配下 | `"C:\base\"`（末尾 `\` 付きの引用パス） | `\` を含む語は全パスに対して照合され、末尾 `\` で `C:\base2\` を弾ける |
//! | 名前の部分一致 | `"term"` | 引用内では `|` `!` `:` `<` `>` `.` が**全部リテラル**になる |
//! | 名前のワイルドカードマスク | `"*.docx"` | 引用内でも `*` / `?` はワイルドカードで**全名一致**＝`NameMatcher` のマスクと同じ（`"*.rs"` 711 件 = 走査と同数、`?` は 1 コードポイント、大小無視は非 ASCII も。2026-09-22 実測） |
//! | `type:<群>` | `ext:a;b;c` | `;` 区切りの複数拡張子 |
//! | `type:folder` / `type:file` | `folder:` / `file:` | |
//! | `after:YYYY-MM-DD` | `dm:>=YYYY-MM-DD` | ローカル時刻の 0 時から（`SearchMatcher` と同じ） |
//!
//! **引き受けない条件**は [`supports_query`] が偽を返し、レジストリが再帰走査へ進む:
//!
//! - マスク（`*` / `?` を含む語）のうち `;` か `[` を含むもの——引用内で両方リテラルになり
//!   （`"*.rs;*.ftl"` 0 件・`"[s]earch_query.rs"` 0 件を実測）、`NameMatcher` の OR / 文字集合と
//!   答えが違う。
//! - 前後に空白がある語（`NameMatcher::parse` は trim するが、Everything の引用句は空白を
//!   リテラルに読むので超集合にならない）。
//! - 語に `"` を含むもの。引用を閉じてしまう（Windows のファイル名には置けないので、
//!   一致する行が無いと分かっている語でもある）。
//! - `type:` の生の拡張子に `;` `|` `!` `<` `>` `"` `*` `?` `:` 空白 `\` を含むもの。`ext:` の値は
//!   引用で守れず、`;` は複数拡張子の区切りとして読まれる（`type:foo;bar` → 「`foo` または `bar`」）。
//! - `content:`。Everything 1.4 の `content:` は索引でなく実読みで、走査と同じ速さにしかならない。
//! - `empty:folders`。「実質空」は配下の再帰的な構成を見ないと決まらず、索引に無い。
//! - 正規表現の語（`m/…/`）。Everything にも正規表現モードはあるが方言が別（`regex:` 接頭辞・
//!   構文が `regex` クレートと一致しない）ので、走査の `regex` クレートと答えが揃わない。
//!
//! `tag:` は索引へ送らない。付与表はローカルの `tags.toml` にあり、`SearchFileSystem` が
//! どの集め方でも同じ述語（`ItemFilter`）で照合する（#1319 の規約）。メタデータ条件（`width:` 等,
//! #2572）も同じ扱いで、索引へは送らず後段で実ファイルを読んで絞る（送る語は超集合のまま）。

use crate::domain::name_matcher::{is_mask, is_regex};
use crate::domain::virtual_path::{FileTypeGroup, SearchQuery, TypeFilter};
use std::path::Path;

/// 長パス接頭辞。Everything はこれを知らない（索引のパスは `C:\...` の形）。
const EXTENDED_PATH_PREFIX: &str = r"\\?\";

/// 引用を閉じてしまう文字。
const QUOTE: char = '"';

/// マスク（`*` / `?` を含む語）に現れると、引用内でも `NameMatcher` と答えが変わる文字
/// （`;` は OR にならずリテラル、`[` は文字集合にならずリテラル。実測は moduledoc 参照）。
const MASK_UNMAPPABLE: [char; 2] = [';', '['];

/// `ext:` の値の中で Everything が演算子として読む文字（`;` は複数拡張子の区切り、残りは
/// 検索文字列全体の演算子・関数・引用・ワイルドカード・空白）。`ext:` は引用で守れないので、
/// これを含む拡張子は表せない——`type:foo;bar` を `ext:foo;bar` に写すと「`foo` または
/// `bar`」になり、走査なら一致する `x.foo;bar` が候補にすら来ない（PR#2096 のレビュー指摘）。
const EXT_OPERATORS: [char; 12] = [';', '|', '!', '<', '>', '"', '*', '?', ':', ' ', '\t', '\\'];

/// 条件 `query` を索引の構文で正確に表せるか。モジュールの説明にある「引き受けない条件」の
/// いずれかに当たれば偽。
pub fn supports_query(query: &SearchQuery) -> bool {
    let term = query.term.as_str();
    !term.contains(QUOTE)
        && term.trim() == term
        && !(is_mask(term) && term.contains(MASK_UNMAPPABLE))
        && !is_regex(term)
        && query.content.is_empty()
        && !query.empty_folders
        && !matches!(&query.file_type, Some(TypeFilter::Extension(ext)) if ext.contains(EXT_OPERATORS))
}

/// 基底の**索引上の綴り**を末尾 `\` 付きで返す（`C:\base` → `C:\base\`、`C:\` → `C:\`、
/// `\\?\C:\x` → `C:\x\`）。検索文字列の先頭に置くのも、返った行が基底の内側かを見るのも
/// この値で行う——別々に導くと片方だけ `\\?\` を剥がし忘れる。
pub fn base_prefix(base: &Path) -> String {
    let raw = base.to_string_lossy();
    let raw = raw.strip_prefix(EXTENDED_PATH_PREFIX).unwrap_or(&raw);
    let mut prefix = raw.replace('/', "\\");
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    prefix
}

/// `base` 配下を `query` で引く Everything の検索文字列。
///
/// 呼び出し元は [`supports_query`] が真のときだけ呼ぶ。偽の条件を渡しても panic はせず、
/// 表せない部分（`content:` 等）を黙って落とした文字列になる——それを「一致した」として
/// 出さないために `supports_query` を先に見る規約にしている。
///
/// マスクも引用のまま渡す。引用内でもワイルドカードが効く（実測）。
pub fn build_search(base: &Path, query: &SearchQuery) -> String {
    let mut parts: Vec<String> = vec![format!("\"{}\"", base_prefix(base))];
    if !query.term.is_empty() {
        parts.push(format!("\"{}\"", query.term));
    }
    match &query.file_type {
        Some(TypeFilter::Group(FileTypeGroup::Folder)) => parts.push("folder:".to_string()),
        Some(TypeFilter::Group(FileTypeGroup::File)) => parts.push("file:".to_string()),
        Some(TypeFilter::Group(group)) => {
            parts.push(format!("ext:{}", group.extensions().join(";")));
        }
        Some(TypeFilter::Extension(ext)) => parts.push(format!("ext:{ext}")),
        None => {}
    }
    if let Some(date) = query.modified_since {
        parts.push(format!("dm:>={}", date.format("%Y-%m-%d")));
    }
    parts.join(" ")
}
