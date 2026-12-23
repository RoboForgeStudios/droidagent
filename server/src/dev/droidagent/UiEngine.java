package dev.droidagent;

import android.app.UiAutomation;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.util.SparseArray;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Warm UiAutomation engine with:
 * - True displayId filtering via getWindowsOnAllDisplays() (fixes virtual display sandbox isolation!)
 * - Semantic node lookup & on-device actions (text / contentDesc / resourceId / testTag)
 * - Compose testTagsAsResourceId health diagnostics
 * - Common system permission/alert dialog detector & handler
 */
public final class UiEngine {

    private static final int FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES = 1;

    private static final int NODE_CLICKABLE = 1;
    private static final int NODE_SCROLLABLE = 2;
    private static final int NODE_EDITABLE = 4;
    private static final int NODE_CHECKABLE = 8;
    private static final int NODE_CHECKED = 16;
    private static final int NODE_FOCUSED = 32;
    private static final int NODE_ENABLED = 64;

    private HandlerThread thread;
    private UiAutomation ua;
    private boolean connectAttempted;
    private volatile String lastPkg = "";
    private volatile String lastActivity = "";

    public synchronized UiAutomation getAutomation() {
        if (ua != null) return ua;
        if (connectAttempted) return null;
        connectAttempted = true;
        try {
            thread = new HandlerThread("droidagent-uia");
            thread.start();
            Looper looper = thread.getLooper();

            Class<?> connCls = Class.forName("android.app.UiAutomationConnection");
            Class<?> iConnCls = Class.forName("android.app.IUiAutomationConnection");
            Object conn = connCls.getDeclaredConstructor().newInstance();

            Constructor<UiAutomation> ctor = UiAutomation.class.getDeclaredConstructor(Looper.class, iConnCls);
            ctor.setAccessible(true);
            UiAutomation inst = ctor.newInstance(looper, conn);

            try {
                Method connectFlags = UiAutomation.class.getDeclaredMethod("connect", int.class);
                connectFlags.invoke(inst, FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
            } catch (NoSuchMethodException e) {
                inst.getClass().getDeclaredMethod("connect").invoke(inst);
            }

            inst.setOnAccessibilityEventListener(ev -> {
                if (ev != null && ev.getEventType() == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
                    CharSequence p = ev.getPackageName();
                    CharSequence c = ev.getClassName();
                    if (p != null && p.length() > 0) {
                        lastPkg = p.toString();
                        lastActivity = c != null ? c.toString() : "";
                    }
                }
            });

            ua = inst;
            return ua;
        } catch (Throwable t) {
            close();
            return null;
        }
    }

    public synchronized void close() {
        if (ua != null) {
            try {
                ua.getClass().getDeclaredMethod("disconnect").invoke(ua);
            } catch (Throwable ignored) {}
            ua = null;
        }
        if (thread != null) {
            thread.quitSafely();
            thread = null;
        }
    }

    public String getLastPackage() { return lastPkg; }
    public String getLastActivity() { return lastActivity; }

    /** Return root AccessibilityNodeInfo for the target displayId (isolated for virtual displays). */
    public AccessibilityNodeInfo getRootForDisplay(UiAutomation inst, int displayId) {
        if (displayId == 0) {
            AccessibilityNodeInfo active = inst.getRootInActiveWindow();
            if (active != null) return active;
        }
        if (Build.VERSION.SDK_INT >= 30) {
            try {
                SparseArray<List<AccessibilityWindowInfo>> all = inst.getWindowsOnAllDisplays();
                if (all != null) {
                    List<AccessibilityWindowInfo> wins = all.get(displayId);
                    if (wins != null && !wins.isEmpty()) {
                        // Prefer focused/active application window on that display
                        AccessibilityWindowInfo fallback = null;
                        for (AccessibilityWindowInfo w : wins) {
                            if (w == null) continue;
                            if (w.getType() == AccessibilityWindowInfo.TYPE_APPLICATION) {
                                if (w.isFocused() || w.isActive()) {
                                    AccessibilityNodeInfo r = w.getRoot();
                                    if (r != null) return r;
                                }
                                if (fallback == null) fallback = w;
                            }
                        }
                        if (fallback != null) {
                            AccessibilityNodeInfo r = fallback.getRoot();
                            if (r != null) return r;
                        }
                        for (AccessibilityWindowInfo w : wins) {
                            if (w != null) {
                                AccessibilityNodeInfo r = w.getRoot();
                                if (r != null) return r;
                            }
                        }
                    }
                }
            } catch (Throwable ignored) {}
        }
        return displayId == 0 ? inst.getRootInActiveWindow() : null;
    }

    /** Collect visible windows across target displayId (includes dialogs/popups above the app!). */
    private List<AccessibilityNodeInfo> getRootsForDisplay(UiAutomation inst, int displayId) {
        List<AccessibilityNodeInfo> roots = new ArrayList<>();
        if (Build.VERSION.SDK_INT >= 30) {
            try {
                SparseArray<List<AccessibilityWindowInfo>> all = inst.getWindowsOnAllDisplays();
                if (all != null) {
                    List<AccessibilityWindowInfo> wins = all.get(displayId);
                    if (wins != null) {
                        for (AccessibilityWindowInfo w : wins) {
                            if (w == null) continue;
                            int t = w.getType();
                            if (t == AccessibilityWindowInfo.TYPE_APPLICATION
                                    || t == AccessibilityWindowInfo.TYPE_SYSTEM) {
                                AccessibilityNodeInfo r = w.getRoot();
                                if (r != null) roots.add(r);
                            }
                        }
                    }
                }
            } catch (Throwable ignored) {}
        }
        if (roots.isEmpty()) {
            AccessibilityNodeInfo r = getRootForDisplay(inst, displayId);
            if (r != null) roots.add(r);
        }
        return roots;
    }

    public Map<String, Object> dumpUiTree(int displayId, int maxNodes, int maxDepth, boolean includeInvisible) {
        long t0 = SystemClock.elapsedRealtime();
        if (maxNodes <= 0) maxNodes = 250;
        if (maxNodes > 1000) maxNodes = 1000;
        if (maxDepth <= 0) maxDepth = 25;

        Map<String, Object> res = new LinkedHashMap<>();
        UiAutomation inst = getAutomation();
        if (inst == null) {
            res.put("pkg", "");
            res.put("display_id", displayId);
            res.put("sparse", true);
            res.put("truncated", false);
            res.put("count", 0);
            res.put("elapsed_ms", SystemClock.elapsedRealtime() - t0);
            res.put("error", "UIA_CONNECT_FAILED");
            res.put("nodes", new ArrayList<>());
            return res;
        }

        AccessibilityNodeInfo primary = getRootForDisplay(inst, displayId);
        List<AccessibilityNodeInfo> roots = getRootsForDisplay(inst, displayId);
        String pkg = primary != null && primary.getPackageName() != null
                ? primary.getPackageName().toString() : "";
        // Avoid double walking same root instance; prefer active/app window first
        if (primary != null && roots.isEmpty()) {
            roots.add(primary);
        }

        List<Object> nodes = new ArrayList<>();
        int[] stats = new int[6]; // [truncated, composeHint, appRidCount, totalWalked, classicXmlMeaningful, plainViewMeaningful]
        Rect rect = new Rect();
        try {
            if (primary != null) {
                walk(primary, 0, maxDepth, maxNodes, includeInvisible, rect, nodes, stats);
            }
            for (AccessibilityNodeInfo r : roots) {
                if (primary != null && r.equals(primary)) continue;
                CharSequence rPkg = r.getPackageName();
                // Skip system status/nav bar clutter unless permission dialog
                if (rPkg != null) {
                    String rp = rPkg.toString();
                    if ("com.android.systemui".equals(rp)) continue;
                    if (pkg.isEmpty()) pkg = rp;
                }
                walk(r, 0, maxDepth, maxNodes, includeInvisible, rect, nodes, stats);
            }
        } finally {
            if (primary != null) safeRecycle(primary);
            for (AccessibilityNodeInfo r : roots) safeRecycle(r);
        }

        long elapsed = SystemClock.elapsedRealtime() - t0;
        boolean sparse = nodes.size() <= 2;
        boolean likelyCompose = stats[1] > 0
                || (nodes.size() >= 5 && stats[4] == 0 && stats[5] >= 2);
        res.put("pkg", pkg);
        res.put("display_id", displayId);
        res.put("sparse", sparse);
        res.put("truncated", stats[0] != 0);
        res.put("count", nodes.size());
        res.put("elapsed_ms", elapsed);
        res.put("rid_count", stats[2]);
        res.put("likely_compose", likelyCompose);
        if (likelyCompose && stats[2] == 0 && nodes.size() >= 3) {
            res.put("compose_hint",
                    "No resource_ids exposed. Add Modifier.semantics { testTagsAsResourceId = true } on root + Modifier.testTag(...) on interactive nodes.");
        }
        res.put("nodes", nodes);
        return res;
    }

    private void walk(AccessibilityNodeInfo node, int depth, int maxDepth, int maxNodes,
                      boolean includeInvisible, Rect rect, List<Object> out, int[] stats) {
        if (node == null) return;
        if (out.size() >= maxNodes || depth > maxDepth) {
            stats[0] = 1;
            return;
        }
        stats[3]++;
        if (!includeInvisible && !node.isVisibleToUser()) return;

        node.getBoundsInScreen(rect);
        String text = str(node.getText());
        String desc = str(node.getContentDescription());
        String rid = node.getViewIdResourceName() != null ? node.getViewIdResourceName() : "";
        String fullCls = node.getClassName() != null ? node.getClassName().toString() : "";
        String cls = shortClass(fullCls);

        if (fullCls.contains("ComposeView") || fullCls.contains("androidx.compose")
                || fullCls.contains("AndroidComposeView")) {
            stats[1]++;
        }
        String sRid = shortRid(rid);
        if (!sRid.isEmpty() && !("content".equals(sRid) && "FrameLayout".equals(cls))) {
            stats[2]++;
        }

        int flags = 0;
        if (node.isClickable()) flags |= NODE_CLICKABLE;
        if (node.isScrollable()) flags |= NODE_SCROLLABLE;
        if (node.isEditable()) flags |= NODE_EDITABLE;
        if (node.isCheckable()) flags |= NODE_CHECKABLE;
        if (node.isChecked()) flags |= NODE_CHECKED;
        if (node.isFocused()) flags |= NODE_FOCUSED;
        if (node.isEnabled()) flags |= NODE_ENABLED;

        boolean hasBounds = rect.right > rect.left && rect.bottom > rect.top;
        boolean meaningful = hasBounds && (!text.isEmpty() || !desc.isEmpty() || !rid.isEmpty()
                || (flags & (NODE_CLICKABLE | NODE_EDITABLE | NODE_SCROLLABLE | NODE_CHECKABLE)) != 0);

        if (meaningful) {
            boolean isSystemContentRoot = "content".equals(sRid) && "FrameLayout".equals(cls);
            if (!isSystemContentRoot) {
                if ("View".equals(cls)) {
                    stats[5]++;
                } else if (isClassicXmlView(cls)) {
                    stats[4]++;
                }
            }
            List<Object> row = new ArrayList<>(7);
            row.add(out.size());
            row.add(trunc(text, 140));
            row.add(trunc(desc, 140));
            row.add(sRid);
            row.add(cls);
            List<Object> b = new ArrayList<>(4);
            b.add(rect.left);
            b.add(rect.top);
            b.add(rect.right);
            b.add(rect.bottom);
            row.add(b);
            row.add(flags);
            out.add(row);
        }

        int cc = node.getChildCount();
        for (int i = 0; i < cc; i++) {
            if (out.size() >= maxNodes) {
                stats[0] = 1;
                break;
            }
            AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                try {
                    walk(child, depth + 1, maxDepth, maxNodes, includeInvisible, rect, out, stats);
                } finally {
                    safeRecycle(child);
                }
            }
        }
    }

    /** Semantic search returning matched nodes with bounds, center, and metadata. */
    public List<Map<String, Object>> findNodes(int displayId, String text, String desc,
                                               String rid, String cls, boolean exact, boolean clickableOnly) {
        UiAutomation inst = getAutomation();
        List<Map<String, Object>> matches = new ArrayList<>();
        if (inst == null) return matches;

        String tQ = norm(text);
        String dQ = norm(desc);
        String rQ = norm(rid);
        String cQ = norm(cls);

        List<AccessibilityNodeInfo> roots = getRootsForDisplay(inst, displayId);
        Rect rect = new Rect();
        try {
            for (AccessibilityNodeInfo r : roots) {
                CharSequence rp = r.getPackageName();
                if (rp != null && "com.android.systemui".equals(rp.toString())) continue;
                findWalk(r, 0, 30, tQ, dQ, rQ, cQ, exact, clickableOnly, rect, matches);
            }
        } finally {
            for (AccessibilityNodeInfo r : roots) safeRecycle(r);
        }
        return matches;
    }

    private void findWalk(AccessibilityNodeInfo node, int depth, int maxDepth,
                          String tQ, String dQ, String rQ, String cQ,
                          boolean exact, boolean clickableOnly,
                          Rect rect, List<Map<String, Object>> matches) {
        if (node == null || depth > maxDepth || matches.size() >= 25) return;
        if (!node.isVisibleToUser()) return;

        node.getBoundsInScreen(rect);
        String text = str(node.getText());
        String desc = str(node.getContentDescription());
        String rid = node.getViewIdResourceName() != null ? node.getViewIdResourceName() : "";
        String sRid = shortRid(rid);
        String cls = node.getClassName() != null ? shortClass(node.getClassName().toString()) : "";

        boolean ok = rect.right > rect.left && rect.bottom > rect.top;
        if (ok && clickableOnly && !node.isClickable()) ok = false;
        if (ok && !tQ.isEmpty() && !matchStr(text, tQ, exact)) ok = false;
        if (ok && !dQ.isEmpty() && !matchStr(desc, dQ, exact)) ok = false;
        if (ok && !rQ.isEmpty() && !matchStr(rid, rQ, exact) && !matchStr(sRid, rQ, exact)) ok = false;
        if (ok && !cQ.isEmpty() && !matchStr(cls, cQ, exact)) ok = false;

        if (ok) {
            Map<String, Object> m = new LinkedHashMap<>();
            m.put("text", text);
            m.put("desc", desc);
            m.put("rid", sRid);
            m.put("cls", cls);
            m.put("clickable", node.isClickable());
            m.put("editable", node.isEditable());
            List<Object> b = new ArrayList<>(4);
            b.add(rect.left); b.add(rect.top); b.add(rect.right); b.add(rect.bottom);
            m.put("bounds", b);
            List<Object> center = new ArrayList<>(2);
            center.add((rect.left + rect.right) / 2);
            center.add((rect.top + rect.bottom) / 2);
            m.put("center", center);
            matches.add(m);
        }

        int cc = node.getChildCount();
        for (int i = 0; i < cc; i++) {
            AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                try {
                    findWalk(child, depth + 1, maxDepth, tQ, dQ, rQ, cQ, exact, clickableOnly, rect, matches);
                } finally {
                    safeRecycle(child);
                }
            }
        }
    }

    public boolean replaceFocusedText(int displayId, String text) {
        UiAutomation inst = getAutomation();
        if (inst == null) return false;
        AccessibilityNodeInfo root = getRootForDisplay(inst, displayId);
        if (root == null) return false;
        try {
            AccessibilityNodeInfo focused = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
            if (focused == null) return false;
            try {
                Bundle args = new Bundle();
                args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
                return focused.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
            } finally {
                safeRecycle(focused);
            }
        } finally {
            safeRecycle(root);
        }
    }

    /** Set text directly on a matching editable node (by text/desc/rid) without relying on blind focus. */
    public boolean setTextOnNode(int displayId, String rid, String desc, String text, String value) {
        UiAutomation inst = getAutomation();
        if (inst == null) return false;
        AccessibilityNodeInfo root = getRootForDisplay(inst, displayId);
        if (root == null) return false;
        try {
            AccessibilityNodeInfo target = findEditableNode(root, norm(rid), norm(desc), norm(text), 0);
            if (target == null) return false;
            try {
                Bundle args = new Bundle();
                args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, value);
                return target.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
            } finally {
                safeRecycle(target);
            }
        } finally {
            safeRecycle(root);
        }
    }

    private AccessibilityNodeInfo findEditableNode(AccessibilityNodeInfo node, String rQ, String dQ, String tQ, int depth) {
        if (node == null || depth > 30) return null;
        if (node.isEditable() && node.isVisibleToUser()) {
            String rid = node.getViewIdResourceName() != null ? node.getViewIdResourceName() : "";
            String sRid = shortRid(rid);
            String desc = str(node.getContentDescription());
            String txt = str(node.getText());
            boolean match = (rQ.isEmpty() || matchStr(rid, rQ, false) || matchStr(sRid, rQ, false))
                    && (dQ.isEmpty() || matchStr(desc, dQ, false))
                    && (tQ.isEmpty() || matchStr(txt, tQ, false));
            if (match) return AccessibilityNodeInfo.obtain(node);
        }
        int cc = node.getChildCount();
        for (int i = 0; i < cc; i++) {
            AccessibilityNodeInfo ch = node.getChild(i);
            if (ch != null) {
                try {
                    AccessibilityNodeInfo hit = findEditableNode(ch, rQ, dQ, tQ, depth + 1);
                    if (hit != null) return hit;
                } finally {
                    safeRecycle(ch);
                }
            }
        }
        return null;
    }

    /** Detect common system permission / alert dialogs and return the best button to click. */
    public Map<String, Object> detectDialog(int displayId, String action) {
        Map<String, Object> out = new LinkedHashMap<>();
        out.put("detected", false);
        Map<String, Object> dump = dumpUiTree(displayId, 120, 20, false);
        String pkg = String.valueOf(dump.get("pkg"));
        String act = action == null ? "allow" : action.toLowerCase(Locale.ROOT);

        boolean isPermPkg = pkg.contains("permissioncontroller") || pkg.contains("packageinstaller");
        String[] allowBtns = {
                "while using the app", "only this time", "allow all", "allow",
                "разрешить при использовании", "только в этот раз", "разрешить",
                "ok", "got it", "continue", "agree", "accept"
        };
        String[] denyBtns = {
                "don't allow", "dont allow", "deny", "not now", "cancel",
                "не разрешать", "отклонить", "не сейчас", "отмена", "skip"
        };
        String[] targets = "deny".equals(act) || "dismiss".equals(act) ? denyBtns : allowBtns;

        @SuppressWarnings("unchecked")
        List<Object> nodes = (List<Object>) dump.get("nodes");
        if (nodes == null) return out;

        // Score matched button
        for (String want : targets) {
            for (Object o : nodes) {
                @SuppressWarnings("unchecked")
                List<Object> row = (List<Object>) o;
                String t = norm(String.valueOf(row.get(1)));
                String d = norm(String.valueOf(row.get(2)));
                String r = norm(String.valueOf(row.get(3)));
                int flags = ((Number) row.get(6)).intValue();
                boolean clickable = (flags & NODE_CLICKABLE) != 0;
                if (!clickable && !isPermPkg) continue;

                boolean hit = t.equals(want) || d.equals(want)
                        || (isPermPkg && (t.contains(want) || r.contains("allow_foreground") && "allow".equals(act)
                        || r.contains("allow_button") && "allow".equals(act)
                        || r.contains("deny_button") && ("deny".equals(act) || "dismiss".equals(act))));
                if (hit) {
                    @SuppressWarnings("unchecked")
                    List<Object> b = (List<Object>) row.get(5);
                    int x1 = ((Number) b.get(0)).intValue();
                    int y1 = ((Number) b.get(1)).intValue();
                    int x2 = ((Number) b.get(2)).intValue();
                    int y2 = ((Number) b.get(3)).intValue();
                    out.put("detected", true);
                    out.put("package", pkg);
                    out.put("is_permission_dialog", isPermPkg);
                    out.put("matched_text", String.valueOf(row.get(1)));
                    out.put("matched_rid", String.valueOf(row.get(3)));
                    out.put("center_x", (x1 + x2) / 2);
                    out.put("center_y", (y1 + y2) / 2);
                    return out;
                }
            }
        }
        return out;
    }

    private static boolean matchStr(String val, String query, boolean exact) {
        String n = norm(val);
        return exact ? n.equals(query) : n.contains(query);
    }

    private static String norm(String s) {
        return s == null ? "" : s.trim().toLowerCase(Locale.ROOT);
    }

    private static String str(CharSequence cs) {
        return cs != null ? cs.toString() : "";
    }

    private static String trunc(String s, int max) {
        return s.length() > max ? s.substring(0, max) : s;
    }

    private static String shortClass(String cls) {
        int i = cls.lastIndexOf('.');
        return i >= 0 && i + 1 < cls.length() ? cls.substring(i + 1) : cls;
    }

    private static String shortRid(String rid) {
        int i = rid.indexOf(":id/");
        return i >= 0 && i + 4 < rid.length() ? rid.substring(i + 4) : rid;
    }

    private static boolean isClassicXmlView(String cls) {
        switch (cls) {
            case "LinearLayout":
            case "RelativeLayout":
            case "ConstraintLayout":
            case "RecyclerView":
            case "CoordinatorLayout":
            case "FrameLayout":
            case "ImageView":
            case "ImageButton":
            case "ListView":
            case "GridLayout":
            case "Toolbar":
            case "WebView":
            case "CardView":
            case "NestedScrollView":
                return true;
            default:
                return false;
        }
    }

    @SuppressWarnings("deprecation")
    private static void safeRecycle(AccessibilityNodeInfo node) {
        if (Build.VERSION.SDK_INT < 34) {
            try { node.recycle(); } catch (Throwable ignored) {}
        }
    }
}
