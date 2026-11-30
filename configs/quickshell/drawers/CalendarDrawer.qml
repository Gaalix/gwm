import Quickshell
import Quickshell.Wayland
import QtQuick
import QtQuick.Layouts

import "../theme"

PanelWindow {
    id: root

    property bool open: false
    signal closeRequested()

    property date nowDate: new Date()
    property int calYear: nowDate.getFullYear()
    property int calMonth: nowDate.getMonth() // 0..11

    visible: open && Quickshell.screens.length > 0
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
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
        focus: root.visible
        Keys.onEscapePressed: root.closeRequested()

        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }

        // Top-right Compact Calendar Popover anchored directly under the Clock
        Rectangle {
            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + 8
            anchors.right: parent.right
            anchors.rightMargin: 10
            width: Math.min(284, parent.width - 20)
            height: Math.ceil(calCol.implicitHeight) + 28
            radius: Theme.radiusLg
            color: Theme.bgSurface
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            MouseArea {
                anchors.fill: parent
                onClicked: mouse => mouse.accepted = true
            }

            ColumnLayout {
                id: calCol
                anchors.fill: parent
                anchors.margins: 14
                spacing: 10

                // Month Year + < > arrows
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 4

                    Text {
                        Layout.fillWidth: true
                        text: root.monthLabel
                        color: Theme.textPrimary
                        font.family: Theme.fontDisplay
                        font.pixelSize: Theme.fontSizeMd
                        font.weight: Font.DemiBold

                        MouseArea {
                            anchors.fill: parent
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.jumpToday()
                        }
                    }

                    NavBtn {
                        iconName: "chevron-left"
                        onClicked: root.stepMonth(-1)
                    }

                    NavBtn {
                        iconName: "chevron-right"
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
                            font.pixelSize: 10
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
                                    : (cellHover.containsMouse && cellWrap.modelData.inMonth ? Theme.bgSurfaceHover : Theme.bgSurface)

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

    component NavBtn: Rectangle {
        id: nb
        property string iconName: ""
        signal clicked()

        implicitWidth: 24
        implicitHeight: 24
        radius: Theme.radiusXs
        color: nbArea.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Image {
            anchors.centerIn: parent
            source: Theme.svgIcon(
                nb.iconName,
                nbArea.containsMouse ? Theme.textPrimary : Theme.textSecondary
            )
            width: 14
            height: 14
            sourceSize: Qt.size(28, 28)
            smooth: true
        }

        MouseArea {
            id: nbArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: nb.clicked()
        }
    }
}
