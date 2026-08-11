//! 既定束縛表（[`BINDINGS`](super::BINDINGS)）へ設定ファイル `[keybindings]` を重ねて
//! 実効束縛表を作る（#41）。
//!
//! ## 上書きセマンティクス
//!
//! 設定は `"chord" = "コマンド名"` のマップ。1 つの chord を指定すると、その chord は
//! **全フォーカス文脈で再定義**される（既定のその chord 束縛を全 scope 除去してから、
//! コマンド名の固有 scope で 1 件追加する）。これは「そのキーが何をするか」を宣言する
//! モデルで、同じキーがフォーカスで別コマンドになる既定（`I`/`A`/`T` のリスト/ツリー差）を
//! *カスタム* で再現することはできない（別キーへは割当可能）。記載のない chord は既定のまま。
//!
//! ## フォールバック（起動を妨げない）
//!
//! 次はいずれも `log::warn!` して**そのエントリだけ無視**し、他は適用する:
//! - パース不能な chord 文字列
//! - [`COMMAND_CATALOG`](super::COMMAND_CATALOG) に無いコマンド名 → その chord は既定のまま
//!   （引き当ては [`spec_for_name`](super::spec_for_name)。区切り `-` / `_` と大文字小文字は
//!   無視し、#1355 以前の旧名も受け付ける）
//! - 予約キー（[`parse::is_reserved`]）への割当（特殊段が先に消費するため効かない）
//! - 別表記で同一 chord への重複指定（後の指定が勝つ）
//!
//! 値が空文字列のエントリはその chord を無効化する（既定束縛を除去する）。

use super::parse;
use super::{Binding, Chord};
use crate::domain::config::AppConfig;

/// 既定表を `config.toml` の `[keybindings]` で上書きした実効束縛表を作る。
///
/// 設定が無ければ既定（[`BINDINGS`](super::BINDINGS)）のクローンをそのまま返す。
pub fn build_effective(config: &AppConfig) -> Vec<Binding> {
    let mut table: Vec<Binding> = super::BINDINGS.to_vec();
    let Some(overrides) = config.keybindings.as_ref() else {
        return table;
    };

    // BTreeMap なのでキー順は決定的。
    let mut seen: Vec<Chord> = Vec::new();
    for (chord_str, command_name) in overrides {
        let chord = match parse::parse_chord(chord_str) {
            Ok(c) => c,
            Err(msg) => {
                log::warn!("keybindings: {msg} をパースできません。このエントリを無視します。");
                continue;
            }
        };

        if seen.contains(&chord) {
            log::warn!(
                "keybindings: chord '{chord_str}' は既出の chord と重複します。後の指定で上書きします。"
            );
        }
        seen.push(chord);

        let name = command_name.trim();
        if name.is_empty() {
            // 無効化: この chord の束縛を全 scope 除去する。
            table.retain(|b| b.chord != chord);
            continue;
        }

        let Some(spec) = super::spec_for_name(name) else {
            log::warn!(
                "keybindings: 不明なコマンド名 '{name}'（chord '{chord_str}'）。既定へフォールバックします。"
            );
            continue;
        };

        if parse::is_reserved(chord) {
            log::warn!(
                "keybindings: chord '{chord_str}' は予約キーのため割当は反映されません。無視します。"
            );
            continue;
        }

        // 有効な上書き: この chord の既定束縛を全 scope 除去してから、固有 scope で 1 件追加。
        table.retain(|b| b.chord != chord);
        table.push(Binding {
            chord,
            scope: spec.scope,
            command: spec.command,
        });
    }

    table
}

#[cfg(test)]
mod tests {
    use super::super::{Chord, Scope, command_for_in};
    use super::build_effective;
    use crate::domain::config::AppConfig;
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::constants::*;
    use std::collections::BTreeMap;

    /// keybindings マップから AppConfig を作る補助。
    fn config_with(pairs: &[(&str, &str)]) -> AppConfig {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        AppConfig {
            keybindings: Some(map),
            ..Default::default()
        }
    }

    #[test]
    fn no_config_returns_defaults() {
        let table = build_effective(&AppConfig::default());
        assert_eq!(table.len(), super::super::BINDINGS.len());
    }

    #[test]
    fn override_rebinds_chord_to_new_command() {
        // J に new_folder を割り当てる（'J' の仮想キーコードは ASCII 大文字と同じ）。
        let table = build_effective(&config_with(&[("J", "new_folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(b'J' as u16), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        // 既定の K→new_folder は残る（別 chord を触っていない）。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    #[test]
    fn override_replaces_existing_chord_meaning() {
        // K を new_file へ差し替える。K→new_folder は消え、K→new_file になる。
        let table = build_effective(&config_with(&[("K", "new_file")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_FILE_NEW)
        );
    }

    #[test]
    fn empty_value_unbinds_chord() {
        let table = build_effective(&config_with(&[("D", "")]));
        // D の削除束縛が消える。ただし Delete キーの削除束縛は別 chord なので残る。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::List),
            None
        );
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
    }

    #[test]
    fn unknown_command_keeps_default() {
        // 不明なコマンド名 → その chord は既定のまま。
        let table = build_effective(&config_with(&[("K", "does_not_exist")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    #[test]
    fn unparseable_chord_is_ignored() {
        // パース不能な chord → 無視。他の既定は無傷。
        let table = build_effective(&config_with(&[("Alt+Nope", "delete")]));
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_C), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    #[test]
    fn reserved_chord_is_rejected() {
        // 予約キー（S）への割当は無視され、S は束縛されない。
        let table = build_effective(&config_with(&[("S", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_S), Scope::List),
            None
        );
    }

    #[test]
    fn reserved_navigation_key_is_rejected() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_PRIOR;
        // 単独 PageUp は per-control ハンドラが素通しするため予約。割当は無視される。
        let table = build_effective(&config_with(&[("PageUp", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_PRIOR.0), Scope::List),
            None
        );
        // Ctrl+PageUp（タブ操作の既定）は予約でないため元のまま残る。
        assert_eq!(
            command_for_in(&table, Chord::ctrl(VK_PRIOR.0), Scope::List),
            Some(menu::IDM_TAB_PREV)
        );
    }

    #[test]
    fn global_handler_keys_are_rejected() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
        // F11（プレビュー）・Shift+Q（クラウド管理）は GlobalKeyHandler がテーブルを
        // 経由せず握るため予約。割当は無視される。
        let table = build_effective(&config_with(&[("F11", "delete"), ("Shift+Q", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F11.0), Scope::List),
            None
        );
        // 単独 Q（登録フォルダートグル）の既定は不変。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_Q), Scope::List),
            Some(menu::IDM_TOGGLE_REGISTERED_FOLDER)
        );
    }

    #[test]
    fn scope_specific_command_lands_in_its_scope() {
        // tree_info を O へ割当 → ツリーで有効、リストでは無効。
        let table = build_effective(&config_with(&[("O", "tree_info")]));
        let o = b'O' as u16;
        assert_eq!(
            command_for_in(&table, Chord::plain(o), Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(command_for_in(&table, Chord::plain(o), Scope::List), None);
    }

    #[test]
    fn same_command_on_multiple_chords() {
        // delete を D（既定）に加えて B へも割当。両方効く。
        let table = build_effective(&config_with(&[("B", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_B), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
    }

    #[test]
    fn overriding_a_chord_redefines_all_scopes() {
        // I は既定でリスト=info・ツリー=tree_info。I を copy へ差し替えると
        // 両 scope の I 束縛が消え、I→copy(Any) になる（既知の制限）。
        let table = build_effective(&config_with(&[("I", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_I), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_I), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );
    }
}
