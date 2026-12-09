import Quickshell
import Quickshell.Services.Mpris
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

PanelWindow {
    id: root

    property bool open: false
    property bool keepMapped: false
    signal closeRequested()

    visible: (root.keepMapped || drawerCard.effectivelyVisible) && Quickshell.screens.length > 0
    color: "transparent"

    // Keep HDMI-A-1 surface persistently mapped (avoiding NVIDIA sync_file FD leaks on
    // wl_surface destroy/recreate) with an empty click-through input region when closed.
    mask: Region {
        x: 0
        y: 0
        width: root.open ? root.width : 0
        height: root.open ? root.height : 0
    }

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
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
        visible: drawerCard.effectivelyVisible
        focus: root.open
        Keys.onEscapePressed: root.closeRequested()

        MouseArea {
            anchors.fill: parent
            enabled: root.open
            onClicked: root.closeRequested()
        }

        // Dedicated Center Media Popover anchored directly under MediaPill
        DrawerSurface {
            id: drawerCard
            shown: root.open
            cardPadding: 0

            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + Theme.spacingSm
            anchors.horizontalCenter: parent.horizontalCenter
            width: Math.min(352, parent.width - 24)
            height: Math.ceil(cardCol.implicitHeight) + Theme.spacingMd * 2

            // Subtle ambient album-art wash (full-bleed inside DrawerSurface ClippingRectangle)
            Image {
                visible: MediaService.hasPlayer && MediaService.artUrl.length > 0
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.right: parent.right
                height: 148
                source: MediaService.artUrl
                fillMode: Image.PreserveAspectCrop
                asynchronous: true
                opacity: 0.16
            }

            Rectangle {
                visible: MediaService.hasPlayer && MediaService.artUrl.length > 0
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.right: parent.right
                height: 154
                gradient: Gradient {
                    GradientStop { position: 0.0; color: Theme.withAlpha(Theme.bgElevated, 0.32) }
                    GradientStop { position: 0.72; color: Theme.withAlpha(Theme.bgElevated, 0.92) }
                    GradientStop { position: 1.0; color: Theme.bgElevated }
                }
            }

            ColumnLayout {
                id: cardCol
                anchors.fill: parent
                anchors.margins: Theme.spacingMd
                spacing: Theme.spacingMd

                // Optional subtle player selector when >1 MPRIS players exist
                Row {
                    visible: MediaService.players.length > 1
                    Layout.fillWidth: true
                    spacing: Theme.spacingXs + 2

                    Repeater {
                        model: MediaService.players

                        delegate: Rectangle {
                            id: pChip
                            required property var modelData
                            readonly property bool selected: modelData === MediaService.activePlayer

                            height: 24
                            width: pChipLbl.implicitWidth + Theme.spacingMd + 2
                            radius: Theme.radiusPill
                            color: selected
                                ? (pChipArea.containsPress ? Theme.accentSoftPressed : (pChipArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
                                : (pChipArea.containsPress ? Theme.bgInteractivePressed : (pChipArea.containsMouse ? Theme.bgInteractiveHover : Theme.bgInteractive))

                            Behavior on color {
                                ColorAnimation { duration: Theme.animFast }
                            }

                            Text {
                                id: pChipLbl
                                anchors.centerIn: parent
                                text: pChip.modelData.identity || "Player"
                                color: pChip.selected
                                    ? Theme.accent
                                    : ((pChipArea.containsMouse || pChipArea.containsPress) ? Theme.textPrimary : Theme.textSecondary)
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                                font.weight: pChip.selected ? Font.Medium : Font.Normal
                            }

                            MouseArea {
                                id: pChipArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: MediaService.selectPlayer(pChip.modelData)
                            }
                        }
                    }
                }

                // Active Player Content (Tight Obsidian Card — no duplicate volume slider)
                ColumnLayout {
                    visible: MediaService.hasPlayer
                    Layout.fillWidth: true
                    spacing: Theme.spacingSm + 2

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: Theme.spacingMd

                        // Rounded Cover Art (click focuses active player)
                        ClippingRectangle {
                            implicitWidth: 80
                            implicitHeight: 80
                            radius: Theme.radiusSm
                            color: Theme.bgInteractive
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
                                width: 26
                                height: 26
                                sourceSize: Qt.size(52, 52)
                                smooth: true
                            }

                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: root.focusActivePlayerWindow()
                            }
                        }

                        ColumnLayout {
                            Layout.fillWidth: true
                            Layout.alignment: Qt.AlignVCenter
                            spacing: 3

                            RowLayout {
                                Layout.fillWidth: true
                                spacing: Theme.spacingXs + 2

                                Text {
                                    Layout.fillWidth: true
                                    text: MediaService.playerName || "Media"
                                    color: MediaService.isSpotify ? Theme.accent : Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: Theme.fontSizeXs
                                    font.weight: Font.Medium
                                    elide: Text.ElideRight
                                }

                                // Focus / Raise Player Window button
                                IconButton {
                                    iconName: "external-link"
                                    size: 24
                                    iconSize: 13
                                    elevated: true
                                    tooltip: "Focus " + (MediaService.playerName || "player")
                                    onClicked: root.focusActivePlayerWindow()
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

                                MouseArea {
                                    anchors.fill: parent
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: root.focusActivePlayerWindow()
                                }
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

                    // Tight Interactive Scrubber + Mono Timestamps
                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.topMargin: 2
                        spacing: 0

                        Slider {
                            Layout.fillWidth: true
                            value: MediaService.progress
                            trackHeight: 4
                            interactive: MediaService.canSeek && MediaService.length > 0
                            onSeekValue: v => MediaService.seekRatio(v)
                        }

                        RowLayout {
                            Layout.fillWidth: true
                            Layout.topMargin: -2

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

                    // Centered Transport Row (Shuffle + Prev + Play/Pause Hero + Next + Repeat)
                    RowLayout {
                        Layout.alignment: Qt.AlignHCenter
                        Layout.topMargin: 2
                        spacing: Theme.spacingMd

                        IconButton {
                            visible: MediaService.shuffleSupported
                            iconName: "shuffle"
                            size: 30
                            iconSize: 14
                            radius: Theme.radiusPill
                            active: MediaService.shuffle
                            elevated: true
                            tooltip: MediaService.shuffle ? "Shuffle On" : "Shuffle Off"
                            onClicked: MediaService.toggleShuffle()
                        }

                        IconButton {
                            iconName: "prev"
                            size: 34
                            iconSize: 16
                            radius: Theme.radiusPill
                            elevated: true
                            enabled: MediaService.canGoPrevious
                            onClicked: MediaService.previous()
                        }

                        Rectangle {
                            implicitWidth: 40
                            implicitHeight: 40
                            radius: 20
                            color: playHeroArea.containsPress
                                ? Theme.accent
                                : (playHeroArea.containsMouse ? Theme.accentHover : Theme.accent)
                            scale: playHeroArea.containsPress ? 0.94 : 1.0
                            opacity: MediaService.canTogglePlaying ? 1.0 : 0.4

                            Behavior on color {
                                ColorAnimation { duration: Theme.animFast }
                            }

                            Behavior on scale {
                                NumberAnimation { duration: Theme.animFast; easing.type: Easing.OutCubic }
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

                        IconButton {
                            iconName: "next"
                            size: 34
                            iconSize: 16
                            radius: Theme.radiusPill
                            elevated: true
                            enabled: MediaService.canGoNext
                            onClicked: MediaService.next()
                        }

                        IconButton {
                            visible: MediaService.loopSupported
                            iconName: MediaService.loopState === MprisLoopState.Track ? "repeat-one" : "repeat"
                            size: 30
                            iconSize: 14
                            radius: Theme.radiusPill
                            active: MediaService.loopState !== MprisLoopState.None
                            elevated: true
                            tooltip: MediaService.loopState === MprisLoopState.Track
                                ? "Repeat Track"
                                : (MediaService.loopState === MprisLoopState.Playlist ? "Repeat Playlist" : "Repeat Off")
                            onClicked: MediaService.cycleLoopState()
                        }
                    }
                }

                // Quiet Empty State (centered horizontally and vertically)
                Item {
                    visible: !MediaService.hasPlayer
                    Layout.fillWidth: true
                    implicitHeight: 112

                    Column {
                        anchors.centerIn: parent
                        spacing: Theme.spacingSm + 2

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
                            width: spotLbl.implicitWidth + Theme.spacingLg + Theme.spacingSm
                            height: 28
                            radius: Theme.radiusXs
                            color: spotArea.containsPress
                                ? Theme.bgInteractivePressed
                                : (spotArea.containsMouse ? Theme.bgInteractiveHover : Theme.bgInteractive)
                            border.width: Theme.borderWidth
                            border.color: Theme.borderSubtle

                            Behavior on color {
                                ColorAnimation { duration: Theme.animFast }
                            }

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
}
