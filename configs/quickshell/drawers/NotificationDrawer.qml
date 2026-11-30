import Quickshell
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    property bool open: false
    signal closeRequested()

    visible: open && Quickshell.screens.length > 0
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-notification-drawer"

    onOpenChanged: {
        if (open) {
            NotificationService.markAllRead();
            NotificationService.refreshTimestamps();
            drawerFocus.forceActiveFocus();
            focusTimer.restart();
        } else {
            focusTimer.stop();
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

    function resolveNotifIcon(entry) {
        if (!entry)
            return "";
        const raw = entry.appIcon || "";
        if (raw.length > 0) {
            if (raw.startsWith("file://") || raw.startsWith("image://") || raw.startsWith("/"))
                return raw;
            const resolved = Quickshell.iconPath(raw, true);
            if (resolved && resolved.length > 0)
                return resolved;
        }
        return Theme.resolveAppIcon(entry.desktopEntry || entry.appName || "", "");
    }

    FocusScope {
        id: drawerFocus
        anchors.fill: parent
        focus: root.visible
        Keys.onEscapePressed: root.closeRequested()

        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }

        // Top-right Notification Popover anchored under the Notification Bell
        Rectangle {
            id: card
            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + 8
            anchors.right: parent.right
            anchors.rightMargin: Math.min(124, Math.max(10, parent.width - width - 10))
            width: Math.min(352, parent.width - 20)
            height: Math.min(parent.height - Theme.barHeight - 24, Math.ceil(cardCol.implicitHeight) + 28)
            radius: Theme.radiusLg
            color: Theme.bgSurface
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            MouseArea {
                anchors.fill: parent
                onClicked: mouse => mouse.accepted = true
            }

            ColumnLayout {
                id: cardCol
                anchors.fill: parent
                anchors.margins: 14
                spacing: 10

                // Compact Header: Notifications + minimal DND icon toggle + Clear
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 8

                    Text {
                        text: "Notifications"
                        color: Theme.textPrimary
                        font.family: Theme.fontDisplay
                        font.pixelSize: Theme.fontSizeMd
                        font.weight: Font.DemiBold
                    }

                    Item { Layout.fillWidth: true }

                    // Minimal DND icon toggle
                    Rectangle {
                        implicitWidth: 26
                        implicitHeight: 26
                        radius: Theme.radiusXs
                        color: NotificationService.dnd
                            ? "#2B2214"
                            : (dndArea.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                        Behavior on color {
                            ColorAnimation { duration: Theme.animFast }
                        }

                        Image {
                            anchors.centerIn: parent
                            source: Theme.svgIcon(
                                NotificationService.dnd ? "bell-off" : "bell",
                                NotificationService.dnd
                                    ? Theme.warning
                                    : (dndArea.containsMouse ? Theme.textPrimary : Theme.textSecondary)
                            )
                            width: 14
                            height: 14
                            sourceSize: Qt.size(28, 28)
                            smooth: true
                        }

                        MouseArea {
                            id: dndArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: NotificationService.toggleDnd()
                        }
                    }

                    // Minimal Clear button
                    Rectangle {
                        visible: NotificationService.totalCount > 0
                        implicitHeight: 26
                        implicitWidth: clearLbl.implicitWidth + 14
                        radius: Theme.radiusXs
                        color: clearArea.containsMouse ? Theme.bgHover : "transparent"

                        Text {
                            id: clearLbl
                            anchors.centerIn: parent
                            text: "Clear"
                            color: clearArea.containsMouse ? Theme.textPrimary : Theme.textSecondary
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
                    spacing: 6

                    Repeater {
                        model: NotificationService.mutedAppList

                        delegate: Rectangle {
                            id: mutedChip
                            required property string modelData
                            height: 22
                            width: mutedRow.implicitWidth + 14
                            radius: Theme.radiusPill
                            color: mutedArea.containsMouse ? Theme.bgActive : Theme.bgHover

                            Row {
                                id: mutedRow
                                anchors.centerIn: parent
                                spacing: 5

                                Image {
                                    anchors.verticalCenter: parent.verticalCenter
                                    source: Theme.svgIcon("bell-off", Theme.textMuted)
                                    width: 10
                                    height: 10
                                    sourceSize: Qt.size(20, 20)
                                    smooth: true
                                }

                                Text {
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: mutedChip.modelData
                                    color: Theme.textSecondary
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeXs
                                }

                                Image {
                                    anchors.verticalCenter: parent.verticalCenter
                                    source: Theme.svgIcon("close", Theme.textMuted)
                                    width: 10
                                    height: 10
                                    sourceSize: Qt.size(20, 20)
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
                        spacing: 8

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
                            text: NotificationService.dnd ? "Silenced" : "Quiet"
                            color: Theme.textMuted
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: Font.Medium
                        }
                    }
                }

                // Sleek Divider-Separated Notification Rows
                ListView {
                    visible: NotificationService.history.length > 0
                    Layout.fillWidth: true
                    implicitHeight: Math.min(420, Math.max(80, contentHeight))
                    model: NotificationService.history
                    spacing: 2
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds

                    delegate: Rectangle {
                        id: rowCard
                        required property var modelData
                        required property int index

                        readonly property string iconSrc: root.resolveNotifIcon(modelData)

                        width: ListView.view.width
                        implicitHeight: rowInner.implicitHeight + 18
                        radius: Theme.radiusSm
                        color: rowHover.hovered ? Theme.bgSurfaceHover : Theme.bgSurface

                        Behavior on color {
                            ColorAnimation { duration: Theme.animFast }
                        }

                        HoverHandler {
                            id: rowHover
                        }

                        ColumnLayout {
                            id: rowInner
                            anchors.fill: parent
                            anchors.margins: 9
                            spacing: 5

                            RowLayout {
                                Layout.fillWidth: true
                                spacing: 7

                                Item {
                                    implicitWidth: 16
                                    implicitHeight: 16

                                    IconImage {
                                        id: nIcon
                                        anchors.fill: parent
                                        implicitSize: 16
                                        source: rowCard.iconSrc
                                        mipmap: true
                                        asynchronous: true
                                        visible: rowCard.iconSrc.length > 0 && status === Image.Ready
                                    }

                                    Image {
                                        visible: !nIcon.visible
                                        anchors.centerIn: parent
                                        source: Theme.svgIcon("bell", Theme.textMuted)
                                        width: 13
                                        height: 13
                                        sourceSize: Qt.size(26, 26)
                                        smooth: true
                                    }
                                }

                                Text {
                                    text: rowCard.modelData.appName || "System"
                                    color: Theme.textSecondary
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeXs
                                    font.weight: Font.Medium
                                    elide: Text.ElideRight
                                }

                                Text {
                                    text: NotificationService.formatRelativeTime(rowCard.modelData.timestamp, NotificationService.timeTick)
                                    color: Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: 10
                                }

                                Item { Layout.fillWidth: true }

                                // Hover-reveal dismiss button
                                Rectangle {
                                    implicitWidth: 20
                                    implicitHeight: 20
                                    radius: 5
                                    opacity: rowHover.hovered || dismissArea.containsMouse ? 1.0 : 0.0
                                    color: dismissArea.containsMouse ? Theme.bgActive : "transparent"

                                    Behavior on opacity {
                                        NumberAnimation { duration: Theme.animFast }
                                    }

                                    Image {
                                        anchors.centerIn: parent
                                        source: Theme.svgIcon(
                                            "close",
                                            dismissArea.containsMouse ? Theme.textPrimary : Theme.textMuted
                                        )
                                        width: 11
                                        height: 11
                                        sourceSize: Qt.size(22, 22)
                                        smooth: true
                                    }

                                    MouseArea {
                                        id: dismissArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: NotificationService.dismissEntry(rowCard.modelData)
                                    }
                                }
                            }

                            RowLayout {
                                Layout.fillWidth: true
                                spacing: 10

                                ColumnLayout {
                                    Layout.fillWidth: true
                                    spacing: 2

                                    Text {
                                        Layout.fillWidth: true
                                        visible: (rowCard.modelData.summary || "").length > 0
                                        text: rowCard.modelData.summary || ""
                                        color: Theme.textPrimary
                                        font.family: Theme.fontSans
                                        font.pixelSize: Theme.fontSizeSm
                                        font.weight: Font.DemiBold
                                        wrapMode: Text.WordWrap
                                        maximumLineCount: 2
                                        elide: Text.ElideRight
                                    }

                                    Text {
                                        Layout.fillWidth: true
                                        visible: (rowCard.modelData.body || "").length > 0
                                        text: rowCard.modelData.body || ""
                                        color: Theme.textSecondary
                                        font.family: Theme.fontSans
                                        font.pixelSize: Theme.fontSizeXs
                                        wrapMode: Text.WordWrap
                                        maximumLineCount: 3
                                        elide: Text.ElideRight
                                    }
                                }

                                ClippingRectangle {
                                    visible: (rowCard.modelData.image || "").length > 0
                                    implicitWidth: 44
                                    implicitHeight: 44
                                    radius: Theme.radiusXs
                                    color: Theme.bgElevated

                                    Image {
                                        anchors.fill: parent
                                        source: rowCard.modelData.image || ""
                                        fillMode: Image.PreserveAspectCrop
                                        asynchronous: true
                                    }
                                }
                            }

                            Flow {
                                visible: rowCard.modelData.actions && rowCard.modelData.actions.length > 0
                                Layout.fillWidth: true
                                spacing: 6

                                Repeater {
                                    model: rowCard.modelData.actions || []

                                    delegate: Rectangle {
                                        id: actBtn
                                        required property var modelData
                                        height: 24
                                        width: actLbl.implicitWidth + 14
                                        radius: Theme.radiusXs
                                        color: actArea.containsMouse ? Theme.accentSoft : Theme.bgActive

                                        Text {
                                            id: actLbl
                                            anchors.centerIn: parent
                                            text: actBtn.modelData.text || "Open"
                                            color: actArea.containsMouse ? Theme.accent : Theme.textPrimary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeXs
                                            font.weight: Font.Medium
                                        }

                                        MouseArea {
                                            id: actArea
                                            anchors.fill: parent
                                            hoverEnabled: true
                                            cursorShape: Qt.PointingHandCursor
                                            onClicked: NotificationService.invokeAction(rowCard.modelData, actBtn.modelData)
                                        }
                                    }
                                }
                            }
                        }

                        // Subtle divider between rows
                        Rectangle {
                            visible: rowCard.index < NotificationService.history.length - 1
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.leftMargin: 8
                            anchors.rightMargin: 8
                            anchors.bottom: parent.bottom
                            height: 1
                            color: Theme.divider
                        }
                    }
                }
            }
        }
    }
}
