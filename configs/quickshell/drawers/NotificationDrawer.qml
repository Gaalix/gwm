import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

PanelWindow {
    id: root

    property bool open: false
    signal closeRequested()

    visible: drawerCard.effectivelyVisible && Quickshell.screens.length > 0
    color: "transparent"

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

    FocusScope {
        id: drawerFocus
        anchors.fill: parent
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

                // Compact Header: Notifications + DND IconButton + Clear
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

                    Item { Layout.fillWidth: true }

                    // Do Not Disturb toggle
                    IconButton {
                        iconName: NotificationService.dnd ? "bell-off" : "bell"
                        size: 26
                        iconSize: 14
                        warning: NotificationService.dnd
                        elevated: true
                        tooltip: NotificationService.dnd ? "Disable Do Not Disturb" : "Do Not Disturb"
                        onClicked: NotificationService.toggleDnd()
                    }

                    // Minimal Clear button (>=24px height, hover + pressed states)
                    Rectangle {
                        visible: NotificationService.totalCount > 0
                        implicitHeight: 26
                        implicitWidth: clearLbl.implicitWidth + Theme.spacingMd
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
                            text: NotificationService.dnd ? "Silenced" : "Quiet"
                            color: Theme.textMuted
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: Font.Medium
                        }
                    }
                }

                // Unified NotificationCard Rows
                ListView {
                    visible: NotificationService.history.length > 0
                    Layout.fillWidth: true
                    implicitHeight: Math.min(420, Math.max(80, contentHeight))
                    model: NotificationService.history
                    spacing: 2
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds

                    delegate: NotificationCard {
                        id: rowCard
                        required property var modelData
                        required property int index

                        width: ListView.view.width
                        entry: modelData
                        isToast: false
                        showDivider: index < NotificationService.history.length - 1
                        interactive: false
                        onDismissClicked: NotificationService.dismissEntry(modelData)
                        onActionClicked: action => NotificationService.invokeAction(modelData, action)
                    }
                }
            }
        }
    }
}
