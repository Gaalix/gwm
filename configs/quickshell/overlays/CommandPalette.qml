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
    property string initialMode: "all" // "all" | "apps" | "windows" | "actions" | "clipboard"
    signal closeRequested()

    visible: root.open
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:command-palette"
    exclusionMode: ExclusionMode.Ignore

    readonly property var modeCycle: ["all", "apps", "windows", "actions", "clipboard"]

    property string activeMode: "all"
    property string query: ""
    property int selectedIndex: 0
    property int _previewTick: 0
    property string pendingConfirmActionId: ""

    readonly property string screenshotScriptPath: {
        const url = String(Qt.resolvedUrl("../../scripts/gwm-screenshot.sh"));
        return url.startsWith("file://") ? url.slice(7) : url;
    }

    readonly property string effectiveMode: {
        if (query.startsWith("="))
            return "calc";
        if (query.startsWith(">"))
            return "actions";
        if (query.startsWith("@"))
            return "windows";
        return activeMode;
    }

    readonly property string searchNeedle: {
        if (query.startsWith("=") || query.startsWith(">") || query.startsWith("@"))
            return query.slice(1).trim();
        return query.trim();
    }

    readonly property string modeLabel: {
        switch (effectiveMode) {
        case "clipboard": return "Clipboard";
        case "actions": return "Actions";
        case "calc": return "Calculator";
        case "windows": return "Windows";
        case "apps": return "Apps";
        default: return "";
        }
    }

    readonly property string leadingSvgName: {
        switch (effectiveMode) {
        case "clipboard": return "clipboard";
        case "actions": return "terminal";
        case "calc": return "calculator";
        case "windows": return "window";
        case "apps": return "apps";
        default: return "search";
        }
    }

    readonly property var calcResult: {
        if (effectiveMode !== "calc")
            return null;
        return evaluateMathExpression(searchNeedle);
    }

    readonly property var builtInActions: [
        {
            id: "swap_monitors",
            title: "Swap Monitors",
            meta: "Display",
            keywords: "swap output display monitor dp-1 hdmi",
            svgIcon: "swap"
        },
        {
            id: "snap_65",
            title: "Snap 65% Left",
            meta: "Layout",
            keywords: "snap 65 35 split left tile dev",
            svgIcon: "layout-left"
        },
        {
            id: "snap_35",
            title: "Snap 35% Right",
            meta: "Layout",
            keywords: "snap 35 65 split right tile dev",
            svgIcon: "layout-right"
        },
        {
            id: "snap_50_left",
            title: "Snap 50% Left",
            meta: "Layout",
            keywords: "snap half 50 left tile",
            svgIcon: "layout-left"
        },
        {
            id: "snap_50_right",
            title: "Snap 50% Right",
            meta: "Layout",
            keywords: "snap half 50 right tile",
            svgIcon: "layout-right"
        },
        {
            id: "toggle_maximize",
            title: "Toggle Maximize",
            meta: "Window",
            keywords: "max maximize window restore",
            svgIcon: "maximize"
        },
        {
            id: "toggle_fullscreen",
            title: "Toggle Fullscreen",
            meta: "Window",
            keywords: "fullscreen fs game exclusive",
            svgIcon: "monitor"
        },
        {
            id: "dpms_sleep",
            title: "DPMS Sleep",
            meta: "Display",
            keywords: "dpms sleep display off oled standby screen",
            svgIcon: "moon"
        },
        {
            id: "reload_config",
            title: "Reload Config",
            meta: "gwm",
            keywords: "reload config toml refresh gwm",
            svgIcon: "reload"
        },
        {
            id: "screenshot_region",
            title: "Screenshot Region",
            meta: "Capture",
            keywords: "screenshot capture region slurp grim snip",
            svgIcon: "camera"
        },
        {
            id: "screenshot_output",
            title: "Screenshot Output",
            meta: GwmIpc.activeOutput || "DP-1",
            keywords: "screenshot capture output screen monitor grim",
            svgIcon: "camera"
        },
        {
            id: "power_menu",
            title: "Power Menu",
            meta: "Session",
            keywords: "power suspend reboot shutdown logout quit",
            svgIcon: "power"
        },
        {
            id: "wipe_clipboard",
            title: "Clear Clipboard History",
            meta: "Clipboard",
            keywords: "clipboard clear wipe delete history cliphist",
            svgIcon: "trash"
        }
    ]

    readonly property var results: {
        const _tick = root._previewTick;
        const _pinned = PinnedAppsService.pinnedIds || [];
        const _wins = GwmIpc.windows || [];
        const _clips = ClipboardService.entries || [];
        const _apps = (DesktopEntries.applications && DesktopEntries.applications.values)
            ? DesktopEntries.applications.values
            : [];
        const mode = root.effectiveMode;
        const needle = root.searchNeedle;

        if (mode === "calc") {
            const res = root.calcResult;
            if (!needle || needle.length === 0) {
                return [];
            }
            if (res && res.ok) {
                return [{
                    kind: "calc",
                    title: res.formatted,
                    meta: needle,
                    valueText: res.formatted,
                    svgIcon: "copy",
                    iconPath: "",
                    fallbackInitial: "="
                }];
            }
            return [{
                kind: "calc_error",
                title: res ? res.error : "Invalid expression",
                meta: "",
                valueText: "",
                svgIcon: "calculator",
                iconPath: "",
                fallbackInitial: "!"
            }];
        }

        if (mode === "clipboard") {
            const list = [];
            for (let i = 0; i < _clips.length; i++) {
                const entry = _clips[i];
                if (!entry)
                    continue;
                const label = entry.isImage
                    ? (entry.imageMeta || "Image")
                    : entry.preview.replace(/\s+/g, " ").trim();
                const score = needle.length === 0 ? (10000 - i) : fuzzyScore(needle, label);
                if (score <= 0)
                    continue;
                list.push({
                    kind: "clipboard",
                    score: score,
                    entry: entry,
                    entryId: entry.id,
                    title: label.length > 0 ? label : "(empty)",
                    meta: entry.isImage ? "Image" : "",
                    isImage: !!entry.isImage,
                    previewPath: entry.isImage ? ClipboardService.getPreviewPath(entry.id) : "",
                    svgIcon: "clipboard",
                    iconPath: "",
                    fallbackInitial: ""
                });
            }
            if (needle.length > 0) {
                list.sort((a, b) => b.score - a.score);
            }
            return list.slice(0, 80);
        }

        const out = [];

        // 1. Open Windows
        if (mode === "all" || mode === "windows") {
            for (let w = 0; w < _wins.length; w++) {
                const win = _wins[w];
                if (!win)
                    continue;
                const entry = Theme.findDesktopEntry(win.app_id);
                const appName = (entry && entry.name && entry.name.length > 0)
                    ? entry.name
                    : Theme.resolveAppName(win.app_id, win.title);
                const winTitle = (win.title && win.title.length > 0) ? win.title : appName;
                const entryKw = (entry && entry.keywords && entry.keywords.length > 0) ? entry.keywords.join(" ") : "";
                const searchHay = appName + " " + winTitle + " " + (win.app_id || "") + " " + (win.output_connector || "")
                    + (entry && entry.genericName ? (" " + entry.genericName) : "")
                    + (entryKw.length > 0 ? (" " + entryKw) : "");
                const baseScore = needle.length === 0
                    ? (win.focused ? 950 : 900 - w)
                    : Math.max(
                        fuzzyScore(needle, appName),
                        fuzzyScore(needle, winTitle),
                        fuzzyScore(needle, win.app_id || ""),
                        fuzzyScore(needle, searchHay) * 0.75
                    );
                if (baseScore <= 0)
                    continue;
                const shortOut = (win.output_connector || "").replace("NESTED-", "");
                out.push({
                    kind: "window",
                    score: baseScore + (mode === "all" && needle.length > 0 ? 120 : 0),
                    windowData: win,
                    title: winTitle,
                    meta: shortOut.length > 0 ? ("Window · " + shortOut) : "Window",
                    svgIcon: "",
                    iconPath: Theme.resolveAppIcon(win.app_id, ""),
                    fallbackInitial: appName.charAt(0).toUpperCase()
                });
            }
        }

        // 2. Desktop Applications
        if (mode === "all" || mode === "apps") {
            for (let a = 0; a < _apps.length; a++) {
                const app = _apps[a];
                if (!app || app.noDisplay)
                    continue;
                const name = app.name || app.id || "";
                if (name.length === 0)
                    continue;
                const kw = (app.keywords && app.keywords.length > 0) ? app.keywords.join(" ") : "";
                const hay = name + " " + (app.genericName || "") + " " + (app.comment || "") + " " + (app.id || "") + " " + kw;
                const baseScore = needle.length === 0
                    ? (500 - Math.min(400, a))
                    : Math.max(
                        fuzzyScore(needle, name),
                        fuzzyScore(needle, app.id || "") * 0.95,
                        fuzzyScore(needle, hay) * 0.75
                    );
                if (baseScore <= 0)
                    continue;
                const resolvedIcon = (app.icon && app.icon.length > 0)
                    ? (Quickshell.iconPath(app.icon, true) || "")
                    : Theme.resolveAppIcon(app.id, "");
                const appId = app.id || "";
                const pIdx = PinnedAppsService.pinIndex(appId);
                const score = baseScore + (needle.length > 0 && pIdx >= 0 ? 15 : 0);
                out.push({
                    kind: "app",
                    score: score,
                    appId: appId,
                    pinned: pIdx >= 0,
                    pinIndex: pIdx,
                    desktopEntry: app,
                    title: name,
                    meta: "App",
                    svgIcon: "",
                    iconPath: resolvedIcon,
                    fallbackInitial: name.charAt(0).toUpperCase()
                });
            }
        }

        // 3. Actions (+ raw shell execution in `>` / actions mode)
        if (mode === "all" || mode === "actions") {
            for (let k = 0; k < root.builtInActions.length; k++) {
                const act = root.builtInActions[k];
                const hay = act.title + " " + act.meta + " " + act.keywords;
                const score = needle.length === 0
                    ? (mode === "actions" ? 800 - k : 300 - k)
                    : Math.max(
                        fuzzyScore(needle, act.title),
                        fuzzyScore(needle, hay) * 0.75
                    );
                if (score <= 0)
                    continue;
                out.push({
                    kind: "action",
                    score: score + (mode === "actions" ? 50 : 0),
                    actionId: act.id,
                    title: act.title,
                    meta: act.meta,
                    svgIcon: act.svgIcon,
                    iconPath: "",
                    fallbackInitial: ""
                });
            }

            if (mode === "actions" && needle.length > 0) {
                out.push({
                    kind: "shell",
                    score: 1,
                    shellCommand: needle,
                    title: needle,
                    meta: "Shell",
                    svgIcon: "terminal",
                    iconPath: "",
                    fallbackInitial: ""
                });
            }
        }

        const isEmptyQuery = needle.length === 0;
        out.sort((a, b) => {
            const aPin = (a.kind === "app" && a.pinned) ? a.pinIndex : -1;
            const bPin = (b.kind === "app" && b.pinned) ? b.pinIndex : -1;
            if (isEmptyQuery) {
                if (aPin >= 0 && bPin >= 0)
                    return aPin - bPin;
                if (aPin >= 0)
                    return -1;
                if (bPin >= 0)
                    return 1;
            }
            if (b.score !== a.score)
                return b.score - a.score;
            if (aPin >= 0 && bPin >= 0 && aPin !== bPin)
                return aPin - bPin;
            if (aPin >= 0 && bPin < 0)
                return -1;
            if (bPin >= 0 && aPin < 0)
                return 1;
            return (a.title || "").localeCompare(b.title || "");
        });

        return out.slice(0, 60);
    }

    function clearPendingConfirm() {
        pendingConfirmActionId = "";
    }

    onQueryChanged: clearPendingConfirm()
    onSelectedIndexChanged: clearPendingConfirm()

    onOpenChanged: {
        clearPendingConfirm();
        if (open) {
            activeMode = (initialMode && initialMode.length > 0) ? initialMode : "all";
            query = "";
            selectedIndex = 0;
            if (activeMode === "clipboard") {
                ClipboardService.refresh();
                previewQueueTimer.restart();
            }
            focusTimer.restart();
        } else {
            previewQueueTimer.stop();
        }
    }

    onInitialModeChanged: {
        if (open && initialMode && initialMode.length > 0) {
            clearPendingConfirm();
            activeMode = initialMode;
            selectedIndex = 0;
            if (activeMode === "clipboard") {
                ClipboardService.refresh();
                previewQueueTimer.restart();
            }
            focusTimer.restart();
        }
    }

    onResultsChanged: {
        if (selectedIndex >= results.length) {
            selectedIndex = Math.max(0, results.length - 1);
        }
        if (pendingConfirmActionId.length > 0) {
            const cur = (selectedIndex >= 0 && selectedIndex < results.length) ? results[selectedIndex] : null;
            if (!cur || cur.kind !== "action" || cur.actionId !== pendingConfirmActionId) {
                clearPendingConfirm();
            }
        }
        if (open && effectiveMode === "clipboard") {
            previewQueueTimer.restart();
        }
    }

    Timer {
        id: focusTimer
        interval: 10
        repeat: false
        onTriggered: {
            if (root.open) {
                searchInput.forceActiveFocus();
            }
        }
    }

    Timer {
        id: previewQueueTimer
        interval: 60
        repeat: false
        onTriggered: root.requestNextMissingClipboardPreview()
    }

    Connections {
        target: ClipboardService

        function onImagePreviewReady(entryId, filePath) {
            root._previewTick += 1;
            if (root.open && root.effectiveMode === "clipboard") {
                previewQueueTimer.restart();
            }
        }

        function onEntriesChanged() {
            if (root.open && root.effectiveMode === "clipboard") {
                previewQueueTimer.restart();
            }
        }
    }

    function requestNextMissingClipboardPreview() {
        if (!open || effectiveMode !== "clipboard")
            return;
        const list = results;
        const limit = Math.min(list.length, 24);
        for (let i = 0; i < limit; i++) {
            const item = list[i];
            if (item && item.kind === "clipboard" && item.isImage) {
                const existing = ClipboardService.getPreviewPath(item.entryId);
                if (!existing || existing.length === 0) {
                    ClipboardService.requestImagePreview(item.entryId);
                    return;
                }
            }
        }
    }

    function setModeTab(modeId) {
        clearPendingConfirm();
        activeMode = modeId;
        if (query.startsWith(">") || query.startsWith("=") || query.startsWith("@")) {
            query = query.slice(1).replace(/^\s+/, "");
        }
        selectedIndex = 0;
        if (modeId === "clipboard") {
            ClipboardService.refresh();
            previewQueueTimer.restart();
        }
        searchInput.forceActiveFocus();
    }

    function cycleModeTab(delta) {
        let idx = modeCycle.indexOf(activeMode);
        if (idx < 0)
            idx = 0;
        const nextIdx = (idx + delta + modeCycle.length) % modeCycle.length;
        setModeTab(modeCycle[nextIdx]);
    }

    function moveSelection(delta) {
        const count = results.length;
        if (count <= 0)
            return;
        clearPendingConfirm();
        selectedIndex = (selectedIndex + delta + count) % count;
        resultsList.positionViewAtIndex(selectedIndex, ListView.Contain);
    }

    function activateSelected(launchNewInstance) {
        if (results.length === 0 || selectedIndex < 0 || selectedIndex >= results.length)
            return;
        activateItem(results[selectedIndex], !!launchNewInstance);
    }

    function activateItem(item, launchNewInstance) {
        if (!item)
            return;

        switch (item.kind) {
        case "app":
            clearPendingConfirm();
            if (item.desktopEntry && typeof item.desktopEntry.execute === "function") {
                item.desktopEntry.execute();
            }
            root.closeRequested();
            break;
        case "window":
            clearPendingConfirm();
            if (launchNewInstance) {
                const entry = (item.windowData && item.windowData.app_id)
                    ? Theme.findDesktopEntry(item.windowData.app_id)
                    : null;
                if (entry && typeof entry.execute === "function") {
                    entry.execute();
                    root.closeRequested();
                }
            } else {
                if (item.windowData) {
                    GwmIpc.focusWindow(item.windowData.id);
                }
                root.closeRequested();
            }
            break;
        case "action":
            if (item.actionId === "wipe_clipboard") {
                if (pendingConfirmActionId !== "wipe_clipboard") {
                    for (let i = 0; i < results.length; i++) {
                        if (results[i] && results[i].kind === "action" && results[i].actionId === "wipe_clipboard") {
                            selectedIndex = i;
                            break;
                        }
                    }
                    pendingConfirmActionId = "wipe_clipboard";
                    searchInput.forceActiveFocus();
                    return;
                }
                clearPendingConfirm();
            } else {
                clearPendingConfirm();
            }
            runBuiltInAction(item.actionId);
            root.closeRequested();
            break;
        case "shell":
            clearPendingConfirm();
            if (item.shellCommand && item.shellCommand.length > 0) {
                Quickshell.execDetached(["sh", "-c", item.shellCommand]);
            }
            root.closeRequested();
            break;
        case "calc":
            clearPendingConfirm();
            if (item.valueText && item.valueText.length > 0) {
                ClipboardService.copyText(item.valueText);
            }
            root.closeRequested();
            break;
        case "clipboard":
            clearPendingConfirm();
            if (item.entry) {
                ClipboardService.copyEntry(item.entry);
            }
            root.closeRequested();
            break;
        default:
            break;
        }
    }

    function deleteSelectedClipboardEntry() {
        if (effectiveMode !== "clipboard")
            return;
        if (selectedIndex < 0 || selectedIndex >= results.length)
            return;
        const item = results[selectedIndex];
        if (item && item.kind === "clipboard" && item.entry) {
            ClipboardService.deleteEntry(item.entry);
        }
    }

    function toggleSelectedPin() {
        if (selectedIndex < 0 || selectedIndex >= results.length)
            return;
        const item = results[selectedIndex];
        if (item && item.kind === "app" && item.appId && item.appId.length > 0) {
            PinnedAppsService.togglePin(item.appId);
        }
    }

    function runBuiltInAction(actionId) {
        switch (actionId) {
        case "swap_monitors":
            GwmIpc.swapOutputs();
            break;
        case "snap_65":
            GwmIpc.snapFocused("dev_split_left");
            break;
        case "snap_35":
            GwmIpc.snapFocused("dev_split_right");
            break;
        case "snap_50_left":
            GwmIpc.snapFocused("half_left");
            break;
        case "snap_50_right":
            GwmIpc.snapFocused("half_right");
            break;
        case "toggle_maximize":
            GwmIpc.toggleMaximize();
            break;
        case "toggle_fullscreen":
            GwmIpc.toggleFullscreen();
            break;
        case "dpms_sleep":
            GwmIpc.dpmsSleep("");
            break;
        case "reload_config":
            GwmIpc.reloadConfig();
            break;
        case "screenshot_region":
            Quickshell.execDetached([root.screenshotScriptPath, "region"]);
            break;
        case "screenshot_output":
            Quickshell.execDetached([root.screenshotScriptPath, "output", GwmIpc.activeOutput || "DP-1"]);
            break;
        case "power_menu":
            GwmIpc.toggleOverlay("power_menu", "");
            break;
        case "wipe_clipboard":
            ClipboardService.wipe();
            break;
        default:
            break;
        }
    }

    // -------------------------------------------------------------------------
    // Deterministic Fuzzy Scorer (Prefix > Word-Start > Substring > Subsequence)
    // -------------------------------------------------------------------------
    function fuzzyScore(rawNeedle, rawHaystack) {
        const needle = (rawNeedle || "").toLowerCase().trim();
        const hay = (rawHaystack || "").toLowerCase();
        if (needle.length === 0)
            return 1;
        if (hay.length === 0)
            return 0;

        if (hay === needle)
            return 1000;
        if (hay.startsWith(needle))
            return 850 - Math.min(200, hay.length - needle.length);

        const subIdx = hay.indexOf(needle);
        if (subIdx !== -1) {
            const atBoundary = subIdx === 0 || " -_./:".indexOf(hay.charAt(subIdx - 1)) !== -1;
            return (atBoundary ? 700 : 520) - Math.min(180, subIdx * 2);
        }

        let ni = 0;
        let score = 0;
        let consecutive = 0;
        for (let hi = 0; hi < hay.length && ni < needle.length; hi++) {
            if (hay.charAt(hi) === needle.charAt(ni)) {
                const atBoundary = hi === 0 || " -_./:".indexOf(hay.charAt(hi - 1)) !== -1;
                consecutive += 1;
                score += 12 + consecutive * 6 + (atBoundary ? 18 : 0);
                ni += 1;
            } else {
                consecutive = 0;
            }
        }
        return ni === needle.length ? score : 0;
    }

    // -------------------------------------------------------------------------
    // Safe Recursive-Descent Math Evaluator (Zero eval / Zero Function)
    // -------------------------------------------------------------------------
    function evaluateMathExpression(src) {
        const input = (src || "").trim();
        if (input.length === 0)
            return { ok: false, error: "Empty expression" };

        const tokens = [];
        let i = 0;
        while (i < input.length) {
            const ch = input.charAt(i);
            if (ch === " " || ch === "\t" || ch === "\n") {
                i += 1;
                continue;
            }
            if ((ch >= "0" && ch <= "9") || ch === ".") {
                let start = i;
                let seenDot = (ch === ".");
                i += 1;
                while (i < input.length) {
                    const c = input.charAt(i);
                    if (c >= "0" && c <= "9") {
                        i += 1;
                    } else if (c === "." && !seenDot) {
                        seenDot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if (i < input.length && (input.charAt(i) === "e" || input.charAt(i) === "E")) {
                    let expPos = i + 1;
                    if (expPos < input.length && (input.charAt(expPos) === "+" || input.charAt(expPos) === "-"))
                        expPos += 1;
                    let hasDigits = false;
                    while (expPos < input.length && input.charAt(expPos) >= "0" && input.charAt(expPos) <= "9") {
                        hasDigits = true;
                        expPos += 1;
                    }
                    if (hasDigits)
                        i = expPos;
                }
                const num = Number(input.slice(start, i));
                if (!isFinite(num))
                    return { ok: false, error: "Invalid number" };
                tokens.push({ type: "num", value: num });
                continue;
            }
            if ((ch >= "a" && ch <= "z") || (ch >= "A" && ch <= "Z") || ch === "_") {
                let start = i;
                i += 1;
                while (i < input.length) {
                    const c = input.charAt(i);
                    if ((c >= "a" && c <= "z") || (c >= "A" && c <= "Z") || (c >= "0" && c <= "9") || c === "_")
                        i += 1;
                    else
                        break;
                }
                tokens.push({ type: "id", value: input.slice(start, i).toLowerCase() });
                continue;
            }
            if (ch === "*" && i + 1 < input.length && input.charAt(i + 1) === "*") {
                tokens.push({ type: "op", value: "^" });
                i += 2;
                continue;
            }
            if ("+-*/%^(),".indexOf(ch) !== -1) {
                tokens.push({ type: "op", value: ch });
                i += 1;
                continue;
            }
            return { ok: false, error: "Unexpected character: " + ch };
        }

        let pos = 0;
        function peek() {
            return pos < tokens.length ? tokens[pos] : null;
        }
        function consume() {
            return tokens[pos++];
        }

        function parseExpr() {
            let left = parseTerm();
            while (peek() && peek().type === "op" && (peek().value === "+" || peek().value === "-")) {
                const op = consume().value;
                const right = parseTerm();
                left = op === "+" ? (left + right) : (left - right);
            }
            return left;
        }

        function parseTerm() {
            let left = parseUnary();
            while (peek() && peek().type === "op" && (peek().value === "*" || peek().value === "/" || peek().value === "%")) {
                const op = consume().value;
                const right = parseUnary();
                if (op === "*")
                    left = left * right;
                else if (op === "/") {
                    if (right === 0)
                        throw new Error("Division by zero");
                    left = left / right;
                } else {
                    if (right === 0)
                        throw new Error("Modulo by zero");
                    left = left % right;
                }
            }
            return left;
        }

        function parseUnary() {
            if (peek() && peek().type === "op" && (peek().value === "+" || peek().value === "-")) {
                const op = consume().value;
                const val = parseUnary();
                return op === "-" ? -val : val;
            }
            return parsePower();
        }

        function parsePower() {
            const base = parsePrimary();
            if (peek() && peek().type === "op" && peek().value === "^") {
                consume();
                const exp = parseUnary();
                return Math.pow(base, exp);
            }
            return base;
        }

        function parsePrimary() {
            const tok = peek();
            if (!tok)
                throw new Error("Unexpected end of expression");

            if (tok.type === "num") {
                consume();
                return tok.value;
            }

            if (tok.type === "id") {
                const name = consume().value;
                if (peek() && peek().type === "op" && peek().value === "(") {
                    consume();
                    const args = [];
                    if (!peek() || !(peek().type === "op" && peek().value === ")")) {
                        args.push(parseExpr());
                        while (peek() && peek().type === "op" && peek().value === ",") {
                            consume();
                            args.push(parseExpr());
                        }
                    }
                    if (!peek() || !(peek().type === "op" && peek().value === ")"))
                        throw new Error("Missing ')'");
                    consume();
                    return evalMathFunc(name, args);
                }
                if (name === "pi")
                    return Math.PI;
                if (name === "e")
                    return Math.E;
                throw new Error("Unknown identifier: " + name);
            }

            if (tok.type === "op" && tok.value === "(") {
                consume();
                const val = parseExpr();
                if (!peek() || !(peek().type === "op" && peek().value === ")"))
                    throw new Error("Missing ')'");
                consume();
                return val;
            }

            throw new Error("Unexpected token: " + tok.value);
        }

        function evalMathFunc(name, args) {
            if (args.length === 0)
                throw new Error(name + "() requires arguments");
            switch (name) {
            case "sqrt": return Math.sqrt(args[0]);
            case "abs": return Math.abs(args[0]);
            case "sin": return Math.sin(args[0]);
            case "cos": return Math.cos(args[0]);
            case "tan": return Math.tan(args[0]);
            case "log":
            case "log10": return Math.log10(args[0]);
            case "ln": return Math.log(args[0]);
            case "exp": return Math.exp(args[0]);
            case "round": return Math.round(args[0]);
            case "floor": return Math.floor(args[0]);
            case "ceil": return Math.ceil(args[0]);
            case "min": return Math.min.apply(null, args);
            case "max": return Math.max.apply(null, args);
            case "pow":
                if (args.length < 2)
                    throw new Error("pow(a, b) requires 2 arguments");
                return Math.pow(args[0], args[1]);
            default:
                throw new Error("Unknown function: " + name);
            }
        }

        try {
            const value = parseExpr();
            if (pos !== tokens.length)
                return { ok: false, error: "Unexpected trailing tokens" };
            if (!isFinite(value))
                return { ok: false, error: "Result is not finite" };
            const formatted = Math.abs(value - Math.round(value)) < 1e-12 && Math.abs(value) < 1e15
                ? String(Math.round(value))
                : Number(value.toPrecision(12)).toString();
            return { ok: true, value: value, formatted: formatted };
        } catch (err) {
            return { ok: false, error: err && err.message ? err.message : "Invalid expression" };
        }
    }

    // Backdrop Scrim — click outside to dismiss
    Rectangle {
        anchors.fill: parent
        color: Theme.bgScrim

        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }
    }

    // Raycast-Minimal Obsidian Command Surface
    Rectangle {
        id: panel
        readonly property int searchBarHeight: 52

        anchors.horizontalCenter: parent.horizontalCenter
        y: Math.max(56, Math.round(parent.height * 0.18))
        width: Math.min(560, parent.width - 48)
        height: Math.min(460, searchBarHeight + (hasBody ? (listContainer.preferredHeight + 1) : 0))
        readonly property bool hasBody: root.results.length > 0 || root.query.length > 0 || root.effectiveMode === "clipboard"
        radius: Theme.radiusLg
        color: Theme.bgSurface
        border.width: Theme.borderWidth
        border.color: Theme.borderDefault
        clip: true

        MouseArea {
            anchors.fill: parent
        }

        ColumnLayout {
            anchors.fill: parent
            spacing: 0

            // Top Borderless Search Row
            Item {
                id: searchBar
                Layout.fillWidth: true
                Layout.preferredHeight: panel.searchBarHeight

                RowLayout {
                    anchors {
                        fill: parent
                        leftMargin: 16
                        rightMargin: 14
                    }
                    spacing: 12

                    Image {
                        Layout.preferredWidth: 18
                        Layout.preferredHeight: 18
                        source: Theme.svgIcon(
                            root.leadingSvgName,
                            root.effectiveMode === "all" ? Theme.textMuted : Theme.accent
                        )
                        sourceSize: Qt.size(36, 36)
                        smooth: true
                    }

                    Item {
                        Layout.fillWidth: true
                        Layout.fillHeight: true

                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: parent.left
                            anchors.right: parent.right
                            visible: searchInput.text.length === 0
                            text: {
                                switch (root.activeMode) {
                                case "clipboard": return "Clipboard…";
                                case "actions": return "Actions…";
                                case "windows": return "Windows…";
                                case "apps": return "Apps…";
                                default: return "Search…";
                                }
                            }
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeLg
                            color: Theme.textMuted
                            elide: Text.ElideRight
                        }

                        TextInput {
                            id: searchInput
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: parent.left
                            anchors.right: parent.right
                            text: root.query
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeLg
                            color: Theme.textPrimary
                            selectionColor: Theme.accentMuted
                            selectedTextColor: Theme.textPrimary
                            clip: true
                            selectByMouse: true

                            onTextEdited: {
                                root.query = text;
                                root.selectedIndex = 0;
                            }

                            Keys.onPressed: event => {
                                if (event.key === Qt.Key_Escape) {
                                    if (root.pendingConfirmActionId.length > 0) {
                                        root.clearPendingConfirm();
                                    } else {
                                        root.closeRequested();
                                    }
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_Down || (event.key === Qt.Key_N && (event.modifiers & Qt.ControlModifier)) || (event.key === Qt.Key_J && (event.modifiers & Qt.ControlModifier))) {
                                    root.moveSelection(1);
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_Up || (event.key === Qt.Key_K && (event.modifiers & Qt.ControlModifier))) {
                                    root.moveSelection(-1);
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_P && (event.modifiers & Qt.ControlModifier)) {
                                    root.toggleSelectedPin();
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_Return || event.key === Qt.Key_Enter) {
                                    root.activateSelected(!!(event.modifiers & Qt.ShiftModifier));
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_Tab) {
                                    root.cycleModeTab(1);
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_Backtab) {
                                    root.cycleModeTab(-1);
                                    event.accepted = true;
                                } else if (root.effectiveMode === "clipboard" && (
                                    (event.key === Qt.Key_Delete && (event.modifiers & Qt.ShiftModifier))
                                    || (event.key === Qt.Key_D && (event.modifiers & Qt.ControlModifier))
                                )) {
                                    root.deleteSelectedClipboardEntry();
                                    event.accepted = true;
                                }
                            }
                        }
                    }

                    // Subtle Mode Label ONLY when in a non-default mode
                    Rectangle {
                        visible: root.modeLabel.length > 0
                        Layout.preferredHeight: 22
                        Layout.preferredWidth: modeChipText.implicitWidth + 14
                        radius: Theme.radiusXs
                        color: Theme.accentSoft

                        Text {
                            id: modeChipText
                            anchors.centerIn: parent
                            text: root.modeLabel
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeXs
                            font.weight: Font.Medium
                            color: Theme.accent
                        }

                        MouseArea {
                            anchors.fill: parent
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.setModeTab("all")
                        }
                    }

                    // Quiet Clear Button
                    Rectangle {
                        visible: root.query.length > 0
                        Layout.preferredWidth: 22
                        Layout.preferredHeight: 22
                        radius: Theme.radiusXs
                        color: clearMouse.containsMouse ? Theme.bgHover : "transparent"

                        Image {
                            anchors.centerIn: parent
                            width: 13
                            height: 13
                            source: Theme.svgIcon("close", clearMouse.containsMouse ? Theme.textPrimary : Theme.textMuted)
                            sourceSize: Qt.size(26, 26)
                            smooth: true
                        }

                        MouseArea {
                            id: clearMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: {
                                root.query = "";
                                root.selectedIndex = 0;
                                searchInput.forceActiveFocus();
                            }
                        }
                    }
                }
            }

            Rectangle {
                visible: panel.hasBody
                Layout.fillWidth: true
                Layout.preferredHeight: 1
                color: Theme.divider
            }

            // Compact Seamless Results List
            Item {
                id: listContainer
                visible: panel.hasBody
                Layout.fillWidth: true
                Layout.fillHeight: true

                readonly property int preferredHeight: {
                    const count = root.results.length;
                    if (count === 0)
                        return 76;
                    const rowH = root.effectiveMode === "calc" ? 64 : 44;
                    return Math.min(406, count * rowH + 12);
                }

                ListView {
                    id: resultsList
                    anchors {
                        fill: parent
                        topMargin: 6
                        bottomMargin: 6
                        leftMargin: 6
                        rightMargin: 6
                    }
                    clip: true
                    spacing: 2
                    boundsBehavior: Flickable.StopAtBounds
                    model: root.results
                    currentIndex: root.selectedIndex

                    delegate: Rectangle {
                        id: row

                        required property var modelData
                        required property int index

                        readonly property bool isSelected: index === root.selectedIndex
                        readonly property bool isCalcRow: modelData.kind === "calc" || modelData.kind === "calc_error"
                        readonly property bool isClipRow: modelData.kind === "clipboard"
                        readonly property bool isAppRow: modelData.kind === "app"
                        readonly property bool isPinned: isAppRow && !!modelData.pinned
                        readonly property bool isConfirming: modelData.kind === "action"
                            && root.pendingConfirmActionId.length > 0
                            && modelData.actionId === root.pendingConfirmActionId

                        width: resultsList.width
                        height: isCalcRow ? 62 : 42
                        radius: Theme.radiusSm
                        color: isConfirming
                            ? Theme.dangerSoft
                            : (isSelected
                                ? Qt.rgba(1.0, 1.0, 1.0, 0.07)
                                : (rowMouse.containsMouse ? Theme.bgHover : "transparent"))
                        border.width: isConfirming ? Theme.borderWidth : 0
                        border.color: isConfirming ? Theme.withAlpha(Theme.danger, 0.45) : "transparent"

                        // Sleek 2px #5E9EFF left accent bar on active row
                        Rectangle {
                            visible: row.isSelected || row.isConfirming
                            anchors {
                                left: parent.left
                                verticalCenter: parent.verticalCenter
                                leftMargin: 2
                            }
                            width: 2
                            height: row.isCalcRow ? 28 : 20
                            radius: Theme.radiusPill
                            color: (modelData.kind === "calc_error" || row.isConfirming) ? Theme.danger : Theme.accent
                        }

                        MouseArea {
                            id: rowMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            acceptedButtons: Qt.LeftButton | Qt.RightButton
                            cursorShape: Qt.PointingHandCursor
                            onEntered: root.selectedIndex = row.index
                            onClicked: mouse => {
                                if (mouse.button === Qt.RightButton) {
                                    if (row.isAppRow && row.modelData.appId) {
                                        PinnedAppsService.togglePin(row.modelData.appId);
                                        searchInput.forceActiveFocus();
                                    }
                                } else {
                                    root.activateItem(row.modelData, !!(mouse.modifiers & Qt.ShiftModifier));
                                }
                            }
                        }

                        RowLayout {
                            anchors {
                                fill: parent
                                leftMargin: 12
                                rightMargin: 12
                            }
                            spacing: 10

                            // Leading Visual: Clipboard Thumbnail | Full-Color App Icon | Crisp Lucide SVG
                            Item {
                                Layout.preferredWidth: (row.isClipRow && row.modelData.isImage) ? 38 : 22
                                Layout.preferredHeight: (row.isClipRow && row.modelData.isImage) ? 28 : 22

                                // Clipboard image preview
                                Rectangle {
                                    anchors.fill: parent
                                    visible: row.isClipRow && row.modelData.isImage
                                    radius: Theme.radiusXs
                                    color: Theme.bgElevated
                                    clip: true

                                    Image {
                                        id: clipThumb
                                        anchors.fill: parent
                                        fillMode: Image.PreserveAspectCrop
                                        asynchronous: true
                                        cache: false
                                        source: (row.isClipRow && row.modelData.previewPath && row.modelData.previewPath.length > 0)
                                            ? ("file://" + row.modelData.previewPath)
                                            : ""
                                        visible: status === Image.Ready
                                    }

                                    Image {
                                        anchors.centerIn: parent
                                        width: 14
                                        height: 14
                                        visible: !clipThumb.visible
                                        source: Theme.svgIcon("camera", Theme.textMuted)
                                        sourceSize: Qt.size(28, 28)
                                        smooth: true
                                    }
                                }

                                // Full-color desktop/window icon
                                IconImage {
                                    id: appIcon
                                    anchors.centerIn: parent
                                    width: 22
                                    height: 22
                                    implicitSize: 22
                                    mipmap: true
                                    source: row.modelData.iconPath || ""
                                    visible: !(row.isClipRow && row.modelData.isImage)
                                        && (row.modelData.iconPath && row.modelData.iconPath.length > 0)
                                        && status === Image.Ready
                                }

                                // Crisp Lucide SVG for actions/shell/clipboard/calc
                                Image {
                                    id: svgActionIcon
                                    anchors.centerIn: parent
                                    width: 16
                                    height: 16
                                    visible: !(row.isClipRow && row.modelData.isImage)
                                        && !appIcon.visible
                                        && (row.modelData.svgIcon && row.modelData.svgIcon.length > 0)
                                    source: (row.modelData.svgIcon && row.modelData.svgIcon.length > 0)
                                        ? Theme.svgIcon(
                                            row.modelData.svgIcon,
                                            (row.modelData.kind === "calc_error" || row.isConfirming)
                                                ? Theme.danger
                                                : (row.isSelected ? Theme.accent : Theme.textSecondary)
                                        )
                                        : ""
                                    sourceSize: Qt.size(32, 32)
                                    smooth: true
                                }

                                // Minimal fallback initial for un-iconed apps/windows
                                Rectangle {
                                    anchors.fill: parent
                                    radius: Theme.radiusXs
                                    visible: !(row.isClipRow && row.modelData.isImage)
                                        && !appIcon.visible
                                        && !svgActionIcon.visible
                                    color: Theme.bgInteractive

                                    Text {
                                        anchors.centerIn: parent
                                        text: row.modelData.fallbackInitial || ""
                                        font.family: Theme.fontDisplay
                                        font.pixelSize: 11
                                        font.weight: Font.DemiBold
                                        color: row.isSelected ? Theme.accent : Theme.textSecondary
                                    }
                                }
                            }

                            // Primary Single-Line Title
                            Text {
                                Layout.fillWidth: true
                                text: row.isConfirming
                                    ? ("Confirm " + (row.modelData.title || "") + "?")
                                    : (row.modelData.title || "")
                                font.family: row.modelData.kind === "calc" ? Theme.fontMono : Theme.fontSans
                                font.pixelSize: row.modelData.kind === "calc" ? 20 : Theme.fontSizeMd
                                font.weight: row.modelData.kind === "calc"
                                    ? Font.DemiBold
                                    : ((row.isSelected || row.isConfirming) ? Font.Medium : Font.Normal)
                                color: (row.modelData.kind === "calc_error" || row.isConfirming)
                                    ? Theme.danger
                                    : (row.modelData.kind === "calc" ? Theme.accent : Theme.textPrimary)
                                elide: Text.ElideRight
                                maximumLineCount: 1
                            }

                            // Quiet Right-Aligned Type / Context Metadata
                            Text {
                                visible: row.isConfirming || (row.modelData.meta || "").length > 0
                                text: row.isConfirming
                                    ? "Enter / click · Esc cancels"
                                    : (row.modelData.meta || "")
                                font.family: row.modelData.kind === "calc" ? Theme.fontMono : Theme.fontSans
                                font.pixelSize: Theme.fontSizeSm
                                color: row.isConfirming ? Theme.danger : Theme.textMuted
                                elide: Text.ElideRight
                                Layout.maximumWidth: row.isConfirming ? 200 : 160
                            }

                            // Subtle Pin / Unpin Button for App Entries
                            Rectangle {
                                visible: row.isAppRow && (row.isPinned || row.isSelected || rowMouse.containsMouse || pinMouse.containsMouse)
                                Layout.preferredWidth: 24
                                Layout.preferredHeight: 24
                                radius: Theme.radiusXs
                                color: pinMouse.containsMouse
                                    ? (row.isPinned ? Theme.accentSoft : Theme.bgHover)
                                    : "transparent"

                                Image {
                                    anchors.centerIn: parent
                                    width: 13
                                    height: 13
                                    source: Theme.svgIcon(
                                        "pin",
                                        row.isPinned
                                            ? Theme.accent
                                            : (pinMouse.containsMouse ? Theme.textPrimary : Theme.textMuted)
                                    )
                                    sourceSize: Qt.size(26, 26)
                                    smooth: true
                                }

                                MouseArea {
                                    id: pinMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: mouse => {
                                        mouse.accepted = true;
                                        if (row.modelData && row.modelData.appId) {
                                            PinnedAppsService.togglePin(row.modelData.appId);
                                            searchInput.forceActiveFocus();
                                        }
                                    }
                                }
                            }

                            // Hover / Selection Delete Icon for Clipboard Entries
                            Rectangle {
                                visible: row.isClipRow && (row.isSelected || rowMouse.containsMouse || delMouse.containsMouse)
                                Layout.preferredWidth: 24
                                Layout.preferredHeight: 24
                                radius: Theme.radiusXs
                                color: delMouse.containsMouse ? Theme.dangerSoft : "transparent"

                                Image {
                                    anchors.centerIn: parent
                                    width: 14
                                    height: 14
                                    source: Theme.svgIcon("trash", delMouse.containsMouse ? Theme.danger : Theme.textMuted)
                                    sourceSize: Qt.size(28, 28)
                                    smooth: true
                                }

                                MouseArea {
                                    id: delMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: mouse => {
                                        mouse.accepted = true;
                                        if (row.modelData && row.modelData.entry) {
                                            ClipboardService.deleteEntry(row.modelData.entry);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Quiet Single-Phrase Empty State
                Text {
                    anchors.centerIn: parent
                    visible: root.results.length === 0
                    text: root.effectiveMode === "clipboard" ? "Empty" : "No results"
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.fontSizeMd
                    color: Theme.textMuted
                }
            }
        }
    }
}
