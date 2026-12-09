pragma Singleton

import Quickshell
import Quickshell.Io
import Quickshell.Services.Notifications
import QtQuick

Singleton {
    id: root

    property bool dnd: false
    property var mutedApps: ({})
    property var history: []
    property var activeToasts: []
    property int unreadCount: 0
    property int timeTick: 0
    property var _pausedToasts: ({})

    // Persistent DND & Muted Apps State ($XDG_STATE_HOME/gwm/notification_state.json)
    readonly property string stateFilePath: {
        const xdgState = Quickshell.env("XDG_STATE_HOME");
        if (xdgState && xdgState.length > 0)
            return xdgState + "/gwm/notification_state.json";
        const home = Quickshell.env("HOME") || "/tmp";
        return home + "/.local/state/gwm/notification_state.json";
    }
    property bool _prefsLoaded: false
    property bool _userMutated: false
    property string _queuedStateJson: ""
    property bool _hasQueuedStateSave: false

    readonly property int totalCount: history.length
    readonly property var mutedAppList: Object.keys(mutedApps).filter(k => !!mutedApps[k]).sort()

    readonly property int maxHistory: 50
    readonly property int maxVisibleToasts: 4
    readonly property int unhoverGraceMs: 1500

    FileView {
        id: notifStateFile
        path: root.stateFilePath
        preload: true
        printErrors: false
        onLoaded: {
            root._parseStoredState(notifStateFile.text());
            root._prefsLoaded = true;
        }
        onLoadFailed: {
            // Normal on first boot before user toggles DND or mutes an app.
            root._prefsLoaded = true;
        }
    }

    Process {
        id: saveStateProc
        onExited: {
            if (root._hasQueuedStateSave) {
                const nextJson = root._queuedStateJson;
                root._queuedStateJson = "";
                root._hasQueuedStateSave = false;
                root._writeStateJson(nextJson);
            }
        }
    }

    NotificationServer {
        id: server
        keepOnReload: true
        bodySupported: true
        actionsSupported: true
        actionIconsSupported: true
        imageSupported: true
        persistenceSupported: true

        onNotification: notif => {
            if (!notif)
                return;

            notif.tracked = true;

            const appName = notif.appName || "System";
            const muted = root.isAppMuted(appName);
            const now = Date.now();
            const isCritical = notif.urgency === NotificationUrgency.Critical;
            const rawTimeout = isFinite(notif.expireTimeout) ? notif.expireTimeout : -1;
            const timeoutMs = rawTimeout > 0
                ? (rawTimeout < 1000 ? Math.round(rawTimeout * 1000) : Math.round(rawTimeout))
                : (isCritical ? 10000 : 5000);

            const entry = {
                id: notif.id,
                notification: notif,
                appName: appName,
                appIcon: notif.appIcon || "",
                desktopEntry: notif.desktopEntry || "",
                summary: notif.summary || "",
                body: notif.body || "",
                image: notif.image || "",
                urgency: notif.urgency,
                actions: notif.actions ? notif.actions : [],
                timestamp: now,
                expiresAt: isCritical ? 0 : (now + timeoutMs)
            };

            // Add to persistent history (newest first, dedup by id).
            const nextHistory = [entry].concat(root.history.filter(h => h.id !== entry.id));
            if (nextHistory.length > root.maxHistory) {
                nextHistory.length = root.maxHistory;
            }
            root.history = nextHistory;

            if (!muted) {
                root.unreadCount = root.unreadCount + 1;
            }

            // Show toast on HDMI-A-1 unless DND is active (critical overrides DND) or app is muted.
            if (!muted && (!root.dnd || isCritical)) {
                delete root._pausedToasts[String(entry.id)];
                const nextToasts = [entry].concat(root.activeToasts.filter(t => t.id !== entry.id));
                if (nextToasts.length > root.maxVisibleToasts) {
                    nextToasts.length = root.maxVisibleToasts;
                }
                root.activeToasts = nextToasts;
                root._prunePausedToasts();
            }

            notif.closed.connect(() => {
                root._removeById(entry.id);
            });
        }
    }

    Timer {
        interval: 500
        repeat: true
        running: root.activeToasts.length > 0
        onTriggered: {
            const now = Date.now();
            const remaining = root.activeToasts.filter(t => {
                if (t.expiresAt === 0)
                    return true;
                if (root._pausedToasts[String(t.id)] !== undefined)
                    return true;
                return t.expiresAt > now;
            });
            if (remaining.length !== root.activeToasts.length) {
                root.activeToasts = remaining;
                root._prunePausedToasts();
            }
        }
    }

    Timer {
        interval: 30000
        repeat: true
        running: root.history.length > 0 || root.activeToasts.length > 0
        onTriggered: root.timeTick = root.timeTick + 1
    }

    function _prunePausedToasts() {
        const activeIds = ({});
        for (let i = 0; i < activeToasts.length; i++) {
            activeIds[String(activeToasts[i].id)] = true;
        }
        const keys = Object.keys(_pausedToasts);
        for (let j = 0; j < keys.length; j++) {
            if (!activeIds[keys[j]])
                delete _pausedToasts[keys[j]];
        }
    }

    function setToastHovered(id, hovered) {
        if (id === undefined || id === null)
            return;
        const key = String(id);
        const now = Date.now();
        if (hovered) {
            if (_pausedToasts[key] !== undefined)
                return;
            let target = null;
            for (let i = 0; i < activeToasts.length; i++) {
                if (activeToasts[i].id === id) {
                    target = activeToasts[i];
                    break;
                }
            }
            if (!target)
                return;
            const remainingMs = target.expiresAt === 0 ? 0 : Math.max(0, target.expiresAt - now);
            _pausedToasts[key] = { remainingMs: remainingMs };
        } else {
            const paused = _pausedToasts[key];
            if (paused === undefined)
                return;
            delete _pausedToasts[key];
            for (let i = 0; i < activeToasts.length; i++) {
                if (activeToasts[i].id === id) {
                    if (activeToasts[i].expiresAt !== 0) {
                        const resumeMs = Math.max(paused.remainingMs, unhoverGraceMs);
                        activeToasts[i].expiresAt = now + resumeMs;
                    }
                    break;
                }
            }
        }
    }

    function refreshTimestamps() {
        timeTick = timeTick + 1;
    }

    function _removeById(id) {
        delete _pausedToasts[String(id)];
        const nextToasts = activeToasts.filter(t => t.id !== id);
        if (nextToasts.length !== activeToasts.length)
            activeToasts = nextToasts;

        const nextHistory = history.filter(h => h.id !== id);
        if (nextHistory.length !== history.length)
            history = nextHistory;
    }

    function _parseStoredState(raw) {
        if (_userMutated)
            return;
        const text = (raw || "").trim();
        if (text.length === 0)
            return;
        try {
            const parsed = JSON.parse(text);
            if (parsed && typeof parsed === "object") {
                if (typeof parsed.dnd === "boolean") {
                    dnd = parsed.dnd;
                    if (dnd) {
                        _pausedToasts = ({});
                        activeToasts = [];
                    }
                }
                if (Array.isArray(parsed.muted_apps)) {
                    const nextMuted = ({});
                    for (let i = 0; i < parsed.muted_apps.length; i++) {
                        const name = String(parsed.muted_apps[i] || "").trim().toLowerCase();
                        if (name.length > 0)
                            nextMuted[name] = true;
                    }
                    mutedApps = nextMuted;
                }
            }
        } catch (e) {
            console.warn("[NotificationService] Failed to parse notification_state.json:", e);
        }
    }

    function _persistState() {
        const payload = {
            dnd: !!dnd,
            muted_apps: Object.keys(mutedApps).filter(k => !!mutedApps[k]).sort()
        };
        const json = JSON.stringify(payload, null, 2) + "\n";
        if (saveStateProc.running) {
            _queuedStateJson = json;
            _hasQueuedStateSave = true;
            return;
        }
        _writeStateJson(json);
    }

    function _writeStateJson(jsonStr) {
        saveStateProc.command = [
            "sh", "-c",
            "dir=\"$(dirname -- \"$1\")\" && mkdir -p -- \"$dir\" && tmp=\"$1.tmp.$$\" && printf '%s' \"$2\" > \"$tmp\" && mv -f -- \"$tmp\" \"$1\"",
            "gwm-save-notif-state",
            root.stateFilePath,
            jsonStr
        ];
        saveStateProc.running = true;
    }

    function toggleDnd() {
        _userMutated = true;
        dnd = !dnd;
        if (dnd) {
            _pausedToasts = ({});
            activeToasts = [];
        }
        _persistState();
    }

    function setDnd(enabled) {
        const next = !!enabled;
        if (dnd === next && _userMutated)
            return;
        _userMutated = true;
        dnd = next;
        if (dnd) {
            _pausedToasts = ({});
            activeToasts = [];
        }
        _persistState();
    }

    function markAllRead() {
        unreadCount = 0;
    }

    function dismissToast(id) {
        delete _pausedToasts[String(id)];
        activeToasts = activeToasts.filter(t => t.id !== id);
    }

    function dismissEntry(entry) {
        if (!entry)
            return;
        dismissToast(entry.id);
        history = history.filter(h => h.id !== entry.id);
        if (entry.notification && typeof entry.notification.dismiss === "function") {
            entry.notification.dismiss();
        }
    }

    function dismissApp(appName) {
        if (!appName)
            return;
        const key = String(appName).trim().toLowerCase();
        if (key.length === 0)
            return;
        const removed = history.filter(h => (h.appName || "System").trim().toLowerCase() === key);
        activeToasts = activeToasts.filter(t => (t.appName || "System").trim().toLowerCase() !== key);
        history = history.filter(h => (h.appName || "System").trim().toLowerCase() !== key);
        _prunePausedToasts();
        for (let i = 0; i < removed.length; i++) {
            const n = removed[i].notification;
            if (n && typeof n.dismiss === "function") {
                n.dismiss();
            }
        }
    }

    function clearAll() {
        const snapshot = history.slice();
        _pausedToasts = ({});
        activeToasts = [];
        history = [];
        unreadCount = 0;
        for (let i = 0; i < snapshot.length; i++) {
            const n = snapshot[i].notification;
            if (n && typeof n.dismiss === "function") {
                n.dismiss();
            }
        }
    }

    function isAppMuted(appName) {
        if (!appName)
            return false;
        return !!mutedApps[appName.toLowerCase()];
    }

    function muteApp(appName) {
        if (!appName)
            return;
        _userMutated = true;
        const key = appName.toLowerCase();
        const copy = Object.assign({}, mutedApps);
        copy[key] = true;
        mutedApps = copy;
        activeToasts = activeToasts.filter(t => (t.appName || "").toLowerCase() !== key);
        _prunePausedToasts();
        _persistState();
    }

    function unmuteApp(appName) {
        if (!appName)
            return;
        _userMutated = true;
        const key = appName.toLowerCase();
        const copy = Object.assign({}, mutedApps);
        delete copy[key];
        mutedApps = copy;
        _persistState();
    }

    function invokeAction(entry, action) {
        if (action && typeof action.invoke === "function") {
            action.invoke();
        }
        if (entry) {
            dismissToast(entry.id);
        }
    }

    function formatRelativeTime(timestampMs, _tick) {
        void _tick;
        if (!timestampMs)
            return "";
        const diffSec = Math.max(0, Math.floor((Date.now() - timestampMs) / 1000));
        if (diffSec < 60)
            return "now";
        const mins = Math.floor(diffSec / 60);
        if (mins < 60)
            return mins + "m";
        const hrs = Math.floor(mins / 60);
        if (hrs < 24)
            return hrs + "h";
        return Math.floor(hrs / 24) + "d";
    }
}
