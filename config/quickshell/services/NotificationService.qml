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
    readonly property string stateFilePath: StateStore.path("notification_state.json")
    property bool _userMutated: false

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
        }
        onLoadFailed: {
            // Normal on first boot before user toggles DND or mutes an app.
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
            // expire_timeout is already milliseconds per the freedesktop spec
            // (-1 = server default, 0 = never expire). Never rescale small values.
            const timeoutMs = rawTimeout > 0
                ? Math.round(rawTimeout)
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
                expiresAt: (isCritical || rawTimeout === 0) ? 0 : (now + timeoutMs)
            };

            // Add to persistent history (newest first, dedup by id).
            const previous = root.history.find(h => h.id === entry.id);
            if (previous)
                root._detachClosed(previous);
            const nextHistory = [entry].concat(root.history.filter(h => h.id !== entry.id));
            if (nextHistory.length > root.maxHistory) {
                const evicted = nextHistory.slice(root.maxHistory);
                nextHistory.length = root.maxHistory;
                for (let i = 0; i < evicted.length; i++) {
                    root._detachClosed(evicted[i]);
                    root._expireNotification(evicted[i]);
                }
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

            const closedHandler = function() {
                root._removeById(entry.id);
            };
            entry._closedHandler = closedHandler;
            if (notif.closed && typeof notif.closed.connect === "function")
                notif.closed.connect(closedHandler);
        }
    }

    function _detachClosed(entry) {
        if (!entry)
            return;
        const handler = entry._closedHandler;
        entry._closedHandler = null;
        const n = entry.notification;
        if (!handler || !n || !n.closed || typeof n.closed.disconnect !== "function")
            return;
        try {
            n.closed.disconnect(handler);
        } catch (e) {
            // Already disconnected by the notification server.
        }
    }

    function _dismissNotification(entry) {
        if (!entry || !entry.notification)
            return;
        const n = entry.notification;
        if (typeof n.dismiss === "function") {
            try {
                n.dismiss();
            } catch (e) {
                // Server may already have dropped the notification.
            }
        }
    }

    function _expireNotification(entry) {
        if (!entry || !entry.notification)
            return;
        const n = entry.notification;
        if (typeof n.expire === "function") {
            try {
                n.expire();
            } catch (e) {
                // Server may already have dropped the notification.
            }
        }
    }

    Timer {
        interval: 500
        repeat: true
        running: root.activeToasts.length > 0
        onTriggered: {
            const now = Date.now();
            const expired = [];
            const remaining = root.activeToasts.filter(t => {
                if (t.expiresAt === 0)
                    return true;
                if (root._pausedToasts[String(t.id)] !== undefined)
                    return true;
                if (t.expiresAt > now)
                    return true;
                expired.push(t);
                return false;
            });
            if (expired.length > 0) {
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
        const removedToasts = activeToasts.filter(t => t.id === id);
        for (let i = 0; i < removedToasts.length; i++)
            _detachClosed(removedToasts[i]);
        const nextToasts = activeToasts.filter(t => t.id !== id);
        if (nextToasts.length !== activeToasts.length)
            activeToasts = nextToasts;

        const removedHistory = history.filter(h => h.id === id);
        for (let j = 0; j < removedHistory.length; j++)
            _detachClosed(removedHistory[j]);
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
        StateStore.save("notification_state.json", payload);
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
        _detachClosed(entry);
        history = history.filter(h => h.id !== entry.id);
        _dismissNotification(entry);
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
            _detachClosed(removed[i]);
            _dismissNotification(removed[i]);
        }
    }

    function clearAll() {
        const snapshot = history.slice();
        _pausedToasts = ({});
        activeToasts = [];
        history = [];
        unreadCount = 0;
        for (let i = 0; i < snapshot.length; i++) {
            _detachClosed(snapshot[i]);
            _dismissNotification(snapshot[i]);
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
