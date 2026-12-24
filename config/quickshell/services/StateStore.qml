pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

// Shared atomic JSON state store under $XDG_STATE_HOME/gwm/.
// Serializes writes through one Process and replaces files via temp + mv.
Singleton {
    id: root

    readonly property string stateDir: {
        const xdgState = Quickshell.env("XDG_STATE_HOME");
        if (xdgState && xdgState.length > 0)
            return xdgState + "/gwm";
        const home = Quickshell.env("HOME");
        if (home && home.length > 0)
            return home + "/.local/state/gwm";
        return "";
    }

    property var _queue: []
    property bool _writing: false

    Process {
        id: writeProc
        onExited: {
            root._writing = false;
            root._pump();
        }
    }

    function path(fileName) {
        if (!fileName)
            return "";
        if (root.stateDir.length === 0)
            return "";
        return root.stateDir + "/" + String(fileName).replace(/^\/+/, "");
    }

    function save(fileName, data) {
        const target = root.path(fileName);
        if (target.length === 0)
            return false;
        const json = (typeof data === "string")
            ? data
            : (JSON.stringify(data, null, 2) + "\n");
        // Coalesce pending writes for the same path so the latest state wins.
        const nextQueue = [];
        for (let i = 0; i < root._queue.length; i++) {
            if (root._queue[i].path !== target)
                nextQueue.push(root._queue[i]);
        }
        nextQueue.push({ path: target, json: json });
        root._queue = nextQueue;
        root._pump();
        return true;
    }

    function _pump() {
        if (root._writing || writeProc.running || root._queue.length === 0)
            return;
        const next = root._queue[0];
        root._queue = root._queue.slice(1);
        root._writing = true;
        writeProc.command = [
            "sh", "-c",
            "dir=\"$(dirname -- \"$1\")\" && mkdir -p -- \"$dir\" && "
            + "tmp=\"$1.tmp.$$\" && trap 'rm -f -- \"$tmp\"' EXIT INT TERM HUP && "
            + "printf '%s' \"$2\" > \"$tmp\" && mv -f -- \"$tmp\" \"$1\"",
            "gwm-state-store",
            next.path,
            next.json
        ];
        writeProc.running = true;
    }
}
