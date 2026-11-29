pragma Singleton

import Quickshell
import Quickshell.Io
import QtQuick

Singleton {
    id: root

    property var entries: []
    property bool loading: false
    property bool available: true
    property var _previewPaths: ({})

    signal imagePreviewReady(string entryId, string filePath)

    Process {
        id: listProc
        command: ["cliphist", "list"]
        stdout: StdioCollector {
            onStreamFinished: {
                root.loading = false;
                root.available = true;
                const lines = text.split("\n");
                const parsed = [];
                for (let i = 0; i < lines.length; i++) {
                    const line = lines[i];
                    if (!line || line.length === 0)
                        continue;
                    const tabIdx = line.indexOf("\t");
                    if (tabIdx <= 0)
                        continue;
                    const entryId = line.slice(0, tabIdx);
                    const preview = line.slice(tabIdx + 1);
                    const isImg = preview.startsWith("[[ binary data ") && (
                        preview.indexOf(" png ") !== -1
                        || preview.indexOf(" jpg ") !== -1
                        || preview.indexOf(" jpeg ") !== -1
                        || preview.indexOf(" webp ") !== -1
                        || preview.indexOf(" bmp ") !== -1
                    );
                    parsed.push({
                        id: entryId,
                        raw: line,
                        preview: preview,
                        isImage: isImg,
                        imageMeta: isImg ? preview.replace(/^\[\[\s*|\s*\]\]$/g, "") : ""
                    });
                }
                root.entries = parsed;
            }
        }
        onExited: exitCode => {
            root.loading = false;
            if (exitCode !== 0) {
                root.available = false;
            }
        }
    }

    Process {
        id: deleteProc
        onExited: {
            root.refresh();
        }
    }

    Process {
        id: wipeProc
        command: ["cliphist", "wipe"]
        onExited: {
            root.entries = [];
            root._previewPaths = ({});
        }
    }

    Process {
        id: previewProc
        property string currentId: ""
        property string currentPath: ""
        onExited: exitCode => {
            if (exitCode === 0 && currentId.length > 0 && currentPath.length > 0) {
                const next = Object.assign({}, root._previewPaths);
                next[currentId] = currentPath;
                root._previewPaths = next;
                root.imagePreviewReady(currentId, currentPath);
            }
            currentId = "";
            currentPath = "";
        }
    }

    function refresh() {
        if (listProc.running)
            return;
        loading = true;
        listProc.running = true;
    }

    function copyEntry(entryOrId) {
        const entryId = (typeof entryOrId === "object" && entryOrId !== null)
            ? String(entryOrId.id || "")
            : String(entryOrId || "");
        if (!/^[0-9]+$/.test(entryId))
            return;
        Quickshell.execDetached([
            "sh",
            "-c",
            "cliphist decode \"$1\" | wl-copy",
            "gwm-clip-copy",
            entryId
        ]);
    }

    function copyText(str) {
        if (str === undefined || str === null)
            return;
        Quickshell.execDetached(["wl-copy", "--", String(str)]);
    }

    function deleteEntry(entryOrId) {
        let rawLine = "";
        if (typeof entryOrId === "object" && entryOrId !== null && entryOrId.raw) {
            rawLine = String(entryOrId.raw);
        } else {
            const targetId = String(entryOrId || "");
            for (let i = 0; i < entries.length; i++) {
                if (entries[i].id === targetId) {
                    rawLine = entries[i].raw;
                    break;
                }
            }
        }
        if (rawLine.length === 0)
            return;
        deleteProc.command = [
            "sh",
            "-c",
            "printf '%s\\n' \"$1\" | cliphist delete",
            "gwm-clip-delete",
            rawLine
        ];
        deleteProc.running = true;
    }

    function wipe() {
        if (!wipeProc.running)
            wipeProc.running = true;
    }

    function getPreviewPath(entryId) {
        return _previewPaths[String(entryId)] || "";
    }

    function requestImagePreview(entryId) {
        const idStr = String(entryId || "");
        if (!/^[0-9]+$/.test(idStr))
            return "";
        if (_previewPaths[idStr])
            return _previewPaths[idStr];
        if (previewProc.running)
            return "";

        const runtimeDir = Quickshell.env("XDG_RUNTIME_DIR") || "/tmp";
        const outPath = runtimeDir + "/gwm-cliphist-" + idStr + ".img";
        previewProc.currentId = idStr;
        previewProc.currentPath = outPath;
        previewProc.command = [
            "sh",
            "-c",
            "cliphist decode \"$1\" > \"$2\"",
            "gwm-clip-preview",
            idStr,
            outPath
        ];
        previewProc.running = true;
        return "";
    }
}
