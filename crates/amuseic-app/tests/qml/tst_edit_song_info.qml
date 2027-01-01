import QtQuick
import QtTest
import "../../qml/overlays" as Overlays

Item {
    id: harness
    width: 1000
    height: 900

    Component {
        id: formComponent
        Overlays.EditSongInfoModal {}
    }

    SignalSpy {
        id: saveSpy
        signalName: "saveRequested"
    }

    SignalSpy {
        id: requestSpy
        signalName: "lyricsRequested"
    }

    TestCase {
        id: testCase
        name: "EditSongInfo"
        when: windowShown
        property var form: null

        // Without the tags that only Apple returns, as the bridge first sends them.
        readonly property string fromLibrary: JSON.stringify([
            { title: "Eraser", artist: "Ed Sheeran", album: "÷", composer: "", genre: "Pop", track_number: 1, disc_number: 1, compilation: false },
            { title: "Perfect", artist: "Ed Sheeran", album: "÷", composer: "", genre: "Pop", track_number: 5, disc_number: 1, compilation: false }
        ])

        function init() {
            form = createTemporaryObject(formComponent, harness)
            saveSpy.target = form
            saveSpy.clear()
            form.open()
        }

        function descendants(item, matches) {
            let found = matches(item) ? [item] : []
            for (const child of item.children) found = found.concat(descendants(child, matches))
            return found
        }

        function inputShowing(text) {
            const inputs = descendants(form, item => item.cursorPosition !== undefined && item.text === text)
            verify(inputs.length > 0, "no field shows " + text)
            return inputs[0]
        }

        function test_theFormAppearsOnceItsSongsAreThere() {
            compare(form.visible, false)
            form.tagsJson = fromLibrary
            tryCompare(form, "opacity", 1)
        }

        function test_aLongWaitShowsTheFormUntilItIsCancelled() {
            form.loading = true
            compare(form.visible, false)
            tryCompare(form, "opacity", 1)
            compare(form.canSave, false)
            form.requestClose()
            tryCompare(form, "visible", false)
            form.open()
            compare(form.showsForm, false)
        }

        function test_contentFitsWithoutScrolling_data() {
            return [
                { tag: "one song", count: 1, tab: "details" },
                { tag: "album details", count: 15, tab: "details" },
                { tag: "album songs", count: 15, tab: "songs" },
                { tag: "two discs", count: 15, tab: "songs", secondDiscFrom: 9 }
            ]
        }

        function test_contentFitsWithoutScrolling(data) {
            const songs = []
            for (let i = 1; i <= data.count; i++)
                songs.push({ title: "Song " + i, artist: "Artist", album: "Album", composer: "", genre: "Pop", track_number: i, disc_number: i >= data.secondDiscFrom ? 2 : 1, compilation: false })
            form.tagsJson = JSON.stringify(songs)
            tryCompare(form, "opacity", 1)
            form.selectTab(data.tab)
            wait(50)
            const lists = descendants(form, item => item.visible && item.contentHeight !== undefined && item.boundsBehavior !== undefined)
            compare(lists.length, 1)
            verify(lists[0].contentHeight > 0)
            verify(lists[0].contentHeight <= lists[0].height, lists[0].contentHeight + " in " + lists[0].height)
        }

        function discHeaders() {
            return descendants(form, item => item.visible && item.text === "FUSE.Disc").length
        }

        function test_songsAreGroupedOnlyWhenThereAreSeveralDiscs() {
            const songs = JSON.parse(fromLibrary)
            form.tagsJson = JSON.stringify(songs)
            tryCompare(form, "opacity", 1)
            form.selectTab("songs")
            compare(discHeaders(), 0)
            songs[1].disc_number = 2
            form.tagsJson = JSON.stringify(songs)
            compare(form.discStarts, [1, 2])
            compare(discHeaders(), 2)
        }

        function test_aFailedLoadShowsItsError() {
            form.errorKey = "Amuseic.EditInfo.LoadFailed"
            tryCompare(form, "opacity", 1)
        }

        function test_songsCanBeSavedWhileTagsLoad() {
            form.loading = true
            form.tagsJson = fromLibrary
            inputShowing("Eraser").text = "Eraser (Live)"
            form.save()
            compare(saveSpy.count, 1)
            const saved = JSON.parse(saveSpy.signalArguments[0][0])
            compare(saved.map(song => song.title), ["Eraser (Live)", "Perfect"])
            compare(saved.map(song => song.track_number), [1, 5])
        }

        function openOneSong() {
            form.tagsJson = JSON.stringify(JSON.parse(fromLibrary).slice(0, 1))
            requestSpy.target = form
            requestSpy.clear()
            form.openLyrics()
        }

        function lyricsInput() {
            return descendants(form, item => item.Accessible.name === "ASE.Web.Music.MediaComponents.Lyrics.Header" && item.cursorPosition !== undefined)[0]
        }

        function test_lyricsLoadOnceAndGoOutWithTheSave() {
            openOneSong()
            compare(requestSpy.count, 1)
            compare(lyricsInput().enabled, false)
            form.lyricsJson = JSON.stringify({ text: "Old words", from_apple_music: false })
            compare(lyricsInput().text, "Old words")
            compare(lyricsInput().enabled, true)
            lyricsInput().text = "New words"
            form.lyricsOpen = false
            form.openLyrics()
            compare(requestSpy.count, 1)
            compare(lyricsInput().text, "New words")
            form.save()
            compare(saveSpy.signalArguments[0][2], "New words")
        }

        function test_lyricsAreAskedForAgainOnlyAfterAnError() {
            openOneSong()
            form.requestClose()
            form.openLyrics()
            compare(requestSpy.count, 1)
            form.errorKey = "Amuseic.EditInfo.LyricsLoadFailed"
            form.lyricsOpen = false
            form.openLyrics()
            compare(requestSpy.count, 2)
        }

        function test_cancellingLyricsKeepsTheFormAndTheLastText() {
            openOneSong()
            form.lyricsJson = JSON.stringify({ text: "Old words", from_apple_music: false })
            compare(lyricsInput().activeFocus, true)
            lyricsInput().text = "Kept words"
            form.lyricsOpen = false
            form.openLyrics()
            lyricsInput().text = "Dropped words"
            form.requestClose()
            compare(form.lyricsOpen, false)
            compare(form.isOpen, true)
            compare(lyricsInput().text, "Kept words")
            form.requestClose()
            compare(form.isOpen, false)
        }

        function test_cancelKeepsLyricsThatLoadedInTheOpenPopup() {
            openOneSong()
            form.lyricsJson = JSON.stringify({ text: "Old words", from_apple_music: false })
            form.requestClose()
            compare(lyricsInput().text, "Old words")
        }

        function test_lyricsLoadedAfterCancelAreNotCleared() {
            openOneSong()
            form.requestClose()
            form.lyricsJson = JSON.stringify({ text: "Old words", from_apple_music: false })
            form.openLyrics()
            form.requestClose()
            compare(lyricsInput().text, "Old words")
        }

        function test_lyricsDoNotStayForTheNextSong() {
            openOneSong()
            form.lyricsJson = JSON.stringify({ text: "Old words", from_apple_music: false })
            lyricsInput().text = "New words"
            form.tagsJson = ""
            form.lyricsJson = ""
            form.tagsJson = JSON.stringify(JSON.parse(fromLibrary).slice(1))
            compare(form.lyricsOpen, false)
            compare(lyricsInput().text, "")
        }

        function test_aPastedTracklistDoesNotStayForTheNextAlbum() {
            form.tagsJson = fromLibrary
            inputShowing("Eraser")
            const tracklist = descendants(form, item => item.Accessible.name === "Amuseic.EditInfo.Tool.Tracklist" && item.cursorPosition !== undefined)[0]
            tracklist.text = "1. Old album"
            form.tagsJson = ""
            form.tagsJson = fromLibrary
            compare(tracklist.text, "")
        }

        function test_aCoverIsPastedFromTheClipboard() {
            form.tagsJson = fromLibrary
            form.clipboardCover = () => JSON.stringify({ cover: "file:///tmp/cover.png" })
            form.pasteCover()
            form.clipboardCover = () => JSON.stringify({ error: "Amuseic.EditInfo.NoImageToPaste" })
            form.pasteCover()
            compare(form.pasteErrorKey, "Amuseic.EditInfo.NoImageToPaste")
            compare(form.pickedCover, "file:///tmp/cover.png")
            form.save()
            compare(saveSpy.signalArguments[0][1], "file:///tmp/cover.png")
        }

        function test_onlyTheShownCoverCanBeDraggedOut() {
            form.currentCover = "https://example.com/{w}x{h}.jpg"
            compare(form.coverDragUrl, "")
            form.coverFileJson = JSON.stringify({ cover: "https://example.com/other.jpg", file: "file:///tmp/other.jpg" })
            compare(form.coverDragUrl, "")
            form.coverFileJson = JSON.stringify({ cover: form.currentCover, file: "file:///tmp/a.jpg" })
            compare(form.coverDragUrl, "file:///tmp/a.jpg")
            form.pickedCover = "file:///tmp/picked.png"
            compare(form.coverDragUrl, "file:///tmp/picked.png")
        }

        function test_onlyOneImageFileCanBeDropped_data() {
            return [
                { tag: "png", urls: ["file:///a/cover.png"], taken: true },
                { tag: "upper case jpeg", urls: ["file:///a/COVER.JPEG"], taken: true },
                { tag: "song", urls: ["file:///a/song.mp3"], taken: false },
                { tag: "two images", urls: ["file:///a.png", "file:///b.png"], taken: false },
                { tag: "web address", urls: ["https://example.com/a.png"], taken: false }
            ]
        }

        function test_onlyOneImageFileCanBeDropped(data) {
            compare(form.isCoverFile(data.urls), data.taken)
        }

        function test_aToolIsChosenFromTheSongsMenu() {
            form.titleTool = (tool, songs) => JSON.stringify({ songs: JSON.parse(songs).map(song => Object.assign(song, { title: song.title + "!" })), unmatched: [], listed: 2 })
            form.tagsJson = fromLibrary
            tryCompare(form, "opacity", 1)
            form.activeTab = "songs"
            const more = descendants(form, item => item.Accessible.name === "ASE.Web.Music.Shared.Truncate.More")[0]
            const menu = more.data.find(child => child.popup !== undefined)
            wait(50)
            mouseClick(more)
            tryCompare(menu, "opened", true)
            form.requestClose()
            tryCompare(menu, "visible", false)
            compare(form.isOpen, true)
            mouseClick(more)
            tryCompare(menu, "opened", true)
            mouseClick(menu.itemAt(1))
            inputShowing("Eraser!")
            tryCompare(menu, "visible", false)
            menu.itemAt(5).triggered()
            compare(form.openTool, "add_to_end")
        }

        function test_aTracklistOfAnotherLengthIsReported() {
            form.titleTool = (tool, songs) => JSON.stringify({ songs: JSON.parse(songs), unmatched: [], listed: 3 })
            form.tagsJson = fromLibrary
            form.runTool({ tool: "tracklist", tracklist: "a" })
            compare(form.toolMessage, "Amuseic.EditInfo.Tool.CountDiffers")
            form.runTool({ tool: "title_case" })
            compare(form.toolMessage, "")
        }
    }
}
