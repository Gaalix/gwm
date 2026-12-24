pragma Singleton

import Quickshell
import Quickshell.Io
import Quickshell.Hyprland
import QtQuick

Singleton {
    id: root

    property bool connected: false
    property bool usingLua: false
    property var windows: []
    property string focusedWindowId: ""
    readonly property var focusedWindow: {
        const list = root.windows || [];
        const id = root.focusedWindowId;
        for (let i = 0; i < list.length; i++) {
            const w = list[i];
            if (!w)
                continue;
            if (w.focused || (id.length > 0 && (w.id === id || w.address === id)))
                return w;
        }
        return null;
    }

    property string activeOutput: "DP-1"
    property bool dp1HasFullscreen: false
    property string audioProfile: "music"
    property string perfProfile: "desktop"
    property bool gameModeActive: false

    signal osdRequested(string kind, int value, bool muted, string label, string targetOutput)
    signal overlayRequested(string overlay, string mode, string targetOutput)

    // Plain snapshot state (never retain or bind Hyprland toplevel.lastIpcObject).
    property var _rawClients: []
    property var _monitorNamesById: ({})
    property string _activeAddress: ""
    property bool _localDp1Fullscreen: false
    property bool _statusDp1Fullscreen: false

    Component.onCompleted: {
        root._syncEnvironment();
        root.refreshAll();
        root.refreshState();
    }

    function _syncEnvironment() {
        try {
            if (typeof Hyprland !== "undefined" && Hyprland && typeof Hyprland.usingLua === "boolean")
                root.usingLua = Hyprland.usingLua;
        } catch (e) {
            root.usingLua = false;
        }
    }

    function _dispatch(command) {
        if (!command || String(command).length === 0)
            return;
        try {
            if (typeof Hyprland !== "undefined" && Hyprland && typeof Hyprland.dispatch === "function") {
                Hyprland.dispatch(String(command));
                return;
            }
        } catch (e) {}
        root.spawnCommand(["hyprctl", "dispatch", String(command)]);
    }

    function _dispatchBatch(commands) {
        const list = [];
        if (Array.isArray(commands)) {
            for (let i = 0; i < commands.length; i++) {
                const cmd = String(commands[i] || "");
                if (cmd.length > 0)
                    list.push(cmd);
            }
        }
        if (list.length === 0)
            return;
        root.spawnCommand(["hyprctl", "--batch", list.join("; ")]);
    }

    function spawnCommand(cmd) {
        if (cmd === undefined || cmd === null)
            return;
        let argv = null;
        if (Array.isArray(cmd)) {
            if (cmd.length === 0)
                return;
            argv = [];
            for (let i = 0; i < cmd.length; i++)
                argv.push(String(cmd[i]));
        } else {
            const text = String(cmd);
            if (text.length === 0)
                return;
            argv = ["sh", "-c", text];
        }
        try {
            Quickshell.execDetached(argv);
        } catch (e) {}
    }

    function _windowRef(address) {
        const target = (address !== undefined && address !== null && String(address).length > 0)
            ? String(address)
            : root.focusedWindowId;
        return target ? String(target) : "";
    }

    function _focus(ref) {
        if (!ref || ref.length === 0)
            return;
        if (root.usingLua)
            root._dispatch('hl.dsp.focus({ window = "address:' + ref + '" })');
        else
            root._dispatch("focuswindow address:" + ref);
    }

    function focusWindow(address) {
        const ref = root._windowRef(address);
        if (ref.length === 0)
            return;
        root._activeAddress = ref;
        root._focus(ref);
        root._scheduleRefresh();
    }

    function closeWindow(address) {
        const ref = root._windowRef(address);
        if (ref.length === 0)
            return;
        if (root.usingLua)
            root._dispatch('hl.dsp.window.close({ window = "address:' + ref + '" })');
        else
            root._dispatch("closewindow address:" + ref);
        root._scheduleRefresh();
    }

    function toggleMaximize(address) {
        const ref = root._windowRef(address);
        if (ref.length === 0)
            return;
        if (root.usingLua) {
            root._dispatch('hl.dsp.window.fullscreen({ mode = "maximized", window = "address:' + ref + '" })');
        } else {
            root._dispatchBatch([
                "dispatch focuswindow address:" + ref,
                "dispatch fullscreen 1"
            ]);
        }
        root._scheduleRefresh();
    }

    function toggleFullscreen(address) {
        const ref = root._windowRef(address);
        if (ref.length === 0)
            return;
        if (root.usingLua) {
            root._dispatch('hl.dsp.window.fullscreen({ mode = "fullscreen", window = "address:' + ref + '" })');
        } else {
            root._dispatchBatch([
                "dispatch focuswindow address:" + ref,
                "dispatch fullscreen 0"
            ]);
        }
        root._scheduleRefresh();
    }

    function toggleFloating(address) {
        const ref = root._windowRef(address);
        if (ref.length === 0)
            return;
        if (root.usingLua)
            root._dispatch("hl.dsp.window.float({ action = \"toggle\", window = \"address:" + ref + "\" })");
        else
            root._dispatch("togglefloating address:" + ref);
        root._scheduleRefresh();
    }

    function moveWindowToMonitor(address, monitorName, follow) {
        const ref = root._windowRef(address);
        const target = (monitorName !== undefined && monitorName !== null)
            ? String(monitorName)
            : "";
        if (ref.length === 0 || target.length === 0)
            return;
        if (root.usingLua) {
            root._dispatch('hl.dsp.window.move({ monitor = "' + target
                + '", follow = ' + (follow ? "true" : "false")
                + ', window = "address:' + ref + '" })');
        } else {
            const batch = [
                "dispatch focuswindow address:" + ref,
                "dispatch movewindow mon:" + target
            ];
            if (follow)
                batch.push("dispatch focusmonitor " + target);
            root._dispatchBatch(batch);
        }
        root._scheduleRefresh();
    }

    function snapWindow(preset, address) {
        const p = (preset !== undefined && preset !== null) ? String(preset) : "";
        if (p.length === 0)
            return;
        const ref = (address !== undefined && address !== null) ? String(address).trim() : "";
        const cmd = ["/usr/local/bin/gwmctl", "snap", p];
        if (ref.length > 0)
            cmd.push(ref);
        root.spawnCommand(cmd);
        root._scheduleRefresh();
    }

    function setAudioProfile(profile) {
        const p = (profile !== undefined && profile !== null) ? String(profile) : "";
        if (p.length === 0)
            return;
        if (p === "music" || p === "cinema" || p === "game")
            root.audioProfile = p;
        root.spawnCommand(["/usr/local/bin/gwmctl", "audio", "profile", p]);
        root._scheduleStateRefresh();
    }

    function setPerfProfile(profile) {
        const p = (profile !== undefined && profile !== null) ? String(profile) : "";
        if (p.length === 0)
            return;
        if (p === "desktop" || p === "game")
            root.perfProfile = p;
        root.spawnCommand(["/usr/local/bin/gwmctl", "perf", "set", p]);
        root._scheduleStateRefresh();
    }

    function setDpms(on) {
        root.spawnCommand(["/usr/local/bin/gwmctl", "dpms", on ? "on" : "off"]);
        root._scheduleStateRefresh();
    }

    function takeScreenshot(mode) {
        const m = (mode !== undefined && mode !== null && String(mode).length > 0)
            ? String(mode)
            : "output";
        root.spawnCommand(["/usr/local/bin/gwmctl", "screenshot", m]);
    }

    function reloadConfig() {
        root.spawnCommand(["hyprctl", "reload"]);
        root._scheduleRefresh();
    }

    function lockSession() {
        root.spawnCommand(["loginctl", "lock-session"]);
    }

    function logoutSession() {
        root.spawnCommand(["uwsm", "stop"]);
    }

    function requestOsd(kind, value, muted, label) {
        const k = (kind !== undefined && kind !== null && String(kind).length > 0)
            ? String(kind)
            : "volume";
        const v = (typeof value === "number" && isFinite(value)) ? Math.round(value) : -1;
        const m = !!muted;
        const l = (label !== undefined && label !== null) ? String(label) : "";
        const target = root.dp1HasFullscreen
            ? "HDMI-A-1"
            : (root.activeOutput && root.activeOutput.length > 0 ? root.activeOutput : "DP-1");
        root.osdRequested(k, v, m, l, target);
    }

    // -------------------------------------------------------------------------
    // Debounced Snapshot Refresh (avoids reactive lastIpcObject bindings)
    // -------------------------------------------------------------------------
    property bool _refreshPending: false
    property bool _statePending: false

    function _scheduleRefresh() {
        if (!refreshDebounceTimer.running)
            refreshDebounceTimer.restart();
    }

    function _scheduleStateRefresh() {
        if (!stateDebounceTimer.running)
            stateDebounceTimer.restart();
    }

    function refreshAll() {
        root._syncEnvironment();
        root._refreshMonitors();
        root._refreshClients();
        root._refreshActive();
    }

    function _refreshMonitors() {
        if (!monitorsProc.running)
            monitorsProc.running = true;
    }

    function _refreshClients() {
        if (clientsProc.running) {
            root._refreshPending = true;
            return;
        }
        clientsProc.running = true;
    }

    function _refreshActive() {
        if (!activeProc.running)
            activeProc.running = true;
    }

    function refreshState() {
        if (stateProc.running)
            return;
        stateProc.running = true;
    }

    Timer {
        id: refreshDebounceTimer
        interval: 60
        repeat: false
        onTriggered: root.refreshAll()
    }

    Timer {
        id: stateDebounceTimer
        interval: 400
        repeat: false
        onTriggered: root.refreshState()
    }

    Timer {
        interval: 2500
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: root.refreshState()
    }

    Timer {
        interval: 5000
        repeat: true
        running: true
        onTriggered: root.refreshAll()
    }

    // -------------------------------------------------------------------------
    // Hyprland Events
    // -------------------------------------------------------------------------
    Connections {
        target: Hyprland
        function onUsingLuaChanged() {
            root._syncEnvironment();
        }
        function onRawEvent(event) {
            if (!event)
                return;
            // Copy immediately: Quickshell reuses the raw event object.
            const evName = String(event.name || "");
            const evData = String(event.data || "");
            if (evName.length === 0)
                return;

            if (evName === "focusedmon") {
                try {
                    if (typeof Hyprland !== "undefined" && Hyprland && typeof Hyprland.refreshMonitors === "function")
                        Hyprland.refreshMonitors();
                } catch (e) {}
            }

            if (evName === "activewindowv2") {
                const comma = evData.indexOf(",");
                let ref = (comma >= 0 ? evData.slice(0, comma) : evData).trim();
                if (ref.length > 0 && !/^0x/i.test(ref))
                    ref = "0x" + ref;
                root._activeAddress = ref;
            } else if (evName === "activewindow") {
                // Legacy activewindow event has no address; resnapshot will resolve it.
                root._activeAddress = "";
            }

            if (["monitoradded", "monitoraddedv2", "monitorremoved", "monitorremovedv2",
                 "openwindow", "closewindow", "movewindow", "movewindowv2", "activewindow",
                 "activewindowv2", "focusedmon", "workspace", "workspacev2", "urgent",
                 "fullscreen", "floating", "togglegroup", "createworkspace",
                 "destroyworkspace", "renameworkspace", "activespecial"].indexOf(evName) !== -1) {
                root._scheduleRefresh();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Snapshot Processes
    // -------------------------------------------------------------------------
    Process {
        id: clientsProc
        command: ["hyprctl", "clients", "-j"]
        stdout: StdioCollector {
            onStreamFinished: {
                const rawText = (text || "").trim();
                if (rawText.length === 0)
                    return;
                try {
                    const parsed = JSON.parse(rawText);
                    if (Array.isArray(parsed)) {
                        root._rawClients = parsed;
                        root.connected = true;
                        root._rebuildWindows();
                    }
                } catch (e) {
                    root.connected = false;
                }
            }
        }
        onExited: {
            if (root._refreshPending) {
                root._refreshPending = false;
                root._scheduleRefresh();
            }
        }
    }

    Process {
        id: activeProc
        command: ["hyprctl", "activewindow", "-j"]
        stdout: StdioCollector {
            onStreamFinished: {
                try {
                    const obj = JSON.parse(text || "{}");
                    if (obj && typeof obj === "object") {
                        const addr = obj.address ? String(obj.address).trim() : "";
                        if (addr.length > 0)
                            root._activeAddress = addr;
                        root._rebuildWindows();
                    }
                } catch (e) {}
            }
        }
    }

    Process {
        id: monitorsProc
        command: ["hyprctl", "monitors", "-j"]
        stdout: StdioCollector {
            onStreamFinished: {
                try {
                    const arr = JSON.parse(text || "[]");
                    if (!Array.isArray(arr))
                        return;
                    const map = ({});
                    let focusedName = "";
                    for (let i = 0; i < arr.length; i++) {
                        const m = arr[i];
                        if (!m)
                            continue;
                        const name = m.name ? String(m.name) : "";
                        if (name.length === 0)
                            continue;
                        if (m.id !== undefined && m.id !== null)
                            map[String(m.id)] = name;
                        if (m.focused)
                            focusedName = name;
                    }
                    root._monitorNamesById = map;
                    if (focusedName.length > 0)
                        root.activeOutput = focusedName;
                    if (root._rawClients && root._rawClients.length > 0)
                        root._rebuildWindows();
                } catch (e) {}
            }
        }
    }

    Process {
        id: stateProc
        command: ["/usr/local/bin/gwmctl", "status"]
        stdout: StdioCollector {
            onStreamFinished: root._parseDaemonStatus(text)
        }
    }

    // -------------------------------------------------------------------------
    // Snapshot Parsing
    // -------------------------------------------------------------------------
    function _parseDaemonStatus(raw) {
        let obj = null;
        try {
            const lines = String(raw || "").trim().split(/\r?\n/);
            for (let i = lines.length - 1; i >= 0; i--) {
                const line = lines[i].trim();
                if (line.length === 0)
                    continue;
                try {
                    const candidate = JSON.parse(line);
                    if (candidate && typeof candidate === "object") {
                        obj = candidate;
                        break;
                    }
                } catch (e) {}
            }
        } catch (e) {
            return;
        }
        if (!obj)
            return;
        const state = (obj.state && typeof obj.state === "object") ? obj.state : obj;
        const af = state.audioProfile !== undefined ? state.audioProfile : state.audio_profile;
        const pf = state.perfProfile !== undefined ? state.perfProfile : state.perf_profile;
        const gm = state.gameModeActive !== undefined ? state.gameModeActive : state.game_mode_active;
        const dp = state.dp1HasFullscreen !== undefined ? state.dp1HasFullscreen : state.dp1_fullscreen;

        if (typeof af === "string" && (af === "music" || af === "cinema" || af === "game"))
            root.audioProfile = af;
        if (typeof pf === "string" && (pf === "desktop" || pf === "game"))
            root.perfProfile = pf;
        if (gm !== undefined && gm !== null)
            root.gameModeActive = !!gm;
        if (dp !== undefined && dp !== null) {
            root._statusDp1Fullscreen = !!dp;
            root._syncDp1Fullscreen();
        }
    }

    function _rebuildWindows() {
        const raw = root._rawClients || [];
        const monMap = root._monitorNamesById || ({});
        const activeAddr = String(root._activeAddress || "").toLowerCase();
        const entries = [];
        let focusedId = "";

        for (let i = 0; i < raw.length; i++) {
            const c = raw[i];
            if (!c || typeof c !== "object")
                continue;
            const addr = c.address !== undefined && c.address !== null ? String(c.address).trim() : "";
            if (addr.length === 0)
                continue;
            // Filter ghost/unmapped toplevels with missing workspace data.
            if (!c.workspace || typeof c.workspace !== "object")
                continue;
            const wsId = c.workspace.id !== undefined && c.workspace.id !== null
                ? c.workspace.id
                : (c.workspace.address !== undefined && c.workspace.address !== null
                    ? c.workspace.address
                    : c.workspace.name);
            if (wsId === undefined || wsId === null || String(wsId).length === 0)
                continue;

            const className = c.class !== undefined && c.class !== null
                ? String(c.class)
                : (c.className !== undefined && c.className !== null
                    ? String(c.className)
                    : (c.initialClass !== undefined && c.initialClass !== null ? String(c.initialClass) : ""));
            const appId = (c.appId !== undefined && c.appId !== null && String(c.appId).length > 0)
                ? String(c.appId)
                : className;

            const monRaw = c.monitor;
            let monitorName = "";
            if (monRaw !== undefined && monRaw !== null) {
                const key = String(monRaw);
                monitorName = monMap[key] ? String(monMap[key]) : "";
            }
            if (monitorName.length === 0 && c.monitorName)
                monitorName = String(c.monitorName);
            if (monitorName.length === 0 && typeof monRaw === "string")
                monitorName = monRaw;

            const fullRaw = c.fullscreen;
            let maximized = !!c.maximized;
            let fullscreen = false;
            if (fullRaw === 1)
                maximized = true;
            else if (fullRaw === 2)
                fullscreen = true;
            else if (fullRaw === true)
                fullscreen = true;
            else if (typeof fullRaw === "string") {
                const fs = fullRaw.toLowerCase();
                if (fs === "fullscreen" || fs === "2")
                    fullscreen = true;
                else if (fs === "maximized" || fs === "1")
                    maximized = true;
            }
            if (c.fullscreen === true)
                fullscreen = true;

            const isFocused = !!c.focused
                || (activeAddr.length > 0 && addr.toLowerCase() === activeAddr);
            if (isFocused && focusedId.length === 0)
                focusedId = addr;

            entries.push({
                sortKey: (typeof c.focusHistoryID === "number") ? c.focusHistoryID : 999999,
                window: {
                    id: addr,
                    address: addr,
                    appId: appId,
                    className: className,
                    title: c.title !== undefined && c.title !== null ? String(c.title) : "",
                    output: monitorName,
                    monitorName: monitorName,
                    workspaceId: wsId,
                    floating: !!c.floating,
                    maximized: maximized,
                    fullscreen: fullscreen,
                    focused: isFocused,
                    urgent: !!c.urgent
                }
            });
        }

        entries.sort(function(a, b) { return a.sortKey - b.sortKey; });
        const next = [];
        let localDp1Fullscreen = false;
        for (let i = 0; i < entries.length; i++) {
            const w = entries[i].window;
            if (w.fullscreen && (w.monitorName === "DP-1" || w.output === "DP-1"))
                localDp1Fullscreen = true;
            next.push(w);
        }

        root.windows = next;
        root.focusedWindowId = focusedId;
        root._localDp1Fullscreen = localDp1Fullscreen;
        root._syncDp1Fullscreen();
    }

    function _syncDp1Fullscreen() {
        const next = root._localDp1Fullscreen || root._statusDp1Fullscreen;
        if (root.dp1HasFullscreen !== next)
            root.dp1HasFullscreen = next;
    }
}
