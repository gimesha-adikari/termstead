use std::env;

#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

pub(crate) const INTERNAL_POLICY_MARKER: &str = "TERMSTEAD_INTERNAL_VULKAN_POLICY_APPLIED";

const DRIVER_ENVIRONMENT_NAMES: [&str; 6] = [
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "VK_LOADER_DEVICE_SELECT",
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ExistingVulkanEnvironment {
    pub(crate) driver_files: bool,
    pub(crate) icd_filenames: bool,
    pub(crate) add_driver_files: bool,
    pub(crate) drivers_select: bool,
    pub(crate) drivers_disable: bool,
    pub(crate) device_select: bool,
}

impl ExistingVulkanEnvironment {
    pub(crate) fn from_process() -> Self {
        Self {
            driver_files: env::var_os("VK_DRIVER_FILES").is_some(),
            icd_filenames: env::var_os("VK_ICD_FILENAMES").is_some(),
            add_driver_files: env::var_os("VK_ADD_DRIVER_FILES").is_some(),
            drivers_select: env::var_os("VK_LOADER_DRIVERS_SELECT").is_some(),
            drivers_disable: env::var_os("VK_LOADER_DRIVERS_DISABLE").is_some(),
            device_select: env::var_os("VK_LOADER_DEVICE_SELECT").is_some(),
        }
    }

    pub(crate) fn has_any(self) -> bool {
        self != Self::default()
    }

    pub(crate) fn names(self) -> Vec<&'static str> {
        let present = [
            self.driver_files,
            self.icd_filenames,
            self.add_driver_files,
            self.drivers_select,
            self.drivers_disable,
            self.device_select,
        ];
        DRIVER_ENVIRONMENT_NAMES
            .into_iter()
            .zip(present)
            .filter_map(|(name, is_present)| is_present.then_some(name))
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PolicyResolution {
    LaunchNormally,
    ReExec {
        select: Option<String>,
        disable: Option<String>,
    },
}

pub(crate) fn resolve(
    select: Option<&str>,
    disable: Option<&str>,
    existing: ExistingVulkanEnvironment,
    internal_marker: bool,
) -> Result<PolicyResolution, String> {
    validate_filter("--vulkan-driver-select", select)?;
    validate_filter("--vulkan-driver-disable", disable)?;

    if internal_marker {
        return Ok(PolicyResolution::LaunchNormally);
    }

    if select.is_none() && disable.is_none() {
        return Ok(PolicyResolution::LaunchNormally);
    }

    if existing.has_any() {
        return Err(format!(
            "an explicit Vulkan environment is already set ({}); remove the Termstead filter or resolve the policy conflict before launching",
            existing.names().join(", ")
        ));
    }

    Ok(PolicyResolution::ReExec {
        select: select.map(str::to_owned),
        disable: disable.map(str::to_owned),
    })
}

/// Reject a select filter that cannot leave any discovered driver manifest for
/// the loader to use. This is deliberately only a preflight for the explicit
/// Termstead select option; the loader remains authoritative for discovery,
/// matching, ICD loading, and physical-device availability.
#[cfg(target_os = "linux")]
pub(crate) fn validate_select_candidates(
    select: Option<&str>,
    disable: Option<&str>,
) -> Result<(), String> {
    let Some(select) = select else {
        return Ok(());
    };

    let manifests = discovered_manifest_names();
    if manifests.is_empty() {
        return Ok(());
    }

    let has_candidate = manifests.iter().any(|filename| {
        matches_filter(select, filename)
            && disable.is_none_or(|disable| !matches_filter(disable, filename))
    });
    if has_candidate {
        return Ok(());
    }

    Err(format!(
        "the requested Vulkan driver filter does not leave any discovered driver manifest (select={select}, disable={})",
        disable.unwrap_or("<unset>")
    ))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn validate_select_candidates(
    _select: Option<&str>,
    _disable: Option<&str>,
) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn discovered_manifest_names() -> HashSet<String> {
    let mut directories = HashSet::new();
    let mut add_base = |base: PathBuf| {
        if !base.as_os_str().is_empty() {
            directories.insert(base.join("vulkan/icd.d"));
        }
    };

    if let Some(config_home) = env::var_os("XDG_CONFIG_HOME") {
        add_base(config_home.into());
    } else if let Some(home) = env::var_os("HOME") {
        add_base(PathBuf::from(home).join(".config"));
    }
    for path in path_list("XDG_CONFIG_DIRS", "/etc/xdg") {
        add_base(path);
    }

    if let Some(data_home) = env::var_os("XDG_DATA_HOME") {
        add_base(data_home.into());
    } else if let Some(home) = env::var_os("HOME") {
        add_base(PathBuf::from(home).join(".local/share"));
    }
    for path in path_list("XDG_DATA_DIRS", "/usr/local/share:/usr/share") {
        add_base(path);
    }

    for directory in [
        "/etc/vulkan/icd.d",
        "/usr/local/share/vulkan/icd.d",
        "/usr/share/vulkan/icd.d",
        "/var/lib/flatpak/exports/share/vulkan/icd.d",
        "/var/lib/snapd/desktop/vulkan/icd.d",
    ] {
        directories.insert(PathBuf::from(directory));
    }

    directories
        .into_iter()
        .flat_map(|directory| {
            std::fs::read_dir(directory)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

#[cfg(target_os = "linux")]
fn path_list(variable: &str, fallback: &str) -> impl Iterator<Item = PathBuf> {
    let value = env::var_os(variable)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.into());
    value
        .to_string_lossy()
        .split(':')
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .into_iter()
}

#[cfg(target_os = "linux")]
fn matches_filter(filter: &str, filename: &str) -> bool {
    filter
        .split(',')
        .any(|pattern| matches_glob(pattern, filename))
}

#[cfg(target_os = "linux")]
fn matches_glob(pattern: &str, filename: &str) -> bool {
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let filename: Vec<char> = filename.to_ascii_lowercase().chars().collect();
    let mut pattern_index = 0;
    let mut filename_index = 0;
    let mut last_star = None;
    let mut star_match = 0;

    while filename_index < filename.len() {
        if pattern_index < pattern.len() && pattern[pattern_index] == filename[filename_index] {
            pattern_index += 1;
            filename_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            last_star = Some(pattern_index);
            pattern_index += 1;
            star_match = filename_index;
        } else if let Some(star_index) = last_star {
            pattern_index = star_index + 1;
            star_match += 1;
            filename_index = star_match;
        } else {
            return false;
        }
    }

    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

fn validate_filter(option: &str, value: Option<&str>) -> Result<(), String> {
    if value.is_some_and(|value| value.trim().is_empty()) {
        return Err(format!(
            "{option} requires a non-empty comma-separated driver-manifest glob"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_environment() -> ExistingVulkanEnvironment {
        ExistingVulkanEnvironment::default()
    }

    #[test]
    fn no_cli_and_no_environment_uses_loader_defaults() {
        assert_eq!(
            resolve(None, None, clean_environment(), false),
            Ok(PolicyResolution::LaunchNormally)
        );
    }

    #[test]
    fn select_requests_a_reexec_with_the_exact_glob() {
        assert_eq!(
            resolve(Some("*hardware*"), None, clean_environment(), false),
            Ok(PolicyResolution::ReExec {
                select: Some("*hardware*".to_owned()),
                disable: None,
            })
        );
    }

    #[test]
    fn disable_requests_a_reexec_with_the_exact_glob() {
        assert_eq!(
            resolve(None, Some("*software*"), clean_environment(), false),
            Ok(PolicyResolution::ReExec {
                select: None,
                disable: Some("*software*".to_owned()),
            })
        );
    }

    #[test]
    fn select_and_disable_are_preserved_independently() {
        assert_eq!(
            resolve(
                Some("*primary*,*secondary*"),
                Some("*alternate*"),
                clean_environment(),
                false
            ),
            Ok(PolicyResolution::ReExec {
                select: Some("*primary*,*secondary*".to_owned()),
                disable: Some("*alternate*".to_owned()),
            })
        );
    }

    #[test]
    fn any_existing_driver_policy_blocks_a_termstead_filter() {
        let environments = [
            ExistingVulkanEnvironment {
                driver_files: true,
                ..clean_environment()
            },
            ExistingVulkanEnvironment {
                icd_filenames: true,
                ..clean_environment()
            },
            ExistingVulkanEnvironment {
                add_driver_files: true,
                ..clean_environment()
            },
            ExistingVulkanEnvironment {
                drivers_select: true,
                ..clean_environment()
            },
            ExistingVulkanEnvironment {
                drivers_disable: true,
                ..clean_environment()
            },
            ExistingVulkanEnvironment {
                device_select: true,
                ..clean_environment()
            },
        ];

        for environment in environments {
            let error = resolve(Some("*known*"), None, environment, false).unwrap_err();
            assert!(error.contains("explicit Vulkan environment"));
        }
    }

    #[test]
    fn internal_marker_prevents_a_second_reexec() {
        assert_eq!(
            resolve(Some("*known*"), Some("*other*"), clean_environment(), true),
            Ok(PolicyResolution::LaunchNormally)
        );
    }

    #[test]
    fn empty_or_whitespace_filter_is_rejected() {
        for value in ["", " ", "\t"] {
            let error = resolve(Some(value), None, clean_environment(), false).unwrap_err();
            assert!(error.contains("non-empty"));
        }
    }

    #[test]
    fn existing_environment_without_cli_is_preserved() {
        let environment = ExistingVulkanEnvironment {
            drivers_select: true,
            ..clean_environment()
        };
        assert_eq!(
            resolve(None, None, environment, false),
            Ok(PolicyResolution::LaunchNormally)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn manifest_globs_match_case_insensitively_and_support_lists() {
        assert!(matches_filter(
            "*PRIMARY*,secondary.json",
            "primary_icd.json"
        ));
        assert!(matches_filter("*PRIMARY*,secondary.json", "secondary.json"));
        assert!(!matches_filter("*PRIMARY*,secondary.json", "other.json"));
    }
}
