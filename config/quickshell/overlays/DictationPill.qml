import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

// Floating Obsidian dictation indicator pill.
// - Top-center on primary DP-1 at idle/desktop.
// - Gaming-guarded to secondary HDMI-A-1 (clearing MissionControlBar) whenever DP-1 has a fullscreen window,
//   leaving DP-1 Direct Scanout untouched during gaming.
// - Completely unmapped when idle (`visible: false`) to preserve zero-chrome & Direct Scanout on DP-1.
PanelWindow {
    id: root

    property var primaryScreen: null
    property var secondaryScreen: null

    // Preserve last active state during fade-out so the pill never flickers between states while closing.
    property string displayState: "recording"

    readonly property bool isRecording: displayState === "recording"
    readonly property color stateColor: isRecording ? Theme.danger : Theme.accent

    // Gaming-guard routing: whenever DP-1 has a fullscreen window, route to HDMI-A-1.
    readonly property var targetScreen: HyprIpc.dp1HasFullscreen
        ? (secondaryScreen || primaryScreen)
        : (primaryScreen || secondaryScreen)

    // Offset beneath MissionControlBar whenever rendering on the secondary (bar) output.
    readonly property bool targetHasTopBar: targetScreen !== null && targetScreen === secondaryScreen

    screen: root.targetScreen
    visible: (DictationService.active || pill.opacity > 0.01) && root.targetScreen !== null
    color: "transparent"

    anchors {
        top: true
    }

    margins {
        top: root.targetHasTopBar ? (Theme.barHeight + 14) : 20
    }

    // Stable surface envelope sized to the wider state so Wayland layer-shell buffers never resize mid-transition.
    implicitWidth: Math.max(recordingPillWidth, transcribingPillWidth, 160) + 16
    implicitHeight: 38 + 16

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:dictation"
    exclusionMode: ExclusionMode.Ignore
    mask: Region {}

    TextMetrics {
        id: recordingMetrics
        font.family: Theme.fontSans
        font.pixelSize: Theme.fontSizeSm
        font.weight: Font.Medium
        text: "Dictating"
    }

    TextMetrics {
        id: transcribingMetrics
        font.family: Theme.fontSans
        font.pixelSize: Theme.fontSizeSm
        font.weight: Font.Medium
        text: "Transcribing\u2026"
    }

    // Horizontal padding (28) + dot slot (14) + spacing (8) + mic icon (15 + 8 when recording) + label
    readonly property int recordingPillWidth: Math.ceil(Math.max(recordingMetrics.width, recordingMetrics.advanceWidth)) + 74
    readonly property int transcribingPillWidth: Math.ceil(Math.max(transcribingMetrics.width, transcribingMetrics.advanceWidth)) + 52

    Connections {
        target: DictationService

        function onStateChanged() {
            if (DictationService.active) {
                root.displayState = DictationService.state;
            }
        }
    }

    Component.onCompleted: {
        if (DictationService.active) {
            displayState = DictationService.state;
        }
    }

    Rectangle {
        id: pill
        anchors.centerIn: parent
        implicitWidth: Math.ceil(pillRow.implicitWidth) + 28
        implicitHeight: 38
        radius: Theme.radiusPill
        clip: true
        color: Theme.bgElevated
        border.width: Theme.borderWidth
        border.color: Theme.withAlpha(root.stateColor, 0.42)
        opacity: DictationService.active ? 1.0 : 0.0

        Behavior on implicitWidth {
            NumberAnimation {
                duration: Theme.animNormal
                easing.type: Easing.OutCubic
            }
        }

        Behavior on border.color {
            ColorAnimation { duration: Theme.animNormal }
        }

        Behavior on opacity {
            NumberAnimation {
                duration: Theme.animFast
                easing.type: Easing.OutCubic
            }
        }

        transform: Translate {
            y: DictationService.active ? 0 : -8
            Behavior on y {
                NumberAnimation {
                    duration: Theme.animNormal
                    easing.type: Easing.OutCubic
                }
            }
        }

        RowLayout {
            id: pillRow
            anchors.centerIn: parent
            spacing: 8

            // Pulsing live status dot with soft outer ring
            Item {
                Layout.preferredWidth: 14
                Layout.preferredHeight: 14
                Layout.alignment: Qt.AlignVCenter

                Rectangle {
                    id: pulseHalo
                    anchors.centerIn: parent
                    width: 8
                    height: 8
                    radius: 4
                    color: root.stateColor
                    opacity: 0.0
                    scale: 1.0

                    ParallelAnimation {
                        running: root.visible && DictationService.active
                        loops: Animation.Infinite

                        onStopped: {
                            pulseHalo.scale = 1.0;
                            pulseHalo.opacity = 0.0;
                        }

                        NumberAnimation {
                            target: pulseHalo
                            property: "scale"
                            from: 0.9
                            to: 2.1
                            duration: 1100
                            easing.type: Easing.OutCubic
                        }

                        NumberAnimation {
                            target: pulseHalo
                            property: "opacity"
                            from: 0.48
                            to: 0.0
                            duration: 1100
                            easing.type: Easing.OutCubic
                        }
                    }
                }

                Rectangle {
                    id: pulseDot
                    anchors.centerIn: parent
                    width: 8
                    height: 8
                    radius: 4
                    color: root.stateColor
                    opacity: 1.0

                    Behavior on color {
                        ColorAnimation { duration: Theme.animNormal }
                    }

                    SequentialAnimation {
                        running: root.visible && DictationService.active
                        loops: Animation.Infinite

                        onStopped: {
                            pulseDot.opacity = 1.0;
                        }

                        NumberAnimation {
                            target: pulseDot
                            property: "opacity"
                            from: 1.0
                            to: 0.45
                            duration: 550
                            easing.type: Easing.InOutSine
                        }

                        NumberAnimation {
                            target: pulseDot
                            property: "opacity"
                            from: 0.45
                            to: 1.0
                            duration: 550
                            easing.type: Easing.InOutSine
                        }
                    }
                }
            }

            Image {
                visible: root.isRecording
                Layout.preferredWidth: 15
                Layout.preferredHeight: 15
                Layout.alignment: Qt.AlignVCenter
                source: Theme.svgIcon("mic", Theme.danger)
                sourceSize: Qt.size(30, 30)
                smooth: true
            }

            Text {
                Layout.alignment: Qt.AlignVCenter
                text: root.isRecording ? "Dictating" : "Transcribing\u2026"
                color: Theme.textPrimary
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Medium
            }
        }
    }
}
