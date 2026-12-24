pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    // Core CPU & Memory telemetry
    property int cpuPercent: 0
    property bool cpuTempAvailable: false
    property int cpuTemp: 0
    property int memPercent: 0
    property real memUsedGb: 0.0
    property real memTotalGb: 0.0

    // GPU telemetry (persistent streaming nvidia-smi)
    property bool gpuAvailable: false
    property int gpuTemp: 0
    property int gpuPercent: 0
    property int gpuVramUsedMb: 0
    property int gpuVramTotalMb: 0
    property real gpuPowerWatts: 0.0
    property int gpuClockMhz: 0
    property int gpuFanPercent: 0

    // Optional motherboard fan telemetry (nct6683 / nct6775 when module is loaded)
    property bool fansAvailable: false
    property int cpuFanRpm: 0
    property var fanRpms: [] // [{ name, rpm }]

    // Read-only CPU perf governor / EPP state (reflects gwm-perfd live)
    property string cpuGovernor: ""
    property string cpuEpp: ""
    readonly property string perfProfile: {
        if (cpuGovernor === "performance" && (cpuEpp === "performance" || cpuEpp === ""))
            return "game";
        if (cpuEpp.indexOf("balance") !== -1)
            return "balanced";
        if (cpuEpp === "power" || cpuGovernor === "powersave")
            return "desktop";
        return cpuGovernor;
    }

    property double _prevCpuTotal: 0
    property double _prevCpuIdle: 0
    property bool _nvidiaProbed: false
    property string _cpuTempPath: ""
    property string _cpuTempExtraPath: ""
    property int _cpuTempMainC: 0
    property int _cpuTempExtraC: 0
    property bool _cpuTempMainValid: false
    property bool _cpuTempExtraValid: false
    property var _fanReaders: [] // [{ name, reader, rpm }]

    readonly property string summaryText: {
        let base = "CPU " + cpuPercent + "%  MEM " + memPercent + "%";
        if (gpuAvailable)
            base += "  GPU " + gpuTemp + "°C";
        return base;
    }

    Component.onDestruction: {
        root._destroyFanReaders();
    }

    FileView {
        id: procStat
        path: "/proc/stat"
        onLoaded: root._parseCpu(procStat.text())
    }

    FileView {
        id: procMeminfo
        path: "/proc/meminfo"
        onLoaded: root._parseMem(procMeminfo.text())
    }

    FileView {
        id: cpuTempFile
        printErrors: false
        onLoaded: root._parseCpuTemp(cpuTempFile.text())
        onLoadFailed: {
            root._cpuTempMainValid = false;
            root._recomputeCpuTemp();
        }
    }

    FileView {
        id: cpuTempExtraFile
        printErrors: false
        onLoaded: root._parseCpuTempExtra(cpuTempExtraFile.text())
        onLoadFailed: {
            root._cpuTempExtraValid = false;
            root._recomputeCpuTemp();
        }
    }

    FileView {
        id: cpuGovFile
        path: "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"
        printErrors: false
        onLoaded: root.cpuGovernor = (cpuGovFile.text() || "").trim()
        onLoadFailed: root.cpuGovernor = ""
    }

    FileView {
        id: cpuEppFile
        path: "/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference"
        printErrors: false
        onLoaded: root.cpuEpp = (cpuEppFile.text() || "").trim()
        onLoadFailed: root.cpuEpp = ""
    }

    Component {
        id: fanReaderComponent

        FileView {
            property string fanName: ""
            printErrors: false
            onLoaded: root._updateFanReading(fanName, text())
            onLoadFailed: root._updateFanReading(fanName, "")
        }
    }

    // One-shot startup hwmon discovery for CPU temp (k10temp Tccd1/Tccd2, then
    // Tctl/Tdie fallback; coretemp temp1) and optional Super I/O fan sensors
    // (nct6683/nct6775). Zero periodic forks.
    Process {
        id: hwmonProbeProc
        running: true
        command: [
            "sh",
            "-c",
            "for d in /sys/class/hwmon/hwmon*; do "
            + "[ -r \"$d/name\" ] || continue; "
            + "n=$(cat \"$d/name\" 2>/dev/null); "
            + "case \"$n\" in "
            + "k10temp|zenpower) "
            + "tccd1=\"\"; tccd2=\"\"; tctl=\"\"; tdie=\"\"; "
            + "for lf in \"$d\"/temp*_label; do "
            + "[ -r \"$lf\" ] || continue; "
            + "b=$(basename \"$lf\" _label); "
            + "l=$(cat \"$lf\" 2>/dev/null); "
            + "in=\"$d/${b}_input\"; "
            + "[ -r \"$in\" ] || continue; "
            + "case \"$l\" in "
            + "Tccd1) tccd1=\"$in\" ;; "
            + "Tccd2) tccd2=\"$in\" ;; "
            + "Tctl) tctl=\"$in\" ;; "
            + "Tdie) tdie=\"$in\" ;; "
            + "esac; "
            + "done; "
            + "if [ -n \"$tccd1\" ] && [ -n \"$tccd2\" ]; then "
            + "echo \"CPU_TEMP=$tccd1\"; echo \"CPU_TEMP_EXTRA=$tccd2\"; "
            + "elif [ -n \"$tccd1\" ]; then echo \"CPU_TEMP=$tccd1\"; "
            + "elif [ -n \"$tccd2\" ]; then echo \"CPU_TEMP=$tccd2\"; "
            + "elif [ -n \"$tctl\" ]; then echo \"CPU_TEMP=$tctl\"; "
            + "elif [ -n \"$tdie\" ]; then echo \"CPU_TEMP=$tdie\"; "
            + "elif [ -r \"$d/temp1_input\" ]; then echo \"CPU_TEMP=$d/temp1_input\"; "
            + "fi ;; "
            + "coretemp) [ -r \"$d/temp1_input\" ] && echo \"CPU_TEMP=$d/temp1_input\" ;; "
            + "nct6683|nct6775) for f in \"$d\"/fan*_input; do [ -r \"$f\" ] && echo \"FAN=$(basename \"$f\" _input)=$f\"; done ;; "
            + "esac; "
            + "done"
        ]
        stdout: StdioCollector {
            onStreamFinished: root._parseHwmonDiscovery(text)
        }
    }

    // Persistent streaming nvidia-smi process (1 process for the whole session
    // instead of ~1,800 forks/hour). Restarts cleanly with backoff if it exits
    // after previously succeeding.
    Process {
        id: nvidiaProc
        running: true
        command: [
            "nvidia-smi",
            "--query-gpu=temperature.gpu,utilization.gpu,memory.used,memory.total,power.draw,clocks.current.graphics,fan.speed",
            "--format=csv,noheader,nounits",
            "-l",
            "2"
        ]
        stdout: SplitParser {
            onRead: data => root._parseNvidiaLine(data)
        }
        onExited: exitCode => {
            root._nvidiaProbed = true;
            if (root.gpuAvailable) {
                // Previously worked; restart cleanly after a short backoff.
                nvidiaRestartTimer.restart();
            } else if (exitCode !== 0) {
                root.gpuAvailable = false;
            }
        }
    }

    Timer {
        id: nvidiaRestartTimer
        interval: 5000
        repeat: false
        onTriggered: {
            if (!nvidiaProc.running)
                nvidiaProc.running = true;
        }
    }

    Timer {
        interval: 2000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: root.sample()
    }

    function sample() {
        procStat.reload();
        procMeminfo.reload();
        cpuGovFile.reload();
        cpuEppFile.reload();
        if (root._cpuTempPath.length > 0)
            cpuTempFile.reload();
        if (root._cpuTempExtraPath.length > 0)
            cpuTempExtraFile.reload();
        for (let i = 0; i < root._fanReaders.length; i++) {
            const item = root._fanReaders[i];
            if (item && item.reader)
                item.reader.reload();
        }
    }

    function _destroyFanReaders() {
        for (let i = 0; i < root._fanReaders.length; i++) {
            const item = root._fanReaders[i];
            if (item && item.reader)
                item.reader.destroy();
        }
        root._fanReaders = [];
    }

    function _parseHwmonDiscovery(raw) {
        if (!raw)
            return;
        root._destroyFanReaders();
        const lines = raw.split(/\r?\n/);
        const readers = [];
        for (let i = 0; i < lines.length; i++) {
            const line = lines[i].trim();
            if (line.length === 0)
                continue;
            if (line.startsWith("CPU_TEMP=") && root._cpuTempPath.length === 0) {
                const path = line.slice("CPU_TEMP=".length).trim();
                if (path.length > 0) {
                    root._cpuTempPath = path;
                    cpuTempFile.path = path;
                    cpuTempFile.reload();
                }
            } else if (line.startsWith("CPU_TEMP_EXTRA=") && root._cpuTempExtraPath.length === 0) {
                const path = line.slice("CPU_TEMP_EXTRA=".length).trim();
                if (path.length > 0) {
                    root._cpuTempExtraPath = path;
                    cpuTempExtraFile.path = path;
                    cpuTempExtraFile.reload();
                }
            } else if (line.startsWith("FAN=")) {
                const rest = line.slice("FAN=".length);
                const eqIdx = rest.indexOf("=");
                if (eqIdx > 0) {
                    const fanName = rest.slice(0, eqIdx).trim();
                    const fanPath = rest.slice(eqIdx + 1).trim();
                    if (fanName.length > 0 && fanPath.length > 0) {
                        const reader = fanReaderComponent.createObject(root, {
                            fanName: fanName,
                            path: fanPath
                        });
                        if (reader) {
                            readers.push({ name: fanName, reader: reader, rpm: 0 });
                        }
                    }
                }
            }
        }
        root._fanReaders = readers;
        for (let j = 0; j < readers.length; j++) {
            readers[j].reader.reload();
        }
    }

    function _parseCpuTemp(content) {
        const milli = parseInt((content || "").trim(), 10);
        if (!isNaN(milli) && milli > 0) {
            root._cpuTempMainC = Math.round(milli / 1000.0);
            root._cpuTempMainValid = true;
            root._recomputeCpuTemp();
        }
    }

    function _parseCpuTempExtra(content) {
        const milli = parseInt((content || "").trim(), 10);
        if (!isNaN(milli) && milli > 0) {
            root._cpuTempExtraC = Math.round(milli / 1000.0);
            root._cpuTempExtraValid = true;
            root._recomputeCpuTemp();
        }
    }

    function _recomputeCpuTemp() {
        if (root._cpuTempMainValid && root._cpuTempExtraValid) {
            root.cpuTemp = Math.max(root._cpuTempMainC, root._cpuTempExtraC);
            root.cpuTempAvailable = true;
        } else if (root._cpuTempMainValid) {
            root.cpuTemp = root._cpuTempMainC;
            root.cpuTempAvailable = true;
        } else if (root._cpuTempExtraValid) {
            root.cpuTemp = root._cpuTempExtraC;
            root.cpuTempAvailable = true;
        } else {
            root.cpuTempAvailable = false;
        }
    }

    function _updateFanReading(fanName, content) {
        const rpm = parseInt((content || "").trim(), 10);
        const validRpm = (!isNaN(rpm) && rpm >= 0) ? rpm : 0;
        const activeList = [];
        let primaryRpm = 0;

        for (let i = 0; i < root._fanReaders.length; i++) {
            const item = root._fanReaders[i];
            if (!item)
                continue;
            if (item.name === fanName)
                item.rpm = validRpm;
            if (item.rpm > 0) {
                activeList.push({ name: item.name, rpm: item.rpm });
                if (primaryRpm === 0 || item.name === "fan1")
                    primaryRpm = item.rpm;
            }
        }
        root.fanRpms = activeList;
        root.cpuFanRpm = primaryRpm;
        root.fansAvailable = activeList.length > 0;
    }

    function _parseNvidiaLine(raw) {
        const line = (raw || "").trim();
        if (line.length === 0)
            return;
        root._nvidiaProbed = true;
        const parts = line.split(",").map(s => s.trim());
        if (parts.length < 4)
            return;
        const temp = parseInt(parts[0], 10);
        const util = parseInt(parts[1], 10);
        const vUsed = parseInt(parts[2], 10);
        const vTotal = parseInt(parts[3], 10);
        if (!isNaN(temp) && !isNaN(util)) {
            root.gpuAvailable = true;
            root.gpuTemp = temp;
            root.gpuPercent = util;
            root.gpuVramUsedMb = isNaN(vUsed) ? 0 : vUsed;
            root.gpuVramTotalMb = isNaN(vTotal) ? 0 : vTotal;

            if (parts.length >= 5) {
                const power = parseFloat(parts[4]);
                if (!isNaN(power) && power >= 0)
                    root.gpuPowerWatts = Math.round(power * 10) / 10;
            }
            if (parts.length >= 6) {
                const clk = parseInt(parts[5], 10);
                if (!isNaN(clk) && clk >= 0)
                    root.gpuClockMhz = clk;
            }
            if (parts.length >= 7) {
                const fan = parseInt(parts[6], 10);
                if (!isNaN(fan) && fan >= 0)
                    root.gpuFanPercent = Math.min(100, fan);
            }
        }
    }

    function _parseCpu(content) {
        if (!content)
            return;
        const firstLine = content.split("\n")[0] || "";
        if (!firstLine.startsWith("cpu "))
            return;
        const fields = firstLine.trim().split(/\s+/).slice(1).map(s => parseFloat(s));
        if (fields.length < 4)
            return;

        // /proc/stat columns: user nice system idle iowait irq softirq steal
        // guest guest_nice. guest/guest_nice are already accounted in user/nice,
        // so exclude fields 8 and 9 to avoid double-counting.
        let total = 0;
        const count = Math.min(fields.length, 8);
        for (let i = 0; i < count; i++) {
            if (!isNaN(fields[i]))
                total += fields[i];
        }
        const idle = (fields[3] || 0) + (fields[4] || 0);

        if (_prevCpuTotal > 0 && total > _prevCpuTotal) {
            const deltaTotal = total - _prevCpuTotal;
            const deltaIdle = Math.max(0, idle - _prevCpuIdle);
            const usage = ((deltaTotal - deltaIdle) / deltaTotal) * 100.0;
            cpuPercent = Math.max(0, Math.min(100, Math.round(usage)));
        }
        _prevCpuTotal = total;
        _prevCpuIdle = idle;
    }

    function _parseMem(content) {
        if (!content)
            return;
        let totalKb = 0;
        let availKb = 0;
        const lines = content.split("\n");
        for (let i = 0; i < lines.length; i++) {
            const line = lines[i];
            if (line.startsWith("MemTotal:")) {
                totalKb = parseInt(line.replace(/[^0-9]/g, ""), 10) || 0;
            } else if (line.startsWith("MemAvailable:")) {
                availKb = parseInt(line.replace(/[^0-9]/g, ""), 10) || 0;
            }
            if (totalKb > 0 && availKb > 0)
                break;
        }
        if (totalKb > 0) {
            const usedKb = Math.max(0, totalKb - availKb);
            memTotalGb = Math.round((totalKb / 1048576.0) * 10) / 10;
            memUsedGb = Math.round((usedKb / 1048576.0) * 10) / 10;
            memPercent = Math.max(0, Math.min(100, Math.round((usedKb / totalKb) * 100)));
        }
    }
}
