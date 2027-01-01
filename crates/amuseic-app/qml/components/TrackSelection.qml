import QtQuick
import QtQuick.Layouts
import QtQuick.Window
import "../singletons"

// Owner sets tracks and passes this object to each TrackRow's selection.
Item {
    id: root
    visible: false
    width: 0
    height: 0

    property var tracks: []
    property bool dragEnabled: true
    // Select All uses this list when the last clicked one is not on screen.
    property bool isPageList: false
    readonly property bool onScreen: parent !== null && parent.visible && tracks.length > 0
    property bool dragging: false
    property var indices: []
    property int anchor: -1
    property var _previousTracks: []

    onTracksChanged: {
        followTracks(_previousTracks)
        _previousTracks = tracks
    }
    onIndicesChanged: publish()
    Component.onCompleted: if (isPageList) Router.pageSelections = Router.pageSelections.concat([root])
    Component.onDestruction: {
        if (isPageList) Router.pageSelections = Router.pageSelections.filter(s => s !== root)
        if (Router.selectionOwner === root) Router.bridge.publish_selection("[]")
    }

    // Pages stay loaded after navigation, so a selection could outlive its view.
    Connections {
        target: Router
        function onCurrentPathChanged() { root.clear() }
    }

    function publish() {
        if (root.indices.length > 0) Router.selectionOwner = root
        else if (Router.selectionOwner !== root) return
        Router.bridge.publish_selection(JSON.stringify(selectedTracks().map(t => t.id || "")))
    }

    function isSelected(i) {
        return root.indices.indexOf(i) >= 0
    }

    function clear() {
        root.indices = []
        root.anchor = -1
    }

    // Selects the same songs in the new list. A playlist can hold a song more than once.
    function followTracks(before) {
        if (root.indices.length === 0 || Router.selectionOwner !== root) {
            clear()
            return
        }
        const keysOf = list => {
            const seen = new Map()
            return Array.from(list || [], track => {
                const id = (track && track.id) || ""
                const copy = seen.get(id) || 0
                seen.set(id, copy + 1)
                return id ? copy + ":" + id : ""
            })
        }
        const oldKeys = keysOf(before)
        const newIndex = new Map(keysOf(root.tracks).map((key, i) => [key, i]))
        newIndex.delete("")
        const follow = i => newIndex.has(oldKeys[i]) ? newIndex.get(oldKeys[i]) : -1
        root.anchor = follow(root.anchor)
        root.indices = root.indices.map(follow).filter(i => i >= 0)
    }

    function select(i, modifiers) {
        if ((modifiers & (Qt.ControlModifier | Qt.MetaModifier)) !== 0) {
            const out = root.indices.slice()
            const at = out.indexOf(i)
            if (at >= 0) out.splice(at, 1)
            else out.push(i)
            root.indices = out
            root.anchor = i
            return
        }
        if ((modifiers & Qt.ShiftModifier) && root.anchor >= 0) {
            const lo = Math.min(root.anchor, i)
            const hi = Math.max(root.anchor, i)
            const out = []
            for (let k = lo; k <= hi; k++) out.push(k)
            root.indices = out
            return
        }
        root.anchor = i
        root.indices = [i]
    }

    function selectAll() {
        root.indices = Array.from(root.tracks, (_, i) => i)
        if (root.anchor < 0) root.anchor = 0
    }

    function selectedTracks() {
        const sorted = root.indices.slice().sort((a, b) => a - b)
        const out = []
        for (let k = 0; k < sorted.length; k++) {
            const t = root.tracks[sorted[k]]
            if (typeof t !== "undefined") out.push(t)
        }
        return out
    }

    function contextPayload(rowIndex, trackData) {
        if (!isSelected(rowIndex)) select(rowIndex, 0)
        if (root.indices.length > 1) {
            return Object.assign({}, trackData, { selected_tracks: selectedTracks() })
        }
        return trackData
    }

    function beginDrag(rowIndex, sceneX, sceneY) {
        if (!isSelected(rowIndex)) select(rowIndex, 0)
        const list = selectedTracks()
        if (list.length === 0) return
        root.dragging = true
        ghost.tracks = list
        ghost.x = sceneX - ghost.Drag.hotSpot.x
        ghost.y = sceneY - ghost.Drag.hotSpot.y
        ghost.visible = true
        ghost.Drag.active = true
    }

    function beginTracksDrag(trackList, sceneX, sceneY) {
        if (!root.dragEnabled || !trackList || typeof trackList.length !== "number" || trackList.length === 0) return
        const out = []
        for (let i = 0; i < trackList.length; i++) {
            const t = trackList[i]
            if (!t || typeof t !== "object") continue
            out.push(Object.assign({}, t, {
                artist_name: t.artist_name || t.subtitle || ""
            }))
        }
        if (out.length === 0) return
        root.dragging = true
        ghost.tracks = out
        ghost.x = sceneX - ghost.Drag.hotSpot.x
        ghost.y = sceneY - ghost.Drag.hotSpot.y
        ghost.visible = true
        ghost.Drag.active = true
    }

    function moveDrag(sceneX, sceneY) {
        ghost.x = sceneX - ghost.Drag.hotSpot.x
        ghost.y = sceneY - ghost.Drag.hotSpot.y
    }

    function endDrag() {
        if (ghost.Drag.active) {
            ghost.Drag.drop()
            ghost.Drag.active = false
        }
        root.dragging = false
        ghost.visible = false
        ghost.tracks = []
    }

    Rectangle {
        id: ghost
        parent: root.Window.contentItem
        z: 100000
        visible: false
        width: 260
        height: 52
        radius: 8
        color: Theme.isDark ? "#eb26262a" : "#ebf5f5f7"
        border.width: 1
        border.color: Theme.accentColor
        property var tracks: []
        Drag.keys: ["amuseic-tracks"]
        Drag.hotSpot.x: 20
        Drag.hotSpot.y: height / 2

        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 8
            anchors.rightMargin: 8
            spacing: 10

            ArtworkImage {
                Layout.preferredWidth: 38
                Layout.preferredHeight: 38
                Layout.alignment: Qt.AlignVCenter
                cornerRadius: 6
                sourceUrl: (ghost.tracks.length > 0 && ghost.tracks[0].artwork_url) || ""
            }

            ColumnLayout {
                Layout.fillWidth: true
                Layout.alignment: Qt.AlignVCenter
                spacing: 1

                Text {
                    Layout.fillWidth: true
                    text: (ghost.tracks.length > 0 && ghost.tracks[0].title) || ""
                    elide: Text.ElideRight
                    font.family: Typography.fontFamily
                    font.pixelSize: Typography.bodySize
                    font.weight: Font.Medium
                    color: Theme.systemPrimary
                }

                Text {
                    Layout.fillWidth: true
                    text: (ghost.tracks.length > 0 && ghost.tracks[0].artist_name) || ""
                    elide: Text.ElideRight
                    font.family: Typography.fontFamily
                    font.pixelSize: Typography.calloutSize
                    color: Theme.systemSecondary
                }
            }
        }

        Rectangle {
            id: countBadge
            visible: ghost.tracks.length > 1
            anchors.right: parent.right
            anchors.top: parent.top
            anchors.rightMargin: -5
            anchors.topMargin: -5
            width: Math.max(18, countText.implicitWidth + 8)
            height: 18
            radius: 9
            color: Theme.systemRed

            Text {
                id: countText
                anchors.centerIn: parent
                text: String(ghost.tracks.length)
                font.family: Typography.fontFamily
                font.pixelSize: 11
                font.weight: Font.DemiBold
                color: "#ffffff"
            }
        }
    }
}
