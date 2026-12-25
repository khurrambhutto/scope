//! Settings action that saves the installed apps list through the system save dialog.

use gpui_kit::Context;

use super::app_view::ScopeApp;
use crate::domain::{export, listing};

#[derive(Default)]
pub(super) struct ExportState {
    pub busy: bool,
    pub result: Option<Result<usize, String>>,
}

impl ScopeApp {
    pub(super) fn can_export_apps(&self) -> bool {
        !self.export.busy
            && self.packages.scan().is_some_and(|scan| {
                scan.packages
                    .iter()
                    .any(|pkg| listing::is_visible(pkg, self.show_all))
            })
    }

    /// Rows that pass the list's app/tool classification (every row with Show
    /// all); search text and the source filter are deliberately ignored.
    fn export_records(&self) -> Option<Vec<export::ExportedApp>> {
        let scan = self.packages.scan()?;
        let records = export::records(
            scan.packages
                .iter()
                .filter(|pkg| listing::is_visible(pkg, self.show_all)),
        );
        (!records.is_empty()).then_some(records)
    }

    pub(super) fn export_apps(&mut self, cx: &mut Context<Self>) {
        if self.export.busy {
            return;
        }
        let Some(records) = self.export_records() else {
            return;
        };
        let name = export::default_file_name(std::time::SystemTime::now());
        let prompt = cx.prompt_for_new_path(&export::default_directory(), Some(&name));
        self.export = ExportState {
            busy: true,
            result: None,
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match prompt.await {
                Ok(Ok(Some(path))) => {
                    let count = records.len();
                    cx.background_executor()
                        .spawn(async move { export::write(&path, &records) })
                        .await
                        .map(|()| Some(count))
                        .map_err(|error| format!("{error:#}"))
                }
                Ok(Err(error)) => Err(format!("Couldn't open the save dialog: {error:#}")),
                Ok(Ok(None)) | Err(_) => Ok(None),
            };
            this.update(cx, |this, cx| {
                this.export = ExportState {
                    busy: false,
                    result: result.transpose(),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
