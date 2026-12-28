#include <QClipboard>
#include <QDir>
#include <QFileInfo>
#include <QGuiApplication>
#include <QImage>
#include <QMimeData>
#include <QUrl>
#include <QUuid>

// Sets `cover` to the file URL of the image on the clipboard, or leaves it when there is none.
// Returns false when the image could not be written to a file.
extern "C" bool amuseic_clipboard_cover(QString *cover) {
    const QMimeData *mime = QGuiApplication::clipboard()->mimeData();
    if (!mime) {
        return true;
    }
    // Files first: macOS adds the icon of a copied file as an image.
    if (mime->hasUrls() && !mime->urls().isEmpty() && mime->urls().first().isLocalFile()) {
        const QUrl url = mime->urls().first();
        const QString suffix = QFileInfo(url.toLocalFile()).suffix().toLower();
        if (suffix == "png" || suffix == "jpg" || suffix == "jpeg") {
            *cover = url.toString(QUrl::FullyEncoded);
        }
        return true;
    }
    const QImage image = qvariant_cast<QImage>(mime->imageData());
    if (image.isNull()) {
        return true;
    }
    const QString path = QDir::temp().filePath(
        "amuseic-cover-" + QUuid::createUuid().toString(QUuid::WithoutBraces) + ".png");
    if (!image.save(path, "PNG")) {
        return false;
    }
    *cover = QUrl::fromLocalFile(path).toString(QUrl::FullyEncoded);
    return true;
}
