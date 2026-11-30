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

    readonly property string stateFilePath: {
        const xdgState = Quickshell.env("XDG_STATE_HOME");
        if (xdgState && xdgState.length > 0)
            return xdgState + "/gwm/pinned_apps.json";
        const home = Quickshell.env("HOME") || "/tmp";
        return home + "/.local/state/gwm/pinned_apps.json";
    }

    property string _queuedJson: ""
    property bool _hasQueuedSave: false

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

    Process {
        id: saveProc
        onExited: {
            if (root._hasQueuedSave) {
                const nextJson = root._queuedJson;
                root._queuedJson = "";
                root._hasQueuedSave = false;
                root._writeJson(nextJson);
            }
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
        const json = JSON.stringify(pinnedIds, null, 2) + "\n";
        if (saveProc.running) {
            _queuedJson = json;
            _hasQueuedSave = true;
            return;
        }
        _writeJson(json);
    }

    function _writeJson(jsonStr) {
        saveProc.command = [
            "sh", "-c",
            "dir=\"$(dirname -- \"$1\")\" && mkdir -p -- \"$dir\" && tmp=\"$1.tmp.$$\" && printf '%s' \"$2\" > \"$tmp\" && mv -f -- \"$tmp\" \"$1\"",
            "gwm-save-pins",
            root.stateFilePath,
            jsonStr
        ];
        saveProc.running = true;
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
