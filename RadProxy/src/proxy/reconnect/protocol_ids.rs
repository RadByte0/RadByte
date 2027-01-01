//! Per-protocol packet IDs needed by the reconnect engine.
//!
//! IDs defined by `rad_core` packets are taken from their `Packet::ID`
//! constants (RadCore is the source of truth for protocol 777). Configuration
//! packets RadCore does not model yet use the protocol-777 specification
//! values, assigned in protocol order around the RadCore anchors:
//! clientbound `plugin_message` 0x01, `disconnect` 0x02, `finish_config`
//! 0x03, `registry_data` 0x07, `transfer` 0x0C, `update_tags` 0x0E and
//! `known_packs` 0x0F leave 0x00, 0x04, 0x05, 0x06, 0x08, 0x09, 0x0A, 0x0D,
//! 0x10, 0x11, 0x12 for the remaining clientbound packets (the untracked
//! 0x0B slot is not part of the reconnect transcript). Serverbound IDs
//! follow the specification order 0x00..=0x07, anchored by RadCore's
//! `ack_finish_config` 0x03 and `known_packs` 0x07.

use rad_core::packet::Packet as _;
use rad_core::packet::configuration::{
    AcknowledgeFinishConfiguration, ClientboundKnownPacks, ConfigClientboundPluginMessage,
    ConfigTransfer, ConfigUpdateTags, ConfigurationDisconnect, FinishConfiguration, RegistryData,
    ServerboundKnownPacks,
};
use rad_core::packet::play::{BossBar, PlayerInfoRemove, PlayerInfoUpdate};

/// Packet IDs of the Configuration (and the few Play) packets the reconnect
/// engine observes, for one protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolReconnectIds {
    /// Clientbound Cookie Request (`0x00`).
    pub cb_cookie_request: i32,
    /// Clientbound Plugin Message (`0x01`, RadCore).
    pub cb_plugin_message: i32,
    /// Clientbound Disconnect (`0x02`, RadCore).
    pub cb_disconnect: i32,
    /// Clientbound Finish Configuration (`0x03`, RadCore).
    pub cb_finish_config: i32,
    /// Clientbound Keep Alive (`0x04`).
    pub cb_keep_alive: i32,
    /// Clientbound Ping (`0x05`).
    pub cb_ping: i32,
    /// Clientbound Reset Chat (`0x06`).
    pub cb_reset_chat: i32,
    /// Clientbound Registry Data (`0x07`, RadCore).
    pub cb_registry_data: i32,
    /// Clientbound Remove Resource Pack (`0x08`).
    pub cb_remove_resource_pack: i32,
    /// Clientbound Add Resource Pack (`0x09`).
    pub cb_add_resource_pack: i32,
    /// Clientbound Store Cookie (`0x0A`).
    pub cb_store_cookie: i32,
    /// Clientbound Transfer (`0x0C`, RadCore).
    pub cb_transfer: i32,
    /// Clientbound Update Enabled Features (`0x0D`).
    pub cb_update_enabled_features: i32,
    /// Clientbound Update Tags (`0x0E`, RadCore).
    pub cb_update_tags: i32,
    /// Clientbound Select Known Packs (`0x0F`, RadCore).
    pub cb_known_packs: i32,
    /// Clientbound Server Links (`0x10`).
    pub cb_server_links: i32,
    /// Clientbound Clear Dialog (`0x11`).
    pub cb_clear_dialog: i32,
    /// Clientbound Show Dialog (`0x12`).
    pub cb_show_dialog: i32,
    /// Serverbound Client Information (`0x00`).
    pub sb_client_info: i32,
    /// Serverbound Cookie Response (`0x01`).
    pub sb_cookie_response: i32,
    /// Serverbound Plugin Message (`0x02`).
    pub sb_plugin_message: i32,
    /// Serverbound Acknowledge Finish Configuration (`0x03`, RadCore).
    pub sb_ack_finish_config: i32,
    /// Serverbound Keep Alive (`0x04`).
    pub sb_keep_alive: i32,
    /// Serverbound Pong (`0x05`).
    pub sb_pong: i32,
    /// Serverbound Resource Pack Response (`0x06`).
    pub sb_resource_pack_response: i32,
    /// Serverbound Select Known Packs (`0x07`, RadCore).
    pub sb_known_packs: i32,
    /// Play clientbound Boss Event (`0x09`, RadCore).
    pub play_cb_boss_bar: i32,
    /// Play clientbound Player Info Remove (`0x46`, RadCore).
    pub play_cb_player_info_remove: i32,
    /// Play clientbound Player Info Update (`0x47`, RadCore).
    pub play_cb_player_info_update: i32,
}

static IDS_777: ProtocolReconnectIds = ProtocolReconnectIds {
    cb_cookie_request: 0x00,
    cb_plugin_message: ConfigClientboundPluginMessage::ID,
    cb_disconnect: ConfigurationDisconnect::ID,
    cb_finish_config: FinishConfiguration::ID,
    cb_keep_alive: 0x04,
    cb_ping: 0x05,
    cb_reset_chat: 0x06,
    cb_registry_data: RegistryData::ID,
    cb_remove_resource_pack: 0x08,
    cb_add_resource_pack: 0x09,
    cb_store_cookie: 0x0A,
    cb_transfer: ConfigTransfer::ID,
    cb_update_enabled_features: 0x0D,
    cb_update_tags: ConfigUpdateTags::ID,
    cb_known_packs: ClientboundKnownPacks::ID,
    cb_server_links: 0x10,
    cb_clear_dialog: 0x11,
    cb_show_dialog: 0x12,
    sb_client_info: 0x00,
    sb_cookie_response: 0x01,
    sb_plugin_message: 0x02,
    sb_ack_finish_config: AcknowledgeFinishConfiguration::ID,
    sb_keep_alive: 0x04,
    sb_pong: 0x05,
    sb_resource_pack_response: 0x06,
    sb_known_packs: ServerboundKnownPacks::ID,
    play_cb_boss_bar: BossBar::ID,
    play_cb_player_info_remove: PlayerInfoRemove::ID,
    play_cb_player_info_update: PlayerInfoUpdate::ID,
};

/// 26.4.1 (`779`) IDs from Mojang's generated `packets.json` report
/// (`778` shares this layout). Differences vs 777: config clientbound
/// gained `post_effects` at 10 (store_cookie +1) and
/// `custom_report_details` at 16 (server_links/clear/show +1, plus new
/// `code_of_conduct`/`commands`); play clientbound interpreted packets
/// shifted +1. Serverbound config/play IDs are unchanged.
static IDS_779: ProtocolReconnectIds = ProtocolReconnectIds {
    cb_cookie_request: 0x00,
    cb_plugin_message: ConfigClientboundPluginMessage::ID,
    cb_disconnect: ConfigurationDisconnect::ID,
    cb_finish_config: FinishConfiguration::ID,
    cb_keep_alive: 0x04,
    cb_ping: 0x05,
    cb_reset_chat: 0x06,
    cb_registry_data: RegistryData::ID,
    cb_remove_resource_pack: 0x08,
    cb_add_resource_pack: 0x09,
    cb_store_cookie: 0x0B,
    cb_transfer: ConfigTransfer::ID,
    cb_update_enabled_features: 0x0D,
    cb_update_tags: ConfigUpdateTags::ID,
    cb_known_packs: ClientboundKnownPacks::ID,
    cb_server_links: 0x11,
    cb_clear_dialog: 0x12,
    cb_show_dialog: 0x13,
    sb_client_info: 0x00,
    sb_cookie_response: 0x01,
    sb_plugin_message: 0x02,
    sb_ack_finish_config: AcknowledgeFinishConfiguration::ID,
    sb_keep_alive: 0x04,
    sb_pong: 0x05,
    sb_resource_pack_response: 0x06,
    sb_known_packs: ServerboundKnownPacks::ID,
    play_cb_boss_bar: 0x0A,
    play_cb_player_info_remove: 0x47,
    play_cb_player_info_update: 0x48,
};

impl ProtocolReconnectIds {
    /// Returns the reconnect packet IDs for `protocol`, or `None` when the
    /// protocol is not supported by the reconnect engine.
    #[must_use]
    pub fn for_version(protocol: i32) -> Option<&'static Self> {
        match protocol {
            777 => Some(&IDS_777),
            778 | 779 => Some(&IDS_779),
            _ => None,
        }
    }

    /// Whether a clientbound Configuration packet is deterministic backend
    /// configuration that must match byte-for-byte between the recorded
    /// session and a reconnect attempt (everything else — keepalive, ping,
    /// finish, transfer, cookies, known packs — is session-scoped and
    /// excluded from the transcript hash).
    #[must_use]
    pub fn is_deterministic_config_packet(&self, id: i32) -> bool {
        id == self.cb_plugin_message
            || id == self.cb_reset_chat
            || id == self.cb_registry_data
            || id == self.cb_remove_resource_pack
            || id == self.cb_add_resource_pack
            || id == self.cb_store_cookie
            || id == self.cb_update_enabled_features
            || id == self.cb_update_tags
            || id == self.cb_server_links
            || id == self.cb_clear_dialog
            || id == self.cb_show_dialog
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_protocol_777_and_unknown_returns_none() {
        let ids = ProtocolReconnectIds::for_version(777).expect("777 supported");
        assert_eq!(ids.cb_plugin_message, 0x01);
        assert_eq!(ids.cb_registry_data, 0x07);
        assert_eq!(ids.cb_transfer, 0x0C);
        assert_eq!(ids.cb_update_tags, 0x0E);
        assert_eq!(ids.cb_known_packs, 0x0F);
        assert_eq!(ids.sb_ack_finish_config, 0x03);
        assert_eq!(ids.sb_known_packs, 0x07);
        assert_eq!(ids.play_cb_boss_bar, 0x09);
        assert_eq!(ids.play_cb_player_info_remove, 0x46);
        assert_eq!(ids.play_cb_player_info_update, 0x47);
        assert!(ProtocolReconnectIds::for_version(999).is_none());
        assert!(ProtocolReconnectIds::for_version(767).is_none());
    }

    #[test]
    fn protocol_778_779_use_779_reconnect_ids() {
        // Values from Mojang's 26.4.1 generated packets.json report.
        for protocol in [778, 779] {
            let ids = ProtocolReconnectIds::for_version(protocol).expect("supported");
            assert_eq!(ids.cb_store_cookie, 0x0B, "protocol {protocol}");
            assert_eq!(ids.cb_transfer, 0x0C, "protocol {protocol}");
            assert_eq!(ids.cb_known_packs, 0x0F, "protocol {protocol}");
            assert_eq!(ids.cb_server_links, 0x11, "protocol {protocol}");
            assert_eq!(ids.cb_clear_dialog, 0x12, "protocol {protocol}");
            assert_eq!(ids.cb_show_dialog, 0x13, "protocol {protocol}");
            assert_eq!(ids.play_cb_boss_bar, 0x0A, "protocol {protocol}");
            assert_eq!(ids.play_cb_player_info_remove, 0x47, "protocol {protocol}");
            assert_eq!(ids.play_cb_player_info_update, 0x48, "protocol {protocol}");
            // Unchanged anchors stay identical to 777.
            assert_eq!(ids.cb_registry_data, 0x07, "protocol {protocol}");
            assert_eq!(ids.cb_update_tags, 0x0E, "protocol {protocol}");
        }
    }

    #[test]
    fn deterministic_config_packets_match_spec_set() {
        let ids = ProtocolReconnectIds::for_version(777).unwrap();
        for id in [
            ids.cb_plugin_message,
            ids.cb_reset_chat,
            ids.cb_registry_data,
            ids.cb_remove_resource_pack,
            ids.cb_add_resource_pack,
            ids.cb_store_cookie,
            ids.cb_update_enabled_features,
            ids.cb_update_tags,
            ids.cb_server_links,
            ids.cb_clear_dialog,
            ids.cb_show_dialog,
        ] {
            assert!(ids.is_deterministic_config_packet(id), "0x{id:02X}");
        }
        for id in [
            ids.cb_cookie_request,
            ids.cb_disconnect,
            ids.cb_finish_config,
            ids.cb_keep_alive,
            ids.cb_ping,
            ids.cb_transfer,
            ids.cb_known_packs,
        ] {
            assert!(!ids.is_deterministic_config_packet(id), "0x{id:02X}");
        }
    }
}
