import QtQuick
import QtQuick.Layouts
import "../singletons"
import "../components"

DropArea {
    id: root
    signal songsDropped(var urls)

    function holdsFiles(urls) {
        return urls.length > 0 && urls.every(url => String(url).startsWith("file:"))
    }

    onEntered: (drag) => { drag.accepted = holdsFiles(drag.urls) }
    onDropped: (drop) => {
        if (!holdsFiles(drop.urls)) return
        drop.accept(Qt.CopyAction)
        root.songsDropped(drop.urls)
    }

    Rectangle {
        anchors.fill: parent
        visible: opacity > 0.01
        opacity: root.containsDrag ? 1.0 : 0.0
        color: Theme.isDark ? "#8c141417" : "#99f5f5f7"

        Behavior on opacity {
            NumberAnimation { duration: Theme.reducedMotion ? 0 : 140; easing.type: Easing.OutCubic }
        }

        Item {
            anchors.centerIn: parent
            width: Math.min(parent.width - 48, Math.max(240, dropCardContent.implicitWidth + 48))
            height: dropCardContent.implicitHeight + 36

            RectShadow {
                anchors.fill: parent
                radius: Theme.radiusLg
                offsetY: 10
                blur: 28
                color: Theme.isDark ? "#66000000" : "#24000000"
                hollow: true
            }

            Rectangle {
                anchors.fill: parent
                radius: Theme.radiusLg
                color: Theme.isDark ? "#eb242428" : "#f5ffffff"
                border.width: 1
                border.color: Theme.glassMaterialInnerStroke

                ColumnLayout {
                    id: dropCardContent
                    anchors.centerIn: parent
                    width: Math.min(parent.width - 40, implicitWidth)
                    spacing: 10

                    SvgIcon {
                        Layout.alignment: Qt.AlignHCenter
                        width: 26
                        height: 26
                        iconWidth: 26
                        iconHeight: 26
                        source: "qrc:/icons/actions/add-music.svg"
                        iconColor: Theme.accentColor
                    }

                    Text {
                        Layout.fillWidth: true
                        horizontalAlignment: Text.AlignHCenter
                        wrapMode: Text.WordWrap
                        text: Strings.t("Amuseic.SongUpload.Drop")
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.bodySize
                        font.weight: Font.DemiBold
                        color: Theme.systemPrimary
                    }
                }
            }
        }
    }
}
