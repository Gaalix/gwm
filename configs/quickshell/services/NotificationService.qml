pragma Singleton

import Quickshell
import Quickshell.Services.Notifications
import QtQuick

Singleton {
    id: root

    property bool dnd: false
    property var mutedApps: ({})
    property var history: []
    property var activeToasts: []
    property int unreadCount: 0

    readonly property int totalCount: history.length
    readonly property var mutedAppList: Object.keys(mutedApps).filter(k => !!mutedApps[k]).sort()

    readonly property int maxHistory: 50
    readonly property int maxVisibleToasts: 4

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
                const nextToasts = [entry].concat(root.activeToasts.filter(t => t.id !== entry.id));
                if (nextToasts.length > root.maxVisibleToasts) {
                    nextToasts.length = root.maxVisibleToasts;
                }
                root.activeToasts = nextToasts;
            }

            notif.closed.connect(() => {
                root._removeById(entry.id);
            });
        }
    }

    Timer {
        interval: 1000
        repeat: true
        running: root.activeToasts.length > 0
        onTriggered: {
            const now = Date.now();
            const remaining = root.activeToasts.filter(t => t.expiresAt === 0 || t.expiresAt > now);
            if (remaining.length !== root.activeToasts.length) {
                root.activeToasts = remaining;
            }
        }
    }

    function _removeById(id) {
        const nextToasts = activeToasts.filter(t => t.id !== id);
        if (nextToasts.length !== activeToasts.length)
            activeToasts = nextToasts;

        const nextHistory = history.filter(h => h.id !== id);
        if (nextHistory.length !== history.length)
            history = nextHistory;
    }

    function toggleDnd() {
        dnd = !dnd;
        if (dnd) {
            activeToasts = [];
        }
    }

    function setDnd(enabled) {
        dnd = !!enabled;
        if (dnd) {
            activeToasts = [];
        }
    }

    function markAllRead() {
        unreadCount = 0;
    }

    function dismissToast(id) {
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

    function clearAll() {
        const snapshot = history.slice();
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
        const key = appName.toLowerCase();
        const copy = Object.assign({}, mutedApps);
        copy[key] = true;
        mutedApps = copy;
        activeToasts = activeToasts.filter(t => (t.appName || "").toLowerCase() !== key);
    }

    function unmuteApp(appName) {
        if (!appName)
            return;
        const key = appName.toLowerCase();
        const copy = Object.assign({}, mutedApps);
        delete copy[key];
        mutedApps = copy;
    }

    function invokeAction(entry, action) {
        if (action && typeof action.invoke === "function") {
            action.invoke();
        }
        if (entry) {
            dismissToast(entry.id);
        }
    }

    function formatRelativeTime(timestampMs) {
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
