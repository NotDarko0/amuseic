import QtQuick
import QtTest
import "../../qml/components" as Components

Item {
    id: host
    width: 1200
    height: 400

    Component {
        id: shelfComponent
        Components.ShelfGrid {
            width: host.width
            items: Array.from({ length: 40 }, (_, i) => ({
                id: "a." + i, kind: "albums", title: "Album " + i, subtitle: "Artist",
                artwork_url: "https://example.com/" + i + ".jpg", route_path: "/album/a." + i
            }))
        }
    }

    TestCase {
        name: "ShelfGrid"
        when: windowShown
        property var shelf: null

        function find(item, matches) {
            for (const child of item.children) {
                if (matches(child)) return child
                const found = find(child, matches)
                if (found) return found
            }
            return null
        }
        function list() {
            return find(shelf, item => "cacheBuffer" in item)
        }
        // Distance from the visible part of the row (0 when on screen) and the cover each card requests.
        function cards() {
            const view = list()
            const out = []
            for (const slot of view.contentItem.children) {
                const image = find(slot, item => "artistPictures" in item && "ready" in item)
                if (!image) continue
                const left = slot.x - view.contentX
                out.push({
                    slot: slot,
                    title: slot.modelData.title,
                    distance: Math.max(0, -(left + slot.width), left - view.width),
                    cover: image.source.toString()
                })
            }
            return out
        }
        function init() {
            shelf = createTemporaryObject(shelfComponent, host)
            wait(200)
        }

        function test_covers_are_requested_600px_before_they_scroll_in() {
            tryVerify(() => cards().filter(c => c.distance > 300 && c.distance < 600 && c.cover.length > 0).length > 0, 1000)
        }
        function test_a_card_requests_its_cover_as_soon_as_it_is_built() {
            const view = list()
            view.contentX = 3000
            view.forceLayout()
            const shown = cards().filter(c => c.distance === 0)
            verify(shown.length > 0)
            compare(shown.filter(c => c.cover.length === 0).map(c => c.title), [])
        }
        // The view keeps its current item, the first album, out of the pool.
        function test_a_card_waiting_for_reuse_drops_its_cover() {
            const view = list()
            view.contentX = 3000
            view.forceLayout()
            const pooled = cards().filter(c => c.distance > view.cacheBuffer + 250 && c.title !== "Album 0")
            verify(pooled.length > 0)
            compare(pooled.filter(c => c.cover.length > 0).map(c => c.title), [])
        }
        function test_a_reused_card_requests_the_cover_of_its_new_album() {
            const view = list()
            const firstSlots = cards().map(c => c.slot)
            for (const x of [3000, 5000]) {
                view.contentX = x
                wait(200)
            }
            const shown = cards().filter(c => c.distance === 0)
            verify(shown.some(c => firstSlots.includes(c.slot)))
            for (const card of shown) {
                compare(card.cover, "https://example.com/" + card.title.slice(6) + ".jpg")
            }
        }
    }
}
