import QtQuick
import QtTest
import "../../qml/pages" as Pages

Item {
    id: host
    width: 760
    height: 800

    Pages.LibraryPage {
        id: page
        width: host.width
        height: host.height
        viewportHeight: host.height
    }

    SignalSpy { id: findSpy; target: page; signalName: "findArtistsRequested" }
    SignalSpy { id: selectSpy; target: page; signalName: "selectLibraryArtistRequested" }

    TestCase {
        name: "LibraryArtists"
        when: windowShown

        function show(name) {
            page.shelves = []
            page.currentPath = "/library/artists"
            page.shelves = [{ id: "library-artists", title: "Artists", kind: "lockup", tracks: [], items: [{ id: "r.1", kind: "library-artists", title: name }] }]
            wait(50)
            const text = findChild(page, "artistDetailName")
            verify(text !== null)
            return text
        }
        function buttonsShown() {
            return ["artistDetailShuffle", "artistDetailFavorite"].map(name => findChild(page, name).visible)
        }
        function test_a_long_name_takes_the_room_of_shuffle_and_favorite() {
            const text = show("Spider Compass Good Crime Band")
            const row = text.parent
            const header = row.parent
            const button = findChild(page, "artistDetailShuffle").width + header.spacing
            // Fonts differ per platform, so leave the measured name room for three of the four buttons.
            host.width += Math.ceil(text.implicitWidth + row.spacing + row.children[1].width + 3 * button - header.width)
            wait(50)
            compare(buttonsShown(), [false, false])
            verify(!text.truncated)
            host.width = 1200
            wait(50)
            compare(buttonsShown(), [true, true])
            verify(!text.truncated)
        }
        function test_search_opens_the_first_artist_with_every_word() {
            page.currentPath = "/library/artists"
            page.shelves = [{ id: "library-artists", items: [{ id: "r.1", title: "Air" }, { id: "r.2", title: "The BBC Radiophonic Workshop" }] }]
            tryCompare(page, "selectedArtistId", "r.1")
            selectSpy.clear()
            page.searchQuery = "BBC  Workshop"
            tryCompare(page, "selectedArtistId", "r.2")
            compare(selectSpy.count, 1)
            compare(page.sortedArtistsList.map(a => a.id), ["r.2"])
            page.searchQuery = ""
            wait(50)
            compare(page.selectedArtistId, "r.2")
        }
        function test_search_shows_the_found_artists_closest_first() {
            page.currentPath = "/library/artists"
            page.shelves = [{ id: "library-artists", items: [{ id: "r.1", title: "Air" }, { id: "r.2", title: "BBC" }, { id: "r.3", title: "Delia" }] }]
            findSpy.clear()
            page.searchQuery = "Delia"
            tryCompare(findSpy, "count", 1)
            compare(findSpy.signalArguments[0][0], "delia")
            for (const portrait of [false, true]) {
                page.isPortrait = portrait
                const shown = () => (portrait ? page.primaryItems : page.sortedArtistsList).map(a => a.id)
                page.foundArtists = { query: "other", ids: ["r.1"] }
                compare(shown(), ["r.3"])
                page.foundArtists = { query: "delia", ids: ["r.3", "r.2", "r.gone"] }
                compare(shown(), ["r.3", "r.2"])
            }
            page.isPortrait = false
            page.artistsSortAsc = false
            page.artistsSortAsc = true
            compare(page.sortedArtistsList.map(a => a.id), ["r.2", "r.3"])
        }
        function cleanup() {
            host.width = 760
            page.isPortrait = false
            page.searchQuery = ""
        }
        function test_a_long_name_stays_clear_of_the_buttons() {
            const text = show("Spider Compass Good Crime Band With A Very Long Name")
            const row = text.parent
            const chevron = row.children[1]
            verify(text.truncated)
            verify(text.width > 0)
            verify(chevron.x + chevron.width <= row.width, (chevron.x + chevron.width) + " > " + row.width)
        }
        function test_a_short_name_is_shown_in_full() {
            const text = show("Abba")
            compare(buttonsShown(), [true, true])
            verify(!text.truncated)
            compare(text.width, text.implicitWidth)
        }
    }
}
