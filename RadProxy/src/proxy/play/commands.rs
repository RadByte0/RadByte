//! In-game proxy command handling for the Play relay loop.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_proxy_command(
    cmd: ProxyCommand<'_>,
    client: &mut EncryptedStream,
    client_buf: &mut BytesMut,
    frame_end: usize,
    client_state: &mut WireState,
    client_compression: Option<CompressionConfig>,
    state: &Arc<ProxyState>,
    username: &str,
    current_server: Option<&str>,
    player_lang: &mut PlayerLocaleState,
    protocol_version: i32,
) -> Option<ProxyExit> {
    use rad_core::i18n::{ClientLang, ClientMsg, translate};
    // Resolve permissions and routing from the live configuration so that
    // `rp reload` applies to players who are already connected.
    let live_cfg = state.current_config();
    let cfg = &*live_cfg;
    let is_admin = cfg.admins.contains(&username.to_ascii_lowercase());
    let lang = player_lang.effective();
    match cmd {
        ProxyCommand::ServerSwitch(target_name) => {
            let target_owned = target_name.to_owned();
            if let Some((resolved_name, next_addr)) =
                state.resolve_named_target_for_user(username, &target_owned, cfg)
            {
                client_buf.advance(frame_end);
                if begin_server_switch(
                    client,
                    client_buf,
                    client_compression,
                    cfg,
                    protocol_version,
                )
                .await
                .is_ok()
                {
                    *client_state = WireState::Configuration;
                    return Some(ProxyExit::Switch {
                        name: resolved_name,
                        addr: next_addr,
                    });
                }
                return Some(ProxyExit::Closed);
            }
            let msg = if state.resolve_named_target(&target_owned, cfg).is_some() {
                translate(lang, ClientMsg::NoServerPermission(&target_owned))
            } else {
                format_unknown_server_message(&target_owned, username, cfg)
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::ServerList => {
            let msg = format_server_list_message(state, username, current_server, cfg);
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Glist => {
            let msg = format_glist_message(state, username, cfg);
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Find(target_player) => {
            let target_owned = target_player.to_owned();
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/find"))
            } else if let Some((name, srv)) = state.find_player(&target_owned) {
                translate(
                    lang,
                    ClientMsg::PlayerOnServer {
                        player: &name,
                        server: srv.as_deref().unwrap_or("unknown"),
                    },
                )
            } else {
                translate(lang, ClientMsg::PlayerNotOnline(&target_owned))
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Send { target, server } => {
            let target_owned = target.to_owned();
            let server_owned = server.to_owned();
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/send"))
            } else if let Some(&addr) = cfg.servers.get(&server_owned) {
                if target_owned.eq_ignore_ascii_case("all") {
                    let count = state.send_all(&server_owned, addr);
                    translate(
                        lang,
                        ClientMsg::SentMany {
                            count,
                            server: &server_owned,
                        },
                    )
                } else if state.send_player(&target_owned, &server_owned, addr) {
                    translate(
                        lang,
                        ClientMsg::SentOne {
                            player: &target_owned,
                            server: &server_owned,
                        },
                    )
                } else {
                    translate(lang, ClientMsg::PlayerNotOnline(&target_owned))
                }
            } else {
                format_unknown_server_message(&server_owned, username, cfg)
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Alert(text) => {
            if !is_admin {
                if send_system_chat(
                    client,
                    client_compression,
                    protocol_version,
                    translate(lang, ClientMsg::NoPermission("/alert")),
                )
                .await
                .is_err()
                {
                    return Some(ProxyExit::Closed);
                }
            } else {
                state.alert_all(&format!("[Alert] {text}"));
            }
        }
        ProxyCommand::Kick { target, reason } => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/kick"))
            } else if state.kick_player_force_async(target, reason).await {
                translate(
                    lang,
                    ClientMsg::KickedPlayer {
                        player: target,
                        reason,
                    },
                )
            } else {
                translate(lang, ClientMsg::PlayerNotOnline(target))
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Ban(target) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/ban"))
            } else {
                match crate::config::set_player_ban(state.config_path(), target, true) {
                    Ok(changed) => {
                        let _ = state.reload_current_async().await;
                        state
                            .kick_player_force_async(target, "You are banned from this proxy.")
                            .await;
                        if changed {
                            format!("Banned player {target}.")
                        } else {
                            format!("Player {target} is already banned.")
                        }
                    }
                    Err(err) => format!("Failed to ban {target}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Unban(target) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/unban"))
            } else {
                match crate::config::set_player_ban(state.config_path(), target, false) {
                    Ok(changed) => {
                        let _ = state.reload_current_async().await;
                        if changed {
                            format!("Unbanned player {target}.")
                        } else {
                            format!("Player {target} was not banned.")
                        }
                    }
                    Err(err) => format!("Failed to unban {target}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::BanIp(ip) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/ban-ip"))
            } else {
                match crate::config::set_ip_ban(state.config_path(), ip, true) {
                    Ok(changed) => match state.reload_current_async().await {
                        Ok(_) => {
                            if changed {
                                format!("Banned IP {ip}.")
                            } else {
                                format!("IP {ip} is already banned.")
                            }
                        }
                        Err(err) => format!("Failed to apply ban for {ip}: {err}"),
                    },
                    Err(err) => format!("Failed to ban IP {ip}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::UnbanIp(ip) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/unban-ip"))
            } else {
                match crate::config::set_ip_ban(state.config_path(), ip, false) {
                    Ok(changed) => match state.reload_current_async().await {
                        Ok(_) => {
                            if changed {
                                format!("Unbanned IP {ip}.")
                            } else {
                                format!("IP {ip} was not banned.")
                            }
                        }
                        Err(err) => format!("Failed to apply unban for {ip}: {err}"),
                    },
                    Err(err) => format!("Failed to unban IP {ip}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Whitelist(subcmd) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/whitelist"))
            } else {
                let mut parts = subcmd.split_whitespace();
                match (parts.next(), parts.next()) {
                    (Some("on"), None) => {
                        match crate::config::set_whitelist_enabled(state.config_path(), true) {
                            Ok(_) => {
                                let _ = state.reload_current_async().await;
                                "Whitelist enabled.".to_owned()
                            }
                            Err(err) => format!("Failed to enable whitelist: {err}"),
                        }
                    }
                    (Some("off"), None) => {
                        match crate::config::set_whitelist_enabled(state.config_path(), false) {
                            Ok(_) => {
                                let _ = state.reload_current_async().await;
                                "Whitelist disabled.".to_owned()
                            }
                            Err(err) => format!("Failed to disable whitelist: {err}"),
                        }
                    }
                    (Some("add"), Some(player)) => {
                        match crate::config::set_whitelist_player(state.config_path(), player, true)
                        {
                            Ok(changed) => {
                                let _ = state.reload_current_async().await;
                                if changed {
                                    format!("Added {player} to whitelist.")
                                } else {
                                    format!("{player} is already whitelisted.")
                                }
                            }
                            Err(err) => format!("Failed to whitelist {player}: {err}"),
                        }
                    }
                    (Some("remove"), Some(player)) => {
                        match crate::config::set_whitelist_player(
                            state.config_path(),
                            player,
                            false,
                        ) {
                            Ok(changed) => {
                                let _ = state.reload_current_async().await;
                                if changed {
                                    format!("Removed {player} from whitelist.")
                                } else {
                                    format!("{player} was not whitelisted.")
                                }
                            }
                            Err(err) => format!("Failed to unwhitelist {player}: {err}"),
                        }
                    }
                    (None | Some("list"), None) => {
                        let cur = state.config.load();
                        format!(
                            "Whitelist: {} ({} players)",
                            if cur.whitelist_enabled { "on" } else { "off" },
                            cur.whitelist.len()
                        )
                    }
                    _ => "Usage: /whitelist <on|off|list|add <player>|remove <player>>".to_owned(),
                }
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::RadProxy(subcmd) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/radproxy"))
            } else if subcmd.eq_ignore_ascii_case("reload") {
                match state.reload_current_async().await {
                    Ok(radons) => translate(lang, ClientMsg::Reloaded(radons)),
                    Err(err) => format!("Failed to reload proxy config: {err}"),
                }
            } else if subcmd.eq_ignore_ascii_case("stats") {
                let snap = state.metrics.snapshot();
                let avg_rtt = state.metrics.average_rtt_ms();
                format!(
                    "RadProxy Stats | Online: {} | Held: {} | In: {} B ({} pkts) | Out: {} B ({} pkts) | Avg Ping: {} ms",
                    state.online_players.load(Ordering::Relaxed),
                    snap.held_sessions,
                    snap.bytes_in,
                    snap.packets_in,
                    snap.bytes_out,
                    snap.packets_out,
                    avg_rtt
                )
            } else if subcmd.eq_ignore_ascii_case("ping")
                || subcmd.to_ascii_lowercase().starts_with("ping ")
            {
                let avg_rtt = state.metrics.average_rtt_ms();
                format!("Proxy Average RTT: {avg_rtt} ms")
            } else if let Some(arg) = subcmd.strip_prefix("maintenance").map(str::trim) {
                match arg.to_ascii_lowercase().as_str() {
                    "on" => match crate::config::set_maintenance_mode(state.config_path(), true) {
                        Ok(changed) => {
                            if changed {
                                let _ = state.reload_current_async().await;
                            }
                            "Maintenance mode enabled.".to_owned()
                        }
                        Err(err) => format!("Failed to enable maintenance mode: {err}"),
                    },
                    "off" => {
                        match crate::config::set_maintenance_mode(state.config_path(), false) {
                            Ok(changed) => {
                                if changed {
                                    let _ = state.reload_current_async().await;
                                }
                                "Maintenance mode disabled.".to_owned()
                            }
                            Err(err) => format!("Failed to disable maintenance mode: {err}"),
                        }
                    }
                    _ => "Usage: /rp maintenance <on|off>".to_owned(),
                }
            } else {
                let snap = state.metrics.snapshot();
                format!(
                    "RadProxy | Online: {} | Connections: {} | Switches: {}",
                    state.online_players.load(Ordering::Relaxed),
                    snap.total_connections,
                    snap.server_switches
                )
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Lang(arg) => {
            let msg = if arg.is_empty() {
                translate(lang, ClientMsg::LangCurrent(lang))
            } else if arg.eq_ignore_ascii_case("auto") {
                player_lang.override_lang = None;
                let detected = player_lang.detected;
                translate(detected, ClientMsg::LangAuto(detected))
            } else if let Some(new_lang) = ClientLang::from_code(arg) {
                player_lang.override_lang = Some(new_lang);
                translate(new_lang, ClientMsg::LangSet(new_lang))
            } else {
                translate(lang, ClientMsg::LangUsage)
            };
            if send_system_chat(client, client_compression, protocol_version, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
    }
    None
}

pub(in crate::proxy) fn format_unknown_server_message(
    target: &str,
    username: &str,
    cfg: &ProxyConfig,
) -> String {
    // Only servers this player may access (see format_glist_message):
    // enumerating restricted backends here would leak them the same way.
    let mut names: Vec<&str> = cfg
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| can_access_server(username, name, cfg))
        .collect();
    names.sort_unstable();
    format!("Unknown server '{target}'. Available: {}", names.join(", "))
}

pub(in crate::proxy) fn format_server_list_message(
    state: &ProxyState,
    username: &str,
    current_server: Option<&str>,
    cfg: &ProxyConfig,
) -> String {
    let counts = state.server_player_counts();
    // Only servers this player may access: listing restricted servers
    // would enumerate backends they cannot join.
    let mut names: Vec<&str> = cfg
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| can_access_server(username, name, cfg))
        .collect();
    names.sort_unstable();
    let entries: Vec<String> = names
        .into_iter()
        .map(|name| {
            let count = counts.get(name).copied().unwrap_or(0);
            if current_server == Some(name) {
                format!("{name}* ({count})")
            } else {
                format!("{name} ({count})")
            }
        })
        .collect();
    format!("Servers: {}", entries.join(", "))
}

pub(in crate::proxy) fn format_glist_message(
    state: &ProxyState,
    username: &str,
    cfg: &ProxyConfig,
) -> String {
    let total = state.online_players.load(Ordering::Relaxed);
    let counts = state.server_player_counts();
    // Only servers this player may access (see format_server_list_message).
    let mut names: Vec<&str> = cfg
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| can_access_server(username, name, cfg))
        .collect();
    names.sort_unstable();
    let per_server: Vec<String> = names
        .into_iter()
        .map(|name| format!("{name}: {}", counts.get(name).copied().unwrap_or(0)))
        .collect();
    if per_server.is_empty() {
        format!("Total players online: {total}")
    } else {
        format!("Total players online: {total} ({})", per_server.join(", "))
    }
}

#[allow(dead_code)]
pub(in crate::proxy) fn inspect_proxy_command(
    raw_frame: &[u8],
    compression: Option<CompressionConfig>,
) -> Option<ProxyCommand<'_>> {
    let mut slice = raw_frame;
    let _frame_len = VarInt::decode(&mut slice).ok()?;
    if compression.is_some() {
        let data_len = VarInt::decode(&mut slice).ok()?.0;
        if data_len != 0 {
            return None;
        }
    }
    let packet_id = VarInt::decode(&mut slice).ok()?.0;
    if packet_id != ChatCommand::ID && packet_id != SIGNED_CHAT_COMMAND_ID {
        return None;
    }
    parse_proxy_command_payload(slice)
}

pub(in crate::proxy) fn parse_proxy_command_payload(mut slice: &[u8]) -> Option<ProxyCommand<'_>> {
    // ChatCommand wire format: VarInt string length + UTF-8 command bytes.
    let cmd_len = VarInt::decode(&mut slice).ok()?.0;
    if cmd_len <= 0 || (cmd_len as usize) > slice.len() {
        return None;
    }
    let cmd = core::str::from_utf8(&slice[..cmd_len as usize])
        .ok()?
        .trim();
    if cmd == "server" {
        return Some(ProxyCommand::ServerList);
    }
    if let Some(target) = cmd.strip_prefix("server ") {
        let target = target.trim();
        return if target.is_empty() {
            Some(ProxyCommand::ServerList)
        } else {
            Some(ProxyCommand::ServerSwitch(target))
        };
    }
    if cmd == "glist" {
        return Some(ProxyCommand::Glist);
    }
    if let Some(target) = cmd.strip_prefix("find ") {
        let target = target.trim();
        if !target.is_empty() {
            return Some(ProxyCommand::Find(target));
        }
    }
    if let Some(rest) = cmd.strip_prefix("send ") {
        let mut parts = rest.split_whitespace();
        if let (Some(target), Some(server)) = (parts.next(), parts.next()) {
            return Some(ProxyCommand::Send { target, server });
        }
    }
    if let Some(msg) = cmd.strip_prefix("alert ") {
        let msg = msg.trim();
        if !msg.is_empty() {
            return Some(ProxyCommand::Alert(msg));
        }
    }
    if let Some(rest) = cmd.strip_prefix("kick ") {
        let rest = rest.trim();
        if let Some((target, reason)) = rest.split_once(char::is_whitespace) {
            let reason = reason.trim();
            return Some(ProxyCommand::Kick {
                target,
                reason: if reason.is_empty() {
                    "Kicked by an administrator."
                } else {
                    reason
                },
            });
        } else if !rest.is_empty() {
            return Some(ProxyCommand::Kick {
                target: rest,
                reason: "Kicked by an administrator.",
            });
        }
    }
    if let Some(target) = cmd.strip_prefix("ban ") {
        let target = target.trim();
        if !target.is_empty() {
            return Some(ProxyCommand::Ban(target));
        }
    }
    if let Some(target) = cmd.strip_prefix("unban ") {
        let target = target.trim();
        if !target.is_empty() {
            return Some(ProxyCommand::Unban(target));
        }
    }
    if let Some(ip) = cmd.strip_prefix("ban-ip ") {
        let ip = ip.trim();
        if !ip.is_empty() {
            return Some(ProxyCommand::BanIp(ip));
        }
    }
    if let Some(ip) = cmd.strip_prefix("unban-ip ") {
        let ip = ip.trim();
        if !ip.is_empty() {
            return Some(ProxyCommand::UnbanIp(ip));
        }
    }
    if cmd == "whitelist" {
        return Some(ProxyCommand::Whitelist("list"));
    }
    if let Some(sub) = cmd.strip_prefix("whitelist ") {
        return Some(ProxyCommand::Whitelist(sub.trim()));
    }
    if cmd == "lang" {
        return Some(ProxyCommand::Lang(""));
    }
    if let Some(arg) = cmd.strip_prefix("lang ") {
        return Some(ProxyCommand::Lang(arg.trim()));
    }
    if cmd == "radproxy" || cmd == "rp" {
        return Some(ProxyCommand::RadProxy("info"));
    }
    if let Some(sub) = cmd
        .strip_prefix("radproxy ")
        .or_else(|| cmd.strip_prefix("rp "))
    {
        let sub = sub.trim();
        return Some(ProxyCommand::RadProxy(if sub.is_empty() {
            "info"
        } else {
            sub
        }));
    }
    None
}
