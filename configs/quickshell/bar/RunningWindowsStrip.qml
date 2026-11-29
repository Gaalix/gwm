import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

Item {
    id: root

    property var contextWindow: null
    property var contextAnchor: null
    property bool contextOpen: false

    signal menuOpening()

    implicitHeight: 28
    implicitWidth: GwmIpc.windows.length > 0 ? Math.min(720, pillsRow.implicitWidth) : 0

    function closeMenu() {
        contextOpen = false;
        contextWindow = null;
        contextAnchor = null;
    }

    function openContextFor(winObj, anchorTarget) {
        if (!winObj)
            return;
        if (contextOpen && contextWindow && contextWindow.id === winObj.id) {
            closeMenu();
            return;
        }
        menuOpening();
        contextWindow = winObj;
        contextAnchor = anchorTarget;
        contextOpen = true;
    }

    function shortTitle(winObj) {
        if (!winObj)
            return "Window";
        const appName = Theme.resolveAppName(winObj.app_id || "", "");
        const title = (winObj.title || "").trim();
        if (title.length === 0)
            return appName || "Window";
        if (title.length <= 22)
            return title;
        return title.slice(0, 21) + "\u2026";
    }

    Flickable {
        id: stripFlick
        visible: GwmIpc.windows.length > 0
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
            spacing: 2

            Repeater {
                model: GwmIpc.windows

                delegate: Rectangle {
                    id: winPill
                    required property var modelData

                    readonly property bool isMinimized: !!modelData.minimized
                    readonly property bool isFocused: !isMinimized && (!!modelData.focused || (GwmIpc.focusedWindowId !== null && modelData.id === GwmIpc.focusedWindowId))
                    readonly property bool isPrimary: GwmIpc.isPrimaryOutputName(modelData.output_connector || "")
                    readonly property string iconSource: Theme.resolveAppIcon(modelData.app_id || "", "")
                    readonly property string displayLabel: root.shortTitle(modelData)
                    readonly property bool isContextTarget: root.contextOpen && root.contextWindow && root.contextWindow.id === modelData.id

                    height: 26
                    width: Math.min(168, Math.max(68, pillContent.implicitWidth + 16))
                    radius: Theme.radiusXs
                    opacity: isMinimized ? (pillMouse.containsMouse || isContextTarget ? 0.78 : 0.50) : 1.0
                    color: isFocused
                        ? (pillMouse.containsMouse || isContextTarget ? Theme.bgInteractiveHover : Theme.bgInteractive)
                        : (pillMouse.containsMouse || isContextTarget ? Theme.bgSurfaceHover : Theme.bgSurface)

                    Behavior on color {
                        ColorAnimation { duration: Theme.animFast }
                    }
                    Behavior on opacity {
                        NumberAnimation { duration: Theme.animFast }
                    }

                    RowLayout {
                        id: pillContent
                        anchors.fill: parent
                        anchors.leftMargin: 8
                        anchors.rightMargin: 8
                        spacing: 6

                        Item {
                            Layout.alignment: Qt.AlignVCenter
                            implicitWidth: 15
                            implicitHeight: 15

                            IconImage {
                                id: appIcon
                                anchors.fill: parent
                                implicitSize: 15
                                source: winPill.iconSource
                                mipmap: true
                                asynchronous: true
                                visible: winPill.iconSource.length > 0 && status === Image.Ready
                            }

                            Image {
                                visible: !appIcon.visible
                                anchors.centerIn: parent
                                source: Theme.svgIcon("window", winPill.isFocused ? Theme.textPrimary : Theme.textSecondary)
                                width: 14
                                height: 14
                                sourceSize: Qt.size(28, 28)
                                smooth: true
                            }
                        }

                        Text {
                            Layout.fillWidth: true
                            Layout.alignment: Qt.AlignVCenter
                            text: winPill.displayLabel
                            color: winPill.isFocused ? Theme.textPrimary : Theme.textSecondary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: winPill.isFocused ? Font.Medium : Font.Normal
                            elide: Text.ElideRight
                        }

                        // Whisper-quiet dot only when window lives on primary DP-1
                        Rectangle {
                            visible: winPill.isPrimary
                            Layout.alignment: Qt.AlignVCenter
                            implicitWidth: 4
                            implicitHeight: 4
                            radius: 2
                            color: winPill.isFocused ? Theme.accent : Theme.textMuted
                            opacity: winPill.isFocused ? 1.0 : 0.65
                        }
                    }

                    // Crisp 2px Cool Precision Blue underline on focused window
                    Rectangle {
                        visible: winPill.isFocused
                        anchors.horizontalCenter: parent.horizontalCenter
                        anchors.bottom: parent.bottom
                        width: Math.min(20, parent.width - 20)
                        height: 2
                        radius: 1
                        color: Theme.accent
                    }

                    // Subtle muted bottom cue when window is minimized (click restores & focuses)
                    Rectangle {
                        visible: winPill.isMinimized
                        anchors.horizontalCenter: parent.horizontalCenter
                        anchors.bottom: parent.bottom
                        width: 8
                        height: 2
                        radius: 1
                        color: Theme.textMuted
                    }

                    Component.onDestruction: {
                        if (root.contextAnchor === winPill) {
                            root.closeMenu();
                        }
                    }

                    MouseArea {
                        id: pillMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        acceptedButtons: Qt.LeftButton | Qt.MiddleButton | Qt.RightButton
                        cursorShape: Qt.PointingHandCursor

                        onClicked: mouse => {
                            if (mouse.button === Qt.LeftButton) {
                                root.closeMenu();
                                GwmIpc.focusWindow(winPill.modelData.id);
                            } else if (mouse.button === Qt.MiddleButton) {
                                root.closeMenu();
                                GwmIpc.closeWindow(winPill.modelData.id);
                            } else if (mouse.button === Qt.RightButton) {
                                root.openContextFor(winPill.modelData, winPill);
                            }
                        }
                    }
                }
            }
        }
    }

    // Sleek Obsidian Window Context Popup
    PopupWindow {
        id: contextPopup

        readonly property var win: root.contextWindow
        readonly property bool onPrimary: win ? GwmIpc.isPrimaryOutputName(win.output_connector || "") : true
        readonly property bool isMax: win ? GwmIpc.isMaximizedWindow(win) : false
        readonly property bool isMinimized: win ? !!win.minimized : false

        visible: root.contextOpen && win !== null && root.contextAnchor !== null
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
            if (!visible && root.contextOpen) {
                root.closeMenu();
            }
        }

        onClosed: {
            if (root.contextOpen) {
                root.closeMenu();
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
                                if (contextPopup.isMinimized) {
                                    GwmIpc.focusWindow(contextPopup.win.id);
                                } else {
                                    GwmIpc.minimizeWindow(contextPopup.win.id);
                                }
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
