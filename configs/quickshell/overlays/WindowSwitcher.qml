import Quickshell
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    visible: GwmIpc.switcherActive && GwmIpc.switcherWindows.length > 0
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    // Compositor owns Alt-release and navigation keys — zero focus-steal race.
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:window-switcher"
    exclusionMode: ExclusionMode.Ignore

    readonly property var windowsModel: GwmIpc.switcherWindows || []
    readonly property int windowCount: windowsModel.length
    readonly property int columnsCount: Math.min(8, Math.max(1, windowCount))

    readonly property var selectedWindow: {
        if (windowCount <= 0)
            return null;
        const idx = Math.max(0, Math.min(windowCount - 1, GwmIpc.switcherSelectedIndex));
        return windowsModel[idx] || null;
    }

    readonly property string selectedLabel: {
        const win = selectedWindow;
        if (!win)
            return "";
        const appName = Theme.resolveAppName(win.app_id, win.title);
        const title = (win.title || "").trim();
        if (title.length === 0 || title.toLowerCase() === appName.toLowerCase())
            return appName;
        return appName + " — " + title;
    }

    function appInitial(appId, title) {
        const name = Theme.resolveAppName(appId, title);
        return name && name.length > 0 ? name.charAt(0).toUpperCase() : "?";
    }

    // Quiet backdrop — click outside cancels switcher cleanly.
    Rectangle {
        anchors.fill: parent
        color: Qt.rgba(0.0, 0.0, 0.0, 0.32)

        MouseArea {
            anchors.fill: parent
            onClicked: GwmIpc.switcherCancel()
        }
    }

    // Compact Floating Obsidian Switcher Surface
    Rectangle {
        id: container
        anchors.centerIn: parent
        width: Math.min(parent.width - 64, Math.max(220, iconGrid.implicitWidth + 28))
        height: contentCol.implicitHeight + 26
        radius: Theme.radiusXl
        color: Theme.bgSurface
        border.width: Theme.borderWidth
        border.color: Theme.borderDefault

        MouseArea {
            anchors.fill: parent
        }

        ColumnLayout {
            id: contentCol
            anchors {
                fill: parent
                leftMargin: 14
                rightMargin: 14
                topMargin: 14
                bottomMargin: 12
            }
            spacing: 10

            Grid {
                id: iconGrid
                Layout.alignment: Qt.AlignHCenter
                columns: root.columnsCount
                columnSpacing: 8
                rowSpacing: 8

                Repeater {
                    model: root.windowsModel

                    delegate: Rectangle {
                        id: tile

                        required property var modelData
                        required property int index

                        readonly property bool isSelected: index === GwmIpc.switcherSelectedIndex
                        readonly property bool isHovered: tileMouse.containsMouse
                        readonly property string resolvedIcon: Theme.resolveAppIcon(modelData.app_id, "")
                        readonly property bool isSecondaryOutput: !GwmIpc.isPrimaryOutputName(modelData.output_connector)

                        width: 84
                        height: 84
                        radius: Theme.radiusLg
                        color: isSelected
                            ? Theme.accentSoft
                            : (isHovered ? Theme.bgHover : "transparent")
                        border.width: isSelected ? 2 : 0
                        border.color: isSelected ? Theme.accent : "transparent"
                        scale: isSelected ? 1.03 : 1.0

                        Behavior on color {
                            ColorAnimation {
                                duration: Theme.animSwitcher
                                easing.type: Easing.OutCubic
                            }
                        }
                        Behavior on border.color {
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

                        Item {
                            anchors.centerIn: parent
                            width: 48
                            height: 48

                            IconImage {
                                id: appIcon
                                anchors.fill: parent
                                implicitSize: 48
                                mipmap: true
                                source: tile.resolvedIcon
                                visible: tile.resolvedIcon.length > 0 && status === Image.Ready
                            }

                            Rectangle {
                                anchors.fill: parent
                                radius: Theme.radiusMd
                                visible: !appIcon.visible
                                color: tile.isSelected ? Theme.bgElevated : Theme.bgInteractive

                                Text {
                                    anchors.centerIn: parent
                                    text: root.appInitial(tile.modelData.app_id, tile.modelData.title)
                                    font.family: Theme.fontDisplay
                                    font.pixelSize: 20
                                    font.weight: Font.DemiBold
                                    color: tile.isSelected ? Theme.accent : Theme.textPrimary
                                }
                            }
                        }

                        // Whisper-quiet indicator dot only when window is on secondary monitor
                        Rectangle {
                            visible: tile.isSecondaryOutput
                            anchors {
                                horizontalCenter: parent.horizontalCenter
                                bottom: parent.bottom
                                bottomMargin: 6
                            }
                            width: 5
                            height: 5
                            radius: Theme.radiusPill
                            color: tile.isSelected
                                ? Theme.accent
                                : Theme.withAlpha(Theme.textSecondary, 0.55)
                        }

                        MouseArea {
                            id: tileMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            acceptedButtons: Qt.LeftButton | Qt.MiddleButton
                            cursorShape: Qt.PointingHandCursor

                            onClicked: mouse => {
                                if (mouse.button === Qt.MiddleButton) {
                                    GwmIpc.closeWindow(tile.modelData.id);
                                } else {
                                    GwmIpc.switcherSelect(tile.modelData.id);
                                }
                            }
                        }
                    }
                }
            }

            // Single centered title of the selected window
            Text {
                Layout.fillWidth: true
                Layout.leftMargin: 6
                Layout.rightMargin: 6
                horizontalAlignment: Text.AlignHCenter
                text: root.selectedLabel
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeMd
                font.weight: Font.Medium
                color: Theme.textPrimary
                elide: Text.ElideRight
                maximumLineCount: 1
            }
        }
    }
}
