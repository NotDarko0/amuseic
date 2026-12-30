//! Compiles the real renderer into small Metal programs, since Qt needs the main thread on macOS.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LAUNCHES: usize = 6;

fn run(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("cannot run {command:?}: {e}"));
    assert!(
        output.status.success(),
        "{command:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn qmake_query(key: &str) -> PathBuf {
    let qmake = std::env::var("QMAKE").unwrap_or_else(|_| "qmake".into());
    let output = run(Command::new(qmake).args(["-query", key]));
    PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
}

/// Builds `tests/<name>/main.cpp` together with the renderer.
fn build(app: &Path, name: &str) -> PathBuf {
    let out = &Path::new(env!("OUT_DIR")).join(format!("{name}_test"));
    let libs = qmake_query("QT_INSTALL_LIBS");
    let libexec = qmake_query("QT_INSTALL_LIBEXECS");
    let bins = qmake_query("QT_INSTALL_BINS");
    let version = qmake_query("QT_VERSION");
    std::fs::create_dir_all(out).unwrap();

    let mut sources = vec![app.join(format!("tests/{name}/main.cpp"))];
    for name in ["youly_rhi_bkg", "tinted_icon", "cast_tv_encoder"] {
        let moc = out.join(format!("moc_{name}.cpp"));
        run(Command::new(libexec.join("moc"))
            .arg(app.join(format!("src/{name}.h")))
            .arg("-o")
            .arg(&moc));
        sources.extend([app.join(format!("src/{name}.cpp")), moc]);
    }

    let mut qrc = String::from("<RCC><qresource prefix=\"/shaders\">");
    for name in ["kawase_quad.vert", "kawase_down.frag", "kawase_up.frag"] {
        run(Command::new(bins.join("qsb"))
            .args(["--glsl", "300es,330", "--hlsl", "50", "--msl", "12", "-o"])
            .arg(out.join(format!("{name}.qsb")))
            .arg(app.join("shaders").join(name)));
        qrc.push_str(&format!("<file>{name}.qsb</file>"));
    }
    qrc.push_str("</qresource></RCC>");
    std::fs::write(out.join("shaders.qrc"), qrc).unwrap();
    let resources = out.join("shaders.cpp");
    run(Command::new(libexec.join("rcc"))
        .arg(out.join("shaders.qrc"))
        .arg("-o")
        .arg(&resources));
    sources.push(resources);

    let binary = out.join(name);
    let gui = libs.join("QtGui.framework/Headers").join(version);
    let mut clang = Command::new("clang++");
    clang
        .args(["-std=c++17", "-O1", "-w", "-F"])
        .arg(&libs)
        .arg("-I")
        .arg(app.join("src"))
        .arg("-I")
        .arg(qmake_query("QT_INSTALL_HEADERS"))
        .arg("-I")
        .arg(&gui)
        .arg("-I")
        .arg(gui.join("QtGui"));
    for module in [
        "Core",
        "Gui",
        "Qml",
        "Quick",
        "Network",
        "Multimedia",
        "QuickControls2",
        "Svg",
    ] {
        clang
            .arg("-I")
            .arg(libs.join(format!("Qt{module}.framework/Headers")))
            .args(["-framework", &format!("Qt{module}")]);
    }
    // The renderer file also calls Rust and AppKit helpers that this scene never reaches.
    clang
        .args(sources)
        .args(["-Wl,-undefined,dynamic_lookup", "-rpath"])
        .arg(&libs)
        .arg("-o")
        .arg(&binary);
    run(&mut clang);
    binary
}

/// Checks that `GlassBackdrop` blurs the page as it is in the current frame, not the one before.
#[test]
fn blur_matches_the_page_in_the_same_frame() {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    let binary = build(app, "blur");

    for launch in 1..=LAUNCHES {
        let output = Command::new(&binary)
            .arg(app.join("tests/blur/scene.qml"))
            // Keeps the test program out of the Dock.
            .env("QT_MAC_DISABLE_FOREGROUND_APPLICATION_TRANSFORM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "launch {launch} of {LAUNCHES} exited with {}:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn far_covers_are_dropped_and_come_back() {
    let binary = build(Path::new(env!("CARGO_MANIFEST_DIR")), "artwork");
    run(Command::new(&binary)
        // Keeps the test program out of the Dock.
        .env("QT_MAC_DISABLE_FOREGROUND_APPLICATION_TRANSFORM", "1"));
}
