//! ファイル分割の「サイズ指定」と「パート名」の規約（#868）。
//!
//! 分割・結合はアーカイブ形式を持たない**純粋なバイト操作**なので、決めることは 2 つしかない。
//!
//! 1. 1 パートを何バイトにするか（[`parse_split_size`] とプリセット [`PRESETS`]）
//! 2. パートにどんな名前を付けるか（[`part_name`] と [`parse_part_name`]）
//!
//! どちらもここが単一ソースで、分割側（生成）と結合側（解析）が同じ規約を共有する。片方だけを
//! 直すと「自分で分割したものしか結合できない」状態になり、往復テストは緑のまま通ってしまう。

/// パート連番の最小桁数。`.001` から始まる 3 桁ゼロ埋めで、7-Zip / HJSplit と同じ綴り。
///
/// 桁を足さずに 999 を超えたら `.1000` と自然に伸びる（ゼロ埋めは**最小**桁数であって固定
/// 幅ではない）。数値として解釈するので、伸びた側も [`parse_part_name`] がそのまま読める。
pub const PART_DIGITS: usize = 3;

/// 1 回の分割で作ってよいパート数の上限。
///
/// 上限そのものに意味があるのではなく、**単位の打ち間違いを事故にしない**ためにある。
/// 「10 MB」のつもりで `10` と打つと 10 バイト刻みになり、1 MB のファイルでも 10 万個の
/// ファイルが生まれる。5 桁に収まる範囲（99,999）なら、100 GB を 10 MB 刻みで割る
/// ような現実的な指定は通り、桁を取り違えた指定だけが弾かれる。
pub const MAX_PARTS: u64 = 99_999;

/// 分割サイズのプリセットを **1 か所** から生成する。
///
/// 各行の `$expr` は**そのまま [`parse_split_size`] に通る式**で、バイト数はプリセット表に
/// 別途書かない。「表示は 1440 KB なのに値は別」というずれが原理的に起きないようにするための
/// 規約で、コンボが編集可能（プリセットを選んでも手で書いても同じ文字列が確定値になる）で
/// あることとも一貫する。
///
/// `$note` は用途の注記の i18n キー。表示は `1440 KB (フロッピー)` のように組み立てるが、
/// [`parse_split_size`] は `(` 以降を読み飛ばすので、注記が翻訳されても値は変わらない。
/// 注記を持たないプリセットは `_` を書く。
macro_rules! split_presets {
    ($( $expr:literal => $note:tt );* $(;)?) => {
        /// UI のドロップダウンに出す分割サイズの候補（宣言順）。
        pub const PRESETS: &[SplitPreset] = &[
            $( SplitPreset { expr: $expr, note_key: split_presets!(@note $note) }, )*
        ];
    };
    (@note _) => { None };
    (@note $key:literal) => { Some($key) };
}

/// プリセット 1 件。`expr` が値の唯一の出どころで、`note_key` は表示のためだけにある。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitPreset {
    /// サイズ式（[`parse_split_size`] が読める綴り）。
    pub expr: &'static str,
    /// 用途の注記の i18n キー。注記なしは `None`。
    pub note_key: Option<&'static str>,
}

split_presets! {
    "1440 KB" => "split-size-note-floppy";
    "10 MB"   => "split-size-note-mail";
    "100 MB"  => _;
    "700 MB"  => "split-size-note-cd";
    "2 GB"    => _;
    // FAT32 の 1 ファイル上限は 4 GiB - 1 バイトなので、`4 GB` ちょうどでは 1 バイト超える。
    // 4095 MiB なら確実に収まり、桁を落とさずに済む。
    "4095 MB" => "split-size-note-fat32";
}

impl SplitPreset {
    /// ドロップダウンに出す 1 行。注記があれば `1440 KB (フロッピー)` の形に組む。
    ///
    /// 選ぶとこの文字列がそのまま編集欄へ入るため、[`parse_split_size`] が読める形を保つこと
    /// （注記は括弧の中に置き、パーサー側が読み飛ばす）。
    ///
    /// 注記の**訳文は呼び出し側が解決して渡す**。`label_key` を返して presentation 側で
    /// [`tr`](crate::infrastructure::i18n::tr) を引くのは
    /// [`SyncStatus`](crate::domain::sync_status::SyncStatus) や
    /// [`OverlayState`](crate::domain::overlay_state::OverlayState) と同じ規約で、domain が
    /// i18n（infrastructure）へ依存しないようにするため。
    pub fn display_with_note(self, note: Option<&str>) -> String {
        match note {
            Some(note) if !note.is_empty() => format!("{} ({note})", self.expr),
            _ => self.expr.to_string(),
        }
    }

    /// このプリセットのバイト数。式は自分で書いたものなので必ず解釈できる。
    pub fn bytes(self) -> u64 {
        parse_split_size(self.expr).expect("プリセットの式は parse_split_size が読める綴りに保つ")
    }
}

/// 既定で選ばれるプリセット（初回に編集欄へ入る値）。
pub const DEFAULT_PRESET_INDEX: usize = 1;

/// サイズ指定の文字列をバイト数へ変換する。読めない・0 以下・過大なら `None`。
///
/// 受け付ける綴り:
///
/// - 単位なしの整数（`1048576`）は**バイト**として読む
/// - `K` / `KB` / `KIB` / `M` / `MB` / `MIB` / `G` / `GB` / `GIB` / `B`（大小問わず）
/// - 小数（`1.5 GB`）
/// - 数と単位の間の空白は任意
/// - `(` 以降は注記として読み飛ばす（プリセットの `700 MB (CD-R)` をそのまま受けるため）
///
/// **接頭辞は 1024 進**である。ファイルマネージャーのサイズ表示（`presentation::utils::format_size`）
/// が 1024 進なので、そこに出ている数字をそのまま打てるほうが迷わない。`KB` と `KiB` を
/// 区別しないのも同じ理由で、区別してもユーザーが得るものが無い。
pub fn parse_split_size(input: &str) -> Option<u64> {
    // 注記（`(...)`）を落としてから読む。プリセットの表示文字列がそのまま確定値になるため、
    // ここを通らないと「選んだだけで読めない値」になる。
    let head = input.split('(').next().unwrap_or("").trim();
    if head.is_empty() {
        return None;
    }

    // 数字部と単位部へ割る。区切りは「最初に現れた数値でない文字」。
    let split_at = head
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(head.len());
    let (number, unit) = head.split_at(split_at);
    let number: f64 = number.trim().parse().ok()?;
    if !number.is_finite() || number <= 0.0 {
        return None;
    }

    let multiplier: u64 = match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "K" | "KB" | "KIB" => 1024,
        "M" | "MB" | "MIB" => 1024 * 1024,
        "G" | "GB" | "GIB" => 1024 * 1024 * 1024,
        _ => return None,
    };

    let bytes = number * multiplier as f64;
    // u64 の表現範囲に収まり、かつ 1 バイト以上であること。`as u64` は範囲外で飽和するため
    // （丸めではなく黙った切り詰めになる）、キャストの前に判定する。
    if bytes < 1.0 || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes as u64)
}

/// `base` の `index` 番目（1 始まり）のパート名。`index` が 3 桁に満たなければゼロ埋めする。
///
/// `base` は**元ファイルの実名そのもの**で、拡張子は落とさない（`report.pdf` →
/// `report.pdf.001`）。落とすと結合時に拡張子を復元できず、`report` という名前のファイルが
/// できてしまう。
pub fn part_name(base: &str, index: u64) -> String {
    format!("{base}.{index:0width$}", width = PART_DIGITS)
}

/// パート名を `(基底名, 連番)` へ分解する。パート名に見えなければ `None`。
///
/// 連番と認めるのは**最後の `.` 以降がすべて ASCII 数字**で、桁数が [`PART_DIGITS`] 以上の
/// ときだけ。`report.pdf` や `photo.2026` を誤ってパートと見なさないための下限で、
/// 999 を超えて桁が伸びた `.1000` もそのまま読める。
///
/// **番号の範囲は `1..=`[`MAX_PARTS`]**。分割は `.001` から始めて上限を超えるパートを作らない
/// ので、その外側の番号はこの規約で作られた連番ではない。どちら側も、外すと結合が黙って
/// 壊れる（#868 レビュー P2）:
///
/// - 上限が無いと、`x.999999999999` のような名前が結合側で「その番号まで揃っているか」の
///   走査範囲になり、欠番エラーへ到達する前に巨大な確保でプロセスごと落ちる。
/// - 下限が無いと、`x.000` が `(x, 0)` として通る。結合の最大番号が 0 になり、突き合わせの
///   `1..=0` が空回りして**入力を 1 件も読まないまま空ファイルを作り、成功として返す**。
pub fn parse_part_name(name: &str) -> Option<(&str, u64)> {
    let (base, digits) = name.rsplit_once('.')?;
    if base.is_empty() || digits.len() < PART_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let index: u64 = digits.parse().ok()?;
    (1..=MAX_PARTS).contains(&index).then_some((base, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// プリセットの表示文字列は**そのまま確定値になる**ので、注記付きでも読めなければならない。
    /// ここが落ちるとき、UI では「候補を選んだのにサイズが不正と言われる」形で出る。
    #[test]
    fn every_preset_display_string_parses_back_to_its_own_bytes() {
        for preset in PRESETS {
            let from_expr = parse_split_size(preset.expr);
            assert!(
                from_expr.is_some(),
                "プリセットの式 '{}' が読めない",
                preset.expr
            );
            // 訳文は言語で変わるので、括弧の中に何が入っても値が変わらないことを見る。
            for note in ["フロッピー", "Floppy disk (2HD)", ""] {
                assert_eq!(
                    parse_split_size(&preset.display_with_note(Some(note))),
                    from_expr,
                    "プリセット '{}' は注記 {note:?} 付きの表示からも同じ値へ戻ること",
                    preset.expr
                );
            }
            assert_eq!(parse_split_size(&preset.display_with_note(None)), from_expr);
            assert_eq!(preset.bytes(), from_expr.unwrap());
        }
    }

    #[test]
    fn the_default_preset_index_points_inside_the_table() {
        assert!(DEFAULT_PRESET_INDEX < PRESETS.len());
    }

    /// FAT32 の 1 ファイル上限（4 GiB - 1）に収まるプリセットであること。ここを `4 GB` に
    /// すると 1 バイト超えて、FAT32 の USB メモリに置けないパートができる。
    #[test]
    fn the_fat32_preset_fits_under_the_four_gib_limit() {
        let fat32 = PRESETS
            .iter()
            .find(|p| p.note_key == Some("split-size-note-fat32"))
            .expect("FAT32 プリセットがある");
        assert!(fat32.bytes() < 4 * 1024 * 1024 * 1024);
    }

    #[test]
    fn parses_units_case_insensitively_on_a_1024_scale() {
        let cases: &[(&str, Option<u64>)] = &[
            ("1048576", Some(1024 * 1024)),
            ("1B", Some(1)),
            ("10K", Some(10 * 1024)),
            ("10 kb", Some(10 * 1024)),
            ("10KiB", Some(10 * 1024)),
            ("10 MB", Some(10 * 1024 * 1024)),
            ("1.5 GB", Some(1024 * 1024 * 1024 + 512 * 1024 * 1024)),
            ("1440 KB", Some(1_474_560)),
            ("700 MB (CD-R)", Some(700 * 1024 * 1024)),
            ("  100  mb  ", Some(100 * 1024 * 1024)),
            // 読めない綴り。
            ("", None),
            ("   ", None),
            ("MB", None),
            ("10 TB", None),
            ("10 QB", None),
            ("abc", None),
            // 0 バイトのパートは作れない（無限にパートが増える）。
            ("0", None),
            ("0 MB", None),
            ("0.4", None),
            ("-5 MB", None),
            // u64 に収まらない指定は黙って飽和させず拒否する。
            ("99999999999999999999 GB", None),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_split_size(input), *expected, "入力: {input:?}");
        }
    }

    /// 生成と解析は逆写像である。片方だけ直すと「自分で分割したものしか結合できない」状態に
    /// なるので、同じ表から両方向を確認する。
    #[test]
    fn part_names_round_trip_between_generation_and_parsing() {
        let cases: &[(&str, u64, &str)] = &[
            ("report.pdf", 1, "report.pdf.001"),
            ("report.pdf", 2, "report.pdf.002"),
            ("report.pdf", 999, "report.pdf.999"),
            // 999 を超えたら桁が伸びる（固定幅ではない）。
            ("report.pdf", 1000, "report.pdf.1000"),
            ("no_extension", 7, "no_extension.007"),
            ("dotted.name.tar.gz", 12, "dotted.name.tar.gz.012"),
        ];
        for (base, index, name) in cases {
            assert_eq!(&part_name(base, *index), name);
            assert_eq!(parse_part_name(name), Some((*base, *index)));
        }
    }

    #[test]
    fn ordinary_file_names_are_not_mistaken_for_parts() {
        for name in [
            "report.pdf",
            // 3 桁未満は連番と認めない（`photo.12` のような通し番号を巻き込まないため）。
            "photo.12",
            "photo.1",
            // 数字以外が混ざるものは連番ではない。
            "archive.00a",
            "archive.0x1",
            // 基底名が空（`.001` だけ）はパートではない。
            ".001",
            // 拡張子が無い。
            "plain",
            // 上限を超える番号は、この規約で作られた連番ではない（#868 レビュー P2）。
            // ここを通すと結合側の走査範囲になり、巨大な確保でプロセスごと落ちる。
            "x.999999999999",
            "x.100000",
            // 0 番も同じく連番ではない。通すと結合の最大番号が 0 になり、突き合わせが
            // 空回りして**入力を 1 件も読まないまま空ファイルを成功として作る**。
            "x.000",
            "x.0000",
        ] {
            assert_eq!(parse_part_name(name), None, "名前: {name}");
        }
        // 両端ちょうどは通す（境界を 1 つずらしていないことの対照）。
        assert_eq!(parse_part_name("x.001"), Some(("x", 1)));
        assert_eq!(
            parse_part_name(&format!("x.{MAX_PARTS}")),
            Some(("x", MAX_PARTS))
        );
    }
}
