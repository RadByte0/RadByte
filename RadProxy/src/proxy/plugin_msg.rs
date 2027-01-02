//! BungeeCord plugin messaging (`bungeecord:main`), `minecraft:brand`, and
//! `DeclareCommands` helpers for `RadProxy`.

use bytes::{Buf, BufMut, BytesMut};
use rad_core::packet::play::{CommandNode, CommandNodeKind, DeclareCommands};
use rad_core::types::{Decode, Encode, VarInt};

/// Parsed BungeeCord plugin message subcommand received from a backend server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BungeeRequest {
    /// Switch the current player to `server`.
    Connect {
        /// Target server or group name.
        server: String,
    },
    /// Switch `player` to `server`.
    ConnectOther {
        /// Target player username.
        player: String,
        /// Target server or group name.
        server: String,
    },
    /// Query the current player's real IP and port.
    Ip,
    /// Query online player count for `server` (or `"ALL"`).
    PlayerCount {
        /// Target server name or `"ALL"`.
        server: String,
    },
    /// Query online player list for `server` (or `"ALL"`).
    PlayerList {
        /// Target server name or `"ALL"`.
        server: String,
    },
    /// Query configured server names.
    GetServers,
    /// Send a chat message to `player` (or `"ALL"`).
    Message {
        /// Target player username or `"ALL"`.
        player: String,
        /// Chat message text.
        message: String,
    },
    /// Kick `player` with `reason`.
    KickPlayer {
        /// Target player username.
        player: String,
        /// Disconnect reason.
        reason: String,
    },
    /// Query the current player's UUID.
    Uuid,
    /// Query another online player's UUID.
    UuidOther {
        /// Target player username.
        player: String,
    },
    /// Query a configured backend server's IP and port.
    ServerIp {
        /// Target server name.
        server: String,
    },
    /// Forward a custom plugin message to another server (or `"ALL"` / `"ONLINE"`).
    Forward {
        /// Target server name or `"ALL"` / `"ONLINE"`.
        server: String,
        /// Subchannel name.
        channel: String,
        /// Payload bytes.
        data: Vec<u8>,
    },
    /// Forward a custom plugin message to a specific online player's backend.
    ForwardToPlayer {
        /// Target player username.
        player: String,
        /// Subchannel name.
        channel: String,
        /// Payload bytes.
        data: Vec<u8>,
    },
}

impl BungeeRequest {
    /// True for backend requests that are privileged regardless of which
    /// session sent them: kicking/moving/messaging others, injecting plugin
    /// messages across the network, enumerating every online player, or
    /// disclosing a backend's internal address. Gated by
    /// `backend_privileged_actions` so untrusted backends cannot
    /// weaponize the proxy against the whole network.
    #[must_use]
    pub fn is_privileged(&self) -> bool {
        match self {
            BungeeRequest::KickPlayer { .. }
            | BungeeRequest::ConnectOther { .. }
            | BungeeRequest::Forward { .. }
            | BungeeRequest::ForwardToPlayer { .. }
            | BungeeRequest::ServerIp { .. } => true,
            BungeeRequest::Message { player, .. } => player.eq_ignore_ascii_case("ALL"),
            BungeeRequest::PlayerList { server } => server.eq_ignore_ascii_case("ALL"),
            _ => false,
        }
    }

    /// Session-scoped privilege check used when
    /// `backend_privileged_actions = false`.
    ///
    /// Behaviour for an unprivileged backend:
    /// - `KickPlayer`, `ConnectOther`, `Forward`, `ForwardToPlayer`,
    ///   `ServerIp`, broadcast `Message` (`ALL`) and `PlayerList` (`ALL`)
    ///   are always blocked;
    /// - `Message` to a specific player is allowed only when the target is
    ///   this session's own player;
    /// - `UuidOther` is allowed only when the queried name is this
    ///   session's own player;
    /// - everything else (`Connect` for the sender's own session, `IP`,
    ///   `UUID`, `PlayerCount`, single-server `PlayerList`, `GetServers`)
    ///   remains allowed, as before.
    #[must_use]
    pub fn is_privileged_for(&self, session_username: &str) -> bool {
        match self {
            BungeeRequest::Message { player, .. } => {
                player.eq_ignore_ascii_case("ALL") || !player.eq_ignore_ascii_case(session_username)
            }
            BungeeRequest::UuidOther { player } => !player.eq_ignore_ascii_case(session_username),
            _ => self.is_privileged(),
        }
    }

    /// Wire subcommand name (for logging without dumping payloads).
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            BungeeRequest::Connect { .. } => "Connect",
            BungeeRequest::ConnectOther { .. } => "ConnectOther",
            BungeeRequest::Ip => "IP",
            BungeeRequest::PlayerCount { .. } => "PlayerCount",
            BungeeRequest::PlayerList { .. } => "PlayerList",
            BungeeRequest::GetServers => "GetServers",
            BungeeRequest::Message { .. } => "Message",
            BungeeRequest::KickPlayer { .. } => "KickPlayer",
            BungeeRequest::Uuid => "UUID",
            BungeeRequest::UuidOther { .. } => "UUIDOther",
            BungeeRequest::ServerIp { .. } => "ServerIP",
            BungeeRequest::Forward { .. } => "Forward",
            BungeeRequest::ForwardToPlayer { .. } => "ForwardToPlayer",
        }
    }
}

fn read_bungee_utf(buf: &mut &[u8]) -> Option<String> {
    if buf.remaining() < 2 {
        return None;
    }
    let len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    buf.advance(2);
    if buf.remaining() < len {
        return None;
    }
    let s = core::str::from_utf8(&buf[..len]).ok()?.to_owned();
    buf.advance(len);
    Some(s)
}

fn read_bungee_bytes(buf: &mut &[u8]) -> Option<Vec<u8>> {
    if buf.remaining() < 2 {
        return None;
    }
    let len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    buf.advance(2);
    if buf.remaining() < len {
        return None;
    }
    let bytes = buf[..len].to_vec();
    buf.advance(len);
    Some(bytes)
}

pub fn write_bungee_utf(buf: &mut BytesMut, s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(u16::MAX as usize) as u16;
    buf.put_u16(len);
    buf.put_slice(&bytes[..len as usize]);
}

pub fn write_bungee_bytes(buf: &mut BytesMut, data: &[u8]) {
    let len = data.len().min(u16::MAX as usize) as u16;
    buf.put_u16(len);
    buf.put_slice(&data[..len as usize]);
}

/// Parses a `bungeecord:main` / `BungeeCord` plugin message payload.
#[must_use]
pub fn parse_bungee_request(mut data: &[u8]) -> Option<BungeeRequest> {
    let subchannel = read_bungee_utf(&mut data)?;
    match subchannel.as_str() {
        "Connect" => Some(BungeeRequest::Connect {
            server: read_bungee_utf(&mut data)?,
        }),
        "ConnectOther" => Some(BungeeRequest::ConnectOther {
            player: read_bungee_utf(&mut data)?,
            server: read_bungee_utf(&mut data)?,
        }),
        "IP" => Some(BungeeRequest::Ip),
        "PlayerCount" => Some(BungeeRequest::PlayerCount {
            server: read_bungee_utf(&mut data)?,
        }),
        "PlayerList" => Some(BungeeRequest::PlayerList {
            server: read_bungee_utf(&mut data)?,
        }),
        "GetServers" => Some(BungeeRequest::GetServers),
        "Message" => Some(BungeeRequest::Message {
            player: read_bungee_utf(&mut data)?,
            message: read_bungee_utf(&mut data)?,
        }),
        "KickPlayer" => Some(BungeeRequest::KickPlayer {
            player: read_bungee_utf(&mut data)?,
            reason: read_bungee_utf(&mut data)?,
        }),
        "UUID" => Some(BungeeRequest::Uuid),
        "UUIDOther" => Some(BungeeRequest::UuidOther {
            player: read_bungee_utf(&mut data)?,
        }),
        "ServerIP" => Some(BungeeRequest::ServerIp {
            server: read_bungee_utf(&mut data)?,
        }),
        "Forward" => Some(BungeeRequest::Forward {
            server: read_bungee_utf(&mut data)?,
            channel: read_bungee_utf(&mut data)?,
            data: read_bungee_bytes(&mut data)?,
        }),
        "ForwardToPlayer" => Some(BungeeRequest::ForwardToPlayer {
            player: read_bungee_utf(&mut data)?,
            channel: read_bungee_utf(&mut data)?,
            data: read_bungee_bytes(&mut data)?,
        }),
        _ => None,
    }
}

/// Encodes a `minecraft:brand` payload (VarInt length + UTF-8 brand string).
#[must_use]
pub fn encode_brand_payload(brand: &str) -> Vec<u8> {
    let bytes = brand.as_bytes();
    let mut out = BytesMut::with_capacity(bytes.len() + 5);
    let _ = VarInt(bytes.len() as i32).encode(&mut out);
    out.put_slice(bytes);
    out.to_vec()
}

/// Builds a [`DeclareCommands`] tree for `RadProxy`'s built-in commands.
#[must_use]
pub fn build_proxy_declare_commands(is_admin: bool) -> DeclareCommands {
    let mut nodes = vec![CommandNode::root(Vec::new())];

    // /server [name]
    let server_idx = nodes.len() as i32;
    let server_arg_idx = server_idx + 1;
    nodes[0].children.push(VarInt(server_idx));
    nodes.push(CommandNode::literal(
        "server",
        true,
        vec![VarInt(server_arg_idx)],
    ));
    nodes.push(CommandNode::word_arg("name", true, vec![], None));

    // /glist
    let glist_idx = nodes.len() as i32;
    nodes[0].children.push(VarInt(glist_idx));
    nodes.push(CommandNode::literal("glist", true, vec![]));

    // /lang [code]
    let lang_idx = nodes.len() as i32;
    let lang_arg_idx = lang_idx + 1;
    nodes[0].children.push(VarInt(lang_idx));
    nodes.push(CommandNode::literal(
        "lang",
        true,
        vec![VarInt(lang_arg_idx)],
    ));
    nodes.push(CommandNode::word_arg("code", true, vec![], None));

    if is_admin {
        for (cmd, arg) in [
            ("find", "player"),
            ("alert", "message"),
            ("kick", "player"),
            ("ban", "player"),
            ("unban", "player"),
            ("ban-ip", "ip"),
            ("unban-ip", "ip"),
            ("whitelist", "subcommand"),
        ] {
            let cmd_idx = nodes.len() as i32;
            let arg_idx = cmd_idx + 1;
            nodes[0].children.push(VarInt(cmd_idx));
            nodes.push(CommandNode::literal(
                cmd,
                cmd == "whitelist",
                vec![VarInt(arg_idx)],
            ));
            let node = if cmd == "alert" || cmd == "kick" || cmd == "whitelist" {
                CommandNode::greedy_arg(arg, true, vec![], None)
            } else {
                CommandNode::word_arg(arg, true, vec![], None)
            };
            nodes.push(node);
        }

        // /radproxy and /rp with literal subcommands
        for cmd in ["radproxy", "rp"] {
            let cmd_idx = nodes.len() as i32;
            nodes[0].children.push(VarInt(cmd_idx));
            let mut sub_indices = Vec::new();
            let first_sub = cmd_idx + 1;
            for (offset, _) in ["reload", "update", "status", "info", "list", "help"]
                .iter()
                .enumerate()
            {
                sub_indices.push(VarInt(first_sub + offset as i32));
            }
            nodes.push(CommandNode::literal(cmd, true, sub_indices));
            for sub in ["reload", "update", "status", "info", "list", "help"] {
                nodes.push(CommandNode::literal(sub, true, vec![]));
            }
        }

        // /send <player|all> <server>
        let send_idx = nodes.len() as i32;
        let send_target_idx = send_idx + 1;
        let send_srv_idx = send_idx + 2;
        nodes[0].children.push(VarInt(send_idx));
        nodes.push(CommandNode::literal(
            "send",
            false,
            vec![VarInt(send_target_idx)],
        ));
        nodes.push(CommandNode::word_arg(
            "target",
            false,
            vec![VarInt(send_srv_idx)],
            None,
        ));
        nodes.push(CommandNode::word_arg("server", true, vec![], None));
    }

    DeclareCommands {
        nodes,
        root_index: VarInt(0),
    }
}

/// Merges `RadProxy`'s built-in commands into a backend server's [`DeclareCommands`] tree.
///
/// Preserves all backend nodes, indices, and subtrees; on root literal name collision,
/// `RadProxy`'s command takes priority because the proxy intercepts those commands first.
#[must_use]
pub fn merge_declare_commands(mut backend: DeclareCommands, is_admin: bool) -> DeclareCommands {
    let proxy = build_proxy_declare_commands(is_admin);
    let Ok(backend_root) = usize::try_from(backend.root_index.0) else {
        return proxy;
    };
    if backend_root >= backend.nodes.len() || proxy.nodes.is_empty() {
        return proxy;
    }

    let proxy_root_names: Vec<String> = proxy.nodes[0]
        .children
        .iter()
        .filter_map(|idx| usize::try_from(idx.0).ok())
        .filter_map(|idx| proxy.nodes.get(idx))
        .filter_map(|node| match &node.kind {
            CommandNodeKind::Literal { name } => Some(name.clone()),
            _ => None,
        })
        .collect();

    // Remove colliding root literals from backend root so proxy commands take priority.
    let kept_children: Vec<VarInt> = backend.nodes[backend_root]
        .children
        .iter()
        .copied()
        .filter(|idx| {
            let Some(node_idx) = usize::try_from(idx.0).ok() else {
                return false;
            };
            let Some(node) = backend.nodes.get(node_idx) else {
                return false;
            };
            !matches!(
                &node.kind,
                CommandNodeKind::Literal { name }
                    if proxy_root_names.iter().any(|p| p.eq_ignore_ascii_case(name))
            )
        })
        .collect();
    backend.nodes[backend_root].children = kept_children;

    // Proxy index 0 is skipped; proxy index `i >= 1` maps to `base + i - 1`.
    // Root children are captured before the move (no second tree build).
    let proxy_root_children = proxy.nodes[0].children.clone();
    let offset = backend.nodes.len() as i32 - 1;
    for mut node in proxy.nodes.into_iter().skip(1) {
        for child in &mut node.children {
            child.0 += offset;
        }
        backend.nodes.push(node);
    }
    for child in &proxy_root_children {
        backend.nodes[backend_root]
            .children
            .push(VarInt(child.0 + offset));
    }

    backend
}

/// Byte-faithful variant of [`merge_declare_commands`] for protocol trees the
/// lossy [`DeclareCommands`] struct codec cannot round-trip — in particular
/// 26.4+ servers whose argument nodes carry rich parser properties
/// (`integer`, `resource_location`, `time`, modded parsers, …). Decoding and
/// re-encoding those nodes drops/rewrites their properties and desynchronizes
/// the client, which then fails with `Failed to decode packet
/// 'clientbound/minecraft:commands'`.
///
/// The original node region is therefore copied byte-for-byte. Only the root
/// node's child list is rebuilt and the proxy's own simple
/// literal/`brigadier:string` nodes are appended with shifted indices.
///
/// Returns `None` when the packet does not use the vanilla layout this
/// surgical edit supports (`root_index != 0`, unexpected root flags, or a
/// truncated body); the caller must then forward the original frame untouched
/// rather than risk a corrupt rewrite.
#[must_use]
pub fn merge_declare_commands_faithful(
    body: &[u8],
    is_admin: bool,
    protocol_version: i32,
) -> Option<Vec<u8>> {
    let total = body.len();
    if total < 2 {
        return None;
    }

    // Node count prefix.
    let mut prefix: &[u8] = body;
    let node_count = VarInt::decode(&mut prefix).ok()?.0;
    if node_count <= 0 {
        return None;
    }
    let count_len = total - prefix.len();

    // The trailing root-index VarInt is the packet's final field. Vanilla
    // always uses root index 0, encoded minimally as a single `0x00` byte.
    // Anything else is a layout this surgical path does not rewrite.
    if body[total - 1] != 0x00 {
        return None;
    }
    let root_index_start = total - 1;

    // The first node is the root (root_index == 0). Parse only its simple,
    // stable layout: flags byte, child VarInt array, optional redirect.
    let mut root: &[u8] = body.get(count_len..)?;
    let root_flags = root.first().copied()?;
    root = root.get(1..)?;
    if root_flags & 0x03 != 0 {
        return None; // first node is not Root
    }
    // Suggestions (0x10), the 26.4 restricted flag (0x20), or unknown bits
    // would imply root payload we do not reconstruct.
    if root_flags & (0x10 | 0x20 | 0x40 | 0x80) != 0 {
        return None;
    }
    let child_count = VarInt::decode(&mut root).ok()?.0;
    if child_count < 0 {
        return None;
    }
    let mut root_children: Vec<VarInt> = Vec::with_capacity(child_count as usize);
    for _ in 0..child_count {
        root_children.push(VarInt::decode(&mut root).ok()?);
    }
    let redirect = if root_flags & 0x08 != 0 {
        Some(VarInt::decode(&mut root).ok()?)
    } else {
        None
    };
    // Root type 0 has no name/parser/suggestions payload, so the node ends
    // here.
    let root_end = total - root.len();
    if root_end > root_index_start {
        return None;
    }

    // Every original node after the root is preserved verbatim.
    let middle = &body[root_end..root_index_start];

    let proxy = build_proxy_declare_commands(is_admin);
    let proxy_extra = proxy.nodes.len().checked_sub(1)?;
    // Proxy node i (i >= 1) maps to count + (i - 1) = i + (count - 1).
    let offset = node_count - 1;

    let mut root_out = BytesMut::new();
    root_out.put_u8(root_flags);
    let new_child_count = root_children.len() + proxy.nodes[0].children.len();
    VarInt(new_child_count as i32).encode(&mut root_out).ok()?;
    for child in &root_children {
        child.encode(&mut root_out).ok()?;
    }
    for child in &proxy.nodes[0].children {
        VarInt(child.0 + offset).encode(&mut root_out).ok()?;
    }
    if let Some(redirect) = redirect {
        redirect.encode(&mut root_out).ok()?;
    }

    let mut extra = BytesMut::new();
    for node in proxy.nodes.iter().skip(1) {
        let mut shifted = node.clone();
        for child in &mut shifted.children {
            child.0 += offset;
        }
        shifted.encode_wire(&mut extra, protocol_version).ok()?;
    }

    let mut out =
        BytesMut::with_capacity(count_len + root_out.len() + middle.len() + extra.len() + 1);
    VarInt(node_count + proxy_extra as i32)
        .encode(&mut out)
        .ok()?;
    out.extend_from_slice(&root_out);
    out.extend_from_slice(middle);
    out.extend_from_slice(&extra);
    // Root index 0, verbatim minimal encoding.
    out.put_u8(0x00);
    Some(out.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bungee_connect_and_playercount() {
        let mut buf = BytesMut::new();
        write_bungee_utf(&mut buf, "Connect");
        write_bungee_utf(&mut buf, "survival");
        assert_eq!(
            parse_bungee_request(&buf),
            Some(BungeeRequest::Connect {
                server: "survival".into()
            })
        );

        buf.clear();
        write_bungee_utf(&mut buf, "PlayerCount");
        write_bungee_utf(&mut buf, "ALL");
        assert_eq!(
            parse_bungee_request(&buf),
            Some(BungeeRequest::PlayerCount {
                server: "ALL".into()
            })
        );
    }

    #[test]
    fn builds_admin_and_player_command_trees() {
        let player_tree = build_proxy_declare_commands(false);
        assert_eq!(player_tree.nodes[0].children.len(), 3);

        let admin_tree = build_proxy_declare_commands(true);
        assert!(
            admin_tree.nodes.iter().any(
                |node| matches!(&node.kind, CommandNodeKind::Literal { name } if name == "rp")
            )
        );
        assert!(
            !player_tree.nodes.iter().any(
                |node| matches!(&node.kind, CommandNodeKind::Literal { name } if name == "rp")
            )
        );
    }

    #[test]
    fn merges_backend_and_proxy_declare_commands_preserving_non_colliding() {
        let backend = DeclareCommands {
            nodes: vec![
                CommandNode::root(vec![VarInt(1), VarInt(2)]),
                CommandNode::literal("help", true, vec![]),
                CommandNode::literal("server", true, vec![]),
            ],
            root_index: VarInt(0),
        };

        let merged = merge_declare_commands(backend, false);
        let root_names: Vec<&str> = merged.nodes[0]
            .children
            .iter()
            .filter_map(|i| merged.nodes.get(i.0 as usize))
            .filter_map(|n| match &n.kind {
                CommandNodeKind::Literal { name } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(root_names, vec!["help", "server", "glist", "lang"]);
        // Colliding backend "server" was replaced by proxy's "server" with its `name` argument child.
        let server_idx = merged.nodes[0].children[1].0 as usize;
        assert_eq!(merged.nodes[server_idx].children.len(), 1);
    }

    #[test]
    fn parses_extended_bungee_subchannels() {
        let mut buf = BytesMut::new();
        write_bungee_utf(&mut buf, "UUID");
        assert_eq!(parse_bungee_request(&buf), Some(BungeeRequest::Uuid));

        buf.clear();
        write_bungee_utf(&mut buf, "UUIDOther");
        write_bungee_utf(&mut buf, "Alex");
        assert_eq!(
            parse_bungee_request(&buf),
            Some(BungeeRequest::UuidOther {
                player: "Alex".into()
            })
        );

        buf.clear();
        write_bungee_utf(&mut buf, "ServerIP");
        write_bungee_utf(&mut buf, "lobby");
        assert_eq!(
            parse_bungee_request(&buf),
            Some(BungeeRequest::ServerIp {
                server: "lobby".into()
            })
        );

        buf.clear();
        write_bungee_utf(&mut buf, "Forward");
        write_bungee_utf(&mut buf, "ALL");
        write_bungee_utf(&mut buf, "MyPlugin");
        write_bungee_bytes(&mut buf, b"hello");
        assert_eq!(
            parse_bungee_request(&buf),
            Some(BungeeRequest::Forward {
                server: "ALL".into(),
                channel: "MyPlugin".into(),
                data: b"hello".to_vec()
            })
        );
    }

    #[test]
    fn privileged_actions_classification() {
        assert!(
            BungeeRequest::KickPlayer {
                player: "Alex".into(),
                reason: "x".into()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::ConnectOther {
                player: "Alex".into(),
                server: "lobby".into()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::Forward {
                server: "ALL".into(),
                channel: "c".into(),
                data: Vec::new()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::ForwardToPlayer {
                player: "Alex".into(),
                channel: "c".into(),
                data: Vec::new()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::Message {
                player: "ALL".into(),
                message: "hi".into()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::Message {
                player: "all".into(),
                message: "hi".into()
            }
            .is_privileged()
        );
        assert!(
            !BungeeRequest::Message {
                player: "Alex".into(),
                message: "hi".into()
            }
            .is_privileged()
        );
        assert!(
            !BungeeRequest::Connect {
                server: "lobby".into()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::PlayerList {
                server: "ALL".into()
            }
            .is_privileged()
        );
        assert!(
            !BungeeRequest::PlayerList {
                server: "lobby".into()
            }
            .is_privileged()
        );
        assert!(
            BungeeRequest::ServerIp {
                server: "lobby".into()
            }
            .is_privileged()
        );
    }

    #[test]
    fn privileged_actions_are_session_scoped_for_message_and_uuid_other() {
        // Unprivileged backend serving Alice may only message/identify Alice.
        assert!(
            !BungeeRequest::Message {
                player: "alice".into(),
                message: "hi".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(
            BungeeRequest::Message {
                player: "Bob".into(),
                message: "hi".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(
            BungeeRequest::Message {
                player: "ALL".into(),
                message: "hi".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(
            !BungeeRequest::UuidOther {
                player: "ALICE".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(
            BungeeRequest::UuidOther {
                player: "Bob".into()
            }
            .is_privileged_for("Alice")
        );
        // Session-own requests stay unprivileged.
        assert!(
            !BungeeRequest::Connect {
                server: "lobby".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(
            !BungeeRequest::PlayerCount {
                server: "ALL".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(
            !BungeeRequest::PlayerList {
                server: "lobby".into()
            }
            .is_privileged_for("Alice")
        );
        assert!(!BungeeRequest::GetServers.is_privileged_for("Alice"));
    }

    // --- Plan 11.1 deterministic fuzz regression (hand-rolled, no deps) ---
    struct FuzzRng(u64);
    impl FuzzRng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next_u64() % n as u64) as usize
            }
        }
        fn byte(&mut self) -> u8 {
            (self.next_u64() >> 56) as u8
        }
    }

    #[test]
    fn fuzz_regression_parse_bungee_request_random_bytes_no_panic() {
        let mut rng = FuzzRng(0xB0BA_7101);
        for _ in 0..1000 {
            let len = rng.below(65);
            let data: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            let parsed = parse_bungee_request(&data);
            if let Some(req) = &parsed {
                let _ = req.name();
                let _ = req.is_privileged();
                let _ = req.is_privileged_for("Alice");
            }
        }
    }

    #[test]
    fn fuzz_regression_parse_bungee_request_mutated_valid_no_panic() {
        let mut valids: Vec<Vec<u8>> = Vec::new();
        for (sub, fields) in [
            ("Connect", vec!["survival"]),
            ("ConnectOther", vec!["Alex", "lobby"]),
            ("PlayerCount", vec!["ALL"]),
            ("PlayerList", vec!["ALL"]),
            ("Message", vec!["ALL", "hello"]),
            ("KickPlayer", vec!["Alex", "bye"]),
            ("UUIDOther", vec!["Alex"]),
            ("ServerIP", vec!["lobby"]),
            ("Forward", vec!["ALL", "MyPlugin"]),
        ] {
            let mut buf = BytesMut::new();
            write_bungee_utf(&mut buf, sub);
            for field in &fields {
                write_bungee_utf(&mut buf, field);
            }
            if sub == "Forward" {
                write_bungee_bytes(&mut buf, b"hello-payload");
            }
            valids.push(buf.to_vec());
        }
        let mut rng = FuzzRng(0xB0BA_7102);
        for i in 0..2000 {
            let mut data = valids[i % valids.len()].clone();
            for _ in 0..1 + rng.below(4) {
                let pos = rng.below(data.len());
                data[pos] ^= rng.byte() | 1;
            }
            if rng.below(4) == 0 {
                data.truncate(rng.below(data.len() + 1));
            }
            let parsed = parse_bungee_request(&data);
            if let Some(req) = &parsed {
                let _ = req.name();
                let _ = req.is_privileged_for("Alice");
            }
        }
    }

    #[test]
    fn rejects_truncated_and_invalid_utf8_bungee_requests() {
        // Length prefix with no/short body.
        assert_eq!(parse_bungee_request(&[0x00]), None);
        assert_eq!(parse_bungee_request(&[0, 5, b'a']), None);
        // Invalid UTF-8 in subchannel.
        assert_eq!(parse_bungee_request(&[0, 1, 0xFF]), None);
        // Unknown subchannel.
        let mut buf = BytesMut::new();
        write_bungee_utf(&mut buf, "NoSuchSubchannel");
        write_bungee_utf(&mut buf, "x");
        assert_eq!(parse_bungee_request(&buf), None);
        // Known subchannel, truncated second field.
        let mut buf = BytesMut::new();
        write_bungee_utf(&mut buf, "Connect");
        buf.put_u16(100);
        buf.put_slice(b"ab");
        assert_eq!(parse_bungee_request(&buf), None);
        // Invalid UTF-8 in a string field.
        let mut buf = BytesMut::new();
        write_bungee_utf(&mut buf, "Connect");
        buf.put_u16(1);
        buf.put_u8(0xFF);
        assert_eq!(parse_bungee_request(&buf), None);
    }

    fn put_mc_string(buf: &mut BytesMut, s: &str) {
        VarInt(s.len() as i32).encode(buf).unwrap();
        buf.put_slice(s.as_bytes());
    }

    /// Builds a minimal but rich commands body: root + literal + an argument
    /// node whose parser properties the lossy struct codec cannot parse.
    /// Returns `(body, original_nodes_after_root)`.
    fn rich_commands_body() -> (Vec<u8>, Vec<u8>) {
        // Root node: flags 0, two children [1, 2].
        let mut root = BytesMut::new();
        root.put_u8(0x00);
        VarInt(2).encode(&mut root).unwrap();
        VarInt(1).encode(&mut root).unwrap();
        VarInt(2).encode(&mut root).unwrap();

        // Node 1: literal "help", no children.
        let mut literal = BytesMut::new();
        literal.put_u8(0x01);
        VarInt(0).encode(&mut literal).unwrap();
        put_mc_string(&mut literal, "help");

        // Node 2: argument "mod_arg" with an unknown parser id and opaque
        // parser properties (the bytes a lossy parser would desync on).
        let mut argument = BytesMut::new();
        argument.put_u8(0x02);
        VarInt(0).encode(&mut argument).unwrap();
        put_mc_string(&mut argument, "mod_arg");
        VarInt(99).encode(&mut argument).unwrap();
        argument.put_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

        let middle = {
            let mut m = BytesMut::new();
            m.extend_from_slice(&literal);
            m.extend_from_slice(&argument);
            m.to_vec()
        };

        let mut body = BytesMut::new();
        VarInt(3).encode(&mut body).unwrap();
        body.extend_from_slice(&root);
        body.extend_from_slice(&middle);
        body.put_u8(0x00); // root index 0
        (body.to_vec(), middle)
    }

    #[test]
    fn faithful_merge_preserves_backend_nodes_byte_for_byte() {
        let (body, middle) = rich_commands_body();
        let proxy_tree = build_proxy_declare_commands(true);
        let proxy_extra = proxy_tree.nodes.len() as i32 - 1;
        let proxy_root_children = proxy_tree.nodes[0].children.len();

        let out = merge_declare_commands_faithful(&body, true, 779)
            .expect("vanilla root=0 layout must merge");

        // Trailing root index is preserved.
        assert_eq!(*out.last().unwrap(), 0x00);

        // Every original non-root node survives verbatim, including the
        // opaque parser properties.
        assert!(
            out.windows(middle.len())
                .any(|window| window == middle.as_slice()),
            "original node region must be copied byte-for-byte"
        );
        assert!(out.windows(4).any(|w| w == [0xDE, 0xAD, 0xBE, 0xEF]));

        // Node count grew by exactly the appended proxy nodes.
        let mut cursor: &[u8] = &out;
        let count = VarInt::decode(&mut cursor).unwrap().0;
        assert_eq!(count, 3 + proxy_extra);
        let count_len = out.len() - cursor.len();

        // Rebuilt root: same flags, original children first, then proxy ones.
        let mut root = &out[count_len..];
        assert_eq!(root[0], 0x00);
        root = &root[1..];
        let child_count = VarInt::decode(&mut root).unwrap().0 as usize;
        assert_eq!(child_count, 2 + proxy_root_children);
        let first = VarInt::decode(&mut root).unwrap().0;
        let second = VarInt::decode(&mut root).unwrap().0;
        assert_eq!((first, second), (1, 2));

        // Proxy command literals are present in the appended region.
        assert!(out.windows(6).any(|w| w == b"server"));
        assert!(out.windows(5).any(|w| w == b"glist"));

        // 26.4+ appended argument nodes must use alphabetic parser IDs
        // (word=62, greedy_string=21), never legacy brigadier:string id 5.
        // word arg "code": flags=0x06(executable arg), children=0, name, parser=62
        let word_code = [0x06, 0x00, 0x04, b'c', b'o', b'd', b'e', 62];
        assert!(
            out.windows(word_code.len()).any(|w| w == word_code),
            "expected /lang code word arg to use parser id 62 on 26.4+"
        );
        // greedy arg "message": flags=0x06, children=0, name, parser=21
        let greedy_message = [
            0x06, 0x00, 0x07, b'm', b'e', b's', b's', b'a', b'g', b'e', 21,
        ];
        assert!(
            out.windows(greedy_message.len())
                .any(|w| w == greedy_message),
            "expected /alert message greedy arg to use parser id 21 on 26.4+"
        );
        // Must not emit legacy brigadier:string id 5 for these names.
        let legacy_word = [0x06, 0x00, 0x04, b'c', b'o', b'd', b'e', 5];
        let legacy_greedy = [
            0x06, 0x00, 0x07, b'm', b'e', b's', b's', b'a', b'g', b'e', 5,
        ];
        assert!(!out.windows(legacy_word.len()).any(|w| w == legacy_word));
        assert!(!out.windows(legacy_greedy.len()).any(|w| w == legacy_greedy));
    }

    #[test]
    fn faithful_merge_refuses_unsupported_layouts() {
        let (body, _) = rich_commands_body();

        // Non-zero root index (last VarInt != 0): not surgically rewritten.
        let mut non_zero_root = body.clone();
        *non_zero_root.last_mut().unwrap() = 0x01;
        assert!(merge_declare_commands_faithful(&non_zero_root, false, 779).is_none());

        // First node is a literal, not the root.
        let mut bad_root = BytesMut::new();
        VarInt(1).encode(&mut bad_root).unwrap();
        bad_root.put_u8(0x01); // literal flags
        VarInt(0).encode(&mut bad_root).unwrap();
        put_mc_string(&mut bad_root, "x");
        bad_root.put_u8(0x00);
        assert!(merge_declare_commands_faithful(&bad_root, false, 779).is_none());

        // Truncated / empty bodies.
        assert!(merge_declare_commands_faithful(&[], false, 779).is_none());
        assert!(merge_declare_commands_faithful(&[3, 0], false, 779).is_none());
    }
}
