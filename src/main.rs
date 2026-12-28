mod backend;
mod domain;
mod instance;
mod startup;
mod theme;
mod ui;

use std::borrow::Cow;

use gpui_kit::{App, AssetSource, SharedString};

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
        "bug.svg" => Some(include_bytes!("../assets/bug.svg")),
        "trash.svg" => Some(include_bytes!("../assets/trash.svg")),
        "clean.svg" => Some(include_bytes!("../assets/clean.svg")),
        "clean-stack.svg" => Some(include_bytes!("../assets/clean-stack.svg")),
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
    startup::require_desktop_user();
    let requested = instance::requested_file();
    let requests = match instance::start(&requested) {
        instance::Startup::Forwarded => return,
        instance::Startup::Primary(requests) => requests,
    };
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
            ui::windows::init(cx);

            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            // An opened file gets only its installer; Scope's list and scan
            // start when the user asks for them.
            match requested.clone() {
                Some(path) => ui::windows::open_installer(path, cx),
                None => ui::windows::open_main(cx),
            }

            if let Some(mut requests) = requests {
                cx.spawn(async move |cx| {
                    use futures::StreamExt as _;
                    while let Some(request) = requests.next().await {
                        cx.update(|cx| match request {
                            Some(path) => ui::windows::open_installer(path, cx),
                            None => ui::windows::open_main(cx),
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
            "trash.svg",
            "clean.svg",
            "clean-stack.svg",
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
