//! アイコン取得の応答性チューニングを解決する（#1374）。
//!
//! `[icons]` セクションの生の値（モード・拡張子・タイムアウト）を、アイコンを取りに行く側が
//! そのまま使える判定へ 1 度だけ解決して配る。**設定を配るのではなく解決器を配る**
//! （#1375 / #1502 と同じ形）：拡張子の正規化もクランプも起動時と設定変更時にしか走らない。
//!
//! # なぜ「簡易」で速くなるのか
//!
//! 通常のアイコン取得（`SHGetFileInfoW` にパスを渡す）は**実体を見に行く**。ネットワーク越しの
//! コールドなパスでは 1 件で秒級になる（この開発機の NAS 実測で最悪 2,984ms／ウォームは 7ms）。
//! 簡易アイコンは `SHGFI_USEFILEATTRIBUTES` ＝ **ファイル名の拡張子と属性だけ**から引くので
//! ファイルシステムへ触らない。既に `is_virtual`（クラウド URL・WSL 共有ルート・アーカイブ内）で
//! 使っている経路そのもので、この Issue で足したのは**取得手段ではなく判定**だけ。
//!
//! **代償**: 簡易アイコンにはシェルのオーバーレイ（ショートカットの矢印など #898）が付かず、
//! 実行ファイルは埋め込みアイコンではなく汎用の EXE アイコンになる。速度と引き換えの設定である
//! ことは設定パネルの説明と `docs/dev/specs/operations/configuration.md` に明記してある。
//!
//! # 判定は 1 か所・消費は 1 か所
//!
//! 判定はこの [`IconTuning`] だけが持ち、消費は
//! [`system_icon::resolve_icon`](crate::infrastructure::system_icon::resolve_icon) 1 本に閉じる。
//! 実パスをシェルへ渡す関数（`get_file_icon`）はモジュール外から呼べないので、**取得経路を
//! 増やしてもこの判定を迂回できない**（門番を型で強制する。#1625 と同じ形）。

use crate::domain::config::AppConfig;
use crate::domain::file_system::FileType;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// タイムアウト閾値の下限（ミリ秒）。
///
/// これより短いと、ローカルの通常アイコン取得（ウォームでも数 ms 掛かる）が閾値に触れて
/// **健全なローカルボリュームまで簡易へ落ちる**。「遅い」と言える最小値で下から止める。
pub const MIN_TIMEOUT_MS: u32 = 50;

/// タイムアウト閾値の上限（ミリ秒）。これ以上は待っても利用者が待てないので、
/// 閾値として意味を成す範囲で上から止める。
pub const MAX_TIMEOUT_MS: u32 = 60_000;

/// アイコン取得モード（`[icons] mode`）。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum IconMode {
    /// 実体を見てアイコンを解決する（**現行挙動**・既定）。
    #[default]
    Normal,
    /// ネットワークパス（UNC とネットワークドライブ）だけ簡易にする。
    NetworkSimple,
    /// 常に簡易にする。
    Simple,
}

impl IconMode {
    /// config の文字列から解決する。**未知の文字列は既定（現行挙動）へ倒す**——
    /// 綴り間違いで黙って全部が簡易アイコンになるより、設定が効いていないほうが気付ける。
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "network-simple" => Self::NetworkSimple,
            "simple" => Self::Simple,
            _ => Self::Normal,
        }
    }

    /// config へ書く文字列（[`from_config_str`](Self::from_config_str) の逆）。
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::NetworkSimple => "network-simple",
            Self::Simple => "simple",
        }
    }
}

/// パスがネットワーク越しかを判定する。
///
/// **実装は I/O を伴ってはならない。** この判定は UI スレッドから（ツリーのルート構築・
/// ドライブ着脱・ピン追加）も呼ばれるので、ここで実 I/O を撃つと「ネットワークを避ける設定」
/// 自体がネットワーク待ちを作る。Win32 実装
/// （[`Win32NetworkPathProbe`](crate::infrastructure::network_path::Win32NetworkPathProbe)）は
/// UNC を文字列で判定し、ドライブレターは `GetDriveTypeW`（マウント情報のみ・NAS 実測 0.02ms）で
/// 判定する。
pub trait NetworkPathProbe: Send + Sync {
    fn is_network(&self, path: &Path) -> bool;
}

/// どのパスもネットワークではないとみなすプローブ。テストと、ネットワーク判定を必要としない
/// 経路（既定構成）で使う。
#[derive(Debug, Default)]
pub struct NeverNetwork;

impl NetworkPathProbe for NeverNetwork {
    fn is_network(&self, _path: &Path) -> bool {
        false
    }
}

/// アイコン取得の効き方を決める解決器（#1374）。
///
/// [`AppConfig`] から [`Self::from_config`] で作り、設定変更のたびに作り直す。`Clone` は
/// 浅いコピーで、**タイムアウト由来の簡易化（`degraded`）は複製間で共有される**——一覧の
/// リゾルバとツリーの同期取得が別々に学習し直すと、同じボリュームで何度も閾値を払う。
#[derive(Clone)]
pub struct IconTuning {
    mode: IconMode,
    /// 正規化済みの拡張子（小文字・先頭のドット無し・空要素を除いたもの）。
    simple_extensions: Vec<String>,
    /// アイコン 1 件の取得がこれを超えたら、以後そのボリュームを簡易へ落とす。`None` は無効。
    timeout: Option<Duration>,
    probe: Arc<dyn NetworkPathProbe>,
    /// 閾値超過を観測したボリューム（[`volume_key`] の値）。
    degraded: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for IconTuning {
    /// `probe` は trait オブジェクトで `Debug` を持たないため、設定由来の値だけを出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconTuning")
            .field("mode", &self.mode)
            .field("simple_extensions", &self.simple_extensions)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Default for IconTuning {
    /// 設定を書かない利用者の既定＝現行挙動（通常モード・拡張子指定なし・タイムアウト無効）。
    fn default() -> Self {
        Self {
            mode: IconMode::Normal,
            simple_extensions: Vec::new(),
            timeout: None,
            probe: Arc::new(NeverNetwork),
            degraded: Arc::new(Mutex::new(HashSet::new())),
        }
    }
}

/// 等価判定は**設定由来の値だけ**で行う（プローブは環境、`degraded` は実行時の学習結果）。
///
/// 設定変更（`on_settings_changed`）でアイコンを解決し直すかの判定に使う。既に描かれている
/// アイコンは解決し直さない限り古い方針のままなので、変わったかどうかがそのまま
/// 「引き直すか」になる。
impl PartialEq for IconTuning {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.simple_extensions == other.simple_extensions
            && self.timeout == other.timeout
    }
}

impl Eq for IconTuning {}

/// 拡張子を照合用に正規化する（前後の空白を落とし、先頭のドットを外し、小文字化）。
///
/// `exe` と `.exe` と `EXE` を書き分けさせない。設定側とパス側の**両方**に掛ける。
fn normalize_extension(text: &str) -> String {
    text.trim().trim_start_matches('.').trim().to_lowercase()
}

/// タイムアウト由来の簡易化を記録する単位＝ボリューム。
///
/// - ドライブ letter パス … `c:`（ルートかどうかに依らず先頭 2 文字）
/// - UNC … `\\server\share`
/// - それ以外（相対パス・シェルパーシング名 `::{GUID}`）… `None`＝記録しない
///
/// **Issue 本文の「以後そのフォルダーでは簡易」より粗い単位を採っている。** 遅さの原因は
/// フォルダーではなく共有／ボリュームそのもので、フォルダー単位で覚えると同じ死んだ共有の
/// 隣のフォルダーを開くたびに閾値ぶんを払い直す。逆に細かく戻したくなったときのために、
/// この関数だけが単位を決めている。
fn volume_key(path: &Path) -> Option<String> {
    let text = path.to_string_lossy().to_lowercase();
    // 区切りの向きは UNC 判定
    // （[`is_network_path`](crate::infrastructure::network_path::is_network_path)）と揃える。
    // 片方だけが `//server/share` を UNC と認めると、「ネットワークだと判定して簡易にはするが、
    // 遅くても記録はしない」という説明の付かない差になる。
    if let Some(rest) = text.strip_prefix(r"\\").or_else(|| text.strip_prefix("//")) {
        let mut parts = rest.split(['\\', '/']).filter(|c| !c.is_empty());
        let server = parts.next()?;
        let share = parts.next()?;
        return Some(format!(r"\\{server}\{share}"));
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Some(text[..2].to_string());
    }
    None
}

impl IconTuning {
    /// 設定から解決する。`[icons]` セクションが無ければ [`Default`]（現行挙動）。
    pub fn from_config(config: &AppConfig, probe: Arc<dyn NetworkPathProbe>) -> Self {
        let Some(icons) = config.icons.as_ref() else {
            return Self {
                probe,
                ..Self::default()
            };
        };
        let mode = icons
            .mode
            .as_deref()
            .map(IconMode::from_config_str)
            .unwrap_or_default();
        let simple_extensions: Vec<String> = icons
            .simple_extensions
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|e| normalize_extension(e))
            .filter(|e| !e.is_empty())
            .collect();
        // `0` は「無効」の表明。`Option` と `0` の 2 通りで同じ意味を書けるのは、TOML から
        // 消さずに無効化したい利用者が `timeout_ms = 0` と書くのが自然なため。
        let timeout = icons
            .timeout_ms
            .filter(|ms| *ms > 0)
            .map(|ms| Duration::from_millis(u64::from(ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS))));
        Self {
            mode,
            simple_extensions,
            timeout,
            probe,
            degraded: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// 現在のモード。設定パネルと診断用。
    pub fn mode(&self) -> IconMode {
        self.mode
    }

    /// タイムアウト閾値（無効なら `None`）。
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// この 1 件を**簡易アイコンで済ませる**か。I/O は伴わない。
    ///
    /// 判定の順序は「常に簡易 → 拡張子指定 → タイムアウト由来 → ネットワーク」。どれも
    /// 独立に真になりうるので、モードが `Normal` でも拡張子指定とタイムアウト由来の簡易化は効く
    /// （利用者から見て「モードは通常のままだが、この種別だけ／この共有だけ簡易」が書けること
    /// そのものが As/R のこの機能の要点）。
    pub fn simplifies(&self, path: &Path, file_type: FileType, name: &str) -> bool {
        if self.mode == IconMode::Simple {
            return true;
        }
        if self.matches_simple_extension(path, file_type, name) {
            return true;
        }
        if self.is_degraded(path) {
            return true;
        }
        self.mode == IconMode::NetworkSimple && self.probe.is_network(path)
    }

    /// 拡張子指定に当たるか。**ディレクトリには効かせない**——この設定は「その種別の
    /// ファイルの中身をシェルに読ませない」ためのもので、フォルダーは元から拡張子を持たない
    /// （`backup.old` のような名前のフォルダーを巻き込まない）。
    fn matches_simple_extension(&self, path: &Path, file_type: FileType, name: &str) -> bool {
        if self.simple_extensions.is_empty() || file_type.is_dir() {
            return false;
        }
        // 表示名を優先し、無ければパスの末尾から採る。仮想パス系は `name` しか実体を持たない。
        let file_name = if name.is_empty() {
            path.file_name().map(|n| n.to_string_lossy().to_string())
        } else {
            Some(name.to_string())
        };
        let Some(file_name) = file_name else {
            return false;
        };
        let Some((_, ext)) = file_name.rsplit_once('.') else {
            return false;
        };
        let ext = normalize_extension(ext);
        !ext.is_empty() && self.simple_extensions.contains(&ext)
    }

    /// タイムアウト超過を観測済みのボリュームか。
    fn is_degraded(&self, path: &Path) -> bool {
        if self.timeout.is_none() {
            return false;
        }
        let Some(key) = volume_key(path) else {
            return false;
        };
        self.degraded
            .lock()
            .map(|set| set.contains(&key))
            .unwrap_or(false)
    }

    /// 通常取得 1 件に掛かった時間を記録し、**このボリュームを簡易へ落としたなら `true`**。
    ///
    /// 閾値を超えた取得**自体**は最後まで待つ（`SHGetFileInfoW` は途中で諦められない）。
    /// ここが効くのは「次の 1 件から」で、可視範囲ぶんの秒級待ちが積み上がるのを止める。
    /// 閾値無効なら常に `false`（ロックも取らない）。
    pub fn note_elapsed(&self, path: &Path, elapsed: Duration) -> bool {
        let Some(timeout) = self.timeout else {
            return false;
        };
        if elapsed < timeout {
            return false;
        }
        let Some(key) = volume_key(path) else {
            return false;
        };
        self.degraded
            .lock()
            .map(|mut set| set.insert(key))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::IconConfig;
    use std::path::PathBuf;

    /// UNC とネットワークドライブ `Z:` をネットワークとみなすテスト用プローブ。
    struct FakeNetwork;

    impl NetworkPathProbe for FakeNetwork {
        fn is_network(&self, path: &Path) -> bool {
            let s = path.to_string_lossy().to_lowercase();
            s.starts_with(r"\\") || s.starts_with("z:")
        }
    }

    fn tuning(icons: IconConfig) -> IconTuning {
        IconTuning::from_config(
            &AppConfig {
                icons: Some(icons),
                ..Default::default()
            },
            Arc::new(FakeNetwork),
        )
    }

    fn with_mode(mode: &str) -> IconTuning {
        tuning(IconConfig {
            mode: Some(mode.to_string()),
            ..Default::default()
        })
    }

    fn simplifies(t: &IconTuning, path: &str) -> bool {
        t.simplifies(&PathBuf::from(path), FileType::File, "")
    }

    /// `[icons]` セクションが無い設定は現行挙動（通常モード・簡易化しない）。
    #[test]
    fn missing_section_keeps_current_behavior() {
        let t = IconTuning::from_config(&AppConfig::default(), Arc::new(FakeNetwork));
        assert_eq!(t.mode(), IconMode::Normal);
        assert_eq!(t.timeout(), None);
        for p in [r"C:\work\a.txt", r"\\server\share\a.txt", r"Z:\a.exe"] {
            assert!(!simplifies(&t, p), "{p}");
        }
        assert_eq!(t, IconTuning::default());
    }

    /// 「常に簡易」はローカルもネットワークも区別しない。
    #[test]
    fn simple_mode_covers_every_path() {
        let t = with_mode("simple");
        for p in [r"C:\work\a.txt", r"\\server\share\a.txt"] {
            assert!(simplifies(&t, p), "{p}");
        }
    }

    /// 「ネットワークのみ簡易」はローカルを素通しする。判定はプローブに委ねる。
    #[test]
    fn network_simple_mode_only_covers_network_paths() {
        let t = with_mode("network-simple");
        assert!(simplifies(&t, r"\\server\share\a.txt"));
        assert!(simplifies(&t, r"Z:\a.txt"));
        assert!(!simplifies(&t, r"C:\work\a.txt"));
    }

    /// 未知のモード文字列は既定（通常）へ倒す。綴り間違いで黙って全部簡易になるより、
    /// 設定が効いていないほうが気付ける。
    #[test]
    fn unknown_mode_falls_back_to_normal() {
        for s in ["", "  ", "SIMPLE_ALWAYS", "network"] {
            assert_eq!(IconMode::from_config_str(s), IconMode::Normal, "{s:?}");
        }
        // 綴りと大文字小文字・前後の空白は許容する。
        assert_eq!(IconMode::from_config_str(" Simple "), IconMode::Simple);
        assert_eq!(
            IconMode::from_config_str("Network-Simple"),
            IconMode::NetworkSimple
        );
    }

    /// モード文字列は往復する（設定パネルが書いた値を次の起動で読み直せる）。
    #[test]
    fn mode_strings_round_trip() {
        for mode in [IconMode::Normal, IconMode::NetworkSimple, IconMode::Simple] {
            assert_eq!(IconMode::from_config_str(mode.as_config_str()), mode);
        }
    }

    /// 拡張子指定は**モードが通常のままでも**効く。`.exe` / `exe` / `EXE` を書き分けさせない。
    #[test]
    fn simple_extensions_apply_in_normal_mode() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec![".EXE".into(), "  dll ".into()]),
            ..Default::default()
        });
        assert_eq!(t.mode(), IconMode::Normal);
        for p in [r"C:\work\a.exe", r"C:\work\a.Exe", r"C:\work\b.dll"] {
            assert!(simplifies(&t, p), "{p}");
        }
        assert!(!simplifies(&t, r"C:\work\a.txt"));
        assert!(!simplifies(&t, r"C:\work\noext"));
    }

    /// 拡張子指定はディレクトリに効かない。`backup.old` という名前のフォルダーを巻き込むと、
    /// 「その種別のファイルをシェルに読ませない」という設定の意味から外れる。
    #[test]
    fn simple_extensions_do_not_apply_to_directories() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec!["old".into()]),
            ..Default::default()
        });
        let dir = PathBuf::from(r"C:\work\backup.old");
        assert!(!t.simplifies(&dir, FileType::Directory, "backup.old"));
        assert!(t.simplifies(&dir, FileType::File, "backup.old"));
    }

    /// 表示名しか実体を持たない仮想パス系でも拡張子で判定できる。
    #[test]
    fn simple_extensions_read_the_display_name_when_given() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec!["exe".into()]),
            ..Default::default()
        });
        assert!(t.simplifies(Path::new("gdrive://abc123"), FileType::File, "tool.exe"));
        assert!(!t.simplifies(Path::new("gdrive://abc123"), FileType::File, "memo.txt"));
    }

    /// 空要素・空白だけ・ドットだけの指定は読み飛ばす。落とさないと全ファイルに当たりかねない。
    #[test]
    fn blank_extensions_are_dropped() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec!["".into(), "   ".into(), ".".into()]),
            ..Default::default()
        });
        assert!(!simplifies(&t, r"C:\work\a.txt"));
        assert_eq!(t, IconTuning::default());
    }

    /// タイムアウトは上下にクランプする。下限を割ると、ウォームなローカル取得でも閾値に
    /// 触れて健全なボリュームまで簡易へ落ちる。
    #[test]
    fn timeout_is_clamped_at_both_ends() {
        let low = tuning(IconConfig {
            timeout_ms: Some(1),
            ..Default::default()
        });
        assert_eq!(
            low.timeout(),
            Some(Duration::from_millis(MIN_TIMEOUT_MS as u64))
        );
        let high = tuning(IconConfig {
            timeout_ms: Some(MAX_TIMEOUT_MS + 1),
            ..Default::default()
        });
        assert_eq!(
            high.timeout(),
            Some(Duration::from_millis(MAX_TIMEOUT_MS as u64))
        );
        let mid = tuning(IconConfig {
            timeout_ms: Some(500),
            ..Default::default()
        });
        assert_eq!(mid.timeout(), Some(Duration::from_millis(500)));
    }

    /// `timeout_ms = 0` は「無効」。TOML から行を消さずに無効化できる。
    #[test]
    fn zero_timeout_means_disabled() {
        let t = tuning(IconConfig {
            timeout_ms: Some(0),
            ..Default::default()
        });
        assert_eq!(t.timeout(), None);
        assert!(!t.note_elapsed(Path::new(r"\\server\share\a"), Duration::from_secs(60)));
        assert!(!simplifies(&t, r"\\server\share\a"));
    }

    /// 閾値を**超えたとき**だけ記録する。境界（ちょうど閾値）は超過側に含める。
    #[test]
    fn only_a_slow_resolve_degrades_the_volume() {
        let t = tuning(IconConfig {
            timeout_ms: Some(500),
            ..Default::default()
        });
        let path = Path::new(r"\\server\share\deep\a.txt");
        assert!(!t.note_elapsed(path, Duration::from_millis(499)));
        assert!(!simplifies(&t, r"\\server\share\deep\a.txt"));
        assert!(t.note_elapsed(path, Duration::from_millis(500)));
        assert!(simplifies(&t, r"\\server\share\deep\a.txt"));
        // 2 度目の記録は「新たに落とした」ではない（呼び出し側の再解決を無駄に走らせない）。
        assert!(!t.note_elapsed(path, Duration::from_secs(30)));
    }

    /// 簡易化は**ボリューム単位**。同じ共有の別フォルダーは閾値を払い直さない一方、
    /// 別の共有・別のドライブは巻き込まない。
    #[test]
    fn degradation_covers_the_volume_not_just_the_folder() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        assert!(t.note_elapsed(Path::new(r"\\server\share\a\1.txt"), Duration::from_secs(3)));
        assert!(simplifies(&t, r"\\server\share\b\2.txt"));
        assert!(simplifies(&t, r"\\SERVER\SHARE"));
        assert!(!simplifies(&t, r"\\server\other\1.txt"));
        assert!(!simplifies(&t, r"C:\work\1.txt"));

        assert!(t.note_elapsed(Path::new(r"Z:\a\1.txt"), Duration::from_secs(3)));
        assert!(simplifies(&t, r"Z:\b\2.txt"));
        assert!(simplifies(&t, r"z:\"));
        assert!(!simplifies(&t, r"Y:\1.txt"));
    }

    /// 区切りが `/` の UNC も同じボリュームとして記録する。ネットワーク判定
    /// （`is_network_path`）が `//server/share` を UNC と認めるので、こちらだけ認めないと
    /// 「簡易にはするが遅くても記録しない」という説明の付かない差になる。
    #[test]
    fn forward_slash_unc_shares_the_volume_key() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        assert!(t.note_elapsed(Path::new("//server/share/a"), Duration::from_secs(3)));
        assert!(simplifies(&t, r"\\server\share\b"));
    }

    /// ボリュームを特定できないパス（相対・シェルパーシング名）は記録も参照もしない。
    /// キーを作れないものを一括りにすると、無関係な項目まで巻き添えで簡易になる。
    #[test]
    fn paths_without_a_volume_are_never_degraded() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        for p in [
            r"folder\file.txt",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            r"\\server",
        ] {
            assert!(
                !t.note_elapsed(Path::new(p), Duration::from_secs(30)),
                "{p}"
            );
            assert!(!simplifies(&t, p), "{p}");
        }
    }

    /// 複製は同じ学習結果を見る。一覧のリゾルバとツリーの同期取得が別々に学習し直すと、
    /// 同じボリュームで何度も閾値ぶんを払う。
    #[test]
    fn degradation_is_shared_across_clones() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        let clone = t.clone();
        assert!(t.note_elapsed(Path::new(r"\\server\share\a"), Duration::from_secs(3)));
        assert!(simplifies(&clone, r"\\server\share\b"));
    }

    /// 等価判定は設定由来の値だけを見る。表記ゆれ（大文字小文字・ドット・前後空白）は同一と
    /// みなし、意味が変わる差だけを不一致にする——設定変更でアイコンを引き直すかがこれで決まる。
    #[test]
    fn equality_follows_the_configured_values() {
        let a = tuning(IconConfig {
            simple_extensions: Some(vec![".EXE".into()]),
            ..Default::default()
        });
        let b = tuning(IconConfig {
            simple_extensions: Some(vec!["exe".into()]),
            ..Default::default()
        });
        assert_eq!(a, b);
        assert_ne!(a, IconTuning::default());
        assert_ne!(with_mode("simple"), with_mode("network-simple"));
        assert_ne!(
            tuning(IconConfig {
                timeout_ms: Some(500),
                ..Default::default()
            }),
            IconTuning::default()
        );
        // 学習結果は同一性に含めない（同じ設定のまま引き直しを要求してしまう）。
        let learned = tuning(IconConfig {
            timeout_ms: Some(500),
            ..Default::default()
        });
        learned.note_elapsed(Path::new(r"\\server\share\a"), Duration::from_secs(3));
        assert_eq!(
            learned,
            tuning(IconConfig {
                timeout_ms: Some(500),
                ..Default::default()
            })
        );
    }
}
