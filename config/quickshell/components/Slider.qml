import QtQuick

import "../theme"

Item {
    id: root

    property real value: 0.0
    property real maximumValue: 1.0
    property bool muted: false
    property int trackHeight: 5
    property bool interactive: true
    property real stepSize: 0.05
    property color trackColor: Theme.bgActive
    property color fillColor: muted ? Theme.textMuted : Theme.accent

    readonly property real clamped: Math.max(0.0, Math.min(maximumValue > 0 ? maximumValue : 1.0, isFinite(value) ? value : 0.0))
    readonly property real fraction: (maximumValue > 0)
        ? Math.max(0.0, Math.min(1.0, clamped / maximumValue))
        : 0.0
    readonly property bool hovered: slArea.containsMouse && interactive
    readonly property bool pressed: slArea.pressed && interactive

    signal seekValue(real val)
    signal wheelStep(real delta)

    implicitWidth: 120
    // Comfortable >=24px hit target
    implicitHeight: 24

    // Track
    Rectangle {
        id: track
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        height: root.trackHeight
        radius: root.trackHeight / 2
        color: root.trackColor

        Rectangle {
            width: Math.max(0, Math.round(parent.width * root.fraction))
            height: parent.height
            radius: parent.radius
            color: (!root.muted && root.pressed) ? Theme.accentHover : root.fillColor

            Behavior on color {
                ColorAnimation { duration: Theme.animFast }
            }
        }
    }

    // Hover / Pressed Thumb Feedback
    Rectangle {
        id: thumb
        readonly property real thumbSize: root.pressed ? 14 : 12

        opacity: (root.hovered || root.pressed) ? 1.0 : 0.0
        x: Math.max(0, Math.min(parent.width - width, parent.width * root.fraction - width / 2))
        anchors.verticalCenter: parent.verticalCenter
        width: thumbSize
        height: thumbSize
        radius: thumbSize / 2
        color: Theme.textPrimary
        border.width: root.pressed ? 2 : 0
        border.color: root.muted ? Theme.textMuted : Theme.accent

        Behavior on opacity {
            NumberAnimation { duration: Theme.animFast }
        }
        Behavior on width {
            NumberAnimation { duration: Theme.animFast; easing.type: Easing.OutCubic }
        }
        Behavior on height {
            NumberAnimation { duration: Theme.animFast; easing.type: Easing.OutCubic }
        }
    }

    MouseArea {
        id: slArea
        anchors.fill: parent
        hoverEnabled: true
        enabled: root.interactive
        cursorShape: root.interactive ? Qt.PointingHandCursor : Qt.ArrowCursor

        function apply(mx) {
            if (width <= 0)
                return;
            const maxVal = root.maximumValue > 0 ? root.maximumValue : 1.0;
            root.seekValue(Math.max(0.0, Math.min(maxVal, (mx / width) * maxVal)));
        }

        onPressed: mouse => apply(mouse.x)
        onPositionChanged: mouse => {
            if (pressed)
                apply(mouse.x);
        }
        onWheel: wheel => {
            if (!root.interactive || wheel.angleDelta.y === 0)
                return;
            root.wheelStep(wheel.angleDelta.y > 0 ? root.stepSize : -root.stepSize);
        }
    }
}
