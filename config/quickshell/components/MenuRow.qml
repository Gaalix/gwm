import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"

Rectangle {
    id: root

    // Primary label (fontSizeSm)
    property string label: ""
    property bool mutedLabel: false

    // Leading visual: "" | "checkbox" | "radio" | "dot"
    property string indicatorType: ""
    property bool checked: false
    property bool partiallyChecked: false
    property color dotColor: active ? Theme.accent : Theme.textMuted
    property real dotOpacity: 1.0

    // Leading SVG icon (Theme.svgIcon) or resolved image/theme icon URL (IconImage)
    property string iconName: ""
    property string iconSource: ""
    property int iconSize: 14
    // Keeps a fixed leading column when aligning rows with and without icons (e.g., DBusMenu)
    property bool reserveLeadingSpace: false

    // Trailing visuals: optional icon (e.g., "lock"), mono meta text, pill badge, chevron
    property string trailingIconName: ""
    property string trailingText: ""
    property color trailingTextColor: active ? Theme.accent : Theme.textMuted
    property string badgeText: ""
    property bool showChevron: false
    property string chevronIcon: "chevron-right"
    property real chevronRotation: 0

    // Interactive state & surface context
    property bool active: false
    property bool danger: false
    property bool elevated: true
    property int acceptedButtons: Qt.LeftButton

    readonly property bool hasLeadingVisual: indicatorType.length > 0 || iconName.length > 0 || iconSource.length > 0
    readonly property bool hovered: (rowHover.hovered || rowArea.containsMouse) && enabled
    readonly property bool pressed: rowArea.containsPress && enabled

    // Optional inline trailing controls (e.g., close IconButton inside window picker rows)
    default property alias trailingContent: trailingSlot.data

    signal clicked()
    signal middleClicked()
    signal rightClicked()

    implicitWidth: 200
    implicitHeight: 30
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
            return active ? Theme.dangerSoftOpaque : "transparent";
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

    HoverHandler {
        id: rowHover
        enabled: root.enabled
    }

    // Background click handler (declared before RowLayout so trailingContent buttons take priority)
    MouseArea {
        id: rowArea
        anchors.fill: parent
        hoverEnabled: true
        enabled: root.enabled
        acceptedButtons: root.acceptedButtons
        cursorShape: root.enabled ? Qt.PointingHandCursor : Qt.ArrowCursor

        onClicked: mouse => {
            if (mouse.button === Qt.MiddleButton) {
                root.middleClicked();
            } else if (mouse.button === Qt.RightButton) {
                root.rightClicked();
            } else {
                root.clicked();
            }
        }
    }

    RowLayout {
        anchors.fill: parent
        anchors.leftMargin: Theme.spacingSm
        anchors.rightMargin: Theme.spacingSm
        spacing: Theme.spacingSm

        // Leading Slot (checkbox / radio / status dot / SVG icon / IconImage)
        Item {
            visible: root.hasLeadingVisual || root.reserveLeadingSpace
            implicitWidth: Math.max(14, root.iconSize)
            implicitHeight: Math.max(14, root.iconSize)
            Layout.alignment: Qt.AlignVCenter

            // Checkbox indicator
            Rectangle {
                visible: root.indicatorType === "checkbox"
                anchors.centerIn: parent
                width: 13
                height: 13
                radius: 3
                color: (root.checked || root.partiallyChecked) ? Theme.accent : "transparent"
                border.width: 1
                border.color: (root.checked || root.partiallyChecked) ? Theme.accent : Theme.borderStrong

                Image {
                    visible: root.checked
                    anchors.centerIn: parent
                    source: Theme.svgIcon("check", Theme.textOnAccent, 2.4)
                    width: 10
                    height: 10
                    sourceSize: Qt.size(20, 20)
                    smooth: true
                }

                Rectangle {
                    visible: root.partiallyChecked && !root.checked
                    anchors.centerIn: parent
                    width: 7
                    height: 1.5
                    radius: 1
                    color: Theme.textOnAccent
                }
            }

            // Radio button indicator
            Rectangle {
                visible: root.indicatorType === "radio"
                anchors.centerIn: parent
                width: 13
                height: 13
                radius: 7
                color: "transparent"
                border.width: 1
                border.color: root.checked ? Theme.accent : Theme.borderStrong

                Rectangle {
                    visible: root.checked
                    anchors.centerIn: parent
                    width: 5
                    height: 5
                    radius: 3
                    color: Theme.accent
                }
            }

            // Status dot indicator
            Rectangle {
                visible: root.indicatorType === "dot"
                anchors.centerIn: parent
                width: 6
                height: 6
                radius: 3
                color: root.dotColor
                opacity: root.dotOpacity
            }

            // Theme SVG icon
            Image {
                visible: root.indicatorType.length === 0 && root.iconName.length > 0
                anchors.centerIn: parent
                source: root.iconName.length > 0
                    ? Theme.svgIcon(
                        root.iconName,
                        root.danger
                            ? Theme.danger
                            : (root.active
                                ? Theme.accent
                                : (root.hovered ? Theme.textPrimary : Theme.textSecondary))
                    )
                    : ""
                width: root.iconSize
                height: root.iconSize
                sourceSize: Qt.size(root.iconSize * 2, root.iconSize * 2)
                smooth: true
            }

            // Theme / pixmap icon (e.g., DBusMenu IconImage)
            IconImage {
                visible: root.indicatorType.length === 0 && root.iconName.length === 0 && root.iconSource.length > 0
                anchors.centerIn: parent
                implicitSize: root.iconSize
                source: Theme.normalizeIconUrl(root.iconSource)
                mipmap: true
            }
        }

        // Primary Label
        Text {
            Layout.fillWidth: true
            Layout.alignment: Qt.AlignVCenter
            text: root.label
            color: {
                if (root.danger)
                    return Theme.danger;
                if (root.active || root.hovered)
                    return Theme.textPrimary;
                return root.mutedLabel ? Theme.textMuted : Theme.textSecondary;
            }
            font.family: Theme.fontSans
            font.pixelSize: Theme.fontSizeSm
            font.weight: (root.active || root.hovered) ? Font.Medium : Font.Normal
            elide: Text.ElideRight
        }

        // Optional Trailing Secondary Icon (e.g., Wi-Fi lock)
        Image {
            visible: root.trailingIconName.length > 0
            Layout.preferredWidth: 12
            Layout.preferredHeight: 12
            Layout.alignment: Qt.AlignVCenter
            source: root.trailingIconName.length > 0
                ? Theme.svgIcon(root.trailingIconName, Theme.textMuted)
                : ""
            sourceSize: Qt.size(24, 24)
            smooth: true
        }

        // Optional Trailing Mono Meta Text (e.g., signal %, output connector, Connected/Connect)
        Text {
            visible: root.trailingText.length > 0
            Layout.alignment: Qt.AlignVCenter
            text: root.trailingText
            color: root.trailingTextColor
            font.family: Theme.fontMono
            font.pixelSize: Theme.fontSizeXs
        }

        // Optional Trailing Pill Badge
        Rectangle {
            visible: root.badgeText.length > 0
            Layout.alignment: Qt.AlignVCenter
            implicitWidth: badgeLbl.implicitWidth + 10
            implicitHeight: 18
            radius: Theme.radiusPill
            color: root.active ? Theme.accentSoft : Theme.bgInteractive

            Text {
                id: badgeLbl
                anchors.centerIn: parent
                text: root.badgeText
                color: root.active ? Theme.accent : Theme.textSecondary
                font.family: Theme.fontMono
                font.pixelSize: Theme.fontSizeXs
                font.weight: Font.Medium
            }
        }

        // Optional Trailing Chevron (submenu arrow or expandable disclosure)
        Image {
            visible: root.showChevron
            Layout.preferredWidth: 13
            Layout.preferredHeight: 13
            Layout.alignment: Qt.AlignVCenter
            source: Theme.svgIcon(
                root.chevronIcon,
                root.hovered ? Theme.accent : Theme.textMuted
            )
            sourceSize: Qt.size(26, 26)
            smooth: true
            rotation: root.chevronRotation

            Behavior on rotation {
                NumberAnimation { duration: Theme.animFast }
            }
        }

        // Optional custom trailing widgets (e.g., inline close IconButton)
        Row {
            id: trailingSlot
            visible: children.length > 0
            Layout.alignment: Qt.AlignVCenter
            spacing: Theme.spacingXs
        }
    }
}
