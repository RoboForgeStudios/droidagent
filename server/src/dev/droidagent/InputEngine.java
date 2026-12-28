package dev.droidagent;

import android.content.ClipData;
import android.os.Build;
import android.os.IBinder;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.lang.reflect.Method;

/** Direct InputManagerGlobal/InputManager event injection with live pointer drag & wheel scroll. */
public final class InputEngine {

    private static final int INJECT_MODE_ASYNC = 0;
    private static final int INJECT_MODE_WAIT_FOR_FINISH = 2;

    private final Object inputManager;
    private final Method injectMethod;
    private final Method setDisplayIdMethod;
    private final KeyCharacterMap keyCharMap;

    private long activeDownTime = 0;

    public InputEngine() throws Exception {
        Object im = null;
        if (Build.VERSION.SDK_INT >= 34) {
            try {
                Class<?> img = Class.forName("android.hardware.input.InputManagerGlobal");
                im = img.getDeclaredMethod("getInstance").invoke(null);
            } catch (Throwable ignored) {}
        }
        if (im == null) {
            Class<?> imCls = Class.forName("android.hardware.input.InputManager");
            im = imCls.getDeclaredMethod("getInstance").invoke(null);
        }
        this.inputManager = im;
        this.injectMethod = im.getClass().getMethod("injectInputEvent", InputEvent.class, int.class);

        Method setDisp = null;
        try {
            setDisp = InputEvent.class.getMethod("setDisplayId", int.class);
        } catch (Throwable ignored) {}
        this.setDisplayIdMethod = setDisp;
        this.keyCharMap = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
    }

    public boolean inject(InputEvent event, int displayId, int mode) {
        if (setDisplayIdMethod != null && displayId != 0) {
            try {
                setDisplayIdMethod.invoke(event, displayId);
            } catch (Throwable ignored) {}
        }
        try {
            Object res = injectMethod.invoke(inputManager, event, mode);
            return Boolean.TRUE.equals(res);
        } catch (Throwable t) {
            return false;
        }
    }

    /** Continuous live touch for scrcpy-level interactive mouse drag/scroll. */
    public synchronized boolean touchEvent(String action, float x, float y, int displayId) {
        long now = SystemClock.uptimeMillis();
        int act;
        float pressure = 1.0f;
        if ("down".equals(action)) {
            activeDownTime = now;
            act = MotionEvent.ACTION_DOWN;
        } else if ("move".equals(action)) {
            if (activeDownTime == 0) activeDownTime = now;
            act = MotionEvent.ACTION_MOVE;
        } else {
            if (activeDownTime == 0) activeDownTime = now;
            act = MotionEvent.ACTION_UP;
            pressure = 0.0f;
        }
        boolean ok = injectTouch(activeDownTime, now, act, x, y, pressure, displayId, INJECT_MODE_ASYNC);
        if (act == MotionEvent.ACTION_UP) {
            activeDownTime = 0;
        }
        return ok;
    }

    public boolean scroll(float x, float y, float hScroll, float vScroll, int displayId) {
        long now = SystemClock.uptimeMillis();
        MotionEvent.PointerProperties[] props = new MotionEvent.PointerProperties[1];
        props[0] = new MotionEvent.PointerProperties();
        props[0].id = 0;
        props[0].toolType = MotionEvent.TOOL_TYPE_MOUSE;

        MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[1];
        coords[0] = new MotionEvent.PointerCoords();
        coords[0].x = x;
        coords[0].y = y;
        coords[0].setAxisValue(MotionEvent.AXIS_HSCROLL, hScroll);
        coords[0].setAxisValue(MotionEvent.AXIS_VSCROLL, vScroll);

        MotionEvent ev = MotionEvent.obtain(
                now, now, MotionEvent.ACTION_SCROLL,
                1, props, coords,
                0, 0, 1.0f, 1.0f,
                0, 0, InputDevice.SOURCE_MOUSE, 0
        );
        try {
            return inject(ev, displayId, INJECT_MODE_ASYNC);
        } finally {
            ev.recycle();
        }
    }

    public boolean tap(float x, float y, int durationMs, int times, int delayMs, int displayId) {
        if (durationMs < 1) durationMs = 40;
        if (times < 1) times = 1;
        boolean ok = true;
        for (int i = 0; i < times; i++) {
            long down = SystemClock.uptimeMillis();
            ok &= injectTouch(down, down, MotionEvent.ACTION_DOWN, x, y, 1.0f, displayId, INJECT_MODE_WAIT_FOR_FINISH);
            SystemClock.sleep(durationMs);
            long up = SystemClock.uptimeMillis();
            ok &= injectTouch(down, up, MotionEvent.ACTION_UP, x, y, 0.0f, displayId, INJECT_MODE_WAIT_FOR_FINISH);
            if (i + 1 < times && delayMs > 0) {
                SystemClock.sleep(delayMs);
            }
        }
        return ok;
    }

    public boolean swipe(float x1, float y1, float x2, float y2, int durationMs, int displayId) {
        if (durationMs < 20) durationMs = 20;
        int steps = Math.max(4, durationMs / 16);
        long down = SystemClock.uptimeMillis();
        boolean ok = injectTouch(down, down, MotionEvent.ACTION_DOWN, x1, y1, 1.0f, displayId, INJECT_MODE_WAIT_FOR_FINISH);
        for (int s = 1; s < steps; s++) {
            float t = (float) s / (float) steps;
            float cx = x1 + (x2 - x1) * t;
            float cy = y1 + (y2 - y1) * t;
            long target = down + (long) (durationMs * t);
            long wait = target - SystemClock.uptimeMillis();
            if (wait > 0) SystemClock.sleep(wait);
            ok &= injectTouch(down, SystemClock.uptimeMillis(), MotionEvent.ACTION_MOVE, cx, cy, 1.0f, displayId, INJECT_MODE_ASYNC);
        }
        long waitEnd = (down + durationMs) - SystemClock.uptimeMillis();
        if (waitEnd > 0) SystemClock.sleep(waitEnd);
        ok &= injectTouch(down, SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, x2, y2, 0.0f, displayId, INJECT_MODE_WAIT_FOR_FINISH);
        return ok;
    }

    public boolean key(int keycode, int metaState, int displayId) {
        long now = SystemClock.uptimeMillis();
        KeyEvent down = new KeyEvent(now, now, KeyEvent.ACTION_DOWN, keycode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        KeyEvent up = new KeyEvent(now, SystemClock.uptimeMillis(), KeyEvent.ACTION_UP, keycode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        return inject(down, displayId, INJECT_MODE_WAIT_FOR_FINISH)
                & inject(up, displayId, INJECT_MODE_WAIT_FOR_FINISH);
    }

    /**
     * Set Android system clipboard text (full UTF-8, Cyrillic, newlines, emoji, #hashtags)
     * via IClipboard binder reflection across Android API 26-37+.
     */
    public boolean setClipboard(String text) {
        try {
            Class<?> sm = Class.forName("android.os.ServiceManager");
            IBinder binder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "clipboard");
            if (binder == null) return false;
            Class<?> stub = Class.forName("android.content.IClipboard$Stub");
            Object svc = stub.getMethod("asInterface", IBinder.class).invoke(null, binder);
            if (svc == null) return false;

            ClipData clip = ClipData.newPlainText("droidagent", text != null ? text : "");
            String pkg = "com.android.shell";
            int userId = 0;
            int deviceId = 0;

            for (Method m : svc.getClass().getMethods()) {
                if (!"setPrimaryClip".equals(m.getName())) continue;
                Class<?>[] pt = m.getParameterTypes();
                try {
                    if (pt.length == 2 && pt[0] == ClipData.class && pt[1] == String.class) {
                        m.invoke(svc, clip, pkg);
                        return true;
                    } else if (pt.length == 3 && pt[0] == ClipData.class && pt[1] == String.class && pt[2] == int.class) {
                        m.invoke(svc, clip, pkg, userId);
                        return true;
                    } else if (pt.length == 4 && pt[0] == ClipData.class && pt[1] == String.class && pt[2] == String.class && pt[3] == int.class) {
                        m.invoke(svc, clip, pkg, null, userId);
                        return true;
                    } else if (pt.length == 5 && pt[0] == ClipData.class && pt[1] == String.class && pt[2] == String.class && pt[3] == int.class && pt[4] == int.class) {
                        m.invoke(svc, clip, pkg, null, userId, deviceId);
                        return true;
                    } else if (pt.length == 6 && pt[0] == ClipData.class && pt[1] == String.class && pt[2] == String.class && pt[3] == int.class && pt[4] == int.class && pt[5] == boolean.class) {
                        m.invoke(svc, clip, pkg, null, userId, deviceId, true);
                        return true;
                    }
                } catch (Throwable ignored) {}
            }
        } catch (Throwable ignored) {}
        return false;
    }

    public boolean text(String text, int displayId) {
        if (text == null || text.isEmpty()) return true;
        KeyEvent[] events = keyCharMap.getEvents(text.toCharArray());
        if (events == null) {
            return false;
        }
        boolean ok = true;
        for (KeyEvent e : events) {
            ok &= inject(e, displayId, INJECT_MODE_WAIT_FOR_FINISH);
        }
        return ok;
    }

    private boolean injectTouch(long downTime, long eventTime, int action, float x, float y,
                                float pressure, int displayId, int mode) {
        MotionEvent.PointerProperties[] props = new MotionEvent.PointerProperties[1];
        props[0] = new MotionEvent.PointerProperties();
        props[0].id = 0;
        props[0].toolType = MotionEvent.TOOL_TYPE_FINGER;

        MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[1];
        coords[0] = new MotionEvent.PointerCoords();
        coords[0].x = x;
        coords[0].y = y;
        coords[0].pressure = pressure;
        coords[0].size = 1.0f;

        MotionEvent ev = MotionEvent.obtain(
                downTime, eventTime, action,
                1, props, coords,
                0, 0, 1.0f, 1.0f,
                0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0
        );
        try {
            return inject(ev, displayId, mode);
        } finally {
            ev.recycle();
        }
    }
}
