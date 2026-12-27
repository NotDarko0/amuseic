.pragma library

function isLibrarySong(item) {
    return /^library-(songs|music-videos)$/i.test(item.kind || "")
}

// Search results and shelves mark catalog songs and albums as not in the library without checking.
function isLibraryStateKnown(item) {
    if (isLibrarySong(item)) return item.in_library !== undefined
    return !!item.in_library || !/^(songs|music-videos|albums)$/i.test(item.kind || "")
}

// A playlist can hold library-songs that were never added to the library.
function isInLibrary(item) {
    if (!item) return false
    const kind = String(item.kind || "").toLowerCase()
    if (item.in_library === false && isLibrarySong(item)) return false
    return !!item.in_library || kind.startsWith("library-")
}

// Edit Info finds songs by library id, and catalog ids are the numeric ones.
function canEditInfo(item) {
    return isInLibrary(item) && /^(library-)?songs$/i.test(item.kind || "") && !/^\d+$/.test(item.id || "")
}

// Only a shared or Apple playlist has a page in Apple Music.
function canShowInAppleMusic(item) {
    const kind = String(item.kind || "").toLowerCase()
    if (kind === "library-albums" || kind === "library-artists") return true
    return !!item.catalog_id && (kind === "library-playlists" || (kind === "artists" && !!item.in_library))
}

// Apple only adds by catalog id. Empty when the item has none.
function addId(item) {
    if (!item) return ""
    const isLibraryKind = String(item.kind || "").toLowerCase().startsWith("library-")
    return String((isLibraryKind ? item.catalog_id : item.id) || "")
}

function canAdd(item) {
    return !!item && !item.is_unavailable && !isInLibrary(item) && addId(item).length > 0
}
