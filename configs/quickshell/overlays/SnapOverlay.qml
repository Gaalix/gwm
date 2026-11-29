import Quickshell
import Quickshell.Wayland
import QtQuick

import "../theme"
import "../services"

PanelWindow {
    id: root

    property bool isTargetScreen: false

    readonly property bool showPreview: root.isTargetScreen
        && GwmIpc.dragSnapActive
        && GwmIpc.dragSnapPreviewRect !== null
    readonly property bool showPill: root.isTargetScreen
        && GwmIpc.dragSnapActive
        && GwmIpc.dragSnapPillVisible
        && GwmIpc.dragSnapPillRect !== null
    readonly property string hoveredZone: (root.isTargetScreen && GwmIpc.dragSnapActive)
        ? (GwmIpc.dragSnapHoveredZone || "")
        : ""

    // Keep last valid rects while fading out so surfaces never jump to (0,0) on dismiss.
    property var _cachedPreview: null
    property var _cachedPill: ({ x: 0, y: 12, width: 310, height: 68 })
    property bool _animatePreviewGeom: false

    onShowPreviewChanged: {
        if (showPreview && GwmIpc.dragSnapPreviewRect) {
            _cachedPreview = GwmIpc.dragSnapPreviewRect;
            previewAnimEnableTimer.restart();
        } else {
            previewAnimEnableTimer.stop();
            _animatePreviewGeom = false;
        }
    }

    onShowPillChanged: {
        if (showPill && GwmIpc.dragSnapPillRect) {
            _cachedPill = GwmIpc.dragSnapPillRect;
        }
    }

    Connections {
        target: GwmIpc

        function onDragSnapPreviewRectChanged() {
            if (root.showPreview && GwmIpc.dragSnapPreviewRect) {
                root._cachedPreview = GwmIpc.dragSnapPreviewRect;
            }
        }

        function onDragSnapPillRectChanged() {
            if (root.isTargetScreen && GwmIpc.dragSnapPillRect) {
                root._cachedPill = GwmIpc.dragSnapPillRect;
            }
        }
    }

    Timer {
        id: previewAnimEnableTimer
        interval: 16
        repeat: false
        onTriggered: {
            if (root.showPreview) {
                root._animatePreviewGeom = true;
            }
        }
    }

    visible: root.showPreview
        || root.showPill
        || previewGhost.opacity > 0.01
        || pillSurface.opacity > 0.01
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    // 100% click-through overlay so active compositor drag grabs are never interrupted.
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:snap-overlay"
    exclusionMode: ExclusionMode.Ignore
    mask: Region {}

    // Reusable Ubuntu 26.10-style rounded layout cell
    component SnapCell: Rectangle {
        property string zone: ""
        readonly property bool isHovered: root.hoveredZone === zone

        color: isHovered ? Qt.rgba(94 / 255, 158 / 255, 255 / 255, 0.88) : "transparent"
        border.width: 2
        border.color: isHovered ? Theme.accent : Qt.rgba(1.0, 1.0, 1.0, 0.25)

        Behavior on color {
            ColorAnimation {
                duration: 90
                easing.type: Easing.OutCubic
            }
        }
        Behavior on border.color {
            ColorAnimation {
                duration: 90
                easing.type: Easing.OutCubic
            }
        }
    }

    // -------------------------------------------------------------------------
    // 1. Live Snap Preview Ghost (renders beneath the top-center pill)
    // -------------------------------------------------------------------------
    Rectangle {
        id: previewGhost
        z: 1

        readonly property int inset: 6
        readonly property var r: root._cachedPreview

        x: r ? (r.x + inset) : 0
        y: r ? (r.y + inset) : 0
        width: r ? Math.max(0, r.width - inset * 2) : 0
        height: r ? Math.max(0, r.height - inset * 2) : 0
        radius: 12
        color: Qt.rgba(94 / 255, 158 / 255, 255 / 255, 0.13)
        border.width: 2
        border.color: Qt.rgba(94 / 255, 158 / 255, 255 / 255, 0.76)
        opacity: root.showPreview ? 1.0 : 0.0

        Behavior on x {
            enabled: root._animatePreviewGeom
            NumberAnimation { duration: 110; easing.type: Easing.OutCubic }
        }
        Behavior on y {
            enabled: root._animatePreviewGeom
            NumberAnimation { duration: 110; easing.type: Easing.OutCubic }
        }
        Behavior on width {
            enabled: root._animatePreviewGeom
            NumberAnimation { duration: 110; easing.type: Easing.OutCubic }
        }
        Behavior on height {
            enabled: root._animatePreviewGeom
            NumberAnimation { duration: 110; easing.type: Easing.OutCubic }
        }
        Behavior on opacity {
            NumberAnimation { duration: 110; easing.type: Easing.OutCubic }
        }
    }

    // -------------------------------------------------------------------------
    // 2. Top-Center Obsidian Snap Layouts Pill (pixel-aligned to gwm-core)
    // Canonical constants from crates/gwm-core/src/snap.rs:
    //   padding = 12, layout_gap = 10, layout = 64x44, cell_gap = 3
    //   total = 310x68
    // -------------------------------------------------------------------------
    Rectangle {
        id: pillSurface
        z: 2

        readonly property var pr: (root.showPill && GwmIpc.dragSnapPillRect)
            ? GwmIpc.dragSnapPillRect
            : root._cachedPill

        x: pr ? pr.x : 0
        y: pr ? pr.y : 12
        width: pr ? pr.width : 310
        height: pr ? pr.height : 68
        radius: 18
        color: Qt.rgba(13 / 255, 13 / 255, 16 / 255, 0.96)
        border.width: 1
        border.color: Qt.rgba(1.0, 1.0, 1.0, 0.11)
        opacity: root.showPill ? 1.0 : 0.0

        transform: Translate {
            y: root.showPill ? 0 : -12
            Behavior on y {
                NumberAnimation { duration: 130; easing.type: Easing.OutCubic }
            }
        }

        Behavior on opacity {
            NumberAnimation { duration: 130; easing.type: Easing.OutCubic }
        }

        Row {
            x: 12
            y: 12
            spacing: 10

            // Slot 0 (+12..+76): Top / Bottom Halves
            Item {
                width: 64
                height: 44

                SnapCell {
                    zone: "top_half"
                    x: 0
                    y: 0
                    width: 64
                    height: 20
                    topLeftRadius: 6
                    topRightRadius: 6
                    bottomLeftRadius: 2
                    bottomRightRadius: 2
                }

                SnapCell {
                    zone: "bottom_half"
                    x: 0
                    y: 23
                    width: 64
                    height: 21
                    topLeftRadius: 2
                    topRightRadius: 2
                    bottomLeftRadius: 6
                    bottomRightRadius: 6
                }
            }

            // Slot 1 (+86..+150): Left / Right Halves
            Item {
                width: 64
                height: 44

                SnapCell {
                    zone: "left_half"
                    x: 0
                    y: 0
                    width: 30
                    height: 44
                    topLeftRadius: 6
                    bottomLeftRadius: 6
                    topRightRadius: 2
                    bottomRightRadius: 2
                }

                SnapCell {
                    zone: "right_half"
                    x: 33
                    y: 0
                    width: 31
                    height: 44
                    topLeftRadius: 2
                    bottomLeftRadius: 2
                    topRightRadius: 6
                    bottomRightRadius: 6
                }
            }

            // Slot 2 (+160..+224): 2x2 Quarters
            Item {
                width: 64
                height: 44

                SnapCell {
                    zone: "top_left"
                    x: 0
                    y: 0
                    width: 30
                    height: 20
                    topLeftRadius: 6
                    topRightRadius: 2
                    bottomLeftRadius: 2
                    bottomRightRadius: 2
                }

                SnapCell {
                    zone: "top_right"
                    x: 33
                    y: 0
                    width: 31
                    height: 20
                    topLeftRadius: 2
                    topRightRadius: 6
                    bottomLeftRadius: 2
                    bottomRightRadius: 2
                }

                SnapCell {
                    zone: "bottom_left"
                    x: 0
                    y: 23
                    width: 30
                    height: 21
                    topLeftRadius: 2
                    topRightRadius: 2
                    bottomLeftRadius: 6
                    bottomRightRadius: 2
                }

                SnapCell {
                    zone: "bottom_right"
                    x: 33
                    y: 23
                    width: 31
                    height: 21
                    topLeftRadius: 2
                    topRightRadius: 2
                    bottomLeftRadius: 2
                    bottomRightRadius: 6
                }
            }

            // Slot 3 (+234..+298): Full / Maximize
            Item {
                width: 64
                height: 44

                SnapCell {
                    zone: "maximize"
                    x: 0
                    y: 0
                    width: 64
                    height: 44
                    radius: 6
                }
            }
        }
    }
}
