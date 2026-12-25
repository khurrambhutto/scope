//! Window registry: the main Scope window and one installer window per opened
//! file. Every window uses plain `cx.open_window` with client decorations and
//! a transparent background, so the app draws its own rounded frame.

use std::path::PathBuf;

use gpui_kit::prelude::*;
use gpui_kit::{
    point, px, size, App, Bounds, Global, Pixels, Size, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowOptions,
};

use super::app_view::ScopeApp;
use super::installer::InstallerView;

const MAX_INSTALLERS: usize = 8;

#[derive(Default)]
struct Windows {
    main: Option<WindowHandle<ScopeApp>>,
    installers: Vec<WindowHandle<InstallerView>>,
}

impl Global for Windows {}

pub fn init(cx: &mut App) {
    cx.set_global(Windows::default());
    super::operation_gate::OperationGate::init(cx);
}

/// Opens the main window, or brings the open one forward.
pub fn open_main(cx: &mut App) {
    if let Some(main) = cx.global::<Windows>().main {
        if main
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(1060.), px(780.)), cx);
    let Ok(window) = cx.open_window(options(bounds, "Scope", None), |window, cx| {
        let view = cx.new(|cx| ScopeApp::new(window, cx));
        let guard = view.downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            guard
                .read_with(cx, |app, _| !app.is_applying())
                .unwrap_or(true)
        });
        view
    }) else {
        eprintln!("Could not open the Scope window");
        return;
    };
    window
        .update(cx, |app, window, cx| app.focus_search(window, cx))
        .ok();
    cx.global_mut::<Windows>().main = Some(window);
    cx.activate(true);
}

/// Opens an installer for `path`, or brings forward the one already showing it.
pub fn open_installer(path: PathBuf, cx: &mut App) {
    let open = live_installers(cx);
    for installer in &open {
        let same = installer
            .read_with(cx, |view, _| view.path() == path.as_path())
            .unwrap_or(false);
        if same {
            installer
                .update(cx, |_, window, _| window.activate_window())
                .ok();
            return;
        }
    }
    if open.len() >= MAX_INSTALLERS {
        return;
    }
    let mut bounds = Bounds::centered(None, size(px(560.), px(640.)), cx);
    let offset = px(28. * open.len() as f32);
    bounds.origin = point(bounds.origin.x + offset, bounds.origin.y + offset);
    let title = path
        .file_name()
        .map(|name| format!("Install {}", name.to_string_lossy()))
        .unwrap_or_else(|| "Install".into());
    let Ok(window) = cx.open_window(
        options(bounds, &title, Some(size(px(440.), px(480.)))),
        |window, cx| {
            let view = cx.new(|cx| InstallerView::new(path, cx));
            let guard = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                guard
                    .read_with(cx, |installer, _| !installer.is_applying())
                    .unwrap_or(true)
            });
            view
        },
    ) else {
        eprintln!("Could not open the installer window");
        return;
    };
    window
        .update(cx, |_, window, _| window.activate_window())
        .ok();
    cx.global_mut::<Windows>().installers = open.into_iter().chain([window]).collect();
    cx.activate(true);
}

fn live_installers(cx: &mut App) -> Vec<WindowHandle<InstallerView>> {
    let installers = cx.global::<Windows>().installers.clone();
    installers
        .into_iter()
        .filter(|handle| handle.update(cx, |_, _, _| ()).is_ok())
        .collect()
}

fn options(bounds: Bounds<Pixels>, title: &str, min_size: Option<Size<Pixels>>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_string().into()),
            ..Default::default()
        }),
        app_id: Some("scope".into()),
        window_decorations: Some(WindowDecorations::Client),
        window_background: WindowBackgroundAppearance::Transparent,
        window_min_size: min_size,
        focus: true,
        ..Default::default()
    }
}
