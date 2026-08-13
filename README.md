# Nextfiler

Windows向けのモダンで高速な、キーボード操作を主軸としたファイルマネージャです。

## 概要

Nextfilerは、キーボードによる効率的な操作と、モダンなユーザーインターフェースを両立させることを目指して開発されています。Rustと言語の持つ安全性を活かし、Win32 APIを直接利用することで、軽量かつレスポンスの良い動作を実現しています。

## 主な機能

- **キーボード主軸の操作**: 矢印キーやショートカットキーのみでほぼ全ての操作が完結します。
- **タブブラウジング**: 複数のフォルダをタブで管理し、素早く切り替えることができます。
- **2画面分割**: 左右にペインを配置し、ファイル間の比較や移動・コピーを直感的に行えます。
- **非同期ファイル操作**: コピー、移動、削除などの時間のかかる操作はバックグラウンドで実行され、操作中にUIがフリーズすることはありません。
- **多言語対応 (i18n)**: 日本語と英語に対応しています。

## 技術スタック

- **言語**: Rust
- **UI フレームワーク**: Win32 API (via `windows` crate)
- **アーキテクチャ**: クリーンアーキテクチャ
- **非同期基盤**: Tokio

## システム要件

- **OS**: Windows 10 / 11

## ビルドと実行

Rustのツールチェーン（cargo）がインストールされている必要があります。

### 開発モードでの実行

```powershell
cargo run
```

### ビルド

```powershell
cargo build --release
```

## 設定（config.toml）

ウィンドウ位置や表示設定はアプリが自動で保存しますが、クラウドストレージ
（SharePoint / OneDrive / Google Drive / Dropbox）を使う場合は OAuth クライアント情報の
登録が必要です。リポジトリにはプレースホルダのみの [`config.toml.example`](config.toml.example)
を同梱しています。これを `config.toml` にコピーし、`nextfiler.exe` と同じディレクトリに置いてください。

```powershell
Copy-Item config.toml.example config.toml
```

実際の `config.toml` は `.gitignore` 済みでコミットされません。各サービスの認証情報の
取得・登録手順は [設定・構成 仕様の「認証情報の登録」](docs/dev/specs/operations/configuration.md#6-認証情報の登録初期セットアップ)
を参照してください。

## プロジェクト構成

- `src/domain`: ビジネスロジックとドメインモデル
- `src/application`: ユースケース（ファイル操作、履歴管理など）
- `src/presentation`: Windows APIを使用したUI実装
- `src/infrastructure`: ファイルシステムアクセスや設定保存の具象実装
- `assets/i18n`: 翻訳リソース (Fluent)

## ライセンス

[Your License]
