import QtQuick
import QtTest
import "../../qml/components" as Components
import "../../qml/js/LibraryItem.js" as LibraryItem

Item {
    id: harness
    width: 900
    height: 900

    Components.ContextMenu {
        id: menu
        isAuthenticated: true
        canEditSongInfo: true
        libraryState: (id) => ({
            "i.1": { in_library: false, catalog_id: "11" },
            "5": { in_library: false }
        })[id] || { in_library: true }
    }

    TestCase {
        name: "ContextMenuLibrary"
        when: windowShown

        readonly property var playlistOnly: ({ id: "i.1", catalog_id: "11", kind: "library-songs", in_library: false, playlist_id: "p.1" })
        readonly property var owned: ({ id: "i.2", catalog_id: "22", kind: "library-songs", in_library: true, playlist_id: "p.1" })
        readonly property var uploaded: ({ id: "i.3", catalog_id: "", kind: "library-songs", in_library: false, playlist_id: "p.1" })

        function libraryActions(item) {
            menu.openAt(item, 0, 0)
            return menu.menuItems.map(row => row.id)
                .filter(id => ["add_library", "delete_library", "remove_from_playlist"].indexOf(id) >= 0)
        }

        function cleanup() {
            menu.close()
        }

        function test_menuClosesBeforeItsActionRuns() {
            let openDuringAction = null
            const record = () => { openDuringAction = menu.isOpen }
            menu.actionTriggered.connect(record)
            menu.openAt(owned, 0, 0)
            keyClick(Qt.Key_Return)
            menu.actionTriggered.disconnect(record)
            compare(openDuringAction, false)
        }

        function test_libraryActions_data() {
            return [
                { tag: "playlist-only song", item: playlistOnly, expected: ["add_library", "remove_from_playlist"] },
                { tag: "library song", item: owned, expected: ["delete_library", "remove_from_playlist"] },
                { tag: "playlist-only song without catalog id", item: uploaded, expected: ["remove_from_playlist"] },
                { tag: "library song with unknown state", item: { id: "i.4", kind: "library-songs" }, expected: ["delete_library"] },
                { tag: "library playlist", item: { id: "p.1", kind: "library-playlists", in_library: false }, expected: ["delete_library"] },
                { tag: "catalog song", item: { id: "5", kind: "songs", in_library: false }, expected: ["add_library"] },
                { tag: "selected playlist-only songs", item: { playlist_id: "p.1", selected_tracks: [playlistOnly, playlistOnly] }, expected: ["add_library", "remove_from_playlist"] },
                { tag: "mixed selection", item: { playlist_id: "p.1", selected_tracks: [playlistOnly, owned] }, expected: ["add_library", "delete_library", "remove_from_playlist"] }
            ]
        }

        function test_libraryActions(data) {
            compare(libraryActions(data.item), data.expected)
        }

        function test_playerItemsAskTheLibrary() {
            compare(libraryActions({ id: "i.1", kind: "library-songs" }), ["add_library"])
            compare(LibraryItem.addId(menu.targetItem), "11")
            compare(libraryActions({ id: "i.2", kind: "library-songs" }), ["delete_library"])
            compare(libraryActions({ id: "22", kind: "songs" }), ["delete_library"])
            compare(libraryActions({ id: "5", kind: "songs" }), ["add_library"])
        }

        function test_catalogItemsMarkedNotInLibraryAskTheLibrary() {
            compare(libraryActions({ id: "22", kind: "songs", in_library: false }), ["delete_library"])
            compare(libraryActions({ id: "22", kind: "albums", in_library: false }), ["delete_library"])
            compare(libraryActions({ id: "5", kind: "albums", in_library: false }), ["add_library"])
            compare(libraryActions({ id: "22", kind: "playlists", in_library: false }), ["add_library"])
        }

        function test_editInfoNeedsLibrarySongs() {
            const canEdit = (item) => {
                menu.openAt(item, 0, 0)
                return menu.menuItems.some(row => row.id === "edit_song_info")
            }
            verify(canEdit(owned))
            verify(!canEdit(playlistOnly))
            verify(!canEdit({ id: "22", kind: "songs" }))
            verify(!canEdit({ selected_tracks: [owned, { id: "22", kind: "songs", in_library: true }] }))
            verify(canEdit({ selected_tracks: [owned, owned] }))
            verify(!canEdit({ selected_tracks: [owned, playlistOnly] }))
        }

        function test_albumAndArtistShowWithEitherId() {
            const links = (item) => {
                menu.openAt(Object.assign({ id: "i.2", kind: "library-songs" }, item), 0, 0)
                return menu.menuItems.map(row => row.id).filter(id => id === "go_album" || id === "go_artist")
            }
            compare(links({}), [])
            compare(links({ album_id: "l.1", artist_id: "r.1" }), ["go_album", "go_artist"])
            compare(links({ album_catalog_id: "77" }), ["go_album"])
            compare(links({ artist_catalog_id: "55" }), ["go_artist"])
        }

        function test_showInAppleMusic_data() {
            return [
                { tag: "library album", item: { id: "l.1", kind: "library-albums" }, expected: true },
                { tag: "library artist", item: { id: "r.1", kind: "library-artists" }, expected: true },
                { tag: "library artist with catalog id", item: { id: "9", kind: "artists", catalog_id: "9", in_library: true }, expected: true },
                { tag: "catalog artist", item: { id: "9", kind: "artists" }, expected: false },
                { tag: "catalog album", item: { id: "9", kind: "albums" }, expected: false },
                { tag: "shared library playlist", item: { id: "p.1", kind: "library-playlists", catalog_id: "pl.1" }, expected: true },
                { tag: "private library playlist", item: { id: "p.1", kind: "library-playlists" }, expected: false }
            ]
        }

        function test_showInAppleMusic(data) {
            menu.openAt(data.item, 0, 0)
            compare(menu.menuItems.some(row => row.id === "show_in_apple_music"), data.expected)
        }

        function test_addsByCatalogId() {
            compare(LibraryItem.addId(playlistOnly), "11")
            compare(LibraryItem.addId({ id: "5", kind: "songs" }), "5")
        }
    }
}
