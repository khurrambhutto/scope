mod backend;
mod domain;
mod instance;
mod theme;
mod ui;

use std::borrow::Cow;

use gpui_kit::prelude::*;
use gpui_kit::{
    px, size, App, AssetSource, Bounds, SharedString, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowOptions,
};

use ui::app_view::ScopeApp;

struct Assets;

fn embedded_asset(path: &str) -> Option<&'static [u8]> {
    let suffix = path
        .find("/assets/")
        .map(|i| &path[i + "/assets/".len()..])?;
    match suffix {
        "scope-logo.svg" => Some(include_bytes!("../assets/scope-logo.svg")),
        "win-min.svg" => Some(include_bytes!("../assets/win-min.svg")),
        "win-max.svg" => Some(include_bytes!("../assets/win-max.svg")),
        "win-close.svg" => Some(include_bytes!("../assets/win-close.svg")),
        "refresh.svg" => Some(include_bytes!("../assets/refresh.svg")),
        "search.svg" => Some(include_bytes!("../assets/search.svg")),
        "clear.svg" => Some(include_bytes!("../assets/clear.svg")),
        "bug.svg" => Some(include_bytes!("../assets/bug.svg")),
        "trash.svg" => Some(include_bytes!("../assets/trash.svg")),
        _ => None,
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = embedded_asset(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(bytes) = gpui_kit::assets::Assets.load(path)? {
            return Ok(Some(bytes));
        }
        std::fs::read(path)
            .map(Into::into)
            .map(Some)
            .map_err(Into::into)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(std::fs::read_dir(path)?
            .filter_map(|entry| {
                entry
                    .ok()
                    .map(|entry| SharedString::from(entry.path().to_string_lossy().into_owned()))
            })
            .collect())
    }
}

fn main() {
    let requested = instance::requested_file();
    if instance::forward(&requested) {
        return;
    }
    let requests = instance::listen();
    gpui_kit::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            if let Err(error) = theme::init(cx) {
                eprintln!("Could not load Scope's bundled fonts: {error}");
                cx.quit();
                return;
            }
            cx.bind_keys(ui::app_view::key_bindings());

            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1060.), px(780.)), cx);
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        titlebar: Some(TitlebarOptions {
                            title: Some("Scope".into()),
                            ..Default::default()
                        }),
                        app_id: Some("scope".into()),
                        window_decorations: Some(WindowDecorations::Client),
                        window_background: WindowBackgroundAppearance::Transparent,
                        focus: true,
                        ..Default::default()
                    },
                    |window, cx| cx.new(|cx| ScopeApp::new(window, cx)),
                )
                .expect("failed to open the Scope window");

            window
                .update(cx, |app, window, cx| {
                    app.focus_search(window, cx);
                    if let Some(path) = requested.clone() {
                        app.open_package(path, cx);
                    }
                })
                .ok();
            cx.activate(true);

            if let Some(mut requests) = requests {
                cx.spawn(async move |cx| {
                    use futures::StreamExt as _;
                    while let Some(request) = requests.next().await {
                        let _ = window.update(cx, |app, window, cx| {
                            window.activate_window();
                            if let Some(path) = request {
                                app.open_package(path, cx);
                            }
                        });
                    }
                })
                .detach();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_svgs_resolve_regardless_of_baked_prefix() {
        for name in [
            "scope-logo.svg",
            "win-min.svg",
            "win-max.svg",
            "win-close.svg",
            "refresh.svg",
            "search.svg",
            "clear.svg",
            "trash.svg",
        ] {
            let ci_path = format!("/home/runner/work/scope/scope/assets/{name}");
            let bytes = embedded_asset(&ci_path);
            assert!(bytes.is_some_and(|b| !b.is_empty()), "{name} missing");
        }
        assert!(embedded_asset("/usr/share/icons/hicolor/48x48/apps/firefox.png").is_none());
        assert!(embedded_asset(&format!(
            "{}/assets/not-an-icon.svg",
            env!("CARGO_MANIFEST_DIR")
        ))
        .is_none());
    }
}
