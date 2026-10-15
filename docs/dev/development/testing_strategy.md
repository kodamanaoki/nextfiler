# テスト戦略ガイド

## テスト種別の使い分け

### ユニットテスト (`src/` 内 `#[cfg(test)]`)

**対象:** domain 層・application 層のビジネスロジック

`MockFileSystem` を依存として注入し、外部 I/O を一切使わずにロジックのみを検証する。
Win32 API が不要なため、CI の `windows-latest` 以外の環境でも実行できる。

```rust
#[cfg(test)]
mod tests {
    use crate::tests::mocks::MockFileSystem;
    use crate::application::job_manager::JobManager;

    #[tokio::test]
    async fn test_copy_returns_error_on_permission_denied() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\src\\file.txt"]));
        fs.set_should_fail(true);
        let service = JobManager::new(fs);
        let result = service.copy(/* ... */).await;
        assert!(result.is_err());
    }
}
```

**書くべき場面:** エラーハンドリング分岐、境界値、ユースケースの正常系・異常系

**書かなくてよい場面:** Win32 API の動作確認、ファイルシステムの副作用確認

---

### インフラテスト (`tests/` 内、`tempfile` 使用)

**対象:** `LocalFileSystem` など infrastructure 層の実装

`tempfile::tempdir()` で一時ディレクトリを作成し、実際のファイルシステム操作を通じて Win32 API の呼び出し結果を検証する。
Win32 API を使うため `windows-latest` 環境でのみ実行される。

```rust
use tempfile::tempdir;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;

#[test]
fn test_create_dir_creates_directory() {
    let dir = tempdir().unwrap();
    let fs = LocalFileSystem::new();
    fs.create_dir(dir.path(), "new_dir", None).unwrap();
    assert!(dir.path().join("new_dir").is_dir());
}
```

`LocalFileSystem` を使う場合は COM の初期化が必要。初期化は `ComScope` に集約してあるので、
自前のガードを書かずにテストの先頭で 1 行置く:

```rust
let _com = ComScope::new();
```

#### 被テストへ渡すパスは、テストが所有するディレクトリの中に置く

一時ファイルを `tempfile::NamedTempFile::new()` で作らない。`Drop` が消すのは**そのファイル
1 個だけ**で、しかも `%TEMP%` 直下に置かれるため、被テストが同じ場所へ別の名前で書いたものは
誰の所有でもなく残る。実際に `ConfigRepository` の兄弟（`<path>.bak` / `.bak.tmp` /
`.invalid`）が `cargo test` 1 回につき 6 個ずつ溜まっていた（#1708）。**テストは赤くならない**
ので、緑を何回回しても気付けない。

渡した先が兄弟を書くかどうかは渡す側からは見えないので、いま作らない被テストでも同じ形で書く:

```rust
use nextfiler::tests::temp_files::{TempConfig, TempFile};

let dict = TempFile::with_contents("migemo-dict.txt", b"\xe3\x81\x8b\tka\n");
let config = TempConfig::new(); // 一時ディレクトリ内の空 config.toml + ConfigRepository
```

`tests/temp_file_ownership_test.rs` が走査で縛っている（除外なし）。置き換え先を呼び出し側が
決める `NamedTempFile::new_in(dir)` は対象外——本番コードの原子的な書き込みはこの形でよい。

**書くべき場面:** Win32 API 依存の操作（ファイル作成・削除・コピー・属性変更）の動作確認

**書かなくてよい場面:** ビジネスロジックの分岐検証（それはユニットテストで行う）

---

### 統合テスト (`tests/` 内、外部サービス接続)

**対象:** SMB/SharePoint などの外部サービスとの結合

実際のネットワーク接続が必要で、CI では基本的にスキップされる。
環境変数でサーバー情報を設定し、`#[ignore]` または条件付きスキップで制御する。

**書くべき場面:** 外部サービスの疎通確認、エンドツーエンドの動作検証

**書かなくてよい場面:** ローカルで完結する処理

---

## MockFileSystem の使い方

`src/tests/mocks/file_system_mock.rs` で定義されている。

### 基本的な構築

```rust
// 存在するパスを宣言して初期化
let fs = MockFileSystem::new(vec!["C:\\foo", "C:\\foo\\bar.txt"]);
```

### 呼び出し履歴の検証

```rust
let calls = fs.get_calls();
assert!(calls.contains(&CallLog::ListDirectory(PathBuf::from("C:\\foo"))));
```

### エラーの注入

```rust
// 全オペレーションを失敗させる
fs.set_should_fail(true);

// 特定パスの操作のみ失敗させる
fs.set_error(PathBuf::from("C:\\locked.txt"), "Access denied".to_string());
```

### ファイル内容の設定と取得

```rust
// 読み込みデータを設定
fs.set_read_data(PathBuf::from("C:\\file.txt"), b"hello".to_vec());

// 書き込まれたデータを取得
let written = fs.get_write_data(&PathBuf::from("C:\\out.txt"));
```

### ディレクトリ一覧のカスタマイズ

```rust
let items = vec![FileItem::new("child.txt", ...)];
fs.set_directory_listing(PathBuf::from("C:\\dir"), items);
```

### 読み取り専用ファイルシステム

`as_writable()` と `as_compressible()` が `None` を返す `MockReadOnlyFs` で書き込み非対応パスのテストができる:

```rust
let fs = MockReadOnlyFs(MockFileSystem::new(vec!["C:\\foo"]));
```

### MockFileSystem の拡張

新しい `FileSystem` トレイトのメソッドを追加した場合は、以下の手順で拡張する:

1. `CallLog` enum に新しいバリアントを追加する
2. `MockFileSystem` の `impl FileSystem` に該当メソッドを実装し、`CallLog` を記録する
3. `WritableFileSystem` や `CompressibleFileSystem` に追加した場合は対応する `impl` ブロックに追加する

---

## 非同期の結果を待つ

ワーカースレッドが返す結果（ジョブの完了通知・チャネル送信・監視の立ち上がり）を待つときは、
**固定 `sleep` ではなく観測点でポーリングする**（#1076 / #1143）。その待ちに付ける上限は
`nextfiler::tests::wait` の共通値を使う（#1689）。

```rust
// 完了通知を待つ（notifier モックのメソッド）
notifier.wait_for_completion(file_op::HASH_FILES);

// 任意の条件を待つ
crate::tests::wait::until(|| !asked.lock().unwrap().is_empty(), "背景ジョブからの解決要求");

// チャネル受信の上限
rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT).expect("結果が届くべき");
```

**上限は「速さの検査」ではない。** 壊れたとき（通知を発行しない・スレッドを起こさない）に永久に
待たないためだけに置くので、**短く取ってはいけない**。20 コア機の実測で、完了通知が届くまでの
時間は無負荷なら最大 92ms、CPU を飽和させると 2.3s まで伸び、さらに負荷を上げると
**5 秒を超えて実際にテストが落ちた**（落ちる顔ぶれは実行ごとに変わり、単独実行では必ず緑になる）。

**「来ないこと」を見る負の確認は別。** `recv_timeout(Duration::from_millis(200))` で
`Err(Timeout)` を期待する形は、待ち時間そのものが検査の中身なので延ばさない。

秒単位のリテラルを締切に直書きしていないことは `tests/test_wait_budget_test.rs` が走査で押さえる。

---

## i18n の文言を見るテスト

lib のユニットテスト（`src/` 内）と統合テスト（`tests/`）の両方の規約（#2656）。統合テストは
別バイナリで別のローダーを持つが、`nextfiler::tests` は cfg なしで公開されているので同じ補助を
`nextfiler::tests::i18n::init_i18n()` として呼べる。

未初期化の `fl!` は**メッセージキーをそのまま返す**。登録名・件数の差し込みや訳文の中身を
見るテストは、先頭で `crate::tests::i18n::init_i18n()` を呼ぶ（#2404）。呼ばないと、同じ
テストバイナリの他のテストが先に初期化した順でだけ通る実行順依存になり、単独実行で落ちる
（#2401）。

- **直接 `i18n::init` を呼ばない。** 言語の引数や事後条件がばらつくので、1 か所に寄せてある。
  `tests/test_i18n_init_test.rs` が走査で縛る。
- **最初の `fl!` / `tr` より前に初期化する。** 期待値と製品側の解決の合間に並行テストが初期化
  すると片側だけ訳文になる（#2652）。本体で直接呼ぶか、初期化を持つ同じファイルの関数
  （`setup()` など。何段包んでもよい）を呼ぶ。`tests/i18n_test_init_order_test.rs` が縛る。
- **ロケールは切り替えない。** ローダーはプロセス全体で 1 つで、並行に走る他のテストへ波及する。
  言語ごとの値は ftl を直接読む（`layout_constants.rs` の `ftl_message`）。
  例外は `change_language` そのものを検査する統合テストで、**1 ファイルに `#[test]` を 1 本だけ**
  置いてプロセスを専有させる（統合テストはファイルごとに別プロセス）。本数は
  `tests/i18n_test_init_order_test.rs` が縛り、このファイルは初期化順の検査から外れる。
- **期待値にキーを直書きしない。** `fl!` / `i18n::tr` / `i18n::resolved_like` で期待値を作る
  （`tests/i18n_key_expectation_test.rs`）。
- **単独実行で落ちるテストは `tools/audit_test_isolation.ps1` で洗い出せる。** lib テストを
  1 本ずつ別プロセスで流す手動の監査（全件約 9,500 本・20 並列で 2 分弱。CI では回さない）。#2401 の実行順依存は
  これで検出できる。

---

## 自分のソースを読むテスト

「書き方」を縛るテスト（関数本体を切り出して禁止語を探す・定義がマクロの外に無いことを見る）は
`include_str!` で自分のソースを読む。**直に `include_str!("自分.rs")` と書かず、
`crate::source_of!` を通す**（#2039）。

```rust
let source = crate::source_of!("job_list.rs");   // String。改行は LF に均してある
let body = &source[start..];
let end = body.find("\n}\n").expect("本体の終わりが見つからない");
```

`include_str!` はバイト列をそのまま渡すので、作業ツリーが CRLF の機械では `"\n}\n"` のような
LF を含むパターンが何にも当たらない。そのとき落ちるのは検査対象ではなく `expect` のほうで、
「壊れていることには気付けるが理由が分からない」赤になる。しかも CI のチェックアウトは LF
なので **CI は緑のまま開発機だけが赤くなる**（#2019 の 2 本がこの形で main に入った）。
作業ツリー自体は `.gitattributes` で LF に固定してある（→ [開発者ガイド 2. Git 運用ルール](guide.md#2-git-運用ルール)）が、
宣言より前の checkout やエディターが CRLF で作った新規ファイルでは効かないので、読む側でも均す。

直に `include_str!("….rs")` していないことは `tests/source_reading_eol_test.rs` が走査で押さえる。
`source_of!` が実際に CRLF を均していることは、CRLF のまま保つフィクスチャ
（`src/tests/fixtures/crlf_sample.txt`、`.gitattributes` で `-text`）を読む単体テストが測る——
作業ツリーが LF に揃ったあとは、この 1 本が無いと正規化を消しても永久に緑のままになる。

リポジトリ全体を読んで「書き方」を縛る走査は `tests/` の結合テストに置く
（`tests/common/mod.rs` の `rust_files` / `lex`）。`tests/temp_file_ownership_test.rs`（#1708。
上記「被テストへ渡すパス」）と `tests/archive_source_open_scan_test.rs`（#2122。書庫の読み口が
素の `File::open` へ戻らないことを、対象を glob で導出したうえで非テスト行だけ検査する）が
その型で、**禁じた形を検出すること**と**許す形を検出しないこと**を組み立てた入力で固定する
テストを走査本体とは別に持つ（走査本体は「違反ゼロ」しか主張しないので、目印の作り方を壊しても
緑のまま通る）。

---

## Win32 API テストの CI 制約

CI は `windows-latest` ランナーのみで実行される（`.github/workflows/` 参照）。

Win32 API を呼び出すコードを含むテストは他プラットフォームではコンパイルすら通らないため、この制約は意図的なものである。

**Win32 API を使うテストのチェックリスト:**
- `tests/` に置く（`src/` 内 `#[cfg(test)]` ではなく）
- `use windows::...` のインポートが必要な場合は `Cargo.toml` の `dev-dependencies` を確認する
- COM を使う場合は各テスト関数の先頭で `let _com = ComScope::new();`（初期化 API を直接呼ばない）
- `tempfile` で一時**ディレクトリ**を作成し、被テストへ渡すパスはその中に置く（`NamedTempFile::new()` は使わない、#1708）
- **ごみ箱へ送りうる材料は `nextfiler::tests::recycle_bin::temp_dir()` の下に作る**（#1786 / #1920 / #1929 / #1935）。素の `tempfile::tempdir()` だと、送った項目も**被テストの内部で送られた項目**（FS 跨ぎ move の出所削除など）も実ごみ箱に残り続ける。**この漏れはテストを赤くしない**ので、気付くのは人がごみ箱を覗いたときになる。判断に迷うなら `recycle_bin::temp_dir()` を選んでよい（費用はごみ箱の件数に比例する列挙 1 回）
  - 回収は 3 段（#1935）。`Recycled` がテスト自身の送りぶんを、`SweptTempDir` が被テスト内部の送りぶんを、どちらも `Drop` で片付ける。**`Drop` はプロセスごと落ちた回には届かない**ので、`temp_dir()` はプロセスにつき 1 回、`%TEMP%` に残った「もう走っていない回」の一時ディレクトリをごみ箱ごと片付ける
  - 回収は**シェルの `undelete` verb を通さない**（#1922）。元の場所へ戻すのではなく `$R` と対の `$I` を直接消す——verb は進捗集約（「N 件の実行中のアクション」）へ登録され、それを抑止する手段が無いため。`IFileOperation` 側（copy/move/delete）は `FOF_SILENT` で抑止しているので、**実シェルを叩くテストを足すときは UI を抑止できる経路か確かめる**
  - 回収できなかった分は標準エラーへ `[recycle-bin-residue]` を付けて出る。**`cargo test` の出力にこの目印があれば、ごみ箱か `%TEMP%` に残骸が残っている**（テストは赤くならない）
  - **消せなかった `$I` は書き留めて次の実行が拾い直す**（#1969）。`$R` を消したあとで対の `$I` を消せなかった回（別プロセスが削除共有なしで開いている）、その孤立 `$I` は**どの列挙にも出ない**ので、その場で名指ししておく以外に拾う手が無い。書き留め先は `%TEMP%` の目印付きディレクトリ（失敗した回にしか作られない）で、次の実行の `reap_orphans` がそのまま拾って消し直し、記録が空になれば書き留め先ごと片付く
  - **テストが自分で復元しても回収は要る**（#1964）。復元（`undelete` verb）が消すのは `$R` だけで、対の `$I` はごみ箱に残る——Explorer の「元に戻す」でも同じ Windows の挙動である。**孤立 `$I` はシェルの列挙に出ない**ので `SweptTempDir` の掃き出しにも利用者のごみ箱にも現れず、`SHQueryRecycleBin` に数えられないため容量上限の自動削除も「ごみ箱を空にする」も効かない。`$R` パスを握る `Recycled` だけが対を求められるので、**復元済みの項目もガードの回収対象に残す**（自分で `restore_items` を呼ぶテストでもガードを手放さない）

---

## テストを書くべきか判断するフロー

```
新しいコードを書いた
        │
        ├─ domain / application 層のロジック？
        │         └─ Yes → ユニットテストを書く（MockFileSystem 使用）
        │
        ├─ Win32 API を直接呼び出す infrastructure の実装？
        │         └─ Yes → インフラテストを書く（tempfile 使用）
        │
        ├─ 外部サービス（SMB / SharePoint）との結合？
        │         └─ Yes → 統合テストを書く（#[ignore] で通常 CI はスキップ）
        │
        └─ UI の描画・イベントループ？
                  └─ 手動テストのみ（Win32 UI は自動テスト対象外）
```
