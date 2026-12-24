pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    // -------------------------------------------------------------------------
    // Summary Network State (Bar & Quick Indicators)
    // -------------------------------------------------------------------------
    property bool connected: false
    property string connectionType: "none" // "ethernet" | "wifi" | "none"
    property string connectionName: "Offline"
    property string lastError: ""

    // -------------------------------------------------------------------------
    // Ethernet State (Real NetworkManager Interface)
    // -------------------------------------------------------------------------
    property bool ethernetAvailable: false
    property string ethernetDevice: ""
    property bool ethernetConnected: false
    property string ethernetState: "unavailable" // connected | disconnected | connecting | unmanaged | unavailable
    property string ethernetConnection: ""
    property bool ethernetBusy: false

    // -------------------------------------------------------------------------
    // Wi-Fi State & Scan Results
    // -------------------------------------------------------------------------
    property bool wifiAvailable: false
    property string wifiDevice: ""
    property bool wifiEnabled: false
    property bool wifiConnected: false
    property string wifiSsid: ""
    property int wifiSignal: 0
    property var wifiNetworks: [] // [{ ssid, signal, security, inUse }]
    property bool wifiScanning: false
    property bool wifiBusy: false

    // -------------------------------------------------------------------------
    // Bluetooth State (rfkill-aware BlueZ)
    // -------------------------------------------------------------------------
    property bool bluetoothAvailable: false
    property bool bluetoothPowered: false
    property bool bluetoothSoftBlocked: false
    property bool bluetoothBusy: false
    property var bluetoothDevices: [] // [{ mac, name, connected }]
    readonly property var btDevices: bluetoothDevices
    readonly property int connectedBluetoothCount: bluetoothDevices.filter(d => d.connected).length

    readonly property string networkIcon: {
        if (!connected)
            return "network-offline-symbolic";
        if (connectionType === "ethernet")
            return "network-wired-symbolic";
        if (wifiSignal >= 75)
            return "network-wireless-signal-excellent-symbolic";
        if (wifiSignal >= 50)
            return "network-wireless-signal-good-symbolic";
        if (wifiSignal >= 25)
            return "network-wireless-signal-ok-symbolic";
        return "network-wireless-signal-weak-symbolic";
    }

    readonly property string networkIconName: {
        if (!connected)
            return "network-off";
        if (connectionType === "ethernet")
            return "ethernet";
        return "wifi";
    }

    // -------------------------------------------------------------------------
    // Persistent Radio Toggle State ($XDG_STATE_HOME/gwm/network_state.json)
    // -------------------------------------------------------------------------
    readonly property string stateFilePath: StateStore.path("network_state.json")

    property bool _prefsLoaded: false
    property bool _hasSavedEthPref: false
    property bool _savedEthEnabled: true
    property bool _ethPrefApplied: false
    property int _ethApplyAttempts: 0
    property bool _hasSavedBtPref: false
    property bool _savedBtPowered: false
    property bool _btPrefApplied: false
    property int _btApplyAttempts: 0
    property bool _hasSavedWifiPref: false
    property bool _savedWifiEnabled: false
    property bool _wifiPrefApplied: false
    property int _wifiApplyAttempts: 0
    property bool _nmProbed: false
    property bool _btProbed: false
    property bool _nmcliAvailable: false
    property bool _bluetoothctlAvailable: false
    property int _nmMonitorRestarts: 0
    readonly property int _maxPrefApplyAttempts: 6

    FileView {
        id: networkStateFile
        path: root.stateFilePath
        preload: true
        printErrors: false
        onLoaded: {
            root._parseStoredNetworkState(networkStateFile.text());
            root._prefsLoaded = true;
            root._maybeApplySavedPrefs();
        }
        onLoadFailed: {
            // Normal on first boot before user toggles Wi-Fi or Bluetooth.
            root._prefsLoaded = true;
        }
    }

    // -------------------------------------------------------------------------
    // Binary Existence Probe + Event-Driven NetworkManager Monitoring
    // -------------------------------------------------------------------------
    Process {
        id: toolProbeProc
        running: true
        command: [
            "sh",
            "-c",
            "command -v nmcli >/dev/null 2>&1 && echo nmcli; "
            + "command -v bluetoothctl >/dev/null 2>&1 && echo bluetoothctl; true"
        ]
        stdout: StdioCollector {
            onStreamFinished: {
                const found = (text || "").split(/\r?\n/);
                root._nmcliAvailable = found.indexOf("nmcli") !== -1;
                root._bluetoothctlAvailable = found.indexOf("bluetoothctl") !== -1;
                if (root._nmcliAvailable)
                    nmMonitorProc.running = true;
                root.refresh();
            }
        }
    }

    Process {
        id: nmMonitorProc
        command: ["nmcli", "monitor"]
        stdout: SplitParser {
            onRead: data => root._onNmMonitorLine(data)
        }
        stderr: StdioCollector {
            onStreamFinished: {
                const msg = (text || "").trim();
                if (msg.length > 0)
                    console.warn("[NetworkService] nmcli monitor:", msg.split("\n")[0]);
            }
        }
        onExited: exitCode => {
            nmMonitorStableTimer.stop();
            if (exitCode === 126 || exitCode === 127) {
                root._nmcliAvailable = false;
                return;
            }
            if (!root._nmcliAvailable)
                return;
            root._nmMonitorRestarts = Math.min(root._nmMonitorRestarts + 1, 6);
            nmMonitorRestartTimer.interval = Math.min(60000, 1000 * Math.pow(2, root._nmMonitorRestarts - 1));
            nmMonitorRestartTimer.restart();
            root._scheduleRefreshBurst();
        }
        onRunningChanged: {
            if (running)
                nmMonitorStableTimer.restart();
            else
                nmMonitorStableTimer.stop();
        }
    }

    // -------------------------------------------------------------------------
    // Status Polling Processes
    // -------------------------------------------------------------------------
    Process {
        id: nmStatusProc
        command: [
            "sh",
            "-c",
            "nmcli -t -f DEVICE,TYPE,STATE,CONNECTION device status 2>/dev/null; "
            + "echo '---WIFI---'; nmcli radio wifi 2>/dev/null; "
            + "echo '---NETS---'; nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY device wifi list --rescan no 2>/dev/null"
        ]
        stdout: StdioCollector {
            onStreamFinished: root._parseNetwork(text)
        }
    }

    Process {
        id: wifiScanProc
        command: [
            "nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY",
            "device", "wifi", "list", "--rescan", "yes"
        ]
        stdout: StdioCollector {
            onStreamFinished: root._parseWifiNetworks(text)
        }
        onExited: {
            root.wifiScanning = false;
        }
    }

    Process {
        id: btStatusProc
        command: [
            "sh",
            "-c",
            "rfkill list bluetooth 2>/dev/null; "
            + "echo '---SHOW---'; bluetoothctl show 2>/dev/null; "
            + "echo '---DEVS---'; bluetoothctl devices Paired 2>/dev/null || bluetoothctl devices 2>/dev/null; "
            + "echo '---CONN---'; bluetoothctl devices Connected 2>/dev/null"
        ]
        stdout: StdioCollector {
            onStreamFinished: root._parseBluetooth(text)
        }
    }

    // -------------------------------------------------------------------------
    // Independent Action Processes (Zero Overlap / Zero Dropped Toggles)
    // -------------------------------------------------------------------------
    Process {
        id: ethActionProc
        stderr: StdioCollector {
            onStreamFinished: {
                const err = text.trim();
                if (err.length > 0)
                    root.lastError = err.split("\n")[0];
            }
        }
        onExited: exitCode => {
            root.ethernetBusy = false;
            if (exitCode === 0)
                root.lastError = "";
            root._scheduleRefreshBurst();
        }
    }

    Process {
        id: wifiActionProc
        property bool scanAfter: false
        stderr: StdioCollector {
            onStreamFinished: {
                const err = text.trim();
                if (err.length > 0)
                    root.lastError = err.split("\n")[0];
            }
        }
        onExited: exitCode => {
            root.wifiBusy = false;
            if (exitCode === 0)
                root.lastError = "";
            root._scheduleRefreshBurst();
            if (exitCode === 0 && scanAfter) {
                scanAfter = false;
                wifiPostEnableScanTimer.restart();
            } else {
                scanAfter = false;
            }
        }
    }

    Process {
        id: btActionProc
        stderr: StdioCollector {
            onStreamFinished: {
                const err = text.trim();
                if (err.length > 0)
                    root.lastError = err.split("\n")[0];
            }
        }
        onExited: exitCode => {
            root.bluetoothBusy = false;
            if (exitCode === 0)
                root.lastError = "";
            root._scheduleRefreshBurst();
        }
    }

    // -------------------------------------------------------------------------
    // Timers (Event debounce + slow fallback + post-action confirmation bursts)
    // -------------------------------------------------------------------------
    Timer {
        id: nmMonitorDebounce
        interval: 450
        repeat: false
        onTriggered: root.refresh()
    }

    Timer {
        id: nmMonitorRestartTimer
        interval: 2000
        repeat: false
        onTriggered: {
            if (root._nmcliAvailable && !nmMonitorProc.running)
                nmMonitorProc.running = true;
        }
    }

    Timer {
        id: nmMonitorStableTimer
        interval: 15000
        repeat: false
        onTriggered: root._nmMonitorRestarts = 0
    }

    // Safety fallback only while `nmcli monitor` is unavailable/disconnected.
    Timer {
        interval: 30000
        repeat: true
        running: true
        onTriggered: {
            if (!nmMonitorProc.running)
                root.refresh();
        }
    }

    Timer {
        id: refreshBurstShort
        interval: 500
        repeat: false
        onTriggered: root.refresh()
    }

    Timer {
        id: refreshBurstLong
        interval: 1500
        repeat: false
        onTriggered: root.refresh()
    }

    Timer {
        id: wifiPostEnableScanTimer
        interval: 1200
        repeat: false
        onTriggered: {
            if (root.wifiEnabled)
                root.refreshWifiScan();
        }
    }

    // Retry timer for boot-time radio preference restoration if BlueZ / NetworkManager
    // were still initializing on the first probe.
    Timer {
        id: prefRetryTimer
        interval: 1500
        repeat: false
        onTriggered: {
            root.refresh();
            root._maybeApplySavedPrefs();
        }
    }

    // -------------------------------------------------------------------------
    // Public Actions
    // -------------------------------------------------------------------------
    function _onNmMonitorLine(line) {
        if (!line || String(line).trim().length === 0)
            return;
        nmMonitorDebounce.restart();
    }

    function refresh() {
        if (!nmStatusProc.running)
            nmStatusProc.running = true;
        if (!btStatusProc.running)
            btStatusProc.running = true;
    }

    function _scheduleRefreshBurst() {
        refresh();
        refreshBurstShort.restart();
        refreshBurstLong.restart();
    }

    function toggleEthernet() {
        if (ethActionProc.running)
            return;
        if (!ethernetAvailable || ethernetDevice.length === 0) {
            lastError = "No Ethernet interface detected";
            return;
        }
        if (ethernetState === "unmanaged") {
            lastError = ethernetDevice + " is unmanaged by NetworkManager";
            return;
        }

        const target = !(ethernetConnected || ethernetState === "connecting");
        _hasSavedEthPref = true;
        _savedEthEnabled = target;
        _ethPrefApplied = true;
        _ethApplyAttempts = 0;
        _persistNetworkState();
        _applyEthernetEnabled(target);
    }

    function _applyEthernetEnabled(targetEnabled) {
        if (ethActionProc.running || !ethernetAvailable || ethernetDevice.length === 0)
            return;
        if (ethernetState === "unmanaged")
            return;

        lastError = "";
        ethernetBusy = true;
        const dev = ethernetDevice;
        const conn = ethernetConnection;

        if (!targetEnabled) {
            ethActionProc.command = ["nmcli", "device", "disconnect", dev];
        } else if (conn.length > 0) {
            ethActionProc.command = [
                "sh", "-c",
                "nmcli device connect \"$1\" || nmcli connection up \"$2\"",
                "gwm-eth-up", dev, conn
            ];
        } else {
            ethActionProc.command = ["nmcli", "device", "connect", dev];
        }
        ethActionProc.running = true;
    }

    function _parseStoredNetworkState(raw) {
        const text = (raw || "").trim();
        if (text.length === 0)
            return;
        try {
            const parsed = JSON.parse(text);
            if (parsed && typeof parsed === "object") {
                if (typeof parsed.ethernet_enabled === "boolean") {
                    _hasSavedEthPref = true;
                    _savedEthEnabled = parsed.ethernet_enabled;
                }
                if (typeof parsed.bluetooth_powered === "boolean") {
                    _hasSavedBtPref = true;
                    _savedBtPowered = parsed.bluetooth_powered;
                }
                if (typeof parsed.wifi_enabled === "boolean") {
                    _hasSavedWifiPref = true;
                    _savedWifiEnabled = parsed.wifi_enabled;
                }
            }
        } catch (e) {
            console.warn("[NetworkService] Failed to parse network_state.json:", e);
        }
    }

    function _persistNetworkState() {
        const payload = {};
        if (_hasSavedBtPref)
            payload.bluetooth_powered = _savedBtPowered;
        if (_hasSavedWifiPref)
            payload.wifi_enabled = _savedWifiEnabled;
        if (_hasSavedEthPref)
            payload.ethernet_enabled = _savedEthEnabled;
        StateStore.save("network_state.json", payload);
    }

    function _maybeApplySavedPrefs() {
        if (!_prefsLoaded)
            return;

        let needsRetry = false;

        if (_btProbed && !_btPrefApplied && _hasSavedBtPref) {
            // When target is OFF, also require rfkill soft-block so systemd-rfkill
            // keeps Bluetooth powered down across reboots before BlueZ AutoEnable runs.
            const btMatches = _savedBtPowered
                ? (bluetoothPowered && !bluetoothSoftBlocked)
                : (!bluetoothPowered && bluetoothSoftBlocked);

            if (btMatches) {
                _btPrefApplied = true;
            } else if (!bluetoothAvailable && _btApplyAttempts < _maxPrefApplyAttempts) {
                _btApplyAttempts += 1;
                needsRetry = true;
            } else if (bluetoothAvailable) {
                if (btActionProc.running) {
                    needsRetry = true;
                } else if (_btApplyAttempts < _maxPrefApplyAttempts) {
                    _btApplyAttempts += 1;
                    _applyBluetoothPowered(_savedBtPowered);
                    needsRetry = true;
                } else {
                    _btPrefApplied = true;
                }
            } else {
                _btPrefApplied = true;
            }
        }

        if (_nmProbed && !_wifiPrefApplied && _hasSavedWifiPref) {
            if (!wifiAvailable) {
                if (_wifiApplyAttempts < _maxPrefApplyAttempts) {
                    _wifiApplyAttempts += 1;
                    needsRetry = true;
                } else {
                    _wifiPrefApplied = true;
                }
            } else if (wifiEnabled === _savedWifiEnabled) {
                _wifiPrefApplied = true;
            } else if (wifiActionProc.running) {
                needsRetry = true;
            } else if (_wifiApplyAttempts < _maxPrefApplyAttempts) {
                _wifiApplyAttempts += 1;
                _applyWifiEnabled(_savedWifiEnabled);
                needsRetry = true;
            } else {
                _wifiPrefApplied = true;
            }
        }

        if (_nmProbed && !_ethPrefApplied && _hasSavedEthPref) {
            const ethActive = ethernetConnected || ethernetState === "connecting";
            if (!ethernetAvailable || ethernetState === "unmanaged") {
                if (_ethApplyAttempts < _maxPrefApplyAttempts) {
                    _ethApplyAttempts += 1;
                    needsRetry = true;
                } else {
                    _ethPrefApplied = true;
                }
            } else if (ethActive === _savedEthEnabled) {
                _ethPrefApplied = true;
            } else if (ethActionProc.running) {
                needsRetry = true;
            } else if (_ethApplyAttempts < _maxPrefApplyAttempts) {
                _ethApplyAttempts += 1;
                _applyEthernetEnabled(_savedEthEnabled);
                needsRetry = true;
            } else {
                _ethPrefApplied = true;
            }
        }

        if (needsRetry) {
            prefRetryTimer.restart();
        } else {
            prefRetryTimer.stop();
        }
    }

    function _applyWifiEnabled(targetEnabled) {
        if (wifiActionProc.running || !wifiAvailable)
            return;
        lastError = "";
        wifiBusy = true;
        if (!targetEnabled) {
            wifiActionProc.scanAfter = false;
            wifiActionProc.command = ["nmcli", "radio", "wifi", "off"];
        } else {
            wifiActionProc.scanAfter = true;
            wifiActionProc.command = [
                "sh", "-c",
                "rfkill unblock wifi 2>/dev/null || true; nmcli radio wifi on"
            ];
        }
        wifiActionProc.running = true;
    }

    function _applyBluetoothPowered(targetPowered) {
        if (btActionProc.running)
            return;
        lastError = "";
        bluetoothBusy = true;
        if (!targetPowered) {
            // Power down via BlueZ and soft-block via rfkill so systemd-rfkill persists
            // the off state across reboots (preventing BlueZ AutoEnable=true from
            // turning the adapter back on before Quickshell starts).
            btActionProc.command = [
                "sh", "-c",
                "bluetoothctl power off >/dev/null 2>&1 || true; "
                + "rfkill block bluetooth 2>/dev/null || true; "
                + "show=\"$(bluetoothctl show 2>/dev/null || true)\"; "
                + "if printf '%s\\n' \"$show\" | grep -q 'Powered: yes'; then "
                + "  bluetoothctl power off; "
                + "fi"
            ];
        } else {
            // Unblock rfkill first; wait cleanly through BlueZ's off-enabling transition
            // so we never hit org.bluez.Error.Busy or leave stale errors.
            btActionProc.command = [
                "sh", "-c",
                "rfkill unblock bluetooth 2>/dev/null || true; "
                + "for _ in 1 2 3 4 5 6 7 8; do "
                + "  show=\"$(bluetoothctl show 2>/dev/null)\"; "
                + "  if printf '%s\\n' \"$show\" | grep -q 'Powered: yes'; then exit 0; fi; "
                + "  if ! printf '%s\\n' \"$show\" | grep -q 'PowerState: off-enabling'; then "
                + "    if bluetoothctl power on >/dev/null 2>&1; then exit 0; fi; "
                + "  fi; "
                + "  sleep 0.25; "
                + "done; "
                + "bluetoothctl power on"
            ];
        }
        btActionProc.running = true;
    }

    function toggleWifi() {
        if (wifiActionProc.running)
            return;
        if (!wifiAvailable) {
            lastError = "No Wi-Fi adapter detected";
            return;
        }
        const target = !wifiEnabled;
        _hasSavedWifiPref = true;
        _savedWifiEnabled = target;
        _wifiPrefApplied = true;
        _wifiApplyAttempts = 0;
        _persistNetworkState();
        _applyWifiEnabled(target);
    }

    function refreshWifiScan() {
        if (!wifiAvailable || !wifiEnabled || wifiScanProc.running)
            return;
        wifiScanning = true;
        wifiScanProc.running = true;
    }

    function connectWifi(ssid) {
        if (!ssid || ssid.length === 0 || wifiActionProc.running)
            return;
        lastError = "";
        wifiBusy = true;
        wifiActionProc.scanAfter = false;
        wifiActionProc.command = [
            "sh", "-c",
            "nmcli connection up id \"$1\" 2>/dev/null || nmcli device wifi connect \"$1\"",
            "gwm-wifi-connect", String(ssid)
        ];
        wifiActionProc.running = true;
    }

    function disconnectWifi() {
        if (!wifiAvailable || wifiDevice.length === 0 || wifiActionProc.running)
            return;
        lastError = "";
        wifiBusy = true;
        wifiActionProc.scanAfter = false;
        wifiActionProc.command = ["nmcli", "device", "disconnect", wifiDevice];
        wifiActionProc.running = true;
    }

    function toggleBluetooth() {
        if (btActionProc.running)
            return;
        const target = !bluetoothPowered;
        _hasSavedBtPref = true;
        _savedBtPowered = target;
        _btPrefApplied = true;
        _btApplyAttempts = 0;
        _persistNetworkState();
        _applyBluetoothPowered(target);
    }

    function toggleBluetoothDevice(mac, currentlyConnected) {
        if (!mac || mac.length === 0 || btActionProc.running)
            return;
        let isConn = currentlyConnected;
        if (isConn === undefined || isConn === null) {
            isConn = false;
            for (let i = 0; i < bluetoothDevices.length; i++) {
                if (bluetoothDevices[i].mac === mac) {
                    isConn = !!bluetoothDevices[i].connected;
                    break;
                }
            }
        }
        lastError = "";
        bluetoothBusy = true;
        const verb = isConn ? "disconnect" : "connect";
        btActionProc.command = ["bluetoothctl", verb, mac];
        btActionProc.running = true;
    }

    function toggleBtDevice(mac) {
        toggleBluetoothDevice(mac, undefined);
    }

    // -------------------------------------------------------------------------
    // Parsers
    // -------------------------------------------------------------------------
    function _splitNmcliFields(line) {
        // nmcli -t escapes literal ':' as '\:' and '\' as '\\'
        const out = [];
        let cur = "";
        for (let i = 0; i < line.length; i++) {
            const ch = line.charAt(i);
            if (ch === "\\" && i + 1 < line.length) {
                cur += line.charAt(i + 1);
                i++;
            } else if (ch === ":") {
                out.push(cur);
                cur = "";
            } else {
                cur += ch;
            }
        }
        out.push(cur);
        return out;
    }

    function _parseNetwork(raw) {
        if (!raw)
            return;
        const sec1 = raw.split("---WIFI---");
        const devLines = (sec1[0] || "").trim().split("\n");
        const sec2 = (sec1[1] || "").split("---NETS---");
        const radioStr = (sec2[0] || "").trim().toLowerCase();
        const netsRaw = sec2[1] || "";

        wifiEnabled = (radioStr === "enabled");

        let ethAvail = false;
        let ethDev = "";
        let ethConn = false;
        let ethState = "unavailable";
        let ethConnName = "";

        let wAvail = false;
        let wDev = "";
        let wConn = false;
        let wSsid = "";

        for (let i = 0; i < devLines.length; i++) {
            const line = devLines[i].trim();
            if (line.length === 0)
                continue;
            const parts = _splitNmcliFields(line);
            if (parts.length < 4)
                continue;
            const devName = parts[0];
            const devType = parts[1];
            const devState = parts[2];
            const connName = parts.slice(3).join(":");

            if (devType === "ethernet") {
                const isConnected = devState === "connected";
                // Prefer a connected ethernet device over a secondary disconnected NIC.
                if (!ethAvail || isConnected) {
                    ethAvail = true;
                    ethDev = devName;
                    ethState = devState;
                    ethConn = isConnected;
                    ethConnName = connName || "";
                }
            } else if (devType === "wifi") {
                const isConnected = devState === "connected";
                if (!wAvail || isConnected) {
                    wAvail = true;
                    wDev = devName;
                    wConn = isConnected;
                    wSsid = isConnected ? (connName || "") : "";
                }
            }
        }

        ethernetAvailable = ethAvail;
        ethernetDevice = ethDev;
        ethernetConnected = ethConn;
        ethernetState = ethState;
        ethernetConnection = ethConnName;

        wifiAvailable = wAvail;
        wifiDevice = wDev;
        wifiConnected = wConn;
        wifiSsid = wSsid;

        if (ethConn) {
            connected = true;
            connectionType = "ethernet";
            connectionName = ethConnName || ethDev || "Ethernet";
        } else if (wConn) {
            connected = true;
            connectionType = "wifi";
            connectionName = wSsid || "Wi-Fi";
        } else {
            connected = false;
            connectionType = "none";
            connectionName = "Offline";
        }

        if (wifiEnabled) {
            _parseWifiNetworks(netsRaw);
        } else {
            wifiSignal = 0;
            wifiNetworks = [];
        }

        _nmProbed = true;
        _maybeApplySavedPrefs();
    }

    function _parseWifiNetworks(raw) {
        const lines = (raw || "").trim().split("\n");
        const bySsid = ({});
        let activeSig = 0;

        for (let i = 0; i < lines.length; i++) {
            const line = lines[i].trim();
            if (line.length === 0)
                continue;
            const parts = _splitNmcliFields(line);
            if (parts.length < 4)
                continue;
            const inUse = parts[0].trim() === "*";
            const ssid = parts[1].trim();
            const sig = parseInt(parts[2], 10);
            const signal = isNaN(sig) ? 0 : Math.max(0, Math.min(100, sig));
            const security = parts.slice(3).join(":").trim();

            if (ssid.length === 0)
                continue;

            if (inUse) {
                activeSig = signal;
                if (wifiSsid.length === 0)
                    wifiSsid = ssid;
            }

            const existing = bySsid[ssid];
            if (!existing || inUse || (!existing.inUse && signal > existing.signal)) {
                bySsid[ssid] = {
                    ssid: ssid,
                    signal: signal,
                    security: security,
                    inUse: inUse
                };
            }
        }

        const list = Object.keys(bySsid).map(k => bySsid[k]);
        list.sort((a, b) => {
            if (a.inUse !== b.inUse)
                return a.inUse ? -1 : 1;
            if (a.signal !== b.signal)
                return b.signal - a.signal;
            return a.ssid.localeCompare(b.ssid);
        });

        wifiSignal = activeSig;
        wifiNetworks = list;
    }

    function _parseBluetooth(raw) {
        if (!raw)
            return;
        const sec1 = raw.split("---SHOW---");
        const rfkillSec = (sec1[0] || "").toLowerCase();
        const sec2 = (sec1[1] || "").split("---DEVS---");
        const showSec = sec2[0] || "";
        const showLower = showSec.toLowerCase();
        const sec3 = (sec2[1] || "").split("---CONN---");
        const devLines = (sec3[0] || "").trim().split("\n");
        const connLines = (sec3[1] || "").trim().split("\n");

        bluetoothSoftBlocked = rfkillSec.indexOf("soft blocked: yes") !== -1;
        bluetoothAvailable = showLower.indexOf("controller ") !== -1 || rfkillSec.indexOf("bluetooth") !== -1;
        bluetoothPowered = showLower.indexOf("powered: yes") !== -1;

        const connSet = ({});
        for (let i = 0; i < connLines.length; i++) {
            const m = connLines[i].match(/^Device\s+([0-9A-Fa-f:]{17})\s+(.*)$/);
            if (m)
                connSet[m[1]] = true;
        }

        const list = [];
        for (let j = 0; j < devLines.length; j++) {
            const m = devLines[j].match(/^Device\s+([0-9A-Fa-f:]{17})\s+(.*)$/);
            if (m) {
                list.push({
                    mac: m[1],
                    name: m[2] || m[1],
                    connected: !!connSet[m[1]]
                });
            }
        }
        list.sort((a, b) => (a.connected === b.connected) ? a.name.localeCompare(b.name) : (a.connected ? -1 : 1));
        bluetoothDevices = list;

        _btProbed = true;
        _maybeApplySavedPrefs();
    }
}
