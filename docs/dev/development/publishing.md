# 公開前チェックリスト

このリポジトリーを公開するにあたって確認した項目と、**あえてそうしないと決めたこと**の
根拠をまとめる（#1509 / #1511）。公開後も、依存を足したときやリリースを切るときに
ここへ戻ってくる。

---

## 公開前に確認する項目

| 観点 | 確認すること | 機械で押さえているか |
| --- | --- | --- |
| 資格情報 | API キー・トークン・パスワードがツリーと履歴に無い | [gitleaks](#機械スキャンgitleaks) |
| 個人パス | 開発機の Windows ユーザー名・NAS のホスト名が無い | `tests/publishing_test.rs` |
| アカウント名 | 実在の検証用テナント・個人アカウントが無い | `tests/publishing_test.rs` |
| ライセンス | `Cargo.toml` / `LICENSE` / `README.md` が揃っている | `tests/publishing_test.rs` |
| 同梱物 | 独自条項を持つ依存の告知が [THIRD-PARTY-NOTICES.md](../../../THIRD-PARTY-NOTICES.md) にある | ✕（依存を足したら手で確かめる） |
| 同梱物 | クレートごとの著作権表示がリリース zip に入る | `tests/third_party_licenses_test.rs` |
| 配布物 | zip に開発者向けドキュメントが混ざらない | `tests/release_package_test.rs` と梱包時の列挙 |
| 設定ファイル | 実データの `config.toml` が追跡されていない（`.gitignore` 済み） | ✕ |

**「Issue が挙げた箇所を直せば終わり」ではない。** #1511 の起票時点で個人を指す値は 20 か所
あったが、Issue 本文が列挙していたのは 11 か所だった。残りは同じ値が別のファイルへ写って
いたもので、目視で数え直す限り同じ取りこぼしが起きる。だから値のほうを検査に持たせている。

## 公開に切り替えた直後にやること

| 観点 | やること | 機械で押さえているか |
| --- | --- | --- |
| 報告窓口 | リポジトリーの Settings › Code security で「Private vulnerability reporting」を有効にする。[SECURITY.md](../../../SECURITY.md) が案内する報告経路で、無効のままだと Security タブに報告ボタンが出ない（非公開リポジトリーでは有効にできない） | ✕（手で） |

---

## 履歴を書き換えないと決めた根拠

**過去のコミット履歴は書き換えない**（2026-08-11 決定）。

- 決定時点の全 1,139 コミットを走査して、API キー・トークン・実資格情報は検出されなかった。
  `AKIA…` は AWS が公式ドキュメントで使うサンプル値（`AKIAEXAMPLE` /
  `AKIAIOSFODNN7EXAMPLE`）で、実データの `config.toml` は一度も追跡されていない。
  2026-08-23 に [gitleaks](#機械スキャンgitleaks) で機械的に裏取りし、同じ結論になった。
- 残る論点は個人メールアドレス（author）とローカルパスだけだった。
- 書き換えれば全コミットの SHA が変わり、既存の PR / Issue に残るコミット参照がすべて
  切れる。**得られるものに対して壊すものが大きい。**

---

## 残すと判断したもの

| 残すもの | 理由 |
| --- | --- |
| `kodamanaoki/nextfiler` | 更新チェック（#803）の通信先。`src/infrastructure/github_release_source.rs` / `src/application/update_check_service.rs` / [設定・構成](../specs/operations/configuration.md) / [リリース手順](release.md) で使うほか、バージョン情報ダイアログのリポジトリ URL（`src/presentation/dialogs/about_dialog.rs` の `REPOSITORY_URL`）と `Cargo.toml` の `repository` にも使う。**実装上必要** |
| `AKIAEXAMPLE` / `AKIAIOSFODNN7EXAMPLE` | AWS が公式ドキュメントで使うサンプルのアクセスキー ID。実在しない |
| 履歴に残る作業ゴミ | `check_err.txt`（空）・`test_config_cmd.toml`・`build.bat`・`.agent/`。いずれも秘匿情報を含まず、消すには履歴の書き換えが要る |
| 個人メールアドレス（履歴の author） | 749 コミット（2026-08-23 時点）。書き換えのコストが上と同じ |

---

## コミットの author

`git config user.email` はすでに GitHub の noreply アドレスになっている。それでも
**2026-04 以降のコミットの author は個人のメールアドレスになっている**——squash merge を
GitHub 側で行っているため、author に載るのは**ローカル設定ではなく GitHub アカウントの
公開メールアドレス**だから。

今後のコミットで noreply に揃えるには、github.com の Settings → Emails で
**Keep my email addresses private** を有効化する（リポジトリー側では変えられない）。

---

## 依存を足すときに見ること

`cargo add` したら、その依存が引き込むライセンスを確かめる。

```bash
cargo metadata --format-version 1
```

- **GPL / LGPL / AGPL が増えていないか。** 推移的に入るので、直接の依存だけ見ても足りない。
  #1511 の時点で GPL-3.0 の `noalloc` が **MIT のクレート 2 段下**にいて、MIT で配る
  バイナリーと両立しなかった（#1837。上流が `hadris-common 2.1.0` で `heapless` へ
  置き換えたので、`hadris-iso` を 2 系へ上げて解消した）。
  **ここは `tests/publishing_test.rs` が機械で押さえている**——通常依存の到達集合ぜんぶを
  `cargo metadata` から数え、許容的なライセンスだけでは満たせないクレートがあれば赤になる。
  `OR` で許容側を選べるもの（`self_cell` の `Apache-2.0 OR GPL-2.0-only` など）は通る。
  判定は `PERMISSIVE_LICENSES` の**許可リスト**なので、**見慣れない SPDX 識別子は
  コピーレフトかどうかに関わらず赤になる**——中身を判断してから表に足すこと。拒否リスト
  （コピーレフトの綴りを並べる形）にすると、表に無い綴りが黙って通る。
- **`license` フィールドと同梱物が食い違っていないか。** `unrar_sys` は `MIT OR Apache-2.0`
  を申告しているが、`vendor/` に入っている UnRAR のソースには独自の条項が付く。
  **この食い違いは上の検査では捕まらない**（申告しか見ないため）。同梱物は目で見る。
- 告知が要るものが増えたら [THIRD-PARTY-NOTICES.md](../../../THIRD-PARTY-NOTICES.md) に足す。
  クレート数の申告も同じテストが照合するので、数え直さないと赤になる。
- **クレートごとの著作権表示は手で足さない。** リリースのたびに
  `src/bin/gen_third_party_licenses.rs` が `THIRD-PARTY-LICENSES.md` を生成して zip へ
  同梱する（#1513）。ライセンスファイルを同梱していないクレートは SPDX の正文で埋め、
  埋めたことを一覧の冒頭に出す。`packaging/spdx/` に正文が無い識別子を引いたときは
  **生成が失敗してリリースが止まる**ので、正文を足してから通すこと。

---

## 機械スキャン（gitleaks）

手動走査（`git log -S` / `git grep`）の結果を機械で裏取りする。

```bash
gitleaks git --log-opts="--all" --redact --report-path ../gitleaks-report.json .
```

`detect` サブコマンドは 8.19 で `git` / `dir` に分かれたので、古い書き方（`gitleaks detect
--source .`）は通らない。レポートはリポジトリーの外へ出す（`--redact` を付けても検出値の
所在は残るため）。

検出があったら、実資格情報なのかサンプル値なのかを 1 件ずつ判断する。誤検出だと判断した
ものは [`.gitleaksignore`](../../../.gitleaksignore) に**理由を書いて**指紋を載せる——
除外は *捨てる* 操作なので、後から見て判断をやり直せる形で残す。

### 2026-08-23 の結果（gitleaks 8.30.1・1,348 コミット・25.16 MB）

検出 5 件、**すべて誤検出**。

| 件数 | 規則 | 実体 |
| ---: | --- | --- |
| 3 | `private-key` | テスト用 SFTP サーバーの使い捨て ed25519 鍵（`src/infrastructure/sftp_filesystem/server_test.rs`）。プロセス内で立てるサーバーの host 鍵・エージェント登録用のクライアント鍵・拒否経路の検証用の別鍵 |
| 2 | `generic-api-key` | i18n のメッセージキー `name_key: "cmd-m365-logout"`。規則が「`key` を含む名前 + ハイフン区切りの値」に反応した |

実資格情報は 1 件も無い。`AKIAEXAMPLE` / `AKIAIOSFODNN7EXAMPLE` は gitleaks の AWS 規則
自身がサンプル値として弾いており、検出に上がらなかった。

詳細は #1511 のコメントにも残してある。
