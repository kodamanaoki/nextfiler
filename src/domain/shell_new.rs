//! シェルの「新規作成」テンプレートのモデル（#884）。
//!
//! 実際の列挙（レジストリ走査）と生成（ファイル書き込み）は infrastructure 層
//! （`infrastructure::shell_new`）が担う。ここに置くのは、application のジョブ
//! （`CreateFromTemplateJob`）と presentation のメニューが受け渡す**値**だけ。
//! [`shortcut`](crate::domain::shortcut) と同じ分担。

use std::path::PathBuf;

/// テンプレートが生成するファイルの中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellNewContent {
    /// 0 バイトのファイル（レジストリの `NullFile`）。
    NullFile,
    /// ひな形ファイルをコピーする（`FileName`）。パスは解決・環境変数展開済み。
    FileName(PathBuf),
    /// バイト列をそのまま書き出す（`Data`）。
    Data(Vec<u8>),
}

/// 「新規作成」サブメニューへ並べる 1 テンプレート。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellNewTemplate {
    /// 先頭ドット付きの拡張子（`".docx"`）。
    pub extension: String,
    /// メニューに出す種別名（`"Microsoft Word 文書"`）。レジストリ側が既にローカライズ済み。
    pub display_name: String,
    /// レジストリが指定する生成物の既定名（`ShellNew\ItemName`。拡張子は含まない）。
    ///
    /// **メニューの文言とは別物**。`.zip` はメニューが「圧縮 (zip 形式) フォルダー」なのに対し
    /// こちらは「新しい圧縮された (ZIP) フォルダー」で、Explorer が実際に作るファイル名はこちら。
    /// 指定が無ければ呼び出し側が [`display_name`](Self::display_name) から組み立てる。
    pub item_name: Option<String>,
    /// 生成する中身。
    pub content: ShellNewContent,
}
