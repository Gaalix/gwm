pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    // Ordered list of normalized (lowercase) DesktopEntry IDs pinned by the user.
    // Persisted in $XDG_STATE_HOME/gwm/pinned_apps.json (fallback ~/.local/state/gwm/pinned_apps.json).
    property var pinnedIds: []
    property bool loaded: false

    readonly property string stateFilePath: StateStore.path("pinned_apps.json")

    FileView {
        id: stateFile
        path: root.stateFilePath
        preload: true
        printErrors: false
        onLoaded: {
            root._parseStoredJson(stateFile.text());
            root.loaded = true;
        }
        onLoadFailed: {
            // Normal on first run before the user has pinned any app.
            root.pinnedIds = [];
            root.loaded = true;
        }
    }

    function _normalizeId(appId) {
        if (appId === undefined || appId === null)
            return "";
        return String(appId).trim().toLowerCase();
    }

    function _parseStoredJson(raw) {
        const text = (raw || "").trim();
        if (text.length === 0) {
            pinnedIds = [];
            return;
        }
        try {
            const parsed = JSON.parse(text);
            const arr = Array.isArray(parsed)
                ? parsed
                : (parsed && Array.isArray(parsed.pinned) ? parsed.pinned : []);
            const seen = ({});
            const cleaned = [];
            for (let i = 0; i < arr.length; i++) {
                const norm = _normalizeId(arr[i]);
                if (norm.length > 0 && !seen[norm]) {
                    seen[norm] = true;
                    cleaned.push(norm);
                }
            }
            pinnedIds = cleaned;
        } catch (e) {
            console.warn("[PinnedAppsService] Failed to parse pinned_apps.json:", e);
            pinnedIds = [];
        }
    }

    function _persist() {
        StateStore.save("pinned_apps.json", pinnedIds);
    }

    function pinIndex(appId) {
        const norm = _normalizeId(appId);
        if (norm.length === 0)
            return -1;
        return pinnedIds.indexOf(norm);
    }

    function isPinned(appId) {
        return pinIndex(appId) !== -1;
    }

    function pin(appId) {
        const norm = _normalizeId(appId);
        if (norm.length === 0 || isPinned(norm))
            return;
        pinnedIds = pinnedIds.concat([norm]);
        _persist();
    }

    function unpin(appId) {
        const norm = _normalizeId(appId);
        if (norm.length === 0 || !isPinned(norm))
            return;
        pinnedIds = pinnedIds.filter(id => id !== norm);
        _persist();
    }

    function togglePin(appId) {
        const norm = _normalizeId(appId);
        if (norm.length === 0)
            return;
        if (isPinned(norm)) {
            unpin(norm);
        } else {
            pin(norm);
        }
    }
}
