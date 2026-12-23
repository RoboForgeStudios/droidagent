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
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Entry point invoked via:
 *   adb shell CLASSPATH=/data/local/tmp/droidagent-server.jar \
 *       app_process / dev.droidagent.Main --socket=droidagent
 *
 * Uses an abstract LocalServerSocket so nothing is exposed on the device network.
 * Protocol: NDJSON requests/responses + optional trailing raw binary frame bytes.
 */
public final class Main {

    private static final String VERSION = "0.1.0";

    private final UiEngine ui = new UiEngine();
    private final ScreenEngine screen = new ScreenEngine(ui);
    private final InputEngine input;

    private Main() throws Exception {
        this.input = new InputEngine();
    }

    public static void main(String[] args) throws Exception {
        String socketName = "droidagent";
        for (String a : args) {
            if (a.startsWith("--socket=")) {
                socketName = a.substring("--socket=".length());
            }
        }

        Main server = new Main();
        server.run(socketName);
    }

    private void run(String socketName) throws IOException {
        try (LocalServerSocket server = new LocalServerSocket(socketName)) {
            System.out.println("DROIDAGENT_READY socket=" + socketName + " version=" + VERSION);
            System.out.flush();

            while (true) {
                try (LocalSocket client = server.accept()) {
                    serveClient(client);
                } catch (Throwable t) {
                    System.err.println("Client error: " + t.getMessage());
                }
            }
        } finally {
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
        int displayId = JsonUtil.getInt(req, "display_id", 0);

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
            case "device.info": {
                resp.put("ok", true);
                resp.put("version", VERSION);
                resp.put("sdk", Build.VERSION.SDK_INT);
                resp.put("release", Build.VERSION.RELEASE);
                resp.put("model", Build.MODEL);
                resp.put("manufacturer", Build.MANUFACTURER);
                resp.put("frame_id", screen.getFrameId());
                resp.put("width", screen.getLastDeviceWidth());
                resp.put("height", screen.getLastDeviceHeight());
                resp.put("package", ui.getLastPackage());
                resp.put("activity", ui.getLastActivity());
                sendJson(out, resp, null);
                return;
            }
            case "frame.grab": {
                int quality = JsonUtil.getInt(req, "quality", 80);
                int maxSize = JsonUtil.getInt(req, "max_size", 1080);
                ScreenEngine.Frame f = screen.grab(displayId, quality, maxSize);
                if (f == null) {
                    resp.put("ok", false);
                    resp.put("error", "CAPTURE_FAILED");
                    sendJson(out, resp, null);
                    return;
                }
                resp.put("ok", true);
                resp.put("frame_id", f.frameId);
                resp.put("ts_ms", f.tsMs);
                resp.put("width", f.width);
                resp.put("height", f.height);
                resp.put("device_width", f.deviceWidth);
                resp.put("device_height", f.deviceHeight);
                resp.put("changed_ratio", f.changedRatio);
                resp.put("elapsed_ms", f.elapsedMs);
                resp.put("binary_len", f.jpeg.length);
                sendJson(out, resp, f.jpeg);
                return;
            }
            case "ui.dump": {
                int maxNodes = JsonUtil.getInt(req, "max_nodes", 250);
                int maxDepth = JsonUtil.getInt(req, "max_depth", 25);
                boolean includeInv = JsonUtil.getBool(req, "include_invisible", false);
                Map<String, Object> tree = ui.dumpUiTree(displayId, maxNodes, maxDepth, includeInv);
                byte[] jsonBytes = JsonUtil.stringify(tree).getBytes(StandardCharsets.UTF_8);
                resp.put("ok", true);
                resp.put("display_id", displayId);
                resp.put("count", tree.get("count"));
                resp.put("sparse", tree.get("sparse"));
                resp.put("elapsed_ms", tree.get("elapsed_ms"));
                resp.put("pkg", tree.get("pkg"));
                resp.put("binary_len", jsonBytes.length);
                sendJson(out, resp, jsonBytes);
                return;
            }
            case "observe": {
                int quality = JsonUtil.getInt(req, "quality", 80);
                int maxSize = JsonUtil.getInt(req, "max_size", 1080);
                int maxNodes = JsonUtil.getInt(req, "max_nodes", 250);
                int maxDepth = JsonUtil.getInt(req, "max_depth", 25);
                boolean includeUi = JsonUtil.getBool(req, "include_ui", true);

                ScreenEngine.Frame f = screen.grab(displayId, quality, maxSize);
                if (f == null) {
                    resp.put("ok", false);
                    resp.put("error", "CAPTURE_FAILED");
                    sendJson(out, resp, null);
                    return;
                }
                resp.put("ok", true);
                resp.put("frame_id", f.frameId);
                resp.put("ts_ms", f.tsMs);
                resp.put("width", f.width);
                resp.put("height", f.height);
                resp.put("device_width", f.deviceWidth);
                resp.put("device_height", f.deviceHeight);
                resp.put("changed_ratio", f.changedRatio);
                resp.put("capture_ms", f.elapsedMs);
                if (includeUi) {
                    Map<String, Object> tree = ui.dumpUiTree(displayId, maxNodes, maxDepth, false);
                    resp.put("ui_tree", tree);
                }
                resp.put("binary_len", f.jpeg.length);
                sendJson(out, resp, f.jpeg);
                return;
            }
            case "frame.wait_stable": {
                int quietMs = JsonUtil.getInt(req, "quiet_ms", 150);
                int timeoutMs = JsonUtil.getInt(req, "timeout_ms", 3000);
                double maxDiff = JsonUtil.getDouble(req, "max_diff", 0.01);
                long start = SystemClock.elapsedRealtime();
                long quietSince = -1;
                double lastDiff = 1.0;
                boolean stable = false;
                while (SystemClock.elapsedRealtime() - start < timeoutMs) {
                    ScreenEngine.Frame f = screen.grab(displayId, 30, 320);
                    if (f == null) break;
                    lastDiff = f.changedRatio;
                    if (lastDiff <= maxDiff) {
                        if (quietSince < 0) quietSince = SystemClock.elapsedRealtime();
                        if (SystemClock.elapsedRealtime() - quietSince >= quietMs) {
                            stable = true;
                            break;
                        }
                    } else {
                        quietSince = -1;
                    }
                    SystemClock.sleep(50);
                }
                resp.put("ok", true);
                resp.put("stable", stable);
                resp.put("last_diff", lastDiff);
                resp.put("frame_id", screen.getFrameId());
                resp.put("elapsed_ms", SystemClock.elapsedRealtime() - start);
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
                    SystemClock.sleep(100);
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
                String value = JsonUtil.getStr(req, "value", JsonUtil.getStr(req, "text_value", ""));
                boolean ok = ui.setTextOnNode(
                        displayId,
                        JsonUtil.getStr(req, "rid", ""),
                        JsonUtil.getStr(req, "desc", ""),
                        JsonUtil.getStr(req, "text", ""),
                        value
                );
                if (!ok) {
                    ok = ui.replaceFocusedText(displayId, value);
                }
                if (!ok) {
                    ok = input.text(value, displayId);
                }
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
            case "input.tap": {
                long expect = JsonUtil.getLong(req, "expect_frame_id", -1);
                if (expect >= 0 && screen.getFrameId() != expect) {
                    resp.put("ok", false);
                    resp.put("error", "STALE_SCREEN");
                    resp.put("expected_frame_id", expect);
                    resp.put("current_frame_id", screen.getFrameId());
                    sendJson(out, resp, null);
                    return;
                }
                float x = (float) JsonUtil.getDouble(req, "x", 0);
                float y = (float) JsonUtil.getDouble(req, "y", 0);
                int dur = JsonUtil.getInt(req, "duration_ms", 40);
                int times = JsonUtil.getInt(req, "times", 1);
                int delay = JsonUtil.getInt(req, "delay_ms", 60);
                boolean ok = input.tap(x, y, dur, times, delay, displayId);
                resp.put("ok", ok);
                resp.put("ts_ns", SystemClock.elapsedRealtimeNanos());
                sendJson(out, resp, null);
                return;
            }
            case "input.swipe": {
                long expect = JsonUtil.getLong(req, "expect_frame_id", -1);
                if (expect >= 0 && screen.getFrameId() != expect) {
                    resp.put("ok", false);
                    resp.put("error", "STALE_SCREEN");
                    resp.put("expected_frame_id", expect);
                    resp.put("current_frame_id", screen.getFrameId());
                    sendJson(out, resp, null);
                    return;
                }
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
                int code = JsonUtil.getInt(req, "keycode", 0);
                int meta = JsonUtil.getInt(req, "meta_state", 0);
                resp.put("ok", input.key(code, meta, displayId));
                resp.put("ts_ns", SystemClock.elapsedRealtimeNanos());
                sendJson(out, resp, null);
                return;
            }
            case "input.text": {
                String txt = JsonUtil.getStr(req, "text", "");
                boolean clear = JsonUtil.getBool(req, "clear", false);
                boolean ok = clear ? ui.replaceFocusedText(displayId, txt) : false;
                if (!ok) ok = input.text(txt, displayId);
                resp.put("ok", ok);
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
            case "shutdown": {
                resp.put("ok", true);
                sendJson(out, resp, null);
                System.exit(0);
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
