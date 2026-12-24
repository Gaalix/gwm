pragma Singleton

import Quickshell
import Quickshell.Io
import Quickshell.Services.SystemTray
import QtQuick

// Zero-polling reactive dictation state backed by Hex's StatusNotifierItem
// (`id === "hex"` / `tooltipTitle`: "Hex Dictation" | "Hex Dictation: recording" | "Hex Dictation: transcribing").
// Quickshell 0.3.0 subscribes to org.kde.StatusNotifierItem.NewToolTip & PropertiesChanged
// and notifies SystemTrayItem.tooltipTitleChanged immediately on every state change.
Singleton {
    id: root

    readonly property var trayItems: SystemTray.items ? SystemTray.items.values : []

    property bool _hexBinaryAvailable: false

    Process {
        id: hexProbeProc
        running: true
        command: ["sh", "-c", "command -v hex >/dev/null 2>&1"]
        stdout: StdioCollector {
            onStreamFinished: {}
        }
        onExited: exitCode => {
            root._hexBinaryAvailable = (exitCode === 0);
        }
    }

    readonly property var hexItem: {
        const items = trayItems || [];
        for (let i = 0; i < items.length; i++) {
            const item = items[i];
            if (!item)
                continue;
            const itemId = (item.id || "").toLowerCase();
            if (itemId === "hex" || itemId === "anomaly.hex")
                return item;
            const tip = (item.tooltipTitle || "").toLowerCase();
            if (tip.startsWith("hex dictation"))
                return item;
        }
        return null;
    }

    readonly property bool binaryAvailable: _hexBinaryAvailable || hexItem !== null
    readonly property bool available: hexItem !== null
    readonly property string tooltipTitle: hexItem ? (hexItem.tooltipTitle || "") : ""

    // "idle" | "recording" | "transcribing"
    readonly property string state: {
        if (!hexItem)
            return "idle";
        const lower = tooltipTitle.toLowerCase();
        if (lower.indexOf("recording") !== -1)
            return "recording";
        if (lower.indexOf("transcribing") !== -1)
            return "transcribing";
        return "idle";
    }

    readonly property bool recording: state === "recording"
    readonly property bool transcribing: state === "transcribing"
    readonly property bool active: recording || transcribing

    function isHexItem(item) {
        if (!item)
            return false;
        if (hexItem && item === hexItem)
            return true;
        const itemId = (item.id || "").toLowerCase();
        if (itemId === "hex" || itemId === "anomaly.hex")
            return true;
        const tip = (item.tooltipTitle || "").toLowerCase();
        return tip.startsWith("hex dictation");
    }

    function toggleDictation() {
        if (!binaryAvailable)
            return;
        Quickshell.execDetached(["hex", "dictation", "toggle"]);
    }

    function cancelDictation() {
        if (!binaryAvailable)
            return;
        Quickshell.execDetached(["hex", "dictation", "cancel"]);
    }

    function openApp() {
        if (!binaryAvailable)
            return;
        if (hexItem && typeof hexItem.activate === "function") {
            hexItem.activate();
        } else {
            Quickshell.execDetached(["hex"]);
        }
    }
}
