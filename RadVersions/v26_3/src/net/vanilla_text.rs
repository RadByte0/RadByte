//! Authentic vanilla Minecraft 26.3 translatable text components for chat, commands, and deaths.

use std::collections::BTreeMap;

use rad_core::protocol::nbt::NbtTag;

fn translatable(key: &str, with: Vec<NbtTag>, color: Option<&str>, italic: Option<bool>) -> NbtTag {
    let mut map = BTreeMap::new();
    map.insert("translate".to_owned(), NbtTag::String(key.to_owned()));
    if !with.is_empty() {
        map.insert("with".to_owned(), NbtTag::List(with));
    }
    if let Some(c) = color {
        map.insert("color".to_owned(), NbtTag::String(c.to_owned()));
    }
    if let Some(it) = italic {
        map.insert("italic".to_owned(), NbtTag::Byte(i8::from(it)));
    }
    NbtTag::Compound(map)
}

#[must_use]
pub fn player_joined(name: &str) -> NbtTag {
    translatable(
        "multiplayer.player.joined",
        vec![NbtTag::String(name.to_owned())],
        Some("yellow"),
        None,
    )
}

#[must_use]
pub fn player_left(name: &str) -> NbtTag {
    translatable(
        "multiplayer.player.left",
        vec![NbtTag::String(name.to_owned())],
        Some("yellow"),
        None,
    )
}

#[must_use]
pub fn chat_text(sender: &str, msg: &str) -> NbtTag {
    translatable(
        "chat.type.text",
        vec![
            NbtTag::String(sender.to_owned()),
            NbtTag::String(msg.to_owned()),
        ],
        None,
        None,
    )
}

#[must_use]
pub fn chat_announcement(sender: &str, msg: &str) -> NbtTag {
    translatable(
        "chat.type.announcement",
        vec![
            NbtTag::String(sender.to_owned()),
            NbtTag::String(msg.to_owned()),
        ],
        None,
        None,
    )
}

#[must_use]
pub fn chat_emote(sender: &str, action: &str) -> NbtTag {
    translatable(
        "chat.type.emote",
        vec![
            NbtTag::String(sender.to_owned()),
            NbtTag::String(action.to_owned()),
        ],
        None,
        None,
    )
}

#[must_use]
pub fn whisper_incoming(sender: &str, msg: &str) -> NbtTag {
    translatable(
        "commands.message.display.incoming",
        vec![
            NbtTag::String(sender.to_owned()),
            NbtTag::String(msg.to_owned()),
        ],
        Some("gray"),
        Some(true),
    )
}

#[must_use]
pub fn whisper_outgoing(target: &str, msg: &str) -> NbtTag {
    translatable(
        "commands.message.display.outgoing",
        vec![
            NbtTag::String(target.to_owned()),
            NbtTag::String(msg.to_owned()),
        ],
        Some("gray"),
        Some(true),
    )
}

#[must_use]
pub fn gamemode_self(mode_name: &str) -> NbtTag {
    translatable(
        "commands.gamemode.success.self",
        vec![NbtTag::String(mode_name.to_owned())],
        None,
        None,
    )
}

#[must_use]
pub fn difficulty_set(diff_name: &str) -> NbtTag {
    translatable(
        "commands.difficulty.success",
        vec![NbtTag::String(diff_name.to_owned())],
        None,
        None,
    )
}

#[must_use]
pub fn difficulty_query(diff_name: &str) -> NbtTag {
    translatable(
        "commands.difficulty.query",
        vec![NbtTag::String(diff_name.to_owned())],
        None,
        None,
    )
}

#[must_use]
pub fn give_single(count: i32, item: &str, target: &str) -> NbtTag {
    translatable(
        "commands.give.success.single",
        vec![
            NbtTag::String(count.to_string()),
            NbtTag::String(item.to_owned()),
            NbtTag::String(target.to_owned()),
        ],
        None,
        None,
    )
}

#[must_use]
pub fn teleport_single(entity: &str, dest: &str) -> NbtTag {
    translatable(
        "commands.teleport.success.entity.single",
        vec![
            NbtTag::String(entity.to_owned()),
            NbtTag::String(dest.to_owned()),
        ],
        None,
        None,
    )
}

#[must_use]
pub fn time_set(ticks: i64) -> NbtTag {
    translatable(
        "commands.time.set",
        vec![NbtTag::String(ticks.to_string())],
        None,
        None,
    )
}

#[must_use]
pub fn seed_success(seed: i64) -> NbtTag {
    translatable(
        "commands.seed.success",
        vec![NbtTag::String(seed.to_string())],
        None,
        None,
    )
}

#[must_use]
pub fn stop_stopping() -> NbtTag {
    translatable("commands.stop.stopping", Vec::new(), None, None)
}

#[must_use]
pub fn save_saving() -> NbtTag {
    translatable("commands.save.saving", Vec::new(), None, None)
}

#[must_use]
pub fn save_success() -> NbtTag {
    translatable("commands.save.success", Vec::new(), None, None)
}

#[must_use]
pub fn unknown_command() -> NbtTag {
    translatable("command.unknown.command", Vec::new(), Some("red"), None)
}

#[must_use]
pub fn death_attack(kind: &str, victim: &str, attacker: Option<&str>) -> NbtTag {
    let mut with = vec![NbtTag::String(victim.to_owned())];
    if let Some(att) = attacker {
        with.push(NbtTag::String(att.to_owned()));
    }
    translatable(&format!("death.attack.{kind}"), with, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get_str<'a>(tag: &'a NbtTag, key: &str) -> Option<&'a str> {
        match tag {
            NbtTag::Compound(map) => match map.get(key) {
                Some(NbtTag::String(s)) => Some(s.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    #[test]
    fn vanilla_text_components_match_protocol_keys_and_colors() {
        let joined = player_joined("Steve");
        assert_eq!(
            get_str(&joined, "translate"),
            Some("multiplayer.player.joined")
        );
        assert_eq!(get_str(&joined, "color"), Some("yellow"));

        let left = player_left("Steve");
        assert_eq!(get_str(&left, "translate"), Some("multiplayer.player.left"));
        assert_eq!(get_str(&left, "color"), Some("yellow"));

        let whisper = whisper_incoming("Alex", "hi");
        assert_eq!(
            get_str(&whisper, "translate"),
            Some("commands.message.display.incoming")
        );
        assert_eq!(get_str(&whisper, "color"), Some("gray"));

        assert_eq!(
            get_str(&gamemode_self("Survival Mode"), "translate"),
            Some("commands.gamemode.success.self")
        );
        assert_eq!(
            get_str(&difficulty_set("Normal"), "translate"),
            Some("commands.difficulty.success")
        );
        assert_eq!(
            get_str(&unknown_command(), "translate"),
            Some("command.unknown.command")
        );
        assert_eq!(get_str(&unknown_command(), "color"), Some("red"));
        assert_eq!(
            get_str(&death_attack("fall", "Steve", None), "translate"),
            Some("death.attack.fall")
        );
    }
}
