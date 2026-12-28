import QtQuick
import QtQuick.Controls
import QtQuick.Dialogs
import QtQuick.Layouts
import "../singletons"
import "../components"

// @slot EditSongInfoModal
Item {
    id: modal
    property bool isOpen: false
    property Item backdropSource: null
    property bool busy: false
    // Set while tags missing from tagsJson are on their way.
    property bool loading: false
    // Tags of the open songs as a JSON array. Songs lack some tags until those have loaded.
    property string tagsJson: ""
    property string currentCover: ""
    // Apple Music's own cover, when the open songs have another one.
    property string catalogCover: ""
    // {text, from_apple_music} of the one open song, once lyricsRequested was answered.
    property string lyricsJson: ""
    // {cover, file} once coverFileRequested was answered.
    property string coverFileJson: ""
    property string errorKey: ""
    // Songs loaded so far, or saved before an error, out of progressTotal.
    property int progressDone: 0
    property int progressTotal: 0
    // (field, typed) => names from the library
    property var suggest: (field, typed) => []
    // (toolJson, songsJson) => JSON of AppBridge.apply_title_tool
    property var titleTool: (tool, songs) => "{}"
    // () => JSON of AppBridge.clipboard_cover
    property var clipboardCover: () => "{}"

    readonly property var songs: tagsJson.length > 0 ? JSON.parse(tagsJson) : []
    readonly property bool loaded: songs.length > 0
    readonly property bool several: songs.length > 1
    readonly property bool canSave: loaded && !busy && (several ? titlesFilled : titleField.text.trim().length > 0)
    property bool titlesFilled: true
    property bool compilation: false
    property bool compilationEdited: false
    // The new cover: a local image, or catalogCover to go back to it.
    property string pickedCover: ""
    property string pasteErrorKey: ""
    onPickedCoverChanged: pasteErrorKey = ""
    readonly property string shownCover: pickedCover.length > 0 ? pickedCover : currentCover
    // File URL of the shown cover, or empty until it has been downloaded.
    readonly property string coverDragUrl: {
        if (shownCover.startsWith("file:")) return shownCover
        const ready = coverFileJson.length > 0 ? JSON.parse(coverFileJson) : {}
        return ready.cover === shownCover ? ready.file : ""
    }
    property bool draggingCover: false
    readonly property bool restoresCover: pickedCover.length > 0 && pickedCover === catalogCover

    readonly property var lyrics: lyricsJson.length > 0 ? JSON.parse(lyricsJson) : null
    property string activeTab: "details"
    property bool lyricsOpen: false
    property bool lyricsAsked: false
    // What Cancel in the lyrics tab goes back to.
    property string lyricsBefore: ""

    property string openTool: ""
    property string toolMessage: ""
    property var undoStack: []

    property Item suggestField: null
    property var suggestions: []
    property int suggestionIndex: -1

    readonly property var tabs: several ? [
        { id: "details", label: Strings.t("Amuseic.PlaylistEditor.TabDetails") },
        { id: "artwork", label: Strings.t("Amuseic.EditInfo.TabArtwork") },
        { id: "songs", label: Strings.t("ASE.Web.Music.SideBar.Songs") }
    ] : [
        { id: "details", label: Strings.t("Amuseic.PlaylistEditor.TabDetails") },
        { id: "artwork", label: Strings.t("Amuseic.EditInfo.TabArtwork") },
        { id: "lyrics", label: Strings.t("ASE.Web.Music.MediaComponents.Lyrics.Header") }
    ]

    readonly property string headerTitle: {
        if (several) {
            if (albumField.text.trim().length > 0) return albumField.text.trim()
            return Strings.plural("Amuseic.Detail.Duration.Song", songs.length)
        }
        return titleField.text.trim().length > 0 ? titleField.text.trim() : Strings.t("Amuseic.EditInfo.Header")
    }

    readonly property string headerArtist: artistField.text.trim()
    readonly property string headerAlbum: several
        ? Strings.plural("Amuseic.Detail.Duration.Song", songs.length)
        : albumField.text.trim()

    signal saveRequested(string editedJson, string cover, string lyrics)
    signal lyricsRequested()
    signal coverFileRequested(string cover)
    signal closed()

    onLyricsOpenChanged: {
        if (lyricsOpen && activeTab !== "lyrics") activeTab = "lyrics"
        else if (!lyricsOpen && activeTab === "lyrics") activeTab = "details"
    }

    // Fills in what has loaded and keeps what was already edited.
    onSongsChanged: {
        if (songs.length === 0) {
            reset()
            return
        }
        for (const field of textFields.concat(numberFields)) {
            const values = songs.map(song => song[field.tag])
            const same = values.every(value => value === values[0])
            const value = numberFields.includes(field) ? numberText(values[0]) : values[0]
            field.load(same ? value : undefined, !values.includes(undefined))
        }
        if (!compilationEdited) compilation = songs.every(song => song.compilation)
        if (songs.length > 1) loadRows()
        checkTitles()
    }

    onLyricsChanged: {
        if (!lyrics) return
        lyricsField.load(lyrics.text, true)
        lyricsBefore = lyricsField.text
    }

    function reset() {
        pickedCover = ""
        pasteErrorKey = ""
        activeTab = "details"
        lyricsOpen = false
        lyricsAsked = false
        lyricsField.clear()
        openTool = ""
        toolMessage = ""
        undoStack = []
        tracklistInput.text = ""
        compilation = false
        compilationEdited = false
        rows.clear()
        for (const field of textFields.concat(numberFields)) field.clear()
    }

    function loadRows() {
        songs.forEach((song, i) => {
            const number = numberText(song.track_number)
            const row = rows.get(i)
            if (!row) {
                rows.append({ title: song.title, number: number, oldTitle: song.title, oldNumber: number })
                return
            }
            if (row.oldTitle === song.title && row.oldNumber === number) return
            undoStack = []
            rows.set(i, {
                title: row.title === row.oldTitle ? song.title : row.title,
                number: row.number === row.oldNumber ? number : row.number,
                oldTitle: song.title,
                oldNumber: number
            })
        })
    }

    readonly property var textFields: [titleField, artistField, albumField, albumArtistField, composerField, genreField, commentField]
    readonly property var numberFields: [yearField, trackNumberField, trackCountField, discNumberField, discCountField]
    readonly property string openToolLabel: (tools.find(tool => tool.id === openTool) || { label: "" }).label
    readonly property var tools: [
        { id: "number_from_title", label: Strings.t("Amuseic.EditInfo.Tool.NumberFromTitle") },
        { id: "title_case", label: Strings.t("Amuseic.EditInfo.Tool.TitleCase") },
        { id: "remove_download_id", label: Strings.t("Amuseic.EditInfo.Tool.RemoveDownloadId") },
        { id: "find_replace", label: Strings.t("Amuseic.EditInfo.Tool.FindReplace"), asks: true },
        { id: "remove_word", label: Strings.t("Amuseic.EditInfo.Tool.RemoveWord"), asks: true },
        { id: "add_to_end", label: Strings.t("Amuseic.EditInfo.Tool.AddToEnd"), asks: true },
        { id: "tracklist", label: Strings.t("Amuseic.EditInfo.Tool.Tracklist"), asks: true }
    ]

    ListModel { id: rows }

    readonly property int fieldHeight: 28
    readonly property int numberWidth: Math.round(50 * Typography.fontScale)
    readonly property int songRowSpacing: 5
    readonly property int discHeaderHeight: 24
    // Disc number for each song that starts a disc, else 0. Empty when all are on one disc.
    readonly property var discStarts: {
        const discs = songs.map(song => song.disc_number || 1)
        if (discs.every(disc => disc === discs[0])) return []
        return discs.map((disc, i) => disc === discs[i - 1] ? 0 : disc)
    }
    // Follows the song count, so the song list scrolls only when the window is too short.
    readonly property int severalHeight: Math.max(620, 246 + rows.count * (fieldHeight + songRowSpacing)
        + discStarts.filter(disc => disc > 0).length * (discHeaderHeight + 2))

    function numberText(value) {
        return value > 0 ? String(value) : ""
    }

    function checkTitles() {
        let filled = true
        for (let i = 0; i < rows.count; i++) filled = filled && rows.get(i).title.trim().length > 0
        titlesFilled = filled
    }

    function open() {
        isOpen = true
    }

    function close() {
        for (const field of textFields.concat(numberFields)) field.input.focus = false
        hideSuggestions()
        toolMenu.close()
        lyricsOpen = false
        activeTab = "details"
        isOpen = false
        closed()
    }

    // Escape reverts the Lyrics tab first, then closes the dialog.
    function requestClose() {
        if (toolMenu.visible) toolMenu.close()
        else if (lyricsOpen) cancelLyrics()
        else close()
    }

    function selectTab(tabId) {
        hideSuggestions()
        if (tabId === "lyrics") {
            openLyrics()
            return
        }
        lyricsOpen = false
        activeTab = tabId
    }

    function save() {
        if (!canSave) return
        const shared = {}
        for (const field of textFields) if (field.edited) shared[field.tag] = field.text
        for (const field of numberFields) if (field.edited) shared[field.tag] = Number(field.text)
        if (compilationEdited) shared.compilation = compilation
        const edited = songs.map((song, i) => {
            if (!several) return Object.assign({}, song, shared)
            const row = rows.get(i)
            return Object.assign({}, song, shared, { title: row.title, track_number: Number(row.number) })
        })
        saveRequested(JSON.stringify(edited), pickedCover, lyricsField.text)
        close()
    }

    function setRows(values) {
        for (let i = 0; i < values.length; i++) rows.set(i, values[i])
        checkTitles()
    }

    function runTool(request) {
        const before = []
        for (let i = 0; i < rows.count; i++) before.push({ title: rows.get(i).title, number: rows.get(i).number })
        const input = before.map(row => ({ title: row.title, track_number: Number(row.number) }))
        const result = JSON.parse(titleTool(JSON.stringify(request), JSON.stringify(input)))
        if (result.bad_line !== undefined) {
            toolMessage = Strings.t("Amuseic.EditInfo.Tool.BadLine", { line: result.bad_line })
            return
        }
        const problems = []
        if (request.tool === "tracklist" && result.listed !== rows.count)
            problems.push(Strings.t("Amuseic.EditInfo.Tool.CountDiffers", { listed: result.listed, songs: rows.count }))
        if (result.unmatched.length > 0)
            problems.push(Strings.t("Amuseic.EditInfo.Tool.Unmatched", { titles: result.unmatched.join(", ") }))
        toolMessage = problems.join("\n")
        undoStack = undoStack.concat([before])
        setRows(result.songs.map(song => ({ title: song.title, number: numberText(song.track_number) })))
    }

    function undoTool() {
        toolMessage = ""
        setRows(undoStack[undoStack.length - 1])
        undoStack = undoStack.slice(0, -1)
    }

    function chooseTool(tool) {
        toolMessage = ""
        if (!tool.asks) {
            openTool = ""
            runTool({ tool: tool.id })
            return
        }
        openTool = openTool === tool.id ? "" : tool.id
        toolText.input.text = ""
        replaceText.input.text = ""
    }

    function applyTextTool() {
        const text = toolText.text
        if (text.length === 0) return
        if (openTool === "find_replace") runTool({ tool: openTool, find: text, replace: replaceText.text })
        else if (openTool === "remove_word") runTool({ tool: openTool, word: text })
        else if (openTool === "add_to_end") runTool({ tool: openTool, text: text })
    }

    function showSuggestions(field) {
        suggestions = suggest(field.tag, field.input.text)
        suggestionIndex = -1
        suggestField = field
    }

    function hideSuggestions() {
        suggestField = null
        suggestions = []
    }

    function acceptSuggestion(index) {
        suggestField.input.text = suggestions[index]
        hideSuggestions()
    }

    function suggestionKey(event) {
        const count = suggestions.length
        if (count === 0) return
        if (event.key === Qt.Key_Down) suggestionIndex = (suggestionIndex + 1) % count
        else if (event.key === Qt.Key_Up) suggestionIndex = suggestionIndex > 0 ? suggestionIndex - 1 : count - 1
        else if (event.key === Qt.Key_Escape) hideSuggestions()
        else if (suggestionIndex >= 0 && (event.key === Qt.Key_Return || event.key === Qt.Key_Enter || event.key === Qt.Key_Tab)) acceptSuggestion(suggestionIndex)
        else return
        event.accepted = event.key !== Qt.Key_Tab
    }

    function openLyrics() {
        lyricsBefore = lyricsField.text
        activeTab = "lyrics"
        lyricsOpen = true
        if (lyrics || (lyricsAsked && errorKey.length === 0)) {
            if (lyricsInput.enabled) lyricsInput.forceActiveFocus()
            return
        }
        lyricsAsked = true
        lyricsRequested()
    }

    function cancelLyrics() {
        lyricsInput.text = lyricsBefore
        lyricsOpen = false
        activeTab = "details"
    }

    function isCoverFile(urls) {
        return urls.length === 1 && /^file:.*\.(png|jpe?g)$/i.test(String(urls[0]))
    }

    function pasteCover() {
        const result = JSON.parse(clipboardCover())
        pasteErrorKey = result.error || ""
        if (result.cover) pickedCover = result.cover
    }

    function pickCover() {
        if (coverDialog.item) coverDialog.item.open()
        else coverDialog.active = true
    }

    Loader {
        id: coverDialog
        active: false
        sourceComponent: FileDialog {
            title: Strings.t("Amuseic.EditInfo.ChangeCover")
            nameFilters: ["PNG, JPEG (*.png *.jpg *.jpeg)"]
            onAccepted: modal.pickedCover = String(selectedFile)
        }
        onLoaded: item.open()
    }

    // The form gets its size from the songs, so it waits for them instead of growing on screen.
    readonly property bool showsForm: isOpen && (loaded || errorKey.length > 0)

    visible: opacity > 0.01
    opacity: showsForm ? 1.0 : 0.0
    enabled: isOpen
    anchors.fill: parent
    z: Theme.zModal + 3

    Behavior on opacity {
        NumberAnimation { duration: Theme.reducedMotion ? 0 : 150; easing.type: Easing.OutQuad }
    }

    component FieldLabel: Text {
        Layout.alignment: Qt.AlignRight | Qt.AlignVCenter
        Layout.preferredWidth: 126
        horizontalAlignment: Text.AlignRight
        elide: Text.ElideRight
        font.family: Typography.fontFamily
        font.pixelSize: Typography.bodySize
        color: Theme.systemSecondary
    }

    component FieldBox: Rectangle {
        id: fieldBox
        property string tag: ""
        property Item input: null
        property string loadedText: ""
        // Set when the open songs have different values; the field stays empty then.
        property bool mixed: false
        // Clear until the tag has loaded.
        property bool known: true
        property bool multiline: false
        readonly property string text: input ? input.text : ""
        readonly property bool edited: text !== loadedText

        function load(value, isKnown) {
            const typed = edited ? input.text : null
            const cursor = input.cursorPosition
            known = isKnown
            mixed = isKnown && value === undefined
            input.text = value === undefined || !isKnown ? "" : value
            // Read back, since the input may normalise what it was given.
            loadedText = input.text
            if (typed === null) return
            input.text = typed
            input.cursorPosition = cursor
        }

        function clear() {
            input.text = ""
            loadedText = ""
        }

        implicitHeight: modal.fieldHeight
        radius: 3
        color: Theme.isDark ? "#1a000000" : "#ffffff"
        border.width: (input && input.activeFocus) ? 1.5 : 1
        border.color: (input && input.activeFocus)
            ? Theme.accentColor
            : (Theme.isDark ? "#2effffff" : "#26000000")

        Text {
            anchors.left: parent.left
            anchors.leftMargin: 7
            anchors.verticalCenter: fieldBox.multiline ? undefined : parent.verticalCenter
            anchors.top: fieldBox.multiline ? parent.top : undefined
            anchors.topMargin: fieldBox.multiline ? 5 : 0
            visible: (fieldBox.mixed || !fieldBox.known) && !fieldBox.edited
            text: fieldBox.known ? Strings.t("Amuseic.EditInfo.Mixed") : "…"
            font.family: Typography.fontFamily
            font.pixelSize: Typography.bodySize
            color: Theme.systemTertiary
        }
    }

    component LineField: FieldBox {
        id: lineField
        property string label: ""
        property bool suggests: false
        property var submit: modal.save
        property alias value: lineInput.text
        property alias validator: lineInput.validator
        property alias horizontalAlignment: lineInput.horizontalAlignment
        input: lineInput
        Layout.fillWidth: true

        TextInput {
            id: lineInput
            anchors.fill: parent
            anchors.leftMargin: 7
            anchors.rightMargin: 7
            verticalAlignment: TextInput.AlignVCenter
            activeFocusOnTab: true
            selectByMouse: true
            enabled: !modal.busy
            font.family: Typography.fontFamily
            font.pixelSize: Typography.bodySize
            color: Theme.systemPrimary
            selectionColor: Theme.accentColor
            selectedTextColor: "#ffffff"
            clip: true
            Accessible.name: lineField.label
            onAccepted: lineField.submit()
            onTextEdited: if (lineField.suggests) modal.showSuggestions(lineField)
            onActiveFocusChanged: if (!activeFocus && modal.suggestField === lineField) modal.hideSuggestions()
            Keys.onShortcutOverride: event => event.accepted = event.key === Qt.Key_Escape && modal.suggestions.length > 0
            Keys.onPressed: event => modal.suggestionKey(event)
        }
    }

    component NumberField: LineField {
        Layout.fillWidth: false
        Layout.preferredWidth: modal.numberWidth
        horizontalAlignment: TextInput.AlignHCenter
        validator: RegularExpressionValidator { regularExpression: /[0-9]{0,4}/ }
    }

    // Lets the cover be dragged out of the app as a file.
    component CoverMouse: MouseArea {
        id: coverMouse
        required property Item cover
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        drag.target: modal.coverDragUrl.length > 0 ? draggedCover : null
        onEntered: if (modal.shownCover.length > 0 && modal.coverDragUrl.length === 0) modal.coverFileRequested(modal.shownCover)
        onPressed: cover.grabToImage(result => draggedCover.Drag.imageSource = result.url, Qt.size(96, 96))

        Item {
            id: draggedCover
            Drag.active: coverMouse.drag.active
            Drag.dragType: Drag.Automatic
            Drag.supportedActions: Qt.CopyAction
            Drag.mimeData: ({ "text/uri-list": modal.coverDragUrl })
            Drag.hotSpot: Qt.point(48, 48)
            Drag.onActiveChanged: modal.draggingCover = Drag.active
        }
    }

    component PushButton: Rectangle {
        id: pushBtn
        property string label: ""
        property bool primary: false
        property bool compact: false
        signal clicked()
        implicitWidth: Math.max(compact ? 0 : 74, pushLabel.implicitWidth + (compact ? 18 : 24))
        implicitHeight: compact ? 26 : 28
        radius: 6
        opacity: enabled ? 1.0 : 0.45
        color: primary
            ? (pushMouse.pressed ? Qt.darker(Theme.accentColor, 1.12)
                : (pushMouse.containsMouse ? Qt.lighter(Theme.accentColor, 1.06) : Theme.accentColor))
            : (pushMouse.pressed ? (Theme.isDark ? "#38ffffff" : "#24000000")
                : (pushMouse.containsMouse ? (Theme.isDark ? "#2cffffff" : "#1a000000")
                    : (Theme.isDark ? "#20ffffff" : "#10000000")))
        border.width: primary ? 0 : 1
        border.color: primary ? "transparent" : (Theme.isDark ? "#1affffff" : "#14000000")
        Accessible.role: Accessible.Button
        Accessible.name: label

        Behavior on color { ColorAnimation { duration: Theme.reducedMotion ? 0 : 90 } }

        Text {
            id: pushLabel
            anchors.centerIn: parent
            text: pushBtn.label
            font.family: Typography.fontFamily
            font.pixelSize: pushBtn.compact ? Typography.subheadSize : Typography.bodySize
            font.weight: pushBtn.primary ? Font.DemiBold : Font.Medium
            color: pushBtn.primary ? "#ffffff" : Theme.systemPrimary
        }

        MouseArea {
            id: pushMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: pushBtn.enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
            onClicked: pushBtn.clicked()
        }
    }

    HoverHandler {
        blocking: true
    }

    MouseArea {
        anchors.fill: parent
        hoverEnabled: true
        preventStealing: true
        acceptedButtons: Qt.AllButtons
        onWheel: wheel => wheel.accepted = true
    }

    Rectangle {
        anchors.fill: parent
        color: "#66000000"
    }

    // Takes an image dropped anywhere on the form.
    DropArea {
        id: coverDrop
        anchors.fill: dialogCard
        enabled: modal.loaded && !modal.busy && !modal.lyricsOpen && !modal.draggingCover
        onEntered: drag => { drag.accepted = modal.isCoverFile(drag.urls) }
        onDropped: drop => {
            if (!modal.isCoverFile(drop.urls)) return
            drop.accept(Qt.CopyAction)
            modal.pickedCover = String(drop.urls[0])
        }
    }

    Item {
        id: dialogCard
        anchors.centerIn: parent
        width: Math.min(modal.several ? 600 : 540, parent.width - 48)
        height: Math.min(modal.several ? modal.severalHeight : 620, parent.height - 48)
        scale: modal.showsForm ? 1.0 : 0.97

        Behavior on scale {
            enabled: !Theme.reducedMotion
            SpringAnimation { spring: Theme.springFast; damping: Theme.dampingFast }
        }

        RectShadow {
            anchors.fill: parent
            radius: 12
            offsetY: 16
            blur: 44
            color: "#66000000"
            hollow: true
        }

        GlassBackdrop {
            anchors.fill: parent
            visible: dialogCard.visible && !Theme.increasedContrast && modal.backdropSource !== null
            sourceItem: modal.backdropSource
            live: visible
            blurStrength: Theme.effectiveGlassBlurStrength
            saturation: Theme.effectiveGlassSaturation
            cornerRadius: 12
            sourceRect: {
                const _deps = dialogCard.x + dialogCard.y + dialogCard.width + dialogCard.height + modal.width + modal.height
                if (!modal.backdropSource || modal.backdropSource.width <= 0 || modal.backdropSource.height <= 0) return Qt.rect(0, 0, 1, 1)
                const pt = dialogCard.mapToItem(modal.backdropSource, 0, 0)
                return Qt.rect(pt.x, pt.y, Math.max(1, dialogCard.width), Math.max(1, dialogCard.height))
            }
        }

        Rectangle {
            anchors.fill: parent
            radius: 12
            color: Theme.increasedContrast
                ? Theme.glassMaterialBackground
                : (Theme.isDark ? "#e8262629" : "#f2f5f5f7")
            border.width: 1
            border.color: Theme.isDark ? "#28ffffff" : "#20000000"
        }

        // Top song header band
        Item {
            id: headerBand
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            height: 98

            Rectangle {
                anchors.fill: parent
                topLeftRadius: 12
                topRightRadius: 12
                color: Theme.isDark ? "#0affffff" : "#08000000"
            }

            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                anchors.topMargin: 13
                anchors.bottomMargin: 13
                spacing: 14

                Item {
                    Layout.preferredWidth: 72
                    Layout.preferredHeight: 72

                    ArtworkImage {
                        id: headerCover
                        anchors.fill: parent
                        cornerRadius: 6
                        sourceUrl: modal.shownCover

                        Rectangle {
                            anchors.fill: parent
                            visible: coverDrop.containsDrag
                            color: "transparent"
                            radius: 8
                            border.width: 3
                            border.color: Theme.accentColor
                        }
                    }

                    Rectangle {
                        anchors.fill: parent
                        radius: 6
                        color: "transparent"
                        border.width: headerCoverMouse.containsMouse ? 2 : 1
                        border.color: headerCoverMouse.containsMouse
                            ? Theme.accentColor
                            : (Theme.isDark ? "#22ffffff" : "#18000000")
                    }

                    CoverMouse {
                        id: headerCoverMouse
                        cover: headerCover
                        onClicked: modal.selectTab("artwork")
                    }
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.alignment: Qt.AlignVCenter
                    spacing: 2

                    Text {
                        Layout.fillWidth: true
                        text: modal.headerTitle
                        textFormat: Text.PlainText
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.title2Size
                        font.weight: Font.Medium
                        color: Theme.systemPrimary
                        elide: Text.ElideRight
                    }

                    Text {
                        Layout.fillWidth: true
                        visible: text.length > 0
                        text: modal.headerArtist
                        textFormat: Text.PlainText
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.bodySize
                        color: Theme.systemSecondary
                        elide: Text.ElideRight
                    }

                    Text {
                        Layout.fillWidth: true
                        visible: text.length > 0
                        text: modal.headerAlbum
                        textFormat: Text.PlainText
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.bodySize
                        color: Theme.systemSecondary
                        elide: Text.ElideRight
                    }
                }

                Spinner {
                    visible: modal.loading && !modal.several
                    running: visible
                    Layout.preferredWidth: 16
                    Layout.preferredHeight: 16
                    Layout.alignment: Qt.AlignVCenter
                }
            }

            Rectangle {
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.bottom: parent.bottom
                height: 1
                color: Theme.navigationBorderColor
            }
        }

        // Full-width macOS segmented control
        Rectangle {
            id: tabBar
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: headerBand.bottom
            anchors.leftMargin: 16
            anchors.rightMargin: 16
            anchors.topMargin: 10
            height: 30
            radius: 6
            color: Theme.isDark ? "#18ffffff" : "#10000000"
            border.width: 1
            border.color: Theme.isDark ? "#12ffffff" : "#10000000"
            visible: modal.loaded

            RowLayout {
                anchors.fill: parent
                anchors.margins: 1
                spacing: 0

                Repeater {
                    model: modal.tabs
                    Item {
                        id: segItem
                        required property int index
                        required property var modelData
                        readonly property bool selected: modal.activeTab === modelData.id
                        readonly property bool prevSelected: index > 0 && modal.activeTab === modal.tabs[index - 1].id
                        Layout.fillWidth: true
                        Layout.fillHeight: true

                        Rectangle {
                            visible: segItem.index > 0 && !segItem.selected && !segItem.prevSelected
                            anchors.left: parent.left
                            anchors.verticalCenter: parent.verticalCenter
                            width: 1
                            height: 13
                            color: Theme.isDark ? "#22ffffff" : "#1c000000"
                        }

                        Rectangle {
                            anchors.fill: parent
                            radius: 5
                            color: segItem.selected
                                ? Theme.accentColor
                                : (segMouse.containsMouse ? (Theme.isDark ? "#14ffffff" : "#0c000000") : "transparent")
                            Behavior on color { ColorAnimation { duration: Theme.reducedMotion ? 0 : 90 } }

                            Text {
                                anchors.centerIn: parent
                                text: segItem.modelData.label
                                font.family: Typography.fontFamily
                                font.pixelSize: Typography.bodySize
                                font.weight: segItem.selected ? Font.DemiBold : Font.Medium
                                color: segItem.selected ? "#ffffff" : Theme.systemPrimary
                            }

                            MouseArea {
                                id: segMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: modal.selectTab(segItem.modelData.id)
                            }
                        }
                    }
                }
            }
        }

        // Tab content area
        Item {
            id: tabStack
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: tabBar.bottom
            anchors.bottom: footerBar.top
            anchors.topMargin: 12
            anchors.bottomMargin: 8
            visible: modal.loaded

            // DETAILS TAB
            Flickable {
                anchors.fill: parent
                visible: modal.activeTab === "details"
                contentHeight: detailsForm.implicitHeight + 8
                interactive: contentHeight > height
                clip: true
                boundsBehavior: Flickable.StopAtBounds
                onContentYChanged: modal.hideSuggestions()

                GridLayout {
                    id: detailsForm
                    x: 16
                    width: parent.width - 32
                    columns: 2
                    columnSpacing: 10
                    rowSpacing: 6

                    FieldLabel { visible: !modal.several; text: titleField.label }
                    LineField { id: titleField; visible: !modal.several; tag: "title"; label: Strings.t("ASE.Web.Music.Sorts.Title") }

                    FieldLabel { text: artistField.label }
                    LineField { id: artistField; suggests: true; tag: "artist"; label: Strings.t("Amuseic.Search.Kind.Artist") }

                    FieldLabel { text: albumField.label }
                    LineField { id: albumField; suggests: true; tag: "album"; label: Strings.t("Amuseic.Search.Kind.Album") }

                    FieldLabel { text: albumArtistField.label }
                    LineField { id: albumArtistField; suggests: true; tag: "album_artist"; label: Strings.t("Amuseic.EditInfo.AlbumArtist") }

                    FieldLabel { text: composerField.label }
                    LineField { id: composerField; suggests: true; tag: "composer"; label: Strings.t("Amuseic.EditInfo.Composer") }

                    FieldLabel { Layout.topMargin: 8; text: genreField.label }
                    LineField { id: genreField; Layout.topMargin: 8; suggests: true; tag: "genre"; label: Strings.t("Amuseic.EditInfo.Genre") }

                    FieldLabel { text: yearField.label }
                    NumberField {
                        id: yearField
                        Layout.preferredWidth: 68
                        horizontalAlignment: TextInput.AlignLeft
                        tag: "year"
                        label: Strings.t("Amuseic.EditInfo.Year")
                    }

                    FieldLabel { text: modal.several ? trackCountField.label : trackNumberField.label }
                    RowLayout {
                        spacing: 6
                        NumberField { id: trackNumberField; visible: !modal.several; tag: "track_number"; label: Strings.t("Amuseic.EditInfo.Track") }
                        Text {
                            visible: !modal.several
                            text: "/"
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: Theme.systemSecondary
                        }
                        NumberField { id: trackCountField; tag: "track_count"; label: Strings.t("Amuseic.EditInfo.TrackCount") }
                    }

                    FieldLabel { text: discNumberField.label }
                    RowLayout {
                        spacing: 6
                        NumberField { id: discNumberField; tag: "disc_number"; label: Strings.t("Amuseic.EditInfo.Disc") }
                        Text {
                            text: "/"
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: Theme.systemSecondary
                        }
                        NumberField { id: discCountField; tag: "disc_count"; label: Strings.t("Amuseic.EditInfo.DiscCount") }
                    }

                    Item { Layout.preferredWidth: 126; Layout.preferredHeight: 22 }
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 7

                        Rectangle {
                            width: 15
                            height: 15
                            radius: 4
                            color: modal.compilation
                                ? Theme.accentColor
                                : (Theme.isDark ? "#24ffffff" : "#14000000")
                            border.width: modal.compilation ? 0 : 1
                            border.color: Theme.isDark ? "#33ffffff" : "#28000000"

                            SvgIcon {
                                anchors.centerIn: parent
                                visible: modal.compilation
                                width: 10
                                height: 10
                                iconWidth: 10
                                iconHeight: 10
                                source: "qrc:/icons/status/checkmark.svg"
                                iconColor: "#ffffff"
                            }

                            MouseArea {
                                anchors.fill: parent
                                enabled: !modal.busy
                                cursorShape: Qt.PointingHandCursor
                                onClicked: {
                                    modal.compilation = !modal.compilation
                                    modal.compilationEdited = true
                                }
                            }
                        }

                        Text {
                            Layout.fillWidth: true
                            text: Strings.t("Amuseic.EditInfo.Compilation")
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: Theme.systemPrimary
                            elide: Text.ElideRight

                            MouseArea {
                                anchors.fill: parent
                                enabled: !modal.busy
                                cursorShape: Qt.PointingHandCursor
                                onClicked: {
                                    modal.compilation = !modal.compilation
                                    modal.compilationEdited = true
                                }
                            }
                        }
                    }

                    FieldLabel {
                        Layout.alignment: Qt.AlignRight | Qt.AlignTop
                        Layout.topMargin: 12
                        text: Strings.t("Amuseic.EditInfo.Comment")
                    }
                    FieldBox {
                        id: commentField
                        Layout.topMargin: 8
                        Layout.fillWidth: true
                        tag: "comment"
                        input: commentInput
                        multiline: true
                        implicitHeight: Math.max(54, commentInput.implicitHeight + 10)

                        TextEdit {
                            id: commentInput
                            anchors.fill: parent
                            anchors.leftMargin: 7
                            anchors.rightMargin: 7
                            anchors.topMargin: 5
                            anchors.bottomMargin: 5
                            activeFocusOnTab: true
                            selectByMouse: true
                            enabled: !modal.busy
                            textFormat: TextEdit.PlainText
                            wrapMode: TextEdit.Wrap
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: Theme.systemPrimary
                            selectionColor: Theme.accentColor
                            selectedTextColor: "#ffffff"
                            clip: true
                            Accessible.name: Strings.t("Amuseic.EditInfo.Comment")
                        }
                    }
                }
            }

            // ARTWORK TAB
            Item {
                id: artworkTab
                // Leaves room for the buttons and a line of error text.
                readonly property real coverSize: Math.min(width - 32, height - 80)
                anchors.fill: parent
                visible: modal.activeTab === "artwork"

                ColumnLayout {
                    anchors.centerIn: parent
                    spacing: 16

                    Item {
                        Layout.alignment: Qt.AlignHCenter
                        Layout.preferredWidth: artworkTab.coverSize
                        Layout.preferredHeight: artworkTab.coverSize

                        RectShadow {
                            anchors.fill: parent
                            radius: 8
                            offsetY: 8
                            blur: 24
                            color: Theme.isDark ? "#59000000" : "#26000000"
                            hollow: true
                        }

                        ArtworkImage {
                            id: artworkCover
                            anchors.fill: parent
                            cornerRadius: 8
                            sourceUrl: modal.shownCover
                        }

                        Rectangle {
                            anchors.fill: parent
                            radius: 8
                            color: "transparent"
                            border.width: 1
                            border.color: Theme.isDark ? "#24ffffff" : "#18000000"
                        }

                        CoverMouse {
                            cover: artworkCover
                            enabled: !modal.busy
                            onClicked: modal.pickCover()
                        }
                    }

                    RowLayout {
                        Layout.alignment: Qt.AlignHCenter
                        spacing: 8

                        PushButton {
                            label: Strings.t("Amuseic.EditInfo.ChangeCover")
                            enabled: !modal.busy
                            onClicked: modal.pickCover()
                        }

                        PushButton {
                            label: Strings.t("Amuseic.EditInfo.PasteCover")
                            enabled: !modal.busy
                            onClicked: modal.pasteCover()
                        }

                        PushButton {
                            label: Strings.t("Amuseic.EditInfo.RevertCover")
                            visible: modal.catalogCover.length > 0 && !modal.restoresCover
                            enabled: !modal.busy
                            onClicked: modal.pickedCover = modal.catalogCover
                        }
                    }

                    Text {
                        Layout.alignment: Qt.AlignHCenter
                        visible: modal.pasteErrorKey.length > 0
                        text: visible ? Strings.t(modal.pasteErrorKey) : ""
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.subheadSize
                        color: Theme.systemRed
                    }
                }
            }

            // LYRICS TAB (single song)
            ColumnLayout {
                anchors.fill: parent
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                visible: !modal.several && modal.activeTab === "lyrics"
                spacing: 8

                FieldBox {
                    id: lyricsField
                    input: lyricsInput
                    multiline: true
                    Layout.fillWidth: true
                    Layout.fillHeight: true

                    Flickable {
                        id: lyricsScroll
                        anchors.fill: parent
                        anchors.margins: 1
                        contentHeight: lyricsInput.height
                        clip: true
                        boundsBehavior: Flickable.StopAtBounds

                        TextEdit {
                            id: lyricsInput
                            width: lyricsScroll.width
                            height: Math.max(implicitHeight, lyricsScroll.height)
                            leftPadding: 8
                            rightPadding: 8
                            topPadding: 6
                            bottomPadding: 6
                            activeFocusOnTab: true
                            selectByMouse: true
                            enabled: !modal.busy && modal.lyrics !== null
                            textFormat: TextEdit.PlainText
                            wrapMode: TextEdit.Wrap
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: Theme.systemPrimary
                            selectionColor: Theme.accentColor
                            selectedTextColor: "#ffffff"
                            Accessible.name: Strings.t("ASE.Web.Music.MediaComponents.Lyrics.Header")
                            onEnabledChanged: if (enabled && modal.lyricsOpen) forceActiveFocus()
                            onCursorRectangleChanged: {
                                if (!activeFocus) return
                                const bottom = cursorRectangle.y + cursorRectangle.height + bottomPadding
                                if (cursorRectangle.y < lyricsScroll.contentY) lyricsScroll.contentY = Math.max(0, cursorRectangle.y - topPadding)
                                else if (bottom > lyricsScroll.contentY + lyricsScroll.height) lyricsScroll.contentY = bottom - lyricsScroll.height
                            }
                        }
                    }

                    Text {
                        x: 9
                        y: 7
                        visible: modal.lyrics !== null && lyricsInput.text.length === 0
                        text: Strings.t("Amuseic.EditInfo.NoLyrics")
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.bodySize
                        color: Theme.systemTertiary
                    }

                    Spinner {
                        anchors.centerIn: parent
                        visible: modal.lyrics === null && modal.errorKey.length === 0
                        running: visible
                        width: 16
                        height: 16
                    }
                }

                Text {
                    Layout.fillWidth: true
                    visible: modal.lyrics !== null && modal.lyrics.from_apple_music
                    text: Strings.t("Amuseic.EditInfo.AppleMusicLyrics")
                    wrapMode: Text.WordWrap
                    font.family: Typography.fontFamily
                    font.pixelSize: Typography.subheadSize
                    color: Theme.systemSecondary
                }
            }

            // SONGS TAB (multi-song batch tools & track list)
            ColumnLayout {
                anchors.fill: parent
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                visible: modal.several && modal.activeTab === "songs"
                spacing: 8

                RowLayout {
                    Layout.fillWidth: true
                    spacing: 6

                    PushButton {
                        id: toolButton
                        label: Strings.t("ASE.Web.Music.Shared.Truncate.More")
                        compact: true
                        enabled: !modal.busy
                        onClicked: toolMenu.open()

                        Menu {
                            id: toolMenu
                            y: toolButton.height + 4
                            width: 220
                            padding: 6

                            background: Rectangle {
                                id: toolMenuBg
                                // @style-prop ContextMenu borderRadius
                                radius: 10
                                // @style-prop ContextMenu background
                                color: Theme.isDark ? "#2c2c30" : "#ffffff"
                                // @style-prop ContextMenu borderWidth
                                border.width: 1
                                // @style-prop ContextMenu borderColor
                                border.color: Theme.glassMaterialInnerStroke

                                // @style ContextMenu kind=shadow keep-radius
                                RectShadow {
                                    anchors.fill: parent
                                    radius: toolMenuBg.radius
                                    hollow: true
                                    offsetY: 6
                                    blur: 20
                                    spread: 0
                                    color: Theme.isDark ? "#66000000" : "#22000000"
                                }
                            }

                            Repeater {
                                model: modal.tools
                                MenuItem {
                                    id: toolItem
                                    required property var modelData
                                    implicitWidth: toolMenu.availableWidth
                                    implicitHeight: 32
                                    padding: 0
                                    text: modelData.label
                                    onTriggered: modal.chooseTool(modelData)

                                    background: Rectangle {
                                        // @style-prop "ContextMenu > .item" borderRadius
                                        radius: 6
                                        color: toolItem.highlighted
                                            ? Theme.styleColor("ContextMenu > .item:hover", "background", Theme.systemQuinary)
                                            : "transparent"
                                    }

                                    contentItem: Text {
                                        leftPadding: 10
                                        rightPadding: 10
                                        verticalAlignment: Text.AlignVCenter
                                        text: toolItem.text
                                        elide: Text.ElideRight
                                        font.family: Typography.fontFamily
                                        font.pixelSize: Typography.bodySize
                                        color: Theme.styleColor("ContextMenu > .item", "color", Theme.systemPrimary)
                                    }
                                }
                            }
                        }
                    }

                    PushButton {
                        label: Strings.t("Amuseic.PlaylistEditor.Undo")
                        compact: true
                        visible: modal.undoStack.length > 0
                        enabled: !modal.busy
                        onClicked: modal.undoTool()
                    }
                }

                FieldLabel {
                    Layout.alignment: Qt.AlignLeft
                    visible: modal.openTool.length > 0
                    text: modal.openToolLabel
                }

                RowLayout {
                    visible: modal.openTool.length > 0 && modal.openTool !== "tracklist"
                    Layout.fillWidth: true
                    spacing: 6

                    LineField {
                        id: toolText
                        label: modal.openToolLabel
                        submit: modal.applyTextTool
                    }
                    Text {
                        visible: replaceText.visible
                        text: "→"
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.bodySize
                        color: Theme.systemSecondary
                    }
                    LineField {
                        id: replaceText
                        visible: modal.openTool === "find_replace"
                        label: toolText.label
                        submit: modal.applyTextTool
                    }
                    PushButton {
                        label: Strings.t("Amuseic.EditInfo.Tool.Apply")
                        primary: true
                        compact: true
                        enabled: !modal.busy && toolText.text.length > 0
                        onClicked: modal.applyTextTool()
                    }
                }

                ColumnLayout {
                    visible: modal.openTool === "tracklist"
                    Layout.fillWidth: true
                    spacing: 6

                    Text {
                        Layout.fillWidth: true
                        text: Strings.t("Amuseic.EditInfo.Tool.TracklistHint")
                        font.family: Typography.fontFamily
                        font.pixelSize: Typography.subheadSize
                        color: Theme.systemSecondary
                        wrapMode: Text.WordWrap
                    }

                    FieldBox {
                        id: tracklistField
                        input: tracklistInput
                        multiline: true
                        implicitHeight: Math.max(96, Math.min(140, tracklistInput.implicitHeight + 12))
                        Layout.fillWidth: true

                        TextEdit {
                            id: tracklistInput
                            anchors.fill: parent
                            anchors.leftMargin: 7
                            anchors.rightMargin: 7
                            anchors.topMargin: 5
                            anchors.bottomMargin: 5
                            activeFocusOnTab: true
                            selectByMouse: true
                            enabled: !modal.busy
                            textFormat: TextEdit.PlainText
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: Theme.systemPrimary
                            selectionColor: Theme.accentColor
                            selectedTextColor: "#ffffff"
                            clip: true
                            Accessible.name: Strings.t("Amuseic.EditInfo.Tool.Tracklist")
                        }
                    }

                    PushButton {
                        Layout.alignment: Qt.AlignRight
                        label: Strings.t("Amuseic.EditInfo.Tool.Apply")
                        primary: true
                        compact: true
                        enabled: !modal.busy && tracklistField.text.trim().length > 0
                        onClicked: modal.runTool({ tool: "tracklist", tracklist: tracklistField.text })
                    }
                }

                Text {
                    Layout.fillWidth: true
                    visible: text.length > 0
                    text: modal.toolMessage
                    textFormat: Text.PlainText
                    wrapMode: Text.WordWrap
                    font.family: Typography.fontFamily
                    font.pixelSize: Typography.subheadSize
                    color: Theme.destructiveColor
                }

                Flickable {
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    contentHeight: songRowsCol.implicitHeight + 4
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds

                    ColumnLayout {
                        id: songRowsCol
                        width: parent.width
                        spacing: modal.songRowSpacing

                        Repeater {
                            model: rows
                            delegate: ColumnLayout {
                                id: songRow
                                required property int index
                                required property string title
                                required property string number
                                required property string oldTitle
                                required property string oldNumber
                                readonly property string oldText: (oldNumber !== number ? (oldNumber || "–") + "  " : "")
                                    + (oldTitle !== title || oldNumber !== number ? oldTitle : "")
                                readonly property int startsDisc: modal.discStarts[index] || 0
                                Layout.fillWidth: true
                                spacing: 2

                                Text {
                                    // A disc typed in Details goes to every song, so the groups no longer hold.
                                    visible: songRow.startsDisc > 0 && !discNumberField.edited
                                    Layout.preferredHeight: modal.discHeaderHeight
                                    verticalAlignment: Text.AlignVCenter
                                    text: Strings.t("FUSE.Disc", { discNumber: songRow.startsDisc })
                                    font.family: Typography.fontFamily
                                    font.pixelSize: Typography.bodySize
                                    font.weight: Font.DemiBold
                                    color: Theme.systemSecondary
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 6

                                    NumberField {
                                        label: Strings.t("Amuseic.EditInfo.Track")
                                        value: songRow.number
                                        onTextChanged: if (text !== songRow.number) rows.setProperty(songRow.index, "number", text)
                                    }

                                    LineField {
                                        label: Strings.t("ASE.Web.Music.Sorts.Title")
                                        value: songRow.title
                                        onTextChanged: if (text !== songRow.title) {
                                            rows.setProperty(songRow.index, "title", text)
                                            modal.checkTitles()
                                        }
                                    }
                                }

                                Text {
                                    Layout.fillWidth: true
                                    Layout.leftMargin: modal.numberWidth + 6
                                    visible: text.length > 0
                                    text: songRow.oldText
                                    textFormat: Text.PlainText
                                    elide: Text.ElideRight
                                    font.family: Typography.fontFamily
                                    font.pixelSize: Typography.subheadSize
                                    font.strikeout: true
                                    color: Theme.systemTertiary
                                }
                            }
                        }
                    }
                }
            }
        }

        // Autocomplete dropdown
        Item {
            id: suggestionList
            readonly property point below: modal.suggestField
                ? modal.suggestField.mapToItem(dialogCard, 0, modal.suggestField.height + 3) : Qt.point(0, 0)
            visible: modal.suggestions.length > 0
            z: 2
            x: below.x
            y: below.y + height < dialogCard.height ? below.y : below.y - height - (modal.suggestField ? modal.suggestField.height : 0) - 6
            width: modal.suggestField ? modal.suggestField.width : 0
            height: suggestionColumn.implicitHeight + 6

            RectShadow {
                anchors.fill: parent
                radius: 6
                offsetY: 6
                blur: 18
                color: "#44000000"
                hollow: true
            }

            Rectangle {
                anchors.fill: parent
                radius: 6
                color: Theme.isDark ? "#f52c2c30" : "#f8ffffff"
                border.width: 1
                border.color: Theme.navigationBorderColor
            }

            Column {
                id: suggestionColumn
                x: 3
                y: 3
                width: parent.width - 6

                Repeater {
                    model: modal.suggestions
                    Rectangle {
                        id: suggestion
                        required property int index
                        required property string modelData
                        width: suggestionColumn.width
                        height: 28
                        radius: 4
                        color: index === modal.suggestionIndex ? Theme.accentColor : "transparent"
                        Accessible.role: Accessible.ListItem
                        Accessible.name: modelData

                        Text {
                            anchors.fill: parent
                            anchors.leftMargin: 6
                            anchors.rightMargin: 6
                            verticalAlignment: Text.AlignVCenter
                            text: suggestion.modelData
                            textFormat: Text.PlainText
                            elide: Text.ElideRight
                            font.family: Typography.fontFamily
                            font.pixelSize: Typography.bodySize
                            color: suggestion.index === modal.suggestionIndex ? "#ffffff" : Theme.systemPrimary
                        }
                        MouseArea {
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onEntered: modal.suggestionIndex = suggestion.index
                            onClicked: modal.acceptSuggestion(suggestion.index)
                        }
                    }
                }
            }
        }

        // Footer bar
        Item {
            id: footerBar
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            height: 48

            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                spacing: 8

                Spinner {
                    visible: modal.busy || (modal.loading && modal.several)
                    running: visible
                    Layout.preferredWidth: 14
                    Layout.preferredHeight: 14
                }

                Text {
                    visible: modal.loading && modal.several && modal.errorKey.length === 0
                    text: modal.progressDone + " / " + modal.progressTotal
                    font.family: Typography.fontFamily
                    font.pixelSize: Typography.subheadSize
                    color: Theme.systemSecondary
                }

                Text {
                    Layout.fillWidth: true
                    text: modal.errorKey.length > 0 ? Strings.t(modal.errorKey, { done: String(modal.progressDone), total: String(modal.progressTotal) }) : ""
                    wrapMode: Text.WordWrap
                    maximumLineCount: 2
                    elide: Text.ElideRight
                    font.family: Typography.fontFamily
                    font.pixelSize: Typography.subheadSize
                    color: Theme.destructiveColor
                }

                PushButton {
                    label: Strings.t("ASE.Web.Music.Cancel")
                    onClicked: modal.close()
                }

                PushButton {
                    label: Strings.t("Amuseic.Social.Save")
                    primary: true
                    enabled: modal.canSave
                    onClicked: modal.save()
                }
            }
        }
    }
}
