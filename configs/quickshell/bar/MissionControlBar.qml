import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    // "" | "media" | "notifications" | "calendar" | "control_center"
    property string activeDrawer: ""

    readonly property bool hasContextMenuOpen: windowsStrip.contextOpen || trayStrip.menuVisible

    signal toggleDrawerRequested(string name)
    signal togglePowerMenuRequested()
    signal contextMenuOpenChanged(bool open)

    property date clockNow: new Date()

    visible: Quickshell.screens.length > 0
    color: Theme.bgSurface

    anchors {
        top: true
        left: true
        right: true
    }

    implicitHeight: Theme.barHeight
    exclusiveZone: Theme.barHeight
    exclusionMode: ExclusionMode.Normal

    WlrLayershell.layer: WlrLayer.Top
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-bar"

    function closeContextMenus() {
        windowsStrip.closeMenu();
        trayStrip.closeMenu();
    }

    onHasContextMenuOpenChanged: {
        root.contextMenuOpenChanged(root.hasContextMenuOpen);
    }

    onActiveDrawerChanged: {
        if (activeDrawer.length > 0) {
            root.closeContextMenus();
        }
    }

    Timer {
        interval: 1000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: root.clockNow = new Date()
    }

    Item {
        id: barContent
        anchors.fill: parent

        // Clicking bare bar background while a context menu is open (or fetching) dismisses it immediately
        MouseArea {
            anchors.fill: parent
            enabled: root.hasContextMenuOpen || trayStrip.menuOpen
            acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
            onPressed: root.closeContextMenus()
        }

        // Non-overlapping horizontal budget for centered MediaPill across all widths (960px winit & 1920px hardware)
        readonly property real mediaMinLeft: GwmIpc.windows.length > 0 ? 120 : 12
        readonly property real mediaMaxRight: rightZone.x - 12
        readonly property real mediaAvailSpan: Math.max(0, mediaMaxRight - mediaMinLeft)
        readonly property real mediaIdealCenteredSpan: Math.max(0, Math.min(width / 2 - mediaMinLeft, mediaMaxRight - width / 2) * 2)

        // ---------------------------------------------------------------------
        // Left Zone: Running Windows Strip (starts cleanly from the left corner)
        // ---------------------------------------------------------------------
        RunningWindowsStrip {
            id: windowsStrip
            anchors.left: parent.left
            anchors.leftMargin: 8
            anchors.right: mediaPill.visible ? mediaPill.left : rightZone.left
            anchors.rightMargin: 12
            anchors.verticalCenter: parent.verticalCenter
            onMenuOpening: trayStrip.closeMenu()
        }

        // ---------------------------------------------------------------------
        // Center Zone: Spotify / MPRIS Media Trigger -> MediaDrawer
        // (Stays dead-center when room permits; clamps cleanly left of rightZone on narrow widths)
        // ---------------------------------------------------------------------
        MediaPill {
            id: mediaPill
            visible: barContent.mediaAvailSpan >= 72
            anchors.verticalCenter: parent.verticalCenter
            maxWidth: barContent.mediaIdealCenteredSpan >= 160
                ? Math.min(340, barContent.mediaIdealCenteredSpan)
                : Math.min(340, barContent.mediaAvailSpan)
            x: Math.max(
                barContent.mediaMinLeft,
                Math.min(barContent.mediaMaxRight - width, Math.round((barContent.width - width) / 2))
            )
            active: root.activeDrawer === "media"
            onClicked: {
                root.closeContextMenus();
                root.toggleDrawerRequested("media");
            }
        }

        // ---------------------------------------------------------------------
        // Right Zone: Tray | Telemetry | Control Center | Bell | Clock | Power
        // ---------------------------------------------------------------------
        RowLayout {
            id: rightZone
            anchors.right: parent.right
            anchors.rightMargin: 10
            anchors.verticalCenter: parent.verticalCenter
            spacing: 6

            SystemTrayStrip {
                id: trayStrip
                Layout.alignment: Qt.AlignVCenter
                onMenuOpening: windowsStrip.closeMenu()
            }

            BarDivider {
                visible: trayStrip.hasItems
            }

            // Flat JetBrains Mono Telemetry Readout (no box border)
            Row {
                Layout.alignment: Qt.AlignVCenter
                leftPadding: 4
                rightPadding: 4
                spacing: 10

                Row {
                    spacing: 4
                    Text {
                        text: "CPU"
                        color: Theme.textMuted
                        font.family: Theme.fontMono
                        font.pixelSize: 10
                        anchors.baseline: cpuVal.baseline
                    }
                    Text {
                        id: cpuVal
                        text: SystemMetrics.cpuPercent + "%"
                        color: SystemMetrics.cpuPercent >= 85 ? Theme.warning : Theme.textSecondary
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                    }
                }

                Row {
                    spacing: 4
                    Text {
                        text: "MEM"
                        color: Theme.textMuted
                        font.family: Theme.fontMono
                        font.pixelSize: 10
                        anchors.baseline: memVal.baseline
                    }
                    Text {
                        id: memVal
                        text: SystemMetrics.memPercent + "%"
                        color: SystemMetrics.memPercent >= 85 ? Theme.warning : Theme.textSecondary
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                    }
                }

                Row {
                    visible: SystemMetrics.gpuAvailable
                    spacing: 4
                    Text {
                        text: "GPU"
                        color: Theme.textMuted
                        font.family: Theme.fontMono
                        font.pixelSize: 10
                        anchors.baseline: gpuVal.baseline
                    }
                    Text {
                        id: gpuVal
                        text: SystemMetrics.gpuTemp + "\u00B0"
                        color: SystemMetrics.gpuTemp >= 82
                            ? Theme.danger
                            : (SystemMetrics.gpuTemp >= 72 ? Theme.warning : Theme.textSecondary)
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                    }
                }

                Text {
                    visible: GwmIpc.dp1DirectScanout
                    anchors.verticalCenter: parent.verticalCenter
                    text: "DS"
                    color: Theme.accent
                    font.family: Theme.fontMono
                    font.pixelSize: 10
                    font.weight: Font.DemiBold
                }

                Text {
                    visible: GwmIpc.dp1VrrActive
                    anchors.verticalCenter: parent.verticalCenter
                    text: "VRR"
                    color: Theme.accent
                    font.family: Theme.fontMono
                    font.pixelSize: 10
                    font.weight: Font.DemiBold
                }
            }

            BarDivider {}

            // Control Center Trigger (Volume + Network SVGs)
            Rectangle {
                id: ccBtn
                readonly property bool isActive: root.activeDrawer === "control_center"

                Layout.alignment: Qt.AlignVCenter
                implicitHeight: 26
                implicitWidth: ccRow.implicitWidth + 14
                radius: Theme.radiusXs
                color: isActive
                    ? (ccMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                    : (ccMouse.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Row {
                    id: ccRow
                    anchors.centerIn: parent
                    spacing: 7

                    Row {
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 4

                        Image {
                            anchors.verticalCenter: parent.verticalCenter
                            source: Theme.svgIcon(
                                AudioService.volumeIconName,
                                ccBtn.isActive
                                    ? Theme.accent
                                    : (AudioService.muted ? Theme.textMuted : Theme.textPrimary)
                            )
                            width: 14
                            height: 14
                            sourceSize: Qt.size(28, 28)
                            smooth: true
                        }

                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            text: AudioService.muted ? "0%" : (AudioService.volumePercent + "%")
                            color: ccBtn.isActive
                                ? Theme.accent
                                : (AudioService.muted ? Theme.textMuted : Theme.textSecondary)
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeXs
                        }
                    }

                    Image {
                        anchors.verticalCenter: parent.verticalCenter
                        source: Theme.svgIcon(
                            NetworkService.networkIconName,
                            ccBtn.isActive
                                ? Theme.accent
                                : (NetworkService.connected ? Theme.textPrimary : Theme.textMuted)
                        )
                        width: 14
                        height: 14
                        sourceSize: Qt.size(28, 28)
                        smooth: true
                    }
                }

                MouseArea {
                    id: ccMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    acceptedButtons: Qt.LeftButton | Qt.MiddleButton
                    cursorShape: Qt.PointingHandCursor

                    onClicked: mouse => {
                        root.closeContextMenus();
                        if (mouse.button === Qt.MiddleButton) {
                            AudioService.toggleMute();
                        } else {
                            root.toggleDrawerRequested("control_center");
                        }
                    }

                    onWheel: wheel => {
                        AudioService.adjustVolume(wheel.angleDelta.y > 0 ? 0.05 : -0.05);
                    }
                }
            }

            // Notification Bell Trigger -> NotificationDrawer
            Rectangle {
                id: bellBtn
                readonly property bool isActive: root.activeDrawer === "notifications"
                readonly property bool hasUnread: !NotificationService.dnd && NotificationService.unreadCount > 0

                Layout.alignment: Qt.AlignVCenter
                implicitHeight: 26
                implicitWidth: 28
                radius: Theme.radiusXs
                color: isActive
                    ? (bellMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                    : (bellMouse.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Item {
                    anchors.centerIn: parent
                    width: 16
                    height: 16

                    Image {
                        anchors.centerIn: parent
                        source: Theme.svgIcon(
                            NotificationService.dnd ? "bell-off" : "bell",
                            bellBtn.isActive
                                ? Theme.accent
                                : (NotificationService.dnd ? Theme.warning : Theme.textPrimary)
                        )
                        width: 14
                        height: 14
                        sourceSize: Qt.size(28, 28)
                        smooth: true
                    }

                    Rectangle {
                        visible: bellBtn.hasUnread
                        anchors.top: parent.top
                        anchors.right: parent.right
                        width: 5
                        height: 5
                        radius: 3
                        color: Theme.accent
                    }
                }

                MouseArea {
                    id: bellMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    acceptedButtons: Qt.LeftButton | Qt.RightButton
                    cursorShape: Qt.PointingHandCursor

                    onClicked: mouse => {
                        root.closeContextMenus();
                        if (mouse.button === Qt.RightButton) {
                            NotificationService.toggleDnd();
                        } else {
                            root.toggleDrawerRequested("notifications");
                        }
                    }
                }
            }

            BarDivider {}

            // Clock Trigger -> CalendarDrawer
            Rectangle {
                id: clockBtn
                readonly property bool isActive: root.activeDrawer === "calendar"

                Layout.alignment: Qt.AlignVCenter
                implicitHeight: 26
                implicitWidth: clockText.implicitWidth + 14
                radius: Theme.radiusXs
                color: isActive
                    ? (clockMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                    : (clockMouse.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Text {
                    id: clockText
                    anchors.centerIn: parent
                    text: Qt.formatDateTime(root.clockNow, "ddd MMM d  HH:mm")
                    color: clockBtn.isActive ? Theme.accent : Theme.textPrimary
                    font.family: Theme.fontMono
                    font.pixelSize: Theme.fontSizeSm
                    font.weight: Font.Medium
                }

                MouseArea {
                    id: clockMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: {
                        root.closeContextMenus();
                        root.toggleDrawerRequested("calendar");
                    }
                }
            }

            // Power Icon Trigger -> PowerMenu
            Rectangle {
                id: powerBtn
                Layout.alignment: Qt.AlignVCenter
                implicitHeight: 26
                implicitWidth: 28
                radius: Theme.radiusXs
                color: powerMouse.containsMouse ? Theme.dangerSoftOpaque : Theme.bgSurface

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Image {
                    anchors.centerIn: parent
                    source: Theme.svgIcon(
                        "power",
                        powerMouse.containsMouse ? Theme.danger : Theme.textSecondary
                    )
                    width: 14
                    height: 14
                    sourceSize: Qt.size(28, 28)
                    smooth: true
                }

                MouseArea {
                    id: powerMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: {
                        root.closeContextMenus();
                        root.togglePowerMenuRequested();
                    }
                }
            }
        }

        // Whisper-quiet 1px bottom hairline
        Rectangle {
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            height: Theme.borderWidth
            color: Theme.borderSubtle
        }
    }

    component BarDivider: Rectangle {
        Layout.alignment: Qt.AlignVCenter
        implicitWidth: 1
        implicitHeight: 14
        color: Theme.divider
    }
}
