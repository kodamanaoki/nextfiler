//! 詳細表示の列幅オートフィット（#1499）。
//!
//! 列の内容（ヘッダーラベルと全行のセルテキスト）が収まる幅を求めて列へ適用する。入口は
//! **列境界のダブルクリック**とヘッダー右クリックメニューの 2 つで、確定した幅は列ドラッグ
//! （#834）と同じ経路——`ColumnState.widths` の上書き ＋ `pending_widths` ＋
//! `ILVN_COLUMN_RESIZED`——で `ViewProperties.column_widths` へ保存される。
//!
//! # 全件測ると止まる
//!
//! 1 行 1 列の幅は `DrawTextW`（`DT_CALCRECT`）で測る。描く側と同じ関数でないと丸めが 1px
//! ずれ、幅ぴったりに合わせたはずの末尾が `DT_END_ELLIPSIS` に食われる（#1470 と同じ理由）。
//! ただしこれは 1 件 **≈24µs**（本ワークツリーの debug ビルド実測。日本語はフォントリンクを
//! 通る）で、10 万件のフォルダーで全件測ると 2 秒級 UI が止まる。GDI 支配の処理は release でも
//! 縮まない（#1688 の実測）ので、ビルドを変えても解決しない。
//!
//! そこで **GDI を使わない見積もりで候補を上位 [`SHORTLIST_LIMIT`] 件へ絞ってから実測**する。
//! 件数がこの上限以下のフォルダーでは全行が候補に入るので**結果は全件実測と同じ**になり、
//! 上限を超える一覧でだけ「見積もりの順位付けが上位 N 件を取り違えたら数 px 足りない」という
//! 誤差が入りうる（そのとき起きるのは、その 1 行だけが従来どおり「…」で省略されること）。
//! 上限は伏せずに仕様書（`docs/dev/specs/ui/listview.md`）へ書いてある。
//!
//! 見積もりは `GetCharWidth32W` で引いた **ASCII の実文字送り**と、それ以外を 1em
//! （`tmHeight`）とみなした和。ASCII 名は実幅にごく近く、日本語名は全角 1em で数えられる。
//!
//! 合わせる相手は**そのとき一覧に載っている行**（フィルター後の可視集合）。ストリーミング列挙
//! （#533）の途中なら、その時点までに届いた行に合う。押した瞬間の見た目に合わせるという意味で、
//! これが素直な挙動になる。
//!
//! # 常時オートフィット（#1829）
//!
//! 設定 `[columns] auto_fit` が on のあいだは、上の 2 つの入口に加えて**内容や列構成が変わる
//! たびに全列を合わせ直す**。追随すべき点は多い（列挙完了・ストリーミングの各バッチ・即時
//! フィルター #642・可視カラム切替 #836・表示モード・DPI / テーマ再適用・ロケール切替・
//! 非同期ロール解決の着地 #1105）ので、**入口を数えずに合流点で印を立てる**:
//!
//! - 内容の変化 → [`super::sync_model_layout`]。モデルを触る 16 経路がすべてここを通る。
//! - 列構成・ヘッダーラベルの変化 → [`super::relabel_headers`]。列を作り直す 6 経路と
//!   ロケール切替がここを通る（通っていることは `the_column_metrics_have_a_single_install_point`
//!   が走査で固定する）。
//!
//! 実行はそこでは行わず、[`mark_dirty`] が印を立て、次の `WM_PAINT` が
//! [`arm_if_dirty`] で [`DEBOUNCE_MS`] のタイマーを張る。**タイマーは張り直しでデバウンスされる**
//! ので、256 件ごとに届くストリーミングのバッチ（`local_filesystem::query::LISTING_BATCH_SIZE`）
//! では 1 度も走らず、列挙が落ち着いてから 1 回だけ合わせる。即時実行にすると初回バッチの
//! 256 件に合わせてから完了時に合わせ直す二段跳ねになり、10 万件では「モデル 1 周」
//! （release 実測 ≈105ms / debug ≈617ms）がバッチ数ぶん積み上がる。
//!
//! **on のあいだ幅は保存しない。** オートフィットの結果もドラッグで変えた幅も
//! `ViewProperties.column_widths` へは書かない（[`super::stage_pending_widths`] が止める）。
//! 書いてしまうと、開いたフォルダーの数だけ「最後に見たときの内容幅」が config へ溜まり、
//! off に戻した利用者には身に覚えのない幅が残る。off の間の保存済みの幅はそのまま無傷で、
//! off に戻せば復活する。

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    GetCharWidth32W, GetDC, HDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::super::columns::{self, ColumnId};
use super::{ViewMode, ViewState};

// ============================================================
// 常時オートフィット（#1829）
// ============================================================

/// 常時オートフィットが有効か——**プロセス全体で 1 つ**。
///
/// ビューごとに配らないのは、`ItemListView::new` が受け取るのが `&Theme` だけで、設定を渡す
/// 口を新設すると「新しいタブにだけ効かない」形の穴が開くため（#1430 の doc が挙げている
/// `set_inactive_dim` の穴と同じ）。自然順ソート（`application::name_sort::NATURAL_SORT`）と
/// 同じ位置づけで、初期値は設定の既定と同じ定数から取る。
static AUTO_FIT: AtomicBool = AtomicBool::new(crate::domain::config::DEFAULT_AUTO_FIT_COLUMNS);

/// 常時オートフィット（#1829）が有効か。
pub fn auto_fit_columns_enabled() -> bool {
    AUTO_FIT.load(AtomicOrdering::Relaxed)
}

/// 常時オートフィットの有効/無効を設定する。起動時の設定反映と、設定ダイアログでの変更時に
/// 呼ぶ。**開いているビューへの反映は呼び出し側の仕事**
/// （`ViewSettingsController::apply_auto_fit_columns`）。
pub fn set_auto_fit_columns_enabled(enabled: bool) {
    AUTO_FIT.store(enabled, AtomicOrdering::Relaxed);
}

/// 印が立ってから実際に合わせるまでの待ち（ミリ秒）。
///
/// ストリーミング列挙のバッチ間隔より長く、操作の手応えを損なわない範囲。短くするとバッチごとに
/// 走り、長くすると「開いてしばらく合っていない」時間が延びる。
pub(super) const DEBOUNCE_MS: u32 = 150;

/// 内容・列構成が変わったので合わせ直す必要がある、と印を立てる（#1829）。
///
/// **設定の on/off は見ない。** ここで off を見て捨てると、設定を on にした瞬間に印が無く、
/// 次に内容が変わるまで合わないビューが残る。実際に走らせるかは [`arm_if_dirty`] が決める。
///
/// 併せて「張り済み」を落とす。デバウンスが数え直すのは**新しい変化が来たとき**で、描画が
/// 来ただけのときではない（[`arm_if_dirty`] を参照）。
pub(super) fn mark_dirty(state: &mut ViewState) {
    state.columns.autofit_dirty = true;
    state.columns.autofit_armed = false;
}

/// 印が立っていれば、合わせ直すタイマーを張る（#1829）。`WM_PAINT` から呼ぶ。
///
/// 同じ ID で張り直すとタイマーは先頭から数え直すので、これがそのままデバウンスになる。ただし
/// **張り直すのは新しい印が来たときだけ**（`autofit_armed`）。毎 `WM_PAINT` で無条件に張り直すと
/// 測っているのが「内容の静穏」ではなく「描画の静穏」になり、一覧の上でマウスを動かしている
/// あいだ（hover の行単位無効化が 1 コマごとに `WM_PAINT` を呼ぶ）はいつまでも明けない。
///
/// **印はここでは落とさない**——落とすのは実際に合わせた [`run_pending`] だけ。詳細表示でない
/// あいだ・列をドラッグしているあいだは張らずに印を残す（前者は詳細へ戻ったときに、後者は
/// 手を離した後の変化で合わせる。ドラッグ中に全列の幅が入れ替わると、掴んでいる境界が
/// `resize.orig_width` 基準で書き戻されて見た目だけ跳ねる）。
pub(super) fn arm_if_dirty(hwnd: HWND, state: &mut ViewState) {
    if !state.columns.autofit_dirty
        || state.columns.autofit_armed
        || !auto_fit_columns_enabled()
        || state.mode != ViewMode::List
        || state.columns.resize.is_some()
    {
        return;
    }
    state.columns.autofit_armed = true;
    unsafe {
        SetTimer(Some(hwnd), super::AUTOFIT_TIMER_ID, DEBOUNCE_MS, None);
    }
}

/// デバウンスが明けた。全列を合わせ直す（#1829）。`WM_TIMER` から呼ぶ。
///
/// 幅は [`super::stage_pending_widths`] が止めるので config へは書かれない。合わせられなかった
/// 回（`client_width` が未確定・DC を取れない・詳細表示でない）は**印を残す**——落とすと、
/// 次に内容が変わるまで合わないビューになる。
pub(super) fn run_pending(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), super::AUTOFIT_TIMER_ID);
    }
    {
        // `autofit` が自分で `state_mut` を取り直すので、可変借用はここで手放す。
        let Some(state) = (unsafe { super::state_mut(hwnd) }) else {
            return;
        };
        state.columns.autofit_armed = false;
        if !auto_fit_columns_enabled() {
            state.columns.autofit_dirty = false;
            return;
        }
        // 幅が未確定（`WM_SIZE` 前・最小化中でクライアントが 0）なら合わせない。`clamp_width` が
        // 上限を掛けない枝へ入り、画面に入らない幅で確定してしまう。印は残して次の描画へ回す。
        if state.client_width <= 0 {
            return;
        }
        // **列ドラッグ中かはここでも見る。** [`arm_if_dirty`] が抑えるのは新しい予約だけで、
        // 予約済みのタイマーはドラッグ開始で止めていない。張ってから 150ms 以内に境界を掴むと
        // ここがドラッグの最中に走り、全列の幅が入れ替わったところへ次の `WM_MOUSEMOVE` が
        // 掴んだ列だけを `resize.orig_width` 基準で書き戻す——避けたはずの跳ねがそのまま起きる
        // （PR#1983 レビュー P2）。印は残し、手を離した後に `finish_column_resize` が張り直す。
        if state.columns.resize.is_some() {
            return;
        }
    }
    if autofit(hwnd, Target::All) {
        if let Some(state) = unsafe { super::state_mut(hwnd) } {
            state.columns.autofit_dirty = false;
        }
        // 幅が変わったので、開いているインラインリネーム（#899）の EDIT を新しい名前セルへ
        // 追従させる。`WM_SIZE` と同じ扱い——「状態」列の解決やストリーミングのバッチは編集を
        // 畳まないので、**編集中に着地する経路が実在する**。
        super::inline_edit::reposition(hwnd);
    }
}

/// テストの間だけ常時オートフィットの有効/無効を固定する RAII ガード（#1829）。
///
/// フラグはプロセス全体で 1 つなので、`cargo test` の並列実行では触るテスト同士が影響し合う。
/// 専用の `Mutex` で直列化し、`Drop` で元の値へ戻す（`name_sort::NaturalSortGuard` と同じ形）。
#[cfg(test)]
pub(crate) struct AutoFitGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl AutoFitGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // 別のテストが panic して毒されていても、守っているのは単なる bool なので続行できる。
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = auto_fit_columns_enabled();
        set_auto_fit_columns_enabled(enabled);
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for AutoFitGuard {
    fn drop(&mut self) {
        set_auto_fit_columns_enabled(self.previous);
    }
}

/// 実測する候補の上限（#1499）。件数がこれ以下の一覧は全行を実測するので、結果は全件実測と
/// 厳密に同じになる。1 件 ≈24µs（debug 実測）なので、上限に張り付いても実測は 50ms 程度。
pub(super) const SHORTLIST_LIMIT: usize = 2_000;

/// オートフィットの対象（#1499）。
///
/// 列は**安定 ID で指す**。表示上の並び順 index を持ち回ると、右クリックしてからメニューを
/// 選ぶまでの間に可視カラムが変わった場合に別の列を掴む（#1440 で塞いだのと同じ形）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Target {
    /// 指定の 1 列だけ。
    One(ColumnId),
    /// 現在表示中の全列。
    All,
}

// ============================================================
// 幅の見積もり（GDI を使わない）
// ============================================================

/// 実測前の並べ替えに使う、GDI を呼ばない文字幅の見積もり（#1499）。
///
/// **上界ではなく推定値**である。候補の順位付けにしか使わないので、多少外れても効くのは
/// 「上限を超える一覧で候補に入れそこねた行が 1 つ省略される」ところまでで、幅そのものは
/// 常に実測値から決まる。
pub(super) struct WidthGuess {
    /// `0x20..=0x7E` の文字送り（`GetCharWidth32W` の実値）。
    ascii: [i32; 95],
    /// ASCII 以外 1 文字（UTF-16 1 単位）ぶんの見積もり。全角はおおむね 1em に収まる。
    other: i32,
}

impl WidthGuess {
    /// `hdc` に選択中のフォントから見積もり表を作る。
    ///
    /// # Safety
    /// `hdc` は有効な DC で、描画用フォントが選択済みであること。
    pub(super) unsafe fn from_dc(hdc: HDC) -> Self {
        let em = unsafe { crate::presentation::text_draw::line_height(hdc) };
        let mut ascii = [em; 95];
        let mut buf = [0i32; 95];
        // 引けないフォント（シンボル等）では全部 1em のままにしておく。順位付けが粗くなるだけ。
        if unsafe { GetCharWidth32W(hdc, 0x20, 0x7E, buf.as_mut_ptr()) }.as_bool() {
            for (dst, src) in ascii.iter_mut().zip(buf.iter()) {
                *dst = (*src).max(0);
            }
        }
        Self { ascii, other: em }
    }

    /// `text` を 1 行で描くのに要る幅の見積もり。
    pub(super) fn estimate(&self, text: &str) -> i32 {
        text.encode_utf16().fold(0i32, |acc, u| {
            let w = match usize::from(u).checked_sub(0x20) {
                Some(i) if u <= 0x7E => self.ascii[i],
                // 制御文字は描かれないので 0、それ以外（非 ASCII）は 1em。
                Some(_) => self.other,
                None => 0,
            };
            acc.saturating_add(w)
        })
    }
}

// ============================================================
// 候補の絞り込み（純粋・テスト可能）
// ============================================================

/// 見積もりの大きい順に最大 `limit` 件だけ残す候補集合（#1499）。
///
/// `limit` に届くまでは無条件で取り込み、以降は**最小の候補を上回るときだけ**入れ替える。
/// 文字列の複製は取り込むと決まってから行う。
pub(super) struct Shortlist {
    limit: usize,
    /// `(見積もり, テキスト)`。`Reverse` で最小値が先頭に来る（＝押し出す相手が O(1) で分かる）。
    heap: BinaryHeap<Reverse<(i32, String)>>,
}

impl Shortlist {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            heap: BinaryHeap::new(),
        }
    }

    /// 候補を 1 件差し出す。空文字列は幅に効かないので捨てる。
    pub(super) fn offer(&mut self, text: &str, guess: &WidthGuess) {
        if text.is_empty() {
            return;
        }
        let est = guess.estimate(text);
        if self.heap.len() >= self.limit {
            // 現在の最小を上回らないなら複製もしない。同値は入れ替えない（複製を減らす）。
            match self.heap.peek() {
                Some(Reverse((min_est, _))) if est <= *min_est => return,
                _ => {
                    self.heap.pop();
                }
            }
        }
        self.heap.push(Reverse((est, text.to_string())));
    }

    /// 実測にかける候補を取り出す。同じ綴りは 1 回しか測らない（種類・サイズ・日時の列は
    /// 同じ値が大量に並ぶので、ここで潰さないと同一文字列を上限いっぱい測ることになる）。
    pub(super) fn into_texts(self) -> Vec<String> {
        let mut texts: Vec<String> = self.heap.into_iter().map(|Reverse((_, t))| t).collect();
        texts.sort_unstable();
        texts.dedup();
        texts
    }
}

// ============================================================
// 適用
// ============================================================

/// `target` の列をオートフィットする（#1499）。幅を 1 列でも決められたら `true`（呼び出し側が
/// `ILVN_COLUMN_RESIZED` を親へ送り、config へ保存させる）。
///
/// ヘッダーを持たない Tree/Grid モードでは何もしない。「場所」列（#653）は幅を永続化しない
/// 列なので、幅は合わせるが `pending_widths` には載せない（#834 と同じ扱い）。
pub(super) fn autofit(hwnd: HWND, target: Target) -> bool {
    let Some(state) = (unsafe { super::state_mut(hwnd) }) else {
        return false;
    };
    if state.mode != ViewMode::List || state.metrics.columns.is_empty() {
        return false;
    }
    // 全列のときは、合わせた結果で列が出入りする（#1422）。内容へ縮めた列のぶん空いた幅へ
    // 隠れていた列が戻ると、その列は既定幅のまま一度も測られていない。戻った列も測り、
    // その幅で判定し直す——を、測っていない列が無くなるまで繰り返す。測った列は二度と
    // 測らないので、繰り返しは列数で頭打ちになる。
    let mut measured: Vec<ColumnId> = Vec::new();
    let mut pending = std::collections::BTreeMap::new();
    loop {
        let targets: Vec<usize> = match target {
            Target::All => state
                .metrics
                .columns
                .iter()
                .enumerate()
                .filter(|(_, spec)| !measured.contains(&spec.column))
                .map(|(i, _)| i)
                .collect(),
            Target::One(id) => state
                .metrics
                .columns
                .iter()
                .position(|spec| spec.column == id)
                .into_iter()
                .collect(),
        };
        if targets.is_empty() {
            break;
        }

        // 描画と同じフォントを選んだ DC で測る（別のフォントで測ると、合わせたはずの幅に収まらない）。
        let widths: Vec<(usize, i32)> = unsafe {
            let hdc = GetDC(Some(hwnd));
            if hdc.is_invalid() {
                break;
            }
            let old = SelectObject(hdc, HGDIOBJ(state.font.0));
            let guess = WidthGuess::from_dc(hdc);
            // 候補の絞り込みは**一覧を 1 周する間に対象列ぶんまとめて**行う。列ごとに周回すると、
            // 全列オートフィットで `ItemModel::data`（1 件あたり文字列を数本組み立てる）を列数倍
            // 呼ぶことになり、絞り込みで削ったぶんがそのまま戻ってくる。
            let shortlists = collect_candidates(state, &guess, &targets);
            let widths = targets
                .iter()
                .zip(shortlists)
                .map(|(&i, texts)| (i, fitted_width(state, hdc, i, texts)))
                .collect();
            SelectObject(hdc, old);
            ReleaseDC(Some(hwnd), hdc);
            widths
        };

        measured.extend(targets.iter().map(|&i| state.metrics.columns[i].column));
        pending.extend(apply(state, &widths));
        // 全列を内容へ合わせると合計がクライアント幅を超えうる。そのときは優先度の低い列から
        // 隠す（#1422）。1 列だけのときは判定しない——合わせた当の列が真っ先に消えることがある
        // （`refresh_auto_hide` の doc）。隠したときに `install_metrics` が立てる印は、残った列が
        // もう合っているので常時オートフィットの `run_pending` が直後に落とす（合わせ直しは
        // 起きない）。
        if target != Target::All || !super::refresh_auto_hide(state) {
            break;
        }
    }
    if measured.is_empty() {
        return false;
    }
    // 保存へ渡すのは全回ぶんをまとめて 1 度だけ。回ごとに渡すと pending は上書きなので、
    // 最後の回に測った列（＝戻ってきた列）の幅しか config へ届かない。
    super::stage_pending_widths(state, pending);
    super::update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// 求めた幅（device px）を列と上書き（96dpi 論理 px）へ入れ、親へ渡す pending に載せる分を返す。
///
/// **オートフィットした列だけ**を pending に載せる。未指定の列まで載せるとフォルダー個別値として
/// 固定され、`resolved_column_widths` の列単位フォールバックが壊れる（#834 と同じ規約）。
/// 載せるのは呼び出し側（[`autofit`]）で、全回ぶんをまとめて [`super::stage_pending_widths`] へ
/// 1 度だけ渡す。常時オートフィット中（#1829）はそこが保存そのものを止める。
fn apply(
    state: &mut ViewState,
    widths: &[(usize, i32)],
) -> std::collections::BTreeMap<String, i32> {
    let mut pending = std::collections::BTreeMap::new();
    for &(index, width) in widths {
        let Some(spec) = state.metrics.columns.get_mut(index) else {
            continue;
        };
        spec.width = width;
        let column = spec.column;
        let logical = super::logical_width(width, state.dpi);
        state.columns.widths.insert(column, logical);
        if column != columns::LOCATION {
            pending.insert(column.as_str().to_string(), logical);
        }
    }
    state.layouter.set_columns(state.metrics.columns.clone());
    pending
}

/// 対象列ぶんの実測候補を、一覧を 1 周する間にまとめて集める（#1499）。
///
/// 戻り値は **`targets` と 1 対 1 で同じ並び**。範囲外の index を `filter_map` で落とすと、以降の
/// `zip` が 1 つずれて「別の列の候補で幅を決める」形の取り違えになるので、落とさず `None` の枠を
/// 残す（現状の呼び出し口はどれも有効な index を渡すが、崩れたときに静かに間違えない形にする）。
/// モデルが無いビューでは空の候補列が並ぶ（ヘッダーラベルだけで幅が決まる）。
fn collect_candidates(
    state: &ViewState,
    guess: &WidthGuess,
    targets: &[usize],
) -> Vec<Vec<String>> {
    let cols: Vec<Option<ColumnId>> = targets
        .iter()
        .map(|&i| state.metrics.columns.get(i).map(|spec| spec.column))
        .collect();
    let mut lists: Vec<Shortlist> = cols
        .iter()
        .map(|_| Shortlist::new(SHORTLIST_LIMIT))
        .collect();
    if let Some(model) = state.model.as_deref() {
        for row in 0..model.count() {
            let Some(roles) = model.data(row) else {
                continue;
            };
            let stable_id = model.stable_id(row);
            for (column, list) in cols.iter().zip(lists.iter_mut()) {
                let Some(column) = *column else { continue };
                // 名前列はここで既に無害化済み（#1987）。描く側と同じ綴りを測らないと、
                // 広がった `<U+202E>` のぶん列幅が足りず末尾が「…」に食われる。
                list.offer(
                    &super::effective_cell_text(&state.cell_overrides, stable_id, column, &roles),
                    guess,
                );
            }
        }
    }
    lists.into_iter().map(Shortlist::into_texts).collect()
}

/// ヘッダーラベル（実測幅 `label`）由来の下限。左右パディングに、三角（主キー）の予約幅を足し、
/// ソートできる列（`sortable`）にはさらに序数（副キー、#1462）の予約幅を足す。どちらも現在の
/// ソートに関わらず常に見込む（列がいつ主・副キーになっても省略されない）。ソートできない列
/// （場所・状態など）は副キーにならないので序数の幅は要らない。三角の幅は #1499 以来すべての
/// 列で見込んでおり、ここでは変えない。
fn header_label_floor(label: i32, sortable: bool, scale: impl Fn(i32) -> i32) -> i32 {
    let ordinal = if sortable {
        scale(super::SORT_ORDINAL_WIDTH)
    } else {
        0
    };
    label + super::CELL_PADDING * 2 + scale(super::SORT_INDICATOR_WIDTH) + ordinal
}

/// 列 `index` の内容が収まる幅（device px）。`candidates` は [`collect_candidates`] が絞った
/// セル文字列。
///
/// ヘッダーラベル（＋ソートインジケータと副キー序数の予約幅、[`header_label_floor`]）を下限にし、
/// そこへ各セルの幅を重ねる。
/// **インジケータ幅は現在ソート中かに関わらず常に見込む**——ソート列が移ると同じ幅でラベルが
/// 削られるため、「合わせた直後は入っていたのに並べ替えたら…になる」を避ける。
///
/// 上限はクライアント幅。1 件の極端に長い名前で列が画面外まで伸び、他の列へ手が届かなくなる
/// のを防ぐ。下限は列ドラッグと同じ [`col_min_width`](super::col_min_width)（名前列だけ広い・#1911）。
fn fitted_width(state: &ViewState, hdc: HDC, index: usize, candidates: Vec<String>) -> i32 {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    let Some(spec) = state.metrics.columns.get(index) else {
        return scale(super::COL_MIN_WIDTH);
    };

    // セルの左オフセット（名前列はチェックボックス＋アイコンぶん内側から始まる）と右余白。
    // 描画側（`name_cell_geometry`）から引いて二重定義を作らない。
    let text_left = if spec.column == columns::NAME {
        super::renderer::name_cell_geometry(state, 0, 0, state.metrics.row_height, 0, 0)
            .text
            .left
    } else {
        super::CELL_PADDING
    };
    let extra = text_left + super::CELL_PADDING;

    // ヘッダーラベル由来の下限。
    let header = state.headers.get(index).map(String::as_str).unwrap_or("");
    let mut widest = if header.is_empty() {
        0
    } else {
        let label = unsafe { crate::presentation::text_draw::measure_width(hdc, header) };
        header_label_floor(label, columns::sort_role(spec.column).is_some(), scale)
    };
    for text in candidates {
        let w = unsafe { crate::presentation::text_draw::measure_width(hdc, &text) } + extra;
        widest = widest.max(w);
    }

    clamp_width(
        widest,
        super::col_min_width(spec.column, state.dpi),
        state.client_width,
    )
}

/// 求めた内容幅を列幅の下限・上限で挟む（#1499）。
///
/// 上限はクライアント幅だが、**下限を下回らせない**。`i32::clamp` は `min > max` で panic するので、
/// ペインを最小幅より狭くしたときにここが落ちる（`min` で押さえずに `client_width` をそのまま
/// 上限にすると、実際にその状態を作れる）。
///
/// `client_width` が 0——`WM_SIZE` 前でまだ幅が確定していないビュー——では上限を掛けない。
/// 0 を上限にすると、内容がどうであれ最小幅へ潰れる。
fn clamp_width(widest: i32, min: i32, client_width: i32) -> i32 {
    let max = if client_width > 0 {
        client_width.max(min)
    } else {
        i32::MAX / 2
    };
    widest.clamp(min, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ヘッダーラベル由来の下限は、ソートできる列では三角（主キー）と序数（副キー、#1462）の
    /// 予約幅を常に含む。序数分を落とすと、列があとから副キーになったときにラベルが省略記号になる。
    #[test]
    fn header_floor_always_reserves_triangle_and_ordinal() {
        use super::super::{CELL_PADDING, SORT_INDICATOR_WIDTH, SORT_ORDINAL_WIDTH};
        let identity = |v: i32| v;
        assert_eq!(
            header_label_floor(50, true, identity),
            50 + CELL_PADDING * 2 + SORT_INDICATOR_WIDTH + SORT_ORDINAL_WIDTH
        );
        let double = |v: i32| v * 2;
        assert_eq!(
            header_label_floor(50, true, double) - header_label_floor(50, true, identity),
            SORT_INDICATOR_WIDTH + SORT_ORDINAL_WIDTH,
            "予約幅は DPI スケールに従う"
        );
        // ソートできない列（場所・状態など）は副キーにならないので序数の幅を見込まない。三角の
        // 幅は従来どおり見込む。
        assert_eq!(
            header_label_floor(50, false, identity),
            50 + CELL_PADDING * 2 + SORT_INDICATOR_WIDTH
        );
    }

    /// 見積もりは実測の代わりではなく順位付け専用だが、**長い文字列ほど大きい**という単調性が
    /// 無いと候補選びが機能しない。
    #[test]
    fn estimate_grows_with_the_text() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        assert_eq!(guess.estimate(""), 0);
        assert_eq!(guess.estimate("abc"), 24);
        assert_eq!(guess.estimate("日本語"), 57, "非 ASCII は 1em で数える");
        assert!(
            guess.estimate("日本語") > guess.estimate("abc"),
            "同じ文字数なら全角のほうが広いと見積もる"
        );
    }

    /// 上限以下なら全件が候補に残る＝結果は全件実測と同じになる。
    #[test]
    fn shortlist_keeps_everything_under_the_limit() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(10);
        for name in ["a", "bb", "ccc"] {
            list.offer(name, &guess);
        }
        let mut texts = list.into_texts();
        texts.sort();
        assert_eq!(texts, vec!["a", "bb", "ccc"]);
    }

    /// 上限を超えたら**見積もりの大きい順**に残る。小さいものから捨てないと、絞り込みが
    /// 「先着順」になって一番広い行を落とす。
    #[test]
    fn shortlist_keeps_the_widest_candidates() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(2);
        for name in ["aaaa", "a", "aaaaaaaa", "aa"] {
            list.offer(name, &guess);
        }
        let mut texts = list.into_texts();
        texts.sort();
        assert_eq!(texts, vec!["aaaa", "aaaaaaaa"]);
    }

    /// 同じ綴りは 1 回しか測らない（種類・日時の列は同じ値が大量に並ぶ）。空文字列は候補にしない。
    #[test]
    fn shortlist_drops_duplicates_and_blanks() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(10);
        for name in ["", "txt", "txt", "txt", ""] {
            list.offer(name, &guess);
        }
        assert_eq!(list.into_texts(), vec!["txt"]);
    }

    /// 幅の挟み込み。**ペインが最小幅より狭くても落ちない**ことが要点で、`client_width` を
    /// そのまま上限にすると `min > max` で `clamp` が panic する。
    #[test]
    fn clamp_width_never_inverts_its_bounds() {
        // 通常。内容幅が上下限の内側ならそのまま。
        assert_eq!(clamp_width(200, 40, 800), 200);
        // 内容が広すぎればクライアント幅で頭打ち（1 件の長い名前で列が画面外へ出ない）。
        assert_eq!(clamp_width(5000, 40, 800), 800);
        // 内容が狭すぎれば最小幅。
        assert_eq!(clamp_width(5, 40, 800), 40);
        // クライアントが最小幅より狭い——panic せず最小幅を返す。
        assert_eq!(clamp_width(200, 40, 10), 40);
        assert_eq!(clamp_width(5, 40, 10), 40);
        // 幅が未確定（WM_SIZE 前）なら上限を掛けない。最小幅へ潰さない。
        assert_eq!(clamp_width(5000, 40, 0), 5000);
    }

    /// 上限を超える入力でも、候補の数は上限を超えない（実測回数の上限がここで決まる）。
    #[test]
    fn shortlist_never_exceeds_the_limit() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(3);
        for i in 0..100 {
            list.offer(&format!("name{i:03}"), &guess);
        }
        assert!(list.into_texts().len() <= 3);
    }
}
