//! DriveBar（#881）の空き容量表示。
//!
//! 表示先は 2 か所:
//!
//! - **ドロップダウン項目**: 各ドライブに「空き / 全体」を併記し、ドライブを切り替えなくても
//!   容量を比べられるようにする（ステータスバー #680 は現在ドライブぶんしか出せない）。
//!   ポップアップメニューは項目ごとのツールチップを持てないため、`\t` 区切りの右寄せ列で表す。
//! - **島（フィールド）のツールチップ**: 選択中ドライブの容量。折りたたみ時に hover で読める。
//!
//! 問い合わせ（`GetDiskFreeSpaceExW`）は常時ポーリングせず、ドロップダウンを開いた時と
//! hover 開始時にだけ走る（Issue #881 の「ナビゲーション時・ジョブ完了時に更新」に相当する
//! ユーザー操作の節目）。取得できないドライブ（メディア無し・切断済みマップドライブ等）は
//! 容量を出さずドライブ名だけにフォールバックする。
//!
//! # UI スレッドを塞がないこと（実測）
//!
//! **`GetDiskFreeSpaceExW` は速いとは限らない。** 実機のマップネットワークドライブ
//! （`\\NAS\Share`）で**接続中かつコールドのとき 5,841ms**（ウォームは 1ms）を計測した
//! （ローカル固定ディスクとメディア無しの光学ドライブはいずれも 0ms）。
//! `with_fail_critical_errors` が抑えるのは「ディスクを挿入してください」ダイアログと
//! **切断済み**ドライブの待ちだけで（切断中の同 NAS は 390µs で `ERROR_NOT_READY` を返す。
//! 包まないと何十秒も返らない）、**接続中のドライブの遅さは抑えられない**。全ドライブを
//! UI スレッドで同期問い合わせすると、ドロップダウンを開いた瞬間にアプリが数秒固まる。
//!
//! そこで問い合わせは背景スレッドへ出し、[`PROBE_BUDGET`] だけ待って**間に合ったぶんだけ**
//! を使う。間に合わなかったドライブは容量を出さず、遅れて返った値はキャッシュに載って次回
//! 以降に出る（容量は秒単位で変わるものではないので、1 回遅れて出て困ることはない）。

use super::state::DriveBarState;
use crate::infrastructure::drives_root_filesystem::with_fail_critical_errors;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::utils::{disk_free_total, format_disk_free_total};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// 背景スレッドの結果を待つ上限。ローカル固定ディスクは実測 0ms なので、通常のドライブ構成では
/// 一度も待たされない。遅いリモートドライブだけがこの上限で打ち切られ、次回表示へ回る。
const PROBE_BUDGET: Duration = Duration::from_millis(400);

/// ドライブ文字列 → `(空き, 総容量)` の共有キャッシュ。背景スレッドが書き、UI スレッドが読む。
pub(crate) type CapacityCache = Arc<Mutex<HashMap<String, (u64, u64)>>>;

pub(crate) fn new_cache() -> CapacityCache {
    Arc::new(Mutex::new(HashMap::new()))
}

/// `drives` の容量を背景スレッドで問い合わせ、[`PROBE_BUDGET`] 以内に返ったぶんをキャッシュへ
/// 反映してから、キャッシュ全体のスナップショットを返す。**UI スレッドはこの上限しか待たない。**
///
/// 打ち切られたスレッドは放置してよい。結果はキャッシュ経由でしか読まないので、遅れて完了しても
/// 次回の表示に載るだけで害はない。`with_fail_critical_errors` はスレッドごとのエラーモードを
/// 触るため、各ワーカーの中で呼ぶ（呼び出し元スレッドで包んでも効かない）。
pub(crate) fn probe(drives: &[String], cache: &CapacityCache) -> HashMap<String, (u64, u64)> {
    let (tx, rx) = mpsc::channel();
    for drive in drives {
        let drive = drive.clone();
        let cache = Arc::clone(cache);
        let tx = tx.clone();
        std::thread::spawn(move || {
            let probed =
                with_fail_critical_errors(|| disk_free_total(std::path::Path::new(&drive)));
            if let Some(value) = probed
                && let Ok(mut map) = cache.lock()
            {
                map.insert(drive, value);
            }
            let _ = tx.send(());
        });
    }
    drop(tx); // 全ワーカーが落ちたら recv がすぐ返るように、こちら側の送信端を手放す。

    let deadline = Instant::now() + PROBE_BUDGET;
    for _ in 0..drives.len() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if rx.recv_timeout(remaining).is_err() {
            break;
        }
    }

    cache.lock().map(|map| map.clone()).unwrap_or_default()
}

/// キャッシュ済みの `(空き, 総容量)` を文言（「空き 120.5 GB / 全体 465.8 GB」）へ変換する。
/// 未取得のドライブは `None`（＝容量を出さない）。
pub(crate) fn capacity_text(
    cache: &HashMap<String, (u64, u64)>,
    drive: &str,
) -> Option<String> {
    let &(free, total) = cache.get(drive)?;
    Some(format_disk_free_total(free, total))
}

/// ドロップダウン項目の表示文字列（純粋）。
///
/// `AppendMenuW` の `MF_STRING` は `\t` 以降をアクセラレータ列として**右寄せ**するため、
/// ドライブ名と容量が縦に揃う。容量を取れないドライブはドライブ名のみ（`\t` を入れると
/// 空の右列ぶん余白が空くだけになる）。
pub(crate) fn menu_item_text(drive: &str, capacity: Option<&str>) -> String {
    match capacity {
        Some(cap) => format!("{drive}\t{cap}"),
        None => drive.to_string(),
    }
}

/// 島のツールチップ文字列（純粋）。容量を取れないときは**空文字**。
///
/// 空にするとツールチップ自体が出ない。容量が無ければ島のラベル（ドライブ名）と同じ内容しか
/// 残らず、hover のたびに同じ文字列を出すだけのノイズになるため。
pub(crate) fn tooltip_text(drive: &str, capacity: Option<&str>) -> String {
    match capacity {
        Some(cap) => crate::fl!("drive-bar-tooltip", drive = drive, capacity = cap),
        None => String::new(),
    }
}

/// 選択中ドライブの容量をツールチップへ張り直す（矩形は島のクライアント全体）。
/// 未選択・ツールチップ生成失敗時は何もしない。
///
/// `probe` が `true`（hover 開始）のときだけ [`probe`] で取り直す。`false`（リサイズ・選択の
/// 同期）ではキャッシュを読むだけで **I/O を一切起こさない**。リサイズはドラッグ中に連続で
/// 飛び、選択同期はナビゲーションのたびに走るので、そこへ問い合わせをぶら下げてはいけない。
pub(crate) fn refresh_tooltip(state: &DriveBarState, window: HWND, probe_now: bool) {
    let Ok(mut slot) = state.tooltip.try_borrow_mut() else {
        return;
    };
    let Some(tooltip) = slot.as_mut() else {
        return;
    };
    let Some(drive) = state.selected_drive() else {
        return;
    };

    let cache = if probe_now {
        probe(std::slice::from_ref(&drive), &state.capacities)
    } else {
        state
            .capacities
            .lock()
            .map(|map| map.clone())
            .unwrap_or_default()
    };

    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(window, &mut rect);
    }
    let text = tooltip_text(&drive, capacity_text(&cache, &drive).as_deref());
    tooltip.set_tool(0, rect, &text);
}

/// 島に紐づくツールチップ（ツール 1 個）を作る。失敗時は `None`（容量表示だけが落ちる）。
pub(crate) fn create_tooltip(parent: HWND, target: HWND) -> Option<Tooltip> {
    Tooltip::new(parent, target, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_item_puts_capacity_in_the_right_aligned_column() {
        // `\t` 以降が右寄せ列。ドライブ名と容量の間に区切りを自前で入れない。
        assert_eq!(
            menu_item_text("C:\\", Some("空き 120.5 GB / 全体 465.8 GB")),
            "C:\\\t空き 120.5 GB / 全体 465.8 GB"
        );
    }

    #[test]
    fn menu_item_without_capacity_is_the_bare_drive() {
        // メディア無しの光学ドライブ・切断済みマップドライブ。`\t` を付けると空の右列ぶん
        // 余白が空くだけなので付けない。
        assert_eq!(menu_item_text("E:\\", None), "E:\\");
    }

    #[test]
    fn tooltip_is_empty_without_capacity() {
        // 空文字はツールチップを出さないことを意味する（島のラベルと同内容の重複を避ける）。
        assert!(tooltip_text("E:\\", None).is_empty());
    }

    #[test]
    fn capacity_text_is_none_for_a_drive_that_never_answered() {
        // 予算内に返らなかった／取得に失敗したドライブはキャッシュに載らない。表示側は
        // 「値が無い」を素直に受け取り、ドライブ名だけにフォールバックする。
        let cache = HashMap::from([("C:\\".to_string(), (1u64, 2u64))]);
        assert!(capacity_text(&cache, "L:\\").is_none());
        assert!(capacity_text(&cache, "C:\\").is_some());
    }

    #[test]
    fn probe_returns_within_the_budget_even_when_a_drive_hangs() {
        // 遅いドライブがあっても UI スレッドは PROBE_BUDGET しか待たない、が本命の性質。
        // 実機のマップネットワークドライブはコールドで 5.8 秒かかり、同期で回すとその間
        // アプリが固まる。存在しないドライブレターを大量に混ぜて、返りが遅くても
        // 予算内で切り上げることを見る。
        let drives: Vec<String> = ('A'..='Z').map(|c| format!("{c}:\\")).collect();
        let cache = new_cache();
        let started = Instant::now();
        let _ = probe(&drives, &cache);
        let elapsed = started.elapsed();
        assert!(
            elapsed < PROBE_BUDGET * 3,
            "予算を大きく超えて待っている: {elapsed:?}"
        );
    }

    #[test]
    fn probe_caches_results_for_the_next_open() {
        // 1 回目で埋まった値は 2 回目に持ち越される（遅れて返ったドライブが次回表示に載る土台）。
        let cache = new_cache();
        let drives = vec!["C:\\".to_string()];
        let first = probe(&drives, &cache);
        assert!(first.contains_key("C:\\"), "C:\\ は取得できるはず");
        cache
            .lock()
            .unwrap()
            .insert("Z:\\".to_string(), (10, 20));
        let second = probe(&drives, &cache);
        assert_eq!(
            second.get("Z:\\"),
            Some(&(10, 20)),
            "既存のキャッシュ項目が消えている"
        );
    }

    #[test]
    fn tooltip_interpolates_both_drive_and_capacity() {
        // 差し込みを見るので i18n を実際に読み込む（未初期化だと message-id がそのまま返り、
        // 引数が落ちていても気付けない）。
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });

        // 実行環境の言語（en/ja）で語順・区切りが変わるため、文面ではなく**両引数が現れること**を
        // 見る。容量は整形済みの不透明な文字列として渡るのでセンチネルで足りる。
        let text = tooltip_text("C:\\", Some("<capacity>"));
        assert!(text.contains("C:\\"), "ドライブ名が落ちている: {text}");
        assert!(text.contains("<capacity>"), "容量が落ちている: {text}");
    }
}
