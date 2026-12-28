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
        function cleanup() {
            host.width = 760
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
