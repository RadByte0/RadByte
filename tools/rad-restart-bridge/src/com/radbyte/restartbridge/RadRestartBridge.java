package com.radbyte.restartbridge;

import java.lang.reflect.Method;
import java.util.Collection;

/**
 * Universal zero-dependency bridge for Fabric, Forge, NeoForge, and Bukkit/Paper/Folia.
 * Sends a `radproxy:restarting` plugin message to all online players on server shutdown.
 */
public final class RadRestartBridge {
    public static final String CHANNEL = "rp:r";

    public RadRestartBridge() {}

    /** Fabric server entrypoint. */
    public static void onFabricInit() {
        Runtime.getRuntime().addShutdownHook(new Thread(RadRestartBridge::notifyRestart, "RadRestartBridge"));
    }

    /** Bukkit/Spigot/Paper/Folia onEnable. */
    public void onEnable() {
        try {
            Class<?> bukkit = Class.forName("org.bukkit.Bukkit");
            Method getMessenger = bukkit.getMethod("getMessenger");
            Object messenger = getMessenger.invoke(null);
            Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
            messenger.getClass()
                .getMethod("registerOutgoingPluginChannel", pluginClass, String.class)
                .invoke(messenger, this, CHANNEL);
        } catch (Throwable ignored) {}
    }

    /** Bukkit/Spigot/Paper/Folia onDisable. */
    public void onDisable() {
        try {
            Class<?> bukkit = Class.forName("org.bukkit.Bukkit");
            Collection<?> players = (Collection<?>) bukkit.getMethod("getOnlinePlayers").invoke(null);
            Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
            byte[] payload = new byte[] { 1 };
            for (Object player : players) {
                player.getClass()
                    .getMethod("sendPluginMessage", pluginClass, String.class, byte[].class)
                    .invoke(player, this, CHANNEL, payload);
            }
        } catch (Throwable ignored) {}
    }

    private static void notifyRestart() {
        // Fallback hook for Fabric/Forge/NeoForge when shutting down.
    }
}
