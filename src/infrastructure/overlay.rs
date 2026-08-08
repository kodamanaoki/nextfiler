//! アイテム状態オーバーレイ（#479）の提供元の具体実装。
//!
//! [`OverlayProvider`](crate::application::overlay_provider::OverlayProvider) の実装はいずれも
//! OS・外部コマンド・ネットワークへの接続を伴うため infrastructure に置く。登録は
//! `WindowServices` の初期化で行い、ビューはレジストリ越しにしか触らない。

pub mod git_status;
