import Quickshell
import Quickshell.Services.SystemTray
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

Item {
    id: root

    readonly property var trayItems: SystemTray.items ? SystemTray.items.values : []
    readonly property bool hasItems: trayItems.length > 0

    property var activeMenuItem: null
    property var activeMenuAnchor: null
    property bool menuOpen: false
    readonly property bool menuVisible: menuPopup.visible

    property var hoveredItem: null
    property var hoveredAnchor: null
    property bool tooltipVisible: false

    signal menuOpening()

    visible: hasItems
    implicitWidth: hasItems ? trayRow.implicitWidth : 0
    implicitHeight: 26

    function _resolveFallbackAppIcon(itemId, itemTitle) {
        const candidates = [itemId || "", itemTitle || ""];
        for (let i = 0; i < candidates.length; i++) {
            const cand = String(candidates[i]).trim();
            if (cand.length === 0)
                continue;
            const entry = Theme.findDesktopEntry(cand);
            if (entry && entry.icon && entry.icon.length > 0) {
                const entryIcon = Theme.resolveIconSource(entry.icon);
                if (entryIcon.length > 0)
                    return entryIcon;
            }
            const direct = Theme.resolveIconSource(cand.toLowerCase());
            if (direct.length > 0)
                return direct;
        }
        return "";
    }

    // Prevent Quickshell's 2x2 magenta-and-black missing-texture checkerboard when an SNI
    // sets IconName to a theme icon that QIcon::fromTheme cannot resolve (e.g., runtime-written
    // icons not present when Qt6 initialized its icon cache).
    function resolveTrayIcon(rawIcon, itemId, itemTitle) {
        const raw = Theme.normalizeIconUrl(rawIcon || "");
        if (raw.length === 0) {
            return _resolveFallbackAppIcon(itemId, itemTitle);
        }

        if (raw.startsWith("image://icon/")) {
            const qIdx = raw.indexOf("?");
            if (qIdx !== -1 && raw.slice(qIdx).indexOf("path=") !== -1) {
                // Custom IconThemePath supplied by the SNI item; let Quickshell load from it directly.
                return raw;
            }

            const rawName = (qIdx !== -1
                ? raw.slice("image://icon/".length, qIdx)
                : raw.slice("image://icon/".length)).trim();
            let iconName = rawName;
            try {
                iconName = decodeURIComponent(rawName);
            } catch (e) {
                iconName = rawName;
            }

            if (iconName.length > 0) {
                const checked = Quickshell.iconPath(iconName, true);
                if (checked && checked.length > 0) {
                    return raw;
                }
                if (iconName.endsWith("-symbolic")) {
                    const baseName = iconName.slice(0, -"-symbolic".length);
                    if (baseName.length > 0) {
                        const baseChecked = Quickshell.iconPath(baseName, true);
                        if (baseChecked && baseChecked.length > 0) {
                            return Theme.normalizeIconUrl(baseChecked);
                        }
                    }
                }
            }

            return _resolveFallbackAppIcon(itemId, itemTitle);
        }

        if (raw.startsWith("file://") || raw.startsWith("image://") || raw.startsWith("qrc:") || raw.startsWith("data:")) {
            return raw;
        }

        const resolved = Theme.resolveIconSource(raw);
        if (resolved.length > 0) {
            return resolved;
        }
        return _resolveFallbackAppIcon(itemId, itemTitle);
    }

    function closeMenu() {
        menuOpen = false;
        activeMenuItem = null;
        activeMenuAnchor = null;
    }

    function openMenuFor(trayItem, anchorTarget) {
        if (!trayItem || !trayItem.hasMenu || !trayItem.menu)
            return;

        tooltipVisible = false;
        tooltipDelay.stop();

        if (menuOpen && activeMenuItem === trayItem) {
            closeMenu();
            return;
        }

        menuOpening();
        activeMenuItem = trayItem;
        activeMenuAnchor = anchorTarget;
        menuOpen = true;
    }

    Timer {
        id: tooltipDelay
        interval: 280
        repeat: false
        onTriggered: {
            if (root.hoveredItem && root.hoveredAnchor && !root.menuOpen) {
                root.tooltipVisible = true;
            }
        }
    }

    // Seamless borderless tray icon strip (sits flush on #0D0D10 bar)
    Row {
        id: trayRow
        anchors.verticalCenter: parent.verticalCenter
        spacing: 2

        Repeater {
            model: SystemTray.items

            delegate: Rectangle {
                id: iconBtn
                required property var modelData

                readonly property bool isMenuOwner: root.menuOpen && root.activeMenuItem === modelData
                readonly property bool isHexActive: DictationService.active && DictationService.isHexItem(modelData)
                readonly property bool isHexRecording: isHexActive && DictationService.recording
                readonly property string tipTitle: modelData.tooltipTitle || modelData.title || modelData.id || ""
                readonly property string iconSrc: root.resolveTrayIcon(
                    modelData.icon || "",
                    modelData.id || "",
                    modelData.title || ""
                )

                width: 26
                height: 26
                radius: Theme.radiusXs
                color: isMenuOwner
                    ? (iconArea.containsPress
                        ? Theme.accentSoftPressed
                        : (iconArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
                    : (isHexActive
                        ? (isHexRecording
                            ? (iconArea.containsPress
                                ? Theme.dangerSoftPressed
                                : (iconArea.containsMouse ? Theme.dangerSoftHover : Theme.dangerSoftOpaque))
                            : (iconArea.containsPress
                                ? Theme.accentSoftPressed
                                : (iconArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)))
                        : (iconArea.containsPress
                            ? Theme.bgPressed
                            : (iconArea.containsMouse ? Theme.bgSurfaceHover : "transparent")))

                border.width: isHexActive && !isMenuOwner ? Theme.borderWidth : 0
                border.color: isHexRecording
                    ? Theme.withAlpha(Theme.danger, 0.55)
                    : Theme.withAlpha(Theme.accent, 0.55)

                Behavior on color {
                    ColorAnimation { duration: Theme.animFast }
                }

                Behavior on border.color {
                    ColorAnimation { duration: Theme.animFast }
                }

                IconImage {
                    id: trayImg
                    visible: iconBtn.iconSrc.length > 0 && status !== Image.Error
                    anchors.centerIn: parent
                    implicitSize: 16
                    source: iconBtn.iconSrc
                    mipmap: true
                    asynchronous: true
                }

                Image {
                    visible: iconBtn.iconSrc.length === 0 || trayImg.status === Image.Error
                    anchors.centerIn: parent
                    source: Theme.svgIcon("apps", Theme.textSecondary)
                    width: 14
                    height: 14
                    sourceSize: Qt.size(28, 28)
                    smooth: true
                }

                Rectangle {
                    id: hexActiveDot
                    visible: iconBtn.isHexActive
                    anchors.right: parent.right
                    anchors.rightMargin: 3
                    anchors.bottom: parent.bottom
                    anchors.bottomMargin: 3
                    width: 5
                    height: 5
                    radius: 3
                    color: iconBtn.isHexRecording ? Theme.danger : Theme.accent
                    opacity: 1.0

                    SequentialAnimation {
                        running: root.visible && iconBtn.isHexActive
                        loops: Animation.Infinite

                        onStopped: hexActiveDot.opacity = 1.0

                        NumberAnimation {
                            target: hexActiveDot
                            property: "opacity"
                            from: 1.0
                            to: 0.35
                            duration: 550
                            easing.type: Easing.InOutSine
                        }

                        NumberAnimation {
                            target: hexActiveDot
                            property: "opacity"
                            from: 0.35
                            to: 1.0
                            duration: 550
                            easing.type: Easing.InOutSine
                        }
                    }
                }

                Component.onDestruction: {
                    if (root.hoveredAnchor === iconBtn) {
                        tooltipDelay.stop();
                        root.tooltipVisible = false;
                        root.hoveredItem = null;
                        root.hoveredAnchor = null;
                    }
                    if (root.activeMenuAnchor === iconBtn) {
                        root.closeMenu();
                    }
                }

                MouseArea {
                    id: iconArea
                    anchors.fill: parent
                    hoverEnabled: true
                    acceptedButtons: Qt.LeftButton | Qt.MiddleButton | Qt.RightButton
                    cursorShape: Qt.PointingHandCursor

                    onEntered: {
                        root.hoveredItem = iconBtn.modelData;
                        root.hoveredAnchor = iconBtn;
                        if (!root.menuOpen) {
                            tooltipDelay.restart();
                        }
                    }

                    onExited: {
                        if (root.hoveredAnchor === iconBtn) {
                            tooltipDelay.stop();
                            root.tooltipVisible = false;
                            root.hoveredItem = null;
                            root.hoveredAnchor = null;
                        }
                    }

                    onClicked: mouse => {
                        tooltipDelay.stop();
                        root.tooltipVisible = false;

                        if (mouse.button === Qt.RightButton) {
                            if (iconBtn.modelData.hasMenu && iconBtn.modelData.menu) {
                                root.openMenuFor(iconBtn.modelData, iconBtn);
                            }
                        } else if (mouse.button === Qt.MiddleButton) {
                            root.closeMenu();
                            iconBtn.modelData.secondaryActivate();
                        } else {
                            if (iconBtn.modelData.onlyMenu && iconBtn.modelData.hasMenu && iconBtn.modelData.menu) {
                                root.openMenuFor(iconBtn.modelData, iconBtn);
                            } else {
                                root.closeMenu();
                                iconBtn.modelData.activate();
                            }
                        }
                    }

                    onWheel: wheel => {
                        if (Math.abs(wheel.angleDelta.y) > 0) {
                            iconBtn.modelData.scroll(wheel.angleDelta.y, false);
                        } else if (Math.abs(wheel.angleDelta.x) > 0) {
                            iconBtn.modelData.scroll(wheel.angleDelta.x, true);
                        }
                    }
                }
            }
        }
    }

    // Minimal Obsidian hover tooltip
    PopupWindow {
        id: trayTooltip
        visible: root.tooltipVisible && !root.menuOpen && root.hoveredItem !== null && root.hoveredAnchor !== null
        color: "transparent"

        readonly property string tipTitle: root.hoveredItem
            ? (root.hoveredItem.tooltipTitle || root.hoveredItem.title || root.hoveredItem.id || "")
            : ""
        readonly property string tipDesc: root.hoveredItem
            ? (root.hoveredItem.tooltipDescription || "")
            : ""

        implicitWidth: Math.min(264, Math.ceil(tipCol.implicitWidth) + 18)
        implicitHeight: Math.ceil(tipCol.implicitHeight) + 12

        // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
        anchor {
            edges: Edges.Bottom
            gravity: Edges.Bottom
            adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
            margins.bottom: -6
        }

        Binding {
            target: trayTooltip.anchor
            property: "item"
            value: root.hoveredAnchor ? root.hoveredAnchor : root
            when: (root.hoveredAnchor ? root.hoveredAnchor : root) !== null
            restoreMode: Binding.RestoreNone
        }

        function refreshAnchor() {
            if (visible && anchor.item)
                anchor.updateAnchor();
        }

        onVisibleChanged: {
            if (visible)
                Qt.callLater(refreshAnchor);
        }

        Connections {
            target: trayTooltip.anchor
            function onItemChanged() { trayTooltip.refreshAnchor(); }
        }

        Connections {
            target: trayTooltip.anchor.item ? trayTooltip.anchor.item : null
            function onXChanged() { trayTooltip.refreshAnchor(); }
            function onYChanged() { trayTooltip.refreshAnchor(); }
            function onWidthChanged() { trayTooltip.refreshAnchor(); }
            function onHeightChanged() { trayTooltip.refreshAnchor(); }
        }

        Rectangle {
            anchors.fill: parent
            radius: Theme.radiusSm
            color: Theme.bgElevated
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            ColumnLayout {
                id: tipCol
                anchors.centerIn: parent
                spacing: 2

                Text {
                    Layout.maximumWidth: 244
                    text: trayTooltip.tipTitle
                    color: Theme.textPrimary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeXs
                    font.weight: Font.Medium
                    elide: Text.ElideRight
                }

                Text {
                    visible: trayTooltip.tipDesc.length > 0 && trayTooltip.tipDesc !== trayTooltip.tipTitle
                    Layout.maximumWidth: 244
                    text: trayTooltip.tipDesc
                    color: Theme.textSecondary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeXs
                    wrapMode: Text.WordWrap
                    maximumLineCount: 2
                    elide: Text.ElideRight
                }
            }
        }
    }

    // Custom Obsidian DBusMenu Popover
    TrayMenuPopup {
        id: menuPopup
        open: root.menuOpen && root.activeMenuAnchor !== null && root.activeMenuItem !== null
        anchorItem: root.activeMenuAnchor ? root.activeMenuAnchor : root
        fallbackAnchor: root
        menuHandle: root.activeMenuItem ? root.activeMenuItem.menu : null
        headerTitle: root.activeMenuItem
            ? (root.activeMenuItem.title || root.activeMenuItem.tooltipTitle || root.activeMenuItem.id || "")
            : ""

        onCloseRequested: root.closeMenu()
    }
}
