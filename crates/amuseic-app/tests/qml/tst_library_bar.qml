import QtQuick
import QtTest
import "../../qml/chrome" as Chrome
import "../../qml/singletons"

Rectangle {
    id: host
    width: 800
    height: 100
    color: Theme.pageBg

    QtObject {
        id: libraryPage
        property bool sortMenuOpen: false
        property bool hasActiveFilter: false
        property bool hasSearchControl: false
        property bool isAllPlaylistsPage: false
        property bool takesSongUploads: false
        property bool canFilterFavorites: false
        property bool canShuffleLibrary: false
        property int uploadTotal: 0
        property string searchQuery: ""
        property string displayTitle: "Recently Added"
        property var sortOptions: []
    }

    Chrome.LibraryBarOverlay {
        id: bar
        width: host.width
        y: 20
        gutter: 40
        libraryPage: libraryPage
    }

    TestCase {
        name: "LibraryBar"
        when: windowShown

        // Left edge of the filter button, clear of its icon.
        function brightness() {
            const image = grabImage(host)
            const x = host.width - bar.gutter - 38 + 6
            const y = bar.y + bar.height / 2
            return image.red(x, y) + image.green(x, y) + image.blue(x, y)
        }

        function test_filter_button_does_not_flash_data() {
            return [
                { tag: "reaching the top, light", theme: "light", from: 200, to: 0 },
                { tag: "leaving the top, light", theme: "light", from: 0, to: 200 },
                { tag: "reaching the top, dark", theme: "dark", from: 200, to: 0 },
                { tag: "leaving the top, dark", theme: "dark", from: 0, to: 200 }
            ]
        }

        function test_filter_button_does_not_flash(data) {
            Theme.colorMode = data.theme
            bar.scrollY = data.from
            wait(300)
            const samples = [brightness()]
            bar.scrollY = data.to
            for (let i = 0; i < 15; i++) {
                wait(10)
                samples.push(brightness())
            }
            wait(300)
            const end = brightness()
            const low = Math.min(samples[0], end) - 6
            const high = Math.max(samples[0], end) + 6
            verify(samples.every(s => s >= low && s <= high), "brightness " + samples.join(" ") + " -> " + end)
        }
    }
}
