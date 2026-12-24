pragma Singleton

import Quickshell
import Quickshell.Services.Mpris
import QtQuick

Singleton {
    id: root

    property var pinnedPlayer: null
    property real position: 0.0

    readonly property var players: Mpris.players ? Mpris.players.values : []

    readonly property var activePlayer: {
        if (pinnedPlayer && players.indexOf(pinnedPlayer) !== -1)
            return pinnedPlayer;

        let spotify = null;
        let playing = null;
        for (let i = 0; i < players.length; i++) {
            const p = players[i];
            if (!p)
                continue;
            const idStr = ((p.dbusName || "") + " " + (p.identity || "") + " " + (p.desktopEntry || "")).toLowerCase();
            if (idStr.indexOf("spotify") !== -1) {
                spotify = p;
                if (p.playbackState === MprisPlaybackState.Playing)
                    return p;
            }
            if (!playing && p.playbackState === MprisPlaybackState.Playing) {
                playing = p;
            }
        }
        if (spotify)
            return spotify;
        if (playing)
            return playing;
        return players.length > 0 ? players[0] : null;
    }

    readonly property bool hasPlayer: activePlayer !== null
    readonly property bool isSpotify: {
        if (!activePlayer)
            return false;
        const idStr = ((activePlayer.dbusName || "") + " " + (activePlayer.identity || "") + " " + (activePlayer.desktopEntry || "")).toLowerCase();
        return idStr.indexOf("spotify") !== -1;
    }
    readonly property bool isPlaying: activePlayer !== null && activePlayer.playbackState === MprisPlaybackState.Playing

    readonly property string playerName: activePlayer ? (activePlayer.identity || "Media") : ""
    readonly property string desktopEntry: activePlayer ? (activePlayer.desktopEntry || "") : ""
    readonly property string trackTitle: activePlayer ? (activePlayer.trackTitle || "Nothing Playing") : ""
    readonly property string trackArtist: activePlayer ? (activePlayer.trackArtist || "") : ""
    readonly property string trackAlbum: activePlayer ? (activePlayer.trackAlbum || "") : ""
    readonly property string artUrl: activePlayer ? (activePlayer.trackArtUrl || "") : ""

    readonly property real length: (activePlayer && isFinite(activePlayer.length) && activePlayer.length > 0)
        ? activePlayer.length
        : 0.0
    readonly property real progress: length > 0 ? Math.max(0.0, Math.min(1.0, position / length)) : 0.0

    readonly property bool canControl: activePlayer ? !!activePlayer.canControl : false
    readonly property bool canPlay: activePlayer ? !!activePlayer.canPlay : false
    readonly property bool canPause: activePlayer ? !!activePlayer.canPause : false
    readonly property bool canTogglePlaying: activePlayer ? !!(activePlayer.canTogglePlaying || activePlayer.canPlay || activePlayer.canPause) : false
    readonly property bool canGoNext: activePlayer ? !!activePlayer.canGoNext : false
    readonly property bool canGoPrevious: activePlayer ? !!activePlayer.canGoPrevious : false
    readonly property bool canSeek: activePlayer ? !!activePlayer.canSeek : false
    readonly property bool shuffleSupported: activePlayer ? !!activePlayer.shuffleSupported : false
    readonly property bool shuffle: (activePlayer && canControl && shuffleSupported) ? !!activePlayer.shuffle : false
    readonly property bool loopSupported: activePlayer ? !!activePlayer.loopSupported : false
    readonly property int loopState: (activePlayer && canControl && loopSupported && activePlayer.loopState !== undefined)
        ? activePlayer.loopState
        : MprisLoopState.None

    onActivePlayerChanged: {
        syncPosition();
    }

    Connections {
        target: root.activePlayer
        ignoreUnknownSignals: true
        function onPositionChanged() {
            root.syncPosition();
        }
        function onTrackTitleChanged() {
            root.syncPosition();
        }
        function onPlaybackStateChanged() {
            root.syncPosition();
        }
    }

    Timer {
        interval: 1000
        repeat: true
        running: root.hasPlayer && root.isPlaying
        onTriggered: {
            if (root.activePlayer && isFinite(root.activePlayer.position)) {
                root.position = root.activePlayer.position;
            }
        }
    }

    function syncPosition() {
        if (activePlayer && isFinite(activePlayer.position)) {
            position = activePlayer.position;
        } else {
            position = 0.0;
        }
    }

    function selectPlayer(player) {
        pinnedPlayer = player;
        syncPosition();
    }

    function playPause() {
        if (!activePlayer)
            return;
        if (activePlayer.canTogglePlaying && typeof activePlayer.togglePlaying === "function") {
            activePlayer.togglePlaying();
        } else if (isPlaying) {
            activePlayer.pause();
        } else {
            activePlayer.play();
        }
    }

    function play() {
        if (activePlayer)
            activePlayer.play();
    }

    function pause() {
        if (activePlayer)
            activePlayer.pause();
    }

    function next() {
        if (activePlayer && canGoNext)
            activePlayer.next();
    }

    function previous() {
        if (activePlayer && canGoPrevious)
            activePlayer.previous();
    }

    function toggleShuffle() {
        if (activePlayer && canControl && shuffleSupported)
            activePlayer.shuffle = !activePlayer.shuffle;
    }

    function cycleLoopState() {
        if (!activePlayer || !canControl || !loopSupported)
            return;
        if (loopState === MprisLoopState.None) {
            activePlayer.loopState = MprisLoopState.Playlist;
        } else if (loopState === MprisLoopState.Playlist) {
            activePlayer.loopState = MprisLoopState.Track;
        } else {
            activePlayer.loopState = MprisLoopState.None;
        }
    }

    function seekTo(seconds) {
        if (!activePlayer || !canSeek)
            return;
        const target = Math.max(0.0, Math.min(length > 0 ? length : seconds, seconds));
        if (typeof activePlayer.seek === "function") {
            const current = isFinite(activePlayer.position) ? activePlayer.position : position;
            activePlayer.seek(target - current);
        } else if (activePlayer.positionSupported) {
            activePlayer.position = target;
        }
        position = target;
    }

    function seekRatio(ratio) {
        if (length <= 0)
            return;
        seekTo(Math.max(0.0, Math.min(1.0, ratio)) * length);
    }

    function formatTime(secs) {
        if (!isFinite(secs) || secs < 0)
            return "0:00";
        const total = Math.floor(secs);
        const mins = Math.floor(total / 60);
        const rem = total % 60;
        return mins + ":" + (rem < 10 ? "0" + rem : "" + rem);
    }
}
