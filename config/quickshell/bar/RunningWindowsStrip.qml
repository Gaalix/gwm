import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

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
    property string hoveredGroupKey: ""
    property var hoveredAnchor: null
    property bool tooltipVisible: false

    // Exposed to MissionControlBar.qml for click-anywhere dismiss scrim & mutual exclusion
    readonly property bool contextOpen: contextMenuOpen || pickerOpen

    signal menuOpening()

    function isPrimaryOutput(name) {
        return String(name || "").trim() === "DP-1";
    }

    function windowAddress(winObj) {
        if (!winObj)
            return "";
        if (winObj.address && String(winObj.address).length > 0)
            return String(winObj.address);
        if (winObj.id && String(winObj.id).length > 0)
            return String(winObj.id);
        return "";
    }

    // App-grouped model preserving stable order of first appearance
    readonly property var appGroups: {
        const wins = HyprIpc.windows || [];
        const focusedId = HyprIpc.focusedWindowId;
        const order = [];
        const map = ({});

        for (let i = 0; i < wins.length; i++) {
            const w = wins[i];
            if (!w)
                continue;
            const rawAppId = (w.appId || w.className || "").trim();
            const rawTitle = (w.title || "").trim();
            const key = (rawAppId.length > 0 ? rawAppId : (rawTitle.length > 0 ? rawTitle : ("win-" + (w.id || w.address || i)))).toLowerCase();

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
            let hasPrimary = false;

            for (let j = 0; j < list.length; j++) {
                const w = list[j];
                if (!firstVisible)
                    firstVisible = w;
                const addr = root.windowAddress(w);
                if (!!w.focused || (focusedId !== null && focusedId !== undefined && focusedId.length > 0
                    && (addr === focusedId || w.id === focusedId))) {
                    focusedWin = w;
                }
                if (root.isPrimaryOutput(w.monitorName || w.output || "")) {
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
                hasPrimaryOutput: hasPrimary
            });
        }
        return groups;
    }

    readonly property var appGroupsByKey: {
        const map = ({});
        const list = appGroups || [];
        for (let i = 0; i < list.length; i++) {
            map[list[i].key] = list[i];
        }
        return map;
    }

    readonly property var hoveredGroup: hoveredGroupKey.length > 0
        ? (appGroupsByKey[hoveredGroupKey] || null)
        : null

    readonly property var activePickerGroup: {
        if (!pickerOpen || pickerGroupKey.length === 0)
            return null;
        return appGroupsByKey[pickerGroupKey] || null;
    }

    // Keyed ListModel synced in-place by group key so delegates persist across title/focus changes
    ListModel {
        id: groupKeysModel
    }

    function syncGroupKeysModel() {
        const groups = appGroups || [];
        const desired = ({});
        for (let i = 0; i < groups.length; i++) {
            desired[groups[i].key] = true;
        }
        for (let i = groupKeysModel.count - 1; i >= 0; i--) {
            if (!desired[groupKeysModel.get(i).groupKey]) {
                groupKeysModel.remove(i);
            }
        }
        for (let i = 0; i < groups.length; i++) {
            const key = groups[i].key;
            if (i < groupKeysModel.count && groupKeysModel.get(i).groupKey === key) {
                continue;
            }
            let existingIdx = -1;
            for (let j = i + 1; j < groupKeysModel.count; j++) {
                if (groupKeysModel.get(j).groupKey === key) {
                    existingIdx = j;
                    break;
                }
            }
            if (existingIdx !== -1) {
                groupKeysModel.move(existingIdx, i, 1);
            } else {
                groupKeysModel.insert(i, { groupKey: key });
            }
        }
    }

    Component.onCompleted: syncGroupKeysModel()

    onAppGroupsChanged: {
        syncGroupKeysModel();
        if (hoveredGroupKey.length > 0 && (!hoveredGroup || hoveredGroup.isFocused)) {
            hideTooltip();
        }
        if (pickerOpen && activePickerGroup === null) {
            pickerOpen = false;
            pickerGroupKey = "";
            pickerAnchor = null;
        }
        if (contextMenuOpen && contextWindow) {
            const wins = HyprIpc.windows || [];
            let refreshedWin = null;
            for (let i = 0; i < wins.length; i++) {
                const candidate = wins[i];
                if (candidate && (candidate.id === contextWindow.id || candidate.address === contextWindow.address)) {
                    refreshedWin = candidate;
                    break;
                }
            }
            if (!refreshedWin) {
                contextMenuOpen = false;
                contextWindow = null;
                contextAnchor = null;
            } else {
                contextWindow = refreshedWin;
            }
        }
    }

    implicitHeight: 28
    implicitWidth: appGroups.length > 0 ? Math.min(720, pillsRow.implicitWidth) : 0

    function focusWindowAfterClose(windowId) {
        if (windowId === null || windowId === undefined)
            return;
        closeMenu();
        HyprIpc.focusWindow(windowId);
    }

    function hideTooltip() {
        tooltipDelay.stop();
        tooltipVisible = false;
        hoveredGroupKey = "";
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
            return fallbackName || Theme.resolveAppName(winObj.appId || winObj.className || "", "Window");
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
                model: groupKeysModel

                delegate: Rectangle {
                    id: groupPill
                    required property string groupKey

                    readonly property var groupData: root.appGroupsByKey[groupKey] || null
                    readonly property bool isFocused: !!(groupData && groupData.isFocused)
                    readonly property int winCount: groupData ? (groupData.count || 1) : 1
                    readonly property string iconSource: groupData ? Theme.resolveAppIcon(groupData.appId || "", "") : ""
                    readonly property string activeTitle: groupData
                        ? root.shortTitle(groupData.activeWindow, groupData.appName)
                        : ""
                    readonly property bool isMenuTarget: (root.contextMenuOpen && root.contextWindow && groupData && groupData.activeWindow && root.contextWindow.id === groupData.activeWindow.id)
                        || (root.pickerOpen && root.pickerGroupKey === groupKey)

                    height: 26
                    width: isFocused
                        ? Math.min(188, Math.max(76, activeRow.implicitWidth + Theme.spacingLg))
                        : 30
                    radius: Theme.radiusXs
                    clip: true
                    color: isFocused
                        ? (pillMouse.containsPress
                            ? Theme.accentSoftPressed
                            : (pillMouse.containsMouse || isMenuTarget ? Theme.accentSoftHover : Theme.accentSoftOpaque))
                        : (pillMouse.containsPress
                            ? Theme.bgPressed
                            : (pillMouse.containsMouse || isMenuTarget ? Theme.bgSurfaceHover : "transparent"))

                    Behavior on width {
                        NumberAnimation {
                            duration: Theme.animNormal
                            easing.type: Easing.OutCubic
                        }
                    }
                    Behavior on color {
                        ColorAnimation { duration: Theme.animFast }
                    }

                    // Active focused group layout: [16px icon] + single-line elided title + optional count chip
                    RowLayout {
                        id: activeRow
                        visible: groupPill.isFocused
                        anchors.fill: parent
                        anchors.leftMargin: Theme.spacingSm
                        anchors.rightMargin: Theme.spacingSm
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
                            implicitWidth: Math.max(17, countTxt.implicitWidth + Theme.spacingSm)
                            implicitHeight: 17
                            radius: 4
                            color: Theme.accentMuted

                            Text {
                                id: countTxt
                                anchors.centerIn: parent
                                text: String(groupPill.winCount)
                                color: Theme.textPrimary
                                font.family: Theme.fontMono
                                font.pixelSize: Theme.fontSizeXs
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
                        width: Math.min(22, Math.max(8, parent.width - 20))
                        height: 2
                        radius: 1
                        color: Theme.accent
                    }

                    // Inactive group: subtle 3.5px neutral bottom indicator dot(s) (1 for single, 2 for multi-window)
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
                            color: Theme.textSecondary
                            opacity: 0.9
                        }

                        Rectangle {
                            visible: groupPill.winCount > 1
                            width: 3.5
                            height: 3.5
                            radius: 2
                            color: Theme.textSecondary
                            opacity: 0.72
                        }
                    }

                    Component.onCompleted: {
                        if (root.pickerOpen && root.pickerGroupKey === groupPill.groupKey && root.pickerAnchor === root) {
                            root.pickerAnchor = groupPill;
                        }
                        if (root.contextMenuOpen && root.contextWindow && root.contextAnchor === root) {
                            const wins = groupPill.groupData ? (groupPill.groupData.windows || []) : [];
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
                            if (!groupPill.isFocused && !root.contextOpen && groupPill.groupData) {
                                root.hoveredGroupKey = groupPill.groupKey;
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
                            const grp = groupPill.groupData;
                            if (!grp || !grp.activeWindow)
                                return;

                            if (mouse.button === Qt.LeftButton) {
                                if (grp.count > 1) {
                                    root.openPickerFor(grp, groupPill);
                                } else {
                                    root.closeMenu();
                                    HyprIpc.focusWindow(root.windowAddress(grp.activeWindow));
                                }
                            } else if (mouse.button === Qt.MiddleButton) {
                                if (grp.count === 1) {
                                    root.closeMenu();
                                    HyprIpc.closeWindow(root.windowAddress(grp.activeWindow));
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
        readonly property string outputText: {
            if (!grp)
                return "";
            const wins = grp.windows || [];
            const seen = ({});
            const outs = [];
            for (let i = 0; i < wins.length; i++) {
                const conn = (wins[i] && (wins[i].monitorName || wins[i].output)) ? String(wins[i].monitorName || wins[i].output).trim() : "";
                if (conn.length > 0 && !seen[conn]) {
                    seen[conn] = true;
                    outs.push(conn);
                }
            }
            return outs.join(" \u00B7 ");
        }

        visible: root.tooltipVisible && !root.contextOpen && grp !== null && root.hoveredAnchor !== null && tipText.length > 0
        color: "transparent"

        implicitWidth: Math.min(300, Math.ceil(tipRow.implicitWidth) + Theme.spacingLg + 2)
        implicitHeight: Math.ceil(tipRow.implicitHeight) + Theme.spacingMd

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom
            gravity: Edges.Bottom
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.bottom: -6
        }

        Binding {
            target: hoverTooltip.anchor
            property: "item"
            value: root.hoveredAnchor ? root.hoveredAnchor : root
            when: (root.hoveredAnchor ? root.hoveredAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        function refreshAnchor() {
            if (visible && anchor.item)
                anchor.updateAnchor();
        }

        onVisibleChanged: {
            if (visible)
                Qt.callLater(refreshAnchor);
        }

        Connections {
            target: hoverTooltip.anchor
            function onItemChanged() { hoverTooltip.refreshAnchor(); }
        }

        Connections {
            target: hoverTooltip.anchor.item ? hoverTooltip.anchor.item : null
            function onXChanged() { hoverTooltip.refreshAnchor(); }
            function onYChanged() { hoverTooltip.refreshAnchor(); }
            function onWidthChanged() { hoverTooltip.refreshAnchor(); }
            function onHeightChanged() { hoverTooltip.refreshAnchor(); }
        }

        Rectangle {
            anchors.fill: parent
            radius: Theme.radiusSm
            color: Theme.bgElevated
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            RowLayout {
                id: tipRow
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.leftMargin: Theme.spacingSm + 1
                anchors.rightMargin: Theme.spacingSm + 1
                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.spacingSm

                Text {
                    id: tipLabel
                    Layout.fillWidth: true
                    text: hoverTooltip.tipText
                    color: Theme.textPrimary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeXs
                    font.weight: Font.Medium
                    elide: Text.ElideRight
                }

                Text {
                    visible: hoverTooltip.outputText.length > 0
                    Layout.alignment: Qt.AlignVCenter
                    text: hoverTooltip.outputText
                    color: Theme.textMuted
                    font.family: Theme.fontMono
                    font.pixelSize: Theme.fontSizeXs
                }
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

        implicitWidth: 288
        implicitHeight: Math.max(56, Math.min(340, Math.ceil(pickerCol.implicitHeight) + Theme.spacingMd))

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom | Edges.Left
            gravity: Edges.Bottom | Edges.Right
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.bottom: -6
        }

        Binding {
            target: groupPickerPopup.anchor
            property: "item"
            value: root.pickerAnchor ? root.pickerAnchor : root
            when: (root.pickerAnchor ? root.pickerAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        function refreshAnchor() {
            if (visible && anchor.item)
                anchor.updateAnchor();
        }

        onVisibleChanged: {
            if (visible) {
                Qt.callLater(refreshAnchor);
            } else if (root.pickerOpen) {
                root.pickerOpen = false;
                root.pickerGroupKey = "";
                root.pickerAnchor = null;
            }
        }

        Connections {
            target: groupPickerPopup.anchor
            function onItemChanged() { groupPickerPopup.refreshAnchor(); }
        }

        Connections {
            target: groupPickerPopup.anchor.item ? groupPickerPopup.anchor.item : null
            function onXChanged() { groupPickerPopup.refreshAnchor(); }
            function onYChanged() { groupPickerPopup.refreshAnchor(); }
            function onWidthChanged() { groupPickerPopup.refreshAnchor(); }
            function onHeightChanged() { groupPickerPopup.refreshAnchor(); }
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
                color: Theme.bgElevated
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
                        Layout.leftMargin: Theme.spacingSm
                        Layout.rightMargin: Theme.spacingSm
                        Layout.topMargin: 2
                        Layout.bottomMargin: Theme.spacingXs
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
                            font.pixelSize: Theme.fontSizeXs
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        Layout.leftMargin: Theme.spacingXs
                        Layout.rightMargin: Theme.spacingXs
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

                                delegate: MenuRow {
                                    id: winRow
                                    required property var modelData

                                    readonly property bool isFoc: !!modelData.focused
                                        || (HyprIpc.focusedWindowId !== null && HyprIpc.focusedWindowId !== undefined
                                            && HyprIpc.focusedWindowId.length > 0
                                            && (modelData.address === HyprIpc.focusedWindowId || modelData.id === HyprIpc.focusedWindowId))
                                    readonly property bool onPrim: root.isPrimaryOutput(modelData.monitorName || modelData.output || "")

                                    width: pickerListCol.width
                                    implicitHeight: 30
                                    elevated: true
                                    active: isFoc
                                    indicatorType: "dot"
                                    dotColor: isFoc ? Theme.accent : Theme.textSecondary
                                    dotOpacity: 1.0
                                    label: root.shortTitle(
                                        modelData,
                                        groupPickerPopup.grp ? groupPickerPopup.grp.appName : "Window"
                                    )
                                    trailingText: modelData.monitorName || modelData.output || ""
                                    trailingTextColor: onPrim ? Theme.accent : Theme.textMuted
                                    acceptedButtons: Qt.LeftButton | Qt.MiddleButton | Qt.RightButton

                                    onClicked: {
                                        if (winRow.modelData)
                                            root.focusWindowAfterClose(root.windowAddress(winRow.modelData));
                                    }

                                    onMiddleClicked: {
                                        if (winRow.modelData)
                                            HyprIpc.closeWindow(root.windowAddress(winRow.modelData));
                                    }

                                    onRightClicked: {
                                        if (winRow.modelData) {
                                            const anchorRef = root.pickerAnchor ? root.pickerAnchor : root;
                                            root.openContextFor(winRow.modelData, anchorRef);
                                        }
                                    }

                                    IconButton {
                                        iconName: "close"
                                        size: 24
                                        iconSize: 12
                                        hoverDanger: true
                                        elevated: true
                                        onClicked: {
                                            if (winRow.modelData)
                                                HyprIpc.closeWindow(root.windowAddress(winRow.modelData));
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
        readonly property string winOutput: win ? String(win.monitorName || win.output || "") : ""
        readonly property bool onPrimary: root.isPrimaryOutput(winOutput)
        readonly property bool isMax: win ? !!win.maximized : false

        visible: root.contextMenuOpen && win !== null && root.contextAnchor !== null
        color: "transparent"
        grabFocus: true

        implicitWidth: 218
        implicitHeight: Math.ceil(ctxCol.implicitHeight) + Theme.spacingMd

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom | Edges.Left
            gravity: Edges.Bottom | Edges.Right
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.bottom: -6
        }

        Binding {
            target: contextPopup.anchor
            property: "item"
            value: root.contextAnchor ? root.contextAnchor : root
            when: (root.contextAnchor ? root.contextAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        function refreshAnchor() {
            if (visible && anchor.item)
                anchor.updateAnchor();
        }

        onVisibleChanged: {
            if (visible) {
                Qt.callLater(refreshAnchor);
            } else if (root.contextMenuOpen) {
                root.contextMenuOpen = false;
                root.contextWindow = null;
                root.contextAnchor = null;
            }
        }

        Connections {
            target: contextPopup.anchor
            function onItemChanged() { contextPopup.refreshAnchor(); }
        }

        Connections {
            target: contextPopup.anchor.item ? contextPopup.anchor.item : null
            function onXChanged() { contextPopup.refreshAnchor(); }
            function onYChanged() { contextPopup.refreshAnchor(); }
            function onWidthChanged() { contextPopup.refreshAnchor(); }
            function onHeightChanged() { contextPopup.refreshAnchor(); }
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
                color: Theme.bgElevated
                border.width: Theme.borderWidth
                border.color: Theme.borderDefault

                ColumnLayout {
                    id: ctxCol
                    anchors.fill: parent
                    anchors.margins: 6
                    spacing: 2

                    RowLayout {
                        Layout.fillWidth: true
                        Layout.leftMargin: Theme.spacingSm
                        Layout.rightMargin: Theme.spacingSm
                        Layout.topMargin: 2
                        Layout.bottomMargin: Theme.spacingXs
                        spacing: 6

                        Text {
                            Layout.fillWidth: true
                            text: contextPopup.win
                                ? Theme.resolveAppName(contextPopup.win.appId || contextPopup.win.className || "", contextPopup.win.title || "Window")
                                : ""
                            color: Theme.textPrimary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.DemiBold
                            elide: Text.ElideRight
                        }

                        Text {
                            text: contextPopup.winOutput
                            color: contextPopup.onPrimary ? Theme.accent : Theme.textMuted
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeXs
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        Layout.leftMargin: Theme.spacingXs
                        Layout.rightMargin: Theme.spacingXs
                        Layout.bottomMargin: 2
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "maximize"
                        iconSize: 13
                        label: contextPopup.isMax ? "Restore Size" : "Maximize"
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.toggleMaximize(root.windowAddress(contextPopup.win));
                            }
                            root.closeMenu();
                        }
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "layout-left"
                        iconSize: 13
                        label: "Left Half"
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.snapWindow("half_left", root.windowAddress(contextPopup.win));
                            }
                            root.closeMenu();
                        }
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "layout-right"
                        iconSize: 13
                        label: "Right Half"
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.snapWindow("half_right", root.windowAddress(contextPopup.win));
                            }
                            root.closeMenu();
                        }
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "layout-left"
                        iconSize: 13
                        label: "Snap 65% Left"
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.snapWindow("dev_split_left", root.windowAddress(contextPopup.win));
                            }
                            root.closeMenu();
                        }
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "layout-right"
                        iconSize: 13
                        label: "Snap 35% Right"
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.snapWindow("dev_split_right", root.windowAddress(contextPopup.win));
                            }
                            root.closeMenu();
                        }
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "monitor"
                        iconSize: 13
                        label: contextPopup.onPrimary ? "Move to HDMI-A-1" : "Move to DP-1"
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.moveWindowToMonitor(
                                    root.windowAddress(contextPopup.win),
                                    contextPopup.onPrimary ? "HDMI-A-1" : "DP-1",
                                    true
                                );
                            }
                            root.closeMenu();
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        Layout.leftMargin: Theme.spacingXs
                        Layout.rightMargin: Theme.spacingXs
                        Layout.topMargin: 2
                        Layout.bottomMargin: 2
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    MenuRow {
                        Layout.fillWidth: true
                        implicitHeight: 28
                        iconName: "close"
                        iconSize: 13
                        label: "Close"
                        danger: true
                        elevated: true
                        onClicked: {
                            if (contextPopup.win) {
                                HyprIpc.closeWindow(root.windowAddress(contextPopup.win));
                            }
                            root.closeMenu();
                        }
                    }
                }
            }
        }
    }
}
