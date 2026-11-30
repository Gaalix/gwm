import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

Rectangle {
    id: root

    property bool active: false
    property real maxWidth: 340
    signal clicked()

    readonly property bool hasMedia: MediaService.hasPlayer
    readonly property bool showPlayBtn: hasMedia && MediaService.canTogglePlaying
    readonly property string trackLabel: {
        if (!hasMedia)
            return "";
        const title = MediaService.trackTitle || "Unknown";
        const artist = MediaService.trackArtist || "";
        return artist.length > 0 ? (title + " \u2014 " + artist) : title;
    }

    implicitHeight: 26
    implicitWidth: hasMedia
        ? Math.max(64, Math.min(maxWidth, pillRow.implicitWidth + pillRow.anchors.leftMargin + pillRow.anchors.rightMargin))
        : 0
    radius: Theme.radiusXs
    color: active
        ? (pillMouse.containsPress
            ? Theme.accentSoftPressed
            : (pillMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
        : (pillMouse.containsPress
            ? Theme.bgPressed
            : (pillMouse.containsMouse ? Theme.bgSurfaceHover : "transparent"))

    Behavior on color {
        ColorAnimation { duration: Theme.animFast }
    }

    MouseArea {
        id: pillMouse
        anchors.fill: parent
        enabled: root.hasMedia
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor

        onClicked: root.clicked()

        onWheel: wheel => {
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
        anchors.leftMargin: Theme.spacingSm
        anchors.rightMargin: root.showPlayBtn ? Theme.spacingXs : Theme.spacingSm
        spacing: 6

        // 18x18 Rounded Album Art or crisp Lucide music vector
        Item {
            Layout.alignment: Qt.AlignVCenter
            implicitWidth: 18
            implicitHeight: 18

            ClippingRectangle {
                anchors.fill: parent
                radius: 4
                color: "transparent"
                visible: artImg.visible

                Image {
                    id: artImg
                    anchors.fill: parent
                    source: root.hasMedia ? MediaService.artUrl : ""
                    fillMode: Image.PreserveAspectCrop
                    asynchronous: true
                    mipmap: true
                    visible: root.hasMedia && source.toString().length > 0 && status === Image.Ready
                }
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
                width: 14
                height: 14
                sourceSize: Qt.size(28, 28)
                smooth: true
            }
        }

        Text {
            Layout.fillWidth: true
            Layout.maximumWidth: Math.max(24, root.maxWidth - (root.showPlayBtn ? 68 : 44))
            Layout.alignment: Qt.AlignVCenter
            text: root.trackLabel
            color: root.active
                ? Theme.accent
                : (root.hasMedia ? Theme.textPrimary : Theme.textSecondary)
            font.family: Theme.fontSans
            font.pixelSize: Theme.fontSizeSm
            font.weight: root.hasMedia ? Font.Medium : Font.Normal
            elide: Text.ElideRight
        }

        // Inline Play/Pause icon button (>=24px hit area)
        IconButton {
            visible: root.showPlayBtn
            Layout.alignment: Qt.AlignVCenter
            iconName: MediaService.isPlaying ? "pause" : "play"
            size: 24
            iconSize: 11
            radius: 5
            active: MediaService.isPlaying
            elevated: false
            onClicked: MediaService.playPause()
        }
    }
}
