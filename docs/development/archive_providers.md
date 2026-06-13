# Archive Providers — アーキテクチャと追加ガイド

## アーキテクチャ概要

Nextfiler はアーカイブファイルをディレクトリと同様にナビゲートできる。
この仕組みは `ArchiveProvider` トレイトを中心とするプロバイダーパターンで実現されている。

### レイヤー構成

```text
Domain
  ArchiveProvider (trait)          src/domain/archive_provider.rs
  ArchiveEntry (struct)
  ArchiveFileSystemFactory (trait)

Infrastructure
  ArchiveFileSystem                src/infrastructure/archive_filesystem.rs
    └── ArchiveProvider に処理を委譲。FileSystem トレイトとして公開。
  ZipArchiveProvider               src/infrastructure/zip_provider.rs
  RarArchiveProvider               src/infrastructure/rar_provider.rs
  SevenZArchiveProvider            src/infrastructure/sevenz_provider.rs
  TarArchiveProvider               src/infrastructure/tar_provider.rs
  GzArchiveProvider                src/infrastructure/gz_provider.rs
  XzArchiveProvider                src/infrastructure/xz_provider.rs
  ZstArchiveProvider               src/infrastructure/zst_provider.rs
  Lz4ArchiveProvider               src/infrastructure/lz4_provider.rs
  CabArchiveProvider               src/infrastructure/cab_provider.rs
  IsoArchiveProvider               src/infrastructure/iso_provider.rs
  LzhArchiveProvider               src/infrastructure/lzh_provider.rs

Application
  FileSystemRouter                 src/application/navigator/filesystem_router.rs
    └── Arc<dyn ArchiveProvider> のリストを保持し、拡張子でプロバイダーを選択。
    └── プロバイダー一覧は src/main.rs でインスタンス化してコンストラクタ注入される。
```

### データフロー

ユーザーがアーカイブファイルを開いたとき:

1. `FileSystemRouter` がパスの拡張子を見て、対応する `ArchiveProvider` を選択する。
2. `ArchiveFileSystemFactory::create` で `ArchiveFileSystem` を生成する。
3. `Navigator` が `ArchiveFileSystem` を通じてエントリを列挙・表示する。
4. アーカイブ内を移動する際も `ArchiveFileSystem::list_directory` を呼ぶ（プロバイダーへ委譲）。

### 読み取り専用

`ArchiveFileSystem` は読み取り専用である。`as_writable()` および `as_compressible()` は常に `None` を返す。アーカイブ内での書き込みは現時点では未サポート。

---

## 各プロバイダーの概要

### ZipArchiveProvider

- **対応拡張子**: `.zip`
- **依存クレート**: `zip`
- **特記事項**: macOS メタデータ（`__MACOSX/`）を自動的に除外する。

### RarArchiveProvider

- **対応拡張子**: `.rar`
- **依存クレート**: `unrar`
- **特記事項**: `unrar` クレートは libunrar のラッパー。`unrar` バイナリへの依存はない。

### SevenZArchiveProvider

- **対応拡張子**: `.7z`
- **依存クレート**: `sevenz_rust2`

### TarArchiveProvider

- **対応拡張子**: `.tar.gz`, `.tgz`, `.tar.bz2`, `.tbz2`, `.tar.xz`, `.txz`, `.tar.zst`, `.tar.lz4`, `.tlz4`
- **依存クレート**: `tar`, `flate2`, `bzip2`, `xz2`, `zstd`, `lz4_flex`
- **特記事項**: 複合拡張子（`.tar.gz` 等）を処理するため `supports()` をオーバーライドしている。
  末尾の単純拡張子だけでなくパス全体を検査する実装になっている。

### GzArchiveProvider

- **対応拡張子**: `.gz`, `.bz2`（ただし `.tar.gz` / `.tar.bz2` は除外）
- **依存クレート**: `flate2`, `bzip2`
- **特記事項**: 単体の `.gz` / `.bz2` ファイルは内部に 1 エントリのみ持つ「シングルエントリアーカイブ」として扱う。
  `.tar.gz` は `TarArchiveProvider` が担当するため除外される。

### XzArchiveProvider

- **対応拡張子**: `.xz`（ただし `.tar.xz` は除外）
- **依存クレート**: `xz2`
- **特記事項**: 単体の `.xz` ファイルをシングルエントリアーカイブとして扱う。`.tar.xz` は `TarArchiveProvider` が担当。

### ZstArchiveProvider

- **対応拡張子**: `.zst`（ただし `.tar.zst` は除外）
- **依存クレート**: `zstd`
- **特記事項**: 単体の `.zst` ファイルは内部に 1 エントリのみ持つ「シングルエントリアーカイブ」として扱う。
  `.tar.zst` は `TarArchiveProvider` が担当するため除外される。`GzArchiveProvider` と同仕様。

### Lz4ArchiveProvider

- **対応拡張子**: `.lz4`（ただし `.tar.lz4` は除外）
- **依存クレート**: `lz4_flex`
- **特記事項**: 単体の `.lz4` ファイルは内部に 1 エントリのみ持つ「シングルエントリアーカイブ」として扱う。
  `.tar.lz4` は `TarArchiveProvider` が担当するため除外される。`ZstArchiveProvider` と同仕様。
  展開後サイズは LZ4 フレームヘッダーを直接解析して取得する（Magic 4 バイト確認 → FLG バイトの C.Size フラグ（bit3）確認 → 立っていれば続く 8 バイトを LE 整数として読む）。lz4 CLI はデフォルトで content_size をヘッダーに書き込まないため、書き込まれていない場合は `0` を返す。

### CabArchiveProvider

- **対応拡張子**: `.cab`
- **特記事項**: Microsoft Cabinet 形式。複数エントリを内包できる。

### IsoArchiveProvider

- **対応拡張子**: `.iso`
- **特記事項**: ISO 9660 イメージをディレクトリツリーとして列挙する。

### LzhArchiveProvider

- **対応拡張子**: `.lzh`, `.lha`
- **特記事項**: LZH / LHA 形式。複数エントリを内包できる。

---

## 新しい圧縮形式を追加する手順

例として `.xar` 形式を追加する場合を示す。

### 1. プロバイダーファイルを作成する

`src/infrastructure/xar_provider.rs` を新規作成する。

```rust
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use std::path::Path;

pub struct XarArchiveProvider;

impl ArchiveProvider for XarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["xar"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        // TODO: xar クレートを使ってエントリを列挙する
        todo!()
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        // TODO: internal_path 直下のエントリのみ返す
        todo!()
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        // TODO: エントリの存在確認
        todo!()
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        // TODO: エントリ内容の読み取り（ビューア表示・ネストアーカイブ展開に使用）
        todo!()
    }
}
```

**`list_directory` の実装パターン（他プロバイダーと共通）:**

1. `list_entries` で全エントリを取得する。
2. `internal_path` に一致する直下エントリのみフィルタリングする。
3. `HashSet` で重複排除（暗黙的ディレクトリ）する。
4. ディレクトリ優先・名前順でソートして返す。

`ZipArchiveProvider` や `TarArchiveProvider` の実装を参照のこと。

### 2. モジュールを登録する

`src/infrastructure.rs` に追加する:

```rust
pub mod xar_provider;
```

### 3. プロバイダーを登録する

プロバイダーのリストは `src/main.rs` でインスタンス化され、`FileSystemRouter`
（`src/application/navigator/filesystem_router.rs`）にコンストラクタ注入される。
`src/main.rs` の providers 初期化ブロックに追加する:

```rust
// src/main.rs
use nextfiler::infrastructure::xar_provider::XarArchiveProvider;

let xar_provider = Arc::new(XarArchiveProvider);
let providers: Vec<Arc<dyn ArchiveProvider>> = vec![
    zip_provider,
    sevenz_provider,
    tar_provider,
    rar_provider,
    gz_provider,
    xar_provider, // 追加
];
```

### 4. ファイルタイプ判定に拡張子を追加する（必須）

**この手順を省略すると、Enter キーを押してもアーカイブとして認識されず、OS の関連付けダイアログが開く。**

`src/domain/archive_provider.rs` の `is_archive_extension()` 関数に拡張子を追加する（物理ファイルシステムとアーカイブ内エントリの双方がこの関数を共有して `FileType::Archive` 判定を行う）:

```rust
pub fn is_archive_extension(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        // ... 既存の拡張子 ...
        || lower.ends_with(".xar")  // 追加
}
```

複合拡張子（`.tar.xar` など）がある場合は、単純拡張子より**前**に記述すること（`ends_with` は最初にマッチしたものを使うため、`.tar.xar` を `.xar` より前に書かないと `.tar.xar` が単体扱いになる）。

### 5. Cargo.toml に依存クレートを追加する

```toml
[dependencies]
xar = "x.y.z"  # 実際の xar クレート名・バージョンに合わせる
```

### 6. テストを書く

#### ユニットテスト（プロバイダーファイル内）

`src/infrastructure/xar_provider.rs` の `#[cfg(test)]` ブロックに追加する:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_xar_provider_integration() {
        // テストフィクスチャを使う
        let provider = XarArchiveProvider;
        let archive = Path::new("tests/fixtures/test.xar");
        let entries = provider.list_entries(archive).unwrap();
        assert!(!entries.is_empty());
    }
}
```

#### テストフィクスチャの配置

実際のアーカイブファイルを `tests/fixtures/` に配置する:

```
tests/fixtures/test.xar            # 基本的なファイル・ディレクトリ構成
tests/fixtures/implicit_dirs.xar   # 暗黙的ディレクトリを含む構成（必要な場合）
```

既存のフィクスチャ生成方法については `tests/archive_filesystem_test.rs` の
`make_test_7z` や `zip_provider.rs` の `make_zip` ヘルパー関数を参照のこと。

#### 統合テスト（任意）

`tests/archive_filesystem_test.rs` に `ArchiveFileSystem` との組み合わせテストを追加できる。

### 7. 動作確認

```bash
cargo check
cargo test xar       # 新しいテストのみ実行
cargo clippy -- -D warnings
```

---

## パス正規化のルール

各プロバイダーで共通して守るべきパス規則:

| 規則 | 詳細 |
|------|------|
| 区切り文字 | アーカイブ内パスは常に `/` を使用する（`\` を `/` に変換する） |
| 末尾スラッシュ | `list_directory` に渡すパスから末尾 `/` を除去してから比較する |
| ルート | 空文字列または `"."` がルートを表す |
| 暗黙的ディレクトリ | ファイルパスから親ディレクトリを推定し、`is_dir: true` のエントリとして返す |
| 重複排除 | `HashSet<String>` で同じ名前のエントリが重複しないようにする |

## テスト戦略

- **ユニットテスト**: 各プロバイダーファイル内の `#[cfg(test)]` ブロック。実ファイルまたはメモリ上で生成したアーカイブを使用する。
- **統合テスト**: `tests/archive_filesystem_test.rs`。`ArchiveFileSystem` + プロバイダーの組み合わせを検証する。
- **モック**: `src/tests/mocks/` の `MockArchiveProvider` はドメイン・アプリケーション層のテストで使用する。

CI は `windows-latest` のみで動作するため、Win32 API に依存しない純粋なアーカイブ操作のテストはすべてのプラットフォームで実行可能である。
