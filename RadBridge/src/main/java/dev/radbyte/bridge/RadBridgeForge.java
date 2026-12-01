package dev.radbyte.bridge;

/** Forge / NeoForge entrypoint for RadBridge. */
public final class RadBridgeForge {
    public RadBridgeForge() {
        RestartBroadcaster.registerShutdownHook();
    }
}
