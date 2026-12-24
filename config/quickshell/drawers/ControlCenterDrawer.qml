import Quickshell
import Quickshell.Wayland
import Quickshell.Widgets
import QtQuick
import QtQuick.Layouts

import "../theme"
import "../services"
import "../components"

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

    visible: drawerCard.effectivelyVisible
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm-control-center"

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

        // Top-right Control Center Popover anchored under the Control Center trigger
        DrawerSurface {
            id: drawerCard
            shown: root.open
            cardPadding: Theme.spacingMd

            anchors.top: parent.top
            anchors.topMargin: Theme.barHeight + Theme.spacingSm
            anchors.right: parent.right
            anchors.rightMargin: Math.min(168, Math.max(10, parent.width - width - 10))
            width: Math.min(352, parent.width - 20)
            height: Math.max(120, Math.min(parent.height - Theme.barHeight - 24, Math.ceil(contentCol.implicitHeight) + drawerCard.cardPadding * 2))

            Flickable {
                id: ccFlick
                anchors.fill: parent
                contentWidth: width
                contentHeight: contentCol.implicitHeight
                clip: true
                boundsBehavior: Flickable.StopAtBounds

                ColumnLayout {
                    id: contentCol
                    width: ccFlick.width
                    spacing: Theme.spacingMd

                    // ---------------------------------------------------------
                    // 1. Output Audio & Sink Switcher
                    // ---------------------------------------------------------
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: Theme.spacingSm

                        SectionHeader {
                            title: "Sound"
                            trailing: AudioService.muted ? "Muted" : (AudioService.volumePercent + "%")
                            trailingColor: AudioService.muted ? Theme.danger : Theme.textSecondary
                        }

                        // Master Output Volume Slider
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: Theme.spacingSm

                            IconButton {
                                iconName: AudioService.volumeIconName
                                size: 28
                                iconSize: 15
                                danger: AudioService.muted
                                elevated: true
                                onClicked: AudioService.toggleMute()
                            }

                            Slider {
                                Layout.fillWidth: true
                                maximumValue: 1.5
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

                                delegate: MenuRow {
                                    id: sinkItem
                                    required property var modelData
                                    readonly property bool isDefault: AudioService.isDefaultSink(modelData)

                                    Layout.fillWidth: true
                                    iconName: AudioService.sinkIconName(modelData, isDefault)
                                    label: AudioService.nodeLabel(modelData)
                                    active: isDefault
                                    elevated: true
                                    onClicked: AudioService.setDefaultSink(modelData)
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
                        spacing: Theme.spacingSm

                        SectionHeader {
                            title: "Microphone"
                            trailing: AudioService.sourceMuted ? "Muted" : (AudioService.sourceVolumePercent + "%")
                            trailingColor: AudioService.sourceMuted ? Theme.danger : Theme.textSecondary
                        }

                        // Microphone Volume Slider Row (matches Master Output layout)
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: Theme.spacingSm

                            IconButton {
                                iconName: AudioService.sourceIconName
                                size: 28
                                iconSize: 15
                                danger: AudioService.sourceMuted
                                elevated: true
                                onClicked: AudioService.toggleSourceMute()
                            }

                            Slider {
                                Layout.fillWidth: true
                                value: AudioService.sourceVolume
                                muted: AudioService.sourceMuted
                                onSeekValue: v => AudioService.setSourceVolume(v)
                                onWheelStep: d => AudioService.adjustSourceVolume(d)
                            }
                        }

                        // Collapsible header when >2 input sources exist (keeps drawer compact)
                        MenuRow {
                            visible: AudioService.sources.length > 2
                            Layout.fillWidth: true
                            iconName: "mic"
                            label: AudioService.defaultSource
                                ? AudioService.nodeLabel(AudioService.defaultSource)
                                : "Input Device"
                            active: root.micExpanded
                            elevated: true
                            showChevron: true
                            chevronIcon: "chevron-down"
                            chevronRotation: root.micExpanded ? 180 : 0
                            onClicked: root.micExpanded = !root.micExpanded
                        }

                        // Input Device Selector (always shown for 1-2 sources; expanded on click for >2)
                        ColumnLayout {
                            visible: AudioService.sources.length > 0 && (AudioService.sources.length <= 2 || root.micExpanded)
                            Layout.fillWidth: true
                            spacing: 2

                            Repeater {
                                model: AudioService.sources

                                delegate: MenuRow {
                                    id: sourceItem
                                    required property var modelData
                                    readonly property bool isDefault: AudioService.isDefaultSource(modelData)

                                    Layout.fillWidth: true
                                    iconName: AudioService.sourceDeviceIconName(modelData, isDefault)
                                    label: AudioService.nodeLabel(modelData)
                                    active: isDefault
                                    elevated: true
                                    onClicked: AudioService.setDefaultSource(modelData)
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
                        spacing: Theme.spacingSm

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
                                spacing: Theme.spacingXs

                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: Theme.spacingSm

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
                                        color: streamRow.sMuted ? Theme.danger : Theme.textMuted
                                        font.family: Theme.fontMono
                                        font.pixelSize: Theme.fontSizeXs
                                    }
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: Theme.spacingSm

                                    IconButton {
                                        iconName: streamRow.sMuted ? "volume-mute" : "volume-medium"
                                        danger: streamRow.sMuted
                                        size: 24
                                        iconSize: 13
                                        elevated: true
                                        onClicked: AudioService.toggleNodeMute(streamRow.modelData)
                                    }

                                    Slider {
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
                        spacing: Theme.spacingSm

                        GridLayout {
                            Layout.fillWidth: true
                            columns: 3
                            columnSpacing: Theme.spacingSm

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
                            spacing: Theme.spacingXs

                            RowLayout {
                                Layout.fillWidth: true
                                Layout.leftMargin: Theme.spacingXs
                                spacing: Theme.spacingSm

                                Text {
                                    text: NetworkService.wifiScanning ? "Scanning\u2026" : "Wi-Fi Networks"
                                    color: Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: Theme.fontSizeXs
                                }

                                Item { Layout.fillWidth: true }

                                IconButton {
                                    iconName: "reload"
                                    size: 24
                                    iconSize: 12
                                    elevated: true
                                    tooltip: "Rescan Wi-Fi"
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
                                Layout.leftMargin: Theme.spacingSm
                                text: "No networks found"
                                color: Theme.textMuted
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                            }

                            Repeater {
                                model: NetworkService.wifiNetworks.slice(0, 5)

                                delegate: MenuRow {
                                    id: wifiRow
                                    required property var modelData

                                    Layout.fillWidth: true
                                    iconName: modelData.inUse ? "check" : "wifi"
                                    iconSize: 13
                                    label: modelData.ssid || ""
                                    trailingIconName: ((modelData.security || "").length > 0 && !modelData.inUse) ? "lock" : ""
                                    trailingText: modelData.signal + "%"
                                    active: !!modelData.inUse
                                    elevated: true
                                    onClicked: {
                                        if (modelData.inUse) {
                                            NetworkService.disconnectWifi();
                                        } else {
                                            NetworkService.connectWifi(modelData.ssid);
                                        }
                                    }
                                }
                            }
                        }

                        // Expandable Paired Bluetooth Devices (when Bluetooth powered & expanded)
                        ColumnLayout {
                            visible: NetworkService.bluetoothPowered && root.btExpanded
                            Layout.fillWidth: true
                            spacing: Theme.spacingXs

                            RowLayout {
                                Layout.fillWidth: true
                                Layout.leftMargin: Theme.spacingXs
                                spacing: Theme.spacingSm

                                Text {
                                    text: "Bluetooth Devices"
                                    color: Theme.textMuted
                                    font.family: Theme.fontMono
                                    font.pixelSize: Theme.fontSizeXs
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
                                Layout.leftMargin: Theme.spacingSm
                                text: "No paired devices"
                                color: Theme.textMuted
                                font.family: Theme.fontSans
                                font.pixelSize: Theme.fontSizeXs
                            }

                            Repeater {
                                model: NetworkService.bluetoothDevices.slice(0, 4)

                                delegate: MenuRow {
                                    id: btRow
                                    required property var modelData

                                    Layout.fillWidth: true
                                    indicatorType: "dot"
                                    dotColor: modelData.connected ? Theme.accent : Theme.textMuted
                                    label: modelData.name || modelData.mac
                                    trailingText: modelData.connected ? "Connected" : "Connect"
                                    trailingTextColor: modelData.connected ? Theme.accent : Theme.textMuted
                                    active: !!modelData.connected
                                    elevated: true
                                    onClicked: NetworkService.toggleBluetoothDevice(
                                        modelData.mac,
                                        modelData.connected
                                    )
                                }
                            }
                        }
                    }

                    // ---------------------------------------------------------
                    // 4. Display Brightness (DDC/CI)
                    // ---------------------------------------------------------
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: Theme.spacingSm

                        // Hardware DDC/CI Brightness Sliders (hidden until ddcutil detects readable monitors)
                        ColumnLayout {
                            visible: BrightnessService.available && BrightnessService.displays.length > 0
                            Layout.fillWidth: true
                            spacing: Theme.spacingSm

                            SectionHeader {
                                title: "Display"
                                trailing: ""
                            }

                            Repeater {
                                model: BrightnessService.displays

                                delegate: ColumnLayout {
                                    id: brightnessRow
                                    required property var modelData
                                    required property int index

                                    Layout.fillWidth: true
                                    spacing: 2

                                    RowLayout {
                                        Layout.fillWidth: true
                                        spacing: Theme.spacingSm

                                        Image {
                                            Layout.preferredWidth: 13
                                            Layout.preferredHeight: 13
                                            Layout.alignment: Qt.AlignVCenter
                                            source: Theme.svgIcon("monitor", Theme.textSecondary)
                                            sourceSize: Qt.size(26, 26)
                                            smooth: true
                                        }

                                        Text {
                                            Layout.fillWidth: true
                                            text: brightnessRow.modelData ? brightnessRow.modelData.label : ""
                                            color: Theme.textPrimary
                                            font.family: Theme.fontSans
                                            font.pixelSize: Theme.fontSizeXs
                                            font.weight: Font.Medium
                                            elide: Text.ElideRight
                                        }

                                        Text {
                                            text: (brightnessRow.modelData ? brightnessRow.modelData.percent : 0) + "%"
                                            color: Theme.textSecondary
                                            font.family: Theme.fontMono
                                            font.pixelSize: Theme.fontSizeXs
                                        }
                                    }

                                    Slider {
                                        Layout.fillWidth: true
                                        value: brightnessRow.modelData ? brightnessRow.modelData.value : 0.0
                                        trackHeight: 4
                                        stepSize: 0.05
                                        onSeekValue: v => BrightnessService.setBrightness(brightnessRow.index, v)
                                        onWheelStep: d => BrightnessService.adjustBrightness(brightnessRow.index, d)
                                    }
                                }
                            }
                        }

                    }

                    // ---------------------------------------------------------
                    // 5. Audio / Perf Profiles & Display Power
                    // ---------------------------------------------------------
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: 1
                        color: Theme.divider
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: Theme.spacingSm

                        SectionHeader {
                            title: "Audio Profile"
                            trailing: HyprIpc.audioProfile
                            trailingColor: Theme.accent
                        }

                        RowLayout {
                            Layout.fillWidth: true
                            spacing: Theme.spacingSm

                            ProfileOptionBtn {
                                label: "Music"
                                active: HyprIpc.audioProfile === "music"
                                onClicked: HyprIpc.setAudioProfile("music")
                            }

                            ProfileOptionBtn {
                                label: "Cinema"
                                active: HyprIpc.audioProfile === "cinema"
                                onClicked: HyprIpc.setAudioProfile("cinema")
                            }

                            ProfileOptionBtn {
                                label: "Game"
                                active: HyprIpc.audioProfile === "game"
                                onClicked: HyprIpc.setAudioProfile("game")
                            }
                        }

                        SectionHeader {
                            title: "Performance"
                            trailing: HyprIpc.perfProfile
                            trailingColor: HyprIpc.perfProfile === "game" ? Theme.accent : Theme.textSecondary
                        }

                        RowLayout {
                            Layout.fillWidth: true
                            spacing: Theme.spacingSm

                            ProfileOptionBtn {
                                label: "Desktop"
                                active: HyprIpc.perfProfile === "desktop"
                                onClicked: HyprIpc.setPerfProfile("desktop")
                            }

                            ProfileOptionBtn {
                                label: "Game"
                                active: HyprIpc.perfProfile === "game"
                                onClicked: HyprIpc.setPerfProfile("game")
                            }
                        }

                        MenuRow {
                            Layout.fillWidth: true
                            iconName: "monitor"
                            label: "Display Off (DPMS)"
                            elevated: true
                            onClicked: HyprIpc.setDpms(false)
                        }
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Inline Drawer-Specific Components
    // -------------------------------------------------------------------------
    component SectionHeader: RowLayout {
        property string title: ""
        property string trailing: ""
        property color trailingColor: Theme.textSecondary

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
            color: parent.trailingColor
            font.family: Theme.fontMono
            font.pixelSize: Theme.fontSizeXs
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
        implicitHeight: 66
        radius: Theme.radiusSm
        opacity: busy ? 0.65 : 1.0
        color: active
            ? (qtArea.containsPress ? Theme.accentSoftPressed : (qtArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
            : (qtArea.containsPress ? Theme.bgInteractivePressed : (qtArea.containsMouse ? Theme.bgInteractiveHover : Theme.bgInteractive))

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
            anchors.margins: Theme.spacingSm
            spacing: Theme.spacingXs

            RowLayout {
                Layout.fillWidth: true
                spacing: Theme.spacingXs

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
                    font.pixelSize: Theme.fontSizeXs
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

        implicitWidth: rpbRow.implicitWidth + Theme.spacingMd
        implicitHeight: 24
        radius: Theme.radiusXs
        opacity: busy ? 0.55 : 1.0
        color: rpbArea.containsPress
            ? Theme.dangerSoftPressed
            : (rpbArea.containsMouse ? Theme.dangerSoftHover : Theme.bgInteractive)

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Row {
            id: rpbRow
            anchors.centerIn: parent
            spacing: Theme.spacingXs

            Image {
                anchors.verticalCenter: parent.verticalCenter
                source: Theme.svgIcon(
                    "power",
                    (rpbArea.containsMouse || rpbArea.containsPress) ? Theme.danger : Theme.textSecondary
                )
                width: 11
                height: 11
                sourceSize: Qt.size(22, 22)
                smooth: true
            }

            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: rpb.label
                color: (rpbArea.containsMouse || rpbArea.containsPress) ? Theme.danger : Theme.textSecondary
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeXs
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

    component ProfileOptionBtn: Rectangle {
        id: pob
        property string label: ""
        property bool active: false
        signal clicked()

        Layout.fillWidth: true
        implicitHeight: 32
        radius: Theme.radiusSm
        color: active
            ? (pobArea.containsPress ? Theme.accentSoftPressed : (pobArea.containsMouse ? Theme.accentSoftHover : Theme.accentSoftOpaque))
            : (pobArea.containsPress ? Theme.bgInteractivePressed : (pobArea.containsMouse ? Theme.bgInteractiveHover : Theme.bgInteractive))

        Behavior on color {
            ColorAnimation { duration: Theme.animFast }
        }

        Row {
            anchors.centerIn: parent
            spacing: Theme.spacingSm - 2

            Rectangle {
                anchors.verticalCenter: parent.verticalCenter
                width: 5
                height: 5
                radius: 3
                color: pob.active ? Theme.accent : Theme.textMuted
            }

            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: pob.label
                color: pob.active
                    ? Theme.accent
                    : ((pobArea.containsMouse || pobArea.containsPress) ? Theme.textPrimary : Theme.textSecondary)
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                font.weight: Font.Medium
            }
        }

        MouseArea {
            id: pobArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: pob.clicked()
        }
    }
}
