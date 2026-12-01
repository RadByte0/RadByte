package dev.radbyte.bridge;

/** Fabric server entrypoint for RadBridge. */
public final class RadBridgeFabric {
    private RadBridgeFabric() {}

    public static void onInitializeServer() {
        RestartBroadcaster.registerShutdownHook();
    }
}
