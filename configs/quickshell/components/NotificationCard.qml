import Quickshell
import Quickshell.Services.Notifications
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

Rectangle {
    id: root

    // Notification entry object from NotificationService (history / activeToasts item).
    property var entry: null
    // True for floating toasts (bgElevated + left urgency accent); false for drawer cards (bgInteractive).
    property bool isToast: false
    // Optional bottom hairline divider (unused for boxed cards, preserved for compatibility).
    property bool showDivider: false
    // Hide repeated [icon] AppName header when rendered inside an expanded app group in NotificationDrawer.
    property bool hideAppHeader: false
    // Controls inline Mute / Dismiss context strip (toggled via right-click).
    property bool contextStripOpen: false
    // When true, right-clicking toggles contextStripOpen locally; set false if parent coordinates exclusivity.
    property bool manageContextStrip: true
    // Enables left/right click interaction on the card surface.
    property bool interactive: true

    readonly property bool isCritical: !!entry && entry.urgency === NotificationUrgency.Critical
    readonly property bool hovered: cardHover.hovered || dismissBtn.hovered || dismissBtnCompact.hovered
    readonly property string resolvedIconSrc: resolveNotifIcon(entry)
    readonly property string appNameText: (entry && entry.appName && entry.appName.length > 0)
        ? entry.appName
        : (isToast ? "Notification" : "System")
    readonly property string summaryText: (entry && entry.summary) ? entry.summary.trim() : ""
    readonly property string bodyText: (entry && entry.body) ? entry.body.trim() : ""
    readonly property bool duplicateSummary: summaryText.length > 0
        && summaryText.toLowerCase() === appNameText.trim().toLowerCase()
    readonly property string primaryBodyLine: (duplicateSummary && bodyText.length > 0)
        ? bodyText
        : (summaryText.length > 0 ? summaryText : bodyText)
    readonly property string secondaryBodyLine: (duplicateSummary || summaryText.length === 0)
        ? ""
        : bodyText
    readonly property string imageSrc: (entry && entry.image) ? Theme.normalizeIconUrl(entry.image) : ""
    readonly property var actionList: (entry && entry.actions) ? entry.actions : []
    readonly property string relativeTime: entry
        ? NotificationService.formatRelativeTime(entry.timestamp, NotificationService.timeTick)
        : ""

    signal clicked()
    signal rightClicked()
    signal dismissClicked()
    signal dismissEntryClicked()
    signal actionClicked(var action)
    signal muteAppClicked(string appName)

    function resolveNotifIcon(item) {
        if (!item)
            return "";
        const resolved = Theme.resolveIconSource(item.appIcon || "");
        if (resolved.length > 0)
            return resolved;
        return Theme.resolveAppIcon(item.desktopEntry || item.appName || "", "");
    }

    implicitWidth: 328
    implicitHeight: Math.ceil(cardInner.implicitHeight) + (isToast ? Theme.spacingMd * 2 : (Theme.spacingSm + 2) * 2)
    radius: isToast ? Theme.radiusMd : Theme.radiusSm

    color: {
        if (isToast) {
            if (cardClickArea.containsPress)
                return Theme.bgInteractivePressed;
            return hovered ? Theme.bgElevatedHover : Theme.bgElevated;
        }
        if (cardClickArea.containsPress)
            return Theme.bgInteractivePressed;
        return hovered ? Theme.bgInteractiveHover : Theme.bgInteractive;
    }

    border.width: Theme.borderWidth
    border.color: isCritical
        ? Theme.danger
        : (isToast ? Theme.borderDefault : Theme.borderSubtle)

    Behavior on color {
        ColorAnimation { duration: Theme.animFast }
    }

    HoverHandler {
        id: cardHover
    }

    // Subtle left urgency accent bar (always shown on toasts; shown on critical items in drawer)
    Rectangle {
        visible: root.isToast || root.isCritical
        anchors.left: parent.left
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        anchors.topMargin: Theme.spacingSm + 2
        anchors.bottomMargin: Theme.spacingSm + 2
        anchors.leftMargin: 3
        width: 2
        radius: 1
        color: root.isCritical ? Theme.danger : Theme.accent
    }

    // Background click handler (declared before content so child buttons take priority)
    MouseArea {
        id: cardClickArea
        anchors.fill: parent
        enabled: root.interactive
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        cursorShape: root.interactive ? Qt.PointingHandCursor : Qt.ArrowCursor

        onClicked: mouse => {
            if (mouse.button === Qt.RightButton) {
                if (root.manageContextStrip)
                    root.contextStripOpen = !root.contextStripOpen;
                root.rightClicked();
            } else {
                if (root.contextStripOpen && root.manageContextStrip) {
                    root.contextStripOpen = false;
                } else {
                    root.clicked();
                }
            }
        }
    }

    ColumnLayout {
        id: cardInner
        anchors.fill: parent
        anchors.leftMargin: (root.isToast || root.isCritical) ? (Theme.spacingMd + 2) : Theme.spacingMd
        anchors.rightMargin: Theme.spacingMd
        anchors.topMargin: root.isToast ? Theme.spacingMd : (Theme.spacingSm + 2)
        anchors.bottomMargin: root.isToast ? Theme.spacingMd : (Theme.spacingSm + 2)
        spacing: Theme.spacingXs + 2

        // Mode A: Full header ([16px App Icon] + App Name + flush-right timestamp <-> close swap)
        RowLayout {
            visible: !root.hideAppHeader
            Layout.fillWidth: true
            spacing: Theme.spacingSm - 1

            Item {
                implicitWidth: 16
                implicitHeight: 16
                Layout.alignment: Qt.AlignVCenter

                IconImage {
                    id: appIconImg
                    anchors.fill: parent
                    implicitSize: 16
                    source: root.resolvedIconSrc
                    mipmap: true
                    asynchronous: true
                    visible: root.resolvedIconSrc.length > 0 && status === Image.Ready
                }

                Image {
                    visible: !appIconImg.visible
                    anchors.centerIn: parent
                    source: Theme.svgIcon(
                        "bell",
                        root.isCritical ? Theme.danger : Theme.textMuted
                    )
                    width: 13
                    height: 13
                    sourceSize: Qt.size(26, 26)
                    smooth: true
                }
            }

            Text {
                Layout.fillWidth: true
                text: root.appNameText
                color: root.isCritical ? Theme.danger : Theme.textSecondary
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeXs
                font.weight: Font.Medium
                elide: Text.ElideRight
            }

            // Flush-right swap slot: timestamp sits cleanly on the right edge and swaps to close on hover
            Item {
                Layout.alignment: Qt.AlignVCenter
                implicitWidth: Math.max(24, timeLabelHeader.implicitWidth)
                implicitHeight: 24

                Text {
                    id: timeLabelHeader
                    anchors.right: parent.right
                    anchors.verticalCenter: parent.verticalCenter
                    visible: root.relativeTime.length > 0
                    opacity: root.hovered ? 0.0 : 1.0
                    text: root.relativeTime
                    color: Theme.textMuted
                    font.family: Theme.fontMono
                    font.pixelSize: Theme.fontSizeXs

                    Behavior on opacity {
                        NumberAnimation { duration: Theme.animFast }
                    }
                }

                IconButton {
                    id: dismissBtn
                    anchors.right: parent.right
                    anchors.verticalCenter: parent.verticalCenter
                    iconName: "close"
                    size: 24
                    iconSize: 12
                    elevated: true
                    enabled: root.hovered && !root.hideAppHeader
                    opacity: root.hovered ? 1.0 : 0.0
                    onClicked: root.dismissClicked()

                    Behavior on opacity {
                        NumberAnimation { duration: Theme.animFast }
                    }
                }
            }
        }

        // Body + Optional 44x44 Preview Image
        RowLayout {
            Layout.fillWidth: true
            spacing: Theme.spacingSm + 2

            ColumnLayout {
                Layout.fillWidth: true
                spacing: 3

                // Mode B (inside expanded app group): Primary title + inline flush-right timestamp <-> close swap
                RowLayout {
                    visible: root.hideAppHeader
                    Layout.fillWidth: true
                    spacing: Theme.spacingSm

                    Text {
                        Layout.fillWidth: true
                        visible: root.primaryBodyLine.length > 0
                        text: root.primaryBodyLine
                        color: Theme.textPrimary
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeSm
                        font.weight: root.duplicateSummary ? Font.Medium : Font.DemiBold
                        wrapMode: Text.WordWrap
                        maximumLineCount: 2
                        elide: Text.ElideRight
                    }

                    Item {
                        Layout.alignment: Qt.AlignTop
                        implicitWidth: Math.max(24, timeLabelCompact.implicitWidth)
                        implicitHeight: 24

                        Text {
                            id: timeLabelCompact
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            visible: root.relativeTime.length > 0
                            opacity: root.hovered ? 0.0 : 1.0
                            text: root.relativeTime
                            color: Theme.textMuted
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeXs

                            Behavior on opacity {
                                NumberAnimation { duration: Theme.animFast }
                            }
                        }

                        IconButton {
                            id: dismissBtnCompact
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            iconName: "close"
                            size: 24
                            iconSize: 12
                            elevated: true
                            enabled: root.hovered && root.hideAppHeader
                            opacity: root.hovered ? 1.0 : 0.0
                            onClicked: root.dismissClicked()

                            Behavior on opacity {
                                NumberAnimation { duration: Theme.animFast }
                            }
                        }
                    }
                }

                // Mode A primary line (deduplicated so appName is never repeated as bold summary)
                Text {
                    Layout.fillWidth: true
                    visible: !root.hideAppHeader && root.primaryBodyLine.length > 0
                    text: root.primaryBodyLine
                    color: Theme.textPrimary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeSm
                    font.weight: root.duplicateSummary ? Font.Medium : Font.DemiBold
                    wrapMode: Text.WordWrap
                    maximumLineCount: root.duplicateSummary ? 3 : 2
                    elide: Text.ElideRight
                }

                Text {
                    Layout.fillWidth: true
                    visible: root.secondaryBodyLine.length > 0
                    text: root.secondaryBodyLine
                    color: Theme.textSecondary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeXs
                    wrapMode: Text.WordWrap
                    maximumLineCount: 3
                    elide: Text.ElideRight
                }
            }

            ClippingRectangle {
                visible: root.imageSrc.length > 0
                Layout.alignment: Qt.AlignTop
                implicitWidth: 44
                implicitHeight: 44
                radius: Theme.radiusXs
                color: Theme.bgElevated

                Image {
                    anchors.fill: parent
                    source: root.imageSrc
                    fillMode: Image.PreserveAspectCrop
                    asynchronous: true
                }
            }
        }

        // Action Buttons (>=26px height, distinct surface + hairline border, hover + pressed states)
        Flow {
            visible: !root.contextStripOpen && root.actionList.length > 0
            Layout.fillWidth: true
            Layout.topMargin: 2
            spacing: Theme.spacingXs + 2

            Repeater {
                model: root.actionList

                delegate: Rectangle {
                    id: actBtn
                    required property var modelData

                    height: 26
                    width: actLbl.implicitWidth + Theme.spacingLg
                    radius: Theme.radiusXs
                    color: actArea.containsPress
                        ? Theme.accentSoftPressed
                        : (actArea.containsMouse ? Theme.accentSoftHover : (root.isToast ? Theme.bgInteractive : Theme.bgElevatedHover))
                    border.width: Theme.borderWidth
                    border.color: (actArea.containsMouse || actArea.containsPress)
                        ? Theme.accentMuted
                        : Theme.borderDefault

                    Behavior on color {
                        ColorAnimation { duration: Theme.animFast }
                    }

                    Text {
                        id: actLbl
                        anchors.centerIn: parent
                        text: (actBtn.modelData && actBtn.modelData.text) ? actBtn.modelData.text : "Open"
                        color: (actArea.containsMouse || actArea.containsPress) ? Theme.accent : Theme.textPrimary
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeXs
                        font.weight: Font.Medium
                    }

                    MouseArea {
                        id: actArea
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: mouse => {
                            mouse.accepted = true;
                            root.actionClicked(actBtn.modelData);
                        }
                    }
                }
            }
        }

        // Right-Click Inline Mute / Dismiss Strip (works on both Toasts and Drawer Cards)
        RowLayout {
            visible: root.contextStripOpen
            Layout.fillWidth: true
            Layout.topMargin: 2
            spacing: Theme.spacingXs + 2

            Rectangle {
                id: muteAppBtn
                Layout.fillWidth: true
                implicitHeight: 28
                radius: Theme.radiusXs
                color: muteAppArea.containsPress
                    ? Theme.warningSoftPressed
                    : (muteAppArea.containsMouse ? Theme.warningSoftHover : Theme.bgElevatedHover)
                border.width: Theme.borderWidth
                border.color: Theme.borderSubtle

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Row {
                    anchors.centerIn: parent
                    spacing: 6

                    Image {
                        anchors.verticalCenter: parent.verticalCenter
                        source: Theme.svgIcon(
                            "bell-off",
                            (muteAppArea.containsMouse || muteAppArea.containsPress)
                                ? Theme.warning
                                : Theme.textSecondary
                        )
                        width: 12
                        height: 12
                        sourceSize: Qt.size(24, 24)
                        smooth: true
                    }

                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        width: Math.min(implicitWidth, Math.max(0, muteAppBtn.width - 34))
                        text: "Mute " + root.appNameText
                        color: (muteAppArea.containsMouse || muteAppArea.containsPress)
                            ? Theme.warning
                            : Theme.textPrimary
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeXs
                        font.weight: Font.Medium
                        elide: Text.ElideRight
                    }
                }

                MouseArea {
                    id: muteAppArea
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: mouse => {
                        mouse.accepted = true;
                        if (root.manageContextStrip)
                            root.contextStripOpen = false;
                        root.muteAppClicked(root.appNameText);
                    }
                }
            }

            Rectangle {
                implicitWidth: 74
                implicitHeight: 28
                radius: Theme.radiusXs
                color: dismissCtxArea.containsPress
                    ? Theme.dangerSoftPressed
                    : (dismissCtxArea.containsMouse ? Theme.dangerSoftHover : Theme.bgElevatedHover)
                border.width: Theme.borderWidth
                border.color: Theme.borderSubtle

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Text {
                    anchors.centerIn: parent
                    text: "Dismiss"
                    color: (dismissCtxArea.containsMouse || dismissCtxArea.containsPress)
                        ? Theme.danger
                        : Theme.textSecondary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeXs
                    font.weight: Font.Medium
                }

                MouseArea {
                    id: dismissCtxArea
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: mouse => {
                        mouse.accepted = true;
                        if (root.manageContextStrip)
                            root.contextStripOpen = false;
                        root.dismissEntryClicked();
                    }
                }
            }
        }
    }
}
