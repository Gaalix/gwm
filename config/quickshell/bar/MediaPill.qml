import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

// Contained Obsidian Bar Media Pill: 18x18 cover art + two-tone Title · Artist + micro progress line + play/pause
Rectangle {
    id: root

    property bool active: false
    property real maxWidth: 340
    signal clicked()

    readonly property bool hasMedia: MediaService.hasPlayer
    readonly property bool showPlayBtn: hasMedia && MediaService.canTogglePlaying
    readonly property string trackTitle: hasMedia ? (MediaService.trackTitle || "Unknown") : ""
    readonly property string trackArtist: hasMedia ? (MediaService.trackArtist || "") : ""
    readonly property bool showArtist: trackArtist.length > 0 && root.maxWidth >= 200
    readonly property bool hasProgress: hasMedia && MediaService.length > 0 && MediaService.progress > 0

    implicitHeight: 26
    implicitWidth: hasMedia
        ? Math.max(88, Math.min(maxWidth, pillRow.implicitWidth + pillRow.anchors.leftMargin + pillRow.anchors.rightMargin))
        : 0
    radius: Theme.radiusXs
    clip: true

    color: active
        ? (pillMouse.containsPress
            ? Theme.accentSoftPressed
            : (pillMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
        : (pillMouse.containsPress
            ? Theme.bgPressed
            : (pillMouse.containsMouse ? Theme.bgElevatedHover : Theme.bgElevated))

    border.width: Theme.borderWidth
    border.color: active
        ? Theme.accentMuted
        : (pillMouse.containsMouse ? Theme.borderDefault : Theme.borderSubtle)

    Behavior on color {
        ColorAnimation { duration: Theme.animFast }
    }

    Behavior on border.color {
        ColorAnimation { duration: Theme.animFast }
    }

    MouseArea {
        id: pillMouse
        anchors.fill: parent
        enabled: root.hasMedia
        hoverEnabled: true
        acceptedButtons: Qt.LeftButton | Qt.MiddleButton
        cursorShape: Qt.PointingHandCursor

        onClicked: mouse => {
            if (mouse.button === Qt.MiddleButton) {
                MediaService.playPause();
            } else {
                root.clicked();
            }
        }

        onWheel: wheel => {
            if (wheel.angleDelta.y === 0)
                return;
            const step = wheel.angleDelta.y > 0 ? 0.05 : -0.05;
            if (MediaService.isSpotify && AudioService.spotifyStream) {
                AudioService.adjustNodeVolume(AudioService.spotifyStream, step);
            } else {
                AudioService.adjustVolume(step);
            }
        }
    }

    RowLayout {
        id: pillRow
        visible: root.hasMedia
        anchors.fill: parent
        anchors.leftMargin: 5
        anchors.rightMargin: root.showPlayBtn ? 3 : Theme.spacingSm
        spacing: 7

        // 18x18 Rounded Album Art (never gate parent ClippingRectangle on child's effective visible!)
        ClippingRectangle {
            Layout.alignment: Qt.AlignVCenter
            implicitWidth: 18
            implicitHeight: 18
            radius: 4
            color: Theme.bgInteractive

            Image {
                id: artImg
                anchors.fill: parent
                source: root.hasMedia ? MediaService.artUrl : ""
                fillMode: Image.PreserveAspectCrop
                asynchronous: true
                mipmap: true
                visible: root.hasMedia && source.toString().length > 0 && status === Image.Ready
            }

            Image {
                visible: !artImg.visible
                anchors.centerIn: parent
                source: Theme.svgIcon(
                    "music",
                    root.active || (root.hasMedia && MediaService.isPlaying)
                        ? Theme.accent
                        : Theme.textSecondary
                )
                width: 12
                height: 12
                sourceSize: Qt.size(24, 24)
                smooth: true
            }
        }

        // Two-Tone Track Title · Artist readout
        RowLayout {
            Layout.fillWidth: true
            Layout.maximumWidth: Math.max(40, root.maxWidth - (root.showPlayBtn ? 64 : 38))
            Layout.alignment: Qt.AlignVCenter
            spacing: 5

            Text {
                id: titleTxt
                Layout.fillWidth: !root.showArtist
                Layout.maximumWidth: root.showArtist
                    ? Math.max(56, Math.round((root.maxWidth - (root.showPlayBtn ? 64 : 38)) * 0.62))
                    : Math.max(40, root.maxWidth - (root.showPlayBtn ? 64 : 38))
                Layout.alignment: Qt.AlignVCenter
                text: root.trackTitle
                color: root.active ? Theme.accent : Theme.textPrimary
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Medium
                elide: Text.ElideRight
            }

            Text {
                visible: root.showArtist
                Layout.alignment: Qt.AlignVCenter
                text: "\u00B7"
                color: Theme.textMuted
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Bold
            }

            Text {
                visible: root.showArtist
                Layout.fillWidth: true
                Layout.alignment: Qt.AlignVCenter
                text: root.trackArtist
                color: root.active ? Theme.withAlpha(Theme.accent, 0.8) : Theme.textSecondary
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Normal
                elide: Text.ElideRight
            }
        }

        // Inline Play/Pause icon button (>=24px hit target)
        IconButton {
            visible: root.showPlayBtn
            Layout.alignment: Qt.AlignVCenter
            iconName: MediaService.isPlaying ? "pause" : "play"
            size: 24
            iconSize: 11
            radius: 5
            active: MediaService.isPlaying
            elevated: true
            onClicked: MediaService.playPause()
        }
    }

    // Ultra-thin 1.5px progress hairline along bottom edge of pill
    Rectangle {
        visible: root.hasProgress
        anchors.left: parent.left
        anchors.bottom: parent.bottom
        height: 1.5
        width: Math.max(0, Math.round(parent.width * MediaService.progress))
        color: MediaService.isPlaying ? Theme.accent : Theme.textMuted
        opacity: MediaService.isPlaying ? 0.9 : 0.45

        Behavior on width {
            NumberAnimation { duration: Theme.animSlow; easing.type: Easing.OutCubic }
        }
    }
}
