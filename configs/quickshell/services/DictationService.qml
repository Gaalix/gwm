pragma Singleton

import Quickshell
import Quickshell.Services.SystemTray
import QtQuick

// Zero-polling reactive dictation state backed by Hex's StatusNotifierItem
// (`id === "hex"` / `tooltipTitle`: "Hex Dictation" | "Hex Dictation: recording" | "Hex Dictation: transcribing").
// Quickshell 0.3.0 subscribes to org.kde.StatusNotifierItem.NewToolTip & PropertiesChanged
// and notifies SystemTrayItem.tooltipTitleChanged immediately on every state change.
Singleton {
    id: root

    readonly property var trayItems: SystemTray.items ? SystemTray.items.values : []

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
        Quickshell.execDetached(["hex", "dictation", "toggle"]);
    }

    function cancelDictation() {
        Quickshell.execDetached(["hex", "dictation", "cancel"]);
    }

    function openApp() {
        if (hexItem && typeof hexItem.activate === "function") {
            hexItem.activate();
        } else {
            Quickshell.execDetached(["hex"]);
        }
    }
}
