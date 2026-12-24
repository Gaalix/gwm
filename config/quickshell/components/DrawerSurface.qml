import Quickshell.Widgets
import QtQuick

import "../theme"

ClippingRectangle {
    id: root

    // Controls open/close fade + subtle vertical slide animation (~110ms OutCubic).
    property bool shown: true
    // Extra rectangular clip on the inner padded content area (outer rounded corners are always clipped).
    property bool clipContent: false
    // Inner padding around default children (set to 0 for full-bleed layers like MediaDrawer ambient art).
    property int cardPadding: Theme.spacingMd
    // Animation duration & vertical slide offset (negative slides gently down from top bar).
    property int animDuration: Theme.animSwitcher
    property real slideDistance: -6
    // Swallow stray pointer clicks on non-interactive card background so backdrop MouseAreas don't dismiss.
    property bool eatClicks: true

    readonly property bool animating: opacityAnim.running || slideAnim.running
    // Keep parent PanelWindows mapped during the 110ms close fade.
    readonly property bool effectivelyVisible: shown || opacity > 0.01
    readonly property alias innerContentItem: contentHost

    default property alias content: contentHost.data

    color: Theme.bgElevated
    radius: Theme.radiusLg
    border.width: Theme.borderWidth
    border.color: Theme.borderDefault
    antialiasing: true

    opacity: shown ? 1.0 : 0.0

    Behavior on opacity {
        NumberAnimation {
            id: opacityAnim
            duration: root.animDuration
            easing.type: Easing.OutCubic
        }
    }

    transform: Translate {
        id: slideTransform
        y: root.shown ? 0 : root.slideDistance

        Behavior on y {
            NumberAnimation {
                id: slideAnim
                duration: root.animDuration
                easing.type: Easing.OutCubic
            }
        }
    }

    MouseArea {
        anchors.fill: parent
        enabled: root.eatClicks
        acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
        onClicked: mouse => mouse.accepted = true
    }

    Item {
        id: contentHost
        anchors.fill: parent
        anchors.margins: root.cardPadding
        clip: root.clipContent
    }
}
