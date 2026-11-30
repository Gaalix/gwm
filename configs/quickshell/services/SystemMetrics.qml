pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    property int cpuPercent: 0
    property int memPercent: 0
    property real memUsedGb: 0.0
    property real memTotalGb: 0.0

    property bool gpuAvailable: false
    property int gpuTemp: 0
    property int gpuPercent: 0
    property int gpuVramUsedMb: 0
    property int gpuVramTotalMb: 0

    property double _prevCpuTotal: 0
    property double _prevCpuIdle: 0
    property bool _nvidiaProbed: false

    readonly property string summaryText: {
        let base = "CPU " + cpuPercent + "%  MEM " + memPercent + "%";
        if (gpuAvailable)
            base += "  GPU " + gpuTemp + "°C";
        return base;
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

    // Persistent streaming nvidia-smi process (1 process for the whole session
    // instead of ~1,800 forks/hour). Restarts cleanly with backoff if it exits
    // after previously succeeding.
    Process {
        id: nvidiaProc
        running: true
        command: [
            "nvidia-smi",
            "--query-gpu=temperature.gpu,utilization.gpu,memory.used,memory.total",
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

        let total = 0;
        for (let i = 0; i < fields.length; i++) {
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
