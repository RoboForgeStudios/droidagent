package dev.droidagent;

import android.app.UiAutomation;
import android.graphics.Bitmap;
import android.os.Build;
import android.os.SystemClock;

import java.io.ByteArrayOutputStream;
import java.lang.reflect.Method;

/**
 * Fast in-process frame capture via UiAutomation.takeScreenshot([displayId])
 * with downscaling, JPEG encoding, frame_id tracking, and lightweight luma diff.
 */
public final class ScreenEngine {

    public static final class Frame {
        public final long frameId;
        public final long tsMs;
        public final int width;
        public final int height;
        public final int deviceWidth;
        public final int deviceHeight;
        public final double changedRatio;
        public final long elapsedMs;
        public final byte[] jpeg;

        Frame(long frameId, long tsMs, int width, int height,
              int deviceWidth, int deviceHeight, double changedRatio,
              long elapsedMs, byte[] jpeg) {
            this.frameId = frameId;
            this.tsMs = tsMs;
            this.width = width;
            this.height = height;
            this.deviceWidth = deviceWidth;
            this.deviceHeight = deviceHeight;
            this.changedRatio = changedRatio;
            this.elapsedMs = elapsedMs;
            this.jpeg = jpeg;
        }
    }

    private static final int DIFF_SIZE = 32;

    private final UiEngine uiEngine;
    private long frameId;
    private byte[] prevLuma;
    private int lastDeviceW;
    private int lastDeviceH;
    private final Method takeScreenshotDisplayMethod;

    public ScreenEngine(UiEngine uiEngine) {
        this.uiEngine = uiEngine;
        Method m = null;
        if (Build.VERSION.SDK_INT >= 34) {
            try {
                m = UiAutomation.class.getMethod("takeScreenshot", int.class);
            } catch (Throwable ignored) {}
        }
        this.takeScreenshotDisplayMethod = m;
    }

    public long getFrameId() { return frameId; }
    public int getLastDeviceWidth() { return lastDeviceW; }
    public int getLastDeviceHeight() { return lastDeviceH; }

    public synchronized Frame grab(int displayId, int quality, int maxSize) {
        long t0 = SystemClock.elapsedRealtime();
        if (quality < 10) quality = 10;
        if (quality > 100) quality = 100;

        UiAutomation ua = uiEngine.getAutomation();
        if (ua == null) return null;

        Bitmap raw = captureBitmap(ua, displayId);
        if (raw == null) return null;

        int devW = raw.getWidth();
        int devH = raw.getHeight();
        lastDeviceW = devW;
        lastDeviceH = devH;

        Bitmap outBmp = raw;
        if (maxSize > 0 && Math.max(devW, devH) > maxSize) {
            float scale = (float) maxSize / (float) Math.max(devW, devH);
            int nw = Math.max(1, Math.round(devW * scale));
            int nh = Math.max(1, Math.round(devH * scale));
            outBmp = Bitmap.createScaledBitmap(raw, nw, nh, true);
        }

        double changed = computeDiff(outBmp);
        ByteArrayOutputStream baos = new ByteArrayOutputStream(32768);
        outBmp.compress(Bitmap.CompressFormat.JPEG, quality, baos);
        byte[] jpeg = baos.toByteArray();

        int outW = outBmp.getWidth();
        int outH = outBmp.getHeight();
        if (outBmp != raw) outBmp.recycle();
        raw.recycle();

        frameId++;
        long elapsed = SystemClock.elapsedRealtime() - t0;
        return new Frame(frameId, System.currentTimeMillis(), outW, outH, devW, devH, changed, elapsed, jpeg);
    }

    private Bitmap captureBitmap(UiAutomation ua, int displayId) {
        if (takeScreenshotDisplayMethod != null && displayId != 0) {
            try {
                Object res = takeScreenshotDisplayMethod.invoke(ua, displayId);
                if (res instanceof Bitmap) return (Bitmap) res;
            } catch (Throwable ignored) {}
        }
        return ua.takeScreenshot();
    }

    private double computeDiff(Bitmap bmp) {
        Bitmap small = Bitmap.createScaledBitmap(bmp, DIFF_SIZE, DIFF_SIZE, false);
        int[] px = new int[DIFF_SIZE * DIFF_SIZE];
        small.getPixels(px, 0, DIFF_SIZE, 0, 0, DIFF_SIZE, DIFF_SIZE);
        small.recycle();

        byte[] luma = new byte[DIFF_SIZE * DIFF_SIZE];
        int changedCount = 0;
        for (int i = 0; i < px.length; i++) {
            int c = px[i];
            int r = (c >> 16) & 0xFF;
            int g = (c >> 8) & 0xFF;
            int b = c & 0xFF;
            int y = (r * 30 + g * 59 + b * 11) / 100;
            luma[i] = (byte) y;
            if (prevLuma != null && Math.abs((prevLuma[i] & 0xFF) - y) > 12) {
                changedCount++;
            }
        }
        double ratio = prevLuma == null ? 1.0 : (double) changedCount / (double) px.length;
        prevLuma = luma;
        return Math.round(ratio * 10000.0) / 10000.0;
    }
}
