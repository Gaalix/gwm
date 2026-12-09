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
    property var targetWindowId: null
    property int menuX: 0
    property int menuY: 0

    signal closeRequested()

    readonly property var targetWindow: {
        if (targetWindowId === null || targetWindowId === undefined)
            return null;
        for (let i = 0; i < GwmIpc.windows.length; i++) {
            const w = GwmIpc.windows[i];
            if (w && w.id === targetWindowId)
                return w;
        }
        return null;
    }

    readonly property bool isMaximized: targetWindow !== null && GwmIpc.isMaximizedWindow(targetWindow)
    readonly property bool isMinimized: targetWindow !== null && !!targetWindow.minimized
    readonly property bool onPrimary: targetWindow !== null && GwmIpc.isPrimaryOutputName(targetWindow.output_connector || "")
    readonly property string otherMonitorLabel: onPrimary ? "HDMI-A-1" : "DP-1"

    visible: root.open && root.targetWindow !== null
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.visible ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:window-menu"
    exclusionMode: ExclusionMode.Ignore

    onTargetWindowChanged: {
        if (root.open && root.targetWindow === null) {
            root.closeRequested();
        }
    }

    onVisibleChanged: {
        if (visible) {
            focusTimer.restart();
        }
    }

    Timer {
        id: focusTimer
        interval: 10
        repeat: false
        onTriggered: {
            if (root.visible) {
                keyHandler.forceActiveFocus();
            }
        }
    }

    FocusScope {
        id: keyHandler
        anchors.fill: parent
        focus: root.visible

        Keys.onEscapePressed: root.closeRequested()

        // Click anywhere outside the menu card to dismiss immediately.
        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
            onPressed: root.closeRequested()
        }

        Rectangle {
            id: menuCard

            readonly property int pad: 8
            readonly property int cardW: 220
            readonly property int cardH: Math.ceil(menuCol.implicitHeight) + 12

            x: Math.max(pad, Math.min(root.menuX, Math.max(pad, root.width - cardW - pad)))
            y: Math.max(pad, Math.min(root.menuY, Math.max(pad, root.height - cardH - pad)))
            width: cardW
            height: cardH
            radius: Theme.radiusMd
            color: Theme.bgElevated
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            // Absorb clicks inside the menu card so they never reach the backdrop dismiss area.
            MouseArea {
                anchors.fill: parent
                acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
            }

            ColumnLayout {
                id: menuCol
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
                        text: root.targetWindow
                            ? Theme.resolveAppName(root.targetWindow.app_id || "", root.targetWindow.title || "Window")
                            : "Window"
                        color: Theme.textPrimary
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeXs
                        font.weight: Font.DemiBold
                        elide: Text.ElideRight
                    }

                    Text {
                        text: root.targetWindow ? (root.targetWindow.output_connector || "") : ""
                        color: root.onPrimary ? Theme.accent : Theme.textMuted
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
                    iconName: "chevron-down"
                    iconSize: 13
                    label: root.isMinimized ? "Restore" : "Minimize"
                    elevated: true
                    onClicked: {
                        if (root.targetWindow) {
                            const id = root.targetWindow.id;
                            if (root.isMinimized) {
                                GwmIpc.focusWindow(id);
                            } else {
                                GwmIpc.minimizeWindow(id);
                            }
                        }
                        root.closeRequested();
                    }
                }

                MenuRow {
                    Layout.fillWidth: true
                    implicitHeight: 28
                    iconName: "maximize"
                    iconSize: 13
                    label: root.isMaximized ? "Restore Size" : "Maximize"
                    elevated: true
                    onClicked: {
                        if (root.targetWindow) {
                            GwmIpc.toggleMaximizeWindow(root.targetWindow.id);
                        }
                        root.closeRequested();
                    }
                }

                MenuRow {
                    Layout.fillWidth: true
                    implicitHeight: 28
                    iconName: "layout-left"
                    iconSize: 13
                    label: "Snap Left Half"
                    elevated: true
                    onClicked: {
                        if (root.targetWindow) {
                            GwmIpc.snapWindow(root.targetWindow.id, "half_left");
                        }
                        root.closeRequested();
                    }
                }

                MenuRow {
                    Layout.fillWidth: true
                    implicitHeight: 28
                    iconName: "layout-right"
                    iconSize: 13
                    label: "Snap Right Half"
                    elevated: true
                    onClicked: {
                        if (root.targetWindow) {
                            GwmIpc.snapWindow(root.targetWindow.id, "half_right");
                        }
                        root.closeRequested();
                    }
                }

                MenuRow {
                    Layout.fillWidth: true
                    implicitHeight: 28
                    iconName: "monitor"
                    iconSize: 13
                    label: "Move to " + root.otherMonitorLabel
                    elevated: true
                    onClicked: {
                        if (root.targetWindow) {
                            GwmIpc.moveWindowToOutput(root.targetWindow.id, "other");
                        }
                        root.closeRequested();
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
                        if (root.targetWindow) {
                            GwmIpc.closeWindow(root.targetWindow.id);
                        }
                        root.closeRequested();
                    }
                }
            }
        }
    }
}
