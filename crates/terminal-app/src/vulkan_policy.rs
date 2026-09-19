use std::env;

#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

pub(crate) const INTERNAL_POLICY_MARKER: &str = "TERMSTEAD_INTERNAL_VULKAN_POLICY_APPLIED";

const DRIVER_ENVIRONMENT_NAMES: [&str; 5] = [
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
];

const PHYSICAL_DEVICE_ENVIRONMENT_NAMES: [&str; 5] = [
    "VK_LOADER_DEVICE_SELECT",
    "VK_LOADER_DEVICE_ID_FILTER",
    "VK_LOADER_VENDOR_ID_FILTER",
    "VK_LOADER_DRIVER_ID_FILTER",
    "VK_LOADER_DISABLE_SELECT",
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ExistingVulkanEnvironment {
    pub(crate) driver_files: bool,
    pub(crate) icd_filenames: bool,
    pub(crate) add_driver_files: bool,
    pub(crate) drivers_select: bool,
    pub(crate) drivers_disable: bool,
}

impl ExistingVulkanEnvironment {
    pub(crate) fn from_process() -> Self {
        Self {
            driver_files: env::var_os("VK_DRIVER_FILES").is_some(),
            icd_filenames: env::var_os("VK_ICD_FILENAMES").is_some(),
            add_driver_files: env::var_os("VK_ADD_DRIVER_FILES").is_some(),
            drivers_select: env::var_os("VK_LOADER_DRIVERS_SELECT").is_some(),
            drivers_disable: env::var_os("VK_LOADER_DRIVERS_DISABLE").is_some(),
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
        ];
        DRIVER_ENVIRONMENT_NAMES
            .into_iter()
            .zip(present)
            .filter_map(|(name, is_present)| is_present.then_some(name))
            .collect()
    }

    pub(crate) fn physical_device_names() -> Vec<&'static str> {
        PHYSICAL_DEVICE_ENVIRONMENT_NAMES
            .into_iter()
            .filter(|name| env::var_os(name).is_some())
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

/// Verify that the private marker is accompanied by the exact filter values
/// that the parent process intended to apply. This prevents a manually set
/// marker from silently skipping a requested CLI policy.
pub(crate) fn validate_applied_filter_environment(
    select: Option<&str>,
    disable: Option<&str>,
) -> Result<(), String> {
    for (option, requested, variable) in [
        ("--vulkan-driver-select", select, "VK_LOADER_DRIVERS_SELECT"),
        (
            "--vulkan-driver-disable",
            disable,
            "VK_LOADER_DRIVERS_DISABLE",
        ),
    ] {
        let Some(requested) = requested else {
            continue;
        };
        if env::var(variable).ok().as_deref() != Some(requested) {
            return Err(format!(
                "internal Vulkan policy marker is missing the applied value for {option}"
            ));
        }
    }
    Ok(())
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

    let mut has_unknown_pattern = false;
    let has_candidate = manifests
        .iter()
        .any(|filename| match matches_filter(select, filename) {
            Some(true) => true,
            Some(false) => false,
            None => {
                has_unknown_pattern = true;
                false
            }
        });
    if has_candidate || has_unknown_pattern {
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

    if let Some(config_home) = home_directory("XDG_CONFIG_HOME", ".config") {
        add_base(config_home);
    }
    for path in path_list("XDG_CONFIG_DIRS", "/etc/xdg") {
        add_base(path);
    }

    if let Some(data_home) = home_directory("XDG_DATA_HOME", ".local/share") {
        add_base(data_home);
    }
    for path in path_list("XDG_DATA_DIRS", "/usr/local/share:/usr/share") {
        add_base(path);
    }

    for directory in ["/usr/local/etc/vulkan/icd.d", "/etc/vulkan/icd.d"] {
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
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|filename| filename.to_ascii_lowercase().ends_with(".json"))
        .collect()
}

#[cfg(target_os = "linux")]
fn home_directory(variable: &str, suffix: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(suffix))
        })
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
fn matches_filter(filter: &str, filename: &str) -> Option<bool> {
    let mut unknown_pattern = false;
    for pattern in filter.split(',') {
        match matches_glob(pattern, filename) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => unknown_pattern = true,
        }
    }
    if unknown_pattern { None } else { Some(false) }
}

#[cfg(target_os = "linux")]
fn matches_glob(pattern: &str, filename: &str) -> Option<bool> {
    if pattern.is_empty()
        || pattern
            .chars()
            .any(|character| matches!(character, '?' | '[' | ']'))
    {
        return None;
    }

    let star_count = pattern.bytes().filter(|byte| *byte == b'*').count();
    let pattern = pattern.to_ascii_lowercase();
    let filename = filename.to_ascii_lowercase();

    match star_count {
        0 => Some(pattern == filename),
        1 if pattern.starts_with('*') => {
            Some(filename.ends_with(pattern.strip_prefix('*').unwrap()))
        }
        1 if pattern.ends_with('*') => {
            Some(filename.starts_with(pattern.strip_suffix('*').unwrap()))
        }
        2 if pattern.starts_with('*') && pattern.ends_with('*') => Some(
            filename.contains(
                pattern
                    .strip_prefix('*')
                    .and_then(|value| value.strip_suffix('*'))
                    .unwrap(),
            ),
        ),
        _ => None,
    }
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
        assert_eq!(
            matches_filter("*PRIMARY*,secondary.json", "primary_icd.json"),
            Some(true)
        );
        assert_eq!(
            matches_filter("*PRIMARY*,secondary.json", "secondary.json"),
            Some(true)
        );
        assert_eq!(
            matches_filter("*PRIMARY*,secondary.json", "other.json"),
            Some(false)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn manifest_globs_follow_the_loader_limited_forms() {
        assert_eq!(
            matches_filter("intel_icd.json", "intel_icd.json"),
            Some(true)
        );
        assert_eq!(matches_filter("intel*", "intel_icd.json"), Some(true));
        assert_eq!(matches_filter("intel*", "radeon_icd.json"), Some(false));
        assert_eq!(matches_filter("*icd.json", "intel_icd.json"), Some(true));
        assert_eq!(matches_filter("*tel_icd.*", "intel_icd.json"), Some(true));
        assert_eq!(matches_filter("*intel*", "intel_icd.json"), Some(true));
        assert_eq!(matches_filter("intel*icd", "intel_icd.json"), None);
        assert_eq!(matches_filter("intel?", "intel_icd.json"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn disable_only_no_match_does_not_fail_select_preflight() {
        assert_eq!(validate_select_candidates(None, Some("*missing*")), Ok(()));
    }
}
