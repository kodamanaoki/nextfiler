//! Fluent モーション（#682）。ホバー等の状態変化を即時切替ではなく短いフェードで繋ぐ。
//!
//! Win11 の Fluent は状態変化に固有の時間とイージングを定めている。ここにはその基準値と、
//! Win32 から切り離した「進捗の計算」だけを置く。この module 本体は HDC も HWND も触らない
//! （＝単体テストで挙動を固定できる）。タイマーと再描画の配線は
//! [`window_fade`]（窓ごと描き直すバー類の共通配線）と、部分再描画が要る一覧ビューの個別実装が持つ。
//!
//! # なぜ色を補間するのか（アルファ合成ではなく）
//!
//! [`ColorTokens`](crate::presentation::theme::ColorTokens) は「GDI は半透明合成が高コストなので、
//! 半透明トークンは生成時に不透明な下地へ事前合成して [`COLORREF`] として保持する」設計になって
//! いる。フェードもこれに揃え、地の色 → hover 色を [`lerp_color`] で補間した**不透明色**で塗る。
//! 地が不透明な面（一覧・タブ・パンくず・DriveBar・ホーム・ポップアップメニュー）はこれで足りる。
//!
//! 例外はコマンドバーで、Mica 帯（#822）のときは地を塗らずグラスを透かすため「補間の始点となる
//! 地の色」が存在しない。そこだけは GDI+ の ARGB 塗り
//! （[`AaCanvas::fill_round_rect_alpha`](crate::presentation::gdiplus::AaCanvas::fill_round_rect_alpha)）
//! でアルファを掛ける。
//!
//! # 無効化（アクセシビリティ）
//!
//! - `SPI_GETCLIENTAREAANIMATION` が false（「Windows でアニメーションを表示する」オフ／
//!   「視覚効果を減らす」）なら全フェードを省いて即時切替へ戻す。値は [`animations_enabled`] に
//!   1 か所だけ持ち、`WM_SETTINGCHANGE` から [`refresh_from_system`] で更新する。
//! - アプリ設定 `[theme] animations = "off"`（#1421）でも同じく省く。OS の設定を変えずに
//!   アプリだけ止めたい場合の逃げ道で、[`set_app_animations`] から流し込む。両者は独立した
//!   写しで、[`animations_enabled`] がその論理積を返す。
//! - ハイコントラスト（#905）でも省く。HC の hover は「面」ではなく 1px 枠で表されるので、
//!   枠の色を補間しても淡く現れる代わりに**違う色の枠**が出るだけでフェードにならない。
//!   判定は [`fade_enabled`]。

pub mod window_fade;

pub use window_fade::WindowHoverFade;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Instant;
use windows::Win32::Foundation::COLORREF;

// ============================================================
// 時間とイージング（Fluent の基準値）
// ============================================================

/// hover 等の即時フィードバック。
pub const CONTROL_FASTER_MS: u32 = 83;

/// コントロールの状態遷移。
pub const CONTROL_FAST_MS: u32 = 167;

/// パネルの開閉・入場。フライアウト／メニューのスライドインは #682 のスコープ外なので現在の
/// 購読者は無いが、3 段の基準値は Fluent の尺そのものなので欠かさず置く。
pub const CONTROL_NORMAL_MS: u32 = 250;

/// hover が現れるまでの時間。
pub const HOVER_IN_MS: u32 = CONTROL_FAST_MS;

/// hover が消えるまでの時間。
///
/// 入りより短くする。一覧を素早く横切ると通過した行が次々と退場するので、入りと同じ 167ms だと
/// カーソルの後ろに消え残りの尾を引く。Fluent の「退場は accelerate で短く」にも合う。
pub const HOVER_OUT_MS: u32 = CONTROL_FASTER_MS;

/// フェード中のコマ送り間隔（ms）。`WM_TIMER` は合体されるので実際の間隔はこれ以上になり得る。
/// 尺が伸びないよう、進行量は必ず [`FadeClock`] が測った実経過から求めること。
pub const TICK_MS: u32 = 16;

/// 3 次ベジェのイージング曲線。CSS の `cubic-bezier(x1, y1, x2, y2)` と同じ規約で、
/// 端点は (0,0) と (1,1) に固定。
#[derive(Debug, Clone, Copy)]
pub struct CubicBezier {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

impl CubicBezier {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// 進捗 `p`（0..=1、時間軸）に対する出力（0..=1）。
    ///
    /// ベジェは媒介変数 `t` の式なので、`x(t) = p` を解いてから `y(t)` を返す。制御点の x は
    /// 0..=1 に収まっており `x(t)` は単調非減少なので、二分法で確実に解ける（Newton 法と違い
    /// 導関数が 0 になる点—`decelerate` は t=0 で x'(t)=0—で破綻しない）。
    pub fn eval(&self, p: f32) -> f32 {
        let p = p.clamp(0.0, 1.0);
        if p <= 0.0 {
            return 0.0;
        }
        if p >= 1.0 {
            return 1.0;
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        // 24 回で幅 2^-24（≒6e-8）。f32 の分解能に対して十分。
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            if axis(mid, self.x1, self.x2) < p {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        axis(0.5 * (lo + hi), self.y1, self.y2)
    }
}

/// 端点を 0 と 1 に固定した 3 次ベジェの 1 軸ぶん: `3(1-t)²t·p1 + 3(1-t)t²·p2 + t³`。
fn axis(t: f32, p1: f32, p2: f32) -> f32 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

/// 入場（decelerate）: 速く始まってゆっくり収まる。
pub const DECELERATE: CubicBezier = CubicBezier::new(0.0, 0.0, 0.0, 1.0);

/// 退場（accelerate）: ゆっくり始まって速く抜ける。
pub const ACCELERATE: CubicBezier = CubicBezier::new(1.0, 0.0, 1.0, 1.0);

// ============================================================
// 色の補間
// ============================================================

/// `from` → `to` をチャンネルごとに線形補間する。`t` は 0..=1（範囲外はクランプ）。
///
/// トークンが不透明色なので、`lerp_color(bg, hover_bg, t)` は「hover_bg を bg の上へ
/// アルファ t で載せた色」と一致する（hover_bg 自体が bg の上へ事前合成済みのため）。
pub fn lerp_color(from: COLORREF, to: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let a = ((from.0 >> shift) & 0xFF) as f32;
        let b = ((to.0 >> shift) & 0xFF) as f32;
        (a + (b - a) * t).round().clamp(0.0, 255.0) as u32
    };
    COLORREF(channel(0) | (channel(8) << 8) | (channel(16) << 16))
}

// ============================================================
// hover のフェード状態
// ============================================================

/// フェード 1 本ぶん。「今の濃さ `from` から `to` へ、尺の `progress` まで進んだ」状態を持つ。
///
/// 進捗ではなく**始点の濃さ**を持つのが要点。入場中に離れる（またはその逆）と曲線が
/// decelerate ⇄ accelerate で入れ替わるので、線形の進捗だけを持ち回して描画時にイージングを
/// 掛ける作りだと、切り替わった瞬間に同じ進捗が別の濃さへ写って**濃度が跳ぶ**。始点を持てば
/// 常に現在の見た目から続けられる（CSS のトランジション中断と同じ規約）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Track<K> {
    key: K,
    /// この向きを始めた時点の濃さ（0..=1）。
    from: f32,
    /// 行き先の濃さ。入場なら 1.0、退場なら 0.0。
    to: f32,
    /// 尺に対する進み具合（0..=1）。
    progress: f32,
}

impl<K: Copy + PartialEq> Track<K> {
    /// 現在の濃さ。向きに応じたイージングを掛ける。
    fn alpha(&self) -> f32 {
        let curve = if self.to > self.from {
            DECELERATE
        } else {
            ACCELERATE
        };
        self.from + (self.to - self.from) * curve.eval(self.progress)
    }

    /// 実際の尺（ms）。動く幅に比例させる。濃さ 0.9 まで出た行へ戻ったときに満尺の 167ms を
    /// かけると、ほとんど変わらない差を延々と埋めることになって鈍く感じる。
    fn duration_ms(&self, base_ms: u32) -> f32 {
        (base_ms as f32 * (self.to - self.from).abs()).max(1.0)
    }

    fn advance(&mut self, dt_ms: f32, base_ms: u32) {
        self.progress = (self.progress + dt_ms / self.duration_ms(base_ms)).min(1.0);
    }

    fn done(&self) -> bool {
        self.progress >= 1.0
    }
}

/// hover の入場 1 件と退場 1 件を追うフェード状態。
///
/// `K` は「何が hover しているか」を指すキー（行 index、ボタン index、`()` など）。
///
/// **同時に動くのは常に 2 件まで。** 3 件目の対象が来たら退場中を切り捨てる（＝そのキーは即座に
/// hover なしへ戻る）。一覧を高速に横切ってもアニメーション対象は入/出の 2 行だけ、という
/// 受け入れ条件を型で満たすため。
#[derive(Debug, Clone, Copy)]
pub struct HoverFade<K: Copy + PartialEq> {
    incoming: Option<Track<K>>,
    outgoing: Option<Track<K>>,
}

impl<K: Copy + PartialEq> Default for HoverFade<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + PartialEq> HoverFade<K> {
    /// hover もフェードも無い初期状態。
    pub const fn new() -> Self {
        Self {
            incoming: None,
            outgoing: None,
        }
    }

    /// hover 対象を `key` へ移す。変化が無ければ `false`（呼び出し側は再描画もタイマーも不要）。
    ///
    /// 入場中・退場中どちらのキーも、今出ている濃さを始点にして向きだけを変える。0 から数え
    /// 直すと、行の境界でカーソルが震えたときに明滅する。
    pub fn set_target(&mut self, key: Option<K>) -> bool {
        if self.incoming.map(|t| t.key) == key {
            return false;
        }
        // 直前の対象を退場へ。既に退場中だったものは切り捨てる（同時に動くのは常に 2 件まで）。
        let leaving = self.incoming.take().map(|t| Track {
            from: t.alpha(),
            to: 0.0,
            progress: 0.0,
            ..t
        });
        let stale = std::mem::replace(&mut self.outgoing, leaving);
        if let Some(k) = key {
            // 退場中だったキーへ戻ってきたら、その濃さから入場し直す。
            let from = stale.filter(|s| s.key == k).map_or(0.0, |s| s.alpha());
            self.incoming = Some(Track {
                key: k,
                from,
                to: 1.0,
                progress: 0.0,
            });
        }
        true
    }

    /// 経過 `dt_ms` ぶん進める。まだ動いているなら `true`（＝タイマーを継続する）。
    pub fn tick(&mut self, dt_ms: u32) -> bool {
        let dt = dt_ms as f32;
        if let Some(track) = &mut self.incoming {
            track.advance(dt, HOVER_IN_MS);
        }
        if let Some(track) = &mut self.outgoing {
            track.advance(dt, HOVER_OUT_MS);
            if track.done() {
                self.outgoing = None;
            }
        }
        self.is_animating()
    }

    /// フェードを飛ばして終端へ落とす（アニメーション無効時・ハイコントラスト・モデル差し替え時）。
    pub fn snap(&mut self) {
        if let Some(track) = &mut self.incoming {
            track.progress = 1.0;
        }
        self.outgoing = None;
    }

    /// hover もフェードも無い状態へ戻す。
    pub fn clear(&mut self) {
        self.incoming = None;
        self.outgoing = None;
    }

    /// 進行中か。`false` ならタイマーを止めてよい。
    pub fn is_animating(&self) -> bool {
        self.outgoing.is_some() || self.incoming.is_some_and(|t| !t.done())
    }

    /// 現在の hover 対象（退場中は含まない）。
    pub fn target(&self) -> Option<K> {
        self.incoming.map(|t| t.key)
    }

    /// 描画・再描画に関わっているキー（入場中・退場中）。部分再描画する呼び出し側が使う。
    pub fn keys(&self) -> [Option<K>; 2] {
        [self.incoming.map(|t| t.key), self.outgoing.map(|t| t.key)]
    }

    /// `key` に載せる hover の濃さ（0..=1）。イージング適用後の値。追跡外のキーは 0。
    pub fn alpha(&self, key: K) -> f32 {
        self.incoming
            .filter(|t| t.key == key)
            .or(self.outgoing.filter(|t| t.key == key))
            .map_or(0.0, |t| t.alpha())
    }
}

/// [`Instant`] で実経過を測るコマ送り時計。`WM_TIMER` の間隔は要求どおりに来ないので、
/// 進行量は必ずここから取る（16ms 固定で数えると尺が伸びる）。
#[derive(Debug, Clone, Copy, Default)]
pub struct FadeClock {
    last: Option<Instant>,
}

impl FadeClock {
    /// 未計時の初期状態。
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// 計時を開始／再開する（タイマーを張るときに呼ぶ）。
    pub fn start(&mut self) {
        self.last = Some(Instant::now());
    }

    /// 前回からの経過（ms）。未開始なら 1 コマ分として扱う。
    pub fn elapsed_ms(&mut self) -> u32 {
        let now = Instant::now();
        let dt = match self.last {
            Some(last) => now.duration_since(last).as_millis().min(u32::MAX as u128) as u32,
            None => TICK_MS,
        };
        self.last = Some(now);
        dt.max(1)
    }

    /// 計時を止める（タイマーを落とすときに呼ぶ）。
    pub fn stop(&mut self) {
        self.last = None;
    }

    /// 計時中か。呼び出し側が `SetTimer` / `KillTimer` を二重に発行しないための目印
    /// （タイマーの有無を別のフラグで持つと、こちらとずれる）。
    pub fn is_running(&self) -> bool {
        self.last.is_some()
    }
}

// ============================================================
// システム設定（SPI_GETCLIENTAREAANIMATION）
// ============================================================

const ANIM_OFF: u8 = 0;
const ANIM_ON: u8 = 1;
const ANIM_UNKNOWN: u8 = 2;

/// システム設定の写し。読み手が多い（全コントロールが hover のたびに見る）ので、
/// `SystemParametersInfo` を毎回叩かずここへ 1 か所だけ持つ。
/// 書き手は [`refresh_from_system`] と初回読み取りのみ。
static ANIMATIONS: AtomicU8 = AtomicU8::new(ANIM_UNKNOWN);

/// アプリ設定（`[theme] animations`, #1421）の写し。既定は有効＝システム設定に従う。
///
/// システム側と**別の変数**に持つ。1 つに畳むと `WM_SETTINGCHANGE` の
/// [`refresh_from_system`] がアプリ設定を上書きしてしまい、OS のアクセント変更ひとつで
/// 「切ったはずのアニメーションが復活する」。書き手は [`set_app_animations`] だけ。
static APP_ANIMATIONS: AtomicBool = AtomicBool::new(true);

/// アニメーションを動かしてよいか。**システム設定とアプリ設定の論理積**。
///
/// システム値は初回だけ問い合わせ、以後は `WM_SETTINGCHANGE` で更新された写しを返す。
/// アプリ値は `[theme] animations`（#1421）を `LayoutController::apply_theme_all` が
/// [`set_app_animations`] で流し込む。
pub fn animations_enabled() -> bool {
    APP_ANIMATIONS.load(Ordering::Relaxed) && system_animations_enabled()
}

/// システム設定（`SPI_GETCLIENTAREAANIMATION`）の現在値。
fn system_animations_enabled() -> bool {
    match ANIMATIONS.load(Ordering::Relaxed) {
        ANIM_OFF => false,
        ANIM_ON => true,
        _ => {
            let value = query_system();
            store(value);
            value
        }
    }
}

/// アプリ設定（`[theme] animations`, #1421）を流し込む。**変化したときだけ `true`** を返す。
///
/// 戻り値を持つのは、購読者のうちタブのスピナー（#679）だけがタイマーの張り直しを要るため。
/// 呼び出し側（`LayoutController::apply_theme_all`）はテーマ再適用のたびに通るので、
/// 変化していないときまで配ると、DPI 変更やアクセント変更のたびにスピナーのタイマーを
/// 落として張り直すことになる。
pub fn set_app_animations(enabled: bool) -> bool {
    APP_ANIMATIONS.swap(enabled, Ordering::Relaxed) != enabled
}

/// システムへ問い合わせ直して写しを更新する。
/// `WM_SETTINGCHANGE(SPI_SETCLIENTAREAANIMATION)` から呼ぶ。
pub fn refresh_from_system() {
    store(query_system());
}

fn store(value: bool) {
    ANIMATIONS.store(if value { ANIM_ON } else { ANIM_OFF }, Ordering::Relaxed);
}

/// 取得に失敗したら有効側へ倒す — 既定は有効なので、そちらのほうが期待外れになりにくい。
fn query_system() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut enabled = windows::core::BOOL::from(true);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut _ as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || enabled.as_bool()
}

/// hover をフェードさせてよいか。ハイコントラスト（#905）では hover が 1px 枠で表されるため
/// 色の補間はフェードにならない＝常に即時切替へ倒す。
pub fn fade_enabled(high_contrast: bool) -> bool {
    !high_contrast && animations_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- イージング ----------

    #[test]
    fn easing_curves_pin_both_ends() {
        for curve in [DECELERATE, ACCELERATE] {
            assert_eq!(curve.eval(0.0), 0.0);
            assert_eq!(curve.eval(1.0), 1.0);
            // 範囲外はクランプする（実経過が尺を超えたとき）。
            assert_eq!(curve.eval(-0.5), 0.0);
            assert_eq!(curve.eval(1.5), 1.0);
        }
    }

    #[test]
    fn easing_curves_are_monotonic() {
        for curve in [DECELERATE, ACCELERATE] {
            let mut previous = 0.0;
            for step in 0..=100 {
                let value = curve.eval(step as f32 / 100.0);
                assert!(
                    value >= previous - 1e-5,
                    "curve went backwards at {step}: {previous} -> {value}"
                );
                previous = value;
            }
        }
    }

    #[test]
    fn decelerate_matches_the_closed_form() {
        // cubic-bezier(0,0,0,1) は x(t) = t³ なので t = p^(1/3)、y(t) = 3(1-t)t² + t³。
        // 数値解（二分法）が解析解と一致することで、汎用の評価器そのものを検算する。
        for step in 0..=20 {
            let p = step as f32 / 20.0;
            let t = p.powf(1.0 / 3.0);
            let expected = 3.0 * (1.0 - t) * t * t + t * t * t;
            let actual = DECELERATE.eval(p);
            assert!(
                (actual - expected).abs() < 1e-3,
                "p={p}: expected {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn decelerate_leads_and_accelerate_lags_the_linear_ramp() {
        // 入場は速く始まってゆっくり収まる（＝常に線形より上）、退場はその逆。
        for step in 1..20 {
            let p = step as f32 / 20.0;
            assert!(DECELERATE.eval(p) > p, "decelerate should lead at {p}");
            assert!(ACCELERATE.eval(p) < p, "accelerate should lag at {p}");
        }
    }

    // ---------- 色の補間 ----------

    #[test]
    fn lerp_color_pins_both_ends() {
        let from = COLORREF(0x00102030);
        let to = COLORREF(0x00A0B0C0);
        assert_eq!(lerp_color(from, to, 0.0), from);
        assert_eq!(lerp_color(from, to, 1.0), to);
        // 範囲外もクランプ（進捗がわずかに 1 を超えても色が飛ばない）。
        assert_eq!(lerp_color(from, to, -1.0), from);
        assert_eq!(lerp_color(from, to, 2.0), to);
    }

    #[test]
    fn lerp_color_blends_each_channel_independently() {
        // COLORREF は 0x00BBGGRR。R だけ動かしたら R だけ変わる。
        let mixed = lerp_color(COLORREF(0x00000000), COLORREF(0x000000FF), 0.5);
        assert_eq!(mixed, COLORREF(0x00000080));
        let mixed = lerp_color(COLORREF(0x00000000), COLORREF(0x00FF0000), 0.5);
        assert_eq!(mixed, COLORREF(0x00800000));
        // 3 チャンネル同時。
        let mixed = lerp_color(COLORREF(0x00000000), COLORREF(0x00FFFFFF), 0.5);
        assert_eq!(mixed, COLORREF(0x00808080));
    }

    // ---------- HoverFade ----------

    #[test]
    fn entering_reports_a_change_and_re_entering_does_not() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        assert!(fade.set_target(Some(3)));
        assert!(!fade.set_target(Some(3)));
        assert_eq!(fade.target(), Some(3));
    }

    #[test]
    fn hover_rises_over_the_entrance_duration_and_then_settles() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        assert_eq!(fade.alpha(1), 0.0);
        assert!(fade.tick(HOVER_IN_MS / 2));
        let midway = fade.alpha(1);
        assert!(
            midway > 0.0 && midway < 1.0,
            "expected a partial hover, got {midway}"
        );
        assert!(!fade.tick(HOVER_IN_MS));
        assert_eq!(fade.alpha(1), 1.0);
        assert!(!fade.is_animating());
    }

    #[test]
    fn leaving_fades_the_previous_key_out_while_the_new_one_rises() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2));
        assert_eq!(fade.alpha(1), 1.0, "退場は始まった瞬間はまだ全濃度");
        assert_eq!(fade.alpha(2), 0.0);
        fade.tick(HOVER_OUT_MS / 2);
        assert!(fade.alpha(1) < 1.0 && fade.alpha(1) > 0.0);
        assert!(fade.alpha(2) > 0.0);
        // 退場の尺を過ぎたら消える。
        fade.tick(HOVER_OUT_MS);
        assert_eq!(fade.alpha(1), 0.0);
    }

    #[test]
    fn leaving_the_view_fades_the_last_key_out() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        assert!(fade.set_target(None));
        assert_eq!(fade.target(), None);
        assert!(fade.is_animating());
        assert!(fade.alpha(1) > 0.0);
        fade.tick(HOVER_OUT_MS);
        assert!(!fade.is_animating());
        assert_eq!(fade.alpha(1), 0.0);
    }

    #[test]
    fn returning_to_a_leaving_key_resumes_from_its_current_level() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2));
        fade.tick(HOVER_OUT_MS / 2);
        let level = fade.alpha(1);
        assert!(level > 0.0 && level < 1.0, "退場の途中のはず: {level}");
        // 行の境界でカーソルが震えて戻ってきた: 0 から数え直さない。
        fade.set_target(Some(1));
        assert_eq!(
            fade.alpha(1),
            level,
            "戻った瞬間の濃さは離れかけていた濃さと同じ"
        );
    }

    #[test]
    fn interrupting_a_fade_never_jumps_the_level() {
        // 入場の途中で離れる ⇄ 退場の途中で戻る、を繰り返しても見た目は連続する。
        // 曲線が decelerate ⇄ accelerate で入れ替わるので、始点を持たない実装だとここで跳ぶ。
        let mut fade: HoverFade<usize> = HoverFade::default();
        let mut level = 0.0;
        for step in 0..8 {
            let target = if step % 2 == 0 { Some(1) } else { Some(2) };
            fade.set_target(target);
            assert!(
                (fade.alpha(1) - level).abs() < 1e-5,
                "step {step}: {} へ跳んだ（直前は {level}）",
                fade.alpha(1)
            );
            fade.tick(30);
            level = fade.alpha(1);
        }
    }

    #[test]
    fn only_two_keys_animate_at_once() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2)); // 1 が退場、2 が入場
        fade.set_target(Some(3)); // 3 件目: 1 は切り捨て、2 が退場
        assert_eq!(fade.alpha(1), 0.0, "3 件目が来たら退場中は切り捨てる");
        assert_eq!(fade.keys(), [Some(3), Some(2)]);
    }

    #[test]
    fn untracked_keys_have_no_hover() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        assert_eq!(fade.alpha(9), 0.0);
    }

    #[test]
    fn snap_finishes_the_entrance_and_drops_the_exit() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2));
        fade.snap();
        assert!(!fade.is_animating(), "スナップ後はタイマーを張らない");
        assert_eq!(fade.alpha(2), 1.0);
        assert_eq!(fade.alpha(1), 0.0);
    }

    #[test]
    fn clear_drops_everything() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.clear();
        assert_eq!(fade.target(), None);
        assert_eq!(fade.keys(), [None, None]);
        assert!(!fade.is_animating());
    }

    #[test]
    fn non_index_keys_work_too() {
        // + ボタンのように「ある/ない」だけの hover。
        let mut fade: HoverFade<()> = HoverFade::default();
        assert!(fade.set_target(Some(())));
        fade.tick(HOVER_IN_MS);
        assert_eq!(fade.alpha(()), 1.0);
    }

    // ---------- 無効化の門番 ----------

    /// 写しは process 全体で 1 つなので、これを触るテストは 1 本に閉じる
    /// （別テストと並列に走ると互いの設定を踏む）。アプリ設定（#1421）の写しも同じ理由で
    /// ここに同居させる。
    #[test]
    fn either_high_contrast_or_the_system_setting_disables_the_fade() {
        let restore = ANIMATIONS.load(Ordering::Relaxed);
        let restore_app = APP_ANIMATIONS.load(Ordering::Relaxed);

        store(true);
        set_app_animations(true);
        assert!(
            fade_enabled(false),
            "通常配色＋アニメ有効だけがフェードする"
        );
        assert!(!fade_enabled(true), "ハイコントラストは常に即時");

        store(false);
        assert!(!fade_enabled(false), "システム設定オフなら通常配色でも即時");
        assert!(!fade_enabled(true));

        // アプリ設定（`[theme] animations = "off"`）はシステム設定と独立に効く。
        store(true);
        assert!(set_app_animations(false), "値が変わったら true を返す");
        assert!(
            !fade_enabled(false),
            "システム設定が有効でもアプリ設定オフなら即時"
        );
        assert!(!animations_enabled(), "スピナーも同じ 1 点を見る");
        assert!(
            !set_app_animations(false),
            "同じ値ならタイマーを張り直させない"
        );

        // システム設定の読み直しはアプリ設定を踏まない（別々の写しに持つ理由そのもの）。
        refresh_from_system();
        assert!(!animations_enabled(), "WM_SETTINGCHANGE で復活しない");

        assert!(set_app_animations(true));
        store(true);
        assert!(animations_enabled(), "両方有効なら動く");

        ANIMATIONS.store(restore, Ordering::Relaxed);
        APP_ANIMATIONS.store(restore_app, Ordering::Relaxed);
    }

    // ---------- コマ送り時計 ----------

    #[test]
    fn the_clock_reports_one_frame_before_it_is_started() {
        let mut clock = FadeClock::default();
        assert_eq!(clock.elapsed_ms(), TICK_MS);
    }

    #[test]
    fn the_clock_never_reports_a_zero_step() {
        // 経過 0ms を返すと進捗が 1 コマも進まず、詰まったまま回り続ける。
        let mut clock = FadeClock::default();
        clock.start();
        assert!(clock.elapsed_ms() >= 1);
    }
}
