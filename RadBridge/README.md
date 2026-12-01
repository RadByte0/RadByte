# RadBridge

Universal zero-dependency server bridge for **RadProxy** (`rp:r` restart signaling).

- **Supported Loaders:** Fabric, Forge, NeoForge, Bukkit, Spigot, Paper, Folia (single `.jar`)
- **Java Versions:** Java 8, 17, 21, 25, 27 (`--release 8` bytecode)
- **Minecraft Versions:** `1.7.2` through latest (`26.3+`)
- **Protocol:** Sends the 7-byte `rp:r` (`[0x01]`) plugin message on server shutdown so `RadProxy` holds active players seamlessly instead of disconnecting them.
