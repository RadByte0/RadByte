# RadBridge

Universal zero-dependency server bridge for **RadProxy** (`rp:r` restart signaling).

- **Supported Loaders:** Fabric, Forge, NeoForge, Bukkit, Spigot, Paper, Folia (single `.jar`)
- **Java Versions:** Java 8, 17, 21, 25, 27 (`--release 8` bytecode)
- **Minecraft Versions:** `1.7.2` through latest (`26.4.1+`)
- **Protocol:** Sends the 7-byte `rp:r` (`[0x01]`) plugin message on server shutdown so `RadProxy` holds active players seamlessly instead of disconnecting them.

### Automatic Modrinth publishing

The GitHub release workflow publishes the built RadBridge JAR on `v*` tags
after attaching it to the GitHub release. Create a Modrinth project and set
these repository settings under **Settings → Secrets and variables → Actions**:

- Secret `MODRINTH_TOKEN`: a Modrinth token with `VERSION_CREATE` access to the project.
- Variable `MODRINTH_PROJECT_ID`: the Modrinth project ID. Publishing is skipped while this is unset.
- Optional variable `MODRINTH_GAME_VERSIONS`: a JSON array that narrows the release to tested versions. When unset, the workflow uses Modrinth's stable Minecraft releases from 1.7.2 through the latest.
- Variable `MODRINTH_LOADERS`: a JSON array of loader IDs verified with this JAR. The workflow requires an explicit list because the JAR's bundled descriptors alone do not establish runtime compatibility.

Rerunning a release skips a version number that already exists on Modrinth.
