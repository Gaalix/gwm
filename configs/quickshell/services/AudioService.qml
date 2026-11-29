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

    readonly property var sinks: {
        const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
        const out = [];
        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            if (n && n.audio && !n.isStream && n.isSink) {
                out.push(n);
            }
        }
        return out;
    }

    readonly property var sources: {
        const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
        const out = [];
        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            if (!n || !n.audio || n.isStream || n.isSink)
                continue;
            const rawName = (n.name || "").toLowerCase();
            if (rawName.endsWith(".monitor") || rawName.indexOf(".monitor.") !== -1)
                continue;
            const props = n.properties || {};
            const mediaClass = (props["media.class"] || "").toLowerCase();
            if (mediaClass.length > 0 && mediaClass !== "audio/source" && mediaClass !== "audio/source/virtual")
                continue;
            out.push(n);
        }
        return out;
    }

    readonly property var appStreams: {
        const nodes = Pipewire.nodes ? Pipewire.nodes.values : [];
        const out = [];
        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            if (n && n.audio && n.isStream && !n.isSink) {
                out.push(n);
            }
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

    // Bind default sink, default source, all output sinks, all input sources, and all app streams
    // so volume, mute, and application metadata properties stay live.
    PwObjectTracker {
        objects: {
            const list = [];
            if (root.defaultSink)
                list.push(root.defaultSink);
            if (root.defaultSource)
                list.push(root.defaultSource);
            for (let i = 0; i < root.sinks.length; i++) {
                if (list.indexOf(root.sinks[i]) === -1)
                    list.push(root.sinks[i]);
            }
            for (let k = 0; k < root.sources.length; k++) {
                if (list.indexOf(root.sources[k]) === -1)
                    list.push(root.sources[k]);
            }
            for (let j = 0; j < root.appStreams.length; j++) {
                if (list.indexOf(root.appStreams[j]) === -1)
                    list.push(root.appStreams[j]);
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
        const props = node.properties || {};
        if (props["application.name"] && props["application.name"].length > 0)
            return props["application.name"];
        if (!node.isStream) {
            if (node.description && node.description.length > 0)
                return node.description;
            if (props["node.description"] && props["node.description"].length > 0)
                return props["node.description"];
        }
        if (node.nickname && node.nickname.length > 0)
            return node.nickname;
        if (node.description && node.description.length > 0)
            return node.description;
        return node.name || "Audio Device";
    }

    function nodeIcon(node) {
        if (!node)
            return "audio-x-generic-symbolic";
        const props = node.properties || {};
        if (props["application.icon-name"] && props["application.icon-name"].length > 0)
            return props["application.icon-name"];
        if (props["application.name"] && props["application.name"].length > 0)
            return props["application.name"].toLowerCase();
        return node.isStream ? "multimedia-volume-control-symbolic" : "audio-speakers-symbolic";
    }
}
