import Quickshell
import Quickshell.Wayland
import QtQuick

import "theme"
import "services"
import "bar"
import "drawers"
import "overlays"

ShellRoot {
    id: root

    // -------------------------------------------------------------------------
    // Screen Binding Strategy (Hardware DP-1 / HDMI-A-1 + Nested winit fallback)
    // -------------------------------------------------------------------------
    readonly property var primaryScreen: {
        const screens = Quickshell.screens;
        if (!screens || screens.length === 0)
            return null;

        const preferred = ["DP-1", "NESTED-DP-1"];
        for (let p = 0; p < preferred.length; p++) {
            for (let i = 0; i < screens.length; i++) {
                if (screens[i] && screens[i].name === preferred[p])
                    return screens[i];
            }
        }

        for (let o = 0; o < GwmIpc.outputs.length; o++) {
            const out = GwmIpc.outputs[o];
            if (out && out.role === "primary" && out.connector) {
                for (let j = 0; j < screens.length; j++) {
                    if (screens[j] && screens[j].name === out.connector)
                        return screens[j];
                }
            }
        }

        return screens[0];
    }

    readonly property var secondaryScreen: {
        const screens = Quickshell.screens;
        if (!screens || screens.length === 0)
            return null;

        const preferred = ["HDMI-A-1", "NESTED-HDMI-A-1"];
        for (let p = 0; p < preferred.length; p++) {
            for (let i = 0; i < screens.length; i++) {
                if (screens[i] && screens[i].name === preferred[p])
                    return screens[i];
            }
        }

        for (let o = 0; o < GwmIpc.outputs.length; o++) {
            const out = GwmIpc.outputs[o];
            if (out && out.role === "secondary" && out.connector) {
                for (let j = 0; j < screens.length; j++) {
                    if (screens[j] && screens[j].name === out.connector)
                        return screens[j];
                }
            }
        }

        return screens.length > 1 ? screens[1] : screens[0];
    }

    // Only keep secondary-output (HDMI-A-1) surfaces persistently mapped when HDMI-A-1 is
    // distinct from DP-1; on single-monitor DP-1 fallback, unmap hidden layers so DP-1
    // primary-plane direct scanout (has_blocking_layers in gwm) is never blocked.
    readonly property bool hasDistinctSecondaryScreen: secondaryScreen !== null
        && primaryScreen !== null
        && secondaryScreen !== primaryScreen

    function screenForConnector(connectorName) {
        const screens = Quickshell.screens;
        if (!screens || screens.length === 0)
            return null;

        if (connectorName && connectorName.length > 0) {
            for (let i = 0; i < screens.length; i++) {
                if (screens[i] && screens[i].name === connectorName)
                    return screens[i];
            }
            const upper = connectorName.toUpperCase();
            if (upper.indexOf("HDMI") !== -1 || upper === "SECONDARY")
                return secondaryScreen;
            if (upper.indexOf("DP") !== -1 || upper === "PRIMARY")
                return primaryScreen;
        }
        return primaryScreen;
    }

    // -------------------------------------------------------------------------
    // Shared Drawer, Context Menu & Overlay State (Mutually Exclusive Surfaces)
    // -------------------------------------------------------------------------
    // Separate dedicated drawers: "" | "media" | "notifications" | "calendar" | "control_center"
    property string activeDrawer: ""
    property bool barContextMenuOpen: false

    property bool paletteOpen: false
    property string paletteMode: "all"        // "all" | "apps" | "windows" | "actions" | "clipboard"
    property var paletteScreen: primaryScreen

    property bool powerMenuOpen: false
    property var powerMenuScreen: primaryScreen

    property bool windowMenuOpen: false
    property var windowMenuWindowId: null
    property var windowMenuScreen: primaryScreen
    property int windowMenuX: 0
    property int windowMenuY: 0

    function dismissBarContextMenus() {
        if (typeof missionBar.closeContextMenus === "function") {
            missionBar.closeContextMenus();
        }
        barContextMenuOpen = false;
    }

    function closeAllPopups() {
        dismissBarContextMenus();
        activeDrawer = "";
        paletteOpen = false;
        powerMenuOpen = false;
        windowMenuOpen = false;
    }

    function openWindowMenu(windowId, targetConnector, x, y) {
        dismissBarContextMenus();
        activeDrawer = "";
        paletteOpen = false;
        powerMenuOpen = false;
        windowMenuWindowId = windowId;
        windowMenuScreen = screenForConnector(targetConnector);
        windowMenuX = x;
        windowMenuY = y;
        windowMenuOpen = true;
    }

    function toggleDrawer(name) {
        const target = name || "";
        if (target.length === 0 || activeDrawer === target) {
            dismissBarContextMenus();
            activeDrawer = "";
            return;
        }
        paletteOpen = false;
        powerMenuOpen = false;
        windowMenuOpen = false;
        // Set activeDrawer before dismissing bar context menus so DP-1 dismissScrim
        // stays continuously mapped without a redundant unmap/remap cycle.
        activeDrawer = target;
        dismissBarContextMenus();
        if (target === "notifications") {
            NotificationService.markAllRead();
        } else if (target === "control_center") {
            NetworkService.refresh();
        }
    }

    function closeDrawer(name) {
        if (!name || activeDrawer === name) {
            activeDrawer = "";
        }
    }

    function openPalette(mode, targetConnector) {
        const nextMode = (mode && mode.length > 0) ? mode : "all";
        dismissBarContextMenus();
        if (paletteOpen && paletteMode === nextMode) {
            paletteOpen = false;
            return;
        }
        activeDrawer = "";
        powerMenuOpen = false;
        windowMenuOpen = false;
        paletteMode = nextMode;
        paletteScreen = screenForConnector(targetConnector);
        if (nextMode === "clipboard") {
            ClipboardService.refresh();
        }
        paletteOpen = true;
    }

    function togglePowerMenu(targetConnector) {
        dismissBarContextMenus();
        if (powerMenuOpen) {
            powerMenuOpen = false;
            return;
        }
        activeDrawer = "";
        paletteOpen = false;
        windowMenuOpen = false;
        powerMenuScreen = screenForConnector(targetConnector);
        powerMenuOpen = true;
    }

    // -------------------------------------------------------------------------
    // Compositor IPC Event Routing
    // -------------------------------------------------------------------------
    Connections {
        target: GwmIpc

        function onOverlayRequested(overlay, mode, targetOutput) {
            switch (overlay) {
            case "command_palette":
                root.openPalette(mode || "all", targetOutput);
                break;
            case "clipboard":
                root.openPalette("clipboard", targetOutput);
                break;
            case "power_menu":
                root.togglePowerMenu(targetOutput);
                break;
            case "control_center":
                root.toggleDrawer("control_center");
                break;
            case "notification_center":
                root.toggleDrawer("notifications");
                break;
            default:
                break;
            }
        }

        function onSwitcherActiveChanged() {
            if (GwmIpc.switcherActive) {
                root.closeAllPopups();
            }
        }

        function onWindowMenuRequested(windowId, output, x, y) {
            root.openWindowMenu(windowId, output, x, y);
        }
    }

    // -------------------------------------------------------------------------
    // Click-Anywhere Dismiss Scrim (Covers Both Monitors Below Bar xdg_popups)
    // -------------------------------------------------------------------------
    // Placed on WlrLayer.Top (below PopupWindow xdg_popups) with margins.top = barHeight
    // on HDMI-A-1 so left/right clicking anywhere outside a bar context menu (or clicking
    // on DP-1 while any HDMI-A-1 drawer/menu is open) or pressing Esc closes immediately.
    Variants {
        model: Quickshell.screens

        PanelWindow {
            id: dismissScrim
            required property var modelData

            readonly property bool isSecondary: modelData === root.secondaryScreen
            readonly property bool scrimNeeded: root.barContextMenuOpen
                || (!isSecondary && root.activeDrawer.length > 0)

            screen: modelData
            visible: scrimNeeded
            color: "transparent"

            anchors {
                top: true
                bottom: true
                left: true
                right: true
            }
            margins.top: isSecondary ? Theme.barHeight : 0

            exclusionMode: ExclusionMode.Ignore
            WlrLayershell.layer: WlrLayer.Top
            WlrLayershell.keyboardFocus: (root.barContextMenuOpen && isSecondary)
                ? WlrKeyboardFocus.Exclusive
                : WlrKeyboardFocus.None
            WlrLayershell.namespace: "gwm-dismiss-scrim"

            Item {
                anchors.fill: parent
                focus: dismissScrim.visible && root.barContextMenuOpen && dismissScrim.isSecondary

                Keys.onEscapePressed: {
                    root.closeAllPopups();
                }

                MouseArea {
                    anchors.fill: parent
                    acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
                    onPressed: {
                        root.closeAllPopups();
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // HDMI-A-1 Mission Control Bar & 4 Dedicated Separate Drawers
    // -------------------------------------------------------------------------
    MissionControlBar {
        id: missionBar
        screen: root.secondaryScreen
        activeDrawer: root.activeDrawer

        onToggleDrawerRequested: name => root.toggleDrawer(name)
        onTogglePowerMenuRequested: root.togglePowerMenu("DP-1")
        onContextMenuOpenChanged: open => {
            root.barContextMenuOpen = !!open;
            if (open) {
                root.activeDrawer = "";
                root.paletteOpen = false;
                root.powerMenuOpen = false;
                root.windowMenuOpen = false;
            }
        }
    }

    // Declared before the 4 drawers so open drawers always render above toasts on WlrLayer.Overlay.
    NotificationToasts {
        screen: root.secondaryScreen
        keepMapped: root.hasDistinctSecondaryScreen
    }

    MediaDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "media"
        keepMapped: root.hasDistinctSecondaryScreen

        onCloseRequested: root.closeDrawer("media")
    }

    NotificationDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "notifications"
        keepMapped: root.hasDistinctSecondaryScreen

        onCloseRequested: root.closeDrawer("notifications")
    }

    CalendarDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "calendar"
        keepMapped: root.hasDistinctSecondaryScreen

        onCloseRequested: root.closeDrawer("calendar")
    }

    ControlCenterDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "control_center"
        keepMapped: root.hasDistinctSecondaryScreen

        onCloseRequested: root.closeDrawer("control_center")
    }

    // -------------------------------------------------------------------------
    // DP-1 Zero-Chrome Overlays (and Gaming-Guarded OSD)
    // -------------------------------------------------------------------------
    WindowSwitcher {
        screen: root.screenForConnector(GwmIpc.switcherTargetOutput)
    }

    CommandPalette {
        screen: root.paletteScreen
        open: root.paletteOpen
        initialMode: root.paletteMode

        onCloseRequested: root.paletteOpen = false
    }

    OsdPill {
        primaryScreen: root.primaryScreen
        secondaryScreen: root.secondaryScreen
    }

    DictationPill {
        primaryScreen: root.primaryScreen
        secondaryScreen: root.secondaryScreen
    }

    PolkitDialog {
        screen: root.primaryScreen
    }

    PowerMenu {
        screen: root.powerMenuScreen
        open: root.powerMenuOpen

        onCloseRequested: root.powerMenuOpen = false
    }

    WindowMenuPopup {
        screen: root.windowMenuScreen
        open: root.windowMenuOpen
        targetWindowId: root.windowMenuWindowId
        menuX: root.windowMenuX
        menuY: root.windowMenuY

        onCloseRequested: root.windowMenuOpen = false
    }

    // -------------------------------------------------------------------------
    // Live Edge Drag-Snapping & Top-Center Snap Layouts Pill (All Outputs)
    // -------------------------------------------------------------------------
    Variants {
        model: Quickshell.screens

        SnapOverlay {
            required property var modelData
            screen: modelData
            isTargetScreen: GwmIpc.dragSnapActive
                && root.screenForConnector(GwmIpc.dragSnapOutput) === modelData
        }
    }
}
