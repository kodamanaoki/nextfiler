//! Git 作業ツリーの状態を返す [`OverlayProvider`]（#479）。Dolphin の Git プラグイン相当。
//!
//! 1 ディレクトリにつき `git` を 2 回起動する（リポジトリの根を引く `rev-parse` と、状態を
//! 読む `status`）。どちらも [`OverlayProvider::begin`] の中＝**UI スレッド以外**で走る。
//!
//! # 決めごと
//!
//! - **`--porcelain=v1 -z`**。`-z` を付けると NUL 区切りになり、パスの引用・エスケープが
//!   一切行われない。`-z` 無しでは非 ASCII や空白を含む名前が `"..."` で括られて `\303\251`
//!   のような 8 進エスケープになり、日本語のファイル名がまるごと一致しなくなる。
//! - **`--no-optional-locks`**。`git status` は既定でインデックスの更新（stat 情報の書き戻し）を
//!   試み、`.git/index.lock` を取る。一覧を眺めるたびにそれをやると、利用者が別のシェルで
//!   実行した git と競合しうる。読むだけなので任意ロックは外す。
//! - **`-- .`** で対象を今のディレクトリ配下へ絞る。巨大なリポジトリの深い場所を開いたときに、
//!   無関係な差分まで数える必要が無い。
//! - **子ディレクトリの状態は畳んで親へ出す。** `src/a.rs` が変更されていてリポジトリの根を
//!   開いているなら、`src` フォルダーに「変更あり」を出す（Dolphin と同じ）。畳まないと、
//!   フォルダーを開くまで中に変更があることが分からない。
//!
//! # パスの突き合わせ
//!
//! `--porcelain` が返すパスは**リポジトリの根からの相対**で、区切りは `/`。一覧の
//! [`FileItem::path`] は列挙が返した実際のパス（Windows なので `\`）。そのままでは
//! `HashMap<PathBuf, _>` で引けない（`Path` の比較は区切りを同一視するが、**ハッシュは
//! バイト列**なので `C:/a/b` と `C:\a\b` は別キーになる）。加えて Windows のファイル名は
//! 大文字小文字を区別せず、git はコミット時の綴りを返す。そこで両側を
//! [`to_slash_lower`]（`/` 区切り・小文字）へ通した文字列をキーにする。

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use crate::application::item_model::OverlayCorner;
use crate::application::overlay_provider::{OverlayProvider, OverlaySession};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileItem;
use crate::domain::overlay_state::OverlayState;
use crate::domain::virtual_path::VirtualPath;

/// コンソールウィンドウを出さずに子プロセスを起動する（`CREATE_NO_WINDOW`）。
///
/// これが無いと、フォルダーを開くたびに黒いコンソールが一瞬ちらつく。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Git 作業ツリーの状態を返すプロバイダー。
#[derive(Debug, Default)]
pub struct GitStatusProvider;

impl GitStatusProvider {
    pub fn new() -> Self {
        Self
    }
}

impl OverlayProvider for GitStatusProvider {
    fn id(&self) -> &'static str {
        "git"
    }

    /// 右下。シェル由来のオーバーレイ（#898）はベースアイコンの左下へ合成されるので重ならない。
    fn corner(&self) -> OverlayCorner {
        OverlayCorner::BottomRight
    }

    fn begin(&self, dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
        // ローカルの実パスだけが対象。クラウド・アーカイブ内・疑似 FS には作業ツリーが無い。
        let Some(path) = dir.as_physical_path() else {
            return Ok(None);
        };
        let Some(root) = repo_root(path) else {
            // git が無い／リポジトリではない。どちらも「対象外」で、エラーにはしない
            // （非 Git フォルダーを開くたびに警告が出ると、本物の失敗が埋もれる）。
            return Ok(None);
        };
        let Some(output) = run_git(path, &["status", "--porcelain=v1", "-z", "--", "."]) else {
            return Err(AppError::Unknown(ErrorDetail::key(
                "error-detail-git-status-failed",
            )));
        };
        let states = fold_to_directory(&parse_porcelain_z(&output), &root, path);
        Ok(Some(Box::new(GitStatusSession { states })))
    }
}

/// 1 ディレクトリぶんの状態表。キーは [`to_slash_lower`] を通したフルパス。
struct GitStatusSession {
    states: HashMap<String, OverlayState>,
}

impl OverlaySession for GitStatusSession {
    fn state(&self, item: &FileItem) -> Option<OverlayState> {
        self.states.get(&to_slash_lower(&item.path)).copied()
    }
}

/// `path` を含むリポジトリの作業ツリーの根。git が無い・リポジトリでないなら `None`。
fn repo_root(path: &Path) -> Option<String> {
    let output = run_git(path, &["rev-parse", "--show-toplevel"])?;
    let root = String::from_utf8_lossy(&output).trim().to_string();
    if root.is_empty() {
        return None;
    }
    Some(to_slash_lower(Path::new(&root)))
}

/// `git` を `dir` で実行し、成功時のみ標準出力を返す。
///
/// 失敗（git が無い・リポジトリでない・その他のエラー）はすべて `None`。呼び出し側が
/// 「対象外」と「実行できない」を区別する必要がある箇所だけ、事前の `rev-parse` の結果で
/// 切り分ける。
fn run_git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks").arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

/// `git status --porcelain=v1 -z` の出力を `(リポジトリ根からの相対パス, 状態)` の列にする。
///
/// `-z` の 1 エントリは `XY<空白><パス>\0`。リネーム/コピー（`R` / `C`）だけは続けて
/// **移動元のパス**がもう 1 フィールド入るので、読み飛ばす（読み飛ばさないと移動元の
/// パスを次のエントリの状態文字列として解釈し、そこから先が総崩れになる）。
fn parse_porcelain_z(out: &[u8]) -> Vec<(String, OverlayState)> {
    let mut result = Vec::new();
    let mut fields = out.split(|&b| b == 0).filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        // `XY` + 空白 + パス。3 バイト未満は壊れた行として捨てる。
        if field.len() < 4 {
            continue;
        }
        let x = field[0] as char;
        let y = field[1] as char;
        let path = String::from_utf8_lossy(&field[3..]).to_string();
        if x == 'R' || x == 'C' {
            // 移動元パスのフィールドを読み飛ばす。
            let _ = fields.next();
        }
        if let Some(state) = classify(x, y) {
            result.push((path, state));
        }
    }
    result
}

/// porcelain v1 の `XY` を状態へ写す。`None` は「バッジを出さない」。
///
/// 判定順が意味を持つ: 未解決（`U` を含む・`AA` / `DD`）が最優先で、次に未追跡、次に削除。
/// 逆順にすると、衝突中のファイルが単なる「変更あり」に見える。
fn classify(x: char, y: char) -> Option<OverlayState> {
    if x == '?' && y == '?' {
        return Some(OverlayState::Untracked);
    }
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        return Some(OverlayState::Conflict);
    }
    if x == 'D' || y == 'D' {
        return Some(OverlayState::Removed);
    }
    if x == 'A' {
        return Some(OverlayState::Added);
    }
    if x == ' ' && y == ' ' {
        return None;
    }
    Some(OverlayState::Modified)
}

/// リポジトリ根からの相対パス列を、**今開いているディレクトリの直下の項目**へ畳む。
///
/// `dir` より深いエントリ（`src/net/http.rs`）は、`dir` の直下にある要素（`src`）の状態として
/// 数える。同じ要素に複数の状態が集まったら [`priority`] の高い方を採る。
fn fold_to_directory(
    entries: &[(String, OverlayState)],
    root: &str,
    dir: &Path,
) -> HashMap<String, OverlayState> {
    let dir_key = to_slash_lower(dir);
    // `dir` のリポジトリ根からの相対位置。根そのものなら空。
    let dir_rel = if dir_key == root {
        String::new()
    } else if let Some(rest) = dir_key.strip_prefix(&format!("{root}/")) {
        format!("{rest}/")
    } else {
        // `-C dir` で得た根なので通常は起こらない（シンボリックリンク経由等の保険）。
        return HashMap::new();
    };

    let mut out: HashMap<String, OverlayState> = HashMap::new();
    for (rel, state) in entries {
        let lower = rel.to_lowercase();
        let Some(under) = lower.strip_prefix(dir_rel.as_str()) else {
            continue; // `-- .` で絞っているので通常は来ない。
        };
        // 直下の要素名。未追跡ディレクトリは `sub/` の形で来るので、末尾の `/` も切れる。
        let segment = under.split('/').next().unwrap_or_default();
        if segment.is_empty() {
            continue;
        }
        let key = format!("{dir_key}/{segment}");
        out.entry(key)
            .and_modify(|current| {
                if priority(*state) > priority(*current) {
                    *current = *state;
                }
            })
            .or_insert(*state);
    }
    out
}

/// 1 つの項目に複数の状態が集まったときの優先度（大きい方を出す）。
///
/// フォルダーの中に「衝突 1 件・変更 10 件」があるとき、出すべきは衝突。**未追跡が最下位**なのは、
/// 追跡下のファイルに起きた変化のほうが利用者の関心が高いため。
fn priority(state: OverlayState) -> u8 {
    match state {
        OverlayState::Conflict => 4,
        OverlayState::Removed => 3,
        OverlayState::Modified => 2,
        OverlayState::Added => 1,
        OverlayState::Untracked => 0,
    }
}

/// パスを「`/` 区切り・小文字・末尾の区切り無し」へ正規化する。
///
/// git の出力（`/` 区切り・コミット時の綴り）と列挙が返すパス（`\` 区切り・実際の綴り）を
/// 同じ土俵へ載せるための唯一の関数。**両側が必ずここを通ること**が突き合わせの前提で、
/// 片側だけ変えると全項目が静かに一致しなくなる。
fn to_slash_lower(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/").to_lowercase();
    // `C:/` のようなドライブ直下は末尾の `/` を残すと `c:` + `//sub` になるため落とす。
    text.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn z(entries: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for e in entries {
            out.extend_from_slice(e.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn status_codes_map_to_states() {
        assert_eq!(classify('?', '?'), Some(OverlayState::Untracked));
        assert_eq!(classify('U', 'U'), Some(OverlayState::Conflict));
        assert_eq!(classify('A', 'A'), Some(OverlayState::Conflict));
        assert_eq!(classify('D', 'D'), Some(OverlayState::Conflict));
        assert_eq!(classify('A', 'U'), Some(OverlayState::Conflict));
        assert_eq!(classify(' ', 'D'), Some(OverlayState::Removed));
        assert_eq!(classify('D', ' '), Some(OverlayState::Removed));
        assert_eq!(classify('A', ' '), Some(OverlayState::Added));
        assert_eq!(classify(' ', 'M'), Some(OverlayState::Modified));
        assert_eq!(classify('M', 'M'), Some(OverlayState::Modified));
        assert_eq!(classify('R', ' '), Some(OverlayState::Modified));
        assert_eq!(classify(' ', ' '), None);
    }

    #[test]
    fn rename_entries_consume_their_source_path() {
        // `R` の直後のフィールドは移動元のパス。読み飛ばさないと、それを `XY` として
        // 解釈した先が総崩れになる（次の本物のエントリが消える）。
        let out = z(&["R  new.txt", "old.txt", " M other.txt"]);
        let parsed = parse_porcelain_z(&out);
        assert_eq!(
            parsed,
            vec![
                ("new.txt".to_string(), OverlayState::Modified),
                ("other.txt".to_string(), OverlayState::Modified),
            ]
        );
    }

    #[test]
    fn non_ascii_paths_survive_because_of_z() {
        // `-z` があるので引用もエスケープも無い。日本語のファイル名がそのまま来る。
        let out = z(&[" M 日本語 の名前.txt"]);
        assert_eq!(
            parse_porcelain_z(&out),
            vec![("日本語 の名前.txt".to_string(), OverlayState::Modified)]
        );
    }

    #[test]
    fn entries_in_subdirectories_fold_onto_the_child_folder() {
        let entries = vec![
            ("src/net/http.rs".to_string(), OverlayState::Modified),
            ("readme.md".to_string(), OverlayState::Untracked),
        ];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo"));
        assert_eq!(folded.get("c:/repo/src"), Some(&OverlayState::Modified));
        assert_eq!(
            folded.get("c:/repo/readme.md"),
            Some(&OverlayState::Untracked)
        );
    }

    #[test]
    fn the_strongest_state_wins_for_a_folder() {
        // フォルダーの中に衝突が 1 件あるなら、変更が何件あっても衝突を出す。
        let entries = vec![
            ("src/a.rs".to_string(), OverlayState::Modified),
            ("src/b.rs".to_string(), OverlayState::Conflict),
            ("src/c.rs".to_string(), OverlayState::Untracked),
        ];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo"));
        assert_eq!(folded.get("c:/repo/src"), Some(&OverlayState::Conflict));
    }

    #[test]
    fn a_subdirectory_of_the_repository_only_sees_its_own_entries() {
        let entries = vec![
            ("src/net/http.rs".to_string(), OverlayState::Modified),
            ("docs/guide.md".to_string(), OverlayState::Modified),
        ];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo\src"));
        assert_eq!(folded.get("c:/repo/src/net"), Some(&OverlayState::Modified));
        assert_eq!(folded.len(), 1, "別の枝まで拾っている");
    }

    #[test]
    fn untracked_directories_arrive_with_a_trailing_slash() {
        let entries = vec![("newdir/".to_string(), OverlayState::Untracked)];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo"));
        assert_eq!(folded.get("c:/repo/newdir"), Some(&OverlayState::Untracked));
    }

    #[test]
    fn matching_ignores_separator_style_and_case() {
        // git は `/` 区切り・コミット時の綴りを返し、列挙は `\` 区切り・実際の綴りを返す。
        // 片側だけ正規化すると全項目が静かに一致しなくなる。
        let entries = vec![("Src/Main.rs".to_string(), OverlayState::Modified)];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\Repo"));
        let session = GitStatusSession { states: folded };
        let item = FileItem::new(
            "src".to_string(),
            PathBuf::from(r"C:\repo\SRC"),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        );
        assert_eq!(session.state(&item), Some(OverlayState::Modified));
    }

    #[test]
    fn a_clean_item_gets_no_state() {
        let session = GitStatusSession {
            states: HashMap::new(),
        };
        let item = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\repo\a.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        );
        assert_eq!(session.state(&item), None);
    }

    #[test]
    fn a_non_local_path_is_not_our_business() {
        let provider = GitStatusProvider::new();
        let cloud = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        assert!(provider.begin(&cloud).expect("エラーにしない").is_none());
    }

    /// 実際の `git` に対して端から端まで通す。パーサの固定文字列テストは、**こちらの出力形式が
    /// 想定どおりであること**を確かめないと意味が無い（`-z` の区切り・相対パスの基準・
    /// 未追跡ディレクトリの畳み方は、いずれもここでしか検証できない）。
    ///
    /// CI（`windows-latest`）にも開発環境にも `git` は必ずある（本プロジェクト自体が git 管理）
    /// ため、無ければ skip せず失敗させる——skip する作りにすると、`git` の呼び出し方を壊しても
    /// 静かに緑のままになる。
    #[test]
    fn a_real_repository_reports_each_state() {
        let repo = tempfile::tempdir().expect("一時ディレクトリ");
        let root = repo.path();
        let git = |args: &[&str]| {
            let out = run_git(root, args).unwrap_or_else(|| {
                panic!("git {args:?} が失敗した（git が入っているか確認すること）")
            });
            String::from_utf8_lossy(&out).to_string()
        };

        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(root.join("tracked.txt"), b"one").expect("書き込み");
        std::fs::write(root.join("doomed.txt"), b"two").expect("書き込み");
        std::fs::create_dir(root.join("sub")).expect("作成");
        std::fs::write(root.join("sub").join("deep.txt"), b"three").expect("書き込み");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

        // 追跡済みの変更・削除・新規追加（index）・未追跡・子ディレクトリの変更。
        std::fs::write(root.join("tracked.txt"), b"changed").expect("書き込み");
        std::fs::remove_file(root.join("doomed.txt")).expect("削除");
        std::fs::write(root.join("staged.txt"), b"new").expect("書き込み");
        git(&["add", "staged.txt"]);
        std::fs::write(root.join("untracked.txt"), b"free").expect("書き込み");
        std::fs::write(root.join("sub").join("deep.txt"), b"edited").expect("書き込み");

        let provider = GitStatusProvider::new();
        let dir = VirtualPath::from_physical(root.to_path_buf());
        let session = provider
            .begin(&dir)
            .expect("走査できること")
            .expect("リポジトリとして認識されること");

        let item = |name: &str, is_dir: bool| {
            FileItem::new(
                name.to_string(),
                root.join(name),
                if is_dir {
                    crate::domain::file_system::FileType::Directory
                } else {
                    crate::domain::file_system::FileType::File
                },
                0,
                None,
                0,
            )
        };
        assert_eq!(
            session.state(&item("tracked.txt", false)),
            Some(OverlayState::Modified)
        );
        assert_eq!(
            session.state(&item("doomed.txt", false)),
            Some(OverlayState::Removed)
        );
        assert_eq!(
            session.state(&item("staged.txt", false)),
            Some(OverlayState::Added)
        );
        assert_eq!(
            session.state(&item("untracked.txt", false)),
            Some(OverlayState::Untracked)
        );
        // 子ディレクトリの中の変更は、そのディレクトリの状態として出る。
        assert_eq!(
            session.state(&item("sub", true)),
            Some(OverlayState::Modified)
        );
    }

    /// git 管理下でないフォルダーは「対象外」であってエラーではない。ここがエラーになると、
    /// 普通のフォルダーを開くたびに警告ログが出る。
    #[test]
    fn a_plain_folder_is_not_a_repository() {
        let plain = tempfile::tempdir().expect("一時ディレクトリ");
        let provider = GitStatusProvider::new();
        let dir = VirtualPath::from_physical(plain.path().to_path_buf());
        assert!(provider.begin(&dir).expect("エラーにしない").is_none());
    }
}
