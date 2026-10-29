# 開発者ガイド

NextFiler への貢献・開発に必要な規約・方針をまとめたドキュメントです。

利用者向けの導入・設定手順は [ユーザーガイド](../../user/README.md) にあります。

---

## 0. ビルドと実行

Rust のツールチェーン（cargo）が必要です。ビルド対象は Windows のみで、Win32 API に依存する
ため他プラットフォームではコンパイルが通りません。

```powershell
cargo run                 # 開発モードで実行
cargo build --release     # リリースビルド（target\release\nextfiler.exe）
```

技術スタック:

| 項目 | 内容 |
| --- | --- |
| 言語 | Rust（edition 2024、`rust-version = "1.95"`。`Cargo.toml`） |
| UI フレームワーク | Win32 API（`windows` クレート。外部 UI フレームワークは使わない） |
| アーキテクチャ | クリーンアーキテクチャ（4 層） |
| 並行処理 | 専用ジョブスレッド（`JobManager`）。クラウド API の async は Tokio で同期橋渡し |

### プロジェクト構成

| ディレクトリ | 内容 |
| --- | --- |
| `src/domain` | モデルとトレイト（ビジネスロジックとドメインモデル） |
| `src/application` | ユースケース（ファイル操作・履歴管理など） |
| `src/infrastructure` | ファイルシステムアクセスや設定保存の具象実装 |
| `src/presentation` | Win32 API を使用した UI 実装 |
| `assets/i18n` | 翻訳リソース（Fluent） |
| `packaging` | リリース zip の同梱物一覧と梱包スクリプト（#1513） |
| `docs/user` | 利用者向けドキュメント |
| `docs/dev` | 開発者向けドキュメント（本書を含む） |

各層の責務とモジュール一覧は [アーキテクチャドキュメント](../architecture.md) を参照。
実際のファイル構成は変化するため、ディレクトリを読んで確認すること。

設定ファイル（`config.toml`）は実行ファイルと同じディレクトリに置かれ、`.gitignore` 済み。アプリのデータファイルは `config.toml` のほか `tags.toml` / `tab_sets.toml` / `folder_sizes.toml` も同じディレクトリに置かれる（`src/infrastructure/app_paths.rs`）。
プレースホルダのみの [`config.toml.example`](../../../config.toml.example) を同梱している。

---

## 1. コーディング規約

### 1.1 モジュール構成

- **`mod.rs` の禁止**: 古いスタイルの `module/mod.rs` は使用せず、`module.rs` と `module/` ディレクトリのペアを使用する。
- **ディレクトリ構造**: `src/` 以下はクリーンアーキテクチャに従い、機能ごとに整理する。

### 1.2 言語

- **英語化の移行中**（#2582）: 文書・コメント・コミット等は段階的に英語へ移す。範囲・順序・過去ログの扱い・訳し方は [英語化の方針](english_policy.md)、訳語は [用語集](../glossary.md) に従う。**新しく作る Markdown は英語で書く**（`tests/english_docs_test.rs`）。まだ移していない文書への追記・まだ移していないファイルのコメントは、そのファイルの言語（日本語）で書く。**コミットメッセージ・PR・Issue は英語で書く**（書式は [2. Git 運用ルール](#2-git-運用ルール)、#2597 のマージ以降。それより前の記録は直さない）。
- **表記の統一**: 表記が割れやすい用語は `src/infrastructure/i18n.rs` の 2 つの表に置いてある。`JA_TERMS` は画面にも出る語（現在は「フォルダー」「フィルター」「ビューアー」「ブラウザー」「エディター」の長音符。「エディター」は #1490）で、ja カタログ（`assets/i18n/ja/nextfiler.ftl`）とリポジトリ内のすべての Markdown の両方を CI が照合する。`JA_DOC_TERMS` は画面に出ない語（「プロバイダー」「ハンドラー」「パラメーター」「コントローラー」）で、照合対象は Markdown だけ——カタログに 1 件も無いのが正しい状態なので、同じ表に混ぜると空回りガードが常時赤になる（#1637）。どちらの表も、表記を変えるときは表のほうも一緒に直す（用語が消えると検査が空回りするため、そちらも落ちる）。**カタカナ語には現在の表記基準どおり長音符を付ける**のが原則で、正形は多数派では決めない（#1632 / #1636 / #1637）。`src/` のコメントは検査しないが、表記は同じ原則で揃える。
- **製品名の綴り**: 正しい姿は 3 つだけで、用途が重ならない——`NextFiler`（製品名そのものと、ウィンドウクラス名・クリップボード形式名の接頭辞）／`nextfiler`（クレート名・`nextfiler.exe`・`%APPDATA%\nextfiler\`・GitHub の URL）／`NEXTFILER`（環境変数名の接頭辞）。単一ソースは `presentation::constants::APP_NAME` で、`tests/product_name_test.rs` がリポジトリ内のテキストファイル全部を走査して固定する（#1662）。**識別子だからと据え置いた綴りは 1 つも無い**——据え置くと誤形が正当な用途として残り、検査が個別の許可リストを持つことになる（許可リストへ入れた項目はそのあと黙って壊せる、#1666）。走査は拡張子で絞らず、テキストとして読めないファイルだけを外して「走査数 + 除外数 == 総数」で数を合わせる。
- **生の制御文字を置かない**: テキストには TAB・LF・CRLF 以外の C0 制御文字を置かず、TAB も原則置かない（字下げは空白）。Bash や JSON を経由した書き込みでは raw 文字列中の `\a` `\b` `\f` `\r` `\t` がエスケープとして解釈されて 1 バイトに化け、端末では見えないまま残る（PR#2387 で 20 か所）。`tests/control_char_test.rs` が全テキストを走査して固定する（#2388）。生の TAB が正当なファイル（TSV など）は同テストの `TAB_ALLOWED` へ理由つきで足す。`\n` の化けだけは LF と区別できず捕まらない。

### 1.3 技術スタック制約

- **UIフレームワーク**: 外部の UI フレームワーク（Tauri, Iced 等）は使用しない。
- **Win32 API**: `windows` クレートを使用し、Win32 API を直接呼び出して実装する。

### 1.4 レイヤーと依存方向

`src/` は `domain` / `application` / `infrastructure` / `presentation` の4層で構成し、依存方向を一方向に保つ。

- **`domain`**: モデルとトレイトを置く。**他のどの層にも依存せず**、`windows` クレート（Win32 API）にも触れない。プラットフォーム非依存の外部クレート（`serde` / `thiserror` / `chrono` 等）は使ってよい。
- **`application`**: **原則として** domain のトレイト越しに動き、具象の `FileSystem` 実装は `Arc<dyn FileSystem>` として受け取る。ただし FS の生成・配線や OS 機能の実行そのものを担うモジュールには、infrastructure への**意図された依存**がある。
- **`infrastructure`**: domain のトレイトを実装する。
- **`presentation`**: application と infrastructure を組み合わせて使う。

依存の原則の正典と、application → infrastructure の意図された依存の一覧は [アーキテクチャドキュメント](../architecture.md) の「依存の原則」にある（ここでは重複させない）。各層の責務とモジュール一覧も同ドキュメントを参照。層の責務は安定しているが、その中のファイル構成は変化するため、実際のディレクトリを読んで確認すること。

### 1.5 パス抽象化

ファイルシステムをまたぐパスは `std::path::PathBuf` ではなく **`VirtualPath` を使う**。物理パス・アーカイブ内パス・クラウド／リモートの URL・検索結果・疑似ファイルシステムを1つの型で扱うためのもので、`PathBuf` を直接使うとローカル以外のファイルシステムで破綻する。

FS 境界でのパス連結には `fs_boundary_path` の規約を用いる。

### 1.6 エラー処理

統一エラー型 `AppError`（`src/domain/error.rs`）を使い、`?` 演算子で伝播させる。

**domain / application / infrastructure の関数シグネチャに `anyhow::Error` や `Box<dyn Error>` を使ってはならない。** `anyhow` が現れてよいのは presentation の Win32 コントロール・ダイアログを生成する関数の戻り値だけで、`AppError` で表すべき失敗（ファイル操作・認証・パス）はそこへ持ち込まない。詳細な使い分けと変換パターンは [エラーハンドリング](../architecture/error_handling.md) を参照。

### 1.7 国際化 (i18n)

ユーザーに見える文字列はすべて Fluent の i18n を通す。キーは `assets/i18n/en/nextfiler.ftl` と `assets/i18n/ja/nextfiler.ftl` の **両方へ、同じ変数を伴って**追加すること。片方だけに足すと `src/infrastructure/i18n.rs` のユニットテストが drift を検出して失敗する。

**`AppError` の payload も画面に出る。** バリアントが運ぶ文字列はカタログの `{$message}` などへ素のまま差し込まれるので、そこへ文言を直書きするとロケールを問わずその言語のまま出る。詳細文は `error-detail-*` キーへ置き、`ErrorDetail::key` で**解決せずに**渡す（#1652。解決は表示時の `ErrorPresenter::localize`。`tests/error_message_i18n_test.rs` と `tests/error_locale_deferral_test.rs` が縛る）。詳細は [エラーハンドリング](../architecture/error_handling.md#do-not-write-message-text-into-a-payload-1652) を参照。

**アプリの窓の外へ出す文字列も画面に出る。** OAuth のコールバックで利用者のブラウザーへ返す完了ページがそれで、`AppError` も Win32 の描画も通らないため既存の検査がどれも届かなかった（#1658。起票時は HTML に日本語が直書きで、en ロケールでも日本語のページが出ていた）。ページの組み立ては [oauth_callback_page.rs](../../../src/infrastructure/auth/oauth_callback_page.rs) に閉じ、文言はカタログ、マークアップは Rust 側という境界を保つ。縛りは `tests/browser_page_i18n_test.rs`（ブラウザーへ渡るリテラルに日本語が無いこと。**場所ではなく内容で判定する**ので、次に別の場所へページを書いても効く）と `tests/auth_callback_page_locale_test.rs`（実際に描いたページをロケールごとに見る）。

**そして、窓の外の経路は「失敗したときに何も出さない」形で壊れやすい。** 同じコールバックは成功時しかページを返しておらず、利用者が同意を拒否するとブラウザーのエラー画面が出ていた（#1659）——アプリ側には `AppError` が出るので気付けないわけではないが、**成功したときだけ整った画面が出る**という非対称になる。直し方は「答えを返さない経路を型で消す」で、リクエストの解釈を `Result` ではなく全域の `CallbackOutcome` にし、網羅 `match` がどの結果にもページを対応させる。詳細は [OAuth 2.0 認証仕様](../specs/auth/oauth.md#コールバックのページ) を参照。

**メニュー文言（`menu-*`）のアクセスキーは、全ロケールで末尾 `(&X)` に置く。** インライン形式（`&Network`）は `&` が消えるだけで、あとは下線が出るかどうかに委ねられる——メニューバーは Alt を押すまで下線を出さず、自前描画のポップアップ（`DT_HIDEPREFIX` 固定）は **Alt を押しても出さない**。`(&N)` なら `&` が消えて `(N)` が文字として残るので常時見える（#1666。起票時の en は 24 件がインライン形式で、英語のポップアップではアクセスキーの手がかりが画面上に皆無だった）。文字はロケール間で揃え（言語を切り替えても同じ操作は同じ打鍵）、同じメニューに並ぶ項目どうしで重複させない。縛りは `src/infrastructure/i18n.rs` のカタログ検査 3 本と `components::menu` の重複検査で、アクセスキーを持たないことが正しいのは**選べない項目だけ**（許可リストは `menu-tags-empty` のみ）。

**コントロールへ「置いてくる」文字列は、言語切替のときに作り直す責任がある。** 言語変更は再起動なしで反映される（`i18n::change_language`）が、差し替わるのはローダーだけで、**既にコントロールへ書き込んだ文字列はそのまま残る**。描画のたびに `fl!` を引き直すオーナードローは放っておけば次の再描画で追随するが、`set_text` / `SetWindowTextW` / メニュー項目のように一度置いてくるものは、[`LocaleController::reapply`](../../../src/presentation/windows/window_state/locale_controller.rs) へ足すこと（#1667。起票時はステータスバーが取り残され、言語を切り替えた直後だけメニューが英語・件数表示が日本語という混在が出ていた）。**この種の取り残しは、たまたまその表示を書き直す操作をした瞬間に直る**ため、実機で打鍵しながらの確認では気付けない。

### 1.8 非同期処理

- **ファイル操作を UI スレッドで実行しない。** `JobManager` にジョブとして投入し、専用スレッド（`JobLane::Exclusive` はディスパッチャが投入順に捌き既定は直列、`JobLane::Concurrent` はジョブごとに起動）で走らせる。
- **UI への通知は単一のカスタムウィンドウメッセージに集約する。** 完了・進捗は `AppMessage` に包み、`WM_APP_DISPATCH` でメインウィンドウへ送る。
- **Tokio をエグゼキュータとして使わない。** 非同期 API（クラウド FS の HTTP、SFTP など）を同期の `FileSystem` 契約へ橋渡しする用途に限る。入口は `src/infrastructure/async_utils.rs` の `block_on_async` だが、ランタイムを自前で組む箇所が他にもある（2026-10 時点。`Builder::new_current_thread` / `new_multi_thread` を grep して確認する）: `cloud_primitives.rs`、`auth/oauth_token_provider.rs`、各クラウド FS のアップロード／転送（`box_filesystem/writer.rs`・`dropbox_filesystem/writer.rs`・`google_drive_filesystem/writer.rs`・`graph_filesystem.rs`・`s3_filesystem/transfer.rs`・`seafile_filesystem/transfer.rs`・`webdav_filesystem/transfer.rs`）、`sftp_filesystem/`（専用の `SftpRuntime`）。
- **`unsafe impl Send` / `unsafe impl Sync` は、要求している境界が実在するときだけ書く。** フィールドが全部 `Send + Sync` なら自動導出で足りるので書かない（書くと検査だけが黙り、後で `Rc` などを足しても診断が出ない。#2036 / #2044）。**Win32 ハンドルを `isize` / `AtomicIsize` へ整数化するのは回避策ではない**——自動導出が通るようになるだけで、ハンドルのスレッド親和性や寿命が安全になるわけではなく、`unsafe impl` 無しで「検査だけを黙らせる」同じ状態を作れる。整数で持ってよいのは、そのハンドルに対して**別スレッドから行う操作がスレッド安全だと個別に確かめた**場合だけで（`DirectoryWatcher` の `SetEvent`、`FileOperationWindowsNotifier` の `PostMessage`）、何を許すかと寿命を型の doc に書く。スレッド親和性を持つハンドル（ウィンドウの所有・スレッド固有の DC・フックなど）は整数化でも `unsafe impl` でも渡さない。どうしても `unsafe impl` が要るときは、直上の `// SAFETY:` に**根拠と要求元**（`PreviewBitmap: Send` のような境界、または `thread::spawn` への move）を書き、`tests/unsafe_send_sync_test.rs` の許可リストへ 1 行足す。許可リスト外は同テストが落とす。

フローの詳細は [アーキテクチャドキュメント](../architecture.md) と [非同期メッセージフロー](../architecture/async_message_flow.md) を参照。

### 1.9 COM の初期化

**COM の初期化は `ComScope`（`src/infrastructure/com_scope.rs`）だけで行う。** シェル API を呼ぶスレッドでは先頭に `let _com = ComScope::new();` を置き、初期化 API を直接呼ばない。UI スレッドは起動時に `OleInitialize` 済みなので、そこから開くダイアログでも同じ 1 行で足りる。

自前のガードを書くと解放条件を必ず間違える（#1592 では 4 通りに分裂し、無条件解放で他人の初期化カウントを奪う形と、`S_FALSE` を解放しない形の 2 種のバグが入っていた）。初期化は成功なら回数を対応させる規約で、**「既に初期化済み」の `S_FALSE` でもカウントは増える**一方、アパートメントモデルが食い違う `RPC_E_CHANGED_MODE` では**そもそも初期化されていない**。`ComScope` はこの区別を持つ唯一の実装で、`tests/com_initialization_test.rs` が他の場所からの直接呼び出しを禁止する。

`OleInitialize` / `OleUninitialize` は別の API 対で、`RegisterDragDrop`（D&D）の前提でもあるため `ComScope` では表せない。メインウィンドウが対称に扱う。

### 1.10 Win32 ハンドルの寿命

**`CreateFileW` が返した `HANDLE` の寿命を型に預けるときは `windows::core::Owned<HANDLE>` を使う。自前の RAII 包みを書かない。** `Owned::new` は `unsafe` で（所有権が自分にあることを呼び出し側が保証する）、`Drop` が `CloseHandle` を呼び、`Deref` で `*handle` をそのまま API へ渡せる。`authenticode.rs` と `zone_identifier.rs` に同じ形の私的な包みが重複していたのを #2182 で寄せた。`device_eject.rs` に残っていた `OwnedHandle`（`HANDLE`）と `DeviceInfoSet`（`HDEVINFO`）も #2711 で `Owned` へ寄せた。

`HANDLE` 以外の資源（`CryptCATAdminAcquireContext2` の文脈など）は解放 API が別で、`Free` 実装があればそれも `Owned<T>` で表せる。無ければそのモジュール内の包み（`CatAdminHandle` 等）のまま。既存の手動 `CloseHandle` は挙動不変のため据え置きで、触るときに `Owned` へ寄せる。残っている箇所の例（網羅は `CloseHandle` の grep で確認する）: `local_filesystem/crud.rs` / `link.rs`、`directory_watcher.rs`、`process_launch.rs`、`process_exit_wait.rs`、`single_instance/pipe.rs`、`user_sid.rs`、`everything_search/coverage.rs`。

---

## 2. Git 運用ルール

- **操作**: 標準の `git` コマンドを使用する。
- **ブランチ**: `main` へ直接コミットせず、作業用ブランチを切って PR 経由でマージする。
- **コミット**: 作業の区切りごとにローカルコミットを積む。
- **同期**: `push` はコミットごとではなく、実装が一区切りついて PR を出す段でまとめて行う。
- **品質保証**: 変更のたびに `cargo check`、PR を出す前に CI 4 点セットを通す（→ [3. CI ワークフロー](#3-ci-ワークフロー)）。
- **改行コード**: 作業ツリーは [`.gitattributes`](../../../.gitattributes) で **LF に固定**してある（`* text=auto eol=lf`、#2039）。`core.autocrlf=true` の機械でこの宣言が無いと作業ツリーが全行 CRLF に展開され、自分のソースを読む走査テストが LF 前提のパターンに当たらなくなる——CI（LF）は緑のまま**開発機だけが赤くなる**形。新しい worktree はチェックアウト時点で LF になるが、**宣言より前に作った checkout は書き直されない**ので、clean なツリーで次を 1 回流して再展開する（`git checkout -- .` では内容が一致していると見なされて書き直されない）。

  ```powershell
  git rm -r --cached -q . ; git checkout HEAD -- .
  ```

### 2.1 記録の言語

コミットメッセージ・PR（タイトル・本文・レビューコメントと返信）・Issue（タイトル・本文・コメント）は**英語で書く**（#2597。範囲と経緯は [英語化の方針](english_policy.md) §1・§3.4）。

- 訳語は [用語集](../glossary.md) に従い、画面の文言は英語カタログの表記で引く（*View > Folder Bar*。方針 §4.4）。日本語をそのまま書いてよいのは、日本語であること自体が対象の場合だけ——ja カタログの値、日本語のテストデータ、ログの引用。
- #2597 より前の日本語のコミット・PR・Issue は直さない（方針 §3.2）。それらを `#1234` で参照するのは構わないが、参照先を開かなくても分かるように、決まったこと・起きたことを英語で本文に書く。

### 2.2 コミットメッセージ

```text
<type>(#<issue>): <summary>

<body: why the change is needed and what it decides, wrapped at 72 columns>

Co-Authored-By: ...
```

- **件名**: `<type>(#<issue>): <summary>`。Issue を伴わない変更だけ `<type>: <summary>`。`<summary>` は命令形・小文字始まり・末尾にピリオドを付けない（例: `fix(#1164): reject a copy to a cloud root picked in the tree before queuing`）。
- **`<type>`** は次のどれか 1 つ。

  | type | 使うとき |
  | --- | --- |
  | `feat` | 機能の追加・既存機能の拡張 |
  | `fix` | 不具合の修正 |
  | `docs` | 文書だけの変更 |
  | `perf` | 振る舞いを変えない性能の改善 |
  | `refactor` | 振る舞いも性能も変えない構造の変更 |
  | `test` | テストだけの変更 |
  | `build` | ビルド・依存・パッケージング・CI |
  | `chore` | 上のどれにも入らない保守 |

- **本文**: 何を変えたかは diff で読めるので、**なぜ**そうしたか・何を決めたかを書く。件名だけで足りるなら省いてよい。
- トレーラー（`Co-Authored-By:` など）は本文の後に空行を挟んで置く。

### 2.3 Pull Request

- **タイトル**: [2.2](#22-コミットメッセージ) の件名と同じ書式で書く。`main` へは squash merge で入る。リポジトリの設定（`squash_merge_commit_title = COMMIT_OR_PR_TITLE`・`squash_merge_commit_message = COMMIT_MESSAGES`）により、`main` に残るコミットの件名は PR タイトル、**コミットが 1 本だけの PR ではそのコミットの件名**になり、本文は PR 本文ではなく**各コミットのメッセージを連結したもの**になる（どちらも GitHub が件名の末尾に ` (#<PR 番号>)` を足す）。PR タイトルだけを直しても `main` の記録は直らないので、ブランチ上のコミットも 2.2 に従って書く。
- **本文**: [`.github/pull_request_template.md`](../../../.github/pull_request_template.md) の節（Summary / Related issue / Tests / Checklist）に沿って書く。PR で片付く Issue は `Closes #<issue>`、関係するだけの Issue（親 Issue を含む）は `Refs #<issue>` で書く。
- **レビュー**: 指摘も返信も英語。

### 2.4 Issue

- **タイトル**: 何を変えるかを 1 行で。不具合なら、原因の推測ではなく見えている症状を書く。
- **本文**: 背景・作業・完了条件を書く。Web から起票するときは [`.github/ISSUE_TEMPLATE/`](../../../.github/ISSUE_TEMPLATE/) のテンプレートを使う。`gh issue create --body` はテンプレートを通らないが、同じく英語で書く。
- **ラベル**: 当てはまる `type:*`（`feature` / `bug` / `test` / `refactor` / `research`）を 1 つ付け、関係する機能があれば `feature:*` を足す。文書だけの Issue には `documentation` を付ける。

---

## 3. CI ワークフロー

品質確認は 2 段構えで行う。

- **変更ごと**: `cargo check` を実行し、コンパイルが壊れていないことを確認する。
- **PR を出す前**: 以下を順番に実行し、すべてパスさせる。

```powershell
cargo fmt           # フォーマット
cargo check         # コンパイル確認
cargo clippy --all-targets -- -D warnings  # リント（テストコードも含め、警告をエラーとして扱う）
cargo test          # テスト実行
```

同じ 4 点は GitHub Actions（[`.github/workflows/ci.yml`](../../../.github/workflows/ci.yml)）でも `windows-latest` 上で実行される（ただし CI 側の `fmt` は整形せず検査するだけの `cargo fmt -- --check`）。ローカルで通してから push することで、PR 上での失敗を減らせる。

---

## 4. テスト戦略

| 層             | テスト種別     | 備考                                              |
| -------------- | -------------- | ------------------------------------------------- |
| Domain         | ユニットテスト | `cargo test` で実行、モック不要                   |
| Application    | ユニットテスト | `MockFileSystem` を使用                           |
| Infrastructure | 統合テスト     | `tempfile` クレートを使用した実ファイル操作テスト |
| Presentation   | ユニットテスト＋手動確認 | 状態遷移・コマンド処理・描画計算などは `#[test]` で縛る。実ウィンドウでの見た目や操作感は手動確認 |

### テスト関連ファイル

| ファイル                                       | 内容                                      |
| ---------------------------------------------- | ----------------------------------------- |
| `src/tests/mocks.rs` (`src/tests/mocks/`)      | テスト用モック定義（`MockFileSystem`・`MockArchiveProvider` 等） |
| `src/application/job_manager_test.rs`          | `JobManager` のユニットテスト             |
| `src/presentation/command_handler/tests.rs`    | コマンドハンドラーのテスト                  |
| `src/infrastructure/local_filesystem/tests.rs` | ローカル FS の統合テスト                  |
| `tests/window_state_test.rs`                   | ウィンドウ状態のテスト                    |
| `src/tests/modal_pump.rs`                      | モーダルダイアログの投函→配送をウィンドウ無しで回す補助（#1942） |

CI は **`windows-latest` のみ**で実行される。Win32 API に依存するテストは他プラットフォームではコンパイルすら通らないため、この制約は意図的なものである。テスト種別の選び方・`MockFileSystem` の使い方・CI 制約の詳細は [テスト戦略ガイド](testing_strategy.md) を参照。

---

## 5. 関連ドキュメント

| ドキュメント | 内容 |
| --- | --- |
| [アーキテクチャ](../architecture.md) | 4層の責務・モジュール一覧・非同期ファイル操作のフロー（`JobManager` のレーンと `WM_APP_DISPATCH`） |
| [非同期メッセージフロー](../architecture/async_message_flow.md) | `AppMessage` の搬送規約 |
| [エラーハンドリング](../architecture/error_handling.md) | `AppError` の定義と伝播パターン |
| [テスト戦略ガイド](testing_strategy.md) | テスト種別の使い分けと CI 制約 |
| [アーカイブプロバイダー](archive_providers.md) | 対応形式一覧と新形式の追加手順（`ArchiveProvider` / `ArchiveSchemeProvider`） |
| [ファイルシステム要件](filesystem_requirements.md) | 新しいファイルシステムを追加するときの基盤選択と最低要件 |
| [設定スキーマの移行](config_migration.md) | `config.toml` のバージョニングと移行 |
| [キーバインド実装ガイド](keybindings_guide.md) | 束縛テーブル `BINDINGS` とキー追加手順 |
