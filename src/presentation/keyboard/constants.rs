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
/// `4`. In #1526 it gave up its default binding of focusing the address bar and became a **free
/// key** (it did not line up in meaning with the display-mode switches on `1` to `3`; the
/// inventory of #1379). The constant stays — tests that pin that it has not returned to the default
/// table and that the global tier does not intercept it refer to it by name.
pub const KEY_4: u16 = 0x34;
pub const KEY_X: u16 = 0x58;
pub const KEY_P: u16 = 0x50;
pub const KEY_U: u16 = 0x55;
pub const KEY_BACKSLASH: u16 = 0xDC;
pub const KEY_F: u16 = 0x46;
/// `G`. The launch key of pattern bulk marking (the Mark mode of the Omnibar) (#860).
/// It comes from "select **G**roup" in Norton-style file managers.
pub const KEY_G: u16 = 0x47;
/// `V`. Clipboard copy of the path (`V`) / the name (`Shift+V`) (#863).
pub const KEY_V: u16 = 0x56;
/// `W`. It was the launch key of the folder comparison mark in #861, but in #1525 it gave up its
/// default binding and became a **free key** (it had been aligned with the same-name file
/// comparison mark of AFxW). The constant stays — tests that pin the behavior of a letter without a
/// binding (consume only in the list, pass through in the tree) refer to it by name.
pub const KEY_W: u16 = 0x57;
/// `J`. By default it has no binding either as a plain press or with `Ctrl` (after #2587 gave
/// `Ctrl+F` (search mode) and `Ctrl+W` (close tab) bindings, the representative of the letters
/// for which both are free). Tests that pin that an unassigned `Ctrl`+letter does not fall to the
/// plain letter and does nothing refer to it by name.
pub const KEY_J: u16 = 0x4A;
/// `S`. The launch key of the Omnibar search mode (the Search mode) (#649).
pub const KEY_S: u16 = 0x53;
/// `O`. The launch key of the two-pane path sync (`O` = to the opposite pane / `Ctrl+O` = to this
/// pane) (#869).
pub const KEY_O: u16 = 0x4F;
pub const KEY_Q: u16 = 0x51;
pub const KEY_Y: u16 = 0x59;
pub const KEY_Z: u16 = 0x5A;
/// `/` (VK_OEM_2). The launch key of the instant filter mode (#642).
pub const KEY_SLASH: u16 = 0xBF;
/// `:` (VK_OEM_1). The launch key of the command palette (the Command mode) (#42).
/// It is the `:` key on JIS, and the same physical key is `;` on ANSI. Either can be pressed alone
/// without a modifier.
pub const KEY_COLON: u16 = 0xBA;
/// `^` (VK_OEM_7). The launch key of the Pinned toggle (#657). It is a dedicated key on Japanese
/// keyboards and can be pressed alone without a modifier (the command key paired with `Q` of the
/// bookmarks). On the US layout the same virtual key is `'` (home row), so the US default moves
/// the Pinned toggle over to [`KEY_EQUAL`] (#1529).
pub const KEY_CARET: u16 = 0xDE;
/// `=` (VK_OEM_PLUS). The default key of the Pinned toggle on the US layout (#1529). It is at the
/// **same physical position** as the `^` key of JIS (top row, right of `-`, scan code 0x0D). On the
/// JIS layout the same virtual key is the `;` key (home row).
pub const KEY_EQUAL: u16 = 0xBB;
