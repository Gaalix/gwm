pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    // -------------------------------------------------------------------------
    // Connection & Socket Resolution
    // -------------------------------------------------------------------------
    readonly property string socketPath: {
        const direct = Quickshell.env("GWM_SOCKET");
        if (direct && direct.length > 0)
            return direct;
        const runtimeDir = Quickshell.env("XDG_RUNTIME_DIR") || "/tmp";
        const wl = Quickshell.env("WAYLAND_DISPLAY");
        if (wl && wl.length > 0)
            return runtimeDir + "/gwm/" + wl + ".sock";
        return "";
    }

    property bool connected: false

    // -------------------------------------------------------------------------
    // Reactive Compositor State
    // -------------------------------------------------------------------------
    property var outputs: []
    property var windows: []
    property var focusedWindowId: null
    property string activeOutput: "DP-1"
    property bool dp1HasFullscreen: false

    // Hold-Alt Switcher State (owned by compositor, mirrored here)
    property bool switcherActive: false
    property string switcherTargetOutput: "DP-1"
    property var switcherWindows: []
    property int switcherSelectedIndex: 0

    // Live Edge Drag-Snap & Top-Center Snap Layouts Pill State
    // Rects are normalized output-local logical rects: { x, y, width, height } or null
    property bool dragSnapActive: false
    property string dragSnapOutput: ""
    property bool dragSnapPillVisible: false
    property string dragSnapHoveredZone: ""
    property var dragSnapPreviewRect: null
    property var dragSnapPillRect: null

    // Phase 4B Per-Output GLES Shaders & DP-1 Hardware Telemetry (Direct Scanout / VRR)
    property bool srgbClamp: true
    property bool oledIdleDim: false
    property int oledIdleTimeoutSecs: 120
    property real oledDimFactor: 0.70
    property bool ipsSharpen: false
    property real ipsSharpenStrength: 0.35
    property real dp1DimCurrent: 1.0
    property bool dp1DirectScanout: false
    property bool dp1VrrActive: false

    // Internal outgoing command queue while cmdSocket reconnects
    property var _pendingCommands: []

    readonly property var focusedWindow: {
        if (focusedWindowId === null || focusedWindowId === undefined)
            return null;
        for (let i = 0; i < windows.length; i++) {
            if (windows[i] && windows[i].id === focusedWindowId)
                return windows[i];
        }
        return null;
    }

    // -------------------------------------------------------------------------
    // Push Event Signals
    // -------------------------------------------------------------------------
    signal overlayRequested(string overlay, string mode, string targetOutput)
    signal osdRequested(string kind, int value, bool muted, string label, string targetOutput)
    signal windowMenuRequested(var windowId, string output, int x, int y)
    signal configReloaded()

    // -------------------------------------------------------------------------
    // Persistent Push-Event Subscriber Socket
    // (gwm transfers subscribed connections to write-only IpcBroadcaster, so
    //  commands use the separate cmdSocket below.)
    // -------------------------------------------------------------------------
    Socket {
        id: subSocket
        path: root.socketPath
        connected: root.socketPath.length > 0

        onConnectedChanged: {
            root.connected = connected;
            if (connected) {
                reconnectTimer.stop();
                subSocket.write(JSON.stringify({ op: "subscribe" }) + "\n");
                subSocket.flush();
            } else {
                root.dragSnapActive = false;
                root.dragSnapPillVisible = false;
                root.dragSnapHoveredZone = "";
                root.dragSnapPreviewRect = null;
                root.dp1DirectScanout = false;
                root.dp1VrrActive = false;
                if (root.socketPath.length > 0) {
                    reconnectTimer.start();
                }
            }
        }

        parser: SplitParser {
            onRead: line => {
                root._handleIncomingLine(line);
            }
        }
    }

    // -------------------------------------------------------------------------
    // Persistent Command Request/Response Socket
    // -------------------------------------------------------------------------
    Socket {
        id: cmdSocket
        path: root.socketPath
        connected: root.socketPath.length > 0

        onConnectedChanged: {
            if (connected) {
                cmdReconnectTimer.stop();
                root._flushCommandQueue();
            } else if (root.socketPath.length > 0) {
                cmdReconnectTimer.start();
            }
        }

        parser: SplitParser {
            onRead: line => {
                root._handleCommandResponse(line);
            }
        }
    }

    Timer {
        id: reconnectTimer
        interval: 1000
        repeat: true
        running: false
        onTriggered: {
            if (root.socketPath.length > 0 && !subSocket.connected) {
                subSocket.connected = false;
                subSocket.connected = true;
            } else {
                reconnectTimer.stop();
            }
        }
    }

    Timer {
        id: cmdReconnectTimer
        interval: 1000
        repeat: true
        running: false
        onTriggered: {
            if (root.socketPath.length > 0 && !cmdSocket.connected) {
                cmdSocket.connected = false;
                cmdSocket.connected = true;
            } else {
                cmdReconnectTimer.stop();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Incoming NDJSON Handlers
    // -------------------------------------------------------------------------
    function _handleIncomingLine(rawLine) {
        const trimmed = (rawLine || "").trim();
        if (trimmed.length === 0)
            return;

        let msg = null;
        try {
            msg = JSON.parse(trimmed);
        } catch (e) {
            console.warn("[GwmIpc] JSON parse error:", e, trimmed);
            return;
        }

        if (!msg || typeof msg !== "object")
            return;

        // Initial Subscribe acknowledgement carries full StateSnapshot
        if (msg.status === "subscribed" && msg.snapshot) {
            _applySnapshot(msg.snapshot);
            return;
        }

        if (msg.status === "error") {
            console.warn("[GwmIpc] compositor error:", msg.message || "");
            return;
        }

        // Push events
        switch (msg.event) {
        case "focus_changed": {
            const win = msg.window || null;
            const newId = win ? win.id : null;
            focusedWindowId = newId;
            const next = [];
            let found = false;
            for (let i = 0; i < windows.length; i++) {
                const w = windows[i];
                if (win && w.id === win.id) {
                    next.push(win);
                    found = true;
                } else {
                    const clone = Object.assign({}, w, { focused: (newId !== null && w.id === newId) });
                    next.push(clone);
                }
            }
            if (win && !found) {
                next.push(win);
            }
            windows = next;
            _recomputeDerived();
            break;
        }
        case "window_opened": {
            if (msg.window) {
                const w = msg.window;
                const filtered = windows.filter(item => item.id !== w.id);
                filtered.push(w);
                windows = filtered;
                if (w.focused) {
                    focusedWindowId = w.id;
                }
                _recomputeDerived();
            }
            break;
        }
        case "window_closed": {
            const closedId = msg.window_id;
            windows = windows.filter(item => item.id !== closedId);
            if (focusedWindowId === closedId) {
                focusedWindowId = null;
            }
            _recomputeDerived();
            break;
        }
        case "window_changed": {
            if (msg.window) {
                const updated = msg.window;
                let replaced = false;
                const next = [];
                for (let i = 0; i < windows.length; i++) {
                    if (windows[i].id === updated.id) {
                        next.push(updated);
                        replaced = true;
                    } else {
                        next.push(windows[i]);
                    }
                }
                if (!replaced) {
                    next.push(updated);
                }
                windows = next;
                if (updated.focused) {
                    focusedWindowId = updated.id;
                }
                _recomputeDerived();
            }
            break;
        }
        case "outputs_swapped": {
            // Compositor emits WindowChanged for moved windows; refresh to be certain.
            _recomputeDerived();
            break;
        }
        case "output_usable_bounds_changed":
        case "output_presence_changed":
        case "output_telemetry_changed": {
            if (msg.output) {
                _upsertOutput(msg.output);
                _recomputeDerived();
            }
            break;
        }
        case "shader_state_changed": {
            if (msg.shaders) {
                _applyShaderState(msg.shaders);
            }
            break;
        }
        case "config_reloaded": {
            configReloaded();
            break;
        }
        case "switcher_state_changed": {
            switcherActive = !!msg.active;
            switcherTargetOutput = msg.target_output || activeOutput || "DP-1";
            switcherWindows = Array.isArray(msg.windows) ? msg.windows : [];
            switcherSelectedIndex = typeof msg.selected_index === "number" ? msg.selected_index : 0;
            break;
        }
        case "overlay_requested": {
            const overlay = msg.overlay || "";
            const mode = (msg.mode !== null && msg.mode !== undefined) ? String(msg.mode) : "";
            const targetOut = msg.target_output || activeOutput || "DP-1";
            overlayRequested(overlay, mode, targetOut);
            break;
        }
        case "osd_requested": {
            const kind = msg.kind || "volume";
            const val = (typeof msg.value === "number") ? msg.value : -1;
            const muted = (typeof msg.muted === "boolean") ? msg.muted : false;
            const label = (msg.label !== null && msg.label !== undefined) ? String(msg.label) : "";
            const targetOut = msg.target_output || (dp1HasFullscreen ? "HDMI-A-1" : "DP-1");
            osdRequested(kind, val, muted, label, targetOut);
            break;
        }
        case "drag_snap_changed": {
            dragSnapActive = !!msg.active;
            dragSnapOutput = (msg.target_output !== null && msg.target_output !== undefined)
                ? String(msg.target_output)
                : "";
            dragSnapPillVisible = dragSnapActive && !!msg.pill_visible;
            dragSnapHoveredZone = (dragSnapActive && msg.hovered_zone !== null && msg.hovered_zone !== undefined)
                ? String(msg.hovered_zone)
                : "";
            dragSnapPreviewRect = dragSnapActive ? _normalizeRect(msg.preview_rect) : null;
            dragSnapPillRect = _normalizeRect(msg.pill_rect);
            break;
        }
        case "window_menu_requested": {
            const winId = msg.window_id;
            const outName = (msg.output !== null && msg.output !== undefined)
                ? String(msg.output)
                : (activeOutput || "DP-1");
            const posX = (typeof msg.x === "number") ? Math.round(msg.x) : 0;
            const posY = (typeof msg.y === "number") ? Math.round(msg.y) : 0;
            if (winId !== undefined && winId !== null) {
                windowMenuRequested(winId, outName, posX, posY);
            }
            break;
        }
        default:
            break;
        }
    }

    function _normalizeRect(r) {
        if (!r || typeof r !== "object")
            return null;
        const w = (r.w !== undefined) ? r.w : r.width;
        const h = (r.h !== undefined) ? r.h : r.height;
        if (typeof r.x !== "number" || typeof r.y !== "number" || typeof w !== "number" || typeof h !== "number")
            return null;
        return { x: r.x, y: r.y, width: w, height: h };
    }

    function _handleCommandResponse(rawLine) {
        const trimmed = (rawLine || "").trim();
        if (trimmed.length === 0)
            return;
        try {
            const msg = JSON.parse(trimmed);
            if (msg.status === "outputs" && Array.isArray(msg.outputs)) {
                outputs = msg.outputs;
                _recomputeDerived();
            } else if (msg.status === "windows" && Array.isArray(msg.windows)) {
                windows = msg.windows;
                _recomputeDerived();
            } else if (msg.status === "shader_state" && msg.shaders) {
                _applyShaderState(msg.shaders);
            } else if (msg.status === "error") {
                console.warn("[GwmIpc] command error:", msg.message || "");
            }
        } catch (e) {
            console.warn("[GwmIpc] response parse error:", e);
        }
    }

    function _applySnapshot(snap) {
        outputs = Array.isArray(snap.outputs) ? snap.outputs : [];
        windows = Array.isArray(snap.windows) ? snap.windows : [];
        focusedWindowId = (snap.focused_window !== undefined) ? snap.focused_window : null;
        if (typeof snap.has_fullscreen_on_primary === "boolean") {
            dp1HasFullscreen = snap.has_fullscreen_on_primary;
        }
        if (snap.shaders && typeof snap.shaders === "object") {
            _applyShaderState(snap.shaders);
        }
        _recomputeDerived();
    }

    function _applyShaderState(s) {
        if (!s || typeof s !== "object")
            return;
        if (typeof s.srgb_clamp === "boolean")
            srgbClamp = s.srgb_clamp;
        if (typeof s.oled_idle_dim === "boolean")
            oledIdleDim = s.oled_idle_dim;
        if (typeof s.oled_idle_timeout_secs === "number")
            oledIdleTimeoutSecs = s.oled_idle_timeout_secs;
        if (typeof s.oled_dim_factor === "number")
            oledDimFactor = s.oled_dim_factor;
        if (typeof s.ips_sharpen === "boolean")
            ipsSharpen = s.ips_sharpen;
        if (typeof s.ips_sharpen_strength === "number")
            ipsSharpenStrength = s.ips_sharpen_strength;
        if (typeof s.dp1_dim_current === "number")
            dp1DimCurrent = s.dp1_dim_current;
    }

    function _upsertOutput(outSnap) {
        let replaced = false;
        const next = [];
        for (let i = 0; i < outputs.length; i++) {
            if (outputs[i].id === outSnap.id) {
                next.push(outSnap);
                replaced = true;
            } else {
                next.push(outputs[i]);
            }
        }
        if (!replaced)
            next.push(outSnap);
        outputs = next;
    }

    function _recomputeDerived() {
        let primaryConnector = "DP-1";
        let primaryDs = false;
        let primaryVrr = false;
        for (let i = 0; i < outputs.length; i++) {
            const out = outputs[i];
            if (out && out.role === "primary") {
                if (out.connector)
                    primaryConnector = out.connector;
                primaryDs = !!out.direct_scanout_active;
                primaryVrr = !!out.vrr_active;
                break;
            }
        }

        let foundActive = primaryConnector;
        let hasPrimaryFs = false;
        for (let j = 0; j < windows.length; j++) {
            const w = windows[j];
            if (!w)
                continue;
            if ((focusedWindowId !== null && w.id === focusedWindowId) || w.focused) {
                if (w.output_connector)
                    foundActive = w.output_connector;
            }
            if (!w.minimized && w.output_connector === primaryConnector && isFullscreenWindow(w)) {
                hasPrimaryFs = true;
            }
        }

        activeOutput = foundActive;
        dp1HasFullscreen = hasPrimaryFs;
        dp1DirectScanout = primaryDs;
        dp1VrrActive = primaryVrr;
    }

    // -------------------------------------------------------------------------
    // Window Mode & Output Helpers (for Bar & Overlays)
    // -------------------------------------------------------------------------
    function isFullscreenWindow(win) {
        if (!win || !win.mode)
            return false;
        return typeof win.mode === "object" && win.mode.fullscreen !== undefined;
    }

    function isMaximizedWindow(win) {
        if (!win || !win.mode)
            return false;
        return win.mode === "maximized";
    }

    function windowModeTag(win) {
        if (!win || !win.mode)
            return "";
        if (win.mode === "maximized")
            return "MAX";
        if (typeof win.mode === "object") {
            if (win.mode.fullscreen !== undefined)
                return "FS";
            if (win.mode.snapped) {
                switch (win.mode.snapped) {
                case "maximize":
                    return "MAX";
                case "dev_split_left":
                    return "65%";
                case "dev_split_right":
                    return "35%";
                case "half_left":
                case "half_right":
                    return "50%";
                case "top_half":
                    return "TOP";
                case "bottom_half":
                    return "BOT";
                case "top_left":
                case "top_right":
                case "bottom_left":
                case "bottom_right":
                    return "1/4";
                default:
                    return "SNAP";
                }
            }
        }
        return "";
    }

    function isPrimaryOutputName(connector) {
        if (!connector)
            return true;
        for (let i = 0; i < outputs.length; i++) {
            if (outputs[i] && outputs[i].connector === connector) {
                return outputs[i].role === "primary";
            }
        }
        return connector.indexOf("HDMI") === -1;
    }

    // -------------------------------------------------------------------------
    // Outgoing Commands
    // -------------------------------------------------------------------------
    function sendCommand(payload) {
        const line = JSON.stringify(payload) + "\n";
        if (cmdSocket.connected) {
            cmdSocket.write(line);
            cmdSocket.flush();
        } else {
            const q = _pendingCommands.slice();
            q.push(line);
            if (q.length > 32)
                q.shift();
            _pendingCommands = q;
            if (root.socketPath.length > 0 && !cmdReconnectTimer.running) {
                cmdSocket.connected = false;
                cmdSocket.connected = true;
                cmdReconnectTimer.start();
            }
        }
    }

    function _flushCommandQueue() {
        if (!cmdSocket.connected || _pendingCommands.length === 0)
            return;
        const q = _pendingCommands.slice();
        _pendingCommands = [];
        for (let i = 0; i < q.length; i++) {
            cmdSocket.write(q[i]);
        }
        cmdSocket.flush();
    }

    function refreshState() {
        sendCommand({ op: "get_outputs" });
        sendCommand({ op: "get_windows" });
    }

    function focusWindow(windowId) {
        sendCommand({ op: "focus_window", window_id: windowId });
    }

    function closeWindow(windowId) {
        if (windowId !== undefined && windowId !== null) {
            sendCommand({ op: "close_window", window_id: windowId });
        } else {
            sendCommand({ op: "close_window" });
        }
    }

    function swapOutputs() {
        sendCommand({ op: "swap_outputs" });
    }

    function moveWindowToOutput(windowId, target) {
        // target: "primary" | "secondary" | "other"
        sendCommand({ op: "move_window_to_output", window_id: windowId, target: target || "other" });
    }

    function moveFocusedToOutput(target) {
        sendCommand({ op: "move_focused_to_output", target: target || "other" });
    }

    function snapWindow(windowId, preset) {
        // preset: "dev_split_left" | "dev_split_right" | "half_left" | "half_right"
        sendCommand({ op: "snap_window", window_id: windowId, preset: preset });
    }

    function snapFocused(preset) {
        sendCommand({ op: "snap_focused", preset: preset });
    }

    function toggleMaximizeWindow(windowId) {
        sendCommand({ op: "toggle_maximize_window", window_id: windowId });
    }

    function minimizeWindow(windowId) {
        sendCommand({ op: "minimize_window", window_id: windowId });
    }

    function toggleMaximize() {
        sendCommand({ op: "toggle_maximize" });
    }

    function toggleFullscreen() {
        sendCommand({ op: "toggle_fullscreen" });
    }

    function switcherSelect(windowId) {
        sendCommand({ op: "switcher_select", window_id: windowId });
    }

    function switcherCancel() {
        sendCommand({ op: "switcher_cancel" });
    }

    function toggleOverlay(overlay, mode) {
        const payload = { op: "toggle_overlay", overlay: overlay };
        if (mode && mode.length > 0)
            payload.mode = mode;
        sendCommand(payload);
    }

    function triggerOsd(kind, value, muted, label) {
        const payload = { op: "trigger_osd", kind: kind };
        if (value !== undefined && value !== null && value >= 0)
            payload.value = Math.round(value);
        if (muted !== undefined && muted !== null)
            payload.muted = !!muted;
        if (label !== undefined && label !== null && String(label).length > 0)
            payload.label = String(label);
        sendCommand(payload);
    }

    function reloadConfig() {
        sendCommand({ op: "reload_config" });
    }

    function quitCompositor() {
        sendCommand({ op: "quit" });
    }

    function dpmsSleep(target) {
        const payload = { op: "set_dpms", action: "off" };
        if (target && target.length > 0)
            payload.target = target;
        sendCommand(payload);
    }

    function dpmsToggle(target) {
        const payload = { op: "set_dpms", action: "toggle" };
        if (target && target.length > 0)
            payload.target = target;
        sendCommand(payload);
    }

    function lockScreen() {
        sendCommand({ op: "lock_screen" });
    }

    function getShaderState() {
        sendCommand({ op: "get_shader_state" });
    }

    function setShaderState(patchObj) {
        if (!patchObj || typeof patchObj !== "object")
            return;
        const payload = { op: "set_shader_state" };
        if (patchObj.srgb_clamp !== undefined)
            payload.srgb_clamp = !!patchObj.srgb_clamp;
        else if (patchObj.srgbClamp !== undefined)
            payload.srgb_clamp = !!patchObj.srgbClamp;

        if (patchObj.oled_idle_dim !== undefined)
            payload.oled_idle_dim = !!patchObj.oled_idle_dim;
        else if (patchObj.oledIdleDim !== undefined)
            payload.oled_idle_dim = !!patchObj.oledIdleDim;

        if (patchObj.oled_idle_timeout_secs !== undefined)
            payload.oled_idle_timeout_secs = Math.max(0, Math.round(patchObj.oled_idle_timeout_secs));
        else if (patchObj.oledIdleTimeoutSecs !== undefined)
            payload.oled_idle_timeout_secs = Math.max(0, Math.round(patchObj.oledIdleTimeoutSecs));

        if (patchObj.oled_dim_factor !== undefined)
            payload.oled_dim_factor = Number(patchObj.oled_dim_factor);
        else if (patchObj.oledDimFactor !== undefined)
            payload.oled_dim_factor = Number(patchObj.oledDimFactor);

        if (patchObj.ips_sharpen !== undefined)
            payload.ips_sharpen = !!patchObj.ips_sharpen;
        else if (patchObj.ipsSharpen !== undefined)
            payload.ips_sharpen = !!patchObj.ipsSharpen;

        if (patchObj.ips_sharpen_strength !== undefined)
            payload.ips_sharpen_strength = Number(patchObj.ips_sharpen_strength);
        else if (patchObj.ipsSharpenStrength !== undefined)
            payload.ips_sharpen_strength = Number(patchObj.ipsSharpenStrength);

        sendCommand(payload);
    }

    function toggleSrgbClamp() {
        setShaderState({ srgb_clamp: !srgbClamp });
    }

    function toggleIpsSharpen() {
        setShaderState({ ips_sharpen: !ipsSharpen });
    }

    function toggleOledIdleDim() {
        setShaderState({ oled_idle_dim: !oledIdleDim });
    }
}
