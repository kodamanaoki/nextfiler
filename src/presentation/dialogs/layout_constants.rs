/// 標準ダイアログのクライアント領域幅（96 DPI 基準）
pub const DIALOG_WIDTH: i32 = 400;

/// ボタンエリア上端〜ボタン上端の余白（96 DPI 基準）
pub const BUTTON_AREA_TOP_MARGIN: i32 = 12;

/// Windows の基準 DPI（スケール 100% 時の値）
pub const BASE_DPI: u32 = 96;

/// 静的ラベルの行送り（96 DPI 基準）。144 DPI 実測 30px（`panel_editor` の較正）。
///
/// 折り返す可能性のあるラベルは、この値の整数倍で高さを取る。取り足りないと**溢れた行が
/// 枠の下へ静かに切れる**——エラーにも警告にもならず、実機で見るまで気付けない。
pub const LABEL_LINE_H: i32 = 20;

/// 半角 1 文字ぶんの幅の目安（96 DPI 基準・px）。
///
/// ダイアログフォントの実測から取った**保守的な**値。厳密な字幅は `GetTextExtentPoint32W`
/// でしか出ないが、レイアウト定数は `const` なので測れない——そこで「切れていないこと」を
/// テストで縛るための見積もりに使う。
const HALF_WIDTH_PX: i32 = 7;

/// `text` を幅 `width_px` のラベルへ流し込んだときの**行数の見積もり**（96 DPI 基準）。
///
/// 非 ASCII を全角（半角 2 文字ぶん）として数える。日本語と英語で必要な行数が違うのが
/// この種の事故の典型（見出しが ja だけ 2 行になる）なので、**両方の言語で**測ること。
pub fn estimated_label_rows(text: &str, width_px: i32) -> i32 {
    let units: i32 = text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    let needed_px = units * HALF_WIDTH_PX;
    // 端数は 1 行として数える（切り上げ）。
    (needed_px + width_px - 1) / width_px.max(1)
}

/// 高さ `height_px` のラベルに何行入るか。
///
/// 1 行ぶんの見出しは慣例で 18px を取っている（グリフの高さは行送りより低い）ので、
/// 下限は 1 行にする。
pub fn reserved_label_rows(height_px: i32) -> i32 {
    (height_px / LABEL_LINE_H).max(1)
}

/// `locale` の `.ftl` から `key` の値を**そのまま**読む（テスト専用）。
///
/// `i18n::tr` を使わないのは、あれがプロセス全体で 1 つのロケールしか持たないため。
/// ラベルの高さは**言語ごとに**必要な行数が違うので両方を測る必要があるが、テストの中で
/// `i18n::init` を呼んでロケールを切り替えると、並行して走る他のテストが巻き添えで別の
/// 言語を読むことになる（#1663 と同型の事故）。ここはカタログのファイルを直接読む。
///
/// 対象は 1 行で書かれた `key = value` のみ。複数行値（属性・select）は使っていないので
/// 扱わない——書式が変わったら見つからずに panic するので、黙って古い値を測ることはない。
#[cfg(test)]
pub(crate) fn ftl_message(locale: &str, key: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/i18n")
        .join(locale)
        .join("nextfiler.ftl");
    let catalog = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
    let prefix = format!("{key} = ");
    catalog
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("{key} が {locale} のカタログに無い"))
        .to_string()
}
