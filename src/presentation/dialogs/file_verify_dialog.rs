//! ファイル検証（#643 / #1240）の結果ダイアログ。
//!
//! 計算済みの [`FileHashEntry`] を受け取って一覧で見せ、期待ハッシュを貼り付けると
//! その場で照合する。計算・署名検証はここでは行わない（`FileHashJob` が済ませている）ので、
//! ダイアログの中で固まることはない（署名検証は失効確認でネットワークに出る）。
//!
//! **一覧は「ファイル / 項目 / 値」**で、ハッシュ値とデジタル署名（#1240）を同じ表に並べる。
//! タブや別セクションに分けないのは、配布物の検証を 1 画面で完結させるためであり、
//! かつこのコードベースにタブコントロールの前例が無く（ダークテーマ追随の実績も無い #833）、
//! ダイアログを縦に伸ばす方向は #643 が幅で踏んだ失敗（画面外へはみ出す）と同型になるため。
//!
//! **プロパティシートのタブではなく独立したダイアログにしてある。** NextFiler の
//! 「プロパティ」（`I`）は `ShellExecuteEx`（`verb="properties"` + `SEE_MASK_INVOKEIDLIST`,
//! #1514）で OS のシェルプロパティシートを開いているだけで、
//! そこへタブを足すには `IShellPropSheetExt` のシェル拡張 DLL を
//! 登録するほかなく、Win32 直叩き単一 exe という構成から外れる（Issue #643 の実装方針は
//! 自前のプロパティダイアログがある前提だったが、実装は存在しない）。
//!
//! 表示・照合の組み立ては [`verify_rows`] / [`verdict_text`] / [`copy_all_text`] という
//! 純粋関数へ落としてある（`sync_preview_dialog` と同じ形）。Win32 のコントロールを作らずに
//! 行の並びと文言をユニットテストで押さえられる。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_GETCOLUMNWIDTH, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMW, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::Win32::UI::WindowsAndMessaging::{
    EN_CHANGE, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::file_hash::{
    ExpectedComparison, FileHashEntry, HashAlgorithm, compare_expected, parse_expected_hash,
};
use crate::application::file_signature::{SignatureTrust, is_normally_signed};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::itemviews::clipboard::set_clipboard_text;

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_EXPECTED_LABEL: i32 = 102;
const ID_EXPECTED_EDIT: i32 = 103;
const ID_VERDICT: i32 = 104;
const ID_COPY: i32 = 105;
const ID_COPY_ALL: i32 = 106;

// レイアウト（96 DPI 基準）
/// ダイアログ幅。**広げて解決してはいけない**——880 まで広げたところ、150% の実機で親
/// ウィンドウ中央に寄せた結果が画面の左外へ出て、左端の文言と下端のボタンが切れた。
/// 64 桁を収めるのは幅ではなく**列の配分**と実行時の詰め直しでやる。
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 260;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const EXPECTED_Y: i32 = SUMMARY_Y + ROW_H + 12;
const EXPECTED_LABEL_W: i32 = 112;
const EXPECTED_EDIT_H: i32 = 24;
const VERDICT_Y: i32 = EXPECTED_Y + EXPECTED_EDIT_H + 8;
const BUTTON_AREA_TOP: i32 = VERDICT_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
const BUTTON_W: i32 = 96;
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// ファイル名 / 項目 / 値の初期幅。
///
/// 項目列と値列は行を流し込んだあと [`LVSCW_AUTOSIZE`] で内容ちょうどへ詰め直すので、ここは
/// 「詰め直す前に見えている幅」でしかない。**固定幅では足りない**——96 DPI 基準で 480 を
/// 与えたところ、150%（144 DPI）の実機で SHA-256 の 64 桁が省略記号で切れた。1 文字あたりの
/// 幅は UI フォントと DPI で変わるので、桁数から幅を決め打つ方法自体が成立しない。
///
/// **項目列も同じ理由で決め打てない**（#1240）。`SHA-256` には 78 で足りるが、そこへ
/// 「デジタル署名」が並ぶと入らず、実機で省略記号になった（項目名は翻訳されるので、
/// どの言語でも収まる幅というものが存在しない）。
///
/// 値が切れることは、この画面の用途（配布物のハッシュを目で突き合わせる）を丸ごと壊す。
/// 詰め直した結果が表示域を超えるときは横スクロールバーが出る——**黙って切るよりは出す**。
/// 逆にファイル名の列は溢れても省略記号で済ませてよい（何のファイルかは並びからも辿れる）。
///
/// 合計は [`CONTENT_W`] ちょうど。実測（150% の実機）で SHA-256 の 64 桁に要るのは論理
/// 幅で約 500 なので、詰め直したあとは横スクロールバー無しで収まる。
const COL_WIDTHS: [i32; 3] = [150, 78, 520];

/// `LVSCW_AUTOSIZE`。列幅を**内容**（ヘッダーは含まない）ちょうどに合わせる。
/// `windows` クレートが定数を公開していないため実値で持つ。
const LVSCW_AUTOSIZE: isize = -1;

/// 詰め直した値の列に足す余白（96 DPI 基準）。
///
/// 「ちょうど」では実機で 1 行だけ末尾が省略記号になった——UI フォントが比例フォントで
/// 16 進 64 桁でも行ごとに実幅が違い、ダークテーマではスクロールバーの分だけ描画域も狭くなる。
const HASH_COLUMN_SLACK: i32 = 24;

/// 詰め直した項目列に足す余白（96 DPI 基準）。値の列より小さくてよい（項目名は短く、
/// 行ごとの実幅の差も小さい）。
const ITEM_COLUMN_SLACK: i32 = 12;

/// ファイル名の列をこれ以上は縮めない幅（96 DPI 基準）。
///
/// はみ出しはこの列で吸収するが、切り詰めきると名前が 1 文字も読めなくなる。ここで諦めて
/// 横スクロールバーに任せる。
const NAME_COLUMN_MIN_W: i32 = 90;

fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

fn get_control_text(window: HWND, ctrl_id: i32) -> String {
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

/// 一覧 1 行分（ファイル名 / 項目 / 値）。
///
/// **ファイル名は行ごとに繰り返す。** 1 ファイルにつき複数行出るので先頭行だけに置く方が
/// 見た目は静かだが、行を単独で読んだときに何のファイルか分からなくなる（支援技術は
/// 行単位で読み上げる。#802 / #1222）。コピーした 1 行を貼り付けたときも同じ。
///
/// 読めなかったファイルは伏せず、項目欄をダッシュにして値の欄へ理由を出す。
/// 一覧から落とすと「選んだのに出てこない」だけになり、失敗したことが伝わらない。
///
/// ハッシュ行のあとにデジタル署名の行が続く（#1240）。署名を先に置かないのは、既定で選ばれる
/// 先頭行が「コピー」の対象になるため——この画面の主用途である「ハッシュ値を 1 つコピーする」を
/// 崩さない。署名の要約は一覧の直下（[`summary_text`]）に出るので一目で分かる。
pub fn verify_rows(entries: &[FileHashEntry]) -> Vec<[String; 3]> {
    let mut rows = Vec::new();
    for entry in entries {
        match &entry.outcome {
            Ok(outcome) => {
                for hash in &outcome.hashes {
                    rows.push([
                        entry.target.name.clone(),
                        hash.algorithm.label().to_string(),
                        hash.hex.clone(),
                    ]);
                }
            }
            Err(message) => rows.push([
                entry.target.name.clone(),
                crate::fl!("file-verify-no-algorithm"),
                crate::fl!("file-verify-error", message = message.clone()),
            ]),
        }
        rows.extend(signature_rows(entry));
    }
    rows
}

/// 1 ファイル分のデジタル署名の行（#1240）。未検証・表示に値しない結果なら空。
///
/// **「署名されていません」は署名され得る形式にだけ出す。** 写真やテキストにまで出すと、
/// 実行形式が未署名だという本当に見るべき事実がその中に埋もれる（OS のプロパティシートも
/// 署名を持つファイルにしか「デジタル署名」タブを出さない）。署名が実際に付いていれば、
/// 拡張子にかかわらず必ず出す。
fn signature_rows(entry: &FileHashEntry) -> Vec<[String; 3]> {
    let Some(signature) = &entry.signature else {
        return Vec::new();
    };
    let name = &entry.target.name;
    let report = match signature {
        Ok(report) => report,
        // 検証そのものができなかった。伏せると「署名を見なかった」のか「署名が無い」のかが
        // 区別できなくなる。
        Err(message) => {
            return vec![[
                name.clone(),
                crate::fl!("file-verify-item-signature"),
                crate::fl!("file-verify-signature-error", message = message.clone()),
            ]];
        }
    };
    match report.trust {
        SignatureTrust::NotApplicable => return Vec::new(),
        SignatureTrust::NoSignature if !is_normally_signed(name) => return Vec::new(),
        _ => {}
    }

    let mut rows = vec![[
        name.clone(),
        crate::fl!("file-verify-item-signature"),
        trust_text(report.trust),
    ]];
    // カタログ署名であることは伏せない。**ファイルに付いて回らない署名**なので、別のマシンへ
    // コピーした同じファイルは「署名されていません」になる——配布物の検証という用途では
    // 埋め込み署名と同じには扱えない。
    if report.catalog {
        rows.push([
            name.clone(),
            crate::fl!("file-verify-item-signature-kind"),
            crate::fl!("file-verify-signature-catalog"),
        ]);
    }
    // 署名者を先頭に、上位の証明書が続く。1 行 1 証明書にするのは、連結すると値の列が
    // 極端に広がり（ハッシュ 64 桁より長くなる）横スクロールを強いるため。
    for (index, subject) in report.chain.iter().enumerate() {
        let label = if index == 0 {
            crate::fl!("file-verify-item-signer")
        } else {
            crate::fl!("file-verify-item-issuer")
        };
        rows.push([name.clone(), label, subject.clone()]);
    }
    if let Some(timestamp) = report.timestamp {
        rows.push([
            name.clone(),
            crate::fl!("file-verify-item-timestamp"),
            format_timestamp(timestamp),
        ]);
    }
    rows
}

/// 信頼判定の文言。
///
/// **「有効／無効」の二値に畳まない。** 「署名が無い」「署名後に改変されている」「ルートが
/// 信頼されていない」で利用者が取るべき行動は違う。判定できなかった場合は HRESULT を添える
/// （潰すと「なぜ駄目なのか分からない」だけが残る）。
fn trust_text(trust: SignatureTrust) -> String {
    match trust {
        SignatureTrust::Trusted => crate::fl!("file-verify-signature-trusted"),
        SignatureTrust::NoSignature => crate::fl!("file-verify-signature-none"),
        // 表示しない側（`signature_rows` が先に落とす）。到達しても嘘にはならない文言。
        SignatureTrust::NotApplicable => crate::fl!("file-verify-signature-not-applicable"),
        SignatureTrust::Malformed => crate::fl!("file-verify-signature-malformed"),
        SignatureTrust::BadDigest => crate::fl!("file-verify-signature-bad-digest"),
        SignatureTrust::UntrustedRoot => crate::fl!("file-verify-signature-untrusted-root"),
        SignatureTrust::ExplicitDistrust => crate::fl!("file-verify-signature-distrusted"),
        SignatureTrust::Expired => crate::fl!("file-verify-signature-expired"),
        SignatureTrust::Revoked => crate::fl!("file-verify-signature-revoked"),
        SignatureTrust::RevocationUnavailable => {
            crate::fl!("file-verify-signature-revocation-unknown")
        }
        SignatureTrust::NotTrusted => crate::fl!("file-verify-signature-not-trusted"),
        SignatureTrust::Other(code) => crate::fl!(
            "file-verify-signature-unknown",
            code = format!("{:#010x}", code as u32)
        ),
    }
}

/// タイムスタンプの表示。一覧の更新日時（`item_model`）と同じ書式に揃える。
fn format_timestamp(time: std::time::SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y/%m/%d %H:%M").to_string()
}

/// 署名の件数内訳（#1240）。
///
/// `problem` には失効・改変だけでなく**判定が付かなかったもの**も入る。「有効」と言えない
/// ものをまとめて 1 つの数に束ねるのは、要約として「確かめるべきものがいくつあるか」を
/// 伝えるため——内訳は一覧の行が持っている。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignatureCounts {
    pub trusted: usize,
    pub problem: usize,
    pub unsigned: usize,
}

impl SignatureCounts {
    fn is_empty(self) -> bool {
        self.trusted == 0 && self.problem == 0 && self.unsigned == 0
    }
}

/// 署名の件数を数える。**一覧に出る行と同じ基準**で数える（未署名は署名され得る形式だけ）。
/// 要約と一覧が食い違うと、どちらが正しいのか読み手には決められない。
pub fn signature_counts(entries: &[FileHashEntry]) -> SignatureCounts {
    let mut counts = SignatureCounts::default();
    for entry in entries {
        match entry.signature.as_ref() {
            None => {}
            Some(Err(_)) => counts.problem += 1,
            Some(Ok(report)) => match report.trust {
                SignatureTrust::Trusted => counts.trusted += 1,
                SignatureTrust::NotApplicable => {}
                SignatureTrust::NoSignature => {
                    if is_normally_signed(&entry.target.name) {
                        counts.unsigned += 1;
                    }
                }
                _ => counts.problem += 1,
            },
        }
    }
    counts
}

/// 件数サマリ。読めなかったファイルがあれば必ず添える。
///
/// 黙って伏せると、一覧に出ている分だけを見て「選んだファイルは全部検証できた」と
/// 受け取られる（`sync_preview_dialog` の `unreadable` と同じ考え方）。
///
/// `signature_checked` は署名検証を行う対象だったか（#1240）。行わなかったときにその旨を
/// 添えるのは、**署名の行が 1 つも無い理由が結果からは読み取れない**ため——「ローカルでは
/// ないので見ていない」と「見たが署名が無かった」を取り違えさせない。トーストで別途知らせる
/// 形は採らない（ハッシュの計算は成功しているのに警告が出ると、全体が失敗したように読める）。
pub fn summary_text(entries: &[FileHashEntry], signature_checked: bool) -> String {
    let failed = entries.iter().filter(|e| e.outcome.is_err()).count();
    let succeeded = entries.len() - failed;
    let mut text = crate::fl!("file-verify-summary", files = succeeded);
    if failed > 0 {
        text.push_str(&crate::fl!("file-verify-summary-failed", count = failed));
    }
    if !signature_checked {
        text.push_str(&crate::fl!("file-verify-summary-signature-skipped"));
        return text;
    }
    let counts = signature_counts(entries);
    if counts.is_empty() {
        // 署名を持ちようがないファイルばかりだった。無理に「署名 0 件」と書いても
        // 伝わる情報が無い。
        return text;
    }
    if counts.trusted > 0 {
        text.push_str(&crate::fl!(
            "file-verify-summary-signature-trusted",
            count = counts.trusted
        ));
    }
    if counts.problem > 0 {
        text.push_str(&crate::fl!(
            "file-verify-summary-signature-problem",
            count = counts.problem
        ));
    }
    if counts.unsigned > 0 {
        text.push_str(&crate::fl!(
            "file-verify-summary-signature-unsigned",
            count = counts.unsigned
        ));
    }
    text
}

/// 期待ハッシュと計算結果の照合文言。
///
/// **どのアルゴリズムで比べるかは貼られた値の桁数から決まる**ので、ユーザーに選ばせない。
/// 複数ファイルを選んでいるときは「どのファイルの値か」を突き止める用途になるため、
/// 一致したファイル名を返す。
///
/// 読み取れない値を「不一致」と言わないのが要点——**貼り間違いと改ざんは区別できなければ
/// ならない**。「不一致」は改ざんを疑わせる強い主張で、桁が足りない貼り付けに対して出すのは
/// 誤情報になる。
///
/// 同じ理由で、**照合できなかった対象を「不一致」に数えない**（レビュー指摘 P2）。一覧には
/// 読み取りに失敗した対象も意図的に残る（[`verify_rows`]）ので、「一致が 1 件も無い」は
/// 「どれとも一致しない」を意味しない——未検証の側が実は一致していた可能性が残る。
/// 未検証が混ざるときはそう言い、1 件も突き合わせられなかったなら照合が成立していないと言う。
pub fn verdict_text(expected: &str, entries: &[FileHashEntry]) -> String {
    if expected.trim().is_empty() {
        return String::new();
    }
    let Some(hex) = parse_expected_hash(expected) else {
        return crate::fl!("file-verify-verdict-unrecognized");
    };
    // 桁数から決まるので、ここで `None` にはならない（`parse_expected_hash` の契約）。
    let Some(algorithm) = HashAlgorithm::from_hex_len(hex.len()) else {
        return crate::fl!("file-verify-verdict-unrecognized");
    };

    let mut matched: Vec<&FileHashEntry> = Vec::new();
    // 「そのアルゴリズムで突き合わせられなかった」対象の数。読み取り失敗のほか、
    // 要求しなかったアルゴリズムの期待値を貼られた場合（`NotComputed`）もここへ入る。
    let mut unverified = 0usize;
    for entry in entries {
        match &entry.outcome {
            Ok(outcome) => match compare_expected(&hex, outcome) {
                ExpectedComparison::Match(_) => matched.push(entry),
                ExpectedComparison::Mismatch(_) => {}
                // `Empty` / `Unrecognized` はここまで来た時点で起こらない（`hex` は既知桁数の
                // 16 進）。起きたとしても「不一致」と断定はしない。
                ExpectedComparison::NotComputed(_)
                | ExpectedComparison::Empty
                | ExpectedComparison::Unrecognized => unverified += 1,
            },
            Err(_) => unverified += 1,
        }
    }

    match matched.as_slice() {
        // 1 件も突き合わせられていない＝照合が成立していない。「一致しません」とは言えない。
        [] if unverified == entries.len() => {
            crate::fl!("file-verify-verdict-unverifiable", count = unverified)
        }
        // 突き合わせられた分とは一致しなかったが、未検証が残る。断定はしない。
        [] if unverified > 0 => crate::fl!(
            "file-verify-verdict-mismatch-partial",
            algorithm = algorithm.label(),
            count = unverified
        ),
        [] => crate::fl!(
            "file-verify-verdict-mismatch",
            algorithm = algorithm.label()
        ),
        [only] => crate::fl!(
            "file-verify-verdict-match",
            algorithm = algorithm.label(),
            name = only.target.name.clone()
        ),
        // 同一内容のファイルを複数選ぶと起こりうる（重複ファイル検索 #879 の入口になる状況）。
        // 先頭 1 件だけ挙げると「他は不一致」に見えるので件数で言う。
        many => crate::fl!(
            "file-verify-verdict-match-multiple",
            algorithm = algorithm.label(),
            count = many.len()
        ),
    }
}

/// 「すべてコピー」の内容。`<ファイル名>\t<アルゴリズム>\t<ハッシュ値>` を 1 行ずつ。
///
/// タブ区切りにするのは、表計算やテキストエディターへそのまま貼れるため。`sha256sum` 形式
/// （`<hex>  <name>`）にはしない——3 アルゴリズムが混在するので、どの行がどの形式かを
/// 受け手が判別できない。
pub fn copy_all_text(entries: &[FileHashEntry]) -> String {
    verify_rows(entries)
        .iter()
        .map(|r| r.join("\t"))
        .collect::<Vec<_>>()
        .join("\r\n")
}

struct DialogState {
    entries: Vec<FileHashEntry>,
    /// 一覧に流した行。コピー時に選択行から引くため保持する。
    rows: Vec<[String; 3]>,
    /// 署名検証を行う対象だったか（#1240）。サマリの文言にだけ効く。
    signature_checked: bool,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // `LVS_SINGLESEL`: 「コピー」は 1 行分のハッシュを載せるので、選択は 1 行に絞る
        // （複数選択できると、どれがコピーされるのか読み取れない）。まとめて欲しいときは
        // 「すべてコピー」がある。
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("file-verify-col-file"),
                    crate::fl!("file-verify-col-item"),
                    crate::fl!("file-verify-col-value"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(COL_WIDTHS[index], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(index)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("file-verify-expected-label"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, EXPECTED_Y + 4, EXPECTED_LABEL_W, ROW_H)
            .id(ID_EXPECTED_LABEL)
            .build()?;

        // `ES_AUTOHSCROLL`: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる
        // （Win32 既定）。SHA-256 の 64 桁は欄の幅に収まらないので必須（#985）。
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .rect(
                MARGIN_H + EXPECTED_LABEL_W,
                EXPECTED_Y,
                CONTENT_W - EXPECTED_LABEL_W,
                EXPECTED_EDIT_H,
            )
            .id(ID_EXPECTED_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, VERDICT_Y, CONTENT_W, ROW_H)
            .id(ID_VERDICT)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 3, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        for (index, (ctrl_id, text)) in [
            (ID_COPY_ALL, crate::fl!("file-verify-copy-all")),
            (ID_COPY, crate::fl!("file-verify-copy")),
            (id::ID_CANCEL, crate::fl!("common-close")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(btn_xs[index], btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_EXPECTED_LABEL,
                ID_EXPECTED_EDIT,
                ID_VERDICT,
                ID_COPY,
                ID_COPY_ALL,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    fn fill_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            for (row, cols) in self.rows.iter().enumerate() {
                for (col_index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_index as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if col_index == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
            // 項目列と値の列を内容ちょうどへ詰め直す。**行を入れたあとでなければ効かない**
            // （`LVSCW_AUTOSIZE` が見るのは現に入っているセルの中身）。桁数から幅を決め打つと、
            // UI フォントと DPI 次第で SHA-256 の 64 桁が省略記号で切れる（150% の実機で実際に
            // 切れた）。値が切れるとこの画面の用途が成立しない。項目列も同じで、`SHA-256` に
            // 合わせた幅には「デジタル署名」が入らなかった（#1240 の実機で省略記号になった）。
            //
            // **詰め直しただけでは足りない。** UI フォントは比例フォントなので 16 進 64 桁でも
            // 行ごとに実幅が違い、ダークテーマではスクロールバーの分だけ描画域も狭くなる——
            // 実機で 1 行だけ末尾が省略記号になった。余白を足して吸収する。
            //
            // はみ出した分は**ファイル名の列から取る**。3 列の合計が描画域を超えると横スクロール
            // バーが出るが、それを避けるために値の列を削るのは本末転倒——省略記号を許して
            // よいのは名前の側だけ（何のファイルかは並びからも辿れる）。
            if !self.rows.is_empty() {
                let fit_column = |index: usize, slack: i32| -> isize {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(index)),
                        Some(LPARAM(LVSCW_AUTOSIZE)),
                    );
                    let fitted =
                        SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(index)), Some(LPARAM(0)))
                            .0;
                    let width = fitted + s(slack, self.dpi) as isize;
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(index)),
                        Some(LPARAM(width)),
                    );
                    width
                };
                let item_w = fit_column(1, ITEM_COLUMN_SLACK);
                let hash_w = fit_column(2, HASH_COLUMN_SLACK);

                let mut client = RECT::default();
                if GetClientRect(lv, &mut client).is_ok() {
                    let available = (client.right - client.left) as isize;
                    let total = s(COL_WIDTHS[0], self.dpi) as isize + item_w + hash_w;
                    let overflow = total - available;
                    if overflow > 0 {
                        // まず名前の列から取る。下限を切ると名前が 1 文字も読めなくなるので、
                        // そこで止める。
                        let name_w = s(COL_WIDTHS[0], self.dpi) as isize;
                        let shrunk =
                            (name_w - overflow).max(s(NAME_COLUMN_MIN_W, self.dpi) as isize);
                        SendMessageW(
                            lv,
                            LVM_SETCOLUMNWIDTH,
                            Some(WPARAM(0)),
                            Some(LPARAM(shrunk)),
                        );
                        // 名前の列が下限に達してもまだはみ出すなら、項目列に足した余白を返す。
                        // 余白は「行ごとの実幅の差で末尾が切れないための保険」であって、
                        // **横スクロールバーを出してまで守るものではない**（返しても内容
                        // ちょうどの幅は残るので、項目名そのものは切れない）。
                        let remaining = overflow - (name_w - shrunk);
                        if remaining > 0 {
                            let give_back = remaining.min(s(ITEM_COLUMN_SLACK, self.dpi) as isize);
                            SendMessageW(
                                lv,
                                LVM_SETCOLUMNWIDTH,
                                Some(WPARAM(1)),
                                Some(LPARAM(item_w - give_back)),
                            );
                        }
                    }
                }
            }
            // 先頭行を選んでおく。「コピー」は選択行を載せるので、選択が無い状態で押せると
            // 何も起きないボタンになる。
            if !self.rows.is_empty() {
                let state = LVITEMW {
                    mask: LVIF_STATE,
                    state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                    stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(0)),
                    Some(LPARAM(&state as *const _ as isize)),
                );
            }
        }
    }

    /// 選択行のハッシュ値（3 列目）。選択が無ければ `None`。
    fn selected_hash(&self, window: HWND) -> Option<String> {
        let lv = unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }.ok()?;
        let index = unsafe {
            SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
        }
        .0;
        if index < 0 {
            return None;
        }
        self.rows.get(index as usize).map(|r| r[2].clone())
    }

    fn refresh_verdict(&self, window: HWND) {
        let expected = get_control_text(window, ID_EXPECTED_EDIT);
        set_control_text(window, ID_VERDICT, &verdict_text(&expected, &self.entries));
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        set_control_text(
            window,
            ID_SUMMARY,
            &summary_text(&self.entries, self.signature_checked),
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32) -> LRESULT {
        match ctrl_id {
            // クリップボードは他プロセスに握られていると開けない。モーダル中は toast を
            // 出せないので、せめて握り潰さずログへ残す（無反応の原因を後から追える）。
            ID_COPY => {
                if let Some(hash) = self.selected_hash(window)
                    && !set_clipboard_text(window, &hash)
                {
                    log::warn!("ハッシュ値をクリップボードへコピーできませんでした");
                }
            }
            ID_COPY_ALL => {
                if !set_clipboard_text(window, &copy_all_text(&self.entries)) {
                    log::warn!("計算結果をクリップボードへコピーできませんでした");
                }
            }
            id::ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        // 入力のたびに照合し直す。`dialog_wnd_proc` の `on_command` は通知コードを落として
        // id だけを渡すため、`EN_CHANGE` はここで拾う（`batch_rename_dialog` と同じ）。
        if message == WM_COMMAND {
            let ctrl_id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if notify == EN_CHANGE && ctrl_id == ID_EXPECTED_EDIT {
                self.refresh_verdict(window);
                return Some(LRESULT(0));
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct FileVerifyDialog {
    parent: HWND,
}

impl FileVerifyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 計算済みの結果を表示する。閉じるだけなので戻り値は持たない。
    pub fn show(
        &self,
        entries: Vec<FileHashEntry>,
        signature_checked: bool,
        h_font: HFONT,
    ) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let rows = verify_rows(&entries);
        let state = Rc::new(RefCell::new(DialogState {
            entries,
            rows,
            signature_checked,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerFileVerifyDialog"),
            title: &crate::fl!("file-verify-title"),
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::file_hash::{HashOutcome, HashOutput, HashTarget, hash_stream};
    use std::path::PathBuf;
    use std::sync::Once;

    /// `fl!` は未初期化だとキー文字列をそのまま返すため、文言を比べるテストは
    /// 初期化してから走らせる（#1186 で踏んだ罠——ID 同士の比較は常に一致して緑になる）。
    fn init_i18n() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });
    }

    fn target(name: &str) -> HashTarget {
        HashTarget {
            path: PathBuf::from(format!(r"C:\work\{name}")),
            name: name.to_string(),
            size: 3,
        }
    }

    fn hashed(name: &str, data: &[u8]) -> FileHashEntry {
        let mut r = data;
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap();
        FileHashEntry {
            target: target(name),
            outcome: Ok(outcome),
            signature: None,
        }
    }

    fn failed(name: &str, message: &str) -> FileHashEntry {
        FileHashEntry {
            target: target(name),
            outcome: Err(message.to_string()),
            signature: None,
        }
    }

    /// ハッシュは計算済みで、署名の判定だけを差し替えたエントリ。
    fn signed(name: &str, trust: SignatureTrust) -> FileHashEntry {
        signed_with(name, trust, Vec::new(), None)
    }

    fn signed_with(
        name: &str,
        trust: SignatureTrust,
        chain: Vec<&str>,
        timestamp: Option<std::time::SystemTime>,
    ) -> FileHashEntry {
        let mut entry = hashed(name, b"abc");
        entry.signature = Some(Ok(crate::application::file_signature::SignatureReport {
            trust,
            chain: chain.into_iter().map(|s| s.to_string()).collect(),
            timestamp,
            catalog: false,
        }));
        entry
    }

    fn sha256_of(entry: &FileHashEntry) -> String {
        entry
            .outcome
            .as_ref()
            .unwrap()
            .get(HashAlgorithm::Sha256)
            .unwrap()
            .to_string()
    }

    /// 1 ファイルにつき要求したアルゴリズムの数だけ行が出て、**どの行にもファイル名が入る**。
    /// 行を単独で読んだときに何のファイルか分かる必要がある（支援技術・1 行コピー）。
    #[test]
    fn rows_repeat_the_file_name_on_every_algorithm_row() {
        let entries = vec![hashed("a.bin", b"abc"), hashed("b.bin", b"xyz")];
        let rows = verify_rows(&entries);

        assert_eq!(rows.len(), 6, "2 ファイル × 3 アルゴリズム");
        assert!(
            rows.iter().all(|r| !r[0].is_empty()),
            "ファイル名が空の行があってはならない: {rows:?}"
        );
        assert_eq!(
            rows.iter().map(|r| r[0].as_str()).collect::<Vec<_>>(),
            vec!["a.bin", "a.bin", "a.bin", "b.bin", "b.bin", "b.bin"]
        );
        // 表示順は `HashAlgorithm::ALL` の宣言順（SHA-256 が先頭）。
        assert_eq!(rows[0][1], "SHA-256");
        assert_eq!(rows[0][2], sha256_of(&entries[0]));
    }

    /// 読めなかったファイルも一覧に残る。**落とすと「選んだのに出てこない」だけになり、
    /// 失敗が伝わらない。**
    #[test]
    fn unreadable_files_stay_in_the_list_with_the_reason() {
        init_i18n();
        let entries = vec![
            hashed("ok.bin", b"abc"),
            failed("locked.bin", "アクセスが拒否されました"),
        ];
        let rows = verify_rows(&entries);

        assert_eq!(rows.len(), 4, "成功 3 行 + 失敗 1 行");
        let failed_row = rows.last().unwrap();
        assert_eq!(failed_row[0], "locked.bin");
        assert!(
            failed_row[2].contains("アクセスが拒否されました"),
            "理由が読めない: {failed_row:?}"
        );
    }

    /// 一致したファイル名を返す。複数ファイルから「どれがその値か」を突き止める用途。
    #[test]
    fn verdict_names_the_file_that_matches() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc"), hashed("b.bin", b"xyz")];
        let expected = sha256_of(&entries[1]);

        let verdict = verdict_text(&expected, &entries);
        assert!(
            verdict.contains("b.bin"),
            "一致したファイル名を出すべき: {verdict}"
        );
        assert!(
            !verdict.contains("a.bin"),
            "一致していないファイルを挙げてはならない: {verdict}"
        );
        assert!(verdict.contains("SHA-256"), "実際: {verdict}");
    }

    /// 大文字で貼られても、ファイル名付きの `sha256sum` 形式でも一致と判定する。
    #[test]
    fn verdict_accepts_published_formats() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        let hex = sha256_of(&entries[0]);
        let matched = verdict_text(&hex, &entries);

        for input in [
            hex.to_ascii_uppercase(),
            format!("{hex}  a.bin"),
            format!("  {hex}\r\n"),
        ] {
            assert_eq!(
                verdict_text(&input, &entries),
                matched,
                "入力: {input:?} は素の 16 進と同じ判定になるべき"
            );
        }
    }

    /// **読み取れない値を「不一致」と言わない。** 「不一致」は改ざんを疑わせる強い主張で、
    /// 桁が足りない貼り付けに対して出すのは誤情報。
    #[test]
    fn unparsable_input_is_not_reported_as_mismatch() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        let hex = sha256_of(&entries[0]);

        let unrecognized = verdict_text(&hex[..63], &entries);
        let mismatch = verdict_text(&"0".repeat(64), &entries);
        assert_ne!(
            unrecognized, mismatch,
            "桁不足と不一致は別の文言でなければならない"
        );
        assert_eq!(unrecognized, crate::fl!("file-verify-verdict-unrecognized"));
    }

    /// 未入力では何も言わない（開いた直後に「不一致」と出さない）。
    #[test]
    fn empty_expected_shows_no_verdict() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        assert_eq!(verdict_text("", &entries), "");
        assert_eq!(verdict_text("   \r\n", &entries), "");
    }

    /// 同じ内容のファイルを複数選んでいるときは件数で言う（先頭 1 件だけ挙げると
    /// 「他は不一致」に見える）。
    #[test]
    fn verdict_reports_count_when_several_files_match() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc"), hashed("copy.bin", b"abc")];
        let verdict = verdict_text(&sha256_of(&entries[0]), &entries);
        assert_eq!(
            verdict,
            crate::fl!(
                "file-verify-verdict-match-multiple",
                algorithm = "SHA-256",
                count = 2
            )
        );
    }

    /// 読めなかったファイルは照合の一致側に数えない（`Err` を素通ししていないこと）。
    /// ただし**「不一致」とも言わない**——下の 3 本がその区別を押さえる。
    #[test]
    fn failed_entries_never_count_as_a_match() {
        init_i18n();
        let entries = vec![failed("locked.bin", "アクセスが拒否されました")];
        let verdict = verdict_text(&"a".repeat(64), &entries);
        assert_ne!(
            verdict,
            crate::fl!(
                "file-verify-verdict-match",
                algorithm = "SHA-256",
                name = "locked.bin"
            ),
            "読めなかった対象を一致にしてはならない"
        );
    }

    /// **未検証の対象がある状態で「一致しません」と断定しない**（レビュー指摘 P2）。
    ///
    /// A は計算できて不一致・B は読み取り失敗、というとき、期待値が実際には B と一致する
    /// 可能性が残る。断定は改ざんを疑わせる誤情報になる。
    #[test]
    fn mismatch_is_not_asserted_while_some_targets_are_unverified() {
        init_i18n();
        let entries = vec![
            hashed("a.bin", b"abc"),
            failed("locked.bin", "アクセスが拒否されました"),
        ];
        // どちらとも一致しない値。a.bin は計算できて不一致、locked.bin は未検証。
        let verdict = verdict_text(&"0".repeat(64), &entries);

        assert_ne!(
            verdict,
            crate::fl!("file-verify-verdict-mismatch", algorithm = "SHA-256"),
            "未検証が残るのに「どのファイルとも一致しません」と断定してはならない"
        );
        assert_eq!(
            verdict,
            crate::fl!(
                "file-verify-verdict-mismatch-partial",
                algorithm = "SHA-256",
                count = 1
            )
        );
    }

    /// 1 件も突き合わせられなかったときは、照合そのものが成立していないと言う。
    #[test]
    fn all_unreadable_reports_that_nothing_could_be_verified() {
        init_i18n();
        let entries = vec![
            failed("a.bin", "アクセスが拒否されました"),
            failed("b.bin", "ネットワークに接続できません"),
        ];
        assert_eq!(
            verdict_text(&"0".repeat(64), &entries),
            crate::fl!("file-verify-verdict-unverifiable", count = 2)
        );
    }

    /// 全件を突き合わせられていれば従来どおり「一致しません」と断定してよい
    /// （過剰な曖昧化の回帰止め）。
    #[test]
    fn mismatch_is_asserted_when_every_target_was_verified() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc"), hashed("b.bin", b"xyz")];
        assert_eq!(
            verdict_text(&"0".repeat(64), &entries),
            crate::fl!("file-verify-verdict-mismatch", algorithm = "SHA-256")
        );
    }

    /// 未検証が混ざっていても、一致が見つかったなら断定してよい（一致は結論的）。
    #[test]
    fn a_match_is_reported_even_when_other_targets_are_unverified() {
        init_i18n();
        let ok = hashed("a.bin", b"abc");
        let expected = sha256_of(&ok);
        let entries = vec![ok, failed("locked.bin", "アクセスが拒否されました")];
        assert_eq!(
            verdict_text(&expected, &entries),
            crate::fl!(
                "file-verify-verdict-match",
                algorithm = "SHA-256",
                name = "a.bin"
            )
        );
    }

    /// サマリは成功件数を数え、失敗があるときだけ件数を添える。
    #[test]
    fn summary_mentions_failures_only_when_there_are_any() {
        init_i18n();
        let ok_only = summary_text(&[hashed("a.bin", b"abc")], true);
        let with_failure = summary_text(&[hashed("a.bin", b"abc"), failed("b.bin", "boom")], true);

        assert!(with_failure.starts_with(&ok_only), "実際: {with_failure}");
        assert!(with_failure.len() > ok_only.len());
    }

    /// 「すべてコピー」は一覧と同じ行を、タブ区切りで出す。
    #[test]
    fn copy_all_matches_the_visible_rows() {
        init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        let text = copy_all_text(&entries);
        let lines: Vec<&str> = text.split("\r\n").collect();

        assert_eq!(lines.len(), verify_rows(&entries).len());
        assert_eq!(
            lines[0],
            format!("a.bin\tSHA-256\t{}", sha256_of(&entries[0]))
        );
    }

    /// 計算していないアルゴリズムの期待値は一致にも不一致にもしない
    /// （`compare_expected` の `NotComputed` が `Match` に化けていないこと）。
    #[test]
    fn expected_for_uncomputed_algorithm_is_not_a_match() {
        init_i18n();
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &[HashAlgorithm::Sha256], None, None, &|_| {}).unwrap();
        let entries = vec![FileHashEntry {
            target: target("a.bin"),
            outcome: Ok(outcome),
            signature: None,
        }];
        // MD5 の桁数（32）で貼る。SHA-256 しか計算していないので突き合わせようがない。
        // **「一致しません」とは言わない**——比べていないものを不一致と断定するのは誤情報
        // （読み取り失敗と同じ扱い。レビュー指摘 P2）。
        let verdict = verdict_text(&"a".repeat(32), &entries);
        assert_ne!(
            verdict,
            crate::fl!("file-verify-verdict-mismatch", algorithm = "MD5")
        );
        assert_eq!(
            verdict,
            crate::fl!("file-verify-verdict-unverifiable", count = 1)
        );
    }

    /// 使っていない型の取り込み漏れを防ぐための最小確認（`HashOutput` / `HashOutcome` が
    /// 行組み立ての前提どおりの形であること）。
    #[test]
    fn outcome_shape_matches_row_building() {
        let outcome = HashOutcome {
            hashes: vec![HashOutput {
                algorithm: HashAlgorithm::Md5,
                hex: "0".repeat(32),
            }],
            bytes_hashed: 0,
            truncated: false,
        };
        let entries = vec![FileHashEntry {
            target: target("a.bin"),
            outcome: Ok(outcome),
            signature: None,
        }];
        let rows = verify_rows(&entries);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][1], "MD5");
    }

    // --- デジタル署名（#1240）---

    /// 署名の行はハッシュ行の**後ろ**に付き、どの行にもファイル名が入る。
    ///
    /// 順序は「先頭行が既定で選択され『コピー』の対象になる」ことに効く——署名を先頭に
    /// 置くと、この画面の主用途である「ハッシュ値を 1 つコピーする」が崩れる。
    #[test]
    fn signature_rows_follow_the_hash_rows() {
        init_i18n();
        let ts = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let entries = vec![signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Contoso Ltd.", "Contoso CA", "Contoso Root"],
            Some(ts),
        )];
        let rows = verify_rows(&entries);

        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec![
                "SHA-256",
                "SHA-1",
                "MD5",
                &crate::fl!("file-verify-item-signature"),
                &crate::fl!("file-verify-item-signer"),
                &crate::fl!("file-verify-item-issuer"),
                &crate::fl!("file-verify-item-issuer"),
                &crate::fl!("file-verify-item-timestamp"),
            ]
        );
        assert!(rows.iter().all(|r| r[0] == "setup.exe"));
        assert_eq!(rows[3][2], crate::fl!("file-verify-signature-trusted"));
        assert_eq!(rows[4][2], "Contoso Ltd.", "署名者はチェーンの先頭");
        assert_eq!(rows[6][2], "Contoso Root");
    }

    /// **証明書チェーンは 1 行 1 証明書。** 連結すると値の列がハッシュ 64 桁より広がり、
    /// #643 が苦労した「64 桁を切らずに収める」列幅を壊す。
    #[test]
    fn each_certificate_gets_its_own_row() {
        init_i18n();
        let entries = vec![signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Contoso Ltd.", "Contoso CA"],
            None,
        )];
        let values: Vec<String> = verify_rows(&entries)
            .into_iter()
            .skip(4)
            .map(|r| r[2].clone())
            .collect();
        assert_eq!(values, vec!["Contoso Ltd.", "Contoso CA"]);
    }

    /// 署名を持ちようがない形式は署名の行を出さない。
    #[test]
    fn a_format_that_cannot_be_signed_shows_no_signature_rows() {
        init_i18n();
        let entries = vec![signed("photo.jpg", SignatureTrust::NotApplicable)];
        assert_eq!(verify_rows(&entries).len(), 3, "ハッシュ 3 行だけ");
    }

    /// **「署名されていません」は署名され得る形式にだけ出す。** データファイルにまで出すと、
    /// 実行形式が未署名だという本当に見るべき事実がその中に埋もれる。
    #[test]
    fn unsigned_is_reported_only_for_formats_that_are_normally_signed() {
        init_i18n();
        let exe = vec![signed("setup.exe", SignatureTrust::NoSignature)];
        let data = vec![signed("notes.txt", SignatureTrust::NoSignature)];

        assert_eq!(verify_rows(&exe).len(), 4, "実行形式は未署名を出す");
        assert_eq!(
            verify_rows(&exe)[3][2],
            crate::fl!("file-verify-signature-none")
        );
        assert_eq!(verify_rows(&data).len(), 3, "データファイルには出さない");
    }

    /// **署名が付いていれば拡張子に関係なく出す。** 拡張子の表が制御するのは「無いことを
    /// 言うかどうか」だけで、検出そのものを左右してはならない。
    #[test]
    fn a_real_signature_is_shown_whatever_the_extension_is() {
        init_i18n();
        let entries = vec![signed_with(
            "payload.dat",
            SignatureTrust::BadDigest,
            vec!["Contoso Ltd."],
            None,
        )];
        let rows = verify_rows(&entries);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[3][2], crate::fl!("file-verify-signature-bad-digest"));
    }

    /// **カタログ署名であることを伏せない。** カタログの署名はファイルに付いて回らないので、
    /// 別のマシンへコピーした同じファイルは「署名されていません」になる——配布物の検証という
    /// 用途では埋め込み署名と同じには扱えない。
    #[test]
    fn a_catalog_signature_is_labelled_as_such() {
        init_i18n();
        let mut entry = signed_with(
            "driver.sys",
            SignatureTrust::Trusted,
            vec!["Microsoft Windows"],
            None,
        );
        entry.signature.as_mut().unwrap().as_mut().unwrap().catalog = true;
        let embedded = signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Microsoft Windows"],
            None,
        );

        let rows = verify_rows(&[entry]);
        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec![
                "SHA-256",
                "SHA-1",
                "MD5",
                &crate::fl!("file-verify-item-signature"),
                &crate::fl!("file-verify-item-signature-kind"),
                &crate::fl!("file-verify-item-signer"),
            ]
        );
        assert_eq!(rows[4][2], crate::fl!("file-verify-signature-catalog"));
        // 埋め込み署名のときは種類の行を出さない（既定の姿を余計な行で埋めない）。
        assert_eq!(verify_rows(&[embedded]).len(), 5);
    }

    /// 未検証（`None`）は署名の行を出さない。**「署名されていません」とは別物**で、
    /// 混同すると見ていないものを「無い」と断定することになる。
    #[test]
    fn an_unchecked_signature_produces_no_rows() {
        init_i18n();
        let entries = vec![hashed("setup.exe", b"abc")];
        assert_eq!(verify_rows(&entries).len(), 3);
    }

    /// 検証できなかったことも伏せない（理由を値の欄に出す）。
    #[test]
    fn a_verification_error_is_shown_with_its_reason() {
        init_i18n();
        let mut entry = hashed("setup.exe", b"abc");
        entry.signature = Some(Err("ハンドルが無効です".to_string()));
        let rows = verify_rows(&[entry]);

        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3][1], crate::fl!("file-verify-item-signature"));
        assert!(rows[3][2].contains("ハンドルが無効です"), "{:?}", rows[3]);
    }

    /// 判定ごとに違う文言になる（「失効している」と「失効か分からない」が同じ文になっていない）。
    #[test]
    fn every_verdict_has_its_own_wording() {
        init_i18n();
        let verdicts = [
            SignatureTrust::Trusted,
            SignatureTrust::NoSignature,
            SignatureTrust::NotApplicable,
            SignatureTrust::Malformed,
            SignatureTrust::BadDigest,
            SignatureTrust::UntrustedRoot,
            SignatureTrust::ExplicitDistrust,
            SignatureTrust::Expired,
            SignatureTrust::Revoked,
            SignatureTrust::RevocationUnavailable,
            SignatureTrust::NotTrusted,
            SignatureTrust::Other(-1),
        ];
        let mut texts: Vec<String> = verdicts.iter().map(|t| trust_text(*t)).collect();
        assert!(texts.iter().all(|t| !t.is_empty()));
        let count = texts.len();
        texts.sort();
        texts.dedup();
        assert_eq!(texts.len(), count, "判定ごとに別の文言であるべき");
    }

    /// 判定できなかったときは HRESULT を添える（潰すと理由を追えない）。
    #[test]
    fn an_unknown_verdict_carries_the_status_code() {
        init_i18n();
        let text = trust_text(SignatureTrust::Other(0x8007_0005_u32 as i32));
        assert!(text.contains("0x80070005"), "実際: {text}");
    }

    /// サマリの内訳は**一覧に出る行と同じ基準**で数える（食い違うとどちらが正か決められない）。
    #[test]
    fn the_summary_counts_match_what_the_list_shows() {
        init_i18n();
        let entries = vec![
            signed("a.exe", SignatureTrust::Trusted),
            signed("b.exe", SignatureTrust::Revoked),
            signed("c.exe", SignatureTrust::NoSignature),
            // 拡張子が対象外なので未署名には数えない（行も出ない）。
            signed("d.txt", SignatureTrust::NoSignature),
            // 署名を持てない形式は数えない。
            signed("e.jpg", SignatureTrust::NotApplicable),
        ];
        assert_eq!(
            signature_counts(&entries),
            SignatureCounts {
                trusted: 1,
                problem: 1,
                unsigned: 1,
            }
        );

        // 要約には 3 つの内訳がすべて出る（`fl!` はメッセージ id にリテラルしか取れないので
        // 1 つずつ書く）。
        let summary = summary_text(&entries, true);
        for fragment in [
            crate::fl!("file-verify-summary-signature-trusted", count = 1),
            crate::fl!("file-verify-summary-signature-problem", count = 1),
            crate::fl!("file-verify-summary-signature-unsigned", count = 1),
        ] {
            assert!(
                summary.contains(fragment.trim()),
                "{fragment} が要約に無い: {summary}"
            );
        }
    }

    /// 判定が付かなかったものも「要確認」に数える（黙って「有効」側へ寄せない）。
    #[test]
    fn undecidable_verdicts_count_as_needing_review() {
        init_i18n();
        let mut error_entry = hashed("a.exe", b"abc");
        error_entry.signature = Some(Err("boom".to_string()));
        let entries = vec![error_entry, signed("b.exe", SignatureTrust::Other(-1))];

        assert_eq!(
            signature_counts(&entries),
            SignatureCounts {
                trusted: 0,
                problem: 2,
                unsigned: 0,
            }
        );
    }

    /// **署名を検証していないことは明示する。** 何も書かないと、署名の行が無いことが
    /// 「署名が無い」と読まれる。
    #[test]
    fn the_summary_says_when_signatures_were_not_checked() {
        init_i18n();
        let entries = vec![hashed("setup.exe", b"abc")];
        let skipped = summary_text(&entries, false);
        let checked = summary_text(&entries, true);

        assert!(
            skipped.contains(crate::fl!("file-verify-summary-signature-skipped").trim()),
            "実際: {skipped}"
        );
        assert_ne!(skipped, checked);
    }

    /// 署名を持ちようがないファイルばかりなら、要約に署名の話は出さない
    /// （「署名 0 個」と書いても伝わる情報が無い）。
    #[test]
    fn the_summary_stays_quiet_when_nothing_could_be_signed() {
        init_i18n();
        let entries = vec![signed("photo.jpg", SignatureTrust::NotApplicable)];
        assert_eq!(
            summary_text(&entries, true),
            crate::fl!("file-verify-summary", files = 1)
        );
    }

    /// 「すべてコピー」には署名の行も入る（一覧と同じ内容がクリップボードへ行く）。
    #[test]
    fn copy_all_includes_the_signature_rows() {
        init_i18n();
        let entries = vec![signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Contoso Ltd."],
            None,
        )];
        let lines: Vec<String> = copy_all_text(&entries)
            .split("\r\n")
            .map(str::to_string)
            .collect();

        assert_eq!(lines.len(), verify_rows(&entries).len());
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&crate::fl!("file-verify-item-signer"))),
            "実際: {lines:?}"
        );
    }
}
