import Quickshell
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"

PopupWindow {
    id: root

    property var menuHandle: null
    property var anchorItem: null
    property var fallbackAnchor: null
    property bool open: false
    property string headerTitle: ""

    property var menuStack: []
    property var pendingSubmenu: null
    property bool pendingPop: false
    property int activeSubOpenerIndex: 0
    property var subHandleA: null
    property var subHandleB: null
    property bool hasShownCurrentMenu: false

    readonly property var frontSubOpener: activeSubOpenerIndex === 0 ? subOpenerA : subOpenerB
    readonly property var backSubOpener: activeSubOpenerIndex === 0 ? subOpenerB : subOpenerA

    // Defaults to the active QsMenuOpener's ObjectModel; overridable for callers with a prebuilt model
    property var entriesModel: menuStack.length > 0 ? frontSubOpener.children : rootOpener.children
    property var preloadEntriesModel: backSubOpener.children

    readonly property var effectiveAnchor: anchorItem ? anchorItem : fallbackAnchor

    readonly property var currentSubmenuHandle: menuStack.length > 0
        ? menuStack[menuStack.length - 1].handle
        : null

    readonly property var currentMenuHandle: currentSubmenuHandle !== null
        ? currentSubmenuHandle
        : menuHandle

    readonly property string currentTitle: {
        if (menuStack.length > 0)
            return menuStack[menuStack.length - 1].title || "Submenu";
        return headerTitle;
    }

    readonly property var menuEntries: {
        if (!entriesModel)
            return [];
        if (entriesModel.values !== undefined && typeof entriesModel.values !== "function")
            return entriesModel.values || [];
        if (entriesModel.length !== undefined)
            return entriesModel;
        return [];
    }

    readonly property var pendingSubmenuEntries: {
        if (!preloadEntriesModel)
            return [];
        if (preloadEntriesModel.values !== undefined && typeof preloadEntriesModel.values !== "function")
            return preloadEntriesModel.values || [];
        if (preloadEntriesModel.length !== undefined)
            return preloadEntriesModel;
        return [];
    }

    readonly property int expectedEntriesHeight: {
        const list = menuEntries;
        if (!list || list.length === 0)
            return 0;
        let h = 0;
        for (let i = 0; i < list.length; i++) {
            const entry = list[i];
            h += (entry && entry.isSeparator) ? 9 : 28;
            if (i > 0)
                h += 1;
        }
        return h;
    }

    readonly property bool hasHeader: menuStack.length > 0 || currentTitle.length > 0
    readonly property int headerBlockHeight: hasHeader ? 33 : 0
    readonly property int computedPopupHeight: Math.max(
        40,
        Math.min(420, headerBlockHeight + Math.min(368, expectedEntriesHeight) + 12)
    )

    // Gate initial map on populated DBusMenu entries + instantiated delegates so frame #1
    // renders at final computed height with zero empty-box flash or resize jump.
    readonly property bool hasReadyEntries: menuEntries.length > 0
        && expectedEntriesHeight > 0
        && entriesRepeater.count >= menuEntries.length

    signal closeRequested()

    // Gate initial map strictly on populated entries (hasShownCurrentMenu latches true only
    // once open && effectiveAnchor !== null && hasReadyEntries). Once frame #1 has mapped
    // populated, keep PopupWindow mapped across atomic submenu/root swaps so neither
    // PopupWindow nor dismissScrim unmaps/remaps.
    visible: open && effectiveAnchor !== null && hasShownCurrentMenu
    color: "transparent"
    grabFocus: true

    implicitWidth: 244
    implicitHeight: expectedEntriesHeight > 0
        ? computedPopupHeight
        : Math.max(40, Math.min(420, Math.ceil(contentCol.implicitHeight) + 12))

    // Guard PopupAnchor::setItem against nullptr (Quickshell 0.3.0 SIGSEGV on null item).
    anchor {
        edges: Edges.Bottom | Edges.Right
        gravity: Edges.Bottom | Edges.Left
        adjustment: PopupAdjustment.Slide | PopupAdjustment.Flip
        margins.top: 6
    }

    Binding {
        target: root.anchor
        property: "item"
        value: root.effectiveAnchor
        when: root.effectiveAnchor !== null
        restoreMode: Binding.RestoreNone
    }

    function clearSubHandles() {
        subHandleA = null;
        subHandleB = null;
    }

    function setBackSubHandle(handle) {
        if (activeSubOpenerIndex === 0) {
            subHandleB = handle;
        } else {
            subHandleA = handle;
        }
    }

    function resetState() {
        menuStack = [];
        pendingSubmenu = null;
        pendingPop = false;
        hasShownCurrentMenu = false;
        clearSubHandles();
    }

    function markShownIfReady() {
        if (open && effectiveAnchor !== null && hasReadyEntries && !hasShownCurrentMenu) {
            hasShownCurrentMenu = true;
        }
    }

    onOpenChanged: {
        if (!open) {
            resetState();
            emptyTimeoutTimer.stop();
            submenuTimeoutTimer.stop();
        } else {
            markShownIfReady();
        }
    }

    onEffectiveAnchorChanged: {
        markShownIfReady();
    }

    onHasReadyEntriesChanged: {
        markShownIfReady();
    }

    onMenuHandleChanged: {
        resetState();
        markShownIfReady();
        if (emptyTimeoutTimer.running) {
            emptyTimeoutTimer.restart();
        }
    }

    onVisibleChanged: {
        if (!visible && open && hasShownCurrentMenu) {
            Qt.callLater(() => {
                if (!root.visible && root.open && root.hasShownCurrentMenu) {
                    root.resetState();
                    root.closeRequested();
                }
            });
        }
    }

    onClosed: {
        if (open) {
            resetState();
            closeRequested();
        }
    }

    onPendingSubmenuEntriesChanged: {
        if (root.open && root.pendingSubmenu && root.pendingSubmenuEntries.length > 0) {
            Qt.callLater(commitPendingSubmenuIfReady);
        }
    }

    function asMenuHandle(obj) {
        return (obj && typeof obj === "object" && obj.objectName !== undefined) ? obj : null;
    }

    // Keep root menu open for the full session so navigating back to root is instant.
    QsMenuOpener {
        id: rootOpener
        menu: root.open ? root.asMenuHandle(root.menuHandle) : null
    }

    // Double-buffered submenu openers with explicit slot handles: back slot preloads the
    // target submenu while front slot stays untouched, then activeSubOpenerIndex flips
    // atomically without reassigning or clearing the populated opener.
    QsMenuOpener {
        id: subOpenerA
        menu: root.open ? root.asMenuHandle(root.subHandleA) : null
    }

    QsMenuOpener {
        id: subOpenerB
        menu: root.open ? root.asMenuHandle(root.subHandleB) : null
    }

    // Safety net: if an app's DBusMenu stays empty or never responds, close cleanly
    // instead of leaving menuOpen stuck true.
    Timer {
        id: emptyTimeoutTimer
        interval: 450
        repeat: false
        running: root.open && !root.hasShownCurrentMenu && !root.hasReadyEntries
        onTriggered: {
            if (root.open && !root.hasShownCurrentMenu && !root.hasReadyEntries) {
                root.resetState();
                root.closeRequested();
            }
        }
    }

    // Safety net for empty/unresponsive submenus: cancel preload and keep parent menu usable.
    Timer {
        id: submenuTimeoutTimer
        interval: 450
        repeat: false
        running: root.open && root.pendingSubmenu !== null
        onTriggered: {
            root.pendingSubmenu = null;
            root.pendingPop = false;
            root.setBackSubHandle(null);
        }
    }

    function cleanLabel(raw) {
        if (!raw)
            return "";
        return String(raw).replace(/__/g, "\u0000").replace(/_([^\s_])/g, "$1").replace(/\u0000/g, "_");
    }

    function resolveMenuIcon(iconName) {
        if (!iconName || iconName.length === 0)
            return "";
        if (iconName.startsWith("image://") || iconName.startsWith("file://") || iconName.startsWith("/"))
            return iconName;
        return Quickshell.iconPath(iconName, true) || "";
    }

    function commitPendingSubmenuIfReady() {
        if (!root.open || !root.pendingSubmenu)
            return;
        if (root.pendingSubmenuEntries.length > 0) {
            const target = root.pendingSubmenu;
            const isPop = root.pendingPop;
            // 1. Flip activeSubOpenerIndex first so frontSubOpener points directly to the
            //    already-populated back slot (its subHandle does not change).
            root.activeSubOpenerIndex = root.activeSubOpenerIndex === 0 ? 1 : 0;
            // 2. Update menuStack to switch entriesModel onto the already-populated front slot.
            if (isPop) {
                root.menuStack = root.menuStack.slice(0, Math.max(0, root.menuStack.length - 1));
            } else {
                const next = root.menuStack.slice();
                next.push(target);
                root.menuStack = next;
            }
            // 3. Release the old front slot (now inactive back slot).
            root.pendingSubmenu = null;
            root.pendingPop = false;
            root.setBackSubHandle(null);
        }
    }

    function pushSubmenu(entry) {
        if (!entry || !entry.hasChildren)
            return;
        pendingPop = false;
        pendingSubmenu = {
            handle: entry,
            title: cleanLabel(entry.text) || "Submenu"
        };
        setBackSubHandle(entry);
        submenuTimeoutTimer.restart();
        Qt.callLater(commitPendingSubmenuIfReady);
    }

    function popSubmenu() {
        pendingSubmenu = null;
        pendingPop = false;
        if (menuStack.length === 0)
            return;
        if (menuStack.length === 1) {
            // Root menu stayed open in rootOpener — instant zero-flash return.
            clearSubHandles();
            menuStack = [];
            return;
        }
        // Nested submenu (depth >= 2): preload parent submenu in back slot before swapping.
        const parentEntry = menuStack[menuStack.length - 2];
        pendingPop = true;
        pendingSubmenu = parentEntry;
        setBackSubHandle(parentEntry.handle);
        submenuTimeoutTimer.restart();
        Qt.callLater(commitPendingSubmenuIfReady);
    }

    FocusScope {
        anchors.fill: parent
        focus: root.visible

        Keys.onEscapePressed: {
            if (root.menuStack.length > 0) {
                root.popSubmenu();
            } else {
                root.closeRequested();
            }
        }

        Rectangle {
            anchors.fill: parent
            radius: Theme.radiusMd
            color: Theme.bgSurface
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            ColumnLayout {
                id: contentCol
                anchors.fill: parent
                anchors.margins: 6
                spacing: 2

                // Submenu back header (only shown when drilled into a submenu) or quiet root label
                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 26
                    visible: root.hasHeader
                    radius: Theme.radiusXs
                    color: root.menuStack.length > 0 && backArea.containsMouse
                        ? Theme.bgSurfaceHover
                        : Theme.bgSurface

                    RowLayout {
                        anchors.fill: parent
                        anchors.leftMargin: 8
                        anchors.rightMargin: 8
                        spacing: 6

                        Image {
                            visible: root.menuStack.length > 0
                            Layout.preferredWidth: 13
                            Layout.preferredHeight: 13
                            Layout.alignment: Qt.AlignVCenter
                            source: Theme.svgIcon("chevron-left", Theme.accent)
                            sourceSize: Qt.size(26, 26)
                            smooth: true
                        }

                        Text {
                            Layout.fillWidth: true
                            text: root.currentTitle
                            color: root.menuStack.length > 0 ? Theme.textPrimary : Theme.textMuted
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.Medium
                            elide: Text.ElideRight
                        }
                    }

                    MouseArea {
                        id: backArea
                        anchors.fill: parent
                        enabled: root.menuStack.length > 0
                        hoverEnabled: true
                        cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
                        onClicked: root.popSubmenu()
                    }
                }

                Rectangle {
                    Layout.fillWidth: true
                    visible: root.hasHeader
                    implicitHeight: 1
                    color: Theme.divider
                    Layout.leftMargin: 4
                    Layout.rightMargin: 4
                    Layout.bottomMargin: 2
                }

                Flickable {
                    id: menuFlick
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    implicitHeight: Math.min(
                        368,
                        root.expectedEntriesHeight > 0
                            ? root.expectedEntriesHeight
                            : Math.ceil(entriesCol.implicitHeight)
                    )
                    contentWidth: width
                    contentHeight: entriesCol.implicitHeight
                    interactive: contentHeight > height
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds

                    Column {
                        id: entriesCol
                        width: menuFlick.width
                        spacing: 1

                        Repeater {
                            id: entriesRepeater
                            model: root.entriesModel

                            delegate: Item {
                                id: rowWrap
                                required property var modelData

                                readonly property bool isSep: !!modelData.isSeparator
                                readonly property bool isEnabled: modelData.enabled !== false
                                readonly property bool hasSub: !!modelData.hasChildren
                                readonly property string iconSrc: root.resolveMenuIcon(modelData.icon || "")
                                readonly property int btnType: modelData.buttonType !== undefined
                                    ? modelData.buttonType
                                    : QsMenuButtonType.None
                                readonly property bool isChecked: modelData.checkState === Qt.Checked
                                readonly property bool isPartial: modelData.checkState === Qt.PartiallyChecked

                                width: entriesCol.width
                                height: isSep ? 9 : 28

                                Rectangle {
                                    visible: rowWrap.isSep
                                    anchors.left: parent.left
                                    anchors.right: parent.right
                                    anchors.leftMargin: 6
                                    anchors.rightMargin: 6
                                    anchors.verticalCenter: parent.verticalCenter
                                    height: 1
                                    color: Theme.divider
                                }

                                Rectangle {
                                    visible: !rowWrap.isSep
                                    anchors.fill: parent
                                    radius: Theme.radiusXs
                                    color: (entryArea.containsMouse && rowWrap.isEnabled)
                                        ? Theme.bgSurfaceHover
                                        : Theme.bgSurface
                                    opacity: rowWrap.isEnabled ? 1.0 : 0.38

                                    Behavior on color {
                                        ColorAnimation { duration: Theme.animFast }
                                    }

                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 8
                                        spacing: 8

                                        Item {
                                            implicitWidth: 14
                                            implicitHeight: 14
                                            Layout.alignment: Qt.AlignVCenter

                                            Rectangle {
                                                visible: rowWrap.btnType === QsMenuButtonType.CheckBox
                                                anchors.centerIn: parent
                                                width: 13
                                                height: 13
                                                radius: 3
                                                color: (rowWrap.isChecked || rowWrap.isPartial)
                                                    ? Theme.accent
                                                    : "transparent"
                                                border.width: 1
                                                border.color: (rowWrap.isChecked || rowWrap.isPartial)
                                                    ? Theme.accent
                                                    : Theme.borderStrong

                                                Image {
                                                    visible: rowWrap.isChecked
                                                    anchors.centerIn: parent
                                                    source: Theme.svgIcon("check", Theme.textOnAccent, 2.4)
                                                    width: 10
                                                    height: 10
                                                    sourceSize: Qt.size(20, 20)
                                                    smooth: true
                                                }

                                                Rectangle {
                                                    visible: rowWrap.isPartial && !rowWrap.isChecked
                                                    anchors.centerIn: parent
                                                    width: 7
                                                    height: 1.5
                                                    radius: 1
                                                    color: Theme.textOnAccent
                                                }
                                            }

                                            Rectangle {
                                                visible: rowWrap.btnType === QsMenuButtonType.RadioButton
                                                anchors.centerIn: parent
                                                width: 13
                                                height: 13
                                                radius: 7
                                                color: "transparent"
                                                border.width: 1
                                                border.color: rowWrap.isChecked ? Theme.accent : Theme.borderStrong

                                                Rectangle {
                                                    visible: rowWrap.isChecked
                                                    anchors.centerIn: parent
                                                    width: 5
                                                    height: 5
                                                    radius: 3
                                                    color: Theme.accent
                                                }
                                            }

                                            IconImage {
                                                visible: rowWrap.btnType === QsMenuButtonType.None && rowWrap.iconSrc.length > 0
                                                anchors.centerIn: parent
                                                implicitSize: 14
                                                source: rowWrap.iconSrc
                                                mipmap: true
                                            }
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            text: root.cleanLabel(rowWrap.modelData.text || "")
                                            color: entryArea.containsMouse && rowWrap.isEnabled
                                                ? Theme.textPrimary
                                                : Theme.textSecondary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeSm
                                            font.weight: entryArea.containsMouse && rowWrap.isEnabled
                                                ? Font.Medium
                                                : Font.Normal
                                            elide: Text.ElideRight
                                        }

                                        Image {
                                            visible: rowWrap.hasSub
                                            Layout.preferredWidth: 13
                                            Layout.preferredHeight: 13
                                            Layout.alignment: Qt.AlignVCenter
                                            source: Theme.svgIcon(
                                                "chevron-right",
                                                entryArea.containsMouse ? Theme.accent : Theme.textMuted
                                            )
                                            sourceSize: Qt.size(26, 26)
                                            smooth: true
                                        }
                                    }

                                    MouseArea {
                                        id: entryArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        enabled: rowWrap.isEnabled
                                        cursorShape: rowWrap.isEnabled ? Qt.PointingHandCursor : Qt.ArrowCursor

                                        onClicked: {
                                            if (rowWrap.hasSub) {
                                                root.pushSubmenu(rowWrap.modelData);
                                            } else {
                                                rowWrap.modelData.triggered();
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
        }
    }
}
