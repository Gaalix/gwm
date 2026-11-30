import Quickshell
import Quickshell.Services.Notifications
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    property var contextToastId: null

    visible: NotificationService.activeToasts.length > 0 && Quickshell.screens.length > 0
    color: "transparent"

    anchors {
        top: true
        right: true
    }

    margins {
        top: Theme.barHeight + 10
        right: 12
    }

    implicitWidth: 344
    implicitHeight: Math.max(1, Math.ceil(toastColumn.implicitHeight) + 2)

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-notifications"

    function resolveToastIcon(entry) {
        if (!entry)
            return "";
        const raw = entry.appIcon || "";
        if (raw.length > 0) {
            if (raw.startsWith("file://") || raw.startsWith("image://") || raw.startsWith("/"))
                return raw;
            const resolved = Quickshell.iconPath(raw, true);
            if (resolved && resolved.length > 0)
                return resolved;
        }
        return Theme.resolveAppIcon(entry.desktopEntry || entry.appName || "", "");
    }

    function focusToastSourceApp(entry) {
        if (!entry)
            return;
        const hints = [];
        if (entry.desktopEntry && entry.desktopEntry.length > 0)
            hints.push(entry.desktopEntry.toLowerCase());
        if (entry.appName && entry.appName.length > 0)
            hints.push(entry.appName.toLowerCase());

        for (let i = 0; i < GwmIpc.windows.length; i++) {
            const w = GwmIpc.windows[i];
            if (!w)
                continue;
            const hay = ((w.app_id || "") + " " + (w.title || "")).toLowerCase();
            for (let h = 0; h < hints.length; h++) {
                if (hints[h].length > 0 && hay.indexOf(hints[h]) !== -1) {
                    GwmIpc.focusWindow(w.id);
                    return;
                }
            }
        }
    }

    Column {
        id: toastColumn
        width: parent.width
        spacing: 8

        Repeater {
            model: NotificationService.activeToasts

            delegate: Rectangle {
                id: toastCard
                required property var modelData

                readonly property bool isCritical: modelData.urgency === NotificationUrgency.Critical
                readonly property bool showContextStrip: root.contextToastId === modelData.id
                readonly property string iconSrc: root.resolveToastIcon(modelData)

                width: toastColumn.width
                implicitHeight: cardInner.implicitHeight + 22
                radius: Theme.radiusLg - 2
                color: Theme.bgSurface
                border.width: Theme.borderWidth
                border.color: isCritical ? Theme.danger : Theme.borderDefault

                HoverHandler {
                    id: toastHover
                    onHoveredChanged: NotificationService.setToastHovered(toastCard.modelData.id, hovered)
                }

                Component.onDestruction: {
                    if (toastHover.hovered)
                        NotificationService.setToastHovered(toastCard.modelData.id, false);
                }

                // Subtle left urgency accent bar
                Rectangle {
                    anchors.left: parent.left
                    anchors.top: parent.top
                    anchors.bottom: parent.bottom
                    anchors.topMargin: 10
                    anchors.bottomMargin: 10
                    anchors.leftMargin: 3
                    width: 2
                    radius: 1
                    color: toastCard.isCritical ? Theme.danger : Theme.accent
                }

                MouseArea {
                    anchors.fill: parent
                    acceptedButtons: Qt.LeftButton | Qt.RightButton
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor

                    onClicked: mouse => {
                        if (mouse.button === Qt.RightButton) {
                            root.contextToastId = toastCard.showContextStrip ? null : toastCard.modelData.id;
                        } else {
                            if (toastCard.showContextStrip) {
                                root.contextToastId = null;
                            } else {
                                root.focusToastSourceApp(toastCard.modelData);
                                NotificationService.dismissToast(toastCard.modelData.id);
                            }
                        }
                    }
                }

                ColumnLayout {
                    id: cardInner
                    anchors.fill: parent
                    anchors.leftMargin: 14
                    anchors.rightMargin: 12
                    anchors.topMargin: 11
                    anchors.bottomMargin: 11
                    spacing: 6

                    // Header
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 7

                        Item {
                            implicitWidth: 16
                            implicitHeight: 16

                            IconImage {
                                id: tIcon
                                anchors.fill: parent
                                implicitSize: 16
                                source: toastCard.iconSrc
                                mipmap: true
                                asynchronous: true
                                visible: toastCard.iconSrc.length > 0 && status === Image.Ready
                            }

                            Image {
                                visible: !tIcon.visible
                                anchors.centerIn: parent
                                source: Theme.svgIcon("bell", toastCard.isCritical ? Theme.danger : Theme.textSecondary)
                                width: 13
                                height: 13
                                sourceSize: Qt.size(26, 26)
                                smooth: true
                            }
                        }

                        Text {
                            Layout.fillWidth: true
                            text: toastCard.modelData.appName || "Notification"
                            color: toastCard.isCritical ? Theme.danger : Theme.textSecondary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.Medium
                            elide: Text.ElideRight
                        }

                        Text {
                            text: NotificationService.formatRelativeTime(toastCard.modelData.timestamp, NotificationService.timeTick)
                            color: Theme.textMuted
                            font.family: Theme.fontMono
                            font.pixelSize: 10
                        }

                        Rectangle {
                            implicitWidth: 20
                            implicitHeight: 20
                            radius: 5
                            opacity: toastHover.hovered || closeToastArea.containsMouse ? 1.0 : 0.0
                            color: closeToastArea.containsMouse ? Theme.bgActive : "transparent"

                            Behavior on opacity {
                                NumberAnimation { duration: Theme.animFast }
                            }

                            Image {
                                anchors.centerIn: parent
                                source: Theme.svgIcon(
                                    "close",
                                    closeToastArea.containsMouse ? Theme.textPrimary : Theme.textMuted
                                )
                                width: 11
                                height: 11
                                sourceSize: Qt.size(22, 22)
                                smooth: true
                            }

                            MouseArea {
                                id: closeToastArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: mouse => {
                                    mouse.accepted = true;
                                    if (root.contextToastId === toastCard.modelData.id)
                                        root.contextToastId = null;
                                    NotificationService.dismissToast(toastCard.modelData.id);
                                }
                            }
                        }
                    }

                    // Body + Optional Preview Image
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 10

                        ColumnLayout {
                            Layout.fillWidth: true
                            spacing: 2

                            Text {
                                Layout.fillWidth: true
                                visible: (toastCard.modelData.summary || "").length > 0
                                text: toastCard.modelData.summary || ""
                                color: Theme.textPrimary
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeMd
                                font.weight: Font.DemiBold
                                wrapMode: Text.WordWrap
                                maximumLineCount: 2
                                elide: Text.ElideRight
                            }

                            Text {
                                Layout.fillWidth: true
                                visible: (toastCard.modelData.body || "").length > 0
                                text: toastCard.modelData.body || ""
                                color: Theme.textSecondary
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeSm
                                wrapMode: Text.WordWrap
                                maximumLineCount: 3
                                elide: Text.ElideRight
                            }
                        }

                        ClippingRectangle {
                            visible: (toastCard.modelData.image || "").length > 0
                            implicitWidth: 48
                            implicitHeight: 48
                            radius: Theme.radiusXs
                            color: Theme.bgElevated

                            Image {
                                anchors.fill: parent
                                source: toastCard.modelData.image || ""
                                fillMode: Image.PreserveAspectCrop
                                asynchronous: true
                            }
                        }
                    }

                    // Notification Actions
                    Flow {
                        visible: !toastCard.showContextStrip && toastCard.modelData.actions && toastCard.modelData.actions.length > 0
                        Layout.fillWidth: true
                        spacing: 6

                        Repeater {
                            model: toastCard.modelData.actions || []

                            delegate: Rectangle {
                                id: toastActBtn
                                required property var modelData
                                height: 24
                                width: toastActLbl.implicitWidth + 16
                                radius: Theme.radiusXs
                                color: toastActArea.containsMouse ? Theme.accentSoft : Theme.bgElevated

                                Text {
                                    id: toastActLbl
                                    anchors.centerIn: parent
                                    text: toastActBtn.modelData.text || "Open"
                                    color: toastActArea.containsMouse ? Theme.accent : Theme.textPrimary
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeXs
                                    font.weight: Font.Medium
                                }

                                MouseArea {
                                    id: toastActArea
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: mouse => {
                                        mouse.accepted = true;
                                        NotificationService.invokeAction(toastCard.modelData, toastActBtn.modelData);
                                    }
                                }
                            }
                        }
                    }

                    // Right-Click Inline Mute / Dismiss Strip
                    RowLayout {
                        visible: toastCard.showContextStrip
                        Layout.fillWidth: true
                        Layout.topMargin: 2
                        spacing: 6

                        Rectangle {
                            Layout.fillWidth: true
                            implicitHeight: 28
                            radius: Theme.radiusXs
                            color: muteAppArea.containsMouse ? Theme.withAlpha(Theme.warning, 0.16) : Theme.bgElevated

                            Row {
                                anchors.centerIn: parent
                                spacing: 6

                                Image {
                                    anchors.verticalCenter: parent.verticalCenter
                                    source: Theme.svgIcon(
                                        "bell-off",
                                        muteAppArea.containsMouse ? Theme.warning : Theme.textSecondary
                                    )
                                    width: 12
                                    height: 12
                                    sourceSize: Qt.size(24, 24)
                                    smooth: true
                                }

                                Text {
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: "Mute " + (toastCard.modelData.appName || "App")
                                    color: muteAppArea.containsMouse ? Theme.warning : Theme.textPrimary
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeXs
                                    font.weight: Font.Medium
                                }
                            }

                            MouseArea {
                                id: muteAppArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: mouse => {
                                    mouse.accepted = true;
                                    root.contextToastId = null;
                                    NotificationService.muteApp(toastCard.modelData.appName);
                                }
                            }
                        }

                        Rectangle {
                            implicitWidth: 74
                            implicitHeight: 28
                            radius: Theme.radiusXs
                            color: dismissCtxArea.containsMouse ? Theme.dangerSoft : Theme.bgElevated

                            Text {
                                anchors.centerIn: parent
                                text: "Dismiss"
                                color: dismissCtxArea.containsMouse ? Theme.danger : Theme.textSecondary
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
                                    root.contextToastId = null;
                                    NotificationService.dismissEntry(toastCard.modelData);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
