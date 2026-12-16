//! Language selection and the fixed wizard string-key set.
//! Built-in tables ship for zh-CN and en-US; packages may add
//! languages through `[strings.<lang>]`, `[ui] languages` locale
//! files, or both. Missing keys fall back per key to en-US.

use std::collections::BTreeMap;

/// Every wizard string key. Keys are only ever added, never renamed.
pub const STRING_KEYS: &[&str] = &[
    "welcome_title",
    "welcome_body",
    "license_title",
    "license_accept",
    "components_title",
    "components_body",
    "dir_title",
    "dir_body",
    "dir_browse_title",
    "installing_title",
    "installing_body",
    "done_title",
    "done_body",
    "back",
    "next",
    "install",
    "finish",
    "cancel",
    "browse",
    "cancel_confirm_title",
    "cancel_confirm_body",
    "error_title",
    "error_body",
    "launch_after_install",
    "uninstall_title",
    "uninstall_body",
    "uninstall",
    "keep_user_data",
    "uninstalling_title",
    "uninstall_done_title",
    "uninstall_done_body",
    "uninstall_failed_title",
    "update_title",
    "update_body",
    "update",
    "updating_title",
    "update_done_title",
    "update_done_body",
    "update_failed_title",
    "update_notes",
    "existing_version",
    "update_available_title",
    "update_available_body",
    "update_now",
    "mandatory_update_body",
    "scope_title",
    "scope_user",
    "scope_user_body",
    "scope_machine",
    "scope_machine_body",
    "repair_title",
    "repair_body",
    "repair",
    "repairing_title",
    "repair_done_title",
    "reboot_required_body",
    "reboot_now",
    "reboot_later",
    "passive_installing",
    "service_stage",
    "firewall_stage",
    "environment_stage",
    "hook_stage",
    "unit_mb",
    "unit_gb",
];

pub fn is_rtl(lang: &str) -> bool {
    matches!(
        lang.split('-')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "ar" | "he" | "fa" | "ur"
    )
}

fn match_available(candidate: &str, available: &[String]) -> Option<String> {
    if candidate.is_empty() {
        return None;
    }
    if let Some(found) = available.iter().find(|a| a.eq_ignore_ascii_case(candidate)) {
        return Some(found.clone());
    }
    let primary = candidate.split('-').next().unwrap_or(candidate);
    // Canonical fallbacks first so zh-TW lands on zh-CN, en-GB on en-US.
    let canonical = match primary.to_ascii_lowercase().as_str() {
        "zh" => Some("zh-CN"),
        "en" => Some("en-US"),
        _ => None,
    };
    if let Some(canonical) = canonical {
        if let Some(found) = available.iter().find(|a| a.eq_ignore_ascii_case(canonical)) {
            return Some(found.clone());
        }
    }
    available
        .iter()
        .find(|a| {
            a.split('-')
                .next()
                .map(|p| p.eq_ignore_ascii_case(primary))
                .unwrap_or(false)
        })
        .cloned()
}

/// Selection chain: `/lang=` > state language > system UI language >
/// `[ui] default_language` > en-US. Unknown requests never error;
/// they fall through the chain.
pub fn select_language(
    requested: Option<&str>,
    state_language: Option<&str>,
    system_language: Option<&str>,
    default_language: Option<&str>,
    available: &[String],
) -> String {
    let mut all: Vec<String> = vec!["zh-CN".into(), "en-US".into()];
    for lang in available {
        if !all.iter().any(|a| a.eq_ignore_ascii_case(lang)) {
            all.push(lang.clone());
        }
    }
    for candidate in [requested, state_language, system_language, default_language]
        .into_iter()
        .flatten()
    {
        if let Some(found) = match_available(candidate, &all) {
            return found;
        }
    }
    "en-US".into()
}

/// Per-language coverage of the fixed key set, for `dropkit validate`.
pub fn coverage(
    tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> Vec<(String, usize, Vec<String>)> {
    tables
        .iter()
        .map(|(lang, table)| {
            let missing: Vec<String> = STRING_KEYS
                .iter()
                .filter(|key| !table.get(**key).map(|v| !v.is_empty()).unwrap_or(false))
                .map(|key| key.to_string())
                .collect();
            let percent = (STRING_KEYS.len() - missing.len()) * 100 / STRING_KEYS.len();
            (lang.clone(), percent, missing)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_chain_and_parent_matching() {
        let available = vec!["ja-JP".to_string()];
        assert_eq!(
            select_language(Some("ja-JP"), None, Some("zh-CN"), None, &available),
            "ja-JP"
        );
        assert_eq!(
            select_language(Some("xx-YY"), Some("zh-TW"), None, None, &available),
            "zh-CN"
        );
        assert_eq!(
            select_language(None, None, Some("en-GB"), None, &available),
            "en-US"
        );
        assert_eq!(
            select_language(None, None, Some("fr-FR"), Some("zh-CN"), &available),
            "zh-CN"
        );
        assert_eq!(select_language(None, None, None, None, &available), "en-US");
        assert!(is_rtl("ar-SA"));
        assert!(!is_rtl("zh-CN"));
    }
}
