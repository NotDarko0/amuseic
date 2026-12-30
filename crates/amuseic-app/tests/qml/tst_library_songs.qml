import QtQuick
import QtTest
import "../../qml/chrome" as Chrome
import "../../qml/pages" as Pages
import "../../qml/singletons"

Item {
    id: host
    width: 1200
    height: 800

    Pages.LibraryPage {
        id: page
        width: host.width
        isAuthenticated: true
        viewportHeight: host.height
    }

    Chrome.LibraryBarOverlay {
        id: overlay
        width: host.width
        libraryPage: page
    }

    Chrome.NavigationSidebar {
        id: sidebar
        width: 260
        height: host.height
        isAuthenticated: true
    }

    SignalSpy { id: findSpy; target: page; signalName: "findSongsRequested" }
    SignalSpy { id: playSpy; target: page; signalName: "playTrackListRequested" }
    SignalSpy { id: moreSpy; target: page; signalName: "loadMoreSongsRequested" }
    SignalSpy { id: sortSpy; target: page; signalName: "sortSongsRequested" }
    SignalSpy { id: dismissSpy; target: sidebar; signalName: "dismissUploadErrorsRequested" }
    SignalSpy { id: uploadSpy; target: page; signalName: "uploadSongsRequested" }
    SignalSpy { id: uploadFolderSpy; target: page; signalName: "uploadFolderRequested" }

    TestCase {
        name: "LibrarySongs"
        when: windowShown

        function song(i) {
            return { id: "i." + i, title: "Song " + String(9999 - i), artist_name: "Artist " + (i % 7), album_name: "Album", duration_ms: 1000 * i }
        }
        function songs(from, to) {
            const out = []
            for (let i = from; i < to; i++) out.push(song(i))
            return out
        }
        function rows(item, out) {
            for (const child of item.children) {
                if ("trackData" in child && "rowIndex" in child) out.push(child)
                else rows(child, out)
            }
            return out
        }
        function shownRow(index) {
            return rows(page, []).find(r => r.rowIndex === index && r.visible)
        }
        function rowY(index) {
            const row = shownRow(index)
            verify(row, "row " + index + " is rendered")
            return row.mapToItem(page, 0, 0).y
        }

        function init() {
            page.currentPath = "/library/songs"
            page.sortKey = "default"
            page.sortAsc = true
            page.scrollY = 0
            page.moreSongsAvailable = false
            page.moreSongsLoading = false
            page.tracks = songs(0, 500)
            page.searchQuery = ""
            wait(0)
            findSpy.clear()
            playSpy.clear()
            moreSpy.clear()
        }

        function test_rows_are_evenly_spaced_and_fill_the_page_height() {
            const top = rowY(0)
            compare(rowY(1) - top, 58)
            compare(rowY(9) - top, 9 * 58)
            verify(Math.abs(page.implicitHeight - (top + 500 * 58 - 2)) < 1)
        }

        function test_scrolling_shows_the_rows_at_that_position() {
            const top = rowY(0)
            page.scrollY = 16000
            wait(0)
            const first = Math.ceil((16000 - top) / 58)
            for (let i = first; i < first + 12; i++) {
                compare(shownRow(i).trackData.id, "i." + i)
                fuzzyCompare(rowY(i), top + i * 58, 0.5)
            }
        }

        function test_last_row_is_reachable() {
            page.scrollY = page.implicitHeight - host.height
            wait(0)
            compare(shownRow(499).trackData.id, "i.499")
        }

        function test_only_rows_near_the_viewport_are_created() {
            verify(rows(page, []).length < 60, "created " + rows(page, []).length)
            page.scrollY = 16000
            wait(0)
            verify(rows(page, []).length < 60, "created " + rows(page, []).length)
        }

        function test_appending_keeps_existing_rows() {
            const before = shownRow(3)
            page.tracks = page.tracks.concat(songs(500, 600))
            wait(0)
            verify(shownRow(3) === before, "row 3 was rebuilt")
            compare(page.sortedTracks.length, 600)
        }

        function test_short_list_renders_every_row() {
            page.tracks = songs(0, 3)
            wait(0)
            compare(rows(page, []).filter(r => r.visible).length, 3)
        }

        function test_sort_data() {
            return [
                { tag: "title", key: "title", asc: true, first: "i.499" },
                { tag: "title desc", key: "title", asc: false, first: "i.0" },
                { tag: "artist is stable", key: "artist", asc: true, first: "i.0", second: "i.7" },
                { tag: "artist desc is stable", key: "artist", asc: false, first: "i.6", second: "i.13" },
                { tag: "time", key: "time", asc: false, first: "i.499" },
            ]
        }
        function test_sort(data) {
            page.sortKey = data.key
            page.sortAsc = data.asc
            wait(0)
            compare(shownRow(0).trackData.id, data.first)
            if (data.second) compare(shownRow(1).trackData.id, data.second)
        }

        function test_choosing_a_sort_asks_for_the_whole_library_in_that_order() {
            const key = Theme.songsSortKey
            const asc = Theme.songsSortAsc
            sortSpy.clear()
            page.toggleSort("dateAdded")
            compare(sortSpy.count, 1)
            compare(sortSpy.signalArguments[0][0], "dateAdded")
            compare(sortSpy.signalArguments[0][1], false)
            page.toggleSort("dateAdded")
            compare(sortSpy.signalArguments[1][1], true)
            Theme.songsSortKey = key
            Theme.songsSortAsc = asc
        }

        function test_songs_without_a_date_keep_the_order_they_arrive_in() {
            page.tracks = [{ id: "i.new", title: "A" }, { id: "i.old", title: "B" }]
            page.sortKey = "dateAdded"
            page.sortAsc = false
            compare(page.sortedTracks.map(t => t.id), ["i.new", "i.old"])
        }

        function test_double_click_plays_the_sorted_list_from_that_row() {
            page.sortKey = "title"
            wait(0)
            const row = shownRow(2)
            mouseDoubleClickSequence(row, row.width - 130, row.height / 2)
            compare(playSpy.count, 1)
            compare(playSpy.signalArguments[0][0].length, 500)
            compare(playSpy.signalArguments[0][0][0].id, "i.499")
            compare(playSpy.signalArguments[0][1], 2)
        }

        function test_search_finds_songs_that_are_not_loaded() {
            page.searchQuery = " Late "
            tryCompare(findSpy, "count", 1)
            compare(findSpy.signalArguments[0][0], "late")
            compare(page.sortedTracks.length, 0)
            page.foundSongs = { query: "late", songs: [{ id: "i.late", title: "Late Song" }] }
            compare(page.sortedTracks[0].id, "i.late")
            const loaded = page.tracks
            page.tracks = []
            compare(page.sortedTracks[0].id, "i.late")
            page.tracks = loaded
            page.foundSongs = { query: "other", songs: [{ id: "i.other", title: "Other" }] }
            compare(page.sortedTracks.length, 0)
            page.libraryRevision++
            compare(findSpy.count, 2)
            page.searchQuery = ""
            compare(page.sortedTracks.length, 500)
        }

        function test_found_songs_stay_closest_first_until_sorted() {
            page.sortKey = "title"
            page.searchQuery = "tune"
            tryCompare(findSpy, "count", 1)
            page.foundSongs = { query: "tune", songs: [{ id: "i.z", title: "Z Tune" }, { id: "i.a", title: "A Tune" }] }
            compare(page.sortedTracks.map(t => t.id), ["i.z", "i.a"])
            page.sortKey = "artist"
            page.sortKey = "title"
            compare(page.sortedTracks.map(t => t.id), ["i.a", "i.z"])
        }

        function test_nearing_the_end_asks_for_more() {
            page.moreSongsAvailable = true
            wait(0)
            compare(moreSpy.count, 0)
            page.scrollY = page.implicitHeight - host.height
            tryCompare(moreSpy, "count", 1)
        }

        function findText(item, text) {
            if (item.visible && item.text === text) return item
            for (const child of item.children) {
                const found = findText(child, text)
                if (found) return found
            }
            return null
        }

        function test_upload_needs_an_apple_account_but_no_songs() {
            page.tracks = []
            verify(!page.hasFilterControls)
            page.sortMenuOpen = true
            verify(!findText(overlay, "Amuseic.SongUpload.Button"))
            page.canUploadSongs = true
            verify(page.hasFilterControls)
            verify(!findText(page, "Amuseic.SongUpload.Button"))
            tryVerify(() => findText(overlay, "Amuseic.SongUpload.Button"))
            tryVerify(() => findText(overlay, "Amuseic.SongUpload.Folder"))
            page.sortMenuOpen = false
            page.canUploadSongs = false
        }

        function test_upload_menu_asks_for_songs_once_at_a_time() {
            page.canUploadSongs = true
            page.sortMenuOpen = true
            tryVerify(() => findText(overlay, "Amuseic.SongUpload.Button"))
            wait(50)
            const label = findText(overlay, "Amuseic.SongUpload.Button")
            uploadSpy.clear()
            mouseClick(label)
            compare(uploadSpy.count, 1)
            compare(page.sortMenuOpen, false)
            page.uploadTotal = 2
            page.sortMenuOpen = true
            tryVerify(() => findText(overlay, "Amuseic.SongUpload.Button"))
            wait(50)
            mouseClick(findText(overlay, "Amuseic.SongUpload.Button"))
            compare(uploadSpy.count, 1)
            page.sortMenuOpen = false
            page.uploadTotal = 0
            page.canUploadSongs = false
        }

        function test_folder_menu_asks_for_a_folder_and_disables_during_an_upload() {
            page.canUploadSongs = true
            page.sortMenuOpen = true
            tryVerify(() => findText(overlay, "Amuseic.SongUpload.Folder"))
            wait(50)
            uploadSpy.clear()
            uploadFolderSpy.clear()
            mouseClick(findText(overlay, "Amuseic.SongUpload.Folder"))
            compare(uploadFolderSpy.count, 1)
            compare(uploadSpy.count, 0)
            page.uploadTotal = 2
            page.sortMenuOpen = true
            tryVerify(() => findText(overlay, "Amuseic.SongUpload.Folder"))
            wait(50)
            mouseClick(findText(overlay, "Amuseic.SongUpload.Folder"))
            compare(uploadFolderSpy.count, 1)
            page.sortMenuOpen = false
            page.uploadTotal = 0
            page.canUploadSongs = false
        }

        function test_recently_added_takes_uploads() {
            const path = page.currentPath
            page.currentPath = "/library/recently-added"
            verify(!page.takesSongUploads)
            page.canUploadSongs = true
            verify(page.takesSongUploads)
            page.currentPath = "/library/albums"
            verify(!page.takesSongUploads)
            page.canUploadSongs = false
            page.currentPath = path
        }

        function test_sidebar_shows_upload_progress_and_dismissable_errors() {
            verify(!findText(sidebar, "Amuseic.SongUpload.Uploading"))
            sidebar.songUploadCurrent = 1
            sidebar.songUploadTotal = 2
            tryVerify(() => findText(sidebar, "Amuseic.SongUpload.Uploading"))
            wait(50)
            const statusLabel = findText(sidebar, "Amuseic.SongUpload.Uploading")
            mouseClick(statusLabel, statusLabel.width / 2, statusLabel.height / 2)
            tryVerify(() => findText(sidebar, "Amuseic.SongUpload.ActivityTitle"))
            tryVerify(() => findText(sidebar, "1/2"))
            sidebar.songUploadCurrent = 0
            sidebar.songUploadTotal = 0
            sidebar.songUploadErrors = [{ file: "a.flac", key: "Amuseic.SongUpload.Unsupported" }]
            tryVerify(() => findText(sidebar, "Amuseic.SongUpload.Error"))
            sidebar.uploadPopoverOpen = true
            tryVerify(() => findText(sidebar, "a.flac: Amuseic.SongUpload.Unsupported"))
            wait(50)
            dismissSpy.clear()
            const ok = findText(sidebar, "ASE.Web.Music.OK")
            mouseClick(ok, ok.width / 2, ok.height / 2)
            compare(dismissSpy.count, 1)
            sidebar.songUploadErrors = []
        }
    }
}
