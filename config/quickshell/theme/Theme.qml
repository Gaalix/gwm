pragma Singleton

import Quickshell
import QtQuick

Singleton {
    id: root

    // -------------------------------------------------------------------------
    // Crisp Obsidian OLED + Single Accent Palette (Restrained, Seamless Craft)
    // -------------------------------------------------------------------------
    readonly property color bgCanvas: "#000000"
    readonly property color bgSurface: "#0D0D10"
    readonly property color bgSurfaceHover: "#1F1F27"
    readonly property color bgElevated: "#14141A"
    readonly property color bgElevatedHover: "#22222C"
    readonly property color bgInteractive: "#1B1B23"
    readonly property color bgInteractiveHover: "#242430"
    readonly property color bgInteractivePressed: "#2B2B39"
    readonly property color bgHoverTransparent: Qt.rgba(1.0, 1.0, 1.0, 0.0)
    readonly property color bgHover: Qt.rgba(1.0, 1.0, 1.0, 0.085)
    readonly property color bgActive: Qt.rgba(1.0, 1.0, 1.0, 0.13)
    // Opaque obsidian pressed tone so ColorAnimation with bgSurfaceHover/bgElevatedHover/accentSoft*
    // never interpolates non-premultiplied RGBA through bright gray.
    readonly property color bgPressed: "#282834"
    readonly property color bgScrim: Qt.rgba(0.0, 0.0, 0.0, 0.56)

    // Whisper-quiet translucent hairlines (avoid harsh bright boxes)
    readonly property color borderSubtle: Qt.rgba(1.0, 1.0, 1.0, 0.06)
    readonly property color borderDefault: Qt.rgba(1.0, 1.0, 1.0, 0.09)
    readonly property color borderStrong: Qt.rgba(1.0, 1.0, 1.0, 0.16)
    readonly property color divider: Qt.rgba(1.0, 1.0, 1.0, 0.07)

    readonly property color accent: "#5E9EFF"
    readonly property color accentSoft: Qt.rgba(94 / 255, 158 / 255, 255 / 255, 0.14)
    readonly property color accentSoftOpaque: "#152236"
    readonly property color accentSoftHover: "#1C2F4C"
    readonly property color accentSoftPressed: "#22385B"
    readonly property color accentMuted: Qt.rgba(94 / 255, 158 / 255, 255 / 255, 0.32)
    readonly property color accentHover: "#7AB0FF"

    readonly property color textPrimary: "#F2F2F7"
    readonly property color textSecondary: "#9A9AAA"
    readonly property color textMuted: "#7E7E90"
    readonly property color textOnAccent: "#06090F"

    readonly property color danger: "#FF5F6D"
    readonly property color dangerSoft: Qt.rgba(1.0, 95 / 255, 109 / 255, 0.14)
    readonly property color dangerSoftOpaque: "#2A141A"
    readonly property color dangerSoftHover: "#3A1B23"
    readonly property color dangerSoftPressed: "#47202A"
    readonly property color warning: "#F5B851"
    readonly property color warningSoft: Qt.rgba(245 / 255, 184 / 255, 81 / 255, 0.14)
    readonly property color warningSoftOpaque: "#2B2214"
    readonly property color warningSoftHover: "#382C19"
    readonly property color warningSoftPressed: "#45361F"
    readonly property color success: "#4ADE80"

    // -------------------------------------------------------------------------
    // Typography (Verified installed via fc-list: Inter, Inter Display, JetBrains Mono)
    // -------------------------------------------------------------------------
    readonly property string fontSans: "Inter"
    readonly property string fontDisplay: "Inter Display"
    readonly property string fontMono: "JetBrains Mono"

    readonly property int fontSizeXs: 11
    readonly property int fontSizeSm: 12
    readonly property int fontSizeMd: 13
    readonly property int fontSizeLg: 15
    readonly property int fontSizeXl: 18

    // -------------------------------------------------------------------------
    // Geometry & Layout Tokens
    // -------------------------------------------------------------------------
    readonly property int barHeight: 36
    readonly property int borderWidth: 1

    readonly property int radiusXs: 6
    readonly property int radiusSm: 8
    readonly property int radiusMd: 10
    readonly property int radiusLg: 14
    readonly property int radiusXl: 16
    readonly property int radiusPill: 999

    readonly property int spacingXs: 4
    readonly property int spacingSm: 8
    readonly property int spacingMd: 12
    readonly property int spacingLg: 16

    // -------------------------------------------------------------------------
    // Motion Durations (ms)
    // -------------------------------------------------------------------------
    readonly property int animFast: 100
    readonly property int animSwitcher: 110
    readonly property int animNormal: 140
    readonly property int animSlow: 200

    // -------------------------------------------------------------------------
    // Color & SVG Vector Icon Helpers (Lucide-style 24x24, 1.8px stroke)
    // -------------------------------------------------------------------------
    function withAlpha(col, alpha) {
        return Qt.rgba(col.r, col.g, col.b, alpha);
    }

    function colorToCss(col) {
        if (!col)
            return "#F2F2F7";
        if (typeof col === "string")
            return col;
        const r = Math.round(col.r * 255);
        const g = Math.round(col.g * 255);
        const b = Math.round(col.b * 255);
        const a = col.a !== undefined ? col.a : 1.0;
        if (a < 0.999)
            return "rgba(" + r + "," + g + "," + b + "," + a.toFixed(3) + ")";
        const hex = n => (n < 16 ? "0" : "") + n.toString(16);
        return "#" + hex(r) + hex(g) + hex(b);
    }

    readonly property var _svgPaths: ({
        // Search & Navigation
        "search": '<circle cx="11" cy="11" r="7.5"/><path d="m20 20-3.8-3.8"/>',
        "chevron-left": '<path d="m15 18-6-6 6-6"/>',
        "chevron-right": '<path d="m9 18 6-6-6-6"/>',
        "chevron-down": '<path d="m6 9 6 6 6-6"/>',
        "close": '<path d="M18 6 6 18"/><path d="m6 6 12 12"/>',
        "check": '<path d="M20 6 9 17l-5-5"/>',
        "trash": '<path d="M3 6h18"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>',

        // Media
        "play": '<polygon points="6 4 20 12 6 20 6 4" fill="currentColor" stroke="none"/>',
        "pause": '<rect x="6" y="4" width="4" height="16" rx="1" fill="currentColor" stroke="none"/><rect x="14" y="4" width="4" height="16" rx="1" fill="currentColor" stroke="none"/>',
        "prev": '<polygon points="19 20 9 12 19 4 19 20" fill="currentColor" stroke="none"/><line x1="5" y1="5" x2="5" y2="19"/>',
        "next": '<polygon points="5 4 15 12 5 20 5 4" fill="currentColor" stroke="none"/><line x1="19" y1="5" x2="19" y2="19"/>',
        "music": '<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>',
        "shuffle": '<path d="m18 14 4 4-4 4"/><path d="m18 2 4 4-4 4"/><path d="M2 18h1.973a4 4 0 0 0 3.3-1.7l5.454-8.6a4 4 0 0 1 3.3-1.7H22"/><path d="M2 6h1.972a4 4 0 0 1 3.6 2.2"/><path d="M22 18h-6.041a4 4 0 0 1-3.3-1.8l-.359-.45"/>',
        "repeat": '<path d="m17 2 4 4-4 4"/><path d="M3 11v-1a4 4 0 0 1 4-4h14"/><path d="m7 22-4-4 4-4"/><path d="M21 13v1a4 4 0 0 1-4 4H3"/>',
        "repeat-one": '<path d="m17 2 4 4-4 4"/><path d="M3 11v-1a4 4 0 0 1 4-4h14"/><path d="m7 22-4-4 4-4"/><path d="M21 13v1a4 4 0 0 1-4 4H3"/><path d="M11 10h1v4"/>',
        "external-link": '<path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>',

        // Audio / PipeWire
        "volume-high": '<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/>',
        "volume-medium": '<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/>',
        "volume-low": '<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/>',
        "volume-mute": '<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="22" y1="9" x2="16" y2="15"/><line x1="16" y1="9" x2="22" y2="15"/>',
        "speaker": '<rect x="4" y="2" width="16" height="20" rx="2"/><circle cx="12" cy="14" r="4"/><line x1="12" y1="6" x2="12.01" y2="6"/>',
        "mic": '<path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2"/><line x1="12" y1="19" x2="12" y2="22"/>',
        "mic-off": '<line x1="2" y1="2" x2="22" y2="22"/><path d="M18.89 13.23A7.12 7.12 0 0 0 19 12v-2"/><path d="M5 10v2a7 7 0 0 0 12 5"/><path d="M15 9.34V5a3 3 0 0 0-5.68-1.33"/><path d="M9 9v3a3 3 0 0 0 5.12 2.12"/><line x1="12" y1="19" x2="12" y2="22"/>',
        "sliders": '<line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="2" y1="14" x2="6" y2="14"/><line x1="10" y1="8" x2="14" y2="8"/><line x1="18" y1="16" x2="22" y2="16"/>',

        // Network & Bluetooth
        "wifi": '<path d="M5 13a10 10 0 0 1 14 0"/><path d="M8.5 16.5a5 5 0 0 1 7 0"/><path d="M2 8.82a15 15 0 0 1 20 0"/><line x1="12" y1="20" x2="12.01" y2="20"/>',
        "wifi-off": '<line x1="2" y1="2" x2="22" y2="22"/><path d="M8.5 16.5a5 5 0 0 1 7 0"/><path d="M2 8.82a15 15 0 0 1 4.17-2.65"/><path d="M10.66 5c4.01-.36 8.14.9 11.34 3.76"/><line x1="12" y1="20" x2="12.01" y2="20"/>',
        "ethernet": '<rect x="9" y="2" width="6" height="6" rx="1"/><rect x="2" y="16" width="6" height="6" rx="1"/><rect x="16" y="16" width="6" height="6" rx="1"/><path d="M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3"/><path d="M12 12V8"/>',
        "network-off": '<line x1="2" y1="2" x2="22" y2="22"/><path d="M16.72 11.06A10.94 10.94 0 0 1 19 12.55"/><path d="M5 12.55a10.94 10.94 0 0 1 5.17-2.39"/><path d="M10.71 5.05A16 16 0 0 1 22.58 9"/><line x1="12" y1="20" x2="12.01" y2="20"/>',
        "bluetooth": '<polyline points="6.5 6.5 17.5 17.5 12 23 12 1 17.5 6.5 6.5 17.5"/>',
        "bluetooth-off": '<path d="m17 17-5 5V12l-5 5"/><path d="m2 2 20 20"/><path d="M14.5 9.5 17 7l-5-5v4.5"/>',

        // Notifications & Calendar
        "bell": '<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/>',
        "bell-off": '<path d="M8.7 3A6 6 0 0 1 18 8a21.3 21.3 0 0 0 .6 5"/><path d="M17 17H3s3-2 3-9a4.67 4.67 0 0 1 .3-1.7"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/><line x1="2" y1="2" x2="22" y2="22"/>',
        "calendar": '<rect x="3" y="4" width="18" height="18" rx="2"/><line x1="16" y1="2" x2="16" y2="6"/><line x1="8" y1="2" x2="8" y2="6"/><line x1="3" y1="10" x2="21" y2="10"/>',

        // Power & Session
        "power": '<path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/>',
        "reboot": '<path d="M21 12a9 9 0 1 1-2.64-6.36"/><polyline points="21 3 21 9 15 9"/>',
        "suspend": '<path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/>',
        "reload": '<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/>',
        "logout": '<path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" y1="12" x2="9" y2="12"/>',

        // Display & Window Ops
        "monitor": '<rect x="2" y="3" width="20" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/>',
        "swap": '<path d="m16 3 4 4-4 4"/><path d="M20 7H4"/><path d="m8 21-4-4 4-4"/><path d="M4 17h16"/>',
        "maximize": '<rect x="4" y="4" width="16" height="16" rx="2"/>',
        "layout-left": '<rect x="3" y="3" width="18" height="18" rx="2"/><line x1="15" y1="3" x2="15" y2="21"/>',
        "layout-right": '<rect x="3" y="3" width="18" height="18" rx="2"/><line x1="9" y1="3" x2="9" y2="21"/>',
        "moon": '<path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/>',

        // Overlays / Tools / Polkit
        "lock": '<rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>',
        "eye": '<path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/>',
        "eye-off": '<path d="M9.88 9.88a3 3 0 1 0 4.24 4.24"/><path d="M10.73 5.08A10.43 10.43 0 0 1 12 5c7 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68"/><path d="M6.61 6.61A13.526 13.526 0 0 0 2 12s3 7 10 7a9.74 9.74 0 0 0 5.39-1.61"/><line x1="2" y1="2" x2="22" y2="22"/>',
        "clipboard": '<rect x="8" y="2" width="8" height="4" rx="1"/><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/>',
        "copy": '<rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>',
        "terminal": '<polyline points="4 17 10 11 4 5"/><line x1="12" y1="19" x2="20" y2="19"/>',
        "camera": '<path d="M14.5 4h-5L7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-3l-2.5-3z"/><circle cx="12" cy="13" r="3"/>',
        "calculator": '<rect x="4" y="2" width="16" height="20" rx="2"/><line x1="8" y1="6" x2="16" y2="6"/><line x1="16" y1="14" x2="16" y2="18"/><line x1="8" y1="10" x2="8.01" y2="10"/><line x1="12" y1="10" x2="12.01" y2="10"/><line x1="16" y1="10" x2="16.01" y2="10"/><line x1="8" y1="14" x2="8.01" y2="14"/><line x1="12" y1="14" x2="12.01" y2="14"/><line x1="8" y1="18" x2="8.01" y2="18"/><line x1="12" y1="18" x2="12.01" y2="18"/>',
        "window": '<rect x="3" y="4" width="18" height="16" rx="2"/><line x1="3" y1="9" x2="21" y2="9"/>',
        "apps": '<rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/>',
        "pin": '<line x1="12" y1="17" x2="12" y2="22"/><path d="M5 17h14v-1.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1v4.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24Z"/>'
    })

    property var _svgIconCache: ({})

    function svgIcon(name, col, strokeWidth) {
        const body = _svgPaths[name] || _svgPaths["apps"];
        const css = colorToCss(col || textPrimary);
        const sw = (strokeWidth !== undefined && strokeWidth > 0) ? strokeWidth : 1.85;
        const key = (name || "") + "|" + css + "|" + sw;
        const cached = _svgIconCache[key];
        if (cached !== undefined)
            return cached;
        const svg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="' + css + '" stroke-width="' + sw + '" stroke-linecap="round" stroke-linejoin="round" color="' + css + '">' + body + '</svg>';
        const uri = "data:image/svg+xml;utf8," + encodeURIComponent(svg);
        if (Object.keys(_svgIconCache).length > 512)
            _svgIconCache = ({});
        _svgIconCache[key] = uri;
        return uri;
    }

    // -------------------------------------------------------------------------
    // Desktop Entry / App Icon Helpers (Full-color application icons)
    // -------------------------------------------------------------------------
    function findDesktopEntry(appId) {
        if (!appId || appId.length === 0)
            return null;

        let direct = DesktopEntries.byId(appId);
        if (direct)
            return direct;

        const lower = appId.toLowerCase();
        direct = DesktopEntries.byId(lower);
        if (direct)
            return direct;

        const apps = DesktopEntries.applications ? DesktopEntries.applications.values : [];
        for (let i = 0; i < apps.length; i++) {
            const entry = apps[i];
            if (!entry)
                continue;
            const idLower = (entry.id || "").toLowerCase();
            const nameLower = (entry.name || "").toLowerCase();
            if (idLower === lower || idLower.endsWith("." + lower) || nameLower === lower) {
                return entry;
            }
        }
        return null;
    }

    function normalizeIconUrl(raw) {
        if (!raw)
            return "";
        const s = String(raw).trim();
        if (s.length === 0)
            return "";
        if (s.startsWith("/"))
            return "file://" + s;
        return s;
    }

    function resolveIconSource(raw) {
        if (!raw)
            return "";
        const s = String(raw).trim();
        if (s.length === 0)
            return "";
        if (s.startsWith("file://") || s.startsWith("image://") || s.startsWith("qrc:") || s.startsWith("data:"))
            return s;
        if (s.startsWith("/"))
            return "file://" + s;
        const resolved = Quickshell.iconPath(s, true);
        if (resolved && resolved.length > 0)
            return normalizeIconUrl(resolved);
        return "";
    }

    function resolveAppIcon(appId, fallbackIcon) {
        const entry = findDesktopEntry(appId);
        if (entry && entry.icon && entry.icon.length > 0) {
            const resolved = resolveIconSource(entry.icon);
            if (resolved.length > 0)
                return resolved;
        }
        if (appId && appId.length > 0) {
            const directIcon = resolveIconSource(appId.toLowerCase());
            if (directIcon.length > 0)
                return directIcon;
        }
        const fb = fallbackIcon && fallbackIcon.length > 0 ? fallbackIcon : "application-x-executable";
        return resolveIconSource(fb);
    }

    function resolveAppName(appId, fallbackTitle) {
        const entry = findDesktopEntry(appId);
        if (entry && entry.name && entry.name.length > 0)
            return entry.name;
        if (appId && appId.length > 0) {
            const parts = appId.split(".");
            const tail = parts[parts.length - 1];
            return tail.charAt(0).toUpperCase() + tail.slice(1);
        }
        return fallbackTitle || "Application";
    }
}
