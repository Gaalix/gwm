import Quickshell
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"

PanelWindow {
    id: root

    property bool open: false
    property bool wifiExpanded: false
    property bool btExpanded: false
    property bool micExpanded: false
    signal closeRequested()

    onOpenChanged: {
        if (open) {
            drawerFocus.forceActiveFocus();
            focusTimer.restart();
        } else {
            focusTimer.stop();
            wifiExpanded = false;
            btExpanded = false;
            micExpanded = false;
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

    Connections {
        target: NetworkService
        function onWifiEnabledChanged() {
            if (!NetworkService.wifiEnabled)
                root.wifiExpanded = false;
        }
        function onBluetoothPoweredChanged() {
            if (!NetworkService.bluetoothPowered)
                root.btExpanded = false;
        }
    }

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
    WlrLayershell.namespace: "gwm-control-center"

    FocusScope {
        id: drawerFocus
        anchors.fill: parent
        focus: root.visible
        Keys.onEscapePressed: root.closeRequested()

        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }

        // Top-right Control Center Popover anchored under the Control Center trigger
        Rectangle {
            id: card
            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + 8
            anchors.right: parent.right
            anchors.rightMargin: Math.min(168, Math.max(10, parent.width - width - 10))
            width: Math.min(344, parent.width - 20)
            height: Math.max(120, Math.min(parent.height - Theme.barHeight - 24, Math.ceil(contentCol.implicitHeight) + 28))
            radius: Theme.radiusLg
            color: Theme.bgSurface
            border.width: Theme.borderWidth
            border.color: Theme.borderDefault

            MouseArea {
                anchors.fill: parent
                onClicked: mouse => mouse.accepted = true
            }

            Flickable {
                id: ccFlick
                anchors.fill: parent
                anchors.margins: 14
                contentWidth: width
                contentHeight: contentCol.implicitHeight
                clip: true
                boundsBehavior: Flickable.StopAtBounds

                ColumnLayout {
                    id: contentCol
                    width: ccFlick.width
                    spacing: 12

                    // ---------------------------------------------------------
                    // 1. Output Audio & Sink Switcher (Flat, zero nested boxes)
                    // ---------------------------------------------------------
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 8

                        SectionHeader {
                            title: "Sound"
                            trailing: AudioService.muted ? "Muted" : (AudioService.volumePercent + "%")
                        }

                        // Master Output Volume Slider
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 10

                            IconToggleBtn {
                                iconName: AudioService.volumeIconName
                                active: false
                                danger: AudioService.muted
                                onClicked: AudioService.toggleMute()
                            }

                            SlimSlider {
                                Layout.fillWidth: true
                                value: AudioService.volume
                                muted: AudioService.muted
                                onSeekValue: v => AudioService.setVolume(v)
                                onWheelStep: d => AudioService.adjustVolume(d)
                            }
                        }

                        // Compact Output Sink Selector
                        ColumnLayout {
                            visible: AudioService.sinks.length > 0
                            Layout.fillWidth: true
                            spacing: 2

                            Repeater {
                                model: AudioService.sinks

                                delegate: Rectangle {
                                    id: sinkItem
                                    required property var modelData
                                    readonly property bool isDefault: AudioService.isDefaultSink(modelData)

                                    Layout.fillWidth: true
                                    implicitHeight: 28
                                    radius: Theme.radiusXs
                                    color: isDefault
                                        ? (sinkArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                                        : (sinkArea.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                                    Behavior on color {
                                        ColorAnimation { duration: Theme.animFast }
                                    }

                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 8
                                        spacing: 8

                                        Image {
                                            Layout.preferredWidth: 14
                                            Layout.preferredHeight: 14
                                            Layout.alignment: Qt.AlignVCenter
                                            source: Theme.svgIcon(
                                                AudioService.sinkIconName(sinkItem.modelData, sinkItem.isDefault),
                                                sinkItem.isDefault ? Theme.accent : Theme.textMuted
                                            )
                                            sourceSize: Qt.size(28, 28)
                                            smooth: true
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            text: AudioService.nodeLabel(sinkItem.modelData)
                                            color: sinkItem.isDefault ? Theme.textPrimary : Theme.textSecondary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeXs
                                            font.weight: sinkItem.isDefault ? Font.Medium : Font.Normal
                                            elide: Text.ElideRight
                                        }
                                    }

                                    MouseArea {
                                        id: sinkArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: AudioService.setDefaultSink(sinkItem.modelData)
                                    }
                                }
                            }
                        }
                    }

                    // ---------------------------------------------------------
                    // 1b. Microphone / Input Volume & Device Switcher
                    // ---------------------------------------------------------
                    Rectangle {
                        visible: AudioService.defaultSource !== null || AudioService.sources.length > 0
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ColumnLayout {
                        visible: AudioService.defaultSource !== null || AudioService.sources.length > 0
                        Layout.fillWidth: true
                        spacing: 7

                        SectionHeader {
                            title: "Microphone"
                            trailing: ""
                        }

                        // Microphone Volume Slider Row (Mute + SlimSlider + Mono %)
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 10

                            IconToggleBtn {
                                iconName: AudioService.sourceIconName
                                active: false
                                danger: AudioService.sourceMuted
                                onClicked: AudioService.toggleSourceMute()
                            }

                            SlimSlider {
                                Layout.fillWidth: true
                                value: AudioService.sourceVolume
                                muted: AudioService.sourceMuted
                                onSeekValue: v => AudioService.setSourceVolume(v)
                                onWheelStep: d => AudioService.adjustSourceVolume(d)
                            }

                            Text {
                                Layout.preferredWidth: 36
                                horizontalAlignment: Text.AlignRight
                                text: AudioService.sourceMuted ? "Muted" : (AudioService.sourceVolumePercent + "%")
                                color: AudioService.sourceMuted ? Theme.textMuted : Theme.textSecondary
                                font.family: Theme.fontMono
                                font.pixelSize: Theme.fontSizeXs
                            }
                        }

                        // Collapsible header when >2 input sources exist (keeps drawer compact)
                        Rectangle {
                            visible: AudioService.sources.length > 2
                            Layout.fillWidth: true
                            implicitHeight: 28
                            radius: Theme.radiusXs
                            color: micExpandArea.containsMouse ? Theme.bgHover : "transparent"

                            RowLayout {
                                anchors.fill: parent
                                anchors.leftMargin: 8
                                anchors.rightMargin: 8
                                spacing: 8

                                Image {
                                    Layout.preferredWidth: 14
                                    Layout.preferredHeight: 14
                                    Layout.alignment: Qt.AlignVCenter
                                    source: Theme.svgIcon("mic", Theme.accent)
                                    sourceSize: Qt.size(28, 28)
                                    smooth: true
                                }

                                Text {
                                    Layout.fillWidth: true
                                    text: AudioService.defaultSource
                                        ? AudioService.nodeLabel(AudioService.defaultSource)
                                        : "Input Device"
                                    color: Theme.textPrimary
                                    font.family: Theme.fontSans
                                    font.pixelSize: Theme.fontSizeXs
                                    font.weight: Font.Medium
                                    elide: Text.ElideRight
                                }

                                Image {
                                    Layout.preferredWidth: 13
                                    Layout.preferredHeight: 13
                                    Layout.alignment: Qt.AlignVCenter
                                    source: Theme.svgIcon("chevron-down", Theme.textMuted)
                                    sourceSize: Qt.size(26, 26)
                                    smooth: true
                                    rotation: root.micExpanded ? 180 : 0

                                    Behavior on rotation {
                                        NumberAnimation { duration: Theme.animFast }
                                    }
                                }
                            }

                            MouseArea {
                                id: micExpandArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: root.micExpanded = !root.micExpanded
                            }
                        }

                        // Input Device Selector (always shown for 1-2 sources; expanded on click for >2)
                        ColumnLayout {
                            visible: AudioService.sources.length > 0 && (AudioService.sources.length <= 2 || root.micExpanded)
                            Layout.fillWidth: true
                            spacing: 2

                            Repeater {
                                model: AudioService.sources

                                delegate: Rectangle {
                                    id: sourceItem
                                    required property var modelData
                                    readonly property bool isDefault: AudioService.isDefaultSource(modelData)

                                    Layout.fillWidth: true
                                    implicitHeight: 26
                                    radius: Theme.radiusXs
                                    color: isDefault
                                        ? (sourceArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
                                        : (sourceArea.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface)

                                    Behavior on color {
                                        ColorAnimation { duration: Theme.animFast }
                                    }

                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 8
                                        spacing: 8

                                        Image {
                                            Layout.preferredWidth: 14
                                            Layout.preferredHeight: 14
                                            Layout.alignment: Qt.AlignVCenter
                                            source: Theme.svgIcon(
                                                AudioService.sourceDeviceIconName(sourceItem.modelData, sourceItem.isDefault),
                                                sourceItem.isDefault ? Theme.accent : Theme.textMuted
                                            )
                                            sourceSize: Qt.size(28, 28)
                                            smooth: true
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            text: AudioService.nodeLabel(sourceItem.modelData)
                                            color: sourceItem.isDefault ? Theme.textPrimary : Theme.textSecondary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeXs
                                            font.weight: sourceItem.isDefault ? Font.Medium : Font.Normal
                                            elide: Text.ElideRight
                                        }
                                    }

                                    MouseArea {
                                        id: sourceArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: AudioService.setDefaultSource(sourceItem.modelData)
                                    }
                                }
                            }
                        }
                    }

                    // ---------------------------------------------------------
                    // 2. Per-App PipeWire Mixer (Only visible when streams exist)
                    // ---------------------------------------------------------
                    Rectangle {
                        visible: AudioService.appStreams.length > 0
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ColumnLayout {
                        visible: AudioService.appStreams.length > 0
                        Layout.fillWidth: true
                        spacing: 8

                        SectionHeader {
                            title: "Applications"
                            trailing: ""
                        }

                        Repeater {
                            model: AudioService.appStreams

                            delegate: ColumnLayout {
                                id: streamRow
                                required property var modelData

                                readonly property real sVol: (modelData && modelData.audio && isFinite(modelData.audio.volume))
                                    ? modelData.audio.volume
                                    : 0.0
                                readonly property bool sMuted: (modelData && modelData.audio)
                                    ? !!modelData.audio.muted
                                    : false
                                readonly property int sPct: Math.round(sVol * 100)
                                readonly property string sIcon: Theme.resolveAppIcon(AudioService.nodeIcon(modelData), "")

                                Layout.fillWidth: true
                                spacing: 4

                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 7

                                    Item {
                                        implicitWidth: 14
                                        implicitHeight: 14

                                        IconImage {
                                            id: appAudioIcon
                                            anchors.fill: parent
                                            implicitSize: 14
                                            source: streamRow.sIcon
                                            mipmap: true
                                            asynchronous: true
                                            visible: streamRow.sIcon.length > 0 && status === Image.Ready
                                        }

                                        Image {
                                            visible: !appAudioIcon.visible
                                            anchors.centerIn: parent
                                            source: Theme.svgIcon("sliders", Theme.textMuted)
                                            width: 13
                                            height: 13
                                            sourceSize: Qt.size(26, 26)
                                            smooth: true
                                        }
                                    }

                                    Text {
                                        Layout.fillWidth: true
                                        text: AudioService.nodeLabel(streamRow.modelData)
                                        color: streamRow.sMuted ? Theme.textMuted : Theme.textPrimary
                                        font.family: Theme.fontSans
                                        font.pixelSize: Theme.fontSizeXs
                                        font.weight: Font.Medium
                                        elide: Text.ElideRight
                                    }

                                    Text {
                                        text: streamRow.sMuted ? "Muted" : (streamRow.sPct + "%")
                                        color: Theme.textMuted
                                        font.family: Theme.fontMono
                                        font.pixelSize: 10
                                    }
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 8

                                    IconToggleBtn {
                                        iconName: streamRow.sMuted ? "volume-mute" : "volume-medium"
                                        active: false
                                        danger: streamRow.sMuted
                                        size: 22
                                        iconSize: 13
                                        onClicked: AudioService.toggleNodeMute(streamRow.modelData)
                                    }

                                    SlimSlider {
                                        Layout.fillWidth: true
                                        value: streamRow.sVol
                                        muted: streamRow.sMuted
                                        trackHeight: 4
                                        onSeekValue: v => AudioService.setNodeVolume(streamRow.modelData, v)
                                        onWheelStep: d => AudioService.adjustNodeVolume(streamRow.modelData, d)
                                    }
                                }
                            }
                        }
                    }

                    // ---------------------------------------------------------
                    // 3. Connectivity: Ethernet, Wi-Fi & Bluetooth
                    // ---------------------------------------------------------
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 8

                        GridLayout {
                            Layout.fillWidth: true
                            columns: 3
                            columnSpacing: 6

                            QuickToggleTile {
                                iconName: NetworkService.ethernetConnected ? "ethernet" : "network-off"
                                title: "Ethernet"
                                subtitle: NetworkService.ethernetBusy
                                    ? "\u2026"
                                    : (NetworkService.ethernetConnected
                                        ? "Connected"
                                        : (NetworkService.ethernetAvailable ? "Off" : "Unavailable"))
                                active: NetworkService.ethernetConnected
                                busy: NetworkService.ethernetBusy
                                onClicked: NetworkService.toggleEthernet()
                            }

                            QuickToggleTile {
                                iconName: NetworkService.wifiEnabled ? "wifi" : "wifi-off"
                                title: "Wi-Fi"
                                subtitle: NetworkService.wifiBusy
                                    ? "\u2026"
                                    : (!NetworkService.wifiEnabled
                                        ? "Off"
                                        : (NetworkService.wifiConnected && NetworkService.wifiSsid.length > 0
                                            ? NetworkService.wifiSsid
                                            : "On"))
                                active: NetworkService.wifiEnabled
                                busy: NetworkService.wifiBusy
                                expandable: NetworkService.wifiEnabled
                                expanded: root.wifiExpanded
                                onClicked: {
                                    if (NetworkService.wifiEnabled) {
                                        const next = !root.wifiExpanded;
                                        root.btExpanded = false;
                                        root.wifiExpanded = next;
                                        if (next)
                                            NetworkService.refreshWifiScan();
                                    } else {
                                        NetworkService.toggleWifi();
                                    }
                                }
                            }

                            QuickToggleTile {
                                iconName: NetworkService.bluetoothPowered ? "bluetooth" : "bluetooth-off"
                                title: "Bluetooth"
                                subtitle: NetworkService.bluetoothBusy
                                    ? "\u2026"
                                    : (!NetworkService.bluetoothPowered
                                        ? "Off"
                                        : (NetworkService.connectedBluetoothCount > 0
                                            ? NetworkService.connectedBluetoothCount + " active"
                                            : "On"))
                                active: NetworkService.bluetoothPowered
                                busy: NetworkService.bluetoothBusy
                                expandable: NetworkService.bluetoothPowered
                                expanded: root.btExpanded
                                onClicked: {
                                    if (NetworkService.bluetoothPowered) {
                                        const next = !root.btExpanded;
                                        root.wifiExpanded = false;
                                        root.btExpanded = next;
                                    } else {
                                        NetworkService.toggleBluetooth();
                                    }
                                }
                            }
                        }

                        // Subtle error readout (only shown if a toggle/connect fails)
                        Text {
                            visible: NetworkService.lastError.length > 0
                            Layout.fillWidth: true
                            text: NetworkService.lastError
                            color: Theme.danger
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            elide: Text.ElideRight
                        }

                        // Expandable Wi-Fi Network Picker (when Wi-Fi enabled & expanded)
                        ColumnLayout {
                            visible: NetworkService.wifiEnabled && root.wifiExpanded
                            Layout.fillWidth: true
                            spacing: 2

                            RowLayout {
                                Layout.fillWidth: true
                                Layout.leftMargin: 4
                                Layout.rightMargin: 2
                                spacing: 6

                                Text {
                                    text: NetworkService.wifiScanning ? "Scanning\u2026" : "Wi-Fi Networks"
                                    color: Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: 10
                                }

                                Item { Layout.fillWidth: true }

                                IconToggleBtn {
                                    iconName: "reload"
                                    size: 22
                                    iconSize: 12
                                    onClicked: NetworkService.refreshWifiScan()
                                }

                                RadioPowerBtn {
                                    label: NetworkService.wifiEnabled ? "Turn Off" : "Turn On"
                                    busy: NetworkService.wifiBusy
                                    onClicked: NetworkService.toggleWifi()
                                }
                            }

                            Text {
                                visible: !NetworkService.wifiScanning && NetworkService.wifiNetworks.length === 0
                                Layout.fillWidth: true
                                Layout.leftMargin: 6
                                text: "No networks found"
                                color: Theme.textMuted
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                            }

                            Repeater {
                                model: NetworkService.wifiNetworks.slice(0, 5)

                                delegate: Rectangle {
                                    id: wifiRow
                                    required property var modelData

                                    Layout.fillWidth: true
                                    implicitHeight: 28
                                    radius: Theme.radiusXs
                                    color: wifiRow.modelData.inUse
                                        ? Theme.accentSoft
                                        : (wifiRowArea.containsMouse ? Theme.bgHover : "transparent")

                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 8
                                        spacing: 7

                                        Image {
                                            Layout.preferredWidth: 13
                                            Layout.preferredHeight: 13
                                            Layout.alignment: Qt.AlignVCenter
                                            source: Theme.svgIcon(
                                                wifiRow.modelData.inUse ? "check" : "wifi",
                                                wifiRow.modelData.inUse ? Theme.accent : Theme.textMuted
                                            )
                                            sourceSize: Qt.size(26, 26)
                                            smooth: true
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            text: wifiRow.modelData.ssid || ""
                                            color: wifiRow.modelData.inUse ? Theme.textPrimary : Theme.textSecondary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeXs
                                            font.weight: wifiRow.modelData.inUse ? Font.Medium : Font.Normal
                                            elide: Text.ElideRight
                                        }

                                        Image {
                                            visible: (wifiRow.modelData.security || "").length > 0 && !wifiRow.modelData.inUse
                                            Layout.preferredWidth: 11
                                            Layout.preferredHeight: 11
                                            Layout.alignment: Qt.AlignVCenter
                                            source: Theme.svgIcon("lock", Theme.textMuted)
                                            sourceSize: Qt.size(22, 22)
                                            smooth: true
                                        }

                                        Text {
                                            text: wifiRow.modelData.signal + "%"
                                            color: wifiRow.modelData.inUse ? Theme.accent : Theme.textMuted
                                            font.family: Theme.fontMono
                                            font.pixelSize: 10
                                        }
                                    }

                                    MouseArea {
                                        id: wifiRowArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: {
                                            if (wifiRow.modelData.inUse) {
                                                NetworkService.disconnectWifi();
                                            } else {
                                                NetworkService.connectWifi(wifiRow.modelData.ssid);
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Expandable Paired Bluetooth Devices (when Bluetooth powered & expanded)
                        ColumnLayout {
                            visible: NetworkService.bluetoothPowered && root.btExpanded
                            Layout.fillWidth: true
                            spacing: 2

                            RowLayout {
                                Layout.fillWidth: true
                                Layout.leftMargin: 4
                                Layout.rightMargin: 2
                                spacing: 6

                                Text {
                                    text: "Bluetooth Devices"
                                    color: Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: 10
                                }

                                Item { Layout.fillWidth: true }

                                RadioPowerBtn {
                                    label: NetworkService.bluetoothPowered ? "Turn Off" : "Turn On"
                                    busy: NetworkService.bluetoothBusy
                                    onClicked: NetworkService.toggleBluetooth()
                                }
                            }

                            Text {
                                visible: NetworkService.bluetoothDevices.length === 0
                                Layout.fillWidth: true
                                Layout.leftMargin: 6
                                text: "No paired devices"
                                color: Theme.textMuted
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                            }

                            Repeater {
                                model: NetworkService.bluetoothDevices.slice(0, 4)

                                delegate: Rectangle {
                                    id: btRow
                                    required property var modelData

                                    Layout.fillWidth: true
                                    implicitHeight: 28
                                    radius: Theme.radiusXs
                                    color: btArea.containsMouse ? Theme.bgHover : "transparent"

                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 8
                                        anchors.rightMargin: 8
                                        spacing: 8

                                        Rectangle {
                                            implicitWidth: 6
                                            implicitHeight: 6
                                            radius: 3
                                            color: btRow.modelData.connected ? Theme.accent : Theme.textMuted
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            text: btRow.modelData.name || btRow.modelData.mac
                                            color: btRow.modelData.connected ? Theme.textPrimary : Theme.textSecondary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeXs
                                            elide: Text.ElideRight
                                        }

                                        Text {
                                            text: btRow.modelData.connected ? "Connected" : "Connect"
                                            color: btRow.modelData.connected ? Theme.accent : Theme.textMuted
                                            font.family: Theme.fontMono
                                            font.pixelSize: 10
                                        }
                                    }

                                    MouseArea {
                                        id: btArea
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: NetworkService.toggleBluetoothDevice(
                                            btRow.modelData.mac,
                                            btRow.modelData.connected
                                        )
                                    }
                                }
                            }
                        }
                    }

                    // ---------------------------------------------------------
                    // 4. Display Shaders (sRGB Clamp & IPS Sharpen)
                    // ---------------------------------------------------------
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    GridLayout {
                        Layout.fillWidth: true
                        columns: 2
                        columnSpacing: 8

                        ShaderToggleBtn {
                            label: "sRGB"
                            active: GwmIpc.srgbClamp
                            onClicked: GwmIpc.toggleSrgbClamp()
                        }

                        ShaderToggleBtn {
                            label: "Sharpen"
                            active: GwmIpc.ipsSharpen
                            onClicked: GwmIpc.toggleIpsSharpen()
                        }
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Inline Clean Components
    // -------------------------------------------------------------------------
    component SectionHeader: RowLayout {
        property string title: ""
        property string trailing: ""

        Layout.fillWidth: true

        Text {
            text: parent.title
            color: Theme.textPrimary
            font.family: Theme.fontDisplay
            font.pixelSize: Theme.fontSizeSm
            font.weight: Font.DemiBold
        }

        Item { Layout.fillWidth: true }

        Text {
            visible: parent.trailing.length > 0
            text: parent.trailing
            color: Theme.textSecondary
            font.family: Theme.fontMono
            font.pixelSize: Theme.fontSizeXs
        }
    }

    component IconToggleBtn: Rectangle {
        id: itb
        property string iconName: ""
        property bool active: false
        property bool danger: false
        property int size: 28
        property int iconSize: 15
        signal clicked()

        implicitWidth: size
        implicitHeight: size
        radius: Theme.radiusXs
        color: itbArea.containsMouse ? Theme.bgSurfaceHover : Theme.bgSurface

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Image {
            anchors.centerIn: parent
            source: Theme.svgIcon(
                itb.iconName,
                itb.danger
                    ? Theme.danger
                    : (itb.active ? Theme.accent : (itbArea.containsMouse ? Theme.textPrimary : Theme.textSecondary))
            )
            width: itb.iconSize
            height: itb.iconSize
            sourceSize: Qt.size(itb.iconSize * 2, itb.iconSize * 2)
            smooth: true
        }

        MouseArea {
            id: itbArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: itb.clicked()
        }
    }

    component SlimSlider: Item {
        id: sl
        property real value: 0.0
        property bool muted: false
        property int trackHeight: 5
        signal seekValue(real val)
        signal wheelStep(real delta)

        readonly property real clamped: Math.max(0.0, Math.min(1.0, isFinite(value) ? value : 0.0))

        implicitHeight: 18

        Rectangle {
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            height: sl.trackHeight
            radius: sl.trackHeight / 2
            color: Theme.bgActive

            Rectangle {
                width: parent.width * sl.clamped
                height: parent.height
                radius: parent.radius
                color: sl.muted ? Theme.textMuted : Theme.accent
            }
        }

        Rectangle {
            visible: slArea.containsMouse || slArea.pressed
            x: Math.max(0, Math.min(parent.width - width, parent.width * sl.clamped - width / 2))
            anchors.verticalCenter: parent.verticalCenter
            width: 11
            height: 11
            radius: 6
            color: Theme.textPrimary
        }

        MouseArea {
            id: slArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor

            function apply(mx) {
                if (width <= 0)
                    return;
                sl.seekValue(Math.max(0.0, Math.min(1.0, mx / width)));
            }

            onPressed: mouse => apply(mouse.x)
            onPositionChanged: mouse => {
                if (pressed)
                    apply(mouse.x);
            }
            onWheel: wheel => sl.wheelStep(wheel.angleDelta.y > 0 ? 0.05 : -0.05)
        }
    }

    component QuickToggleTile: Rectangle {
        id: qt
        property string iconName: ""
        property string title: ""
        property string subtitle: ""
        property bool active: false
        property bool busy: false
        property bool expandable: false
        property bool expanded: false
        signal clicked()

        Layout.fillWidth: true
        implicitHeight: 60
        radius: Theme.radiusSm
        opacity: busy ? 0.65 : 1.0
        color: active
            ? (qtArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
            : (qtArea.containsMouse ? Theme.bgElevatedHover : Theme.bgElevated)

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        MouseArea {
            id: qtArea
            anchors.fill: parent
            hoverEnabled: true
            enabled: !qt.busy
            cursorShape: Qt.PointingHandCursor
            onClicked: qt.clicked()
        }

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 9
            spacing: 4

            RowLayout {
                Layout.fillWidth: true
                spacing: 4

                Image {
                    Layout.preferredWidth: 15
                    Layout.preferredHeight: 15
                    Layout.alignment: Qt.AlignVCenter
                    source: Theme.svgIcon(
                        qt.iconName,
                        qt.active ? Theme.accent : Theme.textSecondary
                    )
                    sourceSize: Qt.size(30, 30)
                    smooth: true
                }

                Item { Layout.fillWidth: true }

                Image {
                    visible: qt.expandable
                    Layout.preferredWidth: 12
                    Layout.preferredHeight: 12
                    Layout.alignment: Qt.AlignVCenter
                    source: Theme.svgIcon(
                        "chevron-down",
                        qt.active ? Theme.accent : Theme.textSecondary
                    )
                    sourceSize: Qt.size(24, 24)
                    smooth: true
                    rotation: qt.expanded ? 180 : 0

                    Behavior on rotation {
                        NumberAnimation { duration: Theme.animFast }
                    }
                }
            }

            ColumnLayout {
                Layout.fillWidth: true
                spacing: 1

                Text {
                    Layout.fillWidth: true
                    text: qt.title
                    color: Theme.textPrimary
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeSm
                    font.weight: Font.Medium
                    elide: Text.ElideRight
                }

                Text {
                    Layout.fillWidth: true
                    text: qt.subtitle
                    color: qt.active ? Theme.accent : Theme.textMuted
                    font.family: Theme.fontSans
                    font.pixelSize: 10
                    elide: Text.ElideRight
                }
            }
        }
    }

    component RadioPowerBtn: Rectangle {
        id: rpb
        property string label: "Turn Off"
        property bool busy: false
        signal clicked()

        implicitWidth: rpbRow.implicitWidth + 12
        implicitHeight: 22
        radius: Theme.radiusXs
        opacity: busy ? 0.55 : 1.0
        color: rpbArea.containsMouse ? Theme.dangerSoftOpaque : Theme.bgElevated

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Row {
            id: rpbRow
            anchors.centerIn: parent
            spacing: 4

            Image {
                anchors.verticalCenter: parent.verticalCenter
                source: Theme.svgIcon(
                    "power",
                    rpbArea.containsMouse ? Theme.danger : Theme.textSecondary
                )
                width: 11
                height: 11
                sourceSize: Qt.size(22, 22)
                smooth: true
            }

            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: rpb.label
                color: rpbArea.containsMouse ? Theme.danger : Theme.textSecondary
                font.family: Theme.fontSans
                font.pixelSize: 10
                font.weight: Font.Medium
            }
        }

        MouseArea {
            id: rpbArea
            anchors.fill: parent
            hoverEnabled: true
            enabled: !rpb.busy
            cursorShape: Qt.PointingHandCursor
            onClicked: rpb.clicked()
        }
    }

    component ShaderToggleBtn: Rectangle {
        id: stb
        property string label: ""
        property bool active: false
        signal clicked()

        Layout.fillWidth: true
        implicitHeight: 32
        radius: Theme.radiusSm
        color: active
            ? (stbArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque)
            : (stbArea.containsMouse ? Theme.bgElevatedHover : Theme.bgElevated)

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Row {
            anchors.centerIn: parent
            spacing: 6

            Rectangle {
                anchors.verticalCenter: parent.verticalCenter
                width: 5
                height: 5
                radius: 3
                color: stb.active ? Theme.accent : Theme.textMuted
            }

            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: stb.label
                color: stb.active
                    ? Theme.accent
                    : (stbArea.containsMouse ? Theme.textPrimary : Theme.textSecondary)
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Medium
            }
        }

        MouseArea {
            id: stbArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: stb.clicked()
        }
    }
}
