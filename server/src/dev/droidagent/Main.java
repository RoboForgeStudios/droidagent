package dev.droidagent;

import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Build;
import android.os.SystemClock;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Dual-socket on-device server:
 *   1) Video socket  (--video-socket): hardware MediaCodec H.264 stream (60 FPS, zero-copy Surface)
 *   2) Control socket (--ctrl-socket): NDJSON RPC for live touch/scroll/key, warm UiAutomation,
 *      displayId-isolated UI tree, semantic node actions, dialog handling & Compose audit.
 */
public final class Main {

    private static final String VERSION = "2.0.0";

    private final UiEngine ui = new UiEngine();
    private final InputEngine input;
    private final DisplayUtil displayUtil;
    private final VideoStreamer video;
    private final int defaultDisplayId;

    private Main(String videoSocket, int displayId, int maxSize, int bitRate, int maxFps) throws Exception {
        this.defaultDisplayId = displayId;
        this.input = new InputEngine();
        this.displayUtil = new DisplayUtil();
        this.video = new VideoStreamer(displayUtil, videoSocket, displayId, maxSize, bitRate, maxFps);
    }

    public static void main(String[] args) throws Exception {
        String videoSock = "droidagent_video";
        String ctrlSock = "droidagent_ctrl";
        int displayId = 0;
        int maxSize = 0;
        int bitRate = 8_000_000;
        int maxFps = 60;

        for (String a : args) {
            if (a.startsWith("--video-socket=")) videoSock = a.substring("--video-socket=".length());
            else if (a.startsWith("--ctrl-socket=")) ctrlSock = a.substring("--ctrl-socket=".length());
            else if (a.startsWith("--display-id=")) displayId = Integer.parseInt(a.substring("--display-id=".length()));
            else if (a.startsWith("--max-size=")) maxSize = Integer.parseInt(a.substring("--max-size=".length()));
            else if (a.startsWith("--bit-rate=")) bitRate = Integer.parseInt(a.substring("--bit-rate=".length()));
            else if (a.startsWith("--max-fps=")) maxFps = Integer.parseInt(a.substring("--max-fps=".length()));
        }

        Main server = new Main(videoSock, displayId, maxSize, bitRate, maxFps);
        server.run(videoSock, ctrlSock);
    }

    private void run(String videoSock, String ctrlSock) throws Exception {
        DisplayUtil.DisplayMetricsInfo info = displayUtil.getDisplayInfo(defaultDisplayId);

        Thread videoThread = new Thread(() -> {
            try {
                video.runLoop();
            } catch (Throwable t) {
                System.err.println("Video thread exited: " + t.getMessage());
            }
        }, "droidagent-video");
        videoThread.setPriority(Thread.MAX_PRIORITY);
        videoThread.setDaemon(true);
        videoThread.start();

        // Give video LocalServerSocket a brief moment to bind
        SystemClock.sleep(30);

        try (LocalServerSocket server = new LocalServerSocket(ctrlSock)) {
            System.out.println("DROIDAGENT_READY video=" + videoSock
                    + " ctrl=" + ctrlSock
                    + " width=" + info.width
                    + " height=" + info.height
                    + " display_id=" + defaultDisplayId
                    + " version=" + VERSION);
            System.out.flush();

            while (true) {
                try (LocalSocket client = server.accept()) {
                    serveClient(client);
                } catch (Throwable t) {
                    System.err.println("Ctrl client error: " + t.getMessage());
                }
            }
        } finally {
            video.stop();
            ui.close();
        }
    }

    private void serveClient(LocalSocket client) throws IOException {
        BufferedReader reader = new BufferedReader(
                new InputStreamReader(client.getInputStream(), StandardCharsets.UTF_8), 65536);
        OutputStream out = client.getOutputStream();

        String line;
        while ((line = reader.readLine()) != null) {
            line = line.trim();
            if (line.isEmpty()) continue;
            try {
                Map<String, Object> req = JsonUtil.parseObject(line);
                handle(req, out);
            } catch (Throwable t) {
                Map<String, Object> err = new LinkedHashMap<>();
                err.put("ok", false);
                err.put("error", "INTERNAL");
                err.put("message", t.getClass().getSimpleName() + ": " + t.getMessage());
                sendJson(out, err, null);
            }
        }
    }

    private void handle(Map<String, Object> req, OutputStream out) throws IOException {
        Object id = req.get("id");
        String cmd = JsonUtil.getStr(req, "cmd", "");
        int displayId = JsonUtil.getInt(req, "display_id", defaultDisplayId);

        Map<String, Object> resp = new LinkedHashMap<>();
        if (id != null) resp.put("id", id);

        switch (cmd) {
            case "ping":
            case "action.sync": {
                resp.put("ok", true);
                resp.put("ts_ns", SystemClock.elapsedRealtimeNanos());
                sendJson(out, resp, null);
                return;
            }
            case "video.keyframe": {
                video.requestKeyFrame();
                resp.put("ok", true);
                sendJson(out, resp, null);
                return;
            }
            case "device.info": {
                int w = video.getDeviceWidth();
                int h = video.getDeviceHeight();
                if (w == 0 || h == 0) {
                    try {
                        DisplayUtil.DisplayMetricsInfo info = displayUtil.getDisplayInfo(displayId);
                        w = info.width;
                        h = info.height;
                    } catch (Throwable ignored) {}
                }
                resp.put("ok", true);
                resp.put("version", VERSION);
                resp.put("sdk", Build.VERSION.SDK_INT);
                resp.put("release", Build.VERSION.RELEASE);
                resp.put("model", Build.MODEL);
                resp.put("manufacturer", Build.MANUFACTURER);
                resp.put("width", w);
                resp.put("height", h);
                resp.put("display_id", displayId);
                resp.put("package", ui.getLastPackage());
                resp.put("activity", ui.getLastActivity());
                sendJson(out, resp, null);
                return;
            }
            case "ui.dump": {
                int maxNodes = JsonUtil.getInt(req, "max_nodes", 250);
                int maxDepth = JsonUtil.getInt(req, "max_depth", 25);
                boolean includeInv = JsonUtil.getBool(req, "include_invisible", false);
                Map<String, Object> tree = ui.dumpUiTree(displayId, maxNodes, maxDepth, includeInv);
                resp.put("ok", true);
                resp.put("ui_tree", tree);
                sendJson(out, resp, null);
                return;
            }
            case "node.find": {
                List<Map<String, Object>> found = ui.findNodes(
                        displayId,
                        JsonUtil.getStr(req, "text", ""),
                        JsonUtil.getStr(req, "desc", ""),
                        JsonUtil.getStr(req, "rid", ""),
                        JsonUtil.getStr(req, "cls", ""),
                        JsonUtil.getBool(req, "exact", false),
                        JsonUtil.getBool(req, "clickable_only", false)
                );
                resp.put("ok", true);
                resp.put("count", found.size());
                resp.put("matches", found);
                sendJson(out, resp, null);
                return;
            }
            case "node.tap": {
                int timeoutMs = JsonUtil.getInt(req, "timeout_ms", 0);
                long deadline = SystemClock.elapsedRealtime() + timeoutMs;
                List<Map<String, Object>> found;
                while (true) {
                    found = ui.findNodes(
                            displayId,
                            JsonUtil.getStr(req, "text", ""),
                            JsonUtil.getStr(req, "desc", ""),
                            JsonUtil.getStr(req, "rid", ""),
                            JsonUtil.getStr(req, "cls", ""),
                            JsonUtil.getBool(req, "exact", false),
                            JsonUtil.getBool(req, "clickable_only", false)
                    );
                    if (!found.isEmpty() || SystemClock.elapsedRealtime() >= deadline) break;
                    SystemClock.sleep(80);
                }
                if (found.isEmpty()) {
                    resp.put("ok", false);
                    resp.put("error", "NODE_NOT_FOUND");
                    sendJson(out, resp, null);
                    return;
                }
                int idx = Math.min(JsonUtil.getInt(req, "index", 0), found.size() - 1);
                Map<String, Object> target = found.get(Math.max(0, idx));
                @SuppressWarnings("unchecked")
                List<Object> center = (List<Object>) target.get("center");
                int cx = ((Number) center.get(0)).intValue();
                int cy = ((Number) center.get(1)).intValue();
                boolean ok = input.tap(cx, cy, JsonUtil.getInt(req, "duration_ms", 40), 1, 0, displayId);
                resp.put("ok", ok);
                resp.put("x", cx);
                resp.put("y", cy);
                resp.put("node", target);
                sendJson(out, resp, null);
                return;
            }
            case "node.type": {
                String value = JsonUtil.getStr(req, "value", "");
                boolean ok = ui.setTextOnNode(
                        displayId,
                        JsonUtil.getStr(req, "rid", ""),
                        JsonUtil.getStr(req, "desc", ""),
                        JsonUtil.getStr(req, "text", ""),
                        value
                );
                if (!ok) ok = ui.replaceFocusedText(displayId, value);
                if (!ok) ok = input.text(value, displayId);
                resp.put("ok", ok);
                sendJson(out, resp, null);
                return;
            }
            case "dialog.handle": {
                String action = JsonUtil.getStr(req, "action", "allow");
                Map<String, Object> dlg = ui.detectDialog(displayId, action);
                boolean detected = Boolean.TRUE.equals(dlg.get("detected"));
                if (detected && JsonUtil.getBool(req, "tap", true)) {
                    int cx = ((Number) dlg.get("center_x")).intValue();
                    int cy = ((Number) dlg.get("center_y")).intValue();
                    dlg.put("tapped", input.tap(cx, cy, 40, 1, 0, displayId));
                }
                resp.put("ok", true);
                resp.putAll(dlg);
                sendJson(out, resp, null);
                return;
            }
            case "input.touch": {
                boolean ok = input.touchEvent(
                        JsonUtil.getStr(req, "action", "up"),
                        (float) JsonUtil.getDouble(req, "x", 0),
                        (float) JsonUtil.getDouble(req, "y", 0),
                        displayId
                );
                if (id != null) {
                    resp.put("ok", ok);
                    sendJson(out, resp, null);
                }
                return;
            }
            case "input.scroll": {
                boolean ok = input.scroll(
                        (float) JsonUtil.getDouble(req, "x", 0),
                        (float) JsonUtil.getDouble(req, "y", 0),
                        (float) JsonUtil.getDouble(req, "h", 0),
                        (float) JsonUtil.getDouble(req, "v", 0),
                        displayId
                );
                if (id != null) {
                    resp.put("ok", ok);
                    sendJson(out, resp, null);
                }
                return;
            }
            case "input.tap": {
                boolean ok = input.tap(
                        (float) JsonUtil.getDouble(req, "x", 0),
                        (float) JsonUtil.getDouble(req, "y", 0),
                        JsonUtil.getInt(req, "duration_ms", 40),
                        JsonUtil.getInt(req, "times", 1),
                        JsonUtil.getInt(req, "delay_ms", 60),
                        displayId
                );
                resp.put("ok", ok);
                resp.put("ts_ns", SystemClock.elapsedRealtimeNanos());
                sendJson(out, resp, null);
                return;
            }
            case "input.swipe": {
                boolean ok = input.swipe(
                        (float) JsonUtil.getDouble(req, "x1", 0),
                        (float) JsonUtil.getDouble(req, "y1", 0),
                        (float) JsonUtil.getDouble(req, "x2", 0),
                        (float) JsonUtil.getDouble(req, "y2", 0),
                        JsonUtil.getInt(req, "duration_ms", 300),
                        displayId
                );
                resp.put("ok", ok);
                resp.put("ts_ns", SystemClock.elapsedRealtimeNanos());
                sendJson(out, resp, null);
                return;
            }
            case "input.key": {
                boolean ok = input.key(
                        JsonUtil.getInt(req, "keycode", 0),
                        JsonUtil.getInt(req, "meta_state", 0),
                        displayId
                );
                resp.put("ok", ok);
                resp.put("ts_ns", SystemClock.elapsedRealtimeNanos());
                sendJson(out, resp, null);
                return;
            }
            case "input.text": {
                String txt = JsonUtil.getStr(req, "text", "");
                boolean clear = JsonUtil.getBool(req, "clear", false);
                boolean ok = clear && ui.replaceFocusedText(displayId, txt);
                if (!ok) ok = input.text(txt, displayId);
                resp.put("ok", ok);
                sendJson(out, resp, null);
                return;
            }
            case "clipboard.set": {
                String txt = JsonUtil.getStr(req, "text", "");
                boolean ok = input.setClipboard(txt);
                resp.put("ok", ok);
                resp.put("len", txt.length());
                sendJson(out, resp, null);
                return;
            }
            case "input.replace_text": {
                String txt = JsonUtil.getStr(req, "text", "");
                boolean ok = ui.replaceFocusedText(displayId, txt);
                if (!ok) ok = input.text(txt, displayId);
                resp.put("ok", ok);
                sendJson(out, resp, null);
                return;
            }
            default: {
                resp.put("ok", false);
                resp.put("error", "UNKNOWN_CMD");
                resp.put("cmd", cmd);
                sendJson(out, resp, null);
            }
        }
    }

    private static void sendJson(OutputStream out, Map<String, Object> msg, byte[] bin) throws IOException {
        byte[] header = (JsonUtil.stringify(msg) + "\n").getBytes(StandardCharsets.UTF_8);
        out.write(header);
        if (bin != null && bin.length > 0) {
            out.write(bin);
        }
        out.flush();
    }
}
