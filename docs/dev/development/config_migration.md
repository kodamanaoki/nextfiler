# Config Migration — 設定スキーマのバージョニングと移行ガイド

## 背景

設定ファイル（TOML）は従来、`AppConfig` 構造体へそのままデシリアライズしていた。
このやり方ではフィールド追加（`Option<T>` / `#[serde(default)]`）はしのげるが、
**キー名変更・型変更・フィールド廃止**といった破壊的変更を行うと、
ユーザーが既に持っている古い設定ファイルがパース不能になり、設定が失われる。

これを防ぐため、設定ファイルにスキーマバージョン番号を持たせ、読み込み時に
古いバージョンの生の TOML 値を現行スキーマの形へ段階的に変換してから
`AppConfig` へデシリアライズする仕組みを導入した（Dolphin の `.kcfg` + `.upd` に相当）。

逆に、**読みを緩めるだけの変更に migration は要らない**。必須フィールドへの
`#[serde(default)]` 付与（#1289）はキー名も型も変えず、既に書かれている値の読み方も
変えない（欠けていたキーが失敗ではなく既定になるだけ）ので、バージョンは据え置く。
バージョンを上げるかどうかは「既存ファイルの解釈が変わるか」で判断する。

## アーキテクチャ概要

```text
config(v0) ──[migrate v0→v1]──[migrate v1→v2]──► AppConfig(現行)
```

### レイヤー構成

```text
Domain
  CURRENT_CONFIG_VERSION (const)   src/domain/config.rs
  AppConfig.version: u32           （#[serde(default)] で欠如時 0）

Infrastructure
  Migration (struct)               src/infrastructure/config_migration.rs
  MIGRATIONS (&[Migration])
  migrate() / read_version()
  ConfigRepository                 src/infrastructure/config_repository.rs
    └── load: 生 TOML → version 先読み → migrate → AppConfig
    └── save: 常に CURRENT_CONFIG_VERSION を書き込む
```

### データフロー（読み込み）

`ConfigRepository::load` の手順:

1. ファイルをまず `toml::Value`（動的ツリー）として読み込む。
2. `read_version` でトップレベルの `version` を取得する（欠如・非整数なら `0` = v0）。
3. `migrate(&mut value, from)` で `from` から `CURRENT_CONFIG_VERSION` まで、
   該当する `Migration` を順に適用する。最後に `version` を現行値へ更新する。
4. 変換後の `toml::Value` を `AppConfig` へデシリアライズする。

いずれかの段階で失敗した場合は、起動を妨げないようデフォルト値で続行し warn ログを残す
（`ConfigRepository::load` のエラーハンドリング方針）。失敗は `load_reporting` が
`ConfigLoadFailure` として返し、起動時にトーストで通知する。読めなかった原本は
`preserve_if_unreadable` が `.invalid` へ退避し（退避できなければ以降の `save` を止める
`save_blocked`）、上書き保存の前には直前の内容を `.bak` に 1 世代だけ残す（#1290 / #1446）。
詳細は [設定・構成](../specs/operations/configuration.md#全体フォールバックの通知と原本の退避1290) を参照。

### バージョンの扱い

| ケース | 挙動 |
|--------|------|
| `version` フィールドなし | v0 とみなし、v0→現行の migration を適用 |
| `version` = 現行 | migration なし。`version` のみ確定 |
| `version` < 現行 | 該当する migration を順に適用して現行へ |
| `version` > 現行（未来） | 変換せずそのまま。新フィールドは `Option`/`default` で吸収される前提でデシリアライズを試みる |

### 現行の `MIGRATIONS`

| ステップ | 内容 |
|----------|------|
| v0→v1 | no-op。v1 は version 導入前（v0）と構造的に互換だが、チェーンを途切れさせないため明示する |
| v1→v2 | 空ユーザー SFTP の正規 URL から `@` を落とす（#1232）。`folder_views` のキー・`registered_folders[].path`・`history.input_history` / `history.history` を `sftp://@host:port/path` → `sftp://host:port/path` へ書き換える |

v1→v2 はスキーマ（キー名・型）ではなく**値の表記**を変える migration である。
`VirtualPath::to_canonical_url()` は正規 URL を返すだけでなく、`folder_views` の
キー・登録フォルダーのトグル判定・入力履歴の重複排除のように**文字列の等値比較**に
使われるため、生成側の表記を変えたら永続データ側も揃えないと既存の設定が孤立する
（履歴の場合は孤立ではなく、同じ場所が新旧 2 表記で二重に積まれる）。
version を上げた後は同じステップを再適用できないので、**表記を変えたときに
等値比較しているすべての永続データを洗い出す**こと。
`pinned_folders` は `PinnedFolderManager::load_state` が読み込み時に
`from_string().to_canonical_url()` で正規化するため対象外（詳細は
`strip_empty_sftp_user_from_keys` の doc コメント）。

### なぜ `toml::Value` を変換対象にするか

各 `Migration` は型付き構造体ではなく生の `toml::Value` を直接書き換える。
これにより、キー名変更や廃止フィールドの統合といった、型付き構造体では
表現しづらい変換も柔軟に記述できる。バージョンごとに構造体全体を複製し続ける
必要がなく、ボイラープレートを抑えられる。

---

## 新しい migration を追加する手順

例として「`theme.font_size` を整数（`i32`）から浮動小数（`f64`）へ型変更する」
破壊的変更を v2→v3 の migration で吸収する場合を示す（現行は v2）。

### 1. 現行スキーマを変更する

`src/domain/config.rs` の `AppConfig`（および関連構造体）を新しい形に変更する。

```rust
pub struct ThemeConfig {
    pub mode: String,
    pub font_family: Option<String>,
    pub font_size: Option<f64>,  // i32 → f64 へ変更
}
```

### 2. `CURRENT_CONFIG_VERSION` をインクリメントする

`src/domain/config.rs`:

```rust
pub const CURRENT_CONFIG_VERSION: u32 = 3;  // 2 → 3
```

### 3. `MIGRATIONS` に変換ステップを追加する

`src/infrastructure/config_migration.rs` の `MIGRATIONS` へ、既存エントリの
**末尾に続けて** `from`/`to` が連続するように `Migration` を追加する。`apply` は
生の `toml::Value` を旧スキーマ（v2）から新スキーマ（v3）の形へ書き換える。

> **重要**: `MIGRATIONS` は 0 から `CURRENT_CONFIG_VERSION` まで `from`/`to` が
> 1 ずつ連続していなければならない（`migrate` が 1 段ずつ進めるため。途中を
> 省略すると以降の migration がスキップされる）。連続性は
> `test_migrations_chain_is_contiguous` が保証する。

```rust
pub const MIGRATIONS: &[Migration] = &[
    // v0→v1: version 導入前と互換のため no-op（チェーンを途切れさせない）
    Migration {
        from: 0,
        to: 1,
        apply: |_value| {},
    },
    // v1→v2: 空ユーザー SFTP の正規 URL から `@` を落とす（#1232）
    Migration {
        from: 1,
        to: 2,
        apply: strip_empty_sftp_user_from_keys,
    },
    // v2→v3: theme.font_size を整数から浮動小数へ
    Migration {
        from: 2,
        to: 3,
        apply: |value| {
            if let Some(font_size) = value
                .get_mut("theme")
                .and_then(|t| t.as_table_mut())
                .and_then(|t| t.get_mut("font_size"))
            {
                if let Some(n) = font_size.as_integer() {
                    *font_size = toml::Value::Float(n as f64);
                }
            }
        },
    },
];
```

> **注意**: `MIGRATIONS` はバージョン連続（`from` が直前の `to` と一致）を前提とする。
> v0→v1 は実質的な変換が不要（ノーオペ）だが、チェーンを途切れさせないため
> `apply: |_value| {}` の no-op エントリとして明示している。

### 4. 旧バージョン固定 TOML の回帰テストを追加する

破壊的変更のたびに、その旧バージョンの**固定文字列**を読み込んで設定値が
保持されることを検証するテストを追加する。このテストのサンプル文字列は
将来も変更しないこと（旧ファイルが読めなくなる退行を検出する役目を持つ）。

`src/infrastructure/config_repository.rs` の `#[cfg(test)]` ブロックを参照
（`test_load_v0_config_without_version_field` / `test_load_v1_config_with_empty_user_sftp_keys`
が v0 / v1 の回帰テストの雛形）。

`AppConfig` はコンテナ属性 `#[serde(default)]` を持つ（`src/domain/config.rs`、#1289）ので、
`[window]` が無い固定 TOML でも `window` だけが既定になり、読み込み自体は失敗しない。
全体が既定へ落ちるのは TOML として壊れているときと、型が合わないフィールドがあるとき
（`ConfigLoadFailure::Parse` / `Deserialize`）。固定 TOML に型の合わない値を書くと、
**テストが移行結果ではなく既定値を見る**ので、検証対象のフィールドが期待どおりの値で
読めていることを必ず assert すること。

```rust
#[test]
fn test_load_v2_config_with_integer_font_size() {
    let (_temp_file, repo) = setup_temp_config();
    // v2 形式（font_size が整数）の固定設定ファイル。
    let v2_toml = "\
version = 2

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true

[theme]
mode = \"dark\"
font_size = 14
";
    fs::write(_temp_file.path(), v2_toml).expect("書き込み失敗");

    let config = repo.load();
    let theme = config.theme.expect("theme should be present");
    assert_eq!(theme.font_size, Some(14.0));  // f64 へ変換されている
    assert_eq!(config.version, crate::domain::config::CURRENT_CONFIG_VERSION);
}
```

### 5. 動作確認

```bash
cargo check
cargo test config        # config 関連テストのみ実行
cargo clippy --all-targets -- -D warnings
```

---

## TOML レイアウト上の注意

- トップレベルのスカラー値（`version`、`language` など）は、テーブル（`[window]` 等）
  より**前**に置かなければならない。TOML ではテーブル見出し以降の key-value は
  そのテーブルに属するため、テーブルの後ろに書いたスカラーは意図しない位置に入る。
- `version` は `AppConfig` の先頭フィールドかつスカラーであり、`save` 時は
  `toml::to_string` の出力でファイル冒頭に `version = N` として書き込まれる。

## テスト戦略

- **migration 基盤の単体テスト**: `src/infrastructure/config_migration.rs` の
  `#[cfg(test)]` ブロック。`migrate` のバージョン引き上げ・未来バージョン据え置き・
  `read_version` の欠如/存在を検証する。
- **回帰テスト（必須）**: `src/infrastructure/config_repository.rs` に、各旧バージョンの
  固定 TOML が現行コードで読めることを検証するテストを置く。破壊的変更のたびに追加する。

CI は `windows-latest` で動作する。
