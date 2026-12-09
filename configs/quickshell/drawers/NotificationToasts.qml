import Quickshell
import Quickshell.Wayland
import QtQuick

import "../theme"
import "../services"
import "../components"

PanelWindow {
    id: root

    property bool keepMapped: false
    property var contextToastId: null
    property var entryCache: ({})
    property int syncTick: 0

    readonly property bool hasToasts: toastModel.count > 0 || NotificationService.activeToasts.length > 0
    readonly property bool hasInteractiveToasts: NotificationService.activeToasts.length > 0

    // Keep HDMI-A-1 toast surface persistently mapped (empty click-through mask when idle)
    // to eliminate NVIDIA EGL/QtWayland sync_file FD leaks across high-churn toast cycles.
    visible: (root.keepMapped || root.hasToasts) && Quickshell.screens.length > 0
    color: "transparent"

    mask: Region {
        x: 0
        y: 0
        width: root.hasInteractiveToasts ? root.width : 0
        height: root.hasInteractiveToasts ? root.height : 0
    }

    anchors {
        top: true
        right: true
    }

    margins {
        top: Theme.barHeight + Theme.spacingSm + 2
        right: Theme.spacingMd
    }

    implicitWidth: 352
    implicitHeight: Math.max(1, Math.ceil(toastColumn.implicitHeight) + 2)

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-notifications"

    ListModel {
        id: toastModel
    }

    function findModelIndex(key) {
        for (let i = 0; i < toastModel.count; i++) {
            if (toastModel.get(i).toastKey === key)
                return i;
        }
        return -1;
    }

    function entryForKey(key, _tick) {
        void _tick;
        const active = NotificationService.activeToasts;
        for (let i = 0; i < active.length; i++) {
            if (active[i] && String(active[i].id) === key)
                return active[i];
        }
        return entryCache[key] || null;
    }

    function syncToasts() {
        const active = NotificationService.activeToasts || [];
        const activeSet = ({});
        const nextCache = Object.assign({}, entryCache);

        for (let i = 0; i < active.length; i++) {
            const entry = active[i];
            if (!entry)
                continue;
            const key = String(entry.id);
            activeSet[key] = entry;
            nextCache[key] = entry;
        }
        entryCache = nextCache;

        // Mark toasts that left NotificationService.activeToasts as exiting so they animate out smoothly.
        for (let i = 0; i < toastModel.count; i++) {
            const row = toastModel.get(i);
            if (!activeSet[row.toastKey] && !row.exiting)
                toastModel.setProperty(i, "exiting", true);
        }

        // Insert new toasts and reconcile order among active toasts without destroying existing delegates.
        let activeSlot = 0;
        for (let i = 0; i < active.length; i++) {
            const entry = active[i];
            if (!entry)
                continue;
            const key = String(entry.id);
            const curIdx = findModelIndex(key);

            let targetIdx = 0;
            let seenNonExiting = 0;
            while (targetIdx < toastModel.count) {
                if (!toastModel.get(targetIdx).exiting) {
                    if (seenNonExiting === activeSlot)
                        break;
                    seenNonExiting++;
                }
                targetIdx++;
            }

            if (curIdx === -1) {
                toastModel.insert(targetIdx, { toastKey: key, exiting: false });
            } else {
                if (toastModel.get(curIdx).exiting)
                    toastModel.setProperty(curIdx, "exiting", false);
                if (curIdx !== targetIdx && targetIdx <= toastModel.count) {
                    const dest = curIdx < targetIdx ? targetIdx - 1 : targetIdx;
                    if (dest !== curIdx && dest >= 0 && dest < toastModel.count)
                        toastModel.move(curIdx, dest, 1);
                }
            }
            activeSlot++;
        }

        if (contextToastId !== null && !activeSet[String(contextToastId)])
            contextToastId = null;

        syncTick = syncTick + 1;
    }

    function finalizeExit(key) {
        const idx = findModelIndex(key);
        if (idx !== -1 && toastModel.get(idx).exiting)
            toastModel.remove(idx, 1);

        const active = NotificationService.activeToasts || [];
        for (let i = 0; i < active.length; i++) {
            if (active[i] && String(active[i].id) === key)
                return;
        }
        if (entryCache[key] !== undefined) {
            const nextCache = Object.assign({}, entryCache);
            delete nextCache[key];
            entryCache = nextCache;
        }
    }

    function focusToastSourceApp(entry) {
        if (!entry)
            return;
        const hints = [];
        if (entry.desktopEntry && entry.desktopEntry.length > 0)
            hints.push(entry.desktopEntry.toLowerCase());
        if (entry.appName && entry.appName.length > 0)
            hints.push(entry.appName.toLowerCase());

        for (let i = 0; i < GwmIpc.windows.length; i++) {
            const w = GwmIpc.windows[i];
            if (!w)
                continue;
            const hay = ((w.app_id || "") + " " + (w.title || "")).toLowerCase();
            for (let h = 0; h < hints.length; h++) {
                if (hints[h].length > 0 && hay.indexOf(hints[h]) !== -1) {
                    GwmIpc.focusWindow(w.id);
                    return;
                }
            }
        }
    }

    Connections {
        target: NotificationService
        function onActiveToastsChanged() {
            root.syncToasts();
        }
    }

    Component.onCompleted: syncToasts()

    Column {
        id: toastColumn
        visible: root.hasToasts
        width: parent.width
        spacing: Theme.spacingSm

        move: Transition {
            NumberAnimation {
                properties: "y"
                duration: Theme.animSwitcher
                easing.type: Easing.OutCubic
            }
        }

        Repeater {
            model: toastModel

            delegate: Item {
                id: toastWrap
                required property string toastKey
                required property bool exiting

                readonly property var entry: root.entryForKey(toastKey, root.syncTick)
                property var rawToastId: null
                property bool entered: false
                readonly property bool shown: entered && !exiting

                width: toastColumn.width
                implicitHeight: toastCard.implicitHeight
                height: toastCard.implicitHeight
                opacity: shown ? 1.0 : 0.0

                Behavior on opacity {
                    NumberAnimation {
                        duration: Theme.animSwitcher
                        easing.type: Easing.OutCubic
                    }
                }

                transform: Translate {
                    x: toastWrap.shown ? 0 : 12

                    Behavior on x {
                        NumberAnimation {
                            duration: Theme.animSwitcher
                            easing.type: Easing.OutCubic
                        }
                    }
                }

                onEntryChanged: {
                    if (entry)
                        rawToastId = entry.id;
                }

                onExitingChanged: {
                    if (exiting) {
                        if (toastHover.hovered && rawToastId !== null)
                            NotificationService.setToastHovered(rawToastId, false);
                        exitTimer.restart();
                    } else {
                        exitTimer.stop();
                    }
                }

                Timer {
                    id: enterTimer
                    interval: 1
                    running: true
                    repeat: false
                    onTriggered: toastWrap.entered = true
                }

                Timer {
                    id: exitTimer
                    interval: Theme.animSwitcher + 10
                    repeat: false
                    onTriggered: {
                        if (toastWrap.exiting)
                            root.finalizeExit(toastWrap.toastKey);
                    }
                }

                HoverHandler {
                    id: toastHover
                    enabled: !toastWrap.exiting
                    onHoveredChanged: {
                        const targetId = toastWrap.entry ? toastWrap.entry.id : toastWrap.rawToastId;
                        if (targetId !== null)
                            NotificationService.setToastHovered(targetId, hovered);
                    }
                }

                Component.onCompleted: {
                    if (entry)
                        rawToastId = entry.id;
                }

                Component.onDestruction: {
                    if (toastHover.hovered && rawToastId !== null)
                        NotificationService.setToastHovered(rawToastId, false);
                }

                NotificationCard {
                    id: toastCard
                    width: toastWrap.width
                    entry: toastWrap.entry
                    isToast: true
                    interactive: !toastWrap.exiting
                    manageContextStrip: false
                    contextStripOpen: toastWrap.entry !== null && root.contextToastId === toastWrap.entry.id

                    onClicked: {
                        if (!toastWrap.entry)
                            return;
                        if (contextStripOpen) {
                            root.contextToastId = null;
                        } else {
                            root.focusToastSourceApp(toastWrap.entry);
                            NotificationService.dismissToast(toastWrap.entry.id);
                        }
                    }

                    onRightClicked: {
                        if (!toastWrap.entry)
                            return;
                        root.contextToastId = contextStripOpen ? null : toastWrap.entry.id;
                    }

                    onDismissClicked: {
                        if (!toastWrap.entry)
                            return;
                        if (root.contextToastId === toastWrap.entry.id)
                            root.contextToastId = null;
                        NotificationService.dismissToast(toastWrap.entry.id);
                    }

                    onDismissEntryClicked: {
                        if (!toastWrap.entry)
                            return;
                        root.contextToastId = null;
                        NotificationService.dismissEntry(toastWrap.entry);
                    }

                    onActionClicked: action => {
                        if (!toastWrap.entry)
                            return;
                        NotificationService.invokeAction(toastWrap.entry, action);
                    }

                    onMuteAppClicked: appName => {
                        root.contextToastId = null;
                        NotificationService.muteApp(toastWrap.entry ? toastWrap.entry.appName : appName);
                    }
                }
            }
        }
    }
}
