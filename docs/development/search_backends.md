# Search Backends — アーキテクチャと追加ガイド

`search://` の検索実行を、単一のローカル再帰走査実装に固定するのをやめ、
`SearchBackendProvider` トレイトを中心とするプロバイダーパターンで差し替え可能にする仕組み（#886）。
アーカイブの [`ArchiveProvider`](archive_providers.md) と同型で、新バックエンドの追加は
「provider 実装 1 つ + レジストリ登録 1 行」で完結する。

## アーキテクチャ概要

### レイヤー構成

```text
Domain
  SearchBackendProvider (trait)     src/domain/search_backend.rs
    └── supports(base, query) / create(base, query) -> Arc<dyn FileSystem>
  SearchQuery (struct)              src/domain/virtual_path/search_query.rs
    └── term / file_type / modified_since / content / empty_folders と照合ロジック（matcher）

Infrastructure
  SearchFileSystem                  src/infrastructure/search_filesystem.rs
    └── base 配下を再帰走査し SearchQuery で照合する検索結果疑似 FS。
  RecursiveWalkSearchBackend        src/infrastructure/search_filesystem.rs
    └── 既定バックエンド。絶対ローカル基底を受け、SearchFileSystem を生成。
  build_search_backends()           src/infrastructure/search_filesystem.rs
    └── バックエンドの登録済みレジストリを構築する（★追加はここに 1 行）。

Application
  SearchSchemeProvider              src/application/navigator/scheme_provider.rs
    └── VirtualPath::Search を担当する SchemeProvider。
        backends レジストリを先頭一致で評価し、対応バックエンドの FS を返す。
```

### データフロー

1. ユーザーが `search://{base}?q={term}...` へナビゲートすると、`FileSystemRouter` が
   `VirtualPath::Search` を `SearchSchemeProvider` に解決させる。
2. `SearchSchemeProvider` は `base` と `query` を取り出し、`backends` レジストリを
   **先頭一致**で評価して最初に `supports(base, query)` が真になったバックエンドを選ぶ。
3. 選んだバックエンドの `create(base, query)` が検索結果の `FileSystem` を生成する。
   どのバックエンドも対応しなければ `AppError::InvalidPath` を返す。
4. `Navigator` はその `FileSystem` を通じて検索結果を列挙・表示する。

### 能力宣言（supports）

各バックエンドは「対応する基底スキーム」（`base` の種別・絶対性）と「対応するクエリ条件」
（`query` の内容）の双方を `supports(base, query)` で宣言する。レジストリは登録順の先頭一致で
評価するため、**より特殊なバックエンドを前に、汎用のフォールバックを後ろに**置く。

## 既定バックエンド

### RecursiveWalkSearchBackend

- **対応する基底**: 絶対ローカルフォルダー（`VirtualPath::Physical` かつ `is_absolute()`）のみ。
  `is_absolute()` は疑似ルート（`onedrive-root://` 等の `://` 入り `Physical`）と相対パス
  （CWD 依存になる）の両方を弾く。
- **対応するクエリ条件**: 全種別（名前の部分一致 / 種類 / 更新日時 / 内容）。対応可否は基底だけで決まる。
- **実装**: `SearchFileSystem` を生成し、base 配下を深さ優先で再帰走査する。

#### 内容検索（content, #800）

内容検索は**別バックエンドではなく、このバックエンドの追加クエリ条件**として実装した。
Everything（#651）やクラウド基底（#652）が検索エンジン自体を差し替えるのに対し、内容検索は
同じローカル再帰走査に「各ファイルの中身を読んで照合」を一段足すだけで、走査ロジック
（reparse 除外 / ストリーミング / キャンセル）を丸ごと共有できるためである。

`SearchFileSystem::walk` は、メタデータ条件（名前 / 種類 / 更新日時）を通過した項目に対して、
`SearchMatcher::content_needle()` が語を返すときだけ `content_matches()` を追加 AND として
適用する。中身照合は I/O を伴うため domain の `SearchMatcher` には置かず、基底 FS を持つ
infrastructure 側で行う。暴走防止として次を不一致（スキップ）扱いにする:

- ディレクトリ（中身を持たない）
- サイズが `MAX_CONTENT_SCAN_BYTES`（8 MiB）を超えるファイル
- NUL バイトを含むバイナリ
- 読み取りに失敗したファイル（アクセス拒否等）

照合は大文字小文字を区別しない literal 部分一致（正規表現は非対応）。ファイル読み取りが
走査の重い部分なので、内容照合の直前にファイルごとキャンセルを確認して即応する。

## 新しいバックエンドを追加する手順

将来の Everything（#651）/ クラウド基底検索（#652）はこの手順で差し込む。検索エンジン自体を
差し替えるバックエンドが対象で、内容検索（#800）のように既存走査へ条件を足すだけの拡張は
`SearchQuery` の条件追加で済ませる（[内容検索](#内容検索content-800)を参照）。

### 1. バックエンドを実装する

`SearchBackendProvider` を実装する。`supports` で対応する基底・クエリ条件を宣言し、
`create` で検索結果の `FileSystem` を返す。

```rust
struct EverythingSearchBackend { /* SDK ハンドル等 */ }

impl SearchBackendProvider for EverythingSearchBackend {
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool {
        // 例: ローカル基底かつ Everything が扱える条件のときだけ引き受ける
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // 対応する検索結果 FileSystem を生成して返す
    }
}
```

### 2. レジストリへ登録する（1 行）

`build_search_backends()`（`src/infrastructure/search_filesystem.rs`）のベクタへ追加する。
**より特殊なバックエンドを既定（`RecursiveWalkSearchBackend`）より前に置く**。

```rust
pub fn build_search_backends(
    local_fs: Arc<dyn FileSystem>,
) -> Vec<Arc<dyn SearchBackendProvider>> {
    vec![
        Arc::new(EverythingSearchBackend::new(/* ... */)), // ← 追加（特殊は前へ）
        Arc::new(RecursiveWalkSearchBackend::new(local_fs)),
    ]
}
```

必要な依存（`cloud_fs` 等）が `local_fs` だけで足りない場合は、`build_search_backends()` の
引数を増やし、呼び出し元（`build_scheme_providers`、`scheme_provider.rs`）から渡す。

### 3. テストを書く

`supports` の能力境界（対応/非対応の基底・条件）と、`create` が期待どおりの `FileSystem` を
返すことを検証する。既定バックエンドのテスト（`recursive_walk_backend_*`）が雛形。

## 現行仕様との互換

既定の `RecursiveWalkSearchBackend` は従来 `SearchSchemeProvider` が直接生成していた
`SearchFileSystem` と同一挙動で、旧「絶対ローカル固定」判定はこのバックエンドの `supports` へ
移設した。検索の名前 / `type` / `modified_since`（ローカル基底）の挙動に回帰はない。
