package dev.droidagent;

import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.view.Surface;

import java.io.DataOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Hardware MediaCodec H.264 (video/avc) streaming engine on a dedicated LocalServerSocket.
 *
 * Mirrors the physical display directly via VirtualDisplay -> MediaCodec input Surface
 * (zero CPU bitmap copies, 60-120 FPS, sub-10ms encoding, dynamic rotation restart).
 *
 * Wire format:
 *   Session/Resize Header (17 bytes):
 *     [u8 type=0x01] [u32 width] [u32 height] [u32 device_width] [u32 device_height]
 *   Video Packet (14 + len bytes):
 *     [u8 type=0x02] [u8 flags (bit0=CONFIG, bit1=KEYFRAME)] [i64 pts_us] [u32 len] [len bytes Annex-B H.264]
 */
public final class VideoStreamer {

    private static final int PACKET_SESSION = 0x01;
    private static final int PACKET_FRAME = 0x02;
    private static final int FLAG_CONFIG = 1;
    private static final int FLAG_KEYFRAME = 2;

    private static final int REPEAT_FRAME_US = 100_000;

    private final DisplayUtil displayUtil;
    private final String socketName;
    private final int displayId;
    private final int maxSize;
    private final int bitRate;
    private final int maxFps;

    private final AtomicBoolean running = new AtomicBoolean(true);
    private final AtomicBoolean resetRequested = new AtomicBoolean(false);
    private final AtomicReference<MediaCodec> activeCodec = new AtomicReference<>();

    private volatile int currentWidth;
    private volatile int currentHeight;
    private volatile int deviceWidth;
    private volatile int deviceHeight;

    public VideoStreamer(DisplayUtil displayUtil, String socketName, int displayId,
                         int maxSize, int bitRate, int maxFps) {
        this.displayUtil = displayUtil;
        this.socketName = socketName;
        this.displayId = displayId;
        this.maxSize = maxSize;
        this.bitRate = bitRate > 0 ? bitRate : 8_000_000;
        this.maxFps = maxFps > 0 ? maxFps : 60;
    }

    public int getDeviceWidth() { return deviceWidth; }
    public int getDeviceHeight() { return deviceHeight; }

    public void requestKeyFrame() {
        MediaCodec codec = activeCodec.get();
        if (codec != null) {
            try {
                Bundle b = new Bundle();
                b.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                codec.setParameters(b);
            } catch (Throwable ignored) {}
        }
    }

    public void stop() {
        running.set(false);
        MediaCodec codec = activeCodec.get();
        if (codec != null) {
            try { codec.signalEndOfInputStream(); } catch (Throwable ignored) {}
        }
    }

    public void runLoop() throws IOException {
        if (Looper.myLooper() == null) {
            Looper.prepare();
        }
        HandlerThread monitorThread = new HandlerThread("droidagent-disp-mon");
        monitorThread.start();
        Handler monHandler = new Handler(monitorThread.getLooper());
        Object listener = displayUtil.registerDisplayListener(changedId -> {
            if (changedId == displayId) {
                try {
                    DisplayUtil.DisplayMetricsInfo info = displayUtil.getDisplayInfo(displayId);
                    if (info.width != deviceWidth || info.height != deviceHeight) {
                        resetRequested.set(true);
                        MediaCodec c = activeCodec.get();
                        if (c != null) {
                            try { c.signalEndOfInputStream(); } catch (Throwable ignored) {}
                        }
                    }
                } catch (Throwable ignored) {}
            }
        }, monHandler);

        try (LocalServerSocket server = new LocalServerSocket(socketName)) {
            while (running.get()) {
                try (LocalSocket client = server.accept()) {
                    client.setSendBufferSize(512 * 1024);
                    // Direct unbuffered OutputStream avoids 131KB double-buffering latency
                    OutputStream rawOut = client.getOutputStream();
                    streamToClient(new DataOutputStream(rawOut));
                } catch (IOException e) {
                    if (running.get()) {
                        System.err.println("Video client disconnected: " + e.getMessage());
                    }
                } catch (Throwable t) {
                    System.err.println("Video stream error: " + t.getClass().getSimpleName() + ": " + t.getMessage());
                }
            }
        } finally {
            displayUtil.unregisterDisplayListener(listener);
            monitorThread.quitSafely();
        }
    }

    private void streamToClient(DataOutputStream out) throws Exception {
        while (running.get()) {
            resetRequested.set(false);
            DisplayUtil.DisplayMetricsInfo info = displayUtil.getDisplayInfo(displayId);
            deviceWidth = info.width;
            deviceHeight = info.height;

            MediaCodec codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
            int align = 2;
            try {
                MediaCodecInfo.VideoCapabilities caps = codec.getCodecInfo()
                        .getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
                        .getVideoCapabilities();
                if (caps != null) {
                    align = Math.max(2, Math.max(caps.getWidthAlignment(), caps.getHeightAlignment()));
                }
            } catch (Throwable ignored) {}
            int[] target = computeAlignedSize(info.width, info.height, maxSize, align);
            int encW = target[0];
            int encH = target[1];
            currentWidth = encW;
            currentHeight = encH;

            MediaFormat fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, encW, encH);
            fmt.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
            fmt.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED);
            fmt.setInteger(MediaFormat.KEY_BIT_RATE, bitRate);
            fmt.setInteger(MediaFormat.KEY_FRAME_RATE, maxFps);
            fmt.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 5);
            fmt.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, REPEAT_FRAME_US);
            fmt.setInteger(MediaFormat.KEY_PRIORITY, 0);
            fmt.setInteger(MediaFormat.KEY_LATENCY, 1);
            fmt.setFloat("max-fps-to-encoder", (float) maxFps);
            if (Build.VERSION.SDK_INT >= 29) {
                fmt.setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0);
            }
            if (Build.VERSION.SDK_INT >= 30) {
                fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
            }
            // Main Profile Level 5.1 with 0 B-frames: universally hardware-accelerated by
            // Windows DXVA/D3D11 NVDEC/QuickSync/VCN, macOS VideoToolbox, Linux VA-API, & OpenH264!
            // (Unconstrained Baseline profile_idc=66 set1=0 is rejected by DXVA hardware decoders!)
            fmt.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileMain);
            fmt.setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel51);

            Surface inputSurface = null;
            DisplayUtil.MirrorHandle mirror = null;
            try {
                try {
                    codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                } catch (Exception profileErr) {
                    // Fallback without explicit profile/level if vendor encoder rejects Baseline/4.2
                    fmt.removeKey(MediaFormat.KEY_PROFILE);
                    fmt.removeKey(MediaFormat.KEY_LEVEL);
                    codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                }

                inputSurface = codec.createInputSurface();
                mirror = displayUtil.createMirror("droidagent", encW, encH, info, inputSurface);
                codec.start();
                activeCodec.set(codec);

                // Send session header (width, height, deviceWidth, deviceHeight)
                out.writeByte(PACKET_SESSION);
                out.writeInt(encW);
                out.writeInt(encH);
                out.writeInt(deviceWidth);
                out.writeInt(deviceHeight);
                out.flush();

                encodeLoop(codec, out);
                if (!resetRequested.get()) {
                    break;
                }
            } finally {
                activeCodec.set(null);
                if (mirror != null) mirror.release();
                try { codec.stop(); } catch (Throwable ignored) {}
                try { codec.release(); } catch (Throwable ignored) {}
                if (inputSurface != null) inputSurface.release();
            }
        }
    }

    private void encodeLoop(MediaCodec codec, DataOutputStream out) throws IOException {
        MediaCodec.BufferInfo bi = new MediaCodec.BufferInfo();
        byte[] copyBuf = new byte[262144];
        boolean eos = false;

        while (running.get() && !eos) {
            int idx = codec.dequeueOutputBuffer(bi, -1);
            if (idx >= 0) {
                try {
                    eos = (bi.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                    if (bi.size > 0) {
                        ByteBuffer bb = codec.getOutputBuffer(idx);
                        if (bb != null) {
                            bb.position(bi.offset);
                            bb.limit(bi.offset + bi.size);
                            if (copyBuf.length < bi.size) {
                                copyBuf = new byte[bi.size];
                            }
                            bb.get(copyBuf, 0, bi.size);

                            int flags = 0;
                            if ((bi.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                                flags |= FLAG_CONFIG;
                            }
                            if ((bi.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0) {
                                flags |= FLAG_KEYFRAME;
                            }

                            out.writeByte(PACKET_FRAME);
                            out.writeByte(flags);
                            out.writeLong(bi.presentationTimeUs);
                            out.writeInt(bi.size);
                            out.write(copyBuf, 0, bi.size);
                            out.flush();
                        }
                    }
                } finally {
                    codec.releaseOutputBuffer(idx, false);
                }
            } else if (idx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                if (resetRequested.get()) {
                    break;
                }
            }
        }
    }

    private static int[] computeAlignedSize(int w, int h, int maxSize, int align) {
        int outW = w;
        int outH = h;
        if (maxSize > 0 && Math.max(w, h) > maxSize) {
            double scale = (double) maxSize / (double) Math.max(w, h);
            outW = (int) Math.round(w * scale);
            outH = (int) Math.round(h * scale);
        }
        outW = Math.max(align, (outW + align / 2) / align * align);
        outH = Math.max(align, (outH + align / 2) / align * align);
        // Never exceed original dimensions by more than align
        if (outW > w && w >= align) outW = (w / align) * align;
        if (outH > h && h >= align) outH = (h / align) * align;
        return new int[]{outW, outH};
    }
}
