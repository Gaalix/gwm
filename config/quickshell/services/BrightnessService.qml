pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    // -------------------------------------------------------------------------
    // Public State & Readouts
    // -------------------------------------------------------------------------
    property bool available: false
    property bool probing: false
    property var displays: [] // Array of DisplayEntry QtObjects (sorted: WOLED DP-1, IPS HDMI-A-1)

    // -------------------------------------------------------------------------
    // Internal Probe State
    // -------------------------------------------------------------------------
    property bool _ddcutilMissing: false
    property string _detectBuffer: ""
    property var _readQueue: []
    property var _readResults: []
    property var _activeReadCandidate: null
    property string _getVcpBuffer: ""
    property bool _refreshPending: false

    Component.onCompleted: root.refresh()

    Component.onDestruction: {
        root._destroyEntries(root.displays);
        root.displays = [];
    }

    Connections {
        target: Quickshell
        ignoreUnknownSignals: true
        function onScreensChanged() {
            root._scheduleHotplugRefresh();
        }
    }

    Timer {
        id: hotplugDebounce
        interval: 1200
        repeat: false
        onTriggered: root.refresh()
    }

    // -------------------------------------------------------------------------
    // Per-Monitor Controller Component (200 ms debounce + in-flight coalescing)
    // -------------------------------------------------------------------------
    Component {
        id: displayEntryComponent

        QtObject {
            id: entry

            property int bus: -1
            property int displayNumber: 0
            property string label: ""
            property string model: ""
            property string serial: ""
            property string connector: ""
            property real value: 0.5
            property int percent: 50
            property int rawValue: 50
            property int maxValue: 100
            property bool busy: false

            property bool _inFlight: false
            property bool _hasPending: false
            property int _pendingRaw: 50
            property int _lastSentRaw: -1
            property string _setStderr: ""

            property Timer _debounceTimer: Timer {
                interval: 200
                repeat: false
                onTriggered: entry._flushPending()
            }

            property Timer _readbackTimer: Timer {
                interval: 1200
                repeat: false
                onTriggered: root.refresh()
            }

            property Process _setProc: Process {
                stderr: StdioCollector {
                    onStreamFinished: entry._setStderr = (text || "").trim()
                }
                onExited: exitCode => {
                    entry._inFlight = false;
                    if (exitCode !== 0) {
                        entry._lastSentRaw = -1;
                        if (entry._setStderr.length > 0)
                            console.warn("[BrightnessService] ddcutil setvcp failed (bus " + entry.bus + "):", entry._setStderr.split("\n")[0]);
                        entry._readbackTimer.restart();
                    }
                    if (entry._hasPending && !entry._debounceTimer.running) {
                        entry._flushPending();
                    } else if (!entry._hasPending) {
                        entry.busy = false;
                    }
                }
            }

            Component.onDestruction: {
                entry._debounceTimer.stop();
                entry._readbackTimer.stop();
                entry._hasPending = false;
            }

            function scheduleRaw(rawTarget) {
                const maxV = entry.maxValue > 0 ? entry.maxValue : 100;
                const clampedRaw = Math.max(0, Math.min(maxV, Math.round(rawTarget)));
                const val01 = clampedRaw / maxV;
                entry.rawValue = clampedRaw;
                entry.value = val01;
                entry.percent = Math.max(0, Math.min(100, Math.round(val01 * 100)));
                entry._pendingRaw = clampedRaw;
                entry._hasPending = true;
                entry._debounceTimer.restart();
            }

            function _flushPending() {
                if (!entry._hasPending || entry._inFlight)
                    return;
                const target = entry._pendingRaw;
                entry._hasPending = false;
                if (target === entry._lastSentRaw) {
                    entry.busy = false;
                    return;
                }
                if (entry.bus < 0) {
                    entry.busy = false;
                    return;
                }
                entry._inFlight = true;
                entry._lastSentRaw = target;
                entry._setStderr = "";
                entry.busy = true;
                entry._setProc.command = [
                    "ddcutil",
                    "--bus", String(entry.bus),
                    "--sleep-multiplier", "0.2",
                    "--disable-dynamic-sleep",
                    "--noverify",
                    "setvcp", "10", String(target)
                ];
                entry._setProc.running = true;
            }
        }
    }

    // -------------------------------------------------------------------------
    // Non-Blocking Startup / Refresh Detection Processes
    // -------------------------------------------------------------------------
    Process {
        id: detectProc
        command: [
            "sh",
            "-c",
            "command -v ddcutil >/dev/null 2>&1 || exit 127; exec ddcutil --disable-dynamic-sleep detect --terse --sleep-multiplier .2 2>/dev/null"
        ]
        stdout: StdioCollector {
            onStreamFinished: root._detectBuffer = text
        }
        onExited: exitCode => {
            if (exitCode === 127) {
                root._ddcutilMissing = true;
                root._applyDetectedDisplays([]);
                root._finishProbe();
                return;
            }
            root._ddcutilMissing = false;
            const candidates = root._parseDetectOutput(root._detectBuffer);
            root._detectBuffer = "";
            if (candidates.length === 0) {
                root._applyDetectedDisplays([]);
                root._finishProbe();
                return;
            }
            root._readQueue = candidates;
            root._readResults = [];
            root._readNextInitialBrightness();
        }
    }

    Process {
        id: getVcpProc
        stdout: StdioCollector {
            onStreamFinished: root._getVcpBuffer = text
        }
        stderr: StdioCollector {
            onStreamFinished: {}
        }
        onExited: exitCode => {
            const cand = root._activeReadCandidate;
            const out = root._getVcpBuffer;
            root._activeReadCandidate = null;
            root._getVcpBuffer = "";

            if (cand && exitCode === 0) {
                const vcp = root._parseGetVcpOutput(out);
                if (vcp && vcp.maxValue > 0) {
                    const val01 = Math.max(0.0, Math.min(1.0, vcp.rawValue / vcp.maxValue));
                    root._readResults.push({
                        bus: cand.bus,
                        displayNumber: cand.displayNumber,
                        label: cand.label,
                        model: cand.model,
                        serial: cand.serial,
                        connector: cand.connector,
                        sortRank: cand.sortRank,
                        rawValue: vcp.rawValue,
                        maxValue: vcp.maxValue,
                        value: val01,
                        percent: Math.max(0, Math.min(100, Math.round(val01 * 100)))
                    });
                }
            }
            root._readNextInitialBrightness();
        }
    }

    // -------------------------------------------------------------------------
    // Public API
    // -------------------------------------------------------------------------
    function refresh() {
        if (root.probing || detectProc.running || getVcpProc.running) {
            root._refreshPending = true;
            return;
        }
        root._refreshPending = false;
        root.probing = true;
        root._detectBuffer = "";
        root._getVcpBuffer = "";
        root._readQueue = [];
        root._readResults = [];
        root._activeReadCandidate = null;
        detectProc.running = true;
    }

    function _scheduleHotplugRefresh() {
        hotplugDebounce.restart();
    }

    function _finishProbe() {
        root.probing = false;
        if (root._refreshPending) {
            root._refreshPending = false;
            hotplugDebounce.restart();
        }
    }

    function setBrightness(index, value01) {
        if (index < 0 || index >= root.displays.length || !isFinite(value01))
            return;
        const entry = root.displays[index];
        if (!entry)
            return;
        const clamped = Math.max(0.0, Math.min(1.0, value01));
        const maxV = entry.maxValue > 0 ? entry.maxValue : 100;
        entry.scheduleRaw(Math.round(clamped * maxV));
    }

    function adjustBrightness(index, delta01) {
        if (index < 0 || index >= root.displays.length || !isFinite(delta01))
            return;
        const entry = root.displays[index];
        if (!entry)
            return;
        root.setBrightness(index, entry.value + delta01);
    }

    function setBusBrightness(bus, percent) {
        if (!isFinite(bus) || !isFinite(percent))
            return;
        const clampedPct = Math.max(0.0, Math.min(100.0, percent));
        for (let i = 0; i < root.displays.length; i++) {
            const entry = root.displays[i];
            if (entry && entry.bus === bus) {
                const maxV = entry.maxValue > 0 ? entry.maxValue : 100;
                entry.scheduleRaw(Math.round((clampedPct / 100.0) * maxV));
                return;
            }
        }
    }

    // -------------------------------------------------------------------------
    // Internal Helpers & Parsers
    // -------------------------------------------------------------------------
    function _readNextInitialBrightness() {
        if (root._readQueue.length === 0) {
            root._applyDetectedDisplays(root._readResults);
            root._readResults = [];
            root._finishProbe();
            return;
        }
        const next = root._readQueue.shift();
        root._activeReadCandidate = next;
        root._getVcpBuffer = "";
        getVcpProc.command = [
            "ddcutil",
            "--bus", String(next.bus),
            "--sleep-multiplier", "0.2",
            "--disable-dynamic-sleep",
            "getvcp", "10", "--terse"
        ];
        getVcpProc.running = true;
    }

    function _applyDetectedDisplays(items) {
        const sorted = (items || []).slice().sort((a, b) => {
            if (a.sortRank !== b.sortRank)
                return a.sortRank - b.sortRank;
            return a.bus - b.bus;
        });

        const nextEntries = [];
        for (let i = 0; i < sorted.length; i++) {
            const d = sorted[i];
            const obj = displayEntryComponent.createObject(root, {
                bus: d.bus,
                displayNumber: d.displayNumber,
                label: d.label,
                model: d.model,
                serial: d.serial,
                connector: d.connector,
                value: d.value,
                percent: d.percent,
                rawValue: d.rawValue,
                maxValue: d.maxValue,
                _pendingRaw: d.rawValue,
                _lastSentRaw: d.rawValue
            });
            if (obj)
                nextEntries.push(obj);
        }

        const previous = root.displays;
        root.displays = nextEntries;
        root.available = nextEntries.length > 0;
        root._destroyEntries(previous);
    }

    function _destroyEntries(list) {
        if (!list)
            return;
        for (let i = 0; i < list.length; i++) {
            const item = list[i];
            if (!item)
                continue;
            if (item._debounceTimer)
                item._debounceTimer.stop();
            item.destroy();
        }
    }

    function _findScreenForDisplay(raw) {
        const screens = Quickshell.screens || [];
        const conn = (raw.connector || "").trim();
        const rawModel = (raw.model || "").trim().toLowerCase();
        if (conn.length > 0) {
            for (let i = 0; i < screens.length; i++) {
                const s = screens[i];
                if (s && String(s.name || "") === conn)
                    return { screen: s, index: i };
            }
        }
        if (rawModel.length > 0) {
            for (let j = 0; j < screens.length; j++) {
                const s = screens[j];
                if (!s)
                    continue;
                const sm = String(s.model || "").trim().toLowerCase();
                if (sm.length > 0 && (sm.indexOf(rawModel) !== -1 || rawModel.indexOf(sm) !== -1))
                    return { screen: s, index: j };
            }
        }
        return { screen: null, index: -1 };
    }

    function _resolveDisplayMeta(raw) {
        const model = (raw.model || "").trim();
        const mfg = (raw.mfg || "").trim();
        const match = root._findScreenForDisplay(raw);
        const screen = match.screen;
        const conn = (raw.connector || "").trim().length > 0
            ? (raw.connector || "").trim()
            : (screen ? String(screen.name || "") : "");
        const modelName = model.length > 0
            ? model
            : (screen ? String(screen.model || "").trim() : "");

        const baseName = modelName.length > 0
            ? modelName
            : (mfg.length > 0 ? mfg : ("Display " + raw.displayNumber));
        const label = conn.length > 0 ? (baseName + " \u00B7 " + conn) : baseName;
        let sortRank = 10 + Math.max(0, raw.bus);
        if (match.index >= 0)
            sortRank = match.index;
        else if (conn === "DP-1")
            sortRank = 0;
        else if (conn === "HDMI-A-1")
            sortRank = 1;

        return {
            label: label,
            connector: conn,
            sortRank: sortRank
        };
    }

    function _parseDetectOutput(raw) {
        if (!raw || raw.trim().length === 0)
            return [];

        const lines = raw.split(/\r?\n/);
        const results = [];
        const seenBuses = {};
        let current = null;
        let validBlock = false;

        function flushCurrent() {
            if (!validBlock || !current || current.bus < 0)
                return;
            if (seenBuses[current.bus])
                return;
            seenBuses[current.bus] = true;
            const meta = root._resolveDisplayMeta(current);
            results.push({
                bus: current.bus,
                displayNumber: current.displayNumber,
                mfg: current.mfg,
                model: current.model,
                serial: current.serial,
                connector: meta.connector,
                label: meta.label,
                sortRank: meta.sortRank
            });
        }

        for (let i = 0; i < lines.length; i++) {
            const line = lines[i];
            if (line.trim().length === 0)
                continue;

            const isIndented = /^\s+/.test(line);
            if (!isIndented) {
                flushCurrent();
                const dispMatch = line.match(/^Display\s+(\d+)/i);
                if (dispMatch) {
                    current = {
                        displayNumber: parseInt(dispMatch[1], 10),
                        bus: -1,
                        mfg: "",
                        model: "",
                        serial: "",
                        connector: ""
                    };
                    validBlock = true;
                } else {
                    current = null;
                    validBlock = false;
                }
                continue;
            }

            if (!validBlock || !current)
                continue;

            const trimmed = line.trim();
            const busMatch = trimmed.match(/^I2C\s+bus:\s*\/dev\/i2c-(\d+)/i);
            if (busMatch) {
                current.bus = parseInt(busMatch[1], 10);
                continue;
            }

            const connMatch = trimmed.match(/^DRM[_ ]connector:\s*(.+)$/i);
            if (connMatch) {
                current.connector = connMatch[1].trim().replace(/^card\d+-/i, "");
                continue;
            }

            const monMatch = trimmed.match(/^Monitor:\s*(.+)$/i);
            if (monMatch) {
                const parts = monMatch[1].trim().split(":");
                current.mfg = (parts[0] || "").trim();
                current.model = (parts[1] || "").trim();
                current.serial = parts.length > 2 ? parts.slice(2).join(":").trim() : "";
                continue;
            }
        }

        flushCurrent();

        results.sort((a, b) => {
            if (a.sortRank !== b.sortRank)
                return a.sortRank - b.sortRank;
            return a.bus - b.bus;
        });
        return results;
    }

    function _parseGetVcpOutput(raw) {
        if (!raw)
            return null;
        const lines = raw.split(/\r?\n/);
        for (let i = 0; i < lines.length; i++) {
            const m = lines[i].trim().match(/^VCP\s+10\s+C\s+(\d+)\s+(\d+)/i);
            if (m) {
                const cur = parseInt(m[1], 10);
                const max = parseInt(m[2], 10);
                if (!isNaN(cur) && !isNaN(max) && max > 0) {
                    return { rawValue: Math.max(0, Math.min(max, cur)), maxValue: max };
                }
            }
        }
        return null;
    }
}
