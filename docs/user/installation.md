# インストールと起動

NextFiler はインストーラーを持ちません。実行ファイルを 1 つ置くだけで動きます。

## システム要件

| 項目 | 内容 |
| --- | --- |
| OS | Windows 10 / Windows 11 |
| インストール作業 | 不要（実行ファイルを置くだけ） |
| 追加のランタイム | Microsoft Visual C++ 再頒布可能パッケージ（x64）。多くの環境では導入済みです |

起動時に `VCRUNTIME140.dll` が見つからないと表示されたときは、Microsoft の配布ページ
（<https://aka.ms/vs/17/release/vc_redist.x64.exe>）から入れてください。

## 入手する

[Releases ページ](https://github.com/kodamanaoki/nextfiler/releases) から、最新版の
`nextfiler-<バージョン>-x64.zip` をダウンロードします。

zip には次のものが入っています。

| ファイル | 内容 |
| --- | --- |
| `nextfiler.exe` | 本体 |
| `README.md` | 展開したあと最初に読むもの |
| `config.toml.example` | 設定ファイルの見本 |
| `docs\` | このガイド一式 |
| `LICENSE` / `THIRD-PARTY-NOTICES.md` / `THIRD-PARTY-LICENSES.md` | ライセンスと、同梱している他社製ソフトウェアの告知 |

すでに使っていて実行ファイルだけを差し替えたい場合のために、`nextfiler.exe` 単体も
同じページに置いてあります。

## 置き場所を決める

zip の中身を、好きなフォルダーへそのまま展開します。ただし、**書き込みできるフォルダーを
選んでください。**

NextFiler は設定を、実行ファイルと**同じフォルダー**の `config.toml` に保存します。
`C:\Program Files` の下など書き込みが制限される場所に置くと、ウィンドウの位置や表示設定が
保存されません。

置き場所の例:

```text
C:\Users\<ユーザー名>\Tools\nextfiler\
    nextfiler.exe
    config.toml.example  ← 設定を手で書くときの見本
    config.toml          ← 初回起動後にアプリが作ります
    docs\                ← このガイド一式
```

USB メモリーなど持ち運べるドライブに置いても動きます。設定も同じフォルダーに残るので、
そのまま別の PC へ持って行けます。ただし**クラウドやネットワークの接続に関するものだけは
PC 側に残ります**（下記）。持ち運んだ先では接続先の登録とログインをやり直すことになります。

## 起動する

`nextfiler.exe` をダブルクリックします。初回起動時に設定ファイルが自動で作られます。

はじめて起動したときは、Windows の SmartScreen が警告を出すことがあります。
発行元の情報を確認したうえで実行してください。

## 設定ファイルと、その隣にできるファイル

すべて実行ファイルと同じフォルダーに、アプリが作ります。

| ファイル | 内容 |
| --- | --- |
| `config.toml` | 設定。アプリが読み書きします。手で編集することもできます |
| `config.toml.bak` | その起動で最初に保存する直前の内容（＝起動前の内容）を 1 世代だけ残したもの |
| `config.toml.invalid` | 設定ファイルが読めなかったとき、その原本を退避したもの |
| `tags.toml` | ファイルに付けたタグ |
| `tab_sets.toml` | 保存したタブセット |
| `folder_sizes.toml` | フォルダーの大きさのキャッシュ |
| `operation_log.jsonl` | 操作ログ。操作したファイルのフルパスが**平文**で残ります |
| `virtual-trash\` | 仮想ごみ箱の退避フォルダー。削除した項目の中身が入るので、容量を食うことがあります |

設定を手で書くときの見本として、zip に `config.toml.example` を同梱しています。主な
項目がコメント付きで並んでいるので、`config.toml` という名前でコピーし、変えたい項目だけを
残してください（すべての項目を書く必要はありません）。同じものは
[リポジトリ](https://github.com/kodamanaoki/nextfiler/blob/main/config.toml.example)
にもあります。

`config.toml.bak` と `config.toml.invalid` はアプリが読み込むことはありません。設定を
失ったときに手で `config.toml` へ戻すためのものです。詳しくは
[困ったときは](troubleshooting.md#設定を失ってしまった) を参照してください。

### PC 側（`%APPDATA%\nextfiler\`）に保存されるもの

クラウドストレージやネットワークの共有につなぐと、次のものが**実行ファイルのフォルダーでは
なく PC 側**に保存されます。

| 内容 | 対象 |
| --- | --- |
| 接続先の登録（サーバー名・ユーザー名・ポートなど） | SMB / SFTP / FTP / WebDAV / S3 / Seafile / MEGA |
| パスワード・鍵などの資格情報 | 上記のうち保存を選んだもの |
| ログイン情報（アクセストークン） | SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud |
| 初回接続時に受け入れたサーバーの身元の記録 | SFTP のホスト鍵、FTPS / WebDAV (HTTPS) の証明書 |

資格情報とログイン情報は **Windows のログインアカウントに紐づけて暗号化**されるため、
他のユーザーや他の PC へファイルをコピーしても復号できません。

## クラウドストレージを使う場合

SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud を使うには、サービスごとの準備が必要です。
[クラウドストレージの設定](cloud-setup.md) を参照してください。

ネットワーク共有（SMB / SFTP / FTP / WebDAV / S3 / Seafile / MEGA）は事前の準備なしに、アプリ内の接続管理から
追加できます。

## 更新の確認

NextFiler は起動時に最新版が出ていないかを確認し、新しい版があればお知らせを表示します。

- 確認するのは公開されているリリース情報だけで、利用者を識別する情報は送信しません。
- 前回の確認から 24 時間経つまでは問い合わせません。
- お知らせをクリックするとリリースページが既定のブラウザーで開きます。
  **ダウンロードや自動更新は行いません。** 新しい `nextfiler.exe` に置き換える作業は手動です。
- オフラインなどで確認に失敗しても、警告は出ず起動も遅くなりません。

確認をやめたい場合は、`config.toml` に次を書きます。通信そのものを行わなくなります。

```toml
[update_check]
enabled = false
```

## 新しい版へ入れ替える

NextFiler を終了してから、`nextfiler.exe` を新しいものへ上書きします。`config.toml` は
そのままにしておけば、設定を引き継げます。

Releases ページには zip と `nextfiler.exe` 単体の両方があります。実行ファイルだけを
差し替えるなら単体のほうが手軽です。zip から入れ替えるときは、`config.toml` を
上書きしないよう気をつけてください（zip に `config.toml` は入っていないので、中身を
そのまま展開しても消えることはありません）。

## アンインストール

1. 設定ダイアログの「全般 › 起動」で「Windows へのサインイン時に NextFiler を起動する」を
   オンにしていた場合は、オフにして「OK」を押します。
2. NextFiler を終了します。
3. `nextfiler.exe` を置いたフォルダーごと削除します（設定ファイル・タグ・タブセット・操作ログ・
   仮想ごみ箱の退避フォルダーも一緒に消えます。退避中の項目を戻したいときは、先に取り出して
   ください）。
4. `%APPDATA%\nextfiler\` フォルダーを削除します。クラウドやネットワークにつないだことが
   あれば、[前述のもの](#pc-側appdatanextfilerに保存されるもの)がここに残っています。

レジストリは、サインイン時の起動をオンにした場合だけ使います（
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` に値 `NextFiler` を書きます）。手順 1 で
オフにしておけば、他に消すものはありません。
