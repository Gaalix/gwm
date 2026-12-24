import Quickshell
import Quickshell.Io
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
    // Screen Binding Strategy (Hardware DP-1 / HDMI-A-1; single-output safe)
    // -------------------------------------------------------------------------
    readonly property var validScreens: {
        const raw = Quickshell.screens;
        const out = [];
        if (!raw)
            return out;
        for (let i = 0; i < raw.length; i++) {
            const s = raw[i];
            if (!s)
                continue;
            const name = s.name ? String(s.name) : "";
            if (name.length === 0 || name === "{ NULL SCREEN }")
                continue;
            out.push(s);
        }
        return out;
    }

    readonly property var primaryScreen: {
        const screens = root.validScreens;
        if (!screens || screens.length === 0)
            return null;

        for (let i = 0; i < screens.length; i++) {
            if (screens[i] && String(screens[i].name || "") === "DP-1")
                return screens[i];
        }

        const active = HyprIpc.activeOutput || "";
        if (active.length > 0) {
            for (let j = 0; j < screens.length; j++) {
                if (screens[j] && String(screens[j].name || "") === active)
                    return screens[j];
            }
        }

        return screens[0] || null;
    }

    readonly property var secondaryScreen: {
        const screens = root.validScreens;
        if (!screens || screens.length <= 1)
            return null;

        for (let i = 0; i < screens.length; i++) {
            if (screens[i] && String(screens[i].name || "") === "HDMI-A-1")
                return screens[i];
        }

        const primary = root.primaryScreen;
        for (let j = 0; j < screens.length; j++) {
            if (screens[j] && screens[j] !== primary)
                return screens[j];
        }
        return null;
    }

    function screenForConnector(connectorName) {
        const screens = root.validScreens;
        if (!screens || screens.length === 0)
            return null;

        if (connectorName && String(connectorName).length > 0) {
            const target = String(connectorName);
            for (let i = 0; i < screens.length; i++) {
                if (screens[i] && String(screens[i].name || "") === target)
                    return screens[i];
            }
            const upper = target.toUpperCase();
            if (upper.indexOf("HDMI") !== -1 || upper === "SECONDARY")
                return root.secondaryScreen;
            if (upper.indexOf("DP") !== -1 || upper === "PRIMARY")
                return root.primaryScreen;
        }
        return root.primaryScreen;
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
        const connector = (targetConnector && String(targetConnector).length > 0)
            ? String(targetConnector)
            : (HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1"));
        powerMenuScreen = screenForConnector(connector);
        powerMenuOpen = true;
    }

    // -------------------------------------------------------------------------
    // Hyprland Keybind IPC (qs -c gwm ipc call shell ...)
    // -------------------------------------------------------------------------
    IpcHandler {
        target: "shell"

        function togglePalette(mode: string): void {
            root.openPalette((mode && mode.length > 0) ? mode : "all",
                HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1"));
        }

        function toggleClipboard(): void {
            root.openPalette("clipboard",
                HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1"));
        }

        function togglePowerMenu(): void {
            root.togglePowerMenu(HyprIpc.dp1HasFullscreen ? "HDMI-A-1" : (HyprIpc.activeOutput || "DP-1"));
        }

        function toggleDrawer(name: string): void {
            root.toggleDrawer(name || "");
        }

        function triggerOsd(kind: string, value: int, muted: bool, label: string): void {
            HyprIpc.requestOsd(kind || "volume", value, !!muted, label || "");
        }
    }

    // -------------------------------------------------------------------------
    // Compositor IPC Event Routing
    // -------------------------------------------------------------------------
    Connections {
        target: HyprIpc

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
    }

    // -------------------------------------------------------------------------
    // Click-Anywhere Dismiss Scrim (Covers Both Monitors Below Bar xdg_popups)
    // -------------------------------------------------------------------------
    // Placed on WlrLayer.Top (below PopupWindow xdg_popups) with margins.top = barHeight
    // on HDMI-A-1 so left/right clicking anywhere outside a bar context menu (or clicking
    // on DP-1 while any HDMI-A-1 drawer/menu is open) or pressing Esc closes immediately.
    Variants {
        model: root.validScreens

        PanelWindow {
            id: dismissScrim
            required property var modelData

            readonly property bool isSecondary: modelData === root.secondaryScreen
            readonly property bool scrimNeeded: root.barContextMenuOpen
                || (!isSecondary && (root.activeDrawer.length > 0
                    || root.paletteOpen
                    || root.powerMenuOpen))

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
            WlrLayershell.layer: isSecondary ? WlrLayer.Top : WlrLayer.Overlay
            WlrLayershell.keyboardFocus: (root.barContextMenuOpen && isSecondary)
                ? WlrKeyboardFocus.OnDemand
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
        onTogglePowerMenuRequested: root.togglePowerMenu("")
        onContextMenuOpenChanged: open => {
            root.barContextMenuOpen = !!open;
            if (open) {
                root.activeDrawer = "";
                root.paletteOpen = false;
                root.powerMenuOpen = false;
            }
        }
    }

    // Declared before the 4 drawers so open drawers always render above toasts on WlrLayer.Overlay.
    NotificationToasts {
        screen: root.secondaryScreen
    }

    MediaDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "media"

        onCloseRequested: root.closeDrawer("media")
    }

    NotificationDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "notifications"

        onCloseRequested: root.closeDrawer("notifications")
    }

    CalendarDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "calendar"

        onCloseRequested: root.closeDrawer("calendar")
    }

    ControlCenterDrawer {
        screen: root.secondaryScreen
        open: root.activeDrawer === "control_center"

        onCloseRequested: root.closeDrawer("control_center")
    }

    // -------------------------------------------------------------------------
    // DP-1 Zero-Chrome Overlays (and Gaming-Guarded OSD)
    // -------------------------------------------------------------------------
    CommandPalette {
        screen: root.paletteScreen || root.primaryScreen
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

    PowerMenu {
        screen: root.powerMenuScreen || root.primaryScreen
        open: root.powerMenuOpen

        onCloseRequested: root.powerMenuOpen = false
    }
}
