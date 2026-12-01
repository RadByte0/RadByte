package dev.radbyte.bridge;

/** Bukkit / Spigot / Paper / Folia entrypoint for RadBridge. */
public final class RadBridgeBukkit {
    public RadBridgeBukkit() {}

    public void onEnable() {
        RestartBroadcaster.registerBukkit(this);
    }

    public void onDisable() {
        RestartBroadcaster.broadcastBukkit(this);
    }
}
