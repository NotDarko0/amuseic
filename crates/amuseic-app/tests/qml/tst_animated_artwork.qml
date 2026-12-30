import QtQuick
import QtTest
import "../../qml/components" as Components
import "../../qml/singletons"

Item {
    id: host
    width: 1200
    height: 800

    Component {
        id: artworkComponent
        Components.ArtworkImage {
            videoUrl: "file:///missing/cover.m3u8"
        }
    }

    TestCase {
        name: "AnimatedArtwork"
        when: windowShown
        property var artwork: null

        function requestedPx() {
            return Number(artwork.resolvedVideoUrl.split("?px=")[1])
        }
        function init() {
            Theme._appBridge = { cached_video_url: (url, px) => url + "?px=" + px }
            artwork = createTemporaryObject(artworkComponent, host, { width: 100, height: 100 })
        }
        function cleanup() {
            Theme._appBridge = null
        }

        function test_the_video_fills_the_card() {
            verify(requestedPx() >= 100 * artwork.effectiveScale)
        }
        function test_a_card_that_grows_asks_for_a_sharper_video() {
            const small = requestedPx()
            artwork.width = 500
            artwork.height = 500
            tryVerify(() => requestedPx() >= 500 * artwork.effectiveScale, 1000)
            verify(requestedPx() > small)
        }
        function test_a_card_that_shrinks_keeps_its_video() {
            artwork.width = 500
            artwork.height = 500
            tryVerify(() => requestedPx() >= 500 * artwork.effectiveScale, 1000)
            const url = artwork.resolvedVideoUrl
            artwork.width = 100
            artwork.height = 100
            wait(300)
            compare(artwork.resolvedVideoUrl, url)
        }
        function test_no_video_is_requested_before_the_card_has_a_size() {
            const unsized = createTemporaryObject(artworkComponent, host)
            compare(unsized.resolvedVideoUrl, "")
        }
    }
}
