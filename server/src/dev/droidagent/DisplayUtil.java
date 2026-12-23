package dev.droidagent;

import android.graphics.Rect;
import android.hardware.display.VirtualDisplay;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.view.Surface;

import java.lang.reflect.Method;
import java.lang.reflect.Proxy;

/**
 * Display introspection & VirtualDisplay mirroring via DisplayManager (Android 12–17)
 * with SurfaceControl fallback (Android 10–11).
 */
public final class DisplayUtil {

    public static final long EVENT_FLAG_DISPLAY_CHANGED = 1L << 2;

    public static final class DisplayMetricsInfo {
        public final int displayId;
        public final int width;
        public final int height;
        public final int rotation;
        public final int layerStack;
        public final int dpi;

        DisplayMetricsInfo(int displayId, int width, int height, int rotation, int layerStack, int dpi) {
            this.displayId = displayId;
            this.width = width;
            this.height = height;
            this.rotation = rotation;
            this.layerStack = layerStack;
            this.dpi = dpi;
        }
    }

    public static final class MirrorHandle {
        private VirtualDisplay vd;
        private IBinder scDisplay;

        MirrorHandle(VirtualDisplay vd, IBinder scDisplay) {
            this.vd = vd;
            this.scDisplay = scDisplay;
        }

        public void release() {
            if (vd != null) {
                try { vd.release(); } catch (Throwable ignored) {}
                vd = null;
            }
            if (scDisplay != null) {
                try {
                    Class<?> sc = Class.forName("android.view.SurfaceControl");
                    sc.getMethod("destroyDisplay", IBinder.class).invoke(null, scDisplay);
                } catch (Throwable ignored) {}
                scDisplay = null;
            }
        }
    }

    public interface DisplayChangeCallback {
        void onDisplayChanged(int displayId);
    }

    private final Object dmg;

    public DisplayUtil() throws Exception {
        Class<?> cls = Class.forName("android.hardware.display.DisplayManagerGlobal");
        this.dmg = cls.getDeclaredMethod("getInstance").invoke(null);
    }

    public DisplayMetricsInfo getDisplayInfo(int displayId) throws Exception {
        Object info = dmg.getClass().getMethod("getDisplayInfo", int.class).invoke(dmg, displayId);
        if (info == null) {
            throw new IllegalStateException("Display " + displayId + " not found");
        }
        Class<?> c = info.getClass();
        int w = c.getDeclaredField("logicalWidth").getInt(info);
        int h = c.getDeclaredField("logicalHeight").getInt(info);
        int rot = c.getDeclaredField("rotation").getInt(info);
        int ls = c.getDeclaredField("layerStack").getInt(info);
        int dpi = c.getDeclaredField("logicalDensityDpi").getInt(info);
        return new DisplayMetricsInfo(displayId, w, h, rot, ls, dpi);
    }

    /** Mirror displayId onto the given MediaCodec input Surface (zero-copy GPU path). */
    public MirrorHandle createMirror(String name, int outW, int outH, DisplayMetricsInfo info, Surface surface) throws Exception {
        try {
            Method m = android.hardware.display.DisplayManager.class.getMethod(
                    "createVirtualDisplay", String.class, int.class, int.class, int.class, Surface.class);
            VirtualDisplay vd = (VirtualDisplay) m.invoke(null, name, outW, outH, info.displayId, surface);
            if (vd != null) {
                return new MirrorHandle(vd, null);
            }
        } catch (Throwable dmErr) {
            System.err.println("DisplayManager.createVirtualDisplay failed, trying SurfaceControl: " + dmErr.getMessage());
        }

        // Fallback for older Android (10-11)
        Class<?> sc = Class.forName("android.view.SurfaceControl");
        boolean secure = Build.VERSION.SDK_INT < 30;
        IBinder display = (IBinder) sc.getMethod("createDisplay", String.class, boolean.class).invoke(null, name, secure);
        sc.getMethod("openTransaction").invoke(null);
        try {
            sc.getMethod("setDisplaySurface", IBinder.class, Surface.class).invoke(null, display, surface);
            sc.getMethod("setDisplayProjection", IBinder.class, int.class, Rect.class, Rect.class)
                    .invoke(null, display, 0, new Rect(0, 0, info.width, info.height), new Rect(0, 0, outW, outH));
            sc.getMethod("setDisplayLayerStack", IBinder.class, int.class).invoke(null, display, info.layerStack);
        } finally {
            sc.getMethod("closeTransaction").invoke(null);
        }
        return new MirrorHandle(null, display);
    }

    public Object registerDisplayListener(DisplayChangeCallback cb, Handler handler) {
        try {
            Class<?> listenerCls = Class.forName("android.hardware.display.DisplayManager$DisplayListener");
            Object proxy = Proxy.newProxyInstance(
                    ClassLoader.getSystemClassLoader(),
                    new Class<?>[]{listenerCls},
                    (p, method, args) -> {
                        if ("onDisplayChanged".equals(method.getName()) && args != null && args.length == 1) {
                            cb.onDisplayChanged((Integer) args[0]);
                        }
                        if ("toString".equals(method.getName())) {
                            return "DroidAgentDisplayListener";
                        }
                        return null;
                    }
            );
            try {
                dmg.getClass().getMethod("registerDisplayListener", listenerCls, Handler.class, long.class, String.class)
                        .invoke(dmg, proxy, handler, EVENT_FLAG_DISPLAY_CHANGED, "com.android.shell");
            } catch (NoSuchMethodException e) {
                try {
                    dmg.getClass().getMethod("registerDisplayListener", listenerCls, Handler.class, long.class)
                            .invoke(dmg, proxy, handler, EVENT_FLAG_DISPLAY_CHANGED);
                } catch (NoSuchMethodException e2) {
                    dmg.getClass().getMethod("registerDisplayListener", listenerCls, Handler.class)
                            .invoke(dmg, proxy, handler);
                }
            }
            return proxy;
        } catch (Throwable t) {
            return null;
        }
    }

    public void unregisterDisplayListener(Object proxy) {
        if (proxy == null) return;
        try {
            Class<?> listenerCls = Class.forName("android.hardware.display.DisplayManager$DisplayListener");
            dmg.getClass().getMethod("unregisterDisplayListener", listenerCls).invoke(dmg, proxy);
        } catch (Throwable ignored) {}
    }
}
