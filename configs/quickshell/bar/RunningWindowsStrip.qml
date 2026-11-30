import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

Item {
    id: root

    // Context actions menu state (single window actions)
    property var contextWindow: null
    property var contextAnchor: null
    property bool contextMenuOpen: false

    // Multi-window app group picker state
    property string pickerGroupKey: ""
    property var pickerAnchor: null
    property bool pickerOpen: false

    // Hover tooltip state (inactive pills only)
    property var hoveredGroup: null
    property var hoveredAnchor: null
    property bool tooltipVisible: false

    // Deferred focus target so dismissScrim (WlrKeyboardFocus.Exclusive) tears down cleanly first
    property var pendingFocusWindowId: null

    // Exposed to MissionControlBar.qml for click-anywhere dismiss scrim & mutual exclusion
    readonly property bool contextOpen: contextMenuOpen || pickerOpen

    signal menuOpening()

    // App-grouped model preserving stable order of first appearance
    readonly property var appGroups: {
        const wins = GwmIpc.windows || [];
        const focusedId = GwmIpc.focusedWindowId;
        const order = [];
        const map = ({});

        for (let i = 0; i < wins.length; i++) {
            const w = wins[i];
            if (!w)
                continue;
            const rawAppId = (w.app_id || "").trim();
            const rawTitle = (w.title || "").trim();
            const key = (rawAppId.length > 0 ? rawAppId : (rawTitle.length > 0 ? rawTitle : ("win-" + w.id))).toLowerCase();

            if (!map[key]) {
                map[key] = {
                    key: key,
                    appId: rawAppId,
                    windows: []
                };
                order.push(key);
            }
            if (map[key].appId.length === 0 && rawAppId.length > 0) {
                map[key].appId = rawAppId;
            }
            map[key].windows.push(w);
        }

        const groups = [];
        for (let k = 0; k < order.length; k++) {
            const entry = map[order[k]];
            const list = entry.windows;
            let focusedWin = null;
            let firstVisible = null;
            let allMin = true;
            let hasPrimary = false;

            for (let j = 0; j < list.length; j++) {
                const w = list[j];
                const isMin = !!w.minimized;
                if (!isMin) {
                    allMin = false;
                    if (!firstVisible)
                        firstVisible = w;
                }
                if (!isMin && (!!w.focused || (focusedId !== null && focusedId !== undefined && w.id === focusedId))) {
                    focusedWin = w;
                }
                if (GwmIpc.isPrimaryOutputName(w.output_connector || "")) {
                    hasPrimary = true;
                }
            }

            const activeWin = focusedWin || firstVisible || list[0];
            const appName = Theme.resolveAppName(entry.appId, (activeWin && activeWin.title) ? activeWin.title : "Window");

            groups.push({
                key: entry.key,
                appId: entry.appId,
                appName: appName,
                windows: list,
                count: list.length,
                activeWindow: activeWin,
                isFocused: focusedWin !== null,
                allMinimized: allMin,
                hasPrimaryOutput: hasPrimary
            });
        }
        return groups;
    }

    readonly property var activePickerGroup: {
        if (!pickerOpen || pickerGroupKey.length === 0)
            return null;
        for (let i = 0; i < appGroups.length; i++) {
            if (appGroups[i].key === pickerGroupKey)
                return appGroups[i];
        }
        return null;
    }

    onAppGroupsChanged: {
        if (pickerOpen && activePickerGroup === null) {
            pickerOpen = false;
            pickerGroupKey = "";
            pickerAnchor = null;
        }
        if (contextMenuOpen && contextWindow) {
            const wins = GwmIpc.windows || [];
            let stillAlive = false;
            for (let i = 0; i < wins.length; i++) {
                if (wins[i] && wins[i].id === contextWindow.id) {
                    stillAlive = true;
                    break;
                }
            }
            if (!stillAlive) {
                contextMenuOpen = false;
                contextWindow = null;
                contextAnchor = null;
            }
        }
    }

    implicitHeight: 28
    implicitWidth: appGroups.length > 0 ? Math.min(720, pillsRow.implicitWidth) : 0

    Timer {
        id: pendingFocusTimer
        interval: 45
        repeat: false
        onTriggered: {
            if (root.pendingFocusWindowId !== null && root.pendingFocusWindowId !== undefined) {
                const targetId = root.pendingFocusWindowId;
                root.pendingFocusWindowId = null;
                GwmIpc.focusWindow(targetId);
            }
        }
    }

    function focusWindowAfterClose(windowId) {
        if (windowId === null || windowId === undefined)
            return;
        pendingFocusWindowId = windowId;
        closeMenu();
        pendingFocusTimer.restart();
    }

    function hideTooltip() {
        tooltipDelay.stop();
        tooltipVisible = false;
        hoveredGroup = null;
        hoveredAnchor = null;
    }

    function closeMenu() {
        hideTooltip();
        contextMenuOpen = false;
        contextWindow = null;
        contextAnchor = null;
        pickerOpen = false;
        pickerGroupKey = "";
        pickerAnchor = null;
    }

    function openContextFor(winObj, anchorTarget) {
        if (!winObj)
            return;
        pendingFocusTimer.stop();
        pendingFocusWindowId = null;
        hideTooltip();
        const sameTarget = contextMenuOpen && contextWindow && contextWindow.id === winObj.id;
        pickerOpen = false;
        pickerGroupKey = "";
        pickerAnchor = null;
        if (sameTarget) {
            contextMenuOpen = false;
            contextWindow = null;
            contextAnchor = null;
            return;
        }
        menuOpening();
        contextWindow = winObj;
        contextAnchor = anchorTarget ? anchorTarget : root;
        contextMenuOpen = true;
    }

    function openPickerFor(groupObj, anchorTarget) {
        if (!groupObj || groupObj.count <= 1)
            return;
        pendingFocusTimer.stop();
        pendingFocusWindowId = null;
        hideTooltip();
        const sameGroup = pickerOpen && pickerGroupKey === groupObj.key;
        contextMenuOpen = false;
        contextWindow = null;
        contextAnchor = null;
        if (sameGroup) {
            pickerOpen = false;
            pickerGroupKey = "";
            pickerAnchor = null;
            return;
        }
        menuOpening();
        pickerGroupKey = groupObj.key;
        pickerAnchor = anchorTarget ? anchorTarget : root;
        pickerOpen = true;
    }

    function shortTitle(winObj, fallbackName) {
        if (!winObj)
            return fallbackName || "Window";
        const title = (winObj.title || "").trim();
        if (title.length === 0)
            return fallbackName || Theme.resolveAppName(winObj.app_id || "", "Window");
        return title;
    }

    Timer {
        id: tooltipDelay
        interval: 260
        repeat: false
        onTriggered: {
            if (root.hoveredGroup && root.hoveredAnchor && !root.contextOpen && !root.hoveredGroup.isFocused) {
                root.tooltipVisible = true;
            }
        }
    }

    Flickable {
        id: stripFlick
        visible: root.appGroups.length > 0
        anchors.fill: parent
        contentWidth: pillsRow.implicitWidth
        contentHeight: height
        clip: true
        flickableDirection: Flickable.HorizontalFlick
        boundsBehavior: Flickable.StopAtBounds

        WheelHandler {
            orientation: Qt.Vertical
            onWheel: event => {
                const maxX = Math.max(0, stripFlick.contentWidth - stripFlick.width);
                if (maxX <= 0)
                    return;
                const delta = event.angleDelta.y !== 0 ? -event.angleDelta.y * 0.6 : -event.angleDelta.x * 0.6;
                stripFlick.contentX = Math.max(0, Math.min(maxX, stripFlick.contentX + delta));
            }
        }

        Row {
            id: pillsRow
            anchors.verticalCenter: parent.verticalCenter
            spacing: 3

            Repeater {
                model: root.appGroups

                delegate: Rectangle {
                    id: groupPill
                    required property var modelData

                    readonly property bool isFocused: !!modelData.isFocused
                    readonly property bool allMin: !!modelData.allMinimized
                    readonly property int winCount: modelData.count || 1
                    readonly property string iconSource: Theme.resolveAppIcon(modelData.appId || "", "")
                    readonly property string activeTitle: root.shortTitle(modelData.activeWindow, modelData.appName)
                    readonly property bool isMenuTarget: (root.contextMenuOpen && root.contextWindow && modelData.activeWindow && root.contextWindow.id === modelData.activeWindow.id)
                        || (root.pickerOpen && root.pickerGroupKey === modelData.key)

                    height: 26
                    width: isFocused
                        ? Math.min(188, Math.max(76, activeRow.implicitWidth + 16))
                        : 30
                    radius: Theme.radiusXs
                    opacity: allMin ? (pillMouse.containsMouse || isMenuTarget ? 0.78 : 0.48) : 1.0
                    color: isFocused
                        ? (pillMouse.containsMouse || isMenuTarget ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                        : (pillMouse.containsMouse || isMenuTarget ? Theme.bgSurfaceHover : Theme.bgSurface)

                    Behavior on color {
                        ColorAnimation { duration: Theme.animFast }
                    }
                    Behavior on opacity {
                        NumberAnimation { duration: Theme.animFast }
                    }

                    // Active focused group layout: [16px icon] + single-line elided title + optional count chip
                    RowLayout {
                        id: activeRow
                        visible: groupPill.isFocused
                        anchors.fill: parent
                        anchors.leftMargin: 8
                        anchors.rightMargin: 8
                        spacing: 6

                        Item {
                            Layout.alignment: Qt.AlignVCenter
                            implicitWidth: 16
                            implicitHeight: 16

                            IconImage {
                                id: activeAppIcon
                                anchors.fill: parent
                                implicitSize: 16
                                source: groupPill.iconSource
                                mipmap: true
                                asynchronous: true
                                visible: groupPill.iconSource.length > 0 && status === Image.Ready
                            }

                            Image {
                                visible: !activeAppIcon.visible
                                anchors.centerIn: parent
                                source: Theme.svgIcon("window", Theme.textPrimary)
                                width: 14
                                height: 14
                                sourceSize: Qt.size(28, 28)
                                smooth: true
                            }
                        }

                        Text {
                            Layout.fillWidth: true
                            Layout.maximumWidth: 145
                            Layout.alignment: Qt.AlignVCenter
                            text: groupPill.activeTitle
                            color: Theme.textPrimary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: Font.Medium
                            elide: Text.ElideRight
                        }

                        Rectangle {
                            visible: groupPill.winCount > 1
                            Layout.alignment: Qt.AlignVCenter
                            implicitWidth: Math.max(15, countTxt.implicitWidth + 6)
                            implicitHeight: 15
                            radius: 4
                            color: Theme.accentMuted

                            Text {
                                id: countTxt
                                anchors.centerIn: parent
                                text: String(groupPill.winCount)
                                color: Theme.textPrimary
                                font.family: Theme.fontMono
                                font.pixelSize: 9
                                font.weight: Font.DemiBold
                            }
                        }
                    }

                    // Inactive group layout: compact 30x26 icon-only pill
                    Item {
                        visible: !groupPill.isFocused
                        anchors.centerIn: parent
                        anchors.verticalCenterOffset: -1
                        width: 16
                        height: 16

                        IconImage {
                            id: idleAppIcon
                            anchors.fill: parent
                            implicitSize: 16
                            source: groupPill.iconSource
                            mipmap: true
                            asynchronous: true
                            visible: groupPill.iconSource.length > 0 && status === Image.Ready
                        }

                        Image {
                            visible: !idleAppIcon.visible
                            anchors.centerIn: parent
                            source: Theme.svgIcon("window", Theme.textSecondary)
                            width: 14
                            height: 14
                            sourceSize: Qt.size(28, 28)
                            smooth: true
                        }
                    }

                    // Focused group: crisp 2px Cool Precision Blue bottom accent bar
                    Rectangle {
                        visible: groupPill.isFocused
                        anchors.horizontalCenter: parent.horizontalCenter
                        anchors.bottom: parent.bottom
                        width: Math.min(22, parent.width - 20)
                        height: 2
                        radius: 1
                        color: Theme.accent
                    }

                    // Inactive group: subtle 3.5px bottom indicator dot(s) (1 for single, 2 for multi-window)
                    Row {
                        visible: !groupPill.isFocused
                        anchors.horizontalCenter: parent.horizontalCenter
                        anchors.bottom: parent.bottom
                        anchors.bottomMargin: 2
                        spacing: 3

                        Rectangle {
                            width: 3.5
                            height: 3.5
                            radius: 2
                            color: groupPill.modelData.hasPrimaryOutput && !groupPill.allMin
                                ? Theme.accent
                                : Theme.textMuted
                            opacity: groupPill.allMin ? 0.65 : 0.85
                        }

                        Rectangle {
                            visible: groupPill.winCount > 1
                            width: 3.5
                            height: 3.5
                            radius: 2
                            color: groupPill.modelData.hasPrimaryOutput && !groupPill.allMin
                                ? Theme.accent
                                : Theme.textMuted
                            opacity: groupPill.allMin ? 0.55 : 0.72
                        }
                    }

                    Component.onCompleted: {
                        if (root.pickerOpen && root.pickerGroupKey === groupPill.modelData.key && root.pickerAnchor === root) {
                            root.pickerAnchor = groupPill;
                        }
                        if (root.contextMenuOpen && root.contextWindow && root.contextAnchor === root) {
                            const wins = groupPill.modelData ? (groupPill.modelData.windows || []) : [];
                            for (let i = 0; i < wins.length; i++) {
                                if (wins[i] && wins[i].id === root.contextWindow.id) {
                                    root.contextAnchor = groupPill;
                                    break;
                                }
                            }
                        }
                    }

                    Component.onDestruction: {
                        if (root.hoveredAnchor === groupPill) {
                            root.hideTooltip();
                        }
                        if (root.contextAnchor === groupPill) {
                            root.contextAnchor = root.contextMenuOpen ? root : null;
                        }
                        if (root.pickerAnchor === groupPill) {
                            root.pickerAnchor = root.pickerOpen ? root : null;
                        }
                    }

                    MouseArea {
                        id: pillMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        acceptedButtons: Qt.LeftButton | Qt.MiddleButton | Qt.RightButton
                        cursorShape: Qt.PointingHandCursor

                        onEntered: {
                            if (!groupPill.isFocused && !root.contextOpen) {
                                root.hoveredGroup = groupPill.modelData;
                                root.hoveredAnchor = groupPill;
                                tooltipDelay.restart();
                            }
                        }

                        onExited: {
                            if (root.hoveredAnchor === groupPill) {
                                root.hideTooltip();
                            }
                        }

                        onClicked: mouse => {
                            root.hideTooltip();
                            const grp = groupPill.modelData;
                            if (!grp || !grp.activeWindow)
                                return;

                            if (mouse.button === Qt.LeftButton) {
                                if (grp.count > 1) {
                                    root.openPickerFor(grp, groupPill);
                                } else {
                                    root.closeMenu();
                                    GwmIpc.focusWindow(grp.activeWindow.id);
                                }
                            } else if (mouse.button === Qt.MiddleButton) {
                                if (grp.count === 1) {
                                    root.closeMenu();
                                    GwmIpc.closeWindow(grp.activeWindow.id);
                                }
                            } else if (mouse.button === Qt.RightButton) {
                                root.openContextFor(grp.activeWindow, groupPill);
                            }
                        }
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Compact Obsidian Hover Tooltip (Inactive Pills Only)
    // -------------------------------------------------------------------------
    PopupWindow {
        id: hoverTooltip

        readonly property var grp: root.hoveredGroup
        readonly property string tipText: {
            if (!grp)
                return "";
            if (grp.count > 1)
                return grp.appName + " \u00B7 " + grp.count + " windows";
            return root.shortTitle(grp.activeWindow, grp.appName);
        }

        visible: root.tooltipVisible && !root.contextOpen && grp !== null && root.hoveredAnchor !== null && tipText.length > 0
        color: "transparent"

        implicitWidth: Math.min(260, Math.ceil(tipLabel.implicitWidth) + 18)
        implicitHeight: Math.ceil(tipLabel.implicitHeight) + 12

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom
            gravity: Edges.Bottom
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.top: 6
        }

        Binding {
            target: hoverTooltip.anchor
            property: "item"
            value: root.hoveredAnchor ? root.hoveredAnchor : root
            when: (root.hoveredAnchor ? root.hoveredAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        Rectangle {
            anchors.fill: parent
            radius: Theme.radiusSm
            color: Theme.bgSurface
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            Text {
                id: tipLabel
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.leftMargin: 9
                anchors.rightMargin: 9
                anchors.verticalCenter: parent.verticalCenter
                text: hoverTooltip.tipText
                color: Theme.textPrimary
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeXs
                font.weight: Font.Medium
                elide: Text.ElideRight
            }
        }
    }

    // -------------------------------------------------------------------------
    // Multi-Window Group Picker Popup (Left-click on count > 1 group)
    // -------------------------------------------------------------------------
    PopupWindow {
        id: groupPickerPopup

        readonly property var grp: root.activePickerGroup

        visible: root.pickerOpen && grp !== null && root.pickerAnchor !== null
        color: "transparent"
        grabFocus: true

        implicitWidth: 276
        implicitHeight: Math.max(56, Math.min(340, Math.ceil(pickerCol.implicitHeight) + 12))

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom | Edges.Left
            gravity: Edges.Bottom | Edges.Right
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.top: 6
        }

        Binding {
            target: groupPickerPopup.anchor
            property: "item"
            value: root.pickerAnchor ? root.pickerAnchor : root
            when: (root.pickerAnchor ? root.pickerAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        onVisibleChanged: {
            if (!visible && root.pickerOpen) {
                root.pickerOpen = false;
                root.pickerGroupKey = "";
                root.pickerAnchor = null;
            }
        }

        onClosed: {
            if (root.pickerOpen) {
                root.pickerOpen = false;
                root.pickerGroupKey = "";
                root.pickerAnchor = null;
            }
        }

        FocusScope {
            anchors.fill: parent
            focus: groupPickerPopup.visible
            Keys.onEscapePressed: root.closeMenu()

            Rectangle {
                anchors.fill: parent
                radius: Theme.radiusMd
                color: Theme.bgSurface
                border.width: Theme.borderWidth
                border.color: Theme.borderDefault

                ColumnLayout {
                    id: pickerCol
                    anchors.fill: parent
                    anchors.margins: 6
                    spacing: 2

                    // Group Header
                    RowLayout {
                        Layout.fillWidth: true
                        Layout.leftMargin: 8
                        Layout.rightMargin: 8
                        Layout.topMargin: 2
                        Layout.bottomMargin: 4
                        spacing: 6

                        Text {
                            Layout.fillWidth: true
                            text: groupPickerPopup.grp ? groupPickerPopup.grp.appName : ""
                            color: Theme.textPrimary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.DemiBold
                            elide: Text.ElideRight
                        }

                        Text {
                            text: groupPickerPopup.grp ? String(groupPickerPopup.grp.count) : ""
                            color: Theme.textMuted
                            font.family: Theme.fontMono
                            font.pixelSize: 10
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        Layout.leftMargin: 4
                        Layout.rightMargin: 4
                        Layout.bottomMargin: 2
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    Flickable {
                        id: pickerFlick
                        Layout.fillWidth: true
                        Layout.fillHeight: true
                        implicitHeight: Math.min(280, Math.ceil(pickerListCol.implicitHeight))
                        contentWidth: width
                        contentHeight: pickerListCol.implicitHeight
                        interactive: contentHeight > height
                        clip: true
                        boundsBehavior: Flickable.StopAtBounds

                        Column {
                            id: pickerListCol
                            width: pickerFlick.width
                            spacing: 2

                            Repeater {
                                model: groupPickerPopup.grp ? groupPickerPopup.grp.windows : []

                                delegate: Rectangle {
                                    id: winRow
                                    required property var modelData

                                    readonly property bool isMin: !!modelData.minimized
                                    readonly property bool isFoc: !isMin && (!!modelData.focused || (GwmIpc.focusedWindowId !== null && modelData.id === GwmIpc.focusedWindowId))
                                    readonly property bool onPrim: GwmIpc.isPrimaryOutputName(modelData.output_connector || "")

                                    width: pickerListCol.width
                                    height: 30
                                    radius: Theme.radiusXs
                                    color: isFoc
                                        ? (rowMouse.containsMouse || closeRowMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                                        : (rowMouse.containsMouse || closeRowMouse.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                                    Behavior on color {
                                        ColorAnimation { duration: Theme.animFast }
                                    }

                                    MouseArea {
                                        id: rowMouse
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        acceptedButtons: Qt.LeftButton | Qt.MiddleButton | Qt.RightButton
                                        cursorShape: Qt.PointingHandCursor

                                        onClicked: mouse => {
                                            const targetWin = winRow.modelData;
                                            if (!targetWin)
                                                return;
                                            if (mouse.button === Qt.LeftButton) {
                                                root.focusWindowAfterClose(targetWin.id);
                                            } else if (mouse.button === Qt.MiddleButton) {
                                                GwmIpc.closeWindow(targetWin.id);
                                            } else if (mouse.button === Qt.RightButton) {
                                                const anchorRef = root.pickerAnchor ? root.pickerAnchor : root;
                                                root.openContextFor(targetWin, anchorRef);
                                            }
                                        }
                                    }

                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 6
                                        spacing: 7

                                        Rectangle {
                                            Layout.alignment: Qt.AlignVCenter
                                            implicitWidth: 5
                                            implicitHeight: 5
                                            radius: 3
                                            color: winRow.isFoc
                                                ? Theme.accent
                                                : (winRow.isMin ? Theme.textMuted : Theme.textSecondary)
                                            opacity: winRow.isMin ? 0.55 : 1.0
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            Layout.alignment: Qt.AlignVCenter
                                            text: root.shortTitle(
                                                winRow.modelData,
                                                groupPickerPopup.grp ? groupPickerPopup.grp.appName : "Window"
                                            )
                                            color: winRow.isFoc
                                                ? Theme.textPrimary
                                                : (winRow.isMin ? Theme.textMuted : Theme.textSecondary)
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeSm
                                            font.weight: winRow.isFoc ? Font.Medium : Font.Normal
                                            elide: Text.ElideRight
                                        }

                                        Text {
                                            Layout.alignment: Qt.AlignVCenter
                                            text: winRow.modelData.output_connector || ""
                                            color: winRow.onPrim ? Theme.accent : Theme.textMuted
                                            font.family: Theme.fontMono
                                            font.pixelSize: 9
                                            opacity: 0.85
                                        }

                                        // Inline close button
                                        Rectangle {
                                            Layout.alignment: Qt.AlignVCenter
                                            implicitWidth: 20
                                            implicitHeight: 20
                                            radius: 4
                                            color: closeRowMouse.containsMouse
                                                ? Theme.dangerSoftOpaque
                                                : (winRow.isFoc
                                                    ? (rowMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                                                    : (rowMouse.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface))

                                            Behavior on color {
                                                ColorAnimation { duration: Theme.animFast }
                                            }

                                            Image {
                                                anchors.centerIn: parent
                                                source: Theme.svgIcon(
                                                    "close",
                                                    closeRowMouse.containsMouse ? Theme.danger : Theme.textMuted
                                                )
                                                width: 11
                                                height: 11
                                                sourceSize: Qt.size(22, 22)
                                                smooth: true
                                            }

                                            MouseArea {
                                                id: closeRowMouse
                                                anchors.fill: parent
                                                hoverEnabled: true
                                                cursorShape: Qt.PointingHandCursor
                                                onClicked: mouse => {
                                                    mouse.accepted = true;
                                                    GwmIpc.closeWindow(winRow.modelData.id);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Sleek Obsidian Window Actions Context Popup (Right-click)
    // -------------------------------------------------------------------------
    PopupWindow {
        id: contextPopup

        readonly property var win: root.contextWindow
        readonly property bool onPrimary: win ? GwmIpc.isPrimaryOutputName(win.output_connector || "") : true
        readonly property bool isMax: win ? GwmIpc.isMaximizedWindow(win) : false
        readonly property bool isMinimized: win ? !!win.minimized : false

        visible: root.contextMenuOpen && win !== null && root.contextAnchor !== null
        color: "transparent"
        grabFocus: true

        implicitWidth: 212
        implicitHeight: Math.ceil(ctxCol.implicitHeight) + 12

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom | Edges.Left
            gravity: Edges.Bottom | Edges.Right
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.top: 6
        }

        Binding {
            target: contextPopup.anchor
            property: "item"
            value: root.contextAnchor ? root.contextAnchor : root
            when: (root.contextAnchor ? root.contextAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        onVisibleChanged: {
            if (!visible && root.contextMenuOpen) {
                root.contextMenuOpen = false;
                root.contextWindow = null;
                root.contextAnchor = null;
            }
        }

        onClosed: {
            if (root.contextMenuOpen) {
                root.contextMenuOpen = false;
                root.contextWindow = null;
                root.contextAnchor = null;
            }
        }

        FocusScope {
            anchors.fill: parent
            focus: contextPopup.visible
            Keys.onEscapePressed: root.closeMenu()

            Rectangle {
                anchors.fill: parent
                radius: Theme.radiusMd
                color: Theme.bgSurface
                border.width: Theme.borderWidth
                border.color: Theme.borderDefault

                ColumnLayout {
                    id: ctxCol
                    anchors.fill: parent
                    anchors.margins: 6
                    spacing: 2

                    RowLayout {
                        Layout.fillWidth: true
                        Layout.leftMargin: 8
                        Layout.rightMargin: 8
                        Layout.topMargin: 2
                        Layout.bottomMargin: 4
                        spacing: 6

                        Text {
                            Layout.fillWidth: true
                            text: contextPopup.win
                                ? Theme.resolveAppName(contextPopup.win.app_id || "", contextPopup.win.title || "Window")
                                : ""
                            color: Theme.textPrimary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.DemiBold
                            elide: Text.ElideRight
                        }

                        Text {
                            text: contextPopup.win ? (contextPopup.win.output_connector || "") : ""
                            color: contextPopup.onPrimary ? Theme.accent : Theme.textMuted
                            font.family: Theme.fontMono
                            font.pixelSize: 10
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        Layout.leftMargin: 4
                        Layout.rightMargin: 4
                        Layout.bottomMargin: 2
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ContextMenuAction {
                        iconName: "chevron-down"
                        label: contextPopup.isMinimized ? "Restore" : "Minimize"
                        onTriggered: {
                            if (contextPopup.win) {
                                const targetId = contextPopup.win.id;
                                if (contextPopup.isMinimized) {
                                    root.focusWindowAfterClose(targetId);
                                    return;
                                }
                                GwmIpc.minimizeWindow(targetId);
                            }
                            root.closeMenu();
                        }
                    }

                    ContextMenuAction {
                        iconName: "maximize"
                        label: contextPopup.isMax ? "Restore Size" : "Maximize"
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.toggleMaximizeWindow(contextPopup.win.id);
                            }
                            root.closeMenu();
                        }
                    }

                    ContextMenuAction {
                        iconName: "layout-left"
                        label: "Left Half"
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.snapWindow(contextPopup.win.id, "half_left");
                            }
                            root.closeMenu();
                        }
                    }

                    ContextMenuAction {
                        iconName: "layout-right"
                        label: "Right Half"
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.snapWindow(contextPopup.win.id, "half_right");
                            }
                            root.closeMenu();
                        }
                    }

                    ContextMenuAction {
                        iconName: "layout-left"
                        label: "Snap 65%"
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.snapWindow(contextPopup.win.id, "dev_split_left");
                            }
                            root.closeMenu();
                        }
                    }

                    ContextMenuAction {
                        iconName: "layout-right"
                        label: "Snap 35%"
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.snapWindow(contextPopup.win.id, "dev_split_right");
                            }
                            root.closeMenu();
                        }
                    }

                    ContextMenuAction {
                        iconName: "monitor"
                        label: contextPopup.onPrimary ? "Move to HDMI-A-1" : "Move to DP-1"
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.moveWindowToOutput(
                                    contextPopup.win.id,
                                    contextPopup.onPrimary ? "secondary" : "primary"
                                );
                            }
                            root.closeMenu();
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        Layout.leftMargin: 4
                        Layout.rightMargin: 4
                        Layout.topMargin: 2
                        Layout.bottomMargin: 2
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ContextMenuAction {
                        iconName: "close"
                        label: "Close"
                        danger: true
                        onTriggered: {
                            if (contextPopup.win) {
                                GwmIpc.closeWindow(contextPopup.win.id);
                            }
                            root.closeMenu();
                        }
                    }
                }
            }
        }
    }

    component ContextMenuAction: Rectangle {
        id: actBtn
        property string iconName: ""
        property string label: ""
        property bool danger: false
        signal triggered()

        Layout.fillWidth: true
        implicitHeight: 28
        radius: Theme.radiusXs
        color: actMouse.containsMouse
            ? (danger ? Theme.dangerSoftOpaque : Theme.bgSurfaceHover)
            : Theme.bgSurface

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 8
            anchors.rightMargin: 8
            spacing: 8

            Image {
                visible: actBtn.iconName.length > 0
                Layout.preferredWidth: 13
                Layout.preferredHeight: 13
                Layout.alignment: Qt.AlignVCenter
                source: Theme.svgIcon(
                    actBtn.iconName,
                    actBtn.danger ? Theme.danger : (actMouse.containsMouse ? Theme.textPrimary : Theme.textSecondary)
                )
                sourceSize: Qt.size(26, 26)
                smooth: true
            }

            Text {
                Layout.fillWidth: true
                text: actBtn.label
                color: actBtn.danger
                    ? Theme.danger
                    : (actMouse.containsMouse ? Theme.textPrimary : Theme.textSecondary)
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: actMouse.containsMouse ? Font.Medium : Font.Normal
                elide: Text.ElideRight
            }
        }

        MouseArea {
            id: actMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: actBtn.triggered()
        }
    }
}
