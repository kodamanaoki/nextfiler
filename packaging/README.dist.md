# NextFiler

Windows 向けの、キーボード操作を主軸としたファイルマネージャーです。

## すぐ使う

1. この zip の中身を、書き込みできるフォルダーへそのまま展開します。
2. `nextfiler.exe` をダブルクリックします。インストール作業は要りません。

設定は `nextfiler.exe` と同じフォルダーの `config.toml` に保存されます（初回起動時に
アプリが作ります）。`C:\Program Files` の下など書き込みが制限される場所へ置くと、
ウィンドウの位置や表示設定が保存されません。

## 同梱物

| ファイル | 内容 |
| --- | --- |
| `nextfiler.exe` | 本体 |
| `config.toml.example` | 設定ファイルの見本。設定できる項目がコメント付きで並んでいます |
| `docs\README.md` | 使い方の入口。インストール・ショートカット・設定・クラウド接続・困ったときは |
| `LICENSE` | 本体のライセンス（MIT） |
| `THIRD-PARTY-NOTICES.md` | 同梱するサードパーティー製ライブラリーのうち、独自の条項を持つものの告知 |
| `THIRD-PARTY-LICENSES.md` | 同上、クレートごとの著作権表示と許諾条項の一覧 |

設定を手で書くときは、`config.toml.example` を `config.toml` という名前でコピーし、
変えたい項目だけを残してください。すべての項目を書く必要はありません。

## 困ったときは

`docs\troubleshooting.md` に、よくある問題と対処があります。キー割り当ての一覧は
アプリの `F1` でも開けます（`Esc` で閉じます）。

最新版とソースコードは https://github.com/kodamanaoki/nextfiler にあります。
