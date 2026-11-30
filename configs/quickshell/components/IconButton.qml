import Quickshell
import QtQuick
import QtQuick.Window

import "../theme"

Rectangle {
    id: root

    property string iconName: ""
    // Enforced >= 24px minimum hit target.
    property int size: 26
    property int iconSize: 14
    property real strokeWidth: 1.85

    property bool active: false
    property bool danger: false
    property bool warning: false
    // When true, stays neutral at rest and switches to danger styling on hover/press (e.g., power or inline close).
    property bool hoverDanger: false
    // True on Theme.bgElevated surfaces (drawers/popups); false on Theme.bgSurface (top bar).
    property bool elevated: true
    property string tooltip: ""
    property int acceptedButtons: Qt.LeftButton

    readonly property int effectiveSize: Math.max(24, size)
    readonly property bool hovered: btnArea.containsMouse && enabled
    readonly property bool pressed: btnArea.containsPress && enabled

    signal clicked()
    signal rightClicked()

    implicitWidth: effectiveSize
    implicitHeight: effectiveSize
    radius: Theme.radiusXs
    opacity: enabled ? 1.0 : 0.38

    color: {
        if (!enabled)
            return "transparent";
        if (danger) {
            if (pressed)
                return Theme.dangerSoftPressed;
            if (hovered)
                return Theme.dangerSoftHover;
            return Theme.dangerSoftOpaque;
        }
        if (hoverDanger && (hovered || pressed)) {
            return pressed ? Theme.dangerSoftPressed : Theme.dangerSoftHover;
        }
        if (warning) {
            if (pressed)
                return Theme.warningSoftPressed;
            if (hovered)
                return Theme.warningSoftHover;
            return Theme.warningSoftOpaque;
        }
        if (active) {
            if (pressed)
                return Theme.accentSoftPressed;
            if (hovered)
                return Theme.accentSoftHover;
            return Theme.accentSoftOpaque;
        }
        if (pressed)
            return Theme.bgInteractivePressed;
        if (hovered)
            return elevated ? Theme.bgElevatedHover : Theme.bgSurfaceHover;
        return "transparent";
    }

    Behavior on color {
        ColorAnimation { duration: Theme.animFast }
    }

    readonly property color resolvedIconColor: {
        if (danger || (hoverDanger && (hovered || pressed)))
            return Theme.danger;
        if (warning)
            return Theme.warning;
        if (active)
            return Theme.accent;
        if (hovered || pressed)
            return Theme.textPrimary;
        return Theme.textSecondary;
    }

    Image {
        anchors.centerIn: parent
        visible: root.iconName.length > 0
        source: root.iconName.length > 0
            ? Theme.svgIcon(root.iconName, root.resolvedIconColor, root.strokeWidth)
            : ""
        width: root.iconSize
        height: root.iconSize
        sourceSize: Qt.size(root.iconSize * 2, root.iconSize * 2)
        smooth: true
    }

    MouseArea {
        id: btnArea
        anchors.fill: parent
        hoverEnabled: true
        enabled: root.enabled
        acceptedButtons: root.acceptedButtons
        cursorShape: root.enabled ? Qt.PointingHandCursor : Qt.ArrowCursor

        onEntered: {
            if (root.tooltip.length > 0)
                tipDelay.restart();
        }
        onExited: {
            tipDelay.stop();
            tipState.visible = false;
        }
        onPressed: {
            tipDelay.stop();
            tipState.visible = false;
        }
        onClicked: mouse => {
            mouse.accepted = true;
            if (mouse.button === Qt.RightButton) {
                root.rightClicked();
            } else {
                root.clicked();
            }
        }
    }

    QtObject {
        id: tipState
        property bool visible: false
    }

    Timer {
        id: tipDelay
        interval: 420
        repeat: false
        onTriggered: {
            if (root.hovered && !root.pressed && root.tooltip.length > 0)
                tipState.visible = true;
        }
    }

    Loader {
        active: tipState.visible && root.tooltip.length > 0 && root.Window.window !== null

        sourceComponent: PopupWindow {
            id: tipPopup
            visible: tipState.visible && root.tooltip.length > 0 && root.Window.window !== null
            color: "transparent"

            implicitWidth: Math.min(240, Math.ceil(tipText.implicitWidth) + 16)
            implicitHeight: Math.ceil(tipText.implicitHeight) + 10

            anchor {
                edges: Edges.Bottom
                gravity: Edges.Bottom
                adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
                margins.top: 6
            }

            Binding {
                target: tipPopup.anchor
                property: "item"
                value: root
                when: root.Window.window !== null
                restoreMode: Binding.RestoreNone
            }

            Rectangle {
                anchors.fill: parent
                radius: Theme.radiusXs
                color: Theme.bgElevated
                border.width: Theme.borderWidth
                border.color: Theme.borderDefault

                Text {
                    id: tipText
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.leftMargin: 8
                    anchors.rightMargin: 8
                    anchors.verticalCenter: parent.verticalCenter
                    text: root.tooltip
                    color: Theme.textPrimary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeXs
                    font.weight: Font.Medium
                    elide: Text.ElideRight
                }
            }
        }
    }
}
