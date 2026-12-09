import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    property bool open: false
    signal closeRequested()

    visible: root.open
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:power-menu"
    exclusionMode: ExclusionMode.Ignore

    property int selectedIndex: 0
    property string pendingConfirmId: ""

    readonly property var actions: [
        {
            id: "lock",
            label: "Lock",
            svgIcon: "lock",
            danger: false
        },
        {
            id: "display_off",
            label: "Display Off",
            svgIcon: "monitor",
            danger: false
        },
        {
            id: "suspend",
            label: "Suspend",
            svgIcon: "suspend",
            danger: false
        },
        {
            id: "reboot",
            label: "Reboot",
            svgIcon: "reboot",
            danger: true
        },
        {
            id: "poweroff",
            label: "Power Off",
            svgIcon: "power",
            danger: true
        },
        {
            id: "reload",
            label: "Reload",
            svgIcon: "reload",
            danger: false
        },
        {
            id: "quit",
            label: "Quit",
            svgIcon: "logout",
            danger: true
        }
    ]

    readonly property var pendingConfirmAction: {
        const idx = actionIndexById(pendingConfirmId);
        return idx >= 0 ? actions[idx] : null;
    }

    function actionIndexById(actionId) {
        if (!actionId || actionId.length === 0)
            return -1;
        for (let i = 0; i < actions.length; i++) {
            if (actions[i].id === actionId)
                return i;
        }
        return -1;
    }

    function clearConfirmation() {
        pendingConfirmId = "";
    }

    function executeAction(actionId) {
        clearConfirmation();
        root.closeRequested();
        switch (actionId) {
        case "lock":
            // Strictly manual-only screen lock via compositor IPC.
            GwmIpc.lockScreen();
            break;
        case "display_off":
            // Omit target (Option<MonitorTarget>::None) to sleep all displays cleanly.
            GwmIpc.dpmsSleep("");
            break;
        case "suspend":
            Quickshell.execDetached(["systemctl", "suspend"]);
            break;
        case "reboot":
            Quickshell.execDetached(["systemctl", "reboot"]);
            break;
        case "poweroff":
            Quickshell.execDetached(["systemctl", "poweroff"]);
            break;
        case "reload":
            GwmIpc.reloadConfig();
            break;
        case "quit":
            GwmIpc.quitCompositor();
            break;
        default:
            break;
        }
    }

    function triggerAction(actionId) {
        const idx = actionIndexById(actionId);
        if (idx < 0)
            return;
        const action = actions[idx];
        if (action.danger) {
            if (pendingConfirmId !== actionId) {
                selectedIndex = idx;
                pendingConfirmId = actionId;
                return;
            }
        }
        executeAction(actionId);
    }

    function moveSelection(delta) {
        const count = actions.length;
        selectedIndex = (selectedIndex + delta + count) % count;
        clearConfirmation();
    }

    onOpenChanged: {
        clearConfirmation();
        if (open) {
            selectedIndex = 0;
            focusTimer.restart();
        }
    }

    Timer {
        id: focusTimer
        interval: 10
        repeat: false
        onTriggered: {
            if (root.open) {
                keyHandler.forceActiveFocus();
            }
        }
    }

    // Backdrop Scrim — click outside to dismiss
    Rectangle {
        anchors.fill: parent
        color: Theme.bgScrim

        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }
    }

    FocusScope {
        id: keyHandler
        anchors.fill: parent
        focus: root.open

        Keys.onPressed: event => {
            if (event.key === Qt.Key_Escape) {
                if (root.pendingConfirmId.length > 0) {
                    root.clearConfirmation();
                } else {
                    root.closeRequested();
                }
                event.accepted = true;
            } else if (event.key === Qt.Key_Left || event.key === Qt.Key_Backtab) {
                root.moveSelection(-1);
                event.accepted = true;
            } else if (event.key === Qt.Key_Right || event.key === Qt.Key_Tab) {
                root.moveSelection(1);
                event.accepted = true;
            } else if (event.key === Qt.Key_Return || event.key === Qt.Key_Enter || event.key === Qt.Key_Space) {
                if (root.selectedIndex >= 0 && root.selectedIndex < root.actions.length) {
                    root.triggerAction(root.actions[root.selectedIndex].id);
                }
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_K) {
                root.triggerAction("lock");
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_D) {
                root.triggerAction("display_off");
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_S) {
                root.triggerAction("suspend");
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_R) {
                root.triggerAction("reboot");
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_P) {
                root.triggerAction("poweroff");
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_L) {
                root.triggerAction("reload");
                event.accepted = true;
            } else if (event.modifiers === Qt.NoModifier && event.key === Qt.Key_Q) {
                root.triggerAction("quit");
                event.accepted = true;
            }
        }

        // Sleek Floating Minimal Row of 6 Squircle Icon Buttons
        Rectangle {
            id: container
            anchors.centerIn: parent
            width: containerCol.implicitWidth + Theme.spacingMd * 2
            height: containerCol.implicitHeight + Theme.spacingMd * 2
            radius: Theme.radiusXl
            color: Theme.bgElevated
            border.width: Theme.borderWidth
            border.color: root.pendingConfirmAction !== null
                ? Theme.withAlpha(Theme.danger, 0.45)
                : Theme.borderDefault

            MouseArea {
                anchors.fill: parent
            }

            Column {
                id: containerCol
                anchors.centerIn: parent
                spacing: 10

                Row {
                    id: tileRow
                    spacing: Theme.spacingSm

                    Repeater {
                        model: root.actions

                        delegate: Rectangle {
                            id: tile

                            required property var modelData
                            required property int index

                            readonly property bool isSelected: index === root.selectedIndex
                            readonly property bool isHovered: tileMouse.containsMouse
                            readonly property bool isPressed: tileMouse.containsPress
                            readonly property bool isActive: isSelected || isHovered
                            readonly property bool isConfirming: root.pendingConfirmId === modelData.id
                            readonly property color activeTone: modelData.danger ? Theme.danger : Theme.accent
                            readonly property color activeFill: modelData.danger ? Theme.dangerSoft : Theme.accentSoft
                            readonly property color activeHoverFill: modelData.danger ? Theme.dangerSoftHover : Theme.accentSoftHover
                            readonly property color activePressedFill: modelData.danger ? Theme.dangerSoftPressed : Theme.accentSoftPressed

                            width: 92
                            height: 86
                            radius: Theme.radiusMd
                            color: isConfirming
                                ? (isPressed ? Theme.dangerSoftPressed : Theme.dangerSoftHover)
                                : (isPressed
                                    ? activePressedFill
                                    : (isHovered ? activeHoverFill : (isSelected ? activeFill : "transparent")))
                            border.width: (isConfirming || isSelected) ? 1 : 0
                            border.color: isConfirming
                                ? Theme.danger
                                : (isSelected
                                    ? (modelData.danger ? Theme.withAlpha(Theme.danger, 0.45) : Theme.accentMuted)
                                    : "transparent")
                            scale: isPressed ? 0.98 : (isSelected ? 1.02 : 1.0)

                            Behavior on color {
                                ColorAnimation {
                                    duration: Theme.animSwitcher
                                    easing.type: Easing.OutCubic
                                }
                            }
                            Behavior on scale {
                                NumberAnimation {
                                    duration: Theme.animSwitcher
                                    easing.type: Easing.OutCubic
                                }
                            }

                            ColumnLayout {
                                anchors.centerIn: parent
                                spacing: 10

                                Image {
                                    Layout.alignment: Qt.AlignHCenter
                                    Layout.preferredWidth: 24
                                    Layout.preferredHeight: 24
                                    source: Theme.svgIcon(
                                        tile.modelData.svgIcon,
                                        (tile.isConfirming || tile.isActive) ? tile.activeTone : Theme.textSecondary,
                                        1.8
                                    )
                                    sourceSize: Qt.size(48, 48)
                                    smooth: true
                                }

                                Text {
                                    Layout.alignment: Qt.AlignHCenter
                                    text: tile.modelData.label
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeSm
                                    font.weight: (tile.isConfirming || tile.isActive) ? Font.Medium : Font.Normal
                                    color: tile.isConfirming
                                        ? Theme.danger
                                        : (tile.isActive ? Theme.textPrimary : Theme.textSecondary)
                                }
                            }

                            MouseArea {
                                id: tileMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onEntered: {
                                    if (root.selectedIndex !== tile.index) {
                                        root.selectedIndex = tile.index;
                                        root.clearConfirmation();
                                    }
                                }
                                onClicked: root.triggerAction(tile.modelData.id)
                            }
                        }
                    }
                }

                Rectangle {
                    id: confirmFooter
                    visible: root.pendingConfirmAction !== null
                    width: tileRow.implicitWidth
                    height: visible ? 34 : 0
                    radius: Theme.radiusMd
                    color: Theme.dangerSoft
                    border.width: Theme.borderWidth
                    border.color: Theme.withAlpha(Theme.danger, 0.4)

                    RowLayout {
                        anchors {
                            fill: parent
                            leftMargin: Theme.spacingMd
                            rightMargin: Theme.spacingMd
                        }
                        spacing: Theme.spacingSm

                        Text {
                            Layout.fillWidth: true
                            text: root.pendingConfirmAction
                                ? ("Confirm " + root.pendingConfirmAction.label + " — Enter or click again")
                                : ""
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: Font.Medium
                            color: Theme.danger
                            elide: Text.ElideRight
                        }

                        Text {
                            text: "Esc to cancel"
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            color: Theme.textSecondary
                        }
                    }
                }
            }
        }
    }
}
