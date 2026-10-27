# コマンドの独自アイコン

コマンドバー（#677）のアイコンは原則として Segoe Fluent Icons のフォントグリフで描く。
Fluent グリフで表せない、または既存の絵と重なるコマンド（#2606 の棚卸し）には、
独自に描いたアイコンを付けている（#2607）。この文書は、その原本・描き方・出所とライセンス、
足し方をまとめる。

---

## 原本と描画の経路

| もの | 場所 |
| --- | --- |
| 原本（SVG、1 コマンド 1 ファイル） | `assets/icons/commands/<コマンド名>.svg` |
| 名札（コードポイント）の定数 | `src/presentation/glyph_icon.rs` の `glyph` モジュール末尾「独自アイコン（#2607）」 |
| 名札と原本の対応表 | `glyph_icon::CUSTOM_ICONS`（`include_bytes!` で exe に埋め込む） |
| コマンドへの割り当て | `command_registry.rs` の各コマンドの `glyph` |

**独自アイコンはフォントグリフと同じ `u16` で流す。** Segoe Fluent Icons / Segoe MDL2 Assets の
どちらにもグリフが無い U+E500〜E57F を予約帯（`glyph_icon::CUSTOM_RANGE`）にして、その番号を
名札に使う。グリフの描画結果（被覆率＝グレースケール）を作る `draw_glyph_dib` だけが名札を見て
SVG（`resvg`）へ振り分けるので、その先の着色・無効時の色・ハイコントラストの色・DPI に応じた
キャンバス寸法は、フォントグリフとまったく同じ式に乗る。

- コマンドバー（`render_hicon`）と、アイコン付きのメニュー（`render_menu_bitmap`）は
  `draw_glyph_dib` を通るので、そのまま独自アイコンを描ける。
- 自前ポップアップメニュー（#853）はグリフを `DrawTextW` で直接描くため、`glyph_icon::is_custom`
  で振り分けて `HICON` を置く（`popup_menu/render.rs` の `draw_glyph`）。**`icon_font` で
  グリフを直接描く箇所へコマンドの glyph を流すときは、同じ振り分けが要る**（フォントで描くと
  空白になる）。
- SVG はフォントグリフと同じく推奨サイズ（16 / 20 / 24 / 32px、`round_size`）で描いて
  キャンバスの中央へ置く。描いた被覆率は `(名札, px)` ごとにキャッシュする。

予約帯の空きは 2026-10 に開発機（Windows 11）の両フォントで実測した。描画は対応表を先に引くので、
将来のフォントがこの帯へグリフを足しても絵は変わらない。

---

## 描き方の規約

- `viewBox="0 0 16 16"`、線幅 `1`、`stroke-linecap` / `stroke-linejoin` は `round`、塗りなし。
  縦横の線は `.5` の座標に置いて 16px で画素に乗せる（20 / 24px では非整数倍になるので、
  フォントグリフより少し滲む）。
- **色は使わない。** 描画は被覆率（アルファ）だけを取り、色はテーマから載せる。原本の
  `stroke="#000"` は見た目の確認用でしかない。
- Segoe Fluent Icons と並べて違和感の無い単色の線画にする。部品はなるべく共有する
  （チェックボックス・左右のパネル・ドライブ・タグ・ごみ箱・タブ）。
- **対になるものは対で描く**（左右の回転、1 ペイン / 2 ペイン表示、ペイン同期の向き、
  マークの写しの向き、分割 / 結合、マウント / 解除）。
- 既に使われている絵と見分けが付くこと。ⓘ は右クリックメニューの「属性の変更」、DockLeft は
  「もう一方のペインで開く」、ごみ箱の絵は「削除」と「ごみ箱を空にする」、フォルダーの絵は
  「新しいフォルダー」が使っている。

---

## 一覧

「表したい意味」は #2606 の棚卸し（#2607 のコメント）の記述で、描くときのプロンプトに当たる。

| コマンド | 定数（`glyph::`） | 名札 | 絵 |
| --- | --- | --- | --- |
| `split` | `SPLIT` | U+E500 | 1 枚の文書が 3 片へ切り離される（結合と対） |
| `information` | `INFORMATION` | U+E501 | タブの付いたシート（シェルのプロパティ。ⓘ は属性の変更が使う） |
| `sync-to-other` | `SYNC_TO_OTHER` | U+E502 | 2 枚のパネル＋右向き矢印 |
| `sync-from-other` | `SYNC_FROM_OTHER` | U+E503 | 2 枚のパネル＋左向き矢印 |
| `mark-invert` | `MARK_INVERT` | U+E504 | チェック済みと空のチェックボックス＋入れ替えの矢印 |
| `mark-restore` | `MARK_RESTORE` | U+E505 | チェックボックス＋戻る矢印 |
| `mark-same-extension` | `MARK_SAME_EXTENSION` | U+E506 | チェックボックス＋ワイルドカード（*） |
| `mark-same-basename` | `MARK_SAME_BASENAME` | U+E507 | チェックボックス＋名前の「A」 |
| `mark-copy-to-other` | `MARK_COPY_TO_OTHER` | U+E508 | チェックボックス＋右向き矢印 |
| `mark-copy-from-other` | `MARK_COPY_FROM_OTHER` | U+E509 | チェックボックス＋左向き矢印 |
| `compare-mark` | `COMPARE_MARK` | U+E50A | 左右のパネルそれぞれにチェック |
| `find-empty-folders` | `FIND_EMPTY_FOLDERS` | U+E50B | 中身の無いフォルダー＋虫めがね |
| `rotate-image-left` | `ROTATE_IMAGE_LEFT` | U+E50C | 画像＋反時計回りの矢印（右回転と鏡像） |
| `rotate-image-right` | `ROTATE_IMAGE_RIGHT` | U+E50D | 画像＋時計回りの矢印（左回転と鏡像） |
| `sort-similar` | `SORT_SIMILAR` | U+E50E | 1 本が 2 つのフォルダーへ枝分かれ |
| `compare-files` | `COMPARE_FILES` | U+E50F | 左右に並んだ 2 枚の文書 |
| `find-duplicates` | `FIND_DUPLICATES` | U+E510 | 重なった 2 枚の文書＋虫めがね |
| `open-terminal-admin` | `OPEN_TERMINAL_ADMIN` | U+E511 | ターミナル＋盾 |
| `mount-as-drive` | `MOUNT_AS_DRIVE` | U+E512 | フォルダー＋下向き矢印＋ドライブ |
| `unmount-drive` | `UNMOUNT_DRIVE` | U+E513 | フォルダー＋×＋ドライブ（マウントと対） |
| `clear-tags` | `CLEAR_TAGS` | U+E514 | タグ＋× |
| `new-temporary-tag` | `NEW_TEMPORARY_TAG` | U+E515 | タグ＋＋ |
| `recycle-bin` | `RECYCLE_BIN` | U+E516 | 箱＋循環矢印（削除のごみ箱と見分ける） |
| `open-virtual-trash` | `OPEN_VIRTUAL_TRASH` | U+E517 | 箱＋雲 |
| `undo-history` | `UNDO_HISTORY` | U+E518 | 戻る矢印＋一覧 |
| `join` | `JOIN` | U+E519 | 継ぎ目の残る 1 枚の文書（分割と対） |
| `single-pane` | `SINGLE_PANE_VIEW` | U+E51A | 区切りの無い 1 枚のパネル（2 ペインと対） |
| `dual-pane` | `DUAL_PANE_VIEW` | U+E51B | 離れた左右 2 枚のパネル（1 ペインと対。`DUAL_PANE` は「もう一方のペインで開く」） |
| `open-in-new-tab` | `OPEN_IN_NEW_TAB` | U+E51C | 2 枚並んだタブ＋本体の中に＋ |
| `reopen-closed-tab` | `REOPEN_CLOSED_TAB` | U+E51D | 2 枚並んだタブ＋本体の中に戻る矢印 |
| `toggle-nav-sync` | `TOGGLE_NAV_SYNC` | U+E51E | 2 枚のパネル＋鎖 |
| `toggle-tree` | `TOGGLE_TREE` | U+E51F | 階層の枝線と節 |
| `toggle-subfolders` | `TOGGLE_SUBFOLDERS` | U+E520 | 段違いの行→揃った 1 列 |
| `toggle-global-hide` | `TOGGLE_GLOBAL_HIDE` | U+E521 | 目＋一時停止 |
| `toggle-held-filter` | `TOGGLE_HELD_FILTER` | U+E522 | 漏斗＋ピン |
| `toggle-info-pane` | `TOGGLE_INFO_PANE` | U+E523 | 右に区切ったパネル＋ i |
| `toggle-preview-window` | `TOGGLE_PREVIEW_WINDOW` | U+E524 | 窓＋目 |

---

## 出所とライセンス

- **生成手段:** 2026-10-27、Claude Code 上の Claude Opus 5.5（`claude-opus-5-5`）が、上表の
  「絵」の指示から SVG のパスデータを直接書いた。ラスター画像の生成モデルは使っていない。
  Segoe Fluent Icons などの既存フォントやアイコン集の輪郭をなぞったり取り込んだりもしていない
  （部品の形はすべて 16 の格子に新しく引いた直線・円弧・ベジェ曲線）。
- **プロンプト:** 上表の「絵」の列（元は #2607 のコメントにある「アイコンで表したい意味」）と、
  「描き方の規約」の節。
- **後加工:** アプリと同じ `resvg` で 16 / 20 / 24 / 32px に描いた画像をライト / ダークの両方で
  見比べ、読み違えの起きる絵を手で描き直した（タブがフォルダーに見える → 2 枚並んだタブへ、
  2 ペインの隙間を広げる、同期の矢印がパネルに触れないようパネルを上げる、仮想ごみ箱の雲が
  箱に重ならないよう箱を狭める、など）。長さ 1 以上の縦横の線が整数座標に乗っていたもの（16px で
  2 画素に淡くにじむ）は、すべて `.5` の座標へ寄せた。描き直しの結果はすべて原本の SVG に反映してあり、
  生成物と原本の区別は無い（直すときは SVG を直接編集する）。
- **ライセンス:** リポジトリと同じ MIT License（`LICENSE`）。第三者の素材を含まない。

---

## 足し方

1. `assets/icons/commands/<コマンド名>.svg` を上の規約で描く。
2. `glyph_icon.rs` の `glyph` モジュール末尾へ、予約帯の次の番号で定数を足す（名前は意味で
   付け、既存の Fluent 定数と重ねない）。
3. `CUSTOM_ICONS` へ `(定数, include_bytes!(..))` の行を足す。
4. `command_registry.rs` のコマンドの `glyph` に定数を書く。
5. この文書の一覧へ行を足す。

テストが見張るもの:

- `custom_icons_are_in_reserved_range_and_unique` — 名札が予約帯の中で重複しない。
- `custom_icon_codepoints_are_absent_from_icon_fonts` — 名札の番号を、搭載されている両フォントがグリフとして持たない（予約帯が空いているという前提の回帰検査）。
- `custom_icons_render_nonempty_at_crisp_sizes` — 原本が読めて、推奨サイズのどれでも空にならない。
- `custom_icons_are_each_used_once` — 1 つの絵をちょうど 1 コマンドが使う（共有も消し忘れも落ちる）。
- `registry_glyphs_in_custom_range_are_custom_icons` — 予約帯の番号を表に無いまま使っていない。
