import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../components"

PanelWindow {
    id: root

    property bool open: false
    property bool keepMapped: false
    signal closeRequested()

    property date nowDate: new Date()
    property int calYear: nowDate.getFullYear()
    property int calMonth: nowDate.getMonth() // 0..11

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
    WlrLayershell.namespace: "gwm-calendar-drawer"

    onOpenChanged: {
        if (open) {
            nowDate = new Date();
            calYear = nowDate.getFullYear();
            calMonth = nowDate.getMonth();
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

    readonly property string monthLabel: Qt.formatDate(new Date(calYear, calMonth, 1), "MMMM yyyy")

    readonly property var calendarCells: {
        const firstOfMonth = new Date(calYear, calMonth, 1);
        const startOffset = (firstOfMonth.getDay() + 6) % 7; // Monday = 0
        const daysInMonth = new Date(calYear, calMonth + 1, 0).getDate();
        const prevMonthDays = new Date(calYear, calMonth, 0).getDate();

        const todayY = nowDate.getFullYear();
        const todayM = nowDate.getMonth();
        const todayD = nowDate.getDate();

        const cells = [];
        for (let i = 0; i < 42; i++) {
            const dayNum = i - startOffset + 1;
            if (dayNum < 1) {
                cells.push({ day: prevMonthDays + dayNum, inMonth: false, isToday: false });
            } else if (dayNum > daysInMonth) {
                cells.push({ day: dayNum - daysInMonth, inMonth: false, isToday: false });
            } else {
                cells.push({
                    day: dayNum,
                    inMonth: true,
                    isToday: (calYear === todayY && calMonth === todayM && dayNum === todayD)
                });
            }
        }
        return cells;
    }

    function stepMonth(delta) {
        let m = calMonth + delta;
        let y = calYear;
        if (m < 0) {
            m = 11;
            y -= 1;
        } else if (m > 11) {
            m = 0;
            y += 1;
        }
        calYear = y;
        calMonth = m;
    }

    function jumpToday() {
        nowDate = new Date();
        calYear = nowDate.getFullYear();
        calMonth = nowDate.getMonth();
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

        // Top-right Compact Calendar Popover anchored directly under the Clock
        DrawerSurface {
            id: drawerCard
            shown: root.open
            cardPadding: Theme.spacingMd

            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + Theme.spacingSm
            anchors.right: parent.right
            anchors.rightMargin: 10
            width: Math.min(284, parent.width - 20)
            height: Math.ceil(calCol.implicitHeight) + drawerCard.cardPadding * 2

            ColumnLayout {
                id: calCol
                anchors.fill: parent
                spacing: Theme.spacingSm + 2

                // Month Year + < > arrows
                RowLayout {
                    Layout.fillWidth: true
                    spacing: Theme.spacingXs

                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: 24
                        radius: Theme.radiusXs
                        color: monthArea.containsPress
                            ? Theme.bgInteractivePressed
                            : (monthArea.containsMouse ? Theme.bgElevatedHover : "transparent")

                        Behavior on color {
                            ColorAnimation { duration: Theme.animFast }
                        }

                        Text {
                            anchors.left: parent.left
                            anchors.leftMargin: Theme.spacingXs
                            anchors.right: parent.right
                            anchors.rightMargin: Theme.spacingXs
                            anchors.verticalCenter: parent.verticalCenter
                            text: root.monthLabel
                            color: Theme.textPrimary
                            font.family: Theme.fontDisplay
                            font.pixelSize: Theme.fontSizeMd
                            font.weight: Font.DemiBold
                            elide: Text.ElideRight
                        }

                        MouseArea {
                            id: monthArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.jumpToday()
                        }
                    }

                    IconButton {
                        iconName: "chevron-left"
                        size: 24
                        iconSize: 14
                        elevated: true
                        onClicked: root.stepMonth(-1)
                    }

                    IconButton {
                        iconName: "chevron-right"
                        size: 24
                        iconSize: 14
                        elevated: true
                        onClicked: root.stepMonth(1)
                    }
                }

                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 1
                    color: Theme.divider
                }

                // 7-Column Weekday Header
                GridLayout {
                    Layout.fillWidth: true
                    columns: 7
                    columnSpacing: 2

                    Repeater {
                        model: ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]

                        delegate: Text {
                            required property string modelData
                            Layout.fillWidth: true
                            text: modelData
                            color: Theme.textMuted
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.Medium
                            horizontalAlignment: Text.AlignHCenter
                        }
                    }
                }

                // 6x7 JetBrains Mono Date Grid
                GridLayout {
                    Layout.fillWidth: true
                    columns: 7
                    columnSpacing: 2
                    rowSpacing: 3

                    Repeater {
                        model: root.calendarCells

                        delegate: Item {
                            id: cellWrap
                            required property var modelData

                            Layout.fillWidth: true
                            implicitHeight: 30

                            Rectangle {
                                anchors.centerIn: parent
                                width: 28
                                height: 28
                                radius: 14
                                color: cellWrap.modelData.isToday
                                    ? Theme.accent
                                    : (cellHover.containsMouse && cellWrap.modelData.inMonth ? Theme.bgElevatedHover : "transparent")

                                Behavior on color {
                                    ColorAnimation { duration: Theme.animFast }
                                }

                                Text {
                                    anchors.centerIn: parent
                                    text: String(cellWrap.modelData.day)
                                    color: cellWrap.modelData.isToday
                                        ? Theme.textOnAccent
                                        : (cellWrap.modelData.inMonth ? Theme.textPrimary : Theme.textMuted)
                                    opacity: cellWrap.modelData.inMonth || cellWrap.modelData.isToday ? 1.0 : 0.34
                                    font.family: Theme.fontMono
                                    font.pixelSize: Theme.fontSizeSm
                                    font.weight: cellWrap.modelData.isToday ? Font.Bold : Font.Normal
                                }
                            }

                            MouseArea {
                                id: cellHover
                                anchors.fill: parent
                                hoverEnabled: true
                            }
                        }
                    }
                }
            }
        }
    }
}
