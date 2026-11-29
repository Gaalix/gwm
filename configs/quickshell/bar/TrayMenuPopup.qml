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

    readonly property var effectiveAnchor: anchorItem ? anchorItem : fallbackAnchor

    readonly property var currentMenuHandle: {
        if (menuStack.length > 0)
            return menuStack[menuStack.length - 1].handle;
        return menuHandle;
    }

    readonly property string currentTitle: {
        if (menuStack.length > 0)
            return menuStack[menuStack.length - 1].title || "Submenu";
        return headerTitle;
    }

    signal closeRequested()

    visible: open && currentMenuHandle !== null && effectiveAnchor !== null
    color: "transparent"
    grabFocus: true

    implicitWidth: 244
    implicitHeight: Math.max(40, Math.min(420, Math.ceil(contentCol.implicitHeight) + 12))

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

    onOpenChanged: {
        if (!open) {
            menuStack = [];
        }
    }

    onMenuHandleChanged: {
        menuStack = [];
    }

    onVisibleChanged: {
        if (!visible && open) {
            menuStack = [];
            closeRequested();
        }
    }

    onClosed: {
        if (open) {
            menuStack = [];
            closeRequested();
        }
    }

    QsMenuOpener {
        id: opener
        menu: root.currentMenuHandle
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

    function pushSubmenu(entry) {
        if (!entry || !entry.hasChildren)
            return;
        const next = menuStack.slice();
        next.push({
            handle: entry,
            title: cleanLabel(entry.text) || "Submenu"
        });
        menuStack = next;
    }

    function popSubmenu() {
        if (menuStack.length === 0)
            return;
        menuStack = menuStack.slice(0, menuStack.length - 1);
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
                    visible: root.menuStack.length > 0 || root.currentTitle.length > 0
                    radius: Theme.radiusXs
                    color: root.menuStack.length > 0 && backArea.containsMouse
                        ? Theme.bgHover
                        : "transparent"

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
                    visible: root.menuStack.length > 0 || root.currentTitle.length > 0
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
                    implicitHeight: Math.min(368, Math.ceil(entriesCol.implicitHeight))
                    contentWidth: width
                    contentHeight: entriesCol.implicitHeight
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds

                    Column {
                        id: entriesCol
                        width: menuFlick.width
                        spacing: 1

                        Repeater {
                            model: opener.children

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
