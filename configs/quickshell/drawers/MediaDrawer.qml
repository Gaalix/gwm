import Quickshell
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    property bool open: false
    signal closeRequested()

    visible: open && Quickshell.screens.length > 0
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-media-drawer"

    onOpenChanged: {
        if (open) {
            drawerFocus.forceActiveFocus();
            focusTimer.restart();
        } else {
            focusTimer.stop();
        }
    }

    Timer {
        id: focusTimer
        interval: 10
        repeat: false
        onTriggered: {
            if (root.open)
                drawerFocus.forceActiveFocus();
        }
    }

    function focusActivePlayerWindow() {
        const hints = [];
        if (MediaService.desktopEntry && MediaService.desktopEntry.length > 0)
            hints.push(MediaService.desktopEntry.toLowerCase());
        if (MediaService.playerName && MediaService.playerName.length > 0)
            hints.push(MediaService.playerName.toLowerCase());
        if (MediaService.isSpotify)
            hints.push("spotify");

        for (let i = 0; i < GwmIpc.windows.length; i++) {
            const w = GwmIpc.windows[i];
            if (!w)
                continue;
            const hay = ((w.app_id || "") + " " + (w.title || "")).toLowerCase();
            for (let h = 0; h < hints.length; h++) {
                if (hints[h].length > 0 && hay.indexOf(hints[h]) !== -1) {
                    GwmIpc.focusWindow(w.id);
                    root.closeRequested();
                    return;
                }
            }
        }

        if (MediaService.activePlayer && MediaService.activePlayer.canRaise && typeof MediaService.activePlayer.raise === "function") {
            MediaService.activePlayer.raise();
            root.closeRequested();
        }
    }

    FocusScope {
        id: drawerFocus
        anchors.fill: parent
        focus: root.visible
        Keys.onEscapePressed: root.closeRequested()

        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }

        // Dedicated Center Media Popover anchored directly under MediaPill
        ClippingRectangle {
            id: card
            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + 8
            anchors.horizontalCenter: parent.horizontalCenter
            width: Math.min(368, parent.width - 24)
            height: Math.ceil(cardCol.implicitHeight) + 32
            radius: Theme.radiusLg
            color: Theme.bgSurface
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            // Subtle ambient album-art wash (pure QtQuick, no QtQuick.Effects)
            Image {
                visible: MediaService.hasPlayer && MediaService.artUrl.length > 0
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.right: parent.right
                height: 150
                source: MediaService.artUrl
                fillMode: Image.PreserveAspectCrop
                asynchronous: true
                opacity: 0.14
            }

            Rectangle {
                visible: MediaService.hasPlayer && MediaService.artUrl.length > 0
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.right: parent.right
                height: 156
                gradient: Gradient {
                    GradientStop { position: 0.0; color: Qt.rgba(13 / 255, 13 / 255, 16 / 255, 0.35) }
                    GradientStop { position: 0.72; color: Qt.rgba(13 / 255, 13 / 255, 16 / 255, 0.92) }
                    GradientStop { position: 1.0; color: Theme.bgSurface }
                }
            }

            MouseArea {
                anchors.fill: parent
                onClicked: mouse => mouse.accepted = true
            }

            ColumnLayout {
                id: cardCol
                anchors.fill: parent
                anchors.margins: 16
                spacing: 14

                // Optional subtle player selector when >1 MPRIS players exist
                Row {
                    visible: MediaService.players.length > 1
                    Layout.fillWidth: true
                    spacing: 6

                    Repeater {
                        model: MediaService.players

                        delegate: Rectangle {
                            id: pChip
                            required property var modelData
                            readonly property bool selected: modelData === MediaService.activePlayer

                            height: 22
                            width: pChipLbl.implicitWidth + 14
                            radius: Theme.radiusPill
                            color: selected ? Theme.accentSoft : Theme.bgHover

                            Text {
                                id: pChipLbl
                                anchors.centerIn: parent
                                text: pChip.modelData.identity || "Player"
                                color: pChip.selected ? Theme.accent : Theme.textSecondary
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                                font.weight: pChip.selected ? Font.Medium : Font.Normal
                            }

                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: MediaService.selectPlayer(pChip.modelData)
                            }
                        }
                    }
                }

                // Active Player Content
                ColumnLayout {
                    visible: MediaService.hasPlayer
                    Layout.fillWidth: true
                    spacing: 14

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 14

                        // Crisp Rounded Cover Art
                        ClippingRectangle {
                            implicitWidth: 84
                            implicitHeight: 84
                            radius: Theme.radiusMd
                            color: Theme.bgElevated
                            border.width: Theme.borderWidth
                            border.color: Theme.borderSubtle

                            Image {
                                id: coverImg
                                anchors.fill: parent
                                source: MediaService.artUrl
                                fillMode: Image.PreserveAspectCrop
                                asynchronous: true
                                mipmap: true
                                visible: source.toString().length > 0 && status === Image.Ready
                            }

                            Image {
                                visible: !coverImg.visible
                                anchors.centerIn: parent
                                source: Theme.svgIcon("music", Theme.textMuted, 1.6)
                                width: 28
                                height: 28
                                sourceSize: Qt.size(56, 56)
                                smooth: true
                            }
                        }

                        ColumnLayout {
                            Layout.fillWidth: true
                            Layout.alignment: Qt.AlignVCenter
                            spacing: 4

                            RowLayout {
                                Layout.fillWidth: true
                                spacing: 6

                                Text {
                                    Layout.fillWidth: true
                                    text: MediaService.playerName || "Media"
                                    color: MediaService.isSpotify ? Theme.accent : Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: 10
                                    font.weight: Font.Medium
                                    elide: Text.ElideRight
                                }

                                // Subtle Focus Player Icon Button
                                Rectangle {
                                    implicitWidth: 24
                                    implicitHeight: 24
                                    radius: Theme.radiusXs
                                    color: focusArea.containsMouse ? Theme.bgHover : "transparent"

                                    Image {
                                        anchors.centerIn: parent
                                        source: Theme.svgIcon(
                                            "monitor",
                                            focusArea.containsMouse ? Theme.textPrimary : Theme.textMuted
                                        )
                                        width: 13
                                        height: 13
                                        sourceSize: Qt.size(26, 26)
                                        smooth: true
                                    }

                                    MouseArea {
                                        id: focusArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: root.focusActivePlayerWindow()
                                    }
                                }
                            }

                            Text {
                                Layout.fillWidth: true
                                text: MediaService.trackTitle || "Unknown"
                                color: Theme.textPrimary
                                font.family: Theme.fontDisplay
                                font.pixelSize: Theme.fontSizeLg
                                font.weight: Font.DemiBold
                                elide: Text.ElideRight
                                maximumLineCount: 2
                                wrapMode: Text.WordWrap
                            }

                            Text {
                                Layout.fillWidth: true
                                visible: MediaService.trackArtist.length > 0
                                text: MediaService.trackArtist
                                color: Theme.textSecondary
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeSm
                                elide: Text.ElideRight
                            }
                        }
                    }

                    // Slim Interactive Scrubber + Mono Timestamps
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 4

                        Item {
                            Layout.fillWidth: true
                            implicitHeight: 14

                            Rectangle {
                                anchors.left: parent.left
                                anchors.right: parent.right
                                anchors.verticalCenter: parent.verticalCenter
                                height: 4
                                radius: 2
                                color: Theme.bgActive

                                Rectangle {
                                    width: parent.width * MediaService.progress
                                    height: parent.height
                                    radius: 2
                                    color: Theme.accent
                                }
                            }

                            Rectangle {
                                visible: MediaService.length > 0 && (scrubArea.containsMouse || scrubArea.pressed)
                                x: Math.max(0, Math.min(parent.width - width, parent.width * MediaService.progress - width / 2))
                                anchors.verticalCenter: parent.verticalCenter
                                width: 10
                                height: 10
                                radius: 5
                                color: Theme.textPrimary
                            }

                            MouseArea {
                                id: scrubArea
                                anchors.fill: parent
                                hoverEnabled: true
                                enabled: MediaService.canSeek && MediaService.length > 0
                                cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor

                                function applySeek(mx) {
                                    if (width <= 0)
                                        return;
                                    MediaService.seekRatio(Math.max(0.0, Math.min(1.0, mx / width)));
                                }

                                onPressed: mouse => applySeek(mouse.x)
                                onPositionChanged: mouse => {
                                    if (pressed)
                                        applySeek(mouse.x);
                                }
                            }
                        }

                        RowLayout {
                            Layout.fillWidth: true

                            Text {
                                text: MediaService.formatTime(MediaService.position)
                                color: Theme.textMuted
                                font.family: Theme.fontMono
                                font.pixelSize: Theme.fontSizeXs
                            }

                            Item { Layout.fillWidth: true }

                            Text {
                                text: MediaService.formatTime(MediaService.length)
                                color: Theme.textMuted
                                font.family: Theme.fontMono
                                font.pixelSize: Theme.fontSizeXs
                            }
                        }
                    }

                    // Clean Transport Controls
                    RowLayout {
                        Layout.alignment: Qt.AlignHCenter
                        spacing: 18

                        TransportIconBtn {
                            iconName: "prev"
                            enabled: MediaService.canGoPrevious
                            onClicked: MediaService.previous()
                        }

                        Rectangle {
                            implicitWidth: 40
                            implicitHeight: 40
                            radius: 20
                            color: playHeroArea.containsMouse ? Theme.accentHover : Theme.accent
                            opacity: MediaService.canTogglePlaying ? 1.0 : 0.4

                            Behavior on color {
                                ColorAnimation { duration: Theme.animFast }
                            }

                            Image {
                                anchors.centerIn: parent
                                anchors.horizontalCenterOffset: MediaService.isPlaying ? 0 : 1
                                source: Theme.svgIcon(
                                    MediaService.isPlaying ? "pause" : "play",
                                    Theme.textOnAccent
                                )
                                width: 16
                                height: 16
                                sourceSize: Qt.size(32, 32)
                                smooth: true
                            }

                            MouseArea {
                                id: playHeroArea
                                anchors.fill: parent
                                hoverEnabled: true
                                enabled: MediaService.canTogglePlaying
                                cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
                                onClicked: MediaService.playPause()
                            }
                        }

                        TransportIconBtn {
                            iconName: "next"
                            enabled: MediaService.canGoNext
                            onClicked: MediaService.next()
                        }
                    }

                    // Hairline + Compact Spotify / Master PipeWire Volume Row
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    RowLayout {
                        id: volRow

                        readonly property var targetNode: (MediaService.isSpotify && AudioService.spotifyStream)
                            ? AudioService.spotifyStream
                            : AudioService.defaultSink
                        readonly property bool isSpotifyNode: targetNode !== null && targetNode === AudioService.spotifyStream
                        readonly property real nodeVol: (targetNode && targetNode.audio && isFinite(targetNode.audio.volume))
                            ? targetNode.audio.volume
                            : AudioService.volume
                        readonly property bool nodeMuted: (targetNode && targetNode.audio)
                            ? !!targetNode.audio.muted
                            : AudioService.muted
                        readonly property int nodePct: Math.round(nodeVol * 100)
                        readonly property real clamped: Math.max(0.0, Math.min(1.0, isFinite(nodeVol) ? nodeVol : 0.0))

                        Layout.fillWidth: true
                        spacing: 10

                        Rectangle {
                            implicitWidth: 26
                            implicitHeight: 26
                            radius: Theme.radiusXs
                            color: volMuteArea.containsMouse ? Theme.bgHover : "transparent"

                            Image {
                                anchors.centerIn: parent
                                source: Theme.svgIcon(
                                    volRow.nodeMuted
                                        ? "volume-mute"
                                        : (volRow.nodePct < 34 ? "volume-low" : (volRow.nodePct < 67 ? "volume-medium" : "volume-high")),
                                    volRow.nodeMuted ? Theme.textMuted : Theme.textSecondary
                                )
                                width: 15
                                height: 15
                                sourceSize: Qt.size(30, 30)
                                smooth: true
                            }

                            MouseArea {
                                id: volMuteArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: {
                                    if (volRow.isSpotifyNode) {
                                        AudioService.toggleNodeMute(volRow.targetNode);
                                    } else {
                                        AudioService.toggleMute();
                                    }
                                }
                            }
                        }

                        Item {
                            Layout.fillWidth: true
                            implicitHeight: 16

                            Rectangle {
                                anchors.left: parent.left
                                anchors.right: parent.right
                                anchors.verticalCenter: parent.verticalCenter
                                height: 4
                                radius: 2
                                color: Theme.bgActive

                                Rectangle {
                                    width: parent.width * volRow.clamped
                                    height: parent.height
                                    radius: 2
                                    color: volRow.nodeMuted ? Theme.textMuted : Theme.accent
                                }
                            }

                            Rectangle {
                                visible: volSliderArea.containsMouse || volSliderArea.pressed
                                x: Math.max(0, Math.min(parent.width - width, parent.width * volRow.clamped - width / 2))
                                anchors.verticalCenter: parent.verticalCenter
                                width: 10
                                height: 10
                                radius: 5
                                color: Theme.textPrimary
                            }

                            MouseArea {
                                id: volSliderArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor

                                function setFromX(mx) {
                                    if (width <= 0)
                                        return;
                                    const v = Math.max(0.0, Math.min(1.0, mx / width));
                                    if (volRow.isSpotifyNode) {
                                        AudioService.setNodeVolume(volRow.targetNode, v);
                                    } else {
                                        AudioService.setVolume(v);
                                    }
                                }

                                onPressed: mouse => setFromX(mouse.x)
                                onPositionChanged: mouse => {
                                    if (pressed)
                                        setFromX(mouse.x);
                                }
                                onWheel: wheel => {
                                    const d = wheel.angleDelta.y > 0 ? 0.05 : -0.05;
                                    if (volRow.isSpotifyNode) {
                                        AudioService.adjustNodeVolume(volRow.targetNode, d);
                                    } else {
                                        AudioService.adjustVolume(d);
                                    }
                                }
                            }
                        }

                        Text {
                            text: volRow.nodeMuted ? "0%" : (volRow.nodePct + "%")
                            color: volRow.nodeMuted ? Theme.textMuted : Theme.textSecondary
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeXs
                            Layout.preferredWidth: 34
                            horizontalAlignment: Text.AlignRight
                        }
                    }
                }

                // Quiet Empty State (centered horizontally and vertically)
                Item {
                    visible: !MediaService.hasPlayer
                    Layout.fillWidth: true
                    implicitHeight: 120

                    Column {
                        anchors.centerIn: parent
                        spacing: 10

                        Image {
                            anchors.horizontalCenter: parent.horizontalCenter
                            source: Theme.svgIcon("music", Theme.textMuted, 1.6)
                            width: 24
                            height: 24
                            sourceSize: Qt.size(48, 48)
                            smooth: true
                        }

                        Text {
                            anchors.horizontalCenter: parent.horizontalCenter
                            text: "No Media"
                            color: Theme.textSecondary
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeSm
                            font.weight: Font.Medium
                        }

                        Rectangle {
                            anchors.horizontalCenter: parent.horizontalCenter
                            width: spotLbl.implicitWidth + 24
                            height: 28
                            radius: Theme.radiusSm
                            color: spotArea.containsMouse ? Theme.bgActive : Theme.bgHover
                            border.width: Theme.borderWidth
                            border.color: Theme.borderSubtle

                            Text {
                                id: spotLbl
                                anchors.centerIn: parent
                                text: "Spotify"
                                color: Theme.textPrimary
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeSm
                                font.weight: Font.Medium
                            }

                            MouseArea {
                                id: spotArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: {
                                    Quickshell.execDetached(["spotify"]);
                                    root.closeRequested();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    component TransportIconBtn: Rectangle {
        id: tb
        property string iconName: ""
        signal clicked()

        implicitWidth: 34
        implicitHeight: 34
        radius: 17
        color: tbArea.containsMouse && enabled ? Theme.bgHover : Theme.bgHoverTransparent
        opacity: enabled ? 1.0 : 0.35

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Image {
            anchors.centerIn: parent
            source: Theme.svgIcon(
                tb.iconName,
                tbArea.containsMouse && tb.enabled ? Theme.textPrimary : Theme.textSecondary
            )
            width: 16
            height: 16
            sourceSize: Qt.size(32, 32)
            smooth: true
        }

        MouseArea {
            id: tbArea
            anchors.fill: parent
            hoverEnabled: true
            enabled: tb.enabled
            cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
            onClicked: tb.clicked()
        }
    }
}
