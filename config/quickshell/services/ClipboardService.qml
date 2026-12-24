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

    // Preview files require a user-owned runtime/cache directory (never a shared temp dir).
    readonly property string previewBaseDir: {
        const runtimeDir = Quickshell.env("XDG_RUNTIME_DIR");
        if (runtimeDir && runtimeDir.length > 0)
            return runtimeDir;
        const cacheDir = Quickshell.env("XDG_CACHE_HOME");
        if (cacheDir && cacheDir.length > 0)
            return cacheDir;
        return "";
    }

    signal imagePreviewReady(string entryId, string filePath)
    signal imagePreviewFinished(string entryId, string filePath, bool ok)

    Component.onDestruction: root._unlinkAllPreviews()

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
        property string targetId: ""
        onExited: {
            root._unlinkPreview(deleteProc.targetId);
            deleteProc.targetId = "";
            root.refresh();
        }
    }

    Process {
        id: wipeProc
        command: ["cliphist", "wipe"]
        onExited: {
            root._unlinkAllPreviews();
            root.entries = [];
            root._previewPaths = ({});
        }
    }

    Process {
        id: previewProc
        property string currentId: ""
        property string currentPath: ""
        onExited: exitCode => {
            const id = currentId;
            const path = currentPath;
            const ok = exitCode === 0 && id.length > 0 && path.length > 0;
            if (ok) {
                const next = Object.assign({}, root._previewPaths);
                next[id] = path;
                root._previewPaths = next;
                root.imagePreviewReady(id, path);
            } else if (path.length > 0) {
                Quickshell.execDetached(["rm", "-f", "--", path]);
            }
            currentId = "";
            currentPath = "";
            root.imagePreviewFinished(id, path, ok);
        }
    }

    function refresh() {
        if (listProc.running)
            return;
        loading = true;
        listProc.running = true;
    }

    function _imageMimeFromPreview(preview) {
        const p = String(preview || "").toLowerCase();
        if (p.indexOf(" png ") !== -1)
            return "image/png";
        if (p.indexOf(" jpeg ") !== -1 || p.indexOf(" jpg ") !== -1)
            return "image/jpeg";
        if (p.indexOf(" webp ") !== -1)
            return "image/webp";
        if (p.indexOf(" bmp ") !== -1)
            return "image/bmp";
        return "";
    }

    function copyEntry(entryOrId) {
        const isObj = typeof entryOrId === "object" && entryOrId !== null;
        const entryId = isObj ? String(entryOrId.id || "") : String(entryOrId || "");
        if (!/^[0-9]+$/.test(entryId))
            return;
        let preview = isObj ? String(entryOrId.preview || "") : "";
        if (!isObj) {
            for (let i = 0; i < entries.length; i++) {
                if (entries[i].id === entryId) {
                    preview = String(entries[i].preview || "");
                    break;
                }
            }
        }
        const mime = root._imageMimeFromPreview(preview);
        if (mime.length > 0) {
            Quickshell.execDetached([
                "sh",
                "-c",
                "cliphist decode \"$1\" | wl-copy --type \"$2\"",
                "gwm-clip-copy",
                entryId,
                mime
            ]);
            return;
        }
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
        if (deleteProc.running)
            return;
        let rawLine = "";
        let targetId = "";
        if (typeof entryOrId === "object" && entryOrId !== null && entryOrId.raw) {
            rawLine = String(entryOrId.raw);
            targetId = String(entryOrId.id || "");
        } else {
            targetId = String(entryOrId || "");
            for (let i = 0; i < entries.length; i++) {
                if (entries[i].id === targetId) {
                    rawLine = entries[i].raw;
                    break;
                }
            }
        }
        if (rawLine.length === 0)
            return;
        deleteProc.targetId = targetId;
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

    function _unlinkPreview(entryId) {
        const key = String(entryId || "");
        if (key.length === 0)
            return;
        const filePath = root._previewPaths[key];
        if (!filePath)
            return;
        const next = Object.assign({}, root._previewPaths);
        delete next[key];
        root._previewPaths = next;
        Quickshell.execDetached(["rm", "-f", "--", filePath]);
    }

    function _unlinkAllPreviews() {
        const paths = Object.keys(root._previewPaths).map(k => root._previewPaths[k]).filter(p => !!p);
        if (paths.length === 0)
            return;
        Quickshell.execDetached(["rm", "-f", "--"].concat(paths));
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
        if (previewBaseDir.length === 0)
            return "";

        const outPath = previewBaseDir + "/gwm-cliphist-" + idStr + ".img";
        previewProc.currentId = idStr;
        previewProc.currentPath = outPath;
        previewProc.command = [
            "sh",
            "-c",
            "mkdir -p -- \"$(dirname -- \"$2\")\" && cliphist decode \"$1\" > \"$2\"",
            "gwm-clip-preview",
            idStr,
            outPath
        ];
        previewProc.running = true;
        return "";
    }
}
