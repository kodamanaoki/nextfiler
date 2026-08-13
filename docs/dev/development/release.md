# リリース手順書

NextFiler のリリースフローを記述したドキュメントです。

---

## 1. バージョン番号の管理方針

バージョン番号は [Cargo.toml](../../../Cargo.toml) の `version` フィールドで一元管理します。

```toml
[package]
version = "1.2.3"
```

バージョン番号は [Semantic Versioning](https://semver.org/lang/ja/) に従います。

| 種別 | 変更内容 | 例 |
|------|----------|----|
| MAJOR | 破壊的変更・互換性のない API 変更 | `1.0.0` → `2.0.0` |
| MINOR | 後方互換のある機能追加 | `1.0.0` → `1.1.0` |
| PATCH | 後方互換のあるバグ修正 | `1.0.0` → `1.0.1` |

> **更新チェックとの関係（#803）**
> 公開したリリースは、利用者のアプリが起動時に
> `https://api.github.com/repos/kodamanaoki/nextfiler/releases/latest` を見て検知し、
> 新版ならトーストでリリースページへ誘導します。判定は `Cargo.toml` の `version` と
> リリースタグの `major.minor.patch` 比較です。したがって:
>
> - タグは `v1.2.3` 形式にし、`Cargo.toml` の `version` と一致させること
>   （不一致だと自分自身を新版として通知しかねません）。
> - **`MAJOR.MINOR.PATCH` の 3 要素がそろっていないタグ（`v1` / `v1.2`）は通知されません。**
>   欠けた要素を 0 とみなして通知すると、タグ付けミスのたびに利用者を誤ったリリースへ
>   誘導してしまうため、比較側で拒否しています。
> - **プレリリースタグ（`v1.2.3-rc.1` のように `-` を含むもの）は通知されません**。
>   `/releases/latest` が prerelease を返さないことに加え、比較側でも弾いています。
> - draft のままでは通知されません（公開して初めて `/releases/latest` に載ります）。
>
> 通信先・タイミング・オプトアウト設定は
> [設定・構成 詳細仕様 1.4](../specs/operations/configuration.md#14-更新チェックupdate_check) を参照。

---

## 2. 通常リリース手順

### ステップ 1: 事前確認

リリース前に `main` ブランチの CI がすべてパスしていることを確認します。

```
https://github.com/kodamanaoki/nextfiler/actions
```

### ステップ 2: `Cargo.toml` のバージョン更新

`main` ブランチに対して PR を作成し、`Cargo.toml` のバージョンを更新します。

```toml
# 変更前
version = "0.1.0"

# 変更後（例: マイナーリリース）
version = "0.2.0"
```

> **注意:** `Cargo.toml` を変更すると `Cargo.lock` も自動更新されます。両ファイルをコミットに含めてください。

### ステップ 3: CHANGELOG の更新

`CHANGELOG.md`（存在する場合）に今回のリリース内容を追記します。記載項目の目安:

- 追加した機能
- 修正したバグ
- 破壊的変更（MAJOR バージョンアップ時）

### ステップ 4: `main` へのマージ

バージョン更新 PR をレビュー後に `main` ブランチへマージします。

### ステップ 5: タグの作成・プッシュ

`main` ブランチがリリース対象のコミットにいる状態で、`v` プレフィックス付きのタグを作成してプッシュします。

```bash
git checkout main
git pull
git tag v0.2.0
git push origin v0.2.0
```

タグのプッシュが GitHub Actions のリリースワークフローを自動的にトリガーします。

---

## 3. GitHub Actions リリースビルドのフロー

`v*` 形式のタグがプッシュされると [.github/workflows/release.yml](../../../.github/workflows/release.yml) が起動します。

```
タグプッシュ (v*)
    ↓
[release.yml]
    ↓
windows-latest ランナーで cargo build --release 実行
    ↓
target/release/nextfiler.exe を生成
    ↓
GitHub Releases にリリースドラフトを作成し nextfiler.exe をアセットとして添付
```

ビルドの進捗・結果は Actions タブで確認できます。

---

## 4. `nextfiler.exe` 成果物の確認方法

### GitHub Releases から確認する

1. リポジトリの **Releases** ページを開く
2. 対象バージョンのリリースを選択
3. **Assets** セクションに `nextfiler.exe` が表示されていることを確認
4. ダウンロードして動作確認を行う

### Actions のアーティファクトから確認する

リリースワークフロー実行中・実行後に Actions タブから該当ワークフローを開き、**Artifacts** セクションで中間成果物を確認することもできます。

---

## 5. ホットフィックスのリリース手順

本番バグを緊急修正する場合は以下の手順で行います。

### ステップ 1: ホットフィックスブランチの作成

```bash
git checkout main
git pull
git checkout -b hotfix/v0.2.1
```

### ステップ 2: バグ修正とバージョン更新

バグを修正し、`Cargo.toml` の PATCH バージョンをインクリメントします。

```toml
# 変更前
version = "0.2.0"

# 変更後
version = "0.2.1"
```

### ステップ 3: CI の確認

```bash
cargo fmt
cargo check
cargo clippy --all-targets -- -D warnings
cargo test --verbose
```

### ステップ 4: `main` へのマージ

PR を作成し、レビュー後に `main` へマージします。

### ステップ 5: タグのプッシュ

```bash
git checkout main
git pull
git tag v0.2.1
git push origin v0.2.1
```

通常リリースと同様に GitHub Actions が自動起動し、`nextfiler.exe` が Releases に公開されます。

---

## 6. 手動リリース手順（GitHub Actions が使用できない場合）

GitHub Actions の使用制限などで自動ビルドが失敗した場合は、以下の手順でローカルからリリースします。

> **前提:** `gh` CLI がインストール済みで `gh auth login` 認証が完了していること。

### ステップ 1: ローカルでリリースビルドを実行

Windows 環境（PowerShell）でビルドします。

```powershell
cargo build --release
```

成功すると `target\release\nextfiler.exe` が生成されます。

### ステップ 2: タグが存在しない場合は作成

```bash
git checkout main
git pull
git tag v0.2.0
git push origin v0.2.0
```

タグがすでにプッシュ済みの場合（Actions が途中失敗した場合など）はこのステップを省略します。

### ステップ 3: GitHub Release を作成して exe をアップロード

```bash
gh release create v0.2.0 \
  target/release/nextfiler.exe \
  --title "v0.2.0" \
  --notes "リリースノートをここに記載"
```

リリースがすでに作成済みで exe のアップロードだけ必要な場合は `upload-files` を使います。

```bash
gh release upload v0.2.0 target/release/nextfiler.exe
```

### ステップ 4: 成果物の確認

```bash
gh release view v0.2.0
```

`nextfiler.exe` が Assets に表示されていれば完了です。

---

## 7. リリースチェックリスト

```
[ ] main ブランチの CI がすべてパスしている
[ ] Cargo.toml のバージョンが正しく更新されている
[ ] Cargo.lock が Cargo.toml の変更に合わせて更新されている
[ ] CHANGELOG に今回の変更内容が記載されている
[ ] バージョン更新 PR が main にマージされている
[ ] タグが v<バージョン番号> 形式で作成・プッシュされている
[ ] GitHub Actions の release.yml が正常完了している
[ ] GitHub Releases に nextfiler.exe が添付されている
[ ] ダウンロードした nextfiler.exe で動作確認が完了している
```
