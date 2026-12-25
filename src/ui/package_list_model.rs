use std::sync::Arc;

use crate::backend::Scan;
use crate::domain::{listing, package::InstalledPackage};
use crate::theme;

use super::filters::{SourceFilter, ViewMode};

#[derive(PartialEq, Eq)]
struct Filter {
    query: String,
    source: SourceFilter,
    view: ViewMode,
    show_all: bool,
}

#[derive(Default)]
pub(super) struct PackageListModel {
    scan: Option<Arc<Scan>>,
    visible: Vec<usize>,
    search: Vec<String>,
    filter: Option<Filter>,
    active_scan: u64,
}

impl PackageListModel {
    pub fn scan(&self) -> Option<&Scan> {
        self.scan.as_deref()
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    pub fn get(&self, row: usize) -> Option<&InstalledPackage> {
        self.scan()?.packages.get(*self.visible.get(row)?)
    }

    pub fn iter(&self) -> impl Iterator<Item = &InstalledPackage> {
        let packages = self.scan().map_or(&[][..], |scan| &scan.packages[..]);
        self.visible.iter().map(|&index| &packages[index])
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        self.iter().position(|pkg| pkg.key == key)
    }

    pub fn replace(&mut self, scan: Arc<Scan>, updates_only: bool) -> bool {
        // The pipeline only patches update fields after publishing the installed rows.
        if updates_only && self.scan.is_some() {
            if self
                .filter
                .as_ref()
                .is_none_or(|f| f.view != ViewMode::Updates)
            {
                self.scan = Some(scan);
                return false;
            }
        } else {
            self.search.clear();
        }
        self.refresh(scan)
    }

    pub fn filter(
        &mut self,
        query: String,
        source: SourceFilter,
        view: ViewMode,
        show_all: bool,
    ) -> bool {
        let filter = Filter {
            query,
            source,
            view,
            show_all,
        };
        if self.filter.as_ref() == Some(&filter) {
            return false;
        }
        self.filter = Some(filter);
        self.scan.clone().is_some_and(|scan| self.refresh(scan))
    }

    fn refresh(&mut self, scan: Arc<Scan>) -> bool {
        let Some(filter) = &self.filter else {
            self.scan = Some(scan);
            return false;
        };
        if !filter.query.is_empty() && self.search.is_empty() {
            self.search
                .extend(scan.packages.iter().map(theme::search_text));
        }
        let visible: Vec<_> = scan
            .packages
            .iter()
            .enumerate()
            .filter_map(|(index, pkg)| {
                (filter.source.matches(pkg.source)
                    && (filter.view != ViewMode::Updates || pkg.has_update)
                    && listing::is_visible(pkg, filter.show_all)
                    && (filter.query.is_empty() || self.search[index].contains(&filter.query)))
                .then_some(index)
            })
            .collect();

        let changed = if self
            .scan
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &scan))
        {
            self.visible != visible
        } else {
            !self
                .iter()
                .map(|p| &p.key)
                .eq(visible.iter().map(|&i| &scan.packages[i].key))
        };
        self.scan = Some(scan);
        self.visible = visible;
        changed
    }

    pub fn begin_scan(&mut self) -> u64 {
        self.active_scan += 1;
        self.active_scan
    }

    pub fn accepts_scan(&self, request: u64) -> bool {
        request == self.active_scan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::PackageSource;

    fn scan(id: &str, version: &str, update: bool) -> Arc<Scan> {
        let mut pkg = InstalledPackage::new(PackageSource::Apt, id);
        pkg.version = version.into();
        pkg.has_update = update;
        Arc::new(Scan {
            packages: vec![pkg],
            availability: Default::default(),
            scanned_at_ms: 0,
        })
    }

    #[test]
    fn replaces_package_data_even_when_keys_are_unchanged() {
        let mut model = PackageListModel::default();
        model.filter(String::new(), SourceFilter::All, ViewMode::Uninstall, true);
        assert!(model.replace(scan("gimp", "1", false), false));
        assert!(model.search.is_empty());
        let next = scan("gimp", "2", false);
        assert!(!model.replace(next.clone(), false));
        assert!(std::ptr::eq(model.get(0).unwrap(), &next.packages[0]));
        assert_eq!(model.get(0).unwrap().version, "2");
        assert!(model.replace(scan("other", "2", false), false));
    }

    #[test]
    fn update_patches_reuse_search_text_but_refresh_update_membership() {
        let mut model = PackageListModel::default();
        model.replace(scan("gimp", "1", false), false);
        model.filter("gimp".into(), SourceFilter::All, ViewMode::Updates, true);
        assert!(model.is_empty());
        let index = model.search[0].as_ptr();
        assert!(model.replace(scan("gimp", "1", true), true));
        assert_eq!(model.search[0].as_ptr(), index);
        assert!(model.get(0).unwrap().has_update);
        assert!(!model.filter("gimp".into(), SourceFilter::All, ViewMode::Uninstall, true));
        assert!(!model.replace(scan("gimp", "1", false), true));
        assert!(!model.get(0).unwrap().has_update);
        assert!(model.replace(scan("paint", "2", false), false));
        assert!(model.is_empty());
        assert!(model.filter("paint".into(), SourceFilter::Apt, ViewMode::Uninstall, true));
        assert_eq!(model.position("apt:paint"), Some(0));
    }

    #[test]
    fn rejects_a_stale_scan_completion() {
        let mut model = PackageListModel::default();
        let first = model.begin_scan();
        let second = model.begin_scan();
        assert!(!model.accepts_scan(first));
        assert!(model.accepts_scan(second));
    }
}
