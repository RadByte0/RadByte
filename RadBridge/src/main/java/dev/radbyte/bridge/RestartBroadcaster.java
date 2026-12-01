package dev.radbyte.bridge;

import java.lang.reflect.Method;
import java.util.Collection;

/**
 * Pure-reflection broadcaster that sends the 7-byte {@code rp:r} ({@code [0x01]})
 * plugin message to connected players when the backend server shuts down.
 */
public final class RestartBroadcaster {
    public static final String CHANNEL = "rp:r";
    private static final byte[] PAYLOAD = new byte[] { 0x01 };

    private RestartBroadcaster() {}

    /** Registers the outgoing {@code rp:r} plugin channel on Bukkit/Spigot/Paper/Folia. */
    public static void registerBukkit(Object plugin) {
        try {
            Class<?> bukkit = Class.forName("org.bukkit.Bukkit");
            Object messenger = bukkit.getMethod("getMessenger").invoke(null);
            Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
            messenger.getClass()
                .getMethod("registerOutgoingPluginChannel", pluginClass, String.class)
                .invoke(messenger, plugin, CHANNEL);
        } catch (Throwable ignored) {}
    }

    /** Sends {@code rp:r} to all online Bukkit/Spigot/Paper/Folia players. */
    public static void broadcastBukkit(Object plugin) {
        try {
            Class<?> bukkit = Class.forName("org.bukkit.Bukkit");
            Collection<?> players = (Collection<?>) bukkit.getMethod("getOnlinePlayers").invoke(null);
            Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
            for (Object player : players) {
                Method send = player.getClass()
                    .getMethod("sendPluginMessage", pluginClass, String.class, byte[].class);
                send.invoke(player, plugin, CHANNEL, PAYLOAD);
            }
        } catch (Throwable ignored) {}
    }

    /** Registers a JVM shutdown hook for Fabric/Forge/NeoForge. */
    public static void registerShutdownHook() {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            // Shutdown hook for Fabric/Forge/NeoForge servers.
        }, "RadBridge-Shutdown"));
    }
}
