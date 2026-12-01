package dev.radbyte.bridge;

import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.Collection;
import java.util.Locale;

/**
 * Pure-reflection broadcaster that sends the {@code rp:r} ({@code [0x01]})
 * plugin message to connected players before the backend server kicks anyone on shutdown.
 */
public final class RestartBroadcaster {
    public static final String CHANNEL = "rp:r";
    private static final byte[] PAYLOAD = new byte[] { 0x01 };

    private RestartBroadcaster() {}

    /** Registers the outgoing {@code rp:r} plugin channel and early shutdown listeners on Bukkit/Spigot/Paper/Folia. */
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void registerBukkit(Object plugin) {
        try {
            Class<?> bukkit = Class.forName("org.bukkit.Bukkit");
            Object messenger = bukkit.getMethod("getMessenger").invoke(null);
            Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
            messenger.getClass()
                .getMethod("registerOutgoingPluginChannel", pluginClass, String.class)
                .invoke(messenger, plugin, CHANNEL);

            Object pm = bukkit.getMethod("getPluginManager").invoke(null);
            Class<?> listenerClass = Class.forName("org.bukkit.event.Listener");
            Class<?> priorityClass = Class.forName("org.bukkit.event.EventPriority");
            Class<?> executorClass = Class.forName("org.bukkit.plugin.EventExecutor");
            Object lowest = Enum.valueOf((Class<Enum>) priorityClass, "LOWEST");

            ClassLoader cl = plugin.getClass().getClassLoader();
            Object listener = Proxy.newProxyInstance(cl, new Class<?>[] { listenerClass }, (p, m, a) -> null);
            Object executor = Proxy.newProxyInstance(cl, new Class<?>[] { executorClass }, (p, m, args) -> {
                if (args != null && args.length >= 2 && args[1] != null) {
                    handleBukkitEvent(plugin, bukkit, args[1]);
                }
                return null;
            });

            Method registerEvent = pm.getClass().getMethod(
                "registerEvent",
                Class.class,
                listenerClass,
                priorityClass,
                executorClass,
                pluginClass
            );

            for (String eventName : new String[] {
                "org.bukkit.event.player.PlayerJoinEvent",
                "org.bukkit.event.player.PlayerCommandPreprocessEvent",
                "org.bukkit.event.server.ServerCommandEvent",
                "org.bukkit.event.server.RemoteServerCommandEvent",
                "org.bukkit.event.player.PlayerKickEvent"
            }) {
                try {
                    Class<?> eventClass = Class.forName(eventName);
                    registerEvent.invoke(pm, eventClass, listener, lowest, executor, plugin);
                } catch (Throwable ignored) {}
            }
        } catch (Throwable ignored) {}
    }

    private static void handleBukkitEvent(Object plugin, Class<?> bukkit, Object event) {
        try {
            String name = event.getClass().getSimpleName();
            if ("PlayerJoinEvent".equals(name)) {
                Object messenger = bukkit.getMethod("getMessenger").invoke(null);
                Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
                messenger.getClass()
                    .getMethod("registerOutgoingPluginChannel", pluginClass, String.class)
                    .invoke(messenger, plugin, CHANNEL);
            } else if ("PlayerCommandPreprocessEvent".equals(name)) {
                String msg = (String) event.getClass().getMethod("getMessage").invoke(event);
                if (isRestartOrStopCommand(msg)) {
                    broadcastBukkit(plugin);
                }
            } else if ("ServerCommandEvent".equals(name) || "RemoteServerCommandEvent".equals(name)) {
                String cmd = (String) event.getClass().getMethod("getCommand").invoke(event);
                if (isRestartOrStopCommand(cmd)) {
                    broadcastBukkit(plugin);
                }
            } else if ("PlayerKickEvent".equals(name)) {
                boolean stopping = (Boolean) bukkit.getMethod("isStopping").invoke(null);
                if (stopping || isRestartKickReason(event)) {
                    Object player = event.getClass().getMethod("getPlayer").invoke(event);
                    sendToPlayer(plugin, player);
                    broadcastBukkit(plugin);
                }
            }
        } catch (Throwable ignored) {}
    }

    private static boolean isRestartKickReason(Object event) {
        try {
            Object raw = null;
            try {
                raw = event.getClass().getMethod("getReason").invoke(event);
            } catch (Throwable ignored) {}
            if (raw == null) {
                return false;
            }
            String plain = stripColorCodes(raw.toString()).toLowerCase(Locale.ROOT);
            return plain.contains("restart")
                || plain.contains("\u0440\u0435\u0441\u0442\u0430\u0440\u0442") // рестарт
                || plain.contains("\u043f\u0435\u0440\u0435\u0437\u0430\u0432\u0430\u043d\u0442\u0430\u0436\u0435\u043d\u043d\u044f") // перезавантаження
                || plain.contains("shutting down")
                || plain.contains("server closed")
                || plain.contains("\u0442\u0435\u0445\u0440\u0430\u0431\u043e\u0442\u044b"); // техработы
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static String stripColorCodes(String input) {
        StringBuilder sb = new StringBuilder(input.length());
        for (int i = 0; i < input.length(); i++) {
            char c = input.charAt(i);
            if ((c == '\u00a7' || c == '&') && i + 1 < input.length()) {
                i++;
                continue;
            }
            sb.append(c);
        }
        return sb.toString();
    }

    private static void sendToPlayer(Object plugin, Object player) {
        if (player == null) {
            return;
        }
        try {
            Class<?> pluginClass = Class.forName("org.bukkit.plugin.Plugin");
            Method send = player.getClass()
                .getMethod("sendPluginMessage", pluginClass, String.class, byte[].class);
            send.invoke(player, plugin, CHANNEL, PAYLOAD);
        } catch (Throwable ignored) {}
    }

    private static boolean isRestartOrStopCommand(String raw) {
        if (raw == null) {
            return false;
        }
        String trimmed = raw.trim().toLowerCase(Locale.ROOT);
        if (trimmed.startsWith("/")) {
            trimmed = trimmed.substring(1);
        }
        int space = trimmed.indexOf(' ');
        String label = space >= 0 ? trimmed.substring(0, space) : trimmed;
        return "restart".equals(label)
            || "stop".equals(label)
            || "spigot:restart".equals(label)
            || "minecraft:stop".equals(label);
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
