import QtQuick
import QtQuick.Layouts
import "../singletons"
import "../components"

// @slot UpdateAvailableModal
Item {
    id: modal
    anchors.fill: parent
    z: Theme.zModal
    visible: opacity > 0.01
    opacity: isOpen ? 1.0 : 0.0
    enabled: isOpen

    Behavior on opacity {
        NumberAnimation { duration: Theme.reducedMotion ? 0 : 150; easing.type: Easing.OutQuad }
    }

    property bool isOpen: false
    property Item backdropSource: null
    property var appBridge: null

    signal dismissed()

    readonly property bool isInstalling: Boolean(appBridge && appBridge.update_installing)
    readonly property real installProgress: appBridge ? appBridge.update_install_progress : 0.0
    readonly property string installStage: appBridge ? appBridge.update_install_stage : ""
    readonly property string errorText: appBridge ? appBridge.update_error : ""
    readonly property string latestVer: appBridge ? appBridge.update_latest_version : ""
    readonly property string currentVer: appBridge ? appBridge.current_app_version : ""
    readonly property string builtChannel: appBridge ? appBridge.current_build_channel : "stable"
    readonly property string publishedAt: appBridge ? appBridge.update_published_at : ""
    readonly property string releaseNotes: appBridge ? appBridge.update_release_notes : ""

    // @style SettingsModal::backdrop
    Rectangle {
        anchors.fill: parent
        color: Theme.isDark ? "#88000000" : "#52000000"
        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.AllButtons
            hoverEnabled: true
            onClicked: if (!modal.isInstalling) modal.dismissed()
        }
    }

    WheelHandler {
        acceptedDevices: PointerDevice.AllDevices
        onWheel: (wheel) => { wheel.accepted = true }
    }

    Item {
        id: dialogCard
        anchors.centerIn: parent
        width: Math.min(420, Math.max(300, modal.width - 32))
        height: Math.min(updateCol.implicitHeight + 36, modal.height - 80)
        scale: modal.isOpen ? 1.0 : 0.96

        Behavior on scale {
            enabled: !Theme.reducedMotion
            SpringAnimation { spring: Theme.springFast; damping: Theme.dampingFast }
        }

        // @style SettingsModal kind=shadow
        RectShadow {
            radius: Theme.radiusLg
            offsetY: 16
            blur: 44
            color: "#66000000"
            hollow: true
        }

        // @style SettingsModal kind=backdrop
        GlassBackdrop {
            anchors.fill: parent
            visible: modal.visible && !Theme.increasedContrast && modal.backdropSource !== null
            sourceItem: modal.backdropSource
            live: modal.visible && !Theme.increasedContrast && modal.backdropSource !== null
            blurStrength: Theme.effectiveGlassBlurStrength
            saturation: Theme.effectiveGlassSaturation
            cornerRadius: Theme.radiusLg
            sourceRect: {
                const _deps = dialogCard.x + dialogCard.y + dialogCard.width + dialogCard.height + modal.width + modal.height
                if (!modal.backdropSource || modal.backdropSource.width <= 0 || modal.backdropSource.height <= 0) return Qt.rect(0, 0, 1, 1)
                const pt = dialogCard.mapToItem(modal.backdropSource, 0, 0)
                return Qt.rect(pt.x, pt.y, Math.max(1, dialogCard.width), Math.max(1, dialogCard.height))
            }
        }

        // @style SettingsModal
        Rectangle {
            anchors.fill: parent
            radius: Theme.radiusLg
            color: Theme.increasedContrast
                ? Theme.glassMaterialBackground
                : (Theme.isDark ? "#c41e1e23" : "#d8f8f8fa")
            border.width: 1
            border.color: Theme.isDark ? "#26ffffff" : "#1a000000"
        }

        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.AllButtons
            hoverEnabled: true
        }

        ColumnLayout {
            id: updateCol
            anchors.fill: parent
            anchors.margins: 18
            spacing: 12

            RowLayout {
                Layout.fillWidth: true
                spacing: 8

                Text {
                    Layout.fillWidth: true
                    wrapMode: Text.WordWrap
                    font.family: Typography.fontFamily
                    font.pixelSize: 16
                    font.weight: Font.DemiBold
                    color: Theme.systemPrimary
                    text: {
                        if (modal.isInstalling) {
                            if (modal.installStage === "extracting")
                                return Strings.t("Amuseic.Settings.Updates.ExtractingStage")
                            if (modal.installStage === "installing")
                                return Strings.t("Amuseic.Settings.Updates.InstallingStage")
                            const pct = modal.installProgress >= 0
                                ? Math.round(modal.installProgress * 100) + "%"
                                : "..."
                            return Strings.t("Amuseic.Settings.Updates.DownloadingStage", { percent: pct })
                        }
                        return Strings.t("Amuseic.Settings.Updates.UpdateAvailableTitle", { version: modal.latestVer })
                    }
                }

                Item {
                    visible: !modal.isInstalling
                    Layout.preferredWidth: 26
                    Layout.preferredHeight: 26
                    // @style Button.icon hover=closeMouse.containsMouse pressed=closeMouse.pressed morph
                    Rectangle {
                        anchors.fill: parent
                        radius: 13
                        color: closeMouse.containsMouse ? (Theme.isDark ? "#22ffffff" : "#14000000") : "transparent"
                    }
                    // @style Button.icon kind=icon
                    SvgIcon {
                        anchors.centerIn: parent
                        width: 13
                        height: 13
                        iconWidth: 13
                        iconHeight: 13
                        source: "qrc:/icons/ui/close.svg"
                        iconColor: Theme.systemSecondary
                    }
                    MouseArea {
                        id: closeMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: modal.dismissed()
                    }
                }
            }

            Text {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                font.family: Typography.fontFamily
                font.pixelSize: 12
                color: modal.errorText.length > 0 ? Theme.destructiveColor : Theme.systemSecondary
                text: {
                    if (modal.errorText.length > 0) return modal.errorText
                    const chLabel = modal.builtChannel === "nightly"
                        ? Strings.t("Amuseic.Settings.Updates.ChannelNightly")
                        : Strings.t("Amuseic.Settings.Updates.ChannelStable")
                    let line = Strings.t("Amuseic.Settings.Updates.InstalledVersionInfo", {
                        version: modal.currentVer,
                        channel: chLabel
                    })
                    if (modal.publishedAt.length > 0) line += " · " + modal.publishedAt
                    return line
                }
            }

            Rectangle {
                visible: !modal.isInstalling && modal.releaseNotes.length > 0
                Layout.fillWidth: true
                Layout.preferredHeight: 1
                color: Theme.isDark ? "#1affffff" : "#14000000"
            }

            ColumnLayout {
                visible: !modal.isInstalling && modal.releaseNotes.length > 0
                Layout.fillWidth: true
                spacing: 6

                Text {
                    Layout.fillWidth: true
                    text: Strings.t("Amuseic.Settings.Updates.ReleaseNotes")
                    font.family: Typography.fontFamily
                    font.pixelSize: 11
                    font.weight: Font.DemiBold
                    color: Theme.systemTertiary
                }

                Rectangle {
                    Layout.fillWidth: true
                    Layout.preferredHeight: Math.min(160, notesText.implicitHeight + 20)
                    radius: Theme.radiusMd
                    color: Theme.isDark ? "#12ffffff" : "#0a000000"
                    border.width: 1
                    border.color: Theme.isDark ? "#16ffffff" : "#12000000"
                    clip: true

                    Flickable {
                        anchors.fill: parent
                        anchors.margins: 10
                        contentWidth: width
                        contentHeight: notesText.implicitHeight
                        clip: true
                        boundsBehavior: Flickable.StopAtBounds

                        Text {
                            id: notesText
                            width: parent.width
                            text: modal.releaseNotes
                            wrapMode: Text.WordWrap
                            font.family: Typography.fontFamily
                            font.pixelSize: 12
                            lineHeight: 1.35
                            color: Theme.systemSecondary
                        }
                    }
                }
            }

            Rectangle {
                id: progressTrack
                visible: modal.isInstalling
                Layout.fillWidth: true
                Layout.topMargin: 4
                Layout.preferredHeight: 4
                radius: 2
                color: Theme.isDark ? "#22ffffff" : "#18000000"
                clip: true

                Rectangle {
                    height: progressTrack.height
                    radius: 2
                    color: Theme.accentColor
                    width: modal.installProgress >= 0
                        ? Math.max(8, progressTrack.width * Math.min(1.0, modal.installProgress))
                        : progressTrack.width * 0.35
                    x: modal.installProgress >= 0 ? 0 : indeterminateX

                    property real indeterminateX: 0

                    SequentialAnimation on indeterminateX {
                        running: modal.isInstalling && modal.installProgress < 0
                        loops: Animation.Infinite
                        NumberAnimation {
                            from: -progressTrack.width * 0.35
                            to: progressTrack.width
                            duration: 1200
                            easing.type: Easing.InOutQuad
                        }
                    }

                    Behavior on width {
                        enabled: modal.installProgress >= 0
                        NumberAnimation { duration: 150; easing.type: Easing.OutCubic }
                    }
                }
            }

            RowLayout {
                visible: !modal.isInstalling
                Layout.fillWidth: true
                Layout.topMargin: 4
                spacing: 10

                // @style "SettingsModal Button" hover=notNowMouse.containsMouse pressed=notNowMouse.pressed radius-cap height=min:32,max:38 morph morph-ms=160
                Rectangle {
                    Layout.fillWidth: true
                    Layout.preferredHeight: 36
                    radius: Theme.radiusMd
                    color: notNowMouse.pressed
                        ? (Theme.isDark ? "#2affffff" : "#1f000000")
                        : (notNowMouse.containsMouse ? (Theme.isDark ? "#24ffffff" : "#18000000") : (Theme.isDark ? "#18ffffff" : "#0e000000"))
                    border.width: 1
                    border.color: Theme.isDark ? "#16ffffff" : "#12000000"

                    // @style "SettingsModal Button" kind=text hover=notNowMouse.containsMouse hover-fallback-base
                    Text {
                        anchors.centerIn: parent
                        text: Strings.t("Amuseic.Settings.General.ExplicitDialogNotNow")
                        font.family: Typography.fontFamily
                        font.pixelSize: 13
                        font.weight: Font.Medium
                        color: Theme.systemPrimary
                    }

                    MouseArea {
                        id: notNowMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: modal.dismissed()
                    }
                }

                // @style Button.primary hover=installMouse.containsMouse pressed=installMouse.pressed radius-cap height=min:32,max:38 morph morph-ms=160
                Rectangle {
                    Layout.fillWidth: true
                    Layout.preferredHeight: 36
                    radius: Theme.radiusMd
                    color: installMouse.pressed
                        ? Qt.darker(Theme.accentColor, 1.15)
                        : (installMouse.containsMouse ? Qt.darker(Theme.accentColor, 1.08) : Theme.accentColor)
                    border.width: 0
                    border.color: "transparent"

                    // @style Button.primary kind=text hover=installMouse.containsMouse hover-fallback-base
                    Text {
                        anchors.centerIn: parent
                        text: Strings.t("Amuseic.Settings.Updates.InstallAndRestartBtn")
                        font.family: Typography.fontFamily
                        font.pixelSize: 13
                        font.weight: Font.DemiBold
                        color: "#ffffff"
                    }

                    MouseArea {
                        id: installMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: {
                            if (modal.appBridge) modal.appBridge.install_available_update()
                        }
                    }
                }
            }
        }
    }
}
