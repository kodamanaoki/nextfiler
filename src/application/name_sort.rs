//! ファイル名の並べ替え規則（#1357）。連番を数値として比較する「自然順」を提供する。
//!
//! 既定の名前ソートは小文字化した名前の辞書順で、`1.txt` / `10.txt` / `2.txt` の順に並ぶ。
//! Explorer は `StrCmpLogicalW` による自然順が既定で、`1 / 2 / 10` に並ぶ。本モジュールは
//! その順序を**自前で**実装する。
//!
//! # `StrCmpLogicalW` を直接呼ばない理由
//!
//! 100 万件のソートは 2000 万回規模の比較になる。1 回ごとに shlwapi の関数を呼ぶと、
//! 事前計算済みキーで 300ms 台に収めた既存のソート（#540）が桁で悪化する。代わりに
//! [`natural_key`] で**バイト列の辞書順が自然順に一致する照合キー**を 1 アイテムにつき
//! 1 回だけ作り、比較そのものは `memcmp` 相当に保つ。
//!
//! 規則は実機の `StrCmpLogicalW` を実測して合わせた（`natural_matches_strcmplogicalw`
//! テストが Windows 実 API を参照実装として突き合わせる）。ただし `StrCmpLogicalW` の
//! 挙動は文書化された契約ではないため、本モジュールが約束するのは以下の規則そのものであり、
//! 「あらゆる入力で `StrCmpLogicalW` と同一」ではない。
//!
//! # 順序の規則
//!
//! 小文字化した名前を「ASCII 数字の連続（数字ラン）」と「それ以外の文字」に分けて先頭から比較する。
//!
//! - 数字ラン同士は**数値として**比較する（`2 < 10`）。
//! - 数値が等しいときは**先行ゼロが多い方を先**にする（`001 < 01 < 1`）。
//! - 数字ランと非数字文字は、数字が `'0'..='9'` の序数帯を占めるものとして比較する
//!   （`a! < a1 < ab`）。
//! - 大文字小文字は区別しない（呼び出し側が小文字化した名前を渡す）。
//! - ASCII 数字だけを数字として扱う（全角数字・漢数字は普通の文字）。

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// 自然順ソートが有効か。**プロセス全体で 1 つ**。
///
/// アプリ全体に効く 1 つの設定（`[sort] natural`）で、列挙ワーカースレッドの
/// [`sort_in_display_order`](crate::application::item_model::sort_in_display_order) からも
/// UI スレッドのモデル構築からも読む必要がある。両者が別々にフラグを受け取る形にすると、
/// 食い違ったときに「列挙結果は自然順・モデルは辞書順」となり、差分挿入の二分探索が
/// 依存する不変条件（`order` が現在の比較関数で整列済み）が静かに壊れる。単一の
/// ソースに寄せることで構造的に食い違わないようにする。言語設定
/// （`infrastructure::i18n::LOADER`）と同じ位置づけ。
/// 初期値は設定の既定値と同じ（設定を読み込む前に走るコードが別の既定で動かないように）。
static NATURAL_SORT: AtomicBool = AtomicBool::new(crate::domain::config::DEFAULT_NATURAL_SORT);

/// 自然順ソートが有効か。
pub fn natural_sort_enabled() -> bool {
    NATURAL_SORT.load(AtomicOrdering::Relaxed)
}

/// 自然順ソートの有効/無効を設定する。起動時の設定反映と、設定ダイアログでの変更時に呼ぶ。
///
/// 既に構築済みのモデルは自分が作られた時点のモードを保持し続ける（キーの作り方が変わるため）。
/// 表示へ反映するには、呼び出し側が各モデルの `set_natural_sort` を呼ぶか一覧を作り直す。
pub fn set_natural_sort_enabled(enabled: bool) {
    NATURAL_SORT.store(enabled, AtomicOrdering::Relaxed);
}

/// テストの間だけ自然順の有効/無効を固定する RAII ガード。
///
/// フラグはプロセス全体で 1 つなので、モデルを作るテストは互いに影響し合う（`cargo test` は
/// 同一プロセスの複数スレッドでテストを並列実行する）。このガードは専用の `Mutex` で
/// **フラグを触るテスト同士を直列化**し、`Drop` で元の値へ戻す。フラグを読むだけの
/// テストは対象外なので、モデルを作るテストは既定値（ON）を前提に書いてよい。
#[cfg(test)]
pub(crate) struct NaturalSortGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl NaturalSortGuard {
    /// 自然順を `natural` に固定する。ガードが生きている間、他のガードは待たされる。
    pub(crate) fn set(natural: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // 別のテストが panic して毒されていても、守っているのは単なる bool なので続行できる。
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = natural_sort_enabled();
        set_natural_sort_enabled(natural);
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for NaturalSortGuard {
    fn drop(&mut self) {
        set_natural_sort_enabled(self.previous);
    }
}

/// 名前の照合キーを作る。`name_lower` は**小文字化済み**の名前。
///
/// 返すバイト列の辞書順がモジュール冒頭の規則どおりの順序になる。`natural` が偽なら
/// 小文字名のバイト列そのもの（＝従来の `String` 比較と同一順序）を返すので、
/// 自然順 OFF の並びは #1357 以前と完全に一致する。
///
/// 引数を借用でなく所有で取るのは、OFF のときに小文字名をそのまま作り替えて余分な
/// アロケートを増やさないため（この関数は 100 万件のキャッシュキー生成から呼ばれる）。
pub fn name_sort_key(name_lower: String, natural: bool) -> Box<[u8]> {
    if natural {
        natural_key(&name_lower)
    } else {
        name_lower.into_bytes().into_boxed_slice()
    }
}

/// 小文字化済みの名前から自然順の照合キーを作る。
///
/// # 符号化
///
/// 非数字のバイトはそのまま写す（UTF-8 のバイト順はコードポイント順なので、非 ASCII も
/// 従来どおりの順序を保つ）。数字ラン 1 つは次の 4 要素で符号化する:
///
/// | 要素 | 目的 |
/// | --- | --- |
/// | `0x30`（`'0'`） | 数字帯マーカー。非数字文字とは**このバイトで**比較されるので、数字ランが `'0'..='9'` の序数帯に収まる |
/// | 有効桁数（昇順符号化） | 先行ゼロを除いた桁数。桁数が違えば数値の大小が決まる（`2` < `10`） |
/// | 有効桁の ASCII | 桁数が同じなら辞書順＝数値順 |
/// | 先行ゼロ数（降順符号化） | 値が等しいときのタイブレーク。多い方を先にする（`001` < `01` < `1`） |
///
/// 長さは 1 バイトに収めず [`push_len_asc`] / [`push_len_desc`] の可変長符号化で書くため、
/// 桁数や先行ゼロが 255 を超えても順序が壊れない。
pub fn natural_key(name_lower: &str) -> Box<[u8]> {
    let bytes = name_lower.as_bytes();
    // 数字ランは「マーカー + 長さ + 桁 + タイブレーク」で元より 3 バイトほど増える。
    let mut out = Vec::with_capacity(bytes.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let run = &bytes[start..i];
            let sig_start = run.iter().position(|b| *b != b'0').unwrap_or(run.len());
            let (zeros, sig) = (sig_start, &run[sig_start..]);
            out.push(b'0');
            push_len_asc(&mut out, sig.len());
            out.extend_from_slice(sig);
            push_len_desc(&mut out, zeros);
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out.into()
}

/// 長さ `n` を「大きいほどバイト列が大きい」可変長で書く。`0xFF` を `n / 255` 個並べ、
/// 最後に余り 1 バイト。`254` → `[0xFE]` / `255` → `[0xFF, 0x00]` のように、境界でも単調。
fn push_len_asc(out: &mut Vec<u8>, mut n: usize) {
    while n >= 255 {
        out.push(0xFF);
        n -= 255;
    }
    out.push(n as u8);
}

/// [`push_len_asc`] の各バイトを反転して書く（＝「大きいほどバイト列が**小さい**」）。
/// 先行ゼロは多い方を先に置くため、降順の符号化が要る。
fn push_len_desc(out: &mut Vec<u8>, mut n: usize) {
    while n >= 255 {
        out.push(0x00);
        n -= 255;
    }
    out.push(!(n as u8));
}

/// 小文字化済みの 2 つの名前を自然順で比較する。[`natural_key`] を作らずに済ませたい
/// 呼び出し側（キーを持たないツリー、#1357）のための逐次版。
///
/// `natural_cmp(a, b) == natural_key(a).cmp(&natural_key(b))` が常に成り立つ
/// （`natural_cmp_agrees_with_natural_key` が突き合わせる）。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    loop {
        match (ab.get(i), bb.get(j)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&x), Some(&y)) => {
                let (dx, dy) = (x.is_ascii_digit(), y.is_ascii_digit());
                if dx && dy {
                    let (ord, ni, nj) = cmp_digit_run(ab, i, bb, j);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    i = ni;
                    j = nj;
                } else {
                    // 片方だけが数字なら、数字側を帯の先頭 `'0'` として比較する
                    // （非数字が `'0'..='9'` になることはないので必ず決着する）。
                    let cx = if dx { b'0' } else { x };
                    let cy = if dy { b'0' } else { y };
                    match cx.cmp(&cy) {
                        Ordering::Equal => {
                            i += 1;
                            j += 1;
                        }
                        ord => return ord,
                    }
                }
            }
        }
    }
}

/// `ab[i..]` と `bb[j..]` の先頭にある数字ラン同士を比較し、`(結果, ラン直後の i, ラン直後の j)`
/// を返す。呼び出し側は両方が数字であることを確認済みであること。
fn cmp_digit_run(ab: &[u8], i: usize, bb: &[u8], j: usize) -> (Ordering, usize, usize) {
    let ea = run_end(ab, i);
    let eb = run_end(bb, j);
    let (za, sa) = split_zeros(&ab[i..ea]);
    let (zb, sb) = split_zeros(&bb[j..eb]);
    // 有効桁数 → 有効桁の辞書順（＝数値の大小）→ 先行ゼロ数の降順。
    let ord = sa
        .len()
        .cmp(&sb.len())
        .then_with(|| sa.cmp(sb))
        .then_with(|| zb.cmp(&za));
    (ord, ea, eb)
}

/// `bytes[from..]` の数字ランの終端（最初の非数字の位置、無ければ末尾）。
fn run_end(bytes: &[u8], from: usize) -> usize {
    let mut k = from;
    while k < bytes.len() && bytes[k].is_ascii_digit() {
        k += 1;
    }
    k
}

/// 数字ランを `(先行ゼロの数, 有効桁)` に分ける。全部ゼロなら有効桁は空。
fn split_zeros(run: &[u8]) -> (usize, &[u8]) {
    let z = run.iter().position(|b| *b != b'0').unwrap_or(run.len());
    (z, &run[z..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 規則の検証・2 実装の突き合わせ・`StrCmpLogicalW` との照合で共用するコーパス。
    /// 数字ランの位置・桁数・先行ゼロ・非数字との境界・非 ASCII を一通り含める。
    const CORPUS: &[&str] = &[
        "",
        "a",
        "b",
        "z",
        "a!",
        "a1",
        "a2",
        "a9",
        "a10",
        "a11",
        "a100",
        "ab",
        "a1b",
        "a01b",
        "a001b",
        "a0001b",
        "a1b1",
        "a1b01",
        "a01b1",
        "a01b01",
        "0",
        "00",
        "000",
        "1",
        "01",
        "001",
        "2",
        "02",
        "9",
        "10",
        "099",
        "100",
        "file",
        "file1",
        "file2",
        "file10",
        "file20",
        "file9",
        "file 1",
        "file 10",
        "file-1",
        "file_1",
        "file_10.txt",
        "file_2.txt",
        "test_001.txt",
        "test_2.txt",
        "v1.9",
        "v1.10",
        "v1.9.1",
        "1e10",
        "2e2",
        "第1章",
        "第10章",
        "第2章",
        "１０",
        "９",
        "ｆile1",
    ];

    /// 照合キーの辞書順が [`natural_cmp`] と一致する。
    ///
    /// 逐次比較（ツリー）と照合キー（一覧）は同じ規則の別実装なので、片方だけ直すと
    /// 一覧とツリーで並びが食い違う。全ペアで突き合わせて drift を防ぐ。
    #[test]
    fn natural_cmp_agrees_with_natural_key() {
        for a in CORPUS {
            let ka = natural_key(a);
            for b in CORPUS {
                let kb = natural_key(b);
                assert_eq!(
                    natural_cmp(a, b),
                    ka.cmp(&kb),
                    "natural_cmp と natural_key が食い違う: {a:?} vs {b:?}"
                );
            }
        }
    }

    /// 規則そのもの。数値比較・先行ゼロのタイブレーク・数字と非数字の境界。
    #[test]
    fn digit_runs_compare_as_numbers() {
        let cases: &[(&str, &str, Ordering)] = &[
            // 数値として比較する（辞書順なら "a10" < "a2"）。
            ("a2", "a10", Ordering::Less),
            ("file9", "file10", Ordering::Less),
            ("v1.9", "v1.10", Ordering::Less),
            // 値が等しいときは先行ゼロが多い方が先。
            ("001", "01", Ordering::Less),
            ("01", "1", Ordering::Less),
            ("a0001b", "a1b", Ordering::Less),
            ("000", "00", Ordering::Less),
            // 数字ランは '0'..='9' の序数帯を占める。
            ("a!", "a1", Ordering::Less),
            ("a1", "ab", Ordering::Less),
            ("a 1", "a1", Ordering::Less),
            // 前方一致・空。
            ("a", "a1", Ordering::Less),
            ("", "a", Ordering::Less),
            ("a1", "a1", Ordering::Equal),
            // Issue 本文の As/R 例は Explorer（StrCmpLogicalW）では逆向きになる。
            ("test_2.txt", "test_001.txt", Ordering::Greater),
            // ASCII 数字だけを数字として扱う（全角は普通の文字）。
            ("１０", "９", Ordering::Less),
        ];
        for (a, b, want) in cases {
            assert_eq!(natural_cmp(a, b), *want, "natural_cmp({a:?}, {b:?})");
            assert_eq!(
                natural_key(a).cmp(&natural_key(b)),
                *want,
                "natural_key({a:?}) vs natural_key({b:?})"
            );
        }
    }

    /// 255 を超える桁数・先行ゼロでも順序が壊れない（長さの可変長符号化の境界）。
    #[test]
    fn long_digit_runs_keep_their_order() {
        for (la, lb) in [(254, 255), (255, 256), (509, 510), (1, 300)] {
            let a = "1".repeat(la);
            let b = "1".repeat(lb);
            assert_eq!(natural_cmp(&a, &b), Ordering::Less, "桁数 {la} vs {lb}");
            assert_eq!(natural_key(&a).cmp(&natural_key(&b)), Ordering::Less);
        }
        // 先行ゼロは多い方が先。値は同じ 1。
        for (za, zb) in [(254, 255), (255, 256), (509, 510), (1, 300)] {
            let a = format!("{}1", "0".repeat(za));
            let b = format!("{}1", "0".repeat(zb));
            assert_eq!(
                natural_cmp(&a, &b),
                Ordering::Greater,
                "先行ゼロ {za} vs {zb}"
            );
            assert_eq!(natural_key(&a).cmp(&natural_key(&b)), Ordering::Greater);
        }
    }

    /// 自然順 OFF の照合キーは小文字名そのもの（＝#1357 以前の `String` 比較と同一順序）。
    #[test]
    fn disabled_key_is_the_plain_lowercase_name() {
        for s in CORPUS {
            assert_eq!(&*name_sort_key(s.to_string(), false), s.as_bytes());
        }
        for a in CORPUS {
            for b in CORPUS {
                assert_eq!(
                    name_sort_key(a.to_string(), false).cmp(&name_sort_key(b.to_string(), false)),
                    a.cmp(b),
                    "OFF の順序が素の辞書順と食い違う: {a:?} vs {b:?}"
                );
            }
        }
    }

    /// コーパス全体を並べ替えても矛盾しない（全順序である）ことの確認。
    #[test]
    fn natural_order_is_a_total_order() {
        for a in CORPUS {
            for b in CORPUS {
                assert_eq!(
                    natural_cmp(a, b),
                    natural_cmp(b, a).reverse(),
                    "反対称性が崩れている: {a:?} vs {b:?}"
                );
                for c in CORPUS {
                    if natural_cmp(a, b).is_le() && natural_cmp(b, c).is_le() {
                        assert!(
                            natural_cmp(a, c).is_le(),
                            "推移律が崩れている: {a:?} <= {b:?} <= {c:?}"
                        );
                    }
                }
            }
        }
    }

    /// 数字ランを `#` に潰した「骨格」。数字を除いた部分が同一で、かつ数字ランの位置も
    /// 同じ名前同士を見分けるために使う（`"a1b"` → `"a#b"` / `"ab1"` → `"ab#"`）。
    fn skeleton(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut in_digits = false;
        for c in s.chars() {
            if c.is_ascii_digit() {
                if !in_digits {
                    out.push('#');
                    in_digits = true;
                }
            } else {
                out.push(c);
                in_digits = false;
            }
        }
        out
    }

    /// Windows の `StrCmpLogicalW`（Explorer の並びの実装）を参照実装として突き合わせる。
    ///
    /// **骨格が同じ組**——つまり数字ランの中身だけが違う名前同士——に限って比較する。
    /// #1357 が変えるのは数字ランの扱いだけで、そこが Explorer と一致していることがこの
    /// Issue の目標だから。
    ///
    /// 骨格が違う組を外すのは、`StrCmpLogicalW` の**非数字部分**が Windows の言語的照合
    /// （`CompareStringW` 相当）で、コードポイント順ではないため。実測で確認した食い違い:
    ///
    /// | 組 | `StrCmpLogicalW` | コードポイント順 |
    /// | --- | --- | --- |
    /// | `"file1"` / `"file-1"` | `file1 < file-1` | `file-1 < file1`（`-` は `0x2D`） |
    /// | `"a"` / `"１０"` | `１０ < a` | `a < １０`（全角は `0xEF..`） |
    ///
    /// NextFiler の名前ソートは #1357 の前後を通じてコードポイント順であり、ここを変えるのは
    /// 全ロケール照合の導入という別の話になる。つまり本モジュールが約束するのはモジュール
    /// 冒頭の規則であって、`StrCmpLogicalW` とのあらゆる入力での一致ではない。
    #[test]
    fn natural_matches_strcmplogicalw_when_only_digits_differ() {
        use windows::core::HSTRING;
        let mut compared = 0;
        for a in CORPUS {
            let ha = HSTRING::from(*a);
            for b in CORPUS {
                if skeleton(a) != skeleton(b) {
                    continue;
                }
                let hb = HSTRING::from(*b);
                let want = unsafe {
                    windows::Win32::UI::Shell::StrCmpLogicalW(
                        windows::core::PCWSTR(ha.as_ptr()),
                        windows::core::PCWSTR(hb.as_ptr()),
                    )
                };
                assert_eq!(
                    natural_cmp(a, b),
                    want.cmp(&0),
                    "StrCmpLogicalW と食い違う: {a:?} vs {b:?}"
                );
                compared += 1;
            }
        }
        // 骨格判定を壊して「1 組も比較しないので緑」になるのを防ぐ。
        assert!(compared > 100, "参照照合した組が少なすぎる: {compared}");
    }
}
