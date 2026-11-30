import Quickshell
import Quickshell.Wayland
import Quickshell.Services.Polkit
import QtQuick
import QtQuick.Layouts

import "../theme"

PanelWindow {
    id: root

    PolkitAgent {
        id: polkitAgent
        path: "/org/quickshell/Polkit"
    }

    readonly property var activeFlow: polkitAgent.flow
    readonly property bool activePrompt: polkitAgent.isActive && activeFlow !== null
    property bool submitting: false
    property bool revealOverride: false
    property string errorNotice: ""

    visible: root.activePrompt
    color: "transparent"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.activePrompt ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    WlrLayershell.namespace: "gwm:polkit"
    exclusionMode: ExclusionMode.Ignore

    readonly property string identityLabel: {
        if (!activeFlow || !activeFlow.selectedIdentity)
            return "";
        return activeFlow.selectedIdentity.displayName || "";
    }

    readonly property bool hasMultipleIdentities: {
        return !!(activeFlow && activeFlow.identities && activeFlow.identities.length > 1);
    }

    readonly property string promptPlaceholder: {
        if (activeFlow && activeFlow.inputPrompt && activeFlow.inputPrompt.length > 0) {
            return activeFlow.inputPrompt.replace(/:\s*$/, "");
        }
        return "Password";
    }

    readonly property bool isBannerError: {
        if (errorNotice.length > 0)
            return true;
        if (activeFlow && (activeFlow.supplementaryIsError || activeFlow.failed))
            return true;
        return false;
    }

    readonly property string statusText: {
        if (activeFlow && activeFlow.supplementaryMessage && activeFlow.supplementaryMessage.length > 0)
            return activeFlow.supplementaryMessage;
        if (errorNotice.length > 0)
            return errorNotice;
        if (activeFlow && activeFlow.failed)
            return "Authentication failed.";
        return "";
    }

    function submitPassword() {
        if (!activeFlow || submitting || !activeFlow.isResponseRequired || passwordInput.text.length === 0)
            return;
        const secret = passwordInput.text;
        passwordInput.text = "";
        errorNotice = "";
        submitting = true;
        activeFlow.submit(secret);
    }

    function cancelAuth() {
        passwordInput.text = "";
        errorNotice = "";
        submitting = false;
        revealOverride = false;
        if (activeFlow) {
            activeFlow.cancelAuthenticationRequest();
        }
    }

    function cycleIdentity() {
        if (!activeFlow || !activeFlow.identities || activeFlow.identities.length <= 1)
            return;
        const list = activeFlow.identities;
        let idx = list.indexOf(activeFlow.selectedIdentity);
        idx = (idx + 1) % list.length;
        activeFlow.selectedIdentity = list[idx];
        passwordInput.text = "";
        errorNotice = "";
        submitting = false;
        focusTimer.restart();
    }

    onVisibleChanged: {
        if (visible) {
            passwordInput.text = "";
            errorNotice = "";
            submitting = false;
            revealOverride = false;
            focusTimer.restart();
        } else {
            passwordInput.text = "";
            submitting = false;
            revealOverride = false;
        }
    }

    Connections {
        target: root.activeFlow
        ignoreUnknownSignals: true

        function onAuthenticationFailed() {
            root.submitting = false;
            passwordInput.text = "";
            if (!root.activeFlow || !root.activeFlow.supplementaryMessage || root.activeFlow.supplementaryMessage.length === 0) {
                root.errorNotice = "Incorrect password.";
            }
            focusTimer.restart();
        }

        function onIsResponseRequiredChanged() {
            if (root.activeFlow && root.activeFlow.isResponseRequired) {
                root.submitting = false;
                focusTimer.restart();
            }
        }

        function onSupplementaryMessageChanged() {
            if (root.activeFlow && root.activeFlow.supplementaryMessage && root.activeFlow.supplementaryMessage.length > 0) {
                root.errorNotice = "";
            }
        }
    }

    Timer {
        id: focusTimer
        interval: 20
        repeat: false
        onTriggered: {
            if (root.visible) {
                passwordInput.forceActiveFocus();
            }
        }
    }

    // Obsidian Backdrop Scrim
    Rectangle {
        anchors.fill: parent
        color: Theme.bgScrim

        MouseArea {
            anchors.fill: parent
        }
    }

    // Restrained Obsidian Authentication Modal
    Rectangle {
        id: modal
        anchors.centerIn: parent
        width: Math.min(380, parent.width - 48)
        implicitHeight: dialogCol.implicitHeight + 40
        height: implicitHeight
        radius: Theme.radiusLg
        color: Theme.bgSurface
        border.width: Theme.borderWidth
        border.color: root.isBannerError ? Theme.withAlpha(Theme.danger, 0.65) : Theme.borderDefault

        Behavior on border.color {
            ColorAnimation { duration: Theme.animNormal }
        }

        ColumnLayout {
            id: dialogCol
            anchors {
                fill: parent
                margins: 20
            }
            spacing: 14

            // Header: Symbolic Lock Icon + Title + Quiet Identity
            RowLayout {
                Layout.fillWidth: true
                spacing: 12

                Rectangle {
                    Layout.preferredWidth: 36
                    Layout.preferredHeight: 36
                    radius: Theme.radiusMd
                    color: Theme.accentSoft

                    Image {
                        anchors.centerIn: parent
                        width: 18
                        height: 18
                        source: Theme.svgIcon("lock", Theme.accent)
                        sourceSize: Qt.size(36, 36)
                        smooth: true
                    }
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 2

                    Text {
                        Layout.fillWidth: true
                        text: "Authentication Required"
                        font.family: Theme.fontDisplay
                        font.pixelSize: Theme.fontSizeLg
                        font.weight: Font.DemiBold
                        color: Theme.textPrimary
                        elide: Text.ElideRight
                    }

                    Text {
                        Layout.fillWidth: true
                        visible: root.identityLabel.length > 0
                        text: root.identityLabel
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeSm
                        color: idMouse.containsMouse && root.hasMultipleIdentities
                            ? Theme.accent
                            : Theme.textSecondary
                        elide: Text.ElideRight

                        MouseArea {
                            id: idMouse
                            anchors.fill: parent
                            enabled: root.hasMultipleIdentities
                            hoverEnabled: root.hasMultipleIdentities
                            cursorShape: root.hasMultipleIdentities ? Qt.PointingHandCursor : Qt.ArrowCursor
                            onClicked: root.cycleIdentity()
                        }
                    }
                }
            }

            // Concise Polkit Prompt
            Text {
                Layout.fillWidth: true
                visible: !!(root.activeFlow && root.activeFlow.message && root.activeFlow.message.length > 0)
                text: root.activeFlow ? (root.activeFlow.message || "") : ""
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeMd
                color: Theme.textSecondary
                wrapMode: Text.WordWrap
                lineHeight: 1.35
            }

            // Sleek Password Field
            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 40
                radius: Theme.radiusMd
                color: Theme.bgElevated
                border.width: Theme.borderWidth
                border.color: root.isBannerError
                    ? Theme.danger
                    : (passwordInput.activeFocus ? Theme.accent : Theme.borderDefault)

                Behavior on border.color {
                    ColorAnimation { duration: Theme.animFast }
                }

                RowLayout {
                    anchors {
                        fill: parent
                        leftMargin: 12
                        rightMargin: 8
                    }
                    spacing: 8

                    Item {
                        Layout.fillWidth: true
                        Layout.fillHeight: true

                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: parent.left
                            anchors.right: parent.right
                            visible: passwordInput.text.length === 0
                            text: root.promptPlaceholder
                            font.family: Theme.fontSans
                            font.pixelSize: Theme.fontSizeMd
                            color: Theme.textMuted
                            elide: Text.ElideRight
                        }

                        TextInput {
                            id: passwordInput
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: parent.left
                            anchors.right: parent.right
                            font.family: Theme.fontMono
                            font.pixelSize: Theme.fontSizeMd
                            color: Theme.textPrimary
                            selectionColor: Theme.accentMuted
                            selectedTextColor: Theme.textPrimary
                            clip: true
                            selectByMouse: true
                            enabled: !root.submitting
                            echoMode: (root.revealOverride || (root.activeFlow && root.activeFlow.responseVisible))
                                ? TextInput.Normal
                                : TextInput.Password

                            Keys.onPressed: event => {
                                if (event.key === Qt.Key_Return || event.key === Qt.Key_Enter) {
                                    root.submitPassword();
                                    event.accepted = true;
                                } else if (event.key === Qt.Key_Escape) {
                                    root.cancelAuth();
                                    event.accepted = true;
                                }
                            }
                        }
                    }

                    Rectangle {
                        visible: !(root.activeFlow && root.activeFlow.responseVisible)
                        Layout.preferredWidth: 26
                        Layout.preferredHeight: 26
                        radius: Theme.radiusXs
                        color: eyeMouse.containsMouse ? Theme.bgHover : "transparent"

                        Image {
                            anchors.centerIn: parent
                            width: 15
                            height: 15
                            source: Theme.svgIcon(
                                root.revealOverride ? "eye-off" : "eye",
                                eyeMouse.containsMouse ? Theme.textPrimary : Theme.textMuted
                            )
                            sourceSize: Qt.size(30, 30)
                            smooth: true
                        }

                        MouseArea {
                            id: eyeMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: {
                                root.revealOverride = !root.revealOverride;
                                passwordInput.forceActiveFocus();
                            }
                        }
                    }
                }
            }

            // Inline Error / Info Status
            Text {
                visible: root.statusText.length > 0
                Layout.fillWidth: true
                text: root.statusText
                font.family: Theme.fontSans
                font.pixelSize: Theme.fontSizeSm
                color: root.isBannerError ? Theme.danger : Theme.accent
                wrapMode: Text.WordWrap
            }

            // Clean Action Row (Cancel + Authenticate)
            RowLayout {
                Layout.fillWidth: true
                Layout.topMargin: 2
                spacing: 8

                Item { Layout.fillWidth: true }

                Rectangle {
                    Layout.preferredHeight: 34
                    Layout.preferredWidth: cancelLabel.implicitWidth + 24
                    radius: Theme.radiusSm
                    color: cancelMouse.containsMouse ? Theme.bgHover : "transparent"

                    Text {
                        id: cancelLabel
                        anchors.centerIn: parent
                        text: "Cancel"
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeSm
                        font.weight: Font.Medium
                        color: cancelMouse.containsMouse ? Theme.textPrimary : Theme.textSecondary
                    }

                    MouseArea {
                        id: cancelMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: root.cancelAuth()
                    }
                }

                Rectangle {
                    readonly property bool canSubmit: !root.submitting
                        && !!(root.activeFlow && root.activeFlow.isResponseRequired)
                        && passwordInput.text.length > 0

                    Layout.preferredHeight: 34
                    Layout.preferredWidth: authLabel.implicitWidth + 28
                    radius: Theme.radiusSm
                    color: canSubmit
                        ? (authMouse.containsMouse ? Theme.accentHover : Theme.accent)
                        : Theme.bgInteractive
                    opacity: canSubmit ? 1.0 : 0.6

                    Text {
                        id: authLabel
                        anchors.centerIn: parent
                        text: root.submitting ? "Verifying…" : "Authenticate"
                        font.family: Theme.fontSans
                        font.pixelSize: Theme.fontSizeSm
                        font.weight: Font.DemiBold
                        color: parent.canSubmit ? Theme.textOnAccent : Theme.textMuted
                    }

                    MouseArea {
                        id: authMouse
                        anchors.fill: parent
                        enabled: parent.canSubmit
                        hoverEnabled: parent.canSubmit
                        cursorShape: parent.canSubmit ? Qt.PointingHandCursor : Qt.ArrowCursor
                        onClicked: root.submitPassword()
                    }
                }
            }
        }
    }
}
