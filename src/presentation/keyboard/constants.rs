// Constants for custom keys
pub const KEY_T: u16 = 0x54;
pub const KEY_INSERT: u16 = 0x2D;
pub const KEY_F4: u16 = 0x73;
pub const KEY_C: u16 = 0x43;
pub const KEY_D: u16 = 0x44;
pub const KEY_K: u16 = 0x4B;
pub const KEY_L: u16 = 0x4C;
pub const KEY_M: u16 = 0x4D;
pub const KEY_N: u16 = 0x4E;
pub const KEY_E: u16 = 0x45;
pub const KEY_I: u16 = 0x49;
pub const KEY_B: u16 = 0x42;
pub const KEY_R: u16 = 0x52;
pub const KEY_A: u16 = 0x41;
pub const KEY_1: u16 = 0x31;
pub const KEY_2: u16 = 0x32;
pub const KEY_3: u16 = 0x33;
/// `4`。#1526 でアドレスバーへのフォーカスの既定割当を手放して**空きキー**になった
/// （`1`〜`3` の表示モード切替と意味が揃わないため。#1379 の棚卸し）。定数は残す——
/// 既定表へ戻っていないこと・グローバル段が横取りしないことを固定するテストが名前で参照する。
pub const KEY_4: u16 = 0x34;
pub const KEY_X: u16 = 0x58;
pub const KEY_P: u16 = 0x50;
pub const KEY_U: u16 = 0x55;
pub const KEY_BACKSLASH: u16 = 0xDC;
pub const KEY_F: u16 = 0x46;
/// `G`。パターン一括マーク（Omnibar の Mark モード）の起動キー（#860）。
/// Norton 系ファイラーの "select **G**roup" に由来する。
pub const KEY_G: u16 = 0x47;
/// `V`。パス（`V`）/ 名前（`Shift+V`）のクリップボードコピー（#863）。
pub const KEY_V: u16 = 0x56;
/// `W`。#861 でフォルダー比較マークの起動キーだったが、#1525 で既定割当を手放して**空きキー**に
/// なった（あふw の同名ファイル比較マークに揃えていた）。定数は残す——束縛を持たない英字の
/// 振る舞い（リストでは消費のみ・ツリーでは素通し）を固定するテストが名前で参照するため。
pub const KEY_W: u16 = 0x57;
/// `J`。既定では単押しも `Ctrl` 併用も束縛を持たない（#2587 で `Ctrl+F`（検索モード）・`Ctrl+W`
/// （タブを閉じる）が束縛を得たあと、両方が空いている英字の代表）。未割当の `Ctrl`+英字が
/// 素の英字へ落ちず何もしないことを固定するテストが名前で参照する。
pub const KEY_J: u16 = 0x4A;
/// `S`。Omnibar 検索モード（Search モード）の起動キー（#649）。
pub const KEY_S: u16 = 0x53;
/// `O`。2 ペインのパス同期（`O` = 逆ペインへ / `Ctrl+O` = 自ペインへ）の起動キー（#869）。
pub const KEY_O: u16 = 0x4F;
pub const KEY_Q: u16 = 0x51;
pub const KEY_Y: u16 = 0x59;
pub const KEY_Z: u16 = 0x5A;
/// `/`（VK_OEM_2）。即時フィルターモードの起動キー（#642）。
pub const KEY_SLASH: u16 = 0xBF;
/// `:`（VK_OEM_1）。コマンドパレット（Command モード）の起動キー（#42）。
/// JIS では `:` キー、ANSI では同じ物理キーが `;`。どちらも修飾なし単独キーで押せる。
pub const KEY_COLON: u16 = 0xBA;
/// `^`（VK_OEM_7）。ピン留めトグルの起動キー（#657）。日本語キーボードの専用キーで
/// 修飾なし単独押下できる（登録フォルダーの `Q` と対になるコマンドキー）。
/// US 配列では同じ仮想キーが `'`（ホーム段）になるため、US の既定はピン留めを
/// [`KEY_EQUAL`] へ載せ替える（#1529）。
pub const KEY_CARET: u16 = 0xDE;
/// `=`（VK_OEM_PLUS）。US 配列でのピン留めトグルの既定キー（#1529）。JIS の `^` キーと
/// **同じ物理位置**（上段・`-` の右、スキャンコード 0x0D）にある。JIS 配列では同じ仮想キーが
/// `;` キー（ホーム段）になる。
pub const KEY_EQUAL: u16 = 0xBB;
