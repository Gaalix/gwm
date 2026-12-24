import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    property var primaryScreen: null
    property var secondaryScreen: null

    property bool shown: false
    property string osdKind: "volume"          // "volume" | "mute" | "media"
    property int osdValue: 0                   // 0..150, or -1
    property bool osdMuted: false
    property string osdLabel: ""
    property string requestedOutput: "DP-1"

    property bool _audioInitialized: false
    property int _lastAudioPercent: -1
    property bool _lastAudioMuted: false

    readonly property bool primaryOutputRequested: !requestedOutput || requestedOutput.length === 0
        || requestedOutput === "DP-1"

    // Gaming-guard routing: whenever DP-1 has a fullscreen window, route to HDMI-A-1.
    readonly property var targetScreen: {
        if (HyprIpc.dp1HasFullscreen)
            return secondaryScreen || primaryScreen;
        if (!primaryOutputRequested)
            return secondaryScreen || primaryScreen;
        return primaryScreen || secondaryScreen;
    }

    screen: root.targetScreen
    visible: (root.shown || pill.opacity > 0.01) && root.targetScreen !== null
    color: "transparent"

    anchors {
        bottom: true
    }

    margins {
        bottom: 44
    }

    implicitWidth: pill.implicitWidth + 8
    implicitHeight: pill.implicitHeight + 16

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:osd"
    exclusionMode: ExclusionMode.Ignore

    readonly property bool isMedia: osdKind === "media"
    readonly property bool isMutedState: !isMedia && (osdMuted || osdKind === "mute")
    readonly property int effectivePercent: osdValue >= 0 ? osdValue : AudioService.volumePercent
    readonly property bool isOverdrive: !isMedia && !isMutedState && effectivePercent > 100

    readonly property real progressFraction: {
        if (isMedia) {
            if (osdValue >= 0)
                return Math.max(0.0, Math.min(1.0, osdValue / 100.0));
            // osdValue < 0 means "no explicit value": show live MediaService progress.
            return MediaService.hasPlayer ? MediaService.progress : 0.0;
        }
        if (isMutedState)
            return 0.0;
        return Math.max(0.0, Math.min(1.0, effectivePercent / 100.0));
    }

    readonly property string svgIconName: {
        if (isMedia) {
            const lower = (osdLabel || "").toLowerCase();
            if (lower.indexOf("next") !== -1)
                return "next";
            if (lower.indexOf("prev") !== -1)
                return "prev";
            if (lower.indexOf("pause") !== -1)
                return "pause";
            if (lower.indexOf("play") !== -1)
                return "play";
            return MediaService.isPlaying ? "play" : "pause";
        }
        if (isMutedState || effectivePercent <= 0)
            return "volume-mute";
        if (effectivePercent < 34)
            return "volume-low";
        if (effectivePercent < 67)
            return "volume-medium";
        return "volume-high";
    }

    readonly property color iconColor: {
        if (isMutedState)
            return Theme.danger;
        if (isMedia)
            return Theme.accent;
        if (isOverdrive)
            return Theme.warning;
        return Theme.textPrimary;
    }

    readonly property string mediaTitle: {
        if (osdLabel && osdLabel.length > 0)
            return osdLabel;
        if (MediaService.hasPlayer && MediaService.trackTitle.length > 0)
            return MediaService.trackTitle;
        return MediaService.isPlaying ? "Playing" : "Paused";
    }

    readonly property string percentText: {
        return isMutedState ? "Muted" : (effectivePercent + "%");
    }

    TextMetrics {
        id: osdReadoutMetrics
        font.family: Theme.fontMono
        font.pixelSize: Theme.fontSizeSm
        font.weight: Font.Medium
        text: "Muted"
    }

    function showOsd(kind, value, muted, label, targetOutput) {
        osdKind = (kind && kind.length > 0) ? String(kind).toLowerCase() : "volume";
        osdValue = (typeof value === "number" && value >= 0) ? value : -1;
        osdMuted = !!muted;
        osdLabel = (label !== undefined && label !== null) ? String(label) : "";
        requestedOutput = (targetOutput && targetOutput.length > 0)
            ? targetOutput
            : (HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1"));
        shown = true;
        hideTimer.restart();
    }

    Timer {
        id: hideTimer
        interval: 1800
        repeat: false
        onTriggered: root.shown = false
    }

    Timer {
        id: audioSettleTimer
        interval: 1500
        running: true
        repeat: false
        onTriggered: {
            root._lastAudioPercent = AudioService.volumePercent;
            root._lastAudioMuted = AudioService.muted;
            root._audioInitialized = true;
        }
    }

    Connections {
        target: HyprIpc

        function onOsdRequested(kind, value, muted, label, targetOutput) {
            const normalized = (kind && kind.length > 0) ? String(kind).toLowerCase() : "volume";
            if (normalized === "volume" || normalized === "mute") {
                const useLive = !(typeof value === "number" && value >= 0);
                const percent = useLive ? AudioService.volumePercent : value;
                const mutedState = useLive
                    ? AudioService.muted
                    : (normalized === "mute" ? true : !!muted);
                // Sync last-seen state so AudioService handlers don't re-show a duplicate OSD.
                root._lastAudioPercent = AudioService.volumePercent;
                root._lastAudioMuted = AudioService.muted;
                root.showOsd(mutedState ? "mute" : "volume", percent, mutedState, label, targetOutput);
                return;
            }
            root.showOsd(kind, value, muted, label, targetOutput);
        }
    }

    Connections {
        target: AudioService

        function onVolumePercentChanged() {
            if (!root._audioInitialized)
                return;
            if (AudioService.volumePercent === root._lastAudioPercent)
                return;
            root._lastAudioPercent = AudioService.volumePercent;
            root.showOsd(
                AudioService.muted ? "mute" : "volume",
                AudioService.volumePercent,
                AudioService.muted,
                "",
                HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1")
            );
        }

        function onMutedChanged() {
            if (!root._audioInitialized)
                return;
            if (AudioService.muted === root._lastAudioMuted)
                return;
            root._lastAudioMuted = AudioService.muted;
            root.showOsd(
                AudioService.muted ? "mute" : "volume",
                AudioService.volumePercent,
                AudioService.muted,
                "",
                HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1")
            );
        }
    }

    Rectangle {
        id: pill
        anchors.centerIn: parent
        implicitWidth: root.isMedia ? 264 : 244
        implicitHeight: 44
        radius: Theme.radiusLg
        color: Theme.bgElevated
        border.width: Theme.borderWidth
        border.color: Theme.borderDefault
        opacity: root.shown ? 1.0 : 0.0

        transform: Translate {
            y: root.shown ? 0 : 8
            Behavior on y {
                NumberAnimation {
                    duration: Theme.animNormal
                    easing.type: Easing.OutCubic
                }
            }
        }

        Behavior on opacity {
            NumberAnimation {
                duration: Theme.animFast
                easing.type: Easing.OutCubic
            }
        }

        RowLayout {
            anchors {
                fill: parent
                leftMargin: 14
                rightMargin: Theme.spacingLg
            }
            spacing: Theme.spacingMd

            Image {
                Layout.preferredWidth: 18
                Layout.preferredHeight: 18
                source: Theme.svgIcon(root.svgIconName, root.iconColor)
                sourceSize: Qt.size(36, 36)
                smooth: true
            }

            // Volume / Mute: slim 5px rounded track
            Rectangle {
                visible: !root.isMedia
                Layout.fillWidth: true
                Layout.preferredHeight: 5
                radius: Theme.radiusPill
                color: Theme.bgActive
                clip: true

                Rectangle {
                    anchors {
                        left: parent.left
                        top: parent.top
                        bottom: parent.bottom
                    }
                    width: Math.max(0, Math.round(parent.width * root.progressFraction))
                    radius: Theme.radiusPill
                    color: root.isMutedState
                        ? Theme.textMuted
                        : (root.isOverdrive ? Theme.warning : Theme.accent)

                    Behavior on width {
                        NumberAnimation {
                            duration: Theme.animFast
                            easing.type: Easing.OutCubic
                        }
                    }
                }
            }

            // Volume / Mute: right-aligned tabular mono percentage or Muted state
            Text {
                visible: !root.isMedia
                Layout.preferredWidth: Math.max(48, Math.ceil(Math.max(osdReadoutMetrics.width, osdReadoutMetrics.advanceWidth)))
                horizontalAlignment: Text.AlignRight
                text: root.percentText
                font.family: Theme.fontMono
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Medium
                color: root.isMutedState
                    ? Theme.danger
                    : (root.isOverdrive ? Theme.warning : Theme.textSecondary)
            }

            // Media: concise single-line title (+ whisper-thin progress when available)
            ColumnLayout {
                visible: root.isMedia
                Layout.fillWidth: true
                spacing: 5

                Text {
                    Layout.fillWidth: true
                    text: root.mediaTitle
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeSm
                    font.weight: Font.Medium
                    color: Theme.textPrimary
                    elide: Text.ElideRight
                    maximumLineCount: 1
                }

                Rectangle {
                    visible: root.progressFraction > 0
                    Layout.fillWidth: true
                    Layout.preferredHeight: 3
                    radius: Theme.radiusPill
                    color: Theme.bgActive
                    clip: true

                    Rectangle {
                        anchors {
                            left: parent.left
                            top: parent.top
                            bottom: parent.bottom
                        }
                        width: Math.max(0, Math.round(parent.width * root.progressFraction))
                        radius: Theme.radiusPill
                        color: Theme.accent
                    }
                }
            }
        }
    }
}
