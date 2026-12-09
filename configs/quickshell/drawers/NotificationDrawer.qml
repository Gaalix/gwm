import Quickshell
import Quickshell.Services.Notifications
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

PanelWindow {
    id: root

    property bool open: false
    property bool keepMapped: false
    property var expandedGroups: ({})
    signal closeRequested()

    visible: (root.keepMapped || drawerCard.effectivelyVisible) && Quickshell.screens.length > 0
    color: "transparent"

    // Keep HDMI-A-1 surface persistently mapped (avoiding NVIDIA sync_file FD leaks on
    // wl_surface destroy/recreate) with an empty click-through input region when closed.
    mask: Region {
        x: 0
        y: 0
        width: root.open ? root.width : 0
        height: root.open ? root.height : 0
    }

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-notification-drawer"

    // Group notifications by app while preserving newest-first recency across groups.
    readonly property var appGroups: {
        const list = NotificationService.history || [];
        const order = [];
        const byKey = ({});

        for (let i = 0; i < list.length; i++) {
            const item = list[i];
            if (!item)
                continue;
            const appName = (item.appName && item.appName.length > 0) ? item.appName : "System";
            const key = appName.trim().toLowerCase();
            if (!byKey[key]) {
                byKey[key] = {
                    key: key,
                    appName: appName,
                    entries: [],
                    latestEntry: item,
                    hasCritical: false
                };
                order.push(key);
            }
            byKey[key].entries.push(item);
            if (item.urgency === NotificationUrgency.Critical)
                byKey[key].hasCritical = true;
        }

        const groups = [];
        for (let j = 0; j < order.length; j++) {
            const g = byKey[order[j]];
            groups.push({
                key: g.key,
                appName: g.appName,
                entries: g.entries,
                count: g.entries.length,
                latestEntry: g.latestEntry,
                hasCritical: g.hasCritical
            });
        }
        return groups;
    }

    function isGroupExpanded(key) {
        return !!expandedGroups[key];
    }

    function toggleGroupExpanded(key) {
        const copy = Object.assign({}, expandedGroups);
        copy[key] = !copy[key];
        expandedGroups = copy;
    }

    function resolveGroupIcon(entry) {
        if (!entry)
            return "";
        const resolved = Theme.resolveIconSource(entry.appIcon || "");
        if (resolved.length > 0)
            return resolved;
        return Theme.resolveAppIcon(entry.desktopEntry || entry.appName || "", "");
    }

    function groupPreviewText(entry, appName) {
        if (!entry)
            return "";
        const sum = (entry.summary || "").trim();
        const body = (entry.body || "").trim();
        const dup = sum.length > 0 && sum.toLowerCase() === (appName || "").trim().toLowerCase();
        if (dup && body.length > 0)
            return body;
        if (sum.length > 0 && body.length > 0)
            return sum + " · " + body;
        return sum.length > 0 ? sum : body;
    }

    function focusSourceApp(entry) {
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
                    root.closeRequested();
                    return;
                }
            }
        }
    }

    onOpenChanged: {
        if (open) {
            NotificationService.markAllRead();
            NotificationService.refreshTimestamps();
            drawerFocus.forceActiveFocus();
            focusTimer.restart();
        } else {
            focusTimer.stop();
            expandedGroups = ({});
        }
    }

    Timer {
        id: focusTimer
        interval: 10
        repeat: false
        onTriggered: {
            if (root.open)
                drawerFocus.forceActiveFocus();
        }
    }

    FocusScope {
        id: drawerFocus
        anchors.fill: parent
        visible: drawerCard.effectivelyVisible
        focus: root.open
        Keys.onEscapePressed: root.closeRequested()

        MouseArea {
            anchors.fill: parent
            enabled: root.open
            onClicked: root.closeRequested()
        }

        // Top-right Notification Popover anchored under the Notification Bell
        DrawerSurface {
            id: drawerCard
            shown: root.open
            cardPadding: Theme.spacingMd

            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + Theme.spacingSm
            anchors.right: parent.right
            anchors.rightMargin: Math.min(124, Math.max(10, parent.width - width - 10))
            width: Math.min(352, parent.width - 20)
            height: Math.min(parent.height - Theme.barHeight - 24, Math.ceil(cardCol.implicitHeight) + drawerCard.cardPadding * 2)

            ColumnLayout {
                id: cardCol
                anchors.fill: parent
                spacing: Theme.spacingSm + 2

                // Header: Notifications + Count Pill + DND Pill + Clear (all flush with card edges)
                RowLayout {
                    Layout.fillWidth: true
                    spacing: Theme.spacingSm

                    Text {
                        text: "Notifications"
                        color: Theme.textPrimary
                        font.family: Theme.fontDisplay
                        font.pixelSize: Theme.fontSizeMd
                        font.weight: Font.DemiBold
                    }

                    Rectangle {
                        visible: NotificationService.totalCount > 0
                        Layout.alignment: Qt.AlignVCenter
                        implicitHeight: 20
                        implicitWidth: Math.max(20, countBadgeLbl.implicitWidth + 10)
                        radius: Theme.radiusPill
                        color: Theme.bgInteractive
                        border.width: Theme.borderWidth
                        border.color: Theme.borderSubtle

                        Text {
                            id: countBadgeLbl
                            anchors.centerIn: parent
                            text: String(NotificationService.totalCount)
                            color: Theme.textSecondary
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.Medium
                        }
                    }

                    Item { Layout.fillWidth: true }

                    // Clear DND Pill Toggle
                    Rectangle {
                        id: dndPill
                        Layout.alignment: Qt.AlignVCenter
                        implicitHeight: 26
                        implicitWidth: dndRow.implicitWidth + 14
                        radius: Theme.radiusXs
                        color: NotificationService.dnd
                            ? (dndArea.containsPress
                                ? Theme.warningSoftPressed
                                : (dndArea.containsMouse ? Theme.warningSoftHover : Theme.warningSoftOpaque))
                            : (dndArea.containsPress
                                ? Theme.bgInteractivePressed
                                : (dndArea.containsMouse ? Theme.bgElevatedHover : Theme.bgInteractive))
                        border.width: Theme.borderWidth
                        border.color: NotificationService.dnd
                            ? Theme.withAlpha(Theme.warning, 0.35)
                            : Theme.borderSubtle

                        Behavior on color {
                            ColorAnimation { duration: Theme.animFast }
                        }

                        Row {
                            id: dndRow
                            anchors.centerIn: parent
                            spacing: 5

                            Image {
                                anchors.verticalCenter: parent.verticalCenter
                                source: Theme.svgIcon(
                                    NotificationService.dnd ? "bell-off" : "bell",
                                    NotificationService.dnd
                                        ? Theme.warning
                                        : ((dndArea.containsMouse || dndArea.containsPress) ? Theme.textPrimary : Theme.textSecondary)
                                )
                                width: 13
                                height: 13
                                sourceSize: Qt.size(26, 26)
                                smooth: true
                            }

                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: "DND"
                                color: NotificationService.dnd
                                    ? Theme.warning
                                    : ((dndArea.containsMouse || dndArea.containsPress) ? Theme.textPrimary : Theme.textSecondary)
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                                font.weight: Font.Medium
                            }
                        }

                        MouseArea {
                            id: dndArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: NotificationService.toggleDnd()
                        }
                    }

                    // Flush-right Clear All button
                    Rectangle {
                        visible: NotificationService.totalCount > 0
                        Layout.alignment: Qt.AlignVCenter
                        implicitHeight: 26
                        implicitWidth: clearLbl.implicitWidth + 12
                        radius: Theme.radiusXs
                        color: clearArea.containsPress
                            ? Theme.bgInteractivePressed
                            : (clearArea.containsMouse ? Theme.bgElevatedHover : "transparent")

                        Behavior on color {
                            ColorAnimation { duration: Theme.animFast }
                        }

                        Text {
                            id: clearLbl
                            anchors.centerIn: parent
                            text: "Clear"
                            color: (clearArea.containsMouse || clearArea.containsPress)
                                ? Theme.textPrimary
                                : Theme.textSecondary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.Medium
                        }

                        MouseArea {
                            id: clearArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: NotificationService.clearAll()
                        }
                    }
                }

                // Muted apps chips (shown only if user muted an app)
                Flow {
                    visible: NotificationService.mutedAppList.length > 0
                    Layout.fillWidth: true
                    spacing: Theme.spacingXs + 2

                    Repeater {
                        model: NotificationService.mutedAppList

                        delegate: Rectangle {
                            id: mutedChip
                            required property string modelData
                            height: 24
                            width: mutedRow.implicitWidth + Theme.spacingMd
                            radius: Theme.radiusPill
                            color: mutedArea.containsPress
                                ? Theme.bgInteractivePressed
                                : (mutedArea.containsMouse ? Theme.bgInteractiveHover : Theme.bgInteractive)
                            border.width: Theme.borderWidth
                            border.color: Theme.borderSubtle

                            Behavior on color {
                                ColorAnimation { duration: Theme.animFast }
                            }

                            Row {
                                id: mutedRow
                                anchors.centerIn: parent
                                spacing: Theme.spacingXs + 1

                                Image {
                                    anchors.verticalCenter: parent.verticalCenter
                                    source: Theme.svgIcon("bell-off", Theme.textMuted)
                                    width: 11
                                    height: 11
                                    sourceSize: Qt.size(22, 22)
                                    smooth: true
                                }

                                Text {
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: mutedChip.modelData
                                    color: (mutedArea.containsMouse || mutedArea.containsPress)
                                        ? Theme.textPrimary
                                        : Theme.textSecondary
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeXs
                                }

                                Image {
                                    anchors.verticalCenter: parent.verticalCenter
                                    source: Theme.svgIcon(
                                        "close",
                                        (mutedArea.containsMouse || mutedArea.containsPress)
                                            ? Theme.textPrimary
                                            : Theme.textMuted
                                    )
                                    width: 11
                                    height: 11
                                    sourceSize: Qt.size(22, 22)
                                    smooth: true
                                }
                            }

                            MouseArea {
                                id: mutedArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: NotificationService.unmuteApp(mutedChip.modelData)
                            }
                        }
                    }
                }

                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 1
                    color: Theme.divider
                }

                // Quiet Empty State (centered horizontally and vertically)
                Item {
                    visible: NotificationService.history.length === 0
                    Layout.fillWidth: true
                    implicitHeight: 112

                    Column {
                        anchors.centerIn: parent
                        spacing: Theme.spacingSm

                        Image {
                            anchors.horizontalCenter: parent.horizontalCenter
                            source: Theme.svgIcon(
                                NotificationService.dnd ? "bell-off" : "bell",
                                Theme.textMuted,
                                1.5
                            )
                            width: 22
                            height: 22
                            sourceSize: Qt.size(44, 44)
                            smooth: true
                        }

                        Text {
                            anchors.horizontalCenter: parent.horizontalCenter
                            text: NotificationService.dnd ? "Do Not Disturb" : "All caught up"
                            color: Theme.textMuted
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: Font.Medium
                        }
                    }
                }

                // App-Grouped Flush Cards (single items as cards, multi-item apps as collapsible stacks)
                Flickable {
                    id: notifFlick
                    visible: root.appGroups.length > 0
                    Layout.fillWidth: true
                    implicitHeight: Math.min(440, Math.max(64, Math.ceil(groupsCol.implicitHeight)))
                    contentWidth: width
                    contentHeight: groupsCol.implicitHeight
                    interactive: contentHeight > height
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds

                    Column {
                        id: groupsCol
                        width: notifFlick.width
                        spacing: Theme.spacingSm

                        Repeater {
                            model: root.appGroups

                            delegate: Item {
                                id: groupWrap
                                required property var modelData

                                readonly property bool isMulti: modelData.count > 1
                                readonly property bool isExpanded: isMulti && root.isGroupExpanded(modelData.key)
                                readonly property string groupIconSrc: root.resolveGroupIcon(modelData.latestEntry)
                                readonly property string latestTime: modelData.latestEntry
                                    ? NotificationService.formatRelativeTime(modelData.latestEntry.timestamp, NotificationService.timeTick)
                                    : ""

                                width: groupsCol.width
                                implicitHeight: isMulti
                                    ? (isExpanded ? expandedGroupCol.implicitHeight : collapsedStackWrap.implicitHeight)
                                    : singleCard.implicitHeight

                                // Case 1: Single notification for this app -> direct flush card
                                NotificationCard {
                                    id: singleCard
                                    visible: !groupWrap.isMulti
                                    width: parent.width
                                    entry: groupWrap.modelData.latestEntry
                                    isToast: false
                                    interactive: true
                                    onClicked: root.focusSourceApp(groupWrap.modelData.latestEntry)
                                    onDismissClicked: NotificationService.dismissEntry(groupWrap.modelData.latestEntry)
                                    onDismissEntryClicked: NotificationService.dismissEntry(groupWrap.modelData.latestEntry)
                                    onActionClicked: action => NotificationService.invokeAction(groupWrap.modelData.latestEntry, action)
                                    onMuteAppClicked: appName => NotificationService.muteApp(appName)
                                }

                                // Case 2a: Multi-notification app (Collapsed stack with subtle depth lip)
                                Item {
                                    id: collapsedStackWrap
                                    visible: groupWrap.isMulti && !groupWrap.isExpanded
                                    width: parent.width
                                    implicitHeight: stackCard.implicitHeight + 5

                                    // Subtle stacked-card bottom peek lip
                                    Rectangle {
                                        anchors.left: parent.left
                                        anchors.right: parent.right
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 8
                                        anchors.bottom: parent.bottom
                                        height: 10
                                        radius: Theme.radiusXs
                                        color: Theme.bgElevatedHover
                                        border.width: Theme.borderWidth
                                        border.color: Theme.borderSubtle
                                    }

                                    Rectangle {
                                        id: stackCard
                                        anchors.top: parent.top
                                        anchors.left: parent.left
                                        anchors.right: parent.right
                                        implicitHeight: Math.ceil(stackInner.implicitHeight) + (Theme.spacingSm + 2) * 2
                                        radius: Theme.radiusSm
                                        color: stackMouse.containsPress
                                            ? Theme.bgInteractivePressed
                                            : (stackHover.hovered ? Theme.bgInteractiveHover : Theme.bgInteractive)
                                        border.width: Theme.borderWidth
                                        border.color: groupWrap.modelData.hasCritical ? Theme.danger : Theme.borderSubtle

                                        Behavior on color {
                                            ColorAnimation { duration: Theme.animFast }
                                        }

                                        HoverHandler {
                                            id: stackHover
                                        }

                                        MouseArea {
                                            id: stackMouse
                                            anchors.fill: parent
                                            cursorShape: Qt.PointingHandCursor
                                            onClicked: root.toggleGroupExpanded(groupWrap.modelData.key)
                                        }

                                        ColumnLayout {
                                            id: stackInner
                                            anchors.fill: parent
                                            anchors.leftMargin: Theme.spacingMd
                                            anchors.rightMargin: Theme.spacingMd
                                            anchors.topMargin: Theme.spacingSm + 2
                                            anchors.bottomMargin: Theme.spacingSm + 2
                                            spacing: Theme.spacingXs + 2

                                            RowLayout {
                                                Layout.fillWidth: true
                                                spacing: Theme.spacingSm - 1

                                                Item {
                                                    implicitWidth: 16
                                                    implicitHeight: 16
                                                    Layout.alignment: Qt.AlignVCenter

                                                    IconImage {
                                                        id: stackIconImg
                                                        anchors.fill: parent
                                                        implicitSize: 16
                                                        source: (groupWrap.isMulti && !groupWrap.isExpanded) ? groupWrap.groupIconSrc : ""
                                                        mipmap: true
                                                        asynchronous: true
                                                        visible: groupWrap.isMulti && !groupWrap.isExpanded && groupWrap.groupIconSrc.length > 0 && status === Image.Ready
                                                    }

                                                    Image {
                                                        visible: !stackIconImg.visible
                                                        anchors.centerIn: parent
                                                        source: Theme.svgIcon("bell", groupWrap.modelData.hasCritical ? Theme.danger : Theme.textMuted)
                                                        width: 13
                                                        height: 13
                                                        sourceSize: Qt.size(26, 26)
                                                        smooth: true
                                                    }
                                                }

                                                Text {
                                                    text: groupWrap.modelData.appName
                                                    color: groupWrap.modelData.hasCritical ? Theme.danger : Theme.textSecondary
                                                    font.family: Theme.fontSans
                                                    font.pixelSize: Theme.fontSizeXs
                                                    font.weight: Font.Medium
                                                    elide: Text.ElideRight
                                                }

                                                Rectangle {
                                                    Layout.alignment: Qt.AlignVCenter
                                                    implicitHeight: 18
                                                    implicitWidth: Math.max(18, stackCountLbl.implicitWidth + 8)
                                                    radius: Theme.radiusPill
                                                    color: Theme.accentSoftOpaque

                                                    Text {
                                                        id: stackCountLbl
                                                        anchors.centerIn: parent
                                                        text: String(groupWrap.modelData.count)
                                                        color: Theme.accent
                                                        font.family: Theme.fontMono
                                                        font.pixelSize: Theme.fontSizeXs
                                                        font.weight: Font.DemiBold
                                                    }
                                                }

                                                Item { Layout.fillWidth: true }

                                                // Timestamp swaps on hover to quick Mute + Clear Group
                                                Item {
                                                    Layout.alignment: Qt.AlignVCenter
                                                    implicitWidth: stackHover.hovered ? 52 : Math.max(24, stackTimeLbl.implicitWidth)
                                                    implicitHeight: 24

                                                    Text {
                                                        id: stackTimeLbl
                                                        anchors.right: parent.right
                                                        anchors.verticalCenter: parent.verticalCenter
                                                        opacity: stackHover.hovered ? 0.0 : 1.0
                                                        text: groupWrap.latestTime
                                                        color: Theme.textMuted
                                                        font.family: Theme.fontMono
                                                        font.pixelSize: Theme.fontSizeXs

                                                        Behavior on opacity {
                                                            NumberAnimation { duration: Theme.animFast }
                                                        }
                                                    }

                                                    Row {
                                                        anchors.right: parent.right
                                                        anchors.verticalCenter: parent.verticalCenter
                                                        spacing: 4
                                                        opacity: stackHover.hovered ? 1.0 : 0.0

                                                        Behavior on opacity {
                                                            NumberAnimation { duration: Theme.animFast }
                                                        }

                                                        IconButton {
                                                            iconName: "bell-off"
                                                            size: 24
                                                            iconSize: 12
                                                            elevated: true
                                                            enabled: stackHover.hovered
                                                            tooltip: "Mute " + groupWrap.modelData.appName
                                                            onClicked: NotificationService.muteApp(groupWrap.modelData.appName)
                                                        }

                                                        IconButton {
                                                            iconName: "close"
                                                            size: 24
                                                            iconSize: 12
                                                            hoverDanger: true
                                                            elevated: true
                                                            enabled: stackHover.hovered
                                                            tooltip: "Clear " + groupWrap.modelData.appName
                                                            onClicked: NotificationService.dismissApp(groupWrap.modelData.appName)
                                                        }
                                                    }
                                                }

                                                Image {
                                                    Layout.alignment: Qt.AlignVCenter
                                                    source: Theme.svgIcon("chevron-down", Theme.textMuted)
                                                    width: 13
                                                    height: 13
                                                    sourceSize: Qt.size(26, 26)
                                                    smooth: true
                                                }
                                            }

                                            Text {
                                                Layout.fillWidth: true
                                                text: root.groupPreviewText(groupWrap.modelData.latestEntry, groupWrap.modelData.appName)
                                                color: Theme.textPrimary
                                                font.family: Theme.fontSans
                                                font.pixelSize: Theme.fontSizeSm
                                                font.weight: Font.Medium
                                                wrapMode: Text.WordWrap
                                                maximumLineCount: 2
                                                elide: Text.ElideRight
                                            }

                                            Text {
                                                Layout.fillWidth: true
                                                text: "+" + (groupWrap.modelData.count - 1) + " more"
                                                color: Theme.textMuted
                                                font.family: Theme.fontSans
                                                font.pixelSize: Theme.fontSizeXs
                                            }
                                        }
                                    }
                                }

                                // Case 2b: Multi-notification app (Expanded: clean group header + flush stacked cards)
                                ColumnLayout {
                                    id: expandedGroupCol
                                    visible: groupWrap.isMulti && groupWrap.isExpanded
                                    width: parent.width
                                    spacing: Theme.spacingXs + 2

                                    // Group Header Bar (flush left/right, click to collapse)
                                    Rectangle {
                                        Layout.fillWidth: true
                                        implicitHeight: 30
                                        radius: Theme.radiusXs
                                        color: expHdrMouse.containsPress
                                            ? Theme.bgInteractivePressed
                                            : (expHdrMouse.containsMouse ? Theme.bgElevatedHover : "transparent")

                                        Behavior on color {
                                            ColorAnimation { duration: Theme.animFast }
                                        }

                                        MouseArea {
                                            id: expHdrMouse
                                            anchors.fill: parent
                                            hoverEnabled: true
                                            cursorShape: Qt.PointingHandCursor
                                            onClicked: root.toggleGroupExpanded(groupWrap.modelData.key)
                                        }

                                        RowLayout {
                                            anchors.fill: parent
                                            anchors.leftMargin: 4
                                            anchors.rightMargin: 2
                                            spacing: Theme.spacingSm - 1

                                            Item {
                                                implicitWidth: 16
                                                implicitHeight: 16
                                                Layout.alignment: Qt.AlignVCenter

                                                IconImage {
                                                    id: expIconImg
                                                    anchors.fill: parent
                                                    implicitSize: 16
                                                    source: (groupWrap.isMulti && groupWrap.isExpanded) ? groupWrap.groupIconSrc : ""
                                                    mipmap: true
                                                    asynchronous: true
                                                    visible: groupWrap.isMulti && groupWrap.isExpanded && groupWrap.groupIconSrc.length > 0 && status === Image.Ready
                                                }

                                                Image {
                                                    visible: !expIconImg.visible
                                                    anchors.centerIn: parent
                                                    source: Theme.svgIcon("bell", Theme.textMuted)
                                                    width: 13
                                                    height: 13
                                                    sourceSize: Qt.size(26, 26)
                                                    smooth: true
                                                }
                                            }

                                            Text {
                                                text: groupWrap.modelData.appName
                                                color: Theme.textPrimary
                                                font.family: Theme.fontSans
                                                font.pixelSize: Theme.fontSizeXs
                                                font.weight: Font.DemiBold
                                                elide: Text.ElideRight
                                            }

                                            Rectangle {
                                                Layout.alignment: Qt.AlignVCenter
                                                implicitHeight: 18
                                                implicitWidth: Math.max(18, expCountLbl.implicitWidth + 8)
                                                radius: Theme.radiusPill
                                                color: Theme.accentSoftOpaque

                                                Text {
                                                    id: expCountLbl
                                                    anchors.centerIn: parent
                                                    text: String(groupWrap.modelData.count)
                                                    color: Theme.accent
                                                    font.family: Theme.fontMono
                                                    font.pixelSize: Theme.fontSizeXs
                                                    font.weight: Font.DemiBold
                                                }
                                            }

                                            Item { Layout.fillWidth: true }

                                            IconButton {
                                                iconName: "bell-off"
                                                size: 24
                                                iconSize: 12
                                                elevated: true
                                                tooltip: "Mute " + groupWrap.modelData.appName
                                                onClicked: NotificationService.muteApp(groupWrap.modelData.appName)
                                            }

                                            IconButton {
                                                iconName: "close"
                                                size: 24
                                                iconSize: 12
                                                hoverDanger: true
                                                elevated: true
                                                tooltip: "Clear " + groupWrap.modelData.appName
                                                onClicked: NotificationService.dismissApp(groupWrap.modelData.appName)
                                            }

                                            Image {
                                                Layout.alignment: Qt.AlignVCenter
                                                source: Theme.svgIcon("chevron-down", Theme.textSecondary)
                                                width: 13
                                                height: 13
                                                sourceSize: Qt.size(26, 26)
                                                smooth: true
                                                rotation: 180
                                            }
                                        }
                                    }

                                    Repeater {
                                        model: groupWrap.isExpanded ? groupWrap.modelData.entries : []

                                        delegate: NotificationCard {
                                            required property var modelData
                                            Layout.fillWidth: true
                                            entry: modelData
                                            isToast: false
                                            hideAppHeader: true
                                            interactive: true
                                            onClicked: root.focusSourceApp(modelData)
                                            onDismissClicked: NotificationService.dismissEntry(modelData)
                                            onDismissEntryClicked: NotificationService.dismissEntry(modelData)
                                            onActionClicked: action => NotificationService.invokeAction(modelData, action)
                                            onMuteAppClicked: appName => NotificationService.muteApp(appName)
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
