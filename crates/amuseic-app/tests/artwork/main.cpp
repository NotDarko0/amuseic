#include <QElapsedTimer>
#include <QGuiApplication>
#include <QImage>
#include <QQuickItem>
#include <QQuickRenderControl>
#include <QQuickRenderTarget>
#include <QQuickWindow>
#include <QTemporaryDir>
#include <QThread>
#include <rhi/qrhi.h>

#include <cstdio>
#include <functional>
#include <memory>

#include "youly_rhi_bkg.h"

namespace {

constexpr int kView = 400;
constexpr int kCover = 500;

int failures = 0;

void check(bool ok, const char *what) {
    if (ok) return;
    std::fprintf(stderr, "FAILED: %s\n", what);
    ++failures;
}

struct Scene {
    QQuickRenderControl control;
    QQuickWindow window{&control};
    std::unique_ptr<QRhiTexture> color;
    std::unique_ptr<QRhiTextureRenderTarget> target;
    std::unique_ptr<QRhiRenderPassDescriptor> pass;

    bool create() {
        window.setGeometry(0, 0, kView, kView);
        window.setColor(Qt::black);
        if (!control.initialize()) return false;
        color.reset(window.rhi()->newTexture(QRhiTexture::RGBA8, QSize(kView, kView), 1,
            QRhiTexture::RenderTarget | QRhiTexture::UsedAsTransferSource));
        if (!color->create()) return false;
        target.reset(window.rhi()->newTextureRenderTarget({QRhiColorAttachment(color.get())}));
        pass.reset(target->newCompatibleRenderPassDescriptor());
        target->setRenderPassDescriptor(pass.get());
        if (!target->create()) return false;
        window.setRenderTarget(QQuickRenderTarget::fromRhiRenderTarget(target.get()));
        return true;
    }

    // Draws one frame and returns the pixel in the middle of the window.
    QColor frame() {
        QCoreApplication::processEvents();
        // The render loops send this every frame; a render control does not.
        emit window.afterAnimating();
        control.polishItems();
        control.beginFrame();
        control.sync();
        control.render();
        QRhiReadbackResult pixels;
        QRhiResourceUpdateBatch *readback = window.rhi()->nextResourceUpdateBatch();
        readback->readBackTexture(QRhiReadbackDescription(color.get()), &pixels);
        control.commandBuffer()->resourceUpdate(readback);
        control.endFrame();
        const QImage image(reinterpret_cast<const uchar *>(pixels.data.constData()), kView, kView,
            QImage::Format_RGBA8888);
        return image.pixelColor(kView / 2, kView / 2);
    }

    void run(int ms) {
        QElapsedTimer timer;
        for (timer.start(); timer.elapsed() < ms; QThread::msleep(5)) frame();
    }

    bool runUntil(const std::function<bool()> &done) {
        QElapsedTimer timer;
        for (timer.start(); timer.elapsed() < 5000; QThread::msleep(5)) {
            frame();
            if (done()) return true;
        }
        return false;
    }
};

bool isNear(const QColor &a, const QColor &b) {
    return qAbs(a.red() - b.red()) < 40 && qAbs(a.green() - b.green()) < 40 && qAbs(a.blue() - b.blue()) < 40;
}

}

// Swaps the picture on disk to tell a kept cover (old color) from a reloaded one (new color).
int main(int argc, char **argv) {
    QQuickWindow::setGraphicsApi(QSGRendererInterface::Metal);
    QGuiApplication app(argc, argv);
    QTemporaryDir dir;
    Scene scene;
    if (!dir.isValid() || !scene.create()) {
        std::fprintf(stderr, "cannot set up a Metal scene\n");
        return 2;
    }

    const QString path = dir.filePath(QStringLiteral("cover.png"));
    const auto paint = [](const QString &file, const QColor &color) {
        QImage image(kCover, kCover, QImage::Format_RGB32);
        image.fill(color);
        return image.save(file);
    };

    QQuickItem page(scene.window.contentItem());
    page.setSize(QSizeF(kView, kView));
    // Parented after construction, as QML does: covers register with the window in `itemChange`.
    RoundedArtworkItem filler;
    filler.setParentItem(&page);
    filler.setSize(QSizeF(10, 10));
    filler.setSourceSize(QSize(kCover, kCover));
    RoundedArtworkItem cover;
    cover.setParentItem(&page);
    cover.setSize(QSizeF(kView, kView));
    cover.setSourceSize(QSize(kCover, kCover));

    // Changes the file and pushes the old picture out of the memory cache.
    int fillers = 0;
    const auto swapPicture = [&](const QColor &color) {
        check(paint(path, color), "the test can write its picture");
        for (int i = 0; i < 12; ++i) {
            const QString file = dir.filePath(QStringLiteral("filler%1.png").arg(fillers++));
            paint(file, Qt::gray);
            filler.setSource(QUrl());
            filler.setSource(QUrl::fromLocalFile(file));
            check(scene.runUntil([&] { return filler.ready(); }), "a filler picture loads");
        }
    };
    const auto shows = [&](const QColor &color) { return isNear(scene.frame(), color); };

    paint(path, Qt::red);
    cover.setSource(QUrl::fromLocalFile(path));
    check(scene.runUntil([&] { return shows(Qt::red); }), "a cover appears");

    cover.setY(kView * 1.1);
    swapPicture(Qt::blue);
    scene.run(200);
    cover.setY(0);
    check(shows(Qt::red), "a cover just outside the window is kept");

    int readyChanges = 0;
    QObject::connect(&cover, &RoundedArtworkItem::readyChanged, [&] { ++readyChanges; });
    cover.setY(kView * 5);
    scene.run(200);
    cover.setY(kView * 1.5);
    scene.run(500);
    cover.setY(0);
    check(shows(Qt::blue), "a far cover is dropped, and is back before it scrolls in");
    check(cover.ready() && readyChanges == 0, "a dropped cover does not fade in again");

    page.setVisible(false);
    swapPicture(Qt::green);
    scene.run(200);
    page.setVisible(true);
    check(shows(Qt::blue), "a hidden page keeps the covers it shows on return");

    cover.setY(kView * 5);
    scene.run(200);
    cover.setY(0);
    check(scene.runUntil([&] { return shows(Qt::green); }), "a jump straight back loads the cover");

    cover.setY(kView * 5);
    scene.run(200);
    const QString other = dir.filePath(QStringLiteral("other.png"));
    paint(other, Qt::yellow);
    cover.setSource(QUrl::fromLocalFile(other));
    scene.run(200);
    cover.setY(0);
    check(scene.runUntil([&] { return shows(Qt::yellow); }), "a card reused while far away shows its new cover");

    return failures == 0 ? 0 : 1;
}
