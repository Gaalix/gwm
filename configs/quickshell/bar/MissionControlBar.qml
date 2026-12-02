import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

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

    // Fixed mono TextMetrics so right-zone numeric/date readouts never shift the bar sideways
    TextMetrics {
        id: monoPctMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeXs
        text: "100%"
    }

    TextMetrics {
        id: monoVolMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeXs
        text: "Muted"
    }

    TextMetrics {
        id: monoTempMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeXs
        text: "100\u00B0C"
    }

    TextMetrics {
        id: dsBadgeMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeXs
        font.weight: Font.DemiBold
        text: "DS"
    }

    TextMetrics {
        id: vrrBadgeMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeXs
        font.weight: Font.DemiBold
        text: "VRR"
    }

    TextMetrics {
        id: clockMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeSm
        font.weight: Font.Medium
        text: "Wed Nov 30  23:59"
    }

    readonly property int pctSlotWidth: Math.ceil(Math.max(monoPctMetrics.width, monoPctMetrics.advanceWidth))
    readonly property int volSlotWidth: Math.max(pctSlotWidth, Math.ceil(Math.max(monoVolMetrics.width, monoVolMetrics.advanceWidth)))
    readonly property int tempSlotWidth: Math.ceil(Math.max(monoTempMetrics.width, monoTempMetrics.advanceWidth))
    readonly property int dsSlotWidth: Math.ceil(Math.max(dsBadgeMetrics.width, dsBadgeMetrics.advanceWidth))
    readonly property int vrrSlotWidth: Math.ceil(Math.max(vrrBadgeMetrics.width, vrrBadgeMetrics.advanceWidth))
    readonly property int clockSlotWidth: Math.ceil(Math.max(clockMetrics.width, clockMetrics.advanceWidth))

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
            anchors.leftMargin: Theme.spacingSm
            anchors.right: mediaPill.visible ? mediaPill.left : rightZone.left
            anchors.rightMargin: Theme.spacingMd
            anchors.verticalCenter: parent.verticalCenter
            onMenuOpening: trayStrip.closeMenu()
        }

        // ---------------------------------------------------------------------
        // Center Zone: Spotify / MPRIS Media Trigger -> MediaDrawer
        // (Stays dead-center when room permits; clamps cleanly left of rightZone on narrow widths)
        // ---------------------------------------------------------------------
        MediaPill {
            id: mediaPill
            visible: MediaService.hasPlayer && barContent.mediaAvailSpan >= 72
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

            // Compact live dictation indicator (zero footprint when idle)
            Rectangle {
                id: dictationBadge
                visible: DictationService.active
                Layout.alignment: Qt.AlignVCenter
                implicitHeight: 26
                implicitWidth: dictationBadgeRow.implicitWidth + 14
                radius: Theme.radiusXs

                readonly property bool isRecording: DictationService.recording
                readonly property color tone: isRecording ? Theme.danger : Theme.accent

                color: isRecording
                    ? (dictationMouse.containsPress
                        ? Theme.dangerSoftPressed
                        : (dictationMouse.containsMouse ? Theme.dangerSoftHover : Theme.dangerSoftOpaque))
                    : (dictationMouse.containsPress
                        ? Theme.accentSoftPressed
                        : (dictationMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))

                border.width: Theme.borderWidth
                border.color: Theme.withAlpha(tone, 0.45)

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Behavior on border.color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Row {
                    id: dictationBadgeRow
                    anchors.centerIn: parent
                    spacing: 5

                    Rectangle {
                        id: barDictationDot
                        anchors.verticalCenter: parent.verticalCenter
                        width: 6
                        height: 6
                        radius: 3
                        color: dictationBadge.tone
                        opacity: 1.0

                        SequentialAnimation {
                            running: DictationService.active
                            loops: Animation.Infinite

                            onStopped: barDictationDot.opacity = 1.0

                            NumberAnimation {
                                target: barDictationDot
                                property: "opacity"
                                from: 1.0
                                to: 0.35
                                duration: 550
                                easing.type: Easing.InOutSine
                            }

                            NumberAnimation {
                                target: barDictationDot
                                property: "opacity"
                                from: 0.35
                                to: 1.0
                                duration: 550
                                easing.type: Easing.InOutSine
                            }
                        }
                    }

                    Image {
                        visible: dictationBadge.isRecording
                        anchors.verticalCenter: parent.verticalCenter
                        source: Theme.svgIcon("mic", Theme.danger)
                        width: 12
                        height: 12
                        sourceSize: Qt.size(24, 24)
                        smooth: true
                    }

                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        text: dictationBadge.isRecording ? "REC" : "TRANSCRIBING"
                        color: dictationBadge.tone
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                        font.weight: Font.DemiBold
                    }
                }

                MouseArea {
                    id: dictationMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    acceptedButtons: Qt.LeftButton | Qt.RightButton
                    cursorShape: Qt.PointingHandCursor

                    onClicked: mouse => {
                        root.closeContextMenus();
                        if (mouse.button === Qt.RightButton) {
                            DictationService.cancelDictation();
                        } else {
                            DictationService.toggleDictation();
                        }
                    }
                }
            }

            SystemTrayStrip {
                id: trayStrip
                Layout.alignment: Qt.AlignVCenter
                onMenuOpening: windowsStrip.closeMenu()
            }

            BarDivider {
                visible: trayStrip.hasItems || dictationBadge.visible
            }

            // Flat JetBrains Mono Telemetry Readout (no box border)
            Row {
                Layout.alignment: Qt.AlignVCenter
                leftPadding: Theme.spacingXs
                rightPadding: Theme.spacingXs
                spacing: 10

                Row {
                    spacing: Theme.spacingXs
                    Text {
                        text: "CPU"
                        color: Theme.textMuted
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                        anchors.baseline: cpuVal.baseline
                    }
                    Text {
                        id: cpuVal
                        width: Math.max(root.pctSlotWidth, Math.ceil(implicitWidth))
                        horizontalAlignment: Text.AlignRight
                        text: SystemMetrics.cpuPercent + "%"
                        color: SystemMetrics.cpuPercent >= 85 ? Theme.warning : Theme.textSecondary
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                    }
                }

                Row {
                    spacing: Theme.spacingXs
                    Text {
                        text: "MEM"
                        color: Theme.textMuted
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                        anchors.baseline: memVal.baseline
                    }
                    Text {
                        id: memVal
                        width: Math.max(root.pctSlotWidth, Math.ceil(implicitWidth))
                        horizontalAlignment: Text.AlignRight
                        text: SystemMetrics.memPercent + "%"
                        color: SystemMetrics.memPercent >= 85 ? Theme.warning : Theme.textSecondary
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                    }
                }

                Row {
                    visible: SystemMetrics.gpuAvailable
                    spacing: Theme.spacingXs
                    Text {
                        text: "GPU"
                        color: Theme.textMuted
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                        anchors.baseline: gpuVal.baseline
                    }
                    Text {
                        id: gpuVal
                        width: Math.max(root.tempSlotWidth, Math.ceil(implicitWidth))
                        horizontalAlignment: Text.AlignRight
                        text: SystemMetrics.gpuTemp + "\u00B0C"
                        color: SystemMetrics.gpuTemp >= 82
                            ? Theme.danger
                            : (SystemMetrics.gpuTemp >= 72 ? Theme.warning : Theme.textSecondary)
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                    }
                }

                Row {
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 5

                    Text {
                        width: root.dsSlotWidth
                        horizontalAlignment: Text.AlignHCenter
                        text: "DS"
                        color: GwmIpc.dp1DirectScanout ? Theme.accent : Theme.textMuted
                        opacity: GwmIpc.dp1DirectScanout ? 1.0 : 0.25
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                        font.weight: Font.DemiBold

                        Behavior on opacity {
                            NumberAnimation { duration: Theme.animFast }
                        }
                    }

                    Text {
                        width: root.vrrSlotWidth
                        horizontalAlignment: Text.AlignHCenter
                        text: "VRR"
                        color: GwmIpc.dp1VrrActive ? Theme.accent : Theme.textMuted
                        opacity: GwmIpc.dp1VrrActive ? 1.0 : 0.25
                        font.family: Theme.fontMono
                        font.pixelSize: Theme.fontSizeXs
                        font.weight: Font.DemiBold

                        Behavior on opacity {
                            NumberAnimation { duration: Theme.animFast }
                        }
                    }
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
                    ? (ccMouse.containsPress
                        ? Theme.accentSoftPressed
                        : (ccMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
                    : (ccMouse.containsPress
                        ? Theme.bgPressed
                        : (ccMouse.containsMouse ? Theme.bgSurfaceHover : "transparent"))

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Row {
                    id: ccRow
                    anchors.centerIn: parent
                    spacing: 7

                    Row {
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: Theme.spacingXs

                        Image {
                            anchors.verticalCenter: parent.verticalCenter
                            source: Theme.svgIcon(
                                AudioService.muted ? "volume-mute" : AudioService.volumeIconName,
                                ccBtn.isActive
                                    ? Theme.accent
                                    : (AudioService.muted ? Theme.danger : Theme.textPrimary)
                            )
                            width: 14
                            height: 14
                            sourceSize: Qt.size(28, 28)
                            smooth: true
                        }

                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.max(root.volSlotWidth, Math.ceil(implicitWidth))
                            horizontalAlignment: Text.AlignRight
                            text: AudioService.muted ? "Muted" : (AudioService.volumePercent + "%")
                            color: ccBtn.isActive
                                ? Theme.accent
                                : (AudioService.muted ? Theme.danger : Theme.textSecondary)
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
            IconButton {
                id: bellBtn
                readonly property bool isActive: root.activeDrawer === "notifications"
                readonly property bool hasUnread: !NotificationService.dnd && NotificationService.unreadCount > 0

                Layout.alignment: Qt.AlignVCenter
                implicitWidth: 28
                size: 26
                iconSize: 14
                iconName: NotificationService.dnd ? "bell-off" : "bell"
                active: isActive
                warning: !isActive && NotificationService.dnd
                elevated: false
                acceptedButtons: Qt.LeftButton | Qt.RightButton

                onClicked: {
                    root.closeContextMenus();
                    root.toggleDrawerRequested("notifications");
                }

                onRightClicked: {
                    root.closeContextMenus();
                    NotificationService.toggleDnd();
                }

                Rectangle {
                    visible: bellBtn.hasUnread
                    anchors.top: parent.top
                    anchors.topMargin: 5
                    anchors.right: parent.right
                    anchors.rightMargin: 6
                    width: 5
                    height: 5
                    radius: 3
                    color: Theme.accent
                }
            }

            BarDivider {}

            // Clock Trigger -> CalendarDrawer
            Rectangle {
                id: clockBtn
                readonly property bool isActive: root.activeDrawer === "calendar"

                Layout.alignment: Qt.AlignVCenter
                implicitHeight: 26
                implicitWidth: Math.max(root.clockSlotWidth, Math.ceil(clockText.implicitWidth)) + 14
                radius: Theme.radiusXs
                color: isActive
                    ? (clockMouse.containsPress
                        ? Theme.accentSoftPressed
                        : (clockMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
                    : (clockMouse.containsPress
                        ? Theme.bgPressed
                        : (clockMouse.containsMouse ? Theme.bgSurfaceHover : "transparent"))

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
            IconButton {
                id: powerBtn
                Layout.alignment: Qt.AlignVCenter
                implicitWidth: 28
                size: 26
                iconSize: 14
                iconName: "power"
                hoverDanger: true
                elevated: false

                onClicked: {
                    root.closeContextMenus();
                    root.togglePowerMenuRequested();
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
