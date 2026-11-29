import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

Rectangle {
    id: root

    property bool active: false
    property real maxWidth: 340
    signal clicked()

    readonly property bool hasMedia: MediaService.hasPlayer
    readonly property string trackLabel: {
        if (!hasMedia)
            return "Media";
        const title = MediaService.trackTitle || "Unknown";
        const artist = MediaService.trackArtist || "";
        return artist.length > 0 ? (title + " \u2014 " + artist) : title;
    }

    implicitHeight: 26
    implicitWidth: Math.max(64, Math.min(maxWidth, pillRow.implicitWidth + 14))
    radius: Theme.radiusXs
    color: active
        ? (pillMouse.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
        : (pillMouse.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

    Behavior on color {
        ColorAnimation { duration: Theme.animFast }
    }

    MouseArea {
        id: pillMouse
        anchors.fill: parent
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
        anchors.fill: parent
        anchors.leftMargin: 7
        anchors.rightMargin: 7
        spacing: 7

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
                    visible: source.toString().length > 0 && status === Image.Ready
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
            Layout.maximumWidth: Math.max(24, root.maxWidth - (root.hasMedia && MediaService.canTogglePlaying ? 68 : 42))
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

        // Inline Play/Pause icon button
        Rectangle {
            visible: root.hasMedia && MediaService.canTogglePlaying
            Layout.alignment: Qt.AlignVCenter
            implicitWidth: 20
            implicitHeight: 20
            radius: 5
            color: playMouse.containsMouse ? Theme.bgActive : Theme.bgHoverTransparent

            Behavior on color {
                ColorAnimation { duration: Theme.animFast }
            }

            Image {
                anchors.centerIn: parent
                source: Theme.svgIcon(
                    MediaService.isPlaying ? "pause" : "play",
                    MediaService.isPlaying || playMouse.containsMouse ? Theme.accent : Theme.textSecondary
                )
                width: 11
                height: 11
                sourceSize: Qt.size(22, 22)
                smooth: true
            }

            MouseArea {
                id: playMouse
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: mouse => {
                    mouse.accepted = true;
                    MediaService.playPause();
                }
            }
        }
    }
}
