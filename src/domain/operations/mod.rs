pub mod apt_progress;
pub mod apt_transaction;
mod deb_archive;
pub mod deb_install;
pub mod dnf_transaction;
pub mod probe;
pub mod uninstall;
mod uninstall_disclosures;
pub mod uninstall_verify;
pub mod update;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::domain::package::InstalledPackage;
use crate::domain::package::{InstallScope, PackageSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "lowercase")]
pub enum OperationTarget {
    Tool {
        package_id: String,
        installation: Box<crate::domain::tool_managers::ToolInstallation>,
    },
    Apt {
        package_id: String,
    },
    Dnf {
        package_id: String,
    },
    DebInstall {
        plan: Box<deb_install::DebInstallPlan>,
    },
    Snap {
        package_id: String,
    },
    Flatpak {
        app_id: String,
        scope: InstallScope,
    },
    AppImage {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        installation: Option<Box<crate::domain::appimage::AppImageInstallation>>,
    },
    AppImageInstall {
        plan: Box<crate::domain::appimage::install::InstallPlan>,
    },
    Extracted {
        installation: Box<crate::domain::extracted_app::ExtractedInstallation>,
    },
    #[serde(rename = "web-app")]
    WebApp {
        web_app: Box<crate::domain::web_app::WebApp>,
    },
    Desktop {
        desktop_file: PathBuf,
    },
    Steam {
        app_id: String,
    },
    #[serde(rename = "jetbrains-toolbox")]
    JetBrainsToolbox {
        installation_root: PathBuf,
    },
}

impl OperationTarget {
    pub fn from_package(package: &InstalledPackage) -> anyhow::Result<Self> {
        match package.source {
            PackageSource::Uv
            | PackageSource::Pipx
            | PackageSource::Cargo
            | PackageSource::Npm
            | PackageSource::Bun => {
                let installation = package.tool_installation.clone().ok_or_else(|| {
                    anyhow::anyhow!("Tool installation metadata missing. Rescan first.")
                })?;
                if installation.source != package.source {
                    anyhow::bail!("Tool source mismatch");
                }
                Ok(Self::Tool {
                    package_id: package.package_id.clone(),
                    installation,
                })
            }
            PackageSource::Apt => Ok(Self::Apt {
                package_id: package.package_id.clone(),
            }),
            PackageSource::Dnf => Ok(Self::Dnf {
                package_id: package.package_id.clone(),
            }),
            PackageSource::Snap => Ok(Self::Snap {
                package_id: package.package_id.clone(),
            }),
            PackageSource::Flatpak => Ok(Self::Flatpak {
                app_id: package.package_id.clone(),
                scope: package.install_scope.ok_or_else(|| {
                    anyhow::anyhow!("Flatpak installation scope is missing. Rescan and try again.")
                })?,
            }),
            PackageSource::AppImage => Ok(Self::AppImage {
                path: PathBuf::from(&package.package_id),
                installation: package.appimage_installation.clone(),
            }),
            PackageSource::Desktop => Ok(
                match (
                    package.extracted_installation.clone(),
                    package.web_app.clone(),
                ) {
                    (Some(installation), _) => Self::Extracted { installation },
                    (None, Some(web_app)) => Self::WebApp { web_app },
                    (None, None) => Self::Desktop {
                        desktop_file: PathBuf::from(&package.package_id),
                    },
                },
            ),
            PackageSource::Steam => Ok(Self::Steam {
                app_id: package.package_id.clone(),
            }),
            PackageSource::JetBrainsToolbox => {
                anyhow::bail!("JetBrains Toolbox manages IDE updates and uninstall.")
            }
        }
    }

    pub fn source(&self) -> PackageSource {
        match self {
            Self::Tool { installation, .. } => installation.source,
            Self::Apt { .. } | Self::DebInstall { .. } => PackageSource::Apt,
            Self::Dnf { .. } => PackageSource::Dnf,
            Self::Snap { .. } => PackageSource::Snap,
            Self::Flatpak { .. } => PackageSource::Flatpak,
            Self::AppImage { .. } | Self::AppImageInstall { .. } => PackageSource::AppImage,
            Self::Desktop { .. } | Self::Extracted { .. } | Self::WebApp { .. } => {
                PackageSource::Desktop
            }
            Self::Steam { .. } => PackageSource::Steam,
            Self::JetBrainsToolbox { .. } => PackageSource::JetBrainsToolbox,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Tool { package_id, .. }
            | Self::Apt { package_id }
            | Self::Dnf { package_id }
            | Self::Snap { package_id } => package_id,
            Self::DebInstall { plan } => &plan.package_id,
            Self::Flatpak { app_id, .. } | Self::Steam { app_id } => app_id,
            Self::AppImage { path, .. } => path.to_str().unwrap_or(""),
            Self::AppImageInstall { plan } => plan.source.to_str().unwrap_or(""),
            Self::Desktop { desktop_file } => desktop_file.to_str().unwrap_or(""),
            Self::Extracted { installation } => installation.root.to_str().unwrap_or(""),
            Self::WebApp { web_app } => web_app.launcher.to_str().unwrap_or(""),
            Self::JetBrainsToolbox { installation_root } => {
                installation_root.to_str().unwrap_or("")
            }
        }
    }

    pub fn install_scope(&self) -> Option<InstallScope> {
        match self {
            Self::Flatpak { scope, .. } => Some(*scope),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    Uninstall,
    Update,
    Install,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMethod {
    None,
    Pkexec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStep {
    pub description: String,
    pub command_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationPlan {
    pub plan_id: String,
    pub operation: Operation,
    pub target: OperationTarget,
    pub display_name: String,
    pub current_version: String,
    pub target_version: String,
    pub requires_auth: bool,
    pub auth_method: AuthMethod,
    pub protected: bool,
    pub protection_reason: Option<String>,
    pub steps: Vec<PlanStep>,
    pub created_at_ms: u64,
    #[serde(alias = "apt_transaction_fingerprint")]
    pub transaction_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_details: Option<Box<crate::domain::snap_details::SnapDetails>>,
    #[serde(default)]
    pub cleanup: crate::domain::app_data::CleanupPlan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationResult {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<crate::domain::app_data::CleanupOutcome>,
    pub success: bool,
    pub message: String,
    pub logs: String,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl OperationResult {
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            cleanup: Vec::new(),
            success: false,
            message: message.into(),
            logs: String::new(),
            exit_code: None,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationStage {
    Verifying,
    Executing,
}

/// A preview that apply accepts only by its ID.
pub trait Plan {
    fn plan_id(&self) -> &str;
}

impl Plan for OperationPlan {
    fn plan_id(&self) -> &str {
        &self.plan_id
    }
}

pub struct PlanStore<P = OperationPlan> {
    inner: Arc<std::sync::Mutex<HashMap<String, StoredPlan<P>>>>,
}

impl<P> Default for PlanStore<P> {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
        }
    }
}

impl<P> Clone for PlanStore<P> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

struct StoredPlan<P> {
    plan: P,
    created: Instant,
}

pub const PLAN_TTL: Duration = Duration::from_secs(5 * 60);

impl<P: Plan> PlanStore<P> {
    pub fn issue(&self, plan: P) {
        let id = plan.plan_id().to_string();
        let mut guard = self.lock();
        guard.insert(
            id,
            StoredPlan {
                plan,
                created: Instant::now(),
            },
        );
        guard.retain(|_, v| v.created.elapsed() < PLAN_TTL);
    }

    pub fn take(&self, plan_id: &str) -> Option<P> {
        self.take_at(plan_id, Instant::now())
    }

    fn take_at(&self, plan_id: &str, now: Instant) -> Option<P> {
        let mut guard = self.lock();
        let valid = guard
            .get(plan_id)
            .is_some_and(|v| now.duration_since(v.created) < PLAN_TTL);
        if valid {
            guard.remove(plan_id).map(|v| v.plan)
        } else {
            guard.remove(plan_id);
            None
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, StoredPlan<P>>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub const SIDE_EFFECT_PREFIX: &str = "Also ";

pub fn transaction_steps(
    package_id: &str,
    removals: &[String],
    installs: &[String],
    upgrades: &[String],
    check_command: String,
) -> Vec<PlanStep> {
    let mut steps = vec![PlanStep {
        description: format!("Removes these packages: {}.", removals.join(", ")),
        command_summary: check_command,
    }];
    let others: Vec<_> = removals
        .iter()
        .filter(|name| *name != package_id)
        .map(String::as_str)
        .collect();
    for (verb, names) in [
        ("removes", others),
        ("installs", installs.iter().map(String::as_str).collect()),
        ("upgrades", upgrades.iter().map(String::as_str).collect()),
    ] {
        if !names.is_empty() {
            steps.push(PlanStep {
                description: format!("{SIDE_EFFECT_PREFIX}{verb} {}.", names.join(", ")),
                command_summary: String::new(),
            });
        }
    }
    steps
}

pub fn new_plan_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    format!("plan-{ms}-{n}")
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(id: &str) -> OperationPlan {
        OperationPlan {
            plan_id: id.into(),
            operation: Operation::Uninstall,
            target: OperationTarget::Apt {
                package_id: "gimp".into(),
            },
            display_name: "GIMP".into(),
            current_version: "2.10".into(),
            target_version: String::new(),
            requires_auth: true,
            auth_method: AuthMethod::Pkexec,
            protected: false,
            protection_reason: None,
            steps: vec![],
            created_at_ms: 0,
            transaction_fingerprint: None,
            snap_details: None,
            cleanup: Default::default(),
        }
    }

    #[test]
    fn issue_then_take_returns_the_plan() {
        let store = PlanStore::default();
        store.issue(plan("plan-1"));
        assert_eq!(
            store.take("plan-1").map(|p| p.target.id().to_string()),
            Some("gimp".into())
        );
    }

    #[test]
    fn take_is_single_use() {
        let store = PlanStore::default();
        store.issue(plan("plan-1"));
        let _ = store.take("plan-1");
        assert!(store.take("plan-1").is_none());
    }

    #[test]
    fn take_returns_none_for_unknown_id() {
        let store: PlanStore = PlanStore::default();
        assert!(store.take("never-issued").is_none());
    }

    #[test]
    fn take_rejects_a_plan_older_than_the_ttl() {
        let store = PlanStore::default();
        store.issue(plan("plan-1"));
        let after_ttl = Instant::now() + PLAN_TTL + Duration::from_secs(1);
        assert!(store.take_at("plan-1", after_ttl).is_none());
    }

    #[test]
    fn expired_plan_is_removed_so_a_later_take_cannot_revive_it() {
        let store = PlanStore::default();
        store.issue(plan("plan-1"));
        let after_ttl = Instant::now() + PLAN_TTL + Duration::from_secs(1);
        let _ = store.take_at("plan-1", after_ttl);
        assert!(store.take("plan-1").is_none());
    }

    #[test]
    fn issuing_again_replaces_the_previous_plan() {
        let store = PlanStore::default();
        store.issue(plan("plan-1"));
        let mut replacement = plan("plan-1");
        replacement.target = OperationTarget::Apt {
            package_id: "vlc".into(),
        };
        store.issue(replacement);
        assert_eq!(
            store.take("plan-1").map(|p| p.target.id().to_string()),
            Some("vlc".into())
        );
    }

    #[test]
    fn new_plan_ids_are_unique() {
        assert_ne!(new_plan_id(), new_plan_id());
    }

    #[test]
    fn steam_targets_preserve_the_app_id_for_read_only_rejection() {
        let package = InstalledPackage::new(PackageSource::Steam, "570");
        let target = OperationTarget::from_package(&package).unwrap();

        assert_eq!(target.source(), PackageSource::Steam);
        assert_eq!(target.id(), "570");
    }

    #[test]
    fn toolbox_target_validation_rejects_a_forged_ide_package() {
        let package = InstalledPackage::new(
            PackageSource::JetBrainsToolbox,
            "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm",
        );

        assert!(OperationTarget::from_package(&package).is_err());
    }
}
