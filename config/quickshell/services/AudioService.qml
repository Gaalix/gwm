pragma Singleton

import Quickshell
import Quickshell.Services.Pipewire
import QtQuick

Singleton {
    id: root

    readonly property var defaultSink: Pipewire.defaultAudioSink
    readonly property var defaultSource: Pipewire.defaultAudioSource

    readonly property real volume: (defaultSink && defaultSink.audio && isFinite(defaultSink.audio.volume))
        ? defaultSink.audio.volume
        : 0.0
    readonly property int volumePercent: Math.round(volume * 100)
    readonly property bool muted: (defaultSink && defaultSink.audio) ? !!defaultSink.audio.muted : false

    readonly property real sourceVolume: (defaultSource && defaultSource.audio && isFinite(defaultSource.audio.volume))
        ? defaultSource.audio.volume
        : 0.0
    readonly property int sourceVolumePercent: Math.round(sourceVolume * 100)
    readonly property bool sourceMuted: (defaultSource && defaultSource.audio) ? !!defaultSource.audio.muted : false

    function _propString(node, key) {
        if (!node || !node.properties)
            return "";
        const val = node.properties[key];
        if (val === undefined || val === null)
            return "";
        return String(val).trim();
    }

    function _isTruthyProp(val) {
        if (val === true || val === 1)
            return true;
        if (typeof val === "string") {
            const s = val.trim().toLowerCase();
            return s === "true" || s === "1" || s === "yes";
        }
        return false;
    }

    function sinkProfile(node) {
        if (!node)
            return "";
        const profile = _propString(node, "mmx330.profile").toLowerCase();
        if (profile === "music" || profile === "cinema" || profile === "game")
            return profile;
        if (profile === "studio_mic")
            return "";
        const rawName = (node.name || "").toLowerCase();
        if (rawName === "effect_input.mmx330_music")
            return "music";
        if (rawName === "effect_input.mmx330_cinema")
            return "cinema";
        if (rawName === "effect_input.mmx330_game")
            return "game";
        if (rawName.startsWith("effect_input.mmx330_") && rawName !== "effect_input.mmx330_studio_mic")
            return rawName.slice("effect_input.mmx330_".length);
        return "";
    }

    function sourceProfile(node) {
        if (!node)
            return "";
        const profile = _propString(node, "mmx330.profile").toLowerCase();
        if (profile === "studio_mic")
            return "studio_mic";
        const rawName = (node.name || "").toLowerCase();
        if (rawName === "effect_output.mmx330_studio_mic")
            return "studio_mic";
        return "";
    }

    function _sinkProfileRank(node) {
        const profile = sinkProfile(node);
        if (profile === "music")
            return 0;
        if (profile === "cinema")
            return 1;
        if (profile === "game")
            return 2;
        if (profile.length > 0)
            return 3;
        return 10;
    }

    function _isHiddenBackendSink(node) {
        if (!node)
            return false;
        const rawName = (node.name || "").toLowerCase();
        if (rawName === "alsa_output.usb-generic_usb_audio-00.hifi__speaker__sink")
            return true;
        if (rawName.startsWith("alsa_output.usb-generic_usb_audio-00."))
            return true;
        if (rawName.indexOf(".hdmi-") !== -1 || rawName.endsWith(".hdmi") || rawName.indexOf("pci-0000_01_00.1") !== -1)
            return true;
        const formFactor = _propString(node, "device.form-factor").toLowerCase();
        if (formFactor === "hdmi")
            return true;
        return false;
    }

    function _isHiddenBackendSource(node) {
        if (!node)
            return false;
        const rawName = (node.name || "").toLowerCase();
        if (rawName === "alsa_input.usb-generic_usb_audio-00.hifi__mic1__source")
            return true;
        if (rawName.startsWith("alsa_input.usb-generic_usb_audio-00."))
            return true;
        return false;
    }

    function _isInternalFilterStream(node) {
        if (!node)
            return true;
        const rawName = (node.name || "").toLowerCase();
        if (rawName.startsWith("effect_output.") || rawName.startsWith("effect_input."))
            return true;

        const props = node.properties || {};
        if (_isTruthyProp(props["node.passive"]))
            return true;
        if (_isTruthyProp(props["filter.smart"]))
            return true;
        if (_propString(node, "filter.smart.name").length > 0)
            return true;
        if (_propString(node, "mmx330.profile").length > 0)
            return true;

        const mediaClass = _propString(node, "media.class").toLowerCase();
        if (mediaClass.length > 0 && mediaClass !== "stream/output/audio")
            return true;

        const mediaRole = _propString(node, "media.role").toLowerCase();
        if (mediaRole === "dsp")
            return true;

        const nodeGroup = _propString(node, "node.group").toLowerCase();
        if (nodeGroup.startsWith("filter-chain-") || nodeGroup.indexOf("mmx330") !== -1)
            return true;

        const appName = _propString(node, "application.name").toLowerCase();
        if (appName === "pipewire" || appName === "wireplumber")
            return true;

        const mediaName = _propString(node, "media.name").toLowerCase();
        if (mediaName.startsWith("effect_output.") || mediaName.startsWith("effect_input."))
            return true;
        if (mediaName.startsWith("mmx 330 pro \u00b7") && appName.length === 0)
            return true;

        return false;
    }

    readonly property var sinks: {
        const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
        const candidates = [];
        let hasMmx330Sink = false;

        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            if (!n || !n.audio || n.isStream || !n.isSink)
                continue;
            const rawName = (n.name || "").toLowerCase();
            if (rawName.startsWith("effect_output."))
                continue;
            const mediaClass = _propString(n, "media.class").toLowerCase();
            if (mediaClass.length > 0 && mediaClass !== "audio/sink" && !mediaClass.startsWith("audio/sink/") && mediaClass !== "audio/duplex")
                continue;

            const profile = sinkProfile(n);
            if (profile.length > 0) {
                hasMmx330Sink = true;
            } else if (rawName.startsWith("effect_input.")) {
                // Skip non-profile internal filter-chain input legs unless explicitly tagged
                const props = n.properties || {};
                if (_isTruthyProp(props["node.passive"]) || _isTruthyProp(props["filter.smart"]))
                    continue;
            }
            candidates.push(n);
        }

        const out = [];
        for (let i = 0; i < candidates.length; i++) {
            const n = candidates[i];
            if (hasMmx330Sink && sinkProfile(n).length === 0 && _isHiddenBackendSink(n))
                continue;
            out.push(n);
        }

        out.sort(function(a, b) {
            const ra = _sinkProfileRank(a);
            const rb = _sinkProfileRank(b);
            if (ra !== rb)
                return ra - rb;
            return nodeLabel(a).localeCompare(nodeLabel(b));
        });
        return out;
    }

    readonly property var sources: {
        const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
        const candidates = [];
        let hasMmx330Source = false;

        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            if (!n || !n.audio || n.isStream || n.isSink)
                continue;
            const rawName = (n.name || "").toLowerCase();
            if (rawName.endsWith(".monitor") || rawName.indexOf(".monitor.") !== -1)
                continue;
            if (rawName.startsWith("effect_input."))
                continue;
            const mediaClass = _propString(n, "media.class").toLowerCase();
            if (mediaClass.length > 0 && mediaClass !== "audio/source" && mediaClass !== "audio/source/virtual" && mediaClass !== "audio/duplex")
                continue;

            const isStudioMic = sourceProfile(n).length > 0;
            if (isStudioMic) {
                hasMmx330Source = true;
            } else if (rawName.startsWith("effect_output.")) {
                const props = n.properties || {};
                if (_isTruthyProp(props["node.passive"]) || _isTruthyProp(props["filter.smart"]) || rawName.startsWith("effect_output.mmx330_"))
                    continue;
            }
            candidates.push(n);
        }

        const out = [];
        for (let i = 0; i < candidates.length; i++) {
            const n = candidates[i];
            if (hasMmx330Source && sourceProfile(n).length === 0 && _isHiddenBackendSource(n))
                continue;
            out.push(n);
        }

        out.sort(function(a, b) {
            const ra = sourceProfile(a).length > 0 ? 0 : 10;
            const rb = sourceProfile(b).length > 0 ? 0 : 10;
            if (ra !== rb)
                return ra - rb;
            return nodeLabel(a).localeCompare(nodeLabel(b));
        });
        return out;
    }

    readonly property var appStreams: {
        const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
        const out = [];
        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            if (!n || !n.audio || !n.isStream || !n.isSink)
                continue;
            if (_isInternalFilterStream(n))
                continue;
            out.push(n);
        }
        return out;
    }

    readonly property var spotifyStream: {
        for (let i = 0; i < appStreams.length; i++) {
            const n = appStreams[i];
            const label = nodeLabel(n).toLowerCase();
            const rawName = (n.name || "").toLowerCase();
            if (label.indexOf("spotify") !== -1 || rawName.indexOf("spotify") !== -1) {
                return n;
            }
        }
        return null;
    }

    readonly property string volumeIcon: {
        if (muted || volumePercent <= 0)
            return "audio-volume-muted-symbolic";
        if (volumePercent < 34)
            return "audio-volume-low-symbolic";
        if (volumePercent < 67)
            return "audio-volume-medium-symbolic";
        return "audio-volume-high-symbolic";
    }

    readonly property string volumeIconName: {
        if (muted || volumePercent <= 0)
            return "volume-mute";
        if (volumePercent < 34)
            return "volume-low";
        if (volumePercent < 67)
            return "volume-medium";
        return "volume-high";
    }

    readonly property string sourceIconName: (sourceMuted || sourceVolumePercent <= 0) ? "mic-off" : "mic"

    // Bind all PipeWire audio nodes using ONLY immutable registry fields (never node.properties,
    // sinks, sources, or appStreams). Filtering PwObjectTracker.objects on node.properties creates
    // a bind -> propertiesChanged -> unbind feedback loop that crashes Quickshell 0.3.0 when a
    // stream (e.g., Discord WEBRTC VoiceEngine capture) is unbound mid-enumeration.
    PwObjectTracker {
        objects: {
            const list = [];
            if (root.defaultSink)
                list.push(root.defaultSink);
            if (root.defaultSource)
                list.push(root.defaultSource);
            const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
            for (let i = 0; i < nodes.length; i++) {
                const n = nodes[i];
                if (!n || !n.audio)
                    continue;
                if (list.indexOf(n) === -1)
                    list.push(n);
            }
            return list;
        }
    }

    function clampVolume(v) {
        if (!isFinite(v))
            return 0.0;
        return Math.max(0.0, Math.min(1.5, v));
    }

    function setVolume(v) {
        if (!defaultSink || !defaultSink.audio)
            return;
        defaultSink.audio.volume = clampVolume(v);
    }

    function adjustVolume(delta) {
        if (!defaultSink || !defaultSink.audio)
            return;
        defaultSink.audio.volume = clampVolume(volume + delta);
    }

    function toggleMute() {
        if (!defaultSink || !defaultSink.audio)
            return;
        defaultSink.audio.muted = !defaultSink.audio.muted;
    }

    function setSourceVolume(v) {
        if (!defaultSource || !defaultSource.audio)
            return;
        defaultSource.audio.volume = clampVolume(v);
    }

    function adjustSourceVolume(delta) {
        if (!defaultSource || !defaultSource.audio)
            return;
        defaultSource.audio.volume = clampVolume(sourceVolume + delta);
    }

    function toggleSourceMute() {
        if (!defaultSource || !defaultSource.audio)
            return;
        defaultSource.audio.muted = !defaultSource.audio.muted;
    }

    function isDefaultSink(node) {
        if (!node || !defaultSink)
            return false;
        return node === defaultSink || (node.id !== undefined && node.id === defaultSink.id);
    }

    function isDefaultSource(node) {
        if (!node || !defaultSource)
            return false;
        return node === defaultSource || (node.id !== undefined && node.id === defaultSource.id);
    }

    function setDefaultSink(node) {
        if (!node)
            return;
        Pipewire.preferredDefaultAudioSink = node;
    }

    function setDefaultSource(node) {
        if (!node)
            return;
        Pipewire.preferredDefaultAudioSource = node;
    }

    function setNodeVolume(node, v) {
        if (!node || !node.audio)
            return;
        node.audio.volume = clampVolume(v);
    }

    function adjustNodeVolume(node, delta) {
        if (!node || !node.audio)
            return;
        const cur = isFinite(node.audio.volume) ? node.audio.volume : 0.0;
        node.audio.volume = clampVolume(cur + delta);
    }

    function toggleNodeMute(node) {
        if (!node || !node.audio)
            return;
        node.audio.muted = !node.audio.muted;
    }

    function nodeLabel(node) {
        if (!node)
            return "Unknown";
        const desc = (node.description || "").trim();
        const propDesc = _propString(node, "node.description");
        const nick = (node.nickname || "").trim();
        const propNick = _propString(node, "node.nick");

        if (!node.isStream) {
            if (desc.length > 0)
                return desc;
            if (propDesc.length > 0)
                return propDesc;
            const sp = sinkProfile(node);
            if (sp === "music")
                return "MMX 330 PRO \u00b7 Music";
            if (sp === "cinema")
                return "MMX 330 PRO \u00b7 Cinema (7.1)";
            if (sp === "game")
                return "MMX 330 PRO \u00b7 Game";
            if (sourceProfile(node) === "studio_mic")
                return "MMX 330 PRO \u00b7 Studio Mic";
            if (nick.length > 0)
                return nick;
            if (propNick.length > 0)
                return propNick;
            return node.name || "Audio Device";
        }

        const appName = _propString(node, "application.name");
        if (appName.length > 0)
            return appName;
        if (desc.length > 0)
            return desc;
        if (propDesc.length > 0)
            return propDesc;
        if (nick.length > 0)
            return nick;
        const mediaName = _propString(node, "media.name");
        if (mediaName.length > 0)
            return mediaName;
        return node.name || "Application";
    }

    function sinkIconName(node, isDefault) {
        if (isDefault)
            return "check";
        if (!node)
            return "speaker";
        const profile = sinkProfile(node);
        if (profile === "music")
            return "music";
        const rawName = (node.name || "").toLowerCase();
        if (rawName.startsWith("bluez_"))
            return "bluetooth";
        return "speaker";
    }

    function sourceDeviceIconName(node, isDefault) {
        if (isDefault)
            return "check";
        if (!node)
            return "mic";
        const rawName = (node.name || "").toLowerCase();
        if (rawName.startsWith("bluez_"))
            return "bluetooth";
        return "mic";
    }

    function nodeIcon(node) {
        if (!node)
            return "audio-x-generic-symbolic";
        if (!node.isStream) {
            if (sinkProfile(node).length > 0)
                return "audio-headphones-symbolic";
            return node.isSink ? "audio-speakers-symbolic" : "audio-input-microphone-symbolic";
        }
        const iconName = _propString(node, "application.icon-name");
        if (iconName.length > 0)
            return iconName;
        const appName = _propString(node, "application.name");
        if (appName.length > 0)
            return appName.toLowerCase();
        return "multimedia-volume-control-symbolic";
    }
}
